//! `.DCMATCH`: DC mismatch variance and ranked contributors.
//!
//! # What is computed
//!
//! At the nominal DC operating point — every statistical variable at the value
//! the deterministic run uses — write `c_i = d out / d p_i * sigma_i` for the
//! signed displacement one standard deviation of variable `i` produces. The
//! output's variance is the quadratic form
//!
//! ```text
//! sigma_out^2 = c^T R c = sum_i c_i^2 + 2 * sum_{i<j} R_ij c_i c_j
//! ```
//!
//! taken over each group of variables that is drawn together, where `R` is
//! the correlation the design's own `statistics` block declares between them.
//! A design that declares no `correlate` statement has `R = I`, the cross
//! terms vanish, and this is the sum of squares the analysis has always
//! formed, without building a matrix. Products and sums retain their exponent
//! until standard deviations and shares are ready to publish.
//!
//! A mismatch variable is drawn once per instance, so each instance is its own
//! group: its variables are correlated with each other as declared and with no
//! other instance's, and the groups' quadratic forms add. A process variable
//! is one variable the whole design reads, so the process scope is a single
//! group whose derivative is taken with every instance displaced together —
//! that perfect correlation across instances is the entire difference between
//! the two scopes, and it is why the same declared spread produces a different
//! total.
//!
//! `R` is the population Pearson correlation matrix. Without bounds it is
//! the sampler target; with bounds it is the conditional correlation computed
//! jointly with the conditional standard deviations from the statistics plan
//! ([`SpectreStatisticsPlan::scope_moments_with_abort`]) and validated by the
//! call Monte Carlo makes, not the Gaussian-copula latent matrix the sampler
//! factorizes to produce a draw: a variance is a second-moment statement about
//! the variables themselves, not about the normal scores behind them. For a
//! non-Gaussian variable `sigma_i` is that distribution's own standard
//! deviation and the formula stays exact to first order; nothing else about it
//! changes.
//!
//! Each contributor's share of the variance is its Euler allocation
//! `c_i * (R c)_i / sigma_out^2`. The shares sum to exactly one and reduce to
//! `c_i^2 / sigma_out^2` when `R = I`, so an uncorrelated design reports the
//! usual independent-variance fractions. A share **can** be negative: a variable whose
//! correlated partner cancels it removes variance from the total, and that is
//! what the design says. The sign is kept, and the ranking compares
//! magnitudes.
//!
//! # How the derivative is taken
//!
//! By central difference with the step set to the variable's own standard
//! deviation. That is deliberate and not a convenience: the linearization a
//! mismatch analysis performs is the one that matters at the working scale,
//! and a step chosen orders of magnitude smaller would sit inside the
//! operating-point solver's own convergence noise, where the difference of
//! two solutions is dominated by how each one terminated. On a circuit linear
//! in the varied parameter the step size is irrelevant; on a nonlinear one
//! the error is second order in `sigma / (scale of the parameter)`, which is
//! the same order as the linearization the variance sum already assumes.
//!
//! Each displaced point is a full elaboration — a mismatch variable can reach
//! a model parameter, and the model is what the device evaluates — followed by
//! an operating point **warm started from the nominal solution**, complete
//! MNA vector included, so the Newton iteration resumes from the answer
//! rather than rediscovering it.
//!
//! # Where the numbers come from
//!
//! Every standard deviation comes from the deck's own Spectre `statistics`
//! block, resolved through the sampler's own expression path
//! ([`SpectreStatisticsPlan::scope_moments_with_abort`]) so a spread cannot
//! mean one thing to a Monte Carlo trial and another here. A design that
//! declares no statistics is refused by name: there is no default spread to
//! fall back on, and inventing one would answer a question the deck did not
//! ask.
//!
//! [`SpectreStatisticsPlan::scope_moments_with_abort`]: crate::netlist::SpectreStatisticsPlan::scope_moments_with_abort

use std::collections::{BTreeMap, BTreeSet};

pub(super) mod moments;
use moments::{assemble, central_difference, contributor};

use super::core::DcOpStartup;
use super::{Engine, SimulationError};
use crate::abort_signal::AbortSignal;
use crate::analysis::dcmatch::{DcMatchContributor, DcMatchResult, DcMatchScope};
use crate::analysis::sensitivity::AcSensitivityOutput;
use crate::netlist::{
    DcMatchCard, FlattenerConfig, SpectreCorrelationMatrix, SpectreMismatchOverride,
    SpectreScopeMoments, SpectreVariationScope, StatisticalMomentOptions,
    flatten_netlist_with_parameter_direction,
};
use crate::{Netlist, Value};

/// Instance label a design-wide process variable is reported under.
///
/// A process variable belongs to no instance: every instance reads the same
/// draw. Naming one of them would suggest the variable could be attributed to
/// it, and leaving the field empty would make the row unreadable.
pub(super) const PROCESS_OWNER: &str = "(design)";

/// The card a refusal of `.DCMATCH` names.
const CARD: &str = ".DCMATCH";

impl Engine {
    /// Cost is two operating points per `(instance, variable)` mismatch pair
    /// plus two per process variable, each warm started from the nominal
    /// solution.
    pub fn run_dc_match_with_abort(
        &self,
        netlist: &Netlist,
        card: &DcMatchCard,
        abort: &dyn AbortSignal,
    ) -> Result<DcMatchResult, SimulationError> {
        self.run_dc_match_with_moment_options_and_abort(netlist, card, card.moments, abort)
    }

    /// DC mismatch with an explicit integration policy for bounded statistics.
    /// The derivatives remain at the nominal operating point. Conditional
    /// covariance is integrated separately, without Monte Carlo circuit solves.
    pub fn run_dc_match_with_moment_options_and_abort(
        &self,
        netlist: &Netlist,
        card: &DcMatchCard,
        moments: StatisticalMomentOptions,
        abort: &dyn AbortSignal,
    ) -> Result<DcMatchResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        validate_report(
            CARD,
            &MismatchReport {
                mismatch: card.mismatch,
                process: card.process,
                threshold: card.threshold,
                sigma_multiplier: card.sigma_multiplier,
            },
        )?;
        let study = self.mismatch_study(
            netlist,
            CARD,
            MismatchScopes {
                mismatch: card.mismatch,
                process: card.process,
            },
            moments,
            abort,
        )?;

        // Ranking and correlated variance need all candidate rows before the
        // authored report limit can be applied. Bound that retained numeric
        // state before allocating it or running any displaced operating points.
        let candidate_count = study.variables.len();
        self.ensure_result_values(DcMatchResult::value_count_for_contributors(candidate_count))?;
        let mut contributors = Vec::new();
        contributors
            .try_reserve_exact(candidate_count)
            .map_err(|source| {
                SimulationError::reserve_failed(
                    &contributors,
                    candidate_count,
                    "DC mismatch contributors",
                    source,
                )
            })?;
        let probe = MismatchProbe::of_dc_card(card);
        let output = self.resolve_mismatch_probe(&study.base, &probe, CARD, abort)?;
        let nominal = self.run_dc_op_state_with_startup_and_abort(
            &study.base,
            DcOpStartup::Automatic { use_hints: true },
            abort,
        )?;
        let nominal_value = output.dc_observation(&nominal)?;

        let mut warm_start_iterations = 0usize;
        let mut warm_start_solves = 0usize;
        for variable in &study.variables {
            let mut displaced_output = |value: Value| {
                self.displaced_output(
                    &variable.displaced(&study.base, value),
                    &nominal.solution,
                    &output,
                    variable,
                    abort,
                    &mut warm_start_iterations,
                    &mut warm_start_solves,
                )
            };
            let (upper, lower, half_span) = variable.probe_points(CARD)?;
            let up = displaced_output(upper)?;
            let down = displaced_output(lower)?;
            contributors.push(contributor(
                variable.scope,
                variable.instance.clone(),
                variable.parameter.clone(),
                variable.sigma,
                central_difference(up, down, half_span)?,
            )?);
        }

        let label = probe.label();
        log::debug!(
            ".DCMATCH {label}: {} contributor(s), {warm_start_solves} warm operating point(s), \
             {warm_start_iterations} Newton assembly/assemblies in total",
            contributors.len()
        );
        assemble(
            card,
            label,
            nominal_value,
            contributors,
            &study.correlations,
            abort,
        )
    }

    /// Everything a mismatch analysis varies, read from the design's own
    /// `statistics` block: the nominal design, every `(scope, owner,
    /// variable)` it displaces, and the correlation each scope declares.
    ///
    /// `card` names the analysis in a refusal. A design that declares no
    /// statistics, or none in the scopes asked for, is refused by name.
    pub(super) fn mismatch_study(
        &self,
        netlist: &Netlist,
        card: &'static str,
        scopes: MismatchScopes,
        moments: StatisticalMomentOptions,
        abort: &dyn AbortSignal,
    ) -> Result<MismatchStudy, SimulationError> {
        // Resolve the nominal thermal branch before discovering variables.
        // A later replay would discard the per-instance displacement.
        let rebound = self.statistical_deck(netlist, abort)?;
        if rebound
            .as_deref()
            .unwrap_or(netlist)
            .spectre_statistics
            .variations
            .is_empty()
        {
            return Err(SimulationError::Circuit(format!(
                "{card} needs a `statistics {{ mismatch {{ vary ... }} }}` block; none is bound \
                 to this design"
            )));
        }

        // The nominal coordinate is the absence of one: with no coordinate the
        // elaborator samples nothing and every statistical variable keeps the
        // value the deterministic run uses.
        let mut base = match rebound {
            Some(active) => *active,
            None => netlist.clone(),
        };
        base.spectre_statistical_coordinate = None;
        base.set_spectre_mismatch_override(None);
        // The spread or its bounds can be the only expressions that read TEMP.
        let temperature = self.resolved_temperature_celsius(&base);
        if temperature != base.options.temp.unwrap_or(27.0) {
            base.params.set_temperature_defaults(temperature);
        }

        let nominal_process = BTreeMap::new();
        let compute_moments = |scope| {
            base.spectre_statistics
                .scope_moments_with_abort(
                    scope,
                    &base.params,
                    &nominal_process,
                    moments,
                    self.config.resource_limits,
                    abort,
                )
                .map_err(|error| match error {
                    crate::netlist::SpectreStatisticsError::Aborted => SimulationError::Aborted,
                    crate::netlist::SpectreStatisticsError::ResourceLimit(error) => {
                        SimulationError::ResourceLimit(error)
                    }
                    error => SimulationError::Circuit(error.to_string()),
                })
        };
        let mismatch = if scopes.mismatch {
            compute_moments(SpectreVariationScope::Mismatch)?
        } else {
            SpectreScopeMoments::default()
        };
        let process = if scopes.process {
            compute_moments(SpectreVariationScope::Process)?
        } else {
            SpectreScopeMoments::default()
        };
        if mismatch.sigmas.is_empty() && process.sigmas.is_empty() {
            return Err(SimulationError::Circuit(format!(
                "{card} has nothing to vary: the card selects {}, and this design's \
                 `statistics` block declares no variation there",
                scopes.requested()
            )));
        }
        if mismatch.evaluated_points + process.evaluated_points > 0 {
            log::info!(
                "{card} conditional moments: {} integration points, maximum relative error estimate {:.3e}",
                mismatch.evaluated_points + process.evaluated_points,
                mismatch
                    .relative_error_estimate
                    .max(process.relative_error_estimate)
            );
        }
        let mismatch_sigmas = mismatch.sigmas;
        let process_sigmas = process.sigmas;
        let correlations = ScopeCorrelations {
            mismatch: scope_correlation(
                &base,
                SpectreVariationScope::Mismatch,
                mismatch_sigmas
                    .iter()
                    .map(|sigma| sigma.parameter.clone())
                    .collect(),
                mismatch.correlation,
            )?,
            process: scope_correlation(
                &base,
                SpectreVariationScope::Process,
                process_sigmas
                    .iter()
                    .map(|sigma| sigma.parameter.clone())
                    .collect(),
                process.correlation,
            )?,
        };

        let active_mismatch = mismatch_sigmas
            .iter()
            .filter(|sigma| sigma.standard_deviation != 0.0)
            .map(|sigma| sigma.parameter.clone())
            .collect::<Vec<_>>();
        let reads = if active_mismatch.is_empty() {
            BTreeMap::new()
        } else {
            self.mismatch_reads(&base, card, &active_mismatch, abort)?
        };
        // A process variable is displaced once for the whole design; a
        // mismatch variable once per scope that reads it. A zero spread
        // displaces nothing and is not a contributor, and neither is a
        // variable displaced in a scope that never reads it.
        let mut variables = Vec::new();
        for sigma in process_sigmas
            .iter()
            .filter(|sigma| sigma.standard_deviation != 0.0)
        {
            variables.push(StudyVariable {
                scope: DcMatchScope::Process,
                instance: PROCESS_OWNER.to_owned(),
                parameter: sigma.parameter.clone(),
                nominal: sigma.nominal,
                sigma: sigma.standard_deviation,
            });
        }
        for (instance, read) in reads {
            for sigma in mismatch_sigmas
                .iter()
                .filter(|sigma| sigma.standard_deviation != 0.0 && read.contains(&sigma.parameter))
            {
                variables.push(StudyVariable {
                    scope: DcMatchScope::Mismatch,
                    instance: instance.clone(),
                    parameter: sigma.parameter.clone(),
                    nominal: sigma.nominal,
                    sigma: sigma.standard_deviation,
                });
            }
        }
        Ok(MismatchStudy {
            base,
            variables,
            correlations,
        })
    }

    /// Resolve a mismatch analysis's probe against the elaborated design.
    pub(super) fn resolve_mismatch_probe(
        &self,
        netlist: &Netlist,
        probe: &MismatchProbe<'_>,
        card: &'static str,
        abort: &dyn AbortSignal,
    ) -> Result<AcSensitivityOutput, SimulationError> {
        if probe.is_current {
            return Ok(AcSensitivityOutput::BranchCurrent(probe.node.to_owned()));
        }
        let resolver = super::NodeResolver::build_with_abort(self, netlist, abort)?;
        Ok(AcSensitivityOutput::Voltage {
            positive: resolver.resolve(probe.node, &format!("{card} output"))?,
            negative: resolver.resolve_reference(probe.reference, &format!("{card} reference"))?,
        })
    }

    /// Every mismatch scope the elaborated design contains, with the mismatch
    /// variables among `variables` it reads.
    ///
    /// The scopes are the elaborator's own: all primitives inside one concrete
    /// subcircuit instance share a draw, and a top-level primitive is its own
    /// scope. A scope pairs only with a variable one of its elements reads,
    /// directly or through its model, a parameter or a function: displacing a
    /// variable in a scope that has no path to it moves nothing, and listing
    /// the pair would report a contributor that cannot contribute. Keyed in
    /// canonical order, so a report does not depend on element order.
    fn mismatch_reads(
        &self,
        netlist: &Netlist,
        card: &'static str,
        variables: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, SimulationError> {
        let (flattened, _) = flatten_netlist_with_parameter_direction(
            netlist,
            FlattenerConfig {
                max_depth: self.config.resource_limits.max_hierarchy_depth,
                max_elements: self.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            abort,
        )
        .map_err(|error| match error {
            crate::netlist::ParseWithAbortError::Aborted => SimulationError::Aborted,
            crate::netlist::ParseWithAbortError::Parse(
                crate::netlist::ParseError::ResourceLimit(error),
            ) => SimulationError::ResourceLimit(error),
            crate::netlist::ParseWithAbortError::Parse(error) => SimulationError::Netlist(format!(
                "{card} could not elaborate the design to enumerate its mismatch scopes: {error}"
            )),
        })?;
        // The models the elements name, as the builder resolves them: the
        // design's own and the ones the flattener scoped to a subcircuit.
        let mut models = netlist.clone();
        models.models.extend(flattened.scoped_models);
        super::builder::spectre_mismatch_reads(
            &models,
            &flattened.elements,
            variables,
            self.config.temperature,
            abort,
        )
    }

    /// One displaced operating point, warm started from the nominal solution.
    #[allow(clippy::too_many_arguments)]
    fn displaced_output(
        &self,
        displaced: &Netlist,
        nominal_solution: &[Value],
        output: &AcSensitivityOutput,
        variable: &StudyVariable,
        abort: &dyn AbortSignal,
        iterations: &mut usize,
        solves: &mut usize,
    ) -> Result<Value, SimulationError> {
        let state = self
            .run_dc_op_state_with_startup_and_abort(
                displaced,
                DcOpStartup::PreviousSolution(nominal_solution),
                abort,
            )
            .map_err(|error| {
                variable.displacement_error(CARD, "re-solve the operating point", error)
            })?;
        *solves = solves.saturating_add(1);
        *iterations = iterations.saturating_add(self.convergence_quality().total_iterations);
        output.dc_observation(&state)
    }
}

/// The scopes a mismatch card asks for.
#[derive(Debug, Clone, Copy)]
pub(super) struct MismatchScopes {
    pub mismatch: bool,
    pub process: bool,
}

impl MismatchScopes {
    /// The scopes the card asked for, for a refusal that names what was
    /// requested.
    fn requested(self) -> &'static str {
        match (self.mismatch, self.process) {
            (true, true) => "both the mismatch and the process scope",
            (true, false) => "the mismatch scope",
            (false, true) => "the process scope",
            (false, false) => "no scope",
        }
    }
}

/// The report fields a mismatch card shares: its scopes, the share a
/// contributor must carry to be listed, and the multiple of sigma it quotes.
pub(super) struct MismatchReport {
    pub mismatch: bool,
    pub process: bool,
    pub threshold: Value,
    pub sigma_multiplier: Value,
}

/// Reject a card whose numeric fields the parser could not have produced.
///
/// The parser validates every authored field, so this only fires for a card
/// built in code. It is still checked: a non-finite multiplier would travel
/// all the way into a result document before anything noticed.
pub(super) fn validate_report(
    card: &'static str,
    report: &MismatchReport,
) -> Result<(), SimulationError> {
    if !report.sigma_multiplier.is_finite() || report.sigma_multiplier <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "{card} SIGMA must be a positive finite multiple, got {}",
            report.sigma_multiplier
        )));
    }
    if !report.threshold.is_finite() || !(0.0..=1.0).contains(&report.threshold) {
        return Err(SimulationError::Circuit(format!(
            "{card} THRESHOLD must be a variance share in [0, 1], got {}",
            report.threshold
        )));
    }
    if !report.mismatch && !report.process {
        return Err(SimulationError::Circuit(format!(
            "{card} has nothing to vary: the card selects neither the mismatch nor the process \
             scope"
        )));
    }
    Ok(())
}

/// The output a mismatch card probes, as the deck spelled it.
pub(super) struct MismatchProbe<'a> {
    /// Node of a `V(...)` probe, element of an `I(...)` probe.
    pub node: &'a str,
    /// Reference node of a differential `V(out,ref)` probe.
    pub reference: Option<&'a str>,
    pub is_current: bool,
}

impl<'a> MismatchProbe<'a> {
    fn of_dc_card(card: &'a DcMatchCard) -> Self {
        Self {
            node: &card.output_node,
            reference: card.reference_node.as_deref(),
            is_current: card.output_is_current,
        }
    }

    /// The probe as the deck spelled it.
    pub fn label(&self) -> String {
        if self.is_current {
            return format!("I({})", self.node);
        }
        match self.reference {
            Some(reference) => format!("V({},{reference})", self.node),
            None => format!("V({})", self.node),
        }
    }
}

/// What one mismatch analysis varies.
pub(super) struct MismatchStudy {
    /// The design at its nominal statistical coordinate.
    pub base: Netlist,
    /// Every variable the analysis displaces, in canonical order: process
    /// variables first, then each mismatch scope's variables.
    pub variables: Vec<StudyVariable>,
    pub correlations: ScopeCorrelations,
}

/// One statistical variable of one owner, with the spread it is displaced by.
pub(super) struct StudyVariable {
    pub scope: DcMatchScope,
    /// The mismatch scope that draws the variable, or the design for a
    /// process variable.
    pub instance: String,
    /// Canonical (upper-case) statistical parameter name.
    pub parameter: String,
    pub nominal: Value,
    /// The variable's own standard deviation, never zero.
    pub sigma: Value,
}

impl StudyVariable {
    /// A one-sigma displacement can round to a different distance on either
    /// side. Use the actual separation for the slope, keeping the declared
    /// sigma for the variance. A collapsed probe cannot establish a slope.
    pub fn probe_points(
        &self,
        card: &'static str,
    ) -> Result<(Value, Value, Value), SimulationError> {
        let upper = self.nominal + self.sigma;
        let lower = self.nominal - self.sigma;
        if !upper.is_finite()
            || !lower.is_finite()
            || lower >= self.nominal
            || upper <= self.nominal
        {
            return Err(SimulationError::Circuit(format!(
                "{card} cannot represent distinct one-sigma probes for {} variable '{}' of '{}' \
                 at nominal {} with standard deviation {}",
                self.scope.tag(),
                self.parameter,
                self.instance,
                self.nominal,
                self.sigma
            )));
        }
        let span = upper - lower;
        let half_span = if span.is_finite() {
            0.5 * span
        } else {
            0.5 * upper - 0.5 * lower
        };
        Ok((upper, lower, half_span))
    }

    /// The design with this one variable set to `value` and every other
    /// variable at its nominal value.
    pub fn displaced(&self, base: &Netlist, value: Value) -> Netlist {
        let mut perturbed = base.clone();
        match self.scope {
            // The elaborator's own process route: a process sample reaches
            // every instance as a design parameter, so displacing the
            // parameter displaces them all at once.
            DcMatchScope::Process => perturbed.params.set(&self.parameter, value),
            DcMatchScope::Mismatch => perturbed.set_spectre_mismatch_override(Some(
                SpectreMismatchOverride::single(&self.instance, &self.parameter, value),
            )),
        }
        perturbed
    }

    /// The failure of a displaced solve, said about this variable.
    ///
    /// Cancellation, resource exhaustion and a misconfigured engine are not
    /// statements about this variable, so they keep their own category.
    pub fn displacement_error(
        &self,
        card: &'static str,
        solve: &str,
        error: SimulationError,
    ) -> SimulationError {
        match error {
            error @ (SimulationError::Aborted
            | SimulationError::TimeLimitExceeded
            | SimulationError::ResourceLimit(_)
            | SimulationError::Configuration(_)
            | SimulationError::ModelFinished(_)) => error,
            error => SimulationError::Circuit(format!(
                "{card} could not {solve} with {} variable '{}' of '{}' displaced by one \
                 standard deviation: {error}",
                self.scope.tag(),
                self.parameter,
                self.instance
            )),
        }
    }
}

/// One scope's declared correlation, with the order its rows are in.
pub(super) struct ScopeCorrelation {
    /// How many `correlate` statements of this scope the result applied.
    statements: usize,
    /// Canonical (upper-case) parameter names in the matrix's own row order —
    /// the order [`crate::netlist::SpectreStatisticsPlan::scope_moments_with_abort`]
    /// reports, which is the identity the sampler keys its draws by.
    order: Vec<String>,
    matrix: SpectreCorrelationMatrix,
}

impl ScopeCorrelation {
    /// Which row of the matrix one contributor's variable occupies.
    fn row(&self, scope: DcMatchScope, parameter: &str) -> Result<usize, SimulationError> {
        self.order
            .iter()
            .position(|name| name == parameter)
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "a mismatch analysis formed a {} contributor for '{parameter}', which is not \
                     one of the variables that scope's correlation matrix is over; this is an \
                     internal error",
                    scope.tag()
                ))
            })
    }
}

/// What each scope declares about its own variables.
pub(super) struct ScopeCorrelations {
    mismatch: Option<ScopeCorrelation>,
    process: Option<ScopeCorrelation>,
}

impl ScopeCorrelations {
    fn for_scope(&self, scope: DcMatchScope) -> Option<&ScopeCorrelation> {
        match scope {
            DcMatchScope::Mismatch => self.mismatch.as_ref(),
            DcMatchScope::Process => self.process.as_ref(),
        }
    }

    /// How many `correlate` statements of `scope` the variance applies.
    pub fn statements(&self, scope: DcMatchScope) -> usize {
        self.for_scope(scope)
            .map_or(0, |correlation| correlation.statements)
    }
}

/// Read one scope's `correlate` statements out of the design's statistics
/// plan, in the order the scope's contributions are formed.
///
/// `None` when the scope contributes nothing to this card, or when the design
/// declares no correlation for it — the uncorrelated path then runs untouched.
fn scope_correlation(
    netlist: &Netlist,
    scope: SpectreVariationScope,
    order: Vec<String>,
    matrix: Option<SpectreCorrelationMatrix>,
) -> Result<Option<ScopeCorrelation>, SimulationError> {
    if order.is_empty() {
        return Ok(None);
    }
    let Some(matrix) = matrix else {
        return Ok(None);
    };
    if matrix.values().len() != order.len() {
        return Err(SimulationError::Circuit(format!(
            "a mismatch analysis read a {} correlation matrix of {} variable(s) for a scope that \
             resolves {} standard deviation(s); this is an internal error",
            scope_tag(scope),
            matrix.values().len(),
            order.len()
        )));
    }
    Ok(Some(ScopeCorrelation {
        statements: netlist
            .spectre_statistics
            .correlations
            .iter()
            .filter(|correlation| correlation.scope == scope)
            .count(),
        order,
        matrix,
    }))
}

/// The statistical scope's own tag, for a diagnostic that names it.
fn scope_tag(scope: SpectreVariationScope) -> &'static str {
    match scope {
        SpectreVariationScope::Process => DcMatchScope::Process.tag(),
        SpectreVariationScope::Mismatch => DcMatchScope::Mismatch.tag(),
    }
}

#[cfg(test)]
mod tests;
