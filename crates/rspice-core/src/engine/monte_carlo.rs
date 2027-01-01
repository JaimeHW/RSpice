use super::sensitivity::ReplayCapture;
use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::monte_carlo::{
    Distribution, MeanConfidenceMethod, MonteCarloResult, MonteCarloSampling, NOTHING_VARIES,
    VariableStatistics, VariedSpread, Xorshift128Plus, variation_summary,
};
use crate::netlist::{ElementKind, SourceSpec};
use crate::statistical_draws::{
    Draw, DrawDistribution, DrawKind, DrawOwner, DrawRecorder, DrawSpread, MonteCarloDraws,
    TrialDraws, VariedQuantity,
};
use crate::{Netlist, Value};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod part_tolerance_tests;
#[cfg(test)]
mod temperature_tests;

mod measurements;
pub use measurements::MonteCarloStudyConfig;
mod checkpoint;
pub use checkpoint::MonteCarloCheckpoint;

/// Optional retained outcomes and a commit hook for completed (including failed)
/// trials. A missing row is unfinished, while a present None is a failed trial.
type RestoreTrial<'a, T> = dyn Fn(usize) -> Option<Option<T>> + Sync + 'a;
type CommitTrial<'a, T> = dyn Fn(usize, &Option<T>) -> Result<(), SimulationError> + Sync + 'a;

/// What a batch of trials gave.
struct TrialOutcomes<T> {
    /// Each trial's outcome, in trial order.
    outcomes: Vec<Option<T>>,
    sampling: MonteCarloSampling,
    draws: Option<MonteCarloDraws>,
    /// What varied from trial to trial, in words.
    varied: Vec<VariedSpread>,
}

struct MonteCarloTrialJournal<'a, T> {
    restore: &'a RestoreTrial<'a, T>,
    commit: &'a CommitTrial<'a, T>,
}
mod written_spreads;
use written_spreads::WrittenSpreads;
pub use written_spreads::{GenericSpread, SettledSpreads, monte_carlo_deck_trial_seed};

/// Sampling inputs shared by voltage and named-measurement studies.
/// Trial indices are zero based and retain their original seed/stream identity.
#[derive(Debug, Clone)]
pub struct MonteCarloRunConfig<'a> {
    pub first_trial: usize,
    pub num_runs: usize,
    pub seed: u64,
    /// The spread of the circuit's plain parameters, where they vary.
    pub distribution: Distribution,
    /// Whether they vary beside the spreads the circuit writes.
    pub generic_spread: GenericSpread,
    /// The parameters to vary; naming one asks for the generic spread.
    pub parameter_filter: Option<&'a [String]>,
    pub environment: Option<&'a MonteCarloEnvironment>,
    /// What the trials vary, where the study they belong to settled it.
    pub settled: Option<SettledSpreads>,
}

impl<'a> MonteCarloRunConfig<'a> {
    /// The study a `.MC` card asks for, drawn from `seed`.
    #[must_use]
    pub fn from_card(card: &'a crate::netlist::MonteCarloCommand, seed: u64) -> Self {
        Self {
            first_trial: card.first_trial,
            num_runs: card.runs,
            seed,
            distribution: card.into(),
            generic_spread: GenericSpread::of_card(card),
            parameter_filter: (!card.params.is_empty()).then_some(card.params.as_slice()),
            environment: None,
            settled: None,
        }
    }
}

/// Exact operating environment applied to every Monte Carlo trial after any
/// parameter-driven source reparse.
#[derive(Debug, Clone, PartialEq)]
pub struct MonteCarloEnvironment {
    pub temperature_celsius: Value,
    pub supply_voltage: Option<Value>,
    pub nominal_supply_voltage: Option<Value>,
    /// Exact independent voltage-source instance names that form the supply
    /// domain. A voltage corner is never inferred from circuit topology: bias,
    /// reference, and stimulus sources may also be ground referenced.
    pub supply_source_names: Vec<String>,
}

/// Scale only the explicitly bound independent DC supply sources.
///
/// Selection is resolved completely before mutation so a stale binding cannot
/// leave a partially scaled circuit.
pub fn apply_supply_voltage_scale_with_abort(
    netlist: &mut Netlist,
    supply: Value,
    nominal: Value,
    source_names: &[String],
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::from_abort(abort));
    }
    if !supply.is_finite() || supply <= 0.0 {
        return Err(SimulationError::Circuit(
            "Corner voltage must be a positive finite value".to_owned(),
        ));
    }
    if !nominal.is_finite() || nominal <= 0.0 {
        return Err(SimulationError::Circuit(
            "Corner nominal voltage must be a positive finite value".to_owned(),
        ));
    }
    if source_names.is_empty() {
        return Err(SimulationError::Circuit(
            "Supply scaling requires at least one explicitly bound independent voltage source"
                .to_owned(),
        ));
    }
    let mut normalized = std::collections::BTreeSet::new();
    let mut candidates = Vec::with_capacity(source_names.len());
    for source_name in source_names {
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        let trimmed = source_name.trim();
        if trimmed.is_empty()
            || trimmed != source_name
            || trimmed.chars().any(char::is_control)
            || !normalized.insert(trimmed.to_ascii_lowercase())
        {
            return Err(SimulationError::Circuit(format!(
                "Supply source binding {source_name:?} is empty, malformed, or duplicated"
            )));
        }
        let Some((index, element)) = netlist
            .elements
            .iter()
            .enumerate()
            .find(|(_, element)| element.name.eq_ignore_ascii_case(trimmed))
        else {
            return Err(SimulationError::Circuit(format!(
                "Bound supply source {trimmed:?} is not present in the executable netlist"
            )));
        };
        match &element.kind {
            ElementKind::VoltageSource(spec) if scalable_dc_value(spec).is_some() => {
                candidates.push(index);
            }
            ElementKind::VoltageSource(_) => {
                return Err(SimulationError::Circuit(format!(
                    "Bound supply source {trimmed:?} has no scalable independent DC value"
                )));
            }
            _ => {
                return Err(SimulationError::Circuit(format!(
                    "Bound supply source {trimmed:?} is not an independent voltage source"
                )));
            }
        }
    }
    let scale = supply / nominal;
    for index in candidates {
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        let ElementKind::VoltageSource(spec) = &mut netlist.elements[index].kind else {
            continue;
        };
        if let Some(dc) = scalable_dc_value(spec) {
            Engine::set_source_dc_value(spec, dc * scale)?;
        }
    }
    Ok(())
}

/// A parameter the sampler varies, as a trial records it: a relative spread
/// is stated in the parameter's unit, and in percent as the author gave it.
fn parameter_quantity(
    name: &str,
    nominal: Value,
    distribution: Distribution,
    kind: DrawKind,
) -> VariedQuantity {
    let (distribution, relative, spread) = match distribution {
        Distribution::Gaussian { sigma } => (
            DrawDistribution::Gaussian,
            sigma,
            DrawSpread::StandardDeviation(sigma * nominal.abs()),
        ),
        Distribution::Uniform { tolerance } => (
            DrawDistribution::Uniform,
            tolerance,
            DrawSpread::HalfRange(tolerance * nominal.abs()),
        ),
        Distribution::WorstCase { tolerance } => (
            DrawDistribution::TwoPoint,
            tolerance,
            DrawSpread::HalfRange(tolerance * nominal.abs()),
        ),
    };
    VariedQuantity {
        parameter: name.to_owned(),
        owner: DrawOwner::Global,
        kind,
        distribution,
        spread,
        percent: Some(relative * 100.0),
        relative: false,
        nominal,
    }
}

/// Say once for a study what varies in it, or that nothing does.
fn say_what_varies(varied: &[VariedSpread]) {
    if varied.is_empty() {
        if crate::log_scope::first_saying(NOTHING_VARIES) {
            log::warn!("{NOTHING_VARIES}");
        }
        return;
    }
    for line in variation_summary(varied) {
        let line = format!("Varied from trial to trial: {line}");
        if crate::log_scope::first_saying(&line) {
            log::info!("{line}");
        }
    }
}

/// The name of the streams a study draws from: the source's random
/// functions, a Spectre statistics block, the model cards' `DEV` and `LOT`
/// spreads, and the generic spread of the circuit's parameters.
fn sampling_policy(
    functions: bool,
    spectre: bool,
    tolerances: bool,
    parameters: bool,
) -> &'static str {
    match (functions, spectre, tolerances, parameters) {
        (true, false, false, false) => "deck-expressions-splitmix64-v1",
        (true, true, false, false) => "deck-expressions-and-spectre-coordinate-v1",
        (false, true, false, false) => "spectre-coordinate-splitmix64-v1",
        (false, false, true, false) => "model-tolerances-splitmix64-v1",
        (false, false, false, _) => "parameter-xoroshiro128plus-2018-v1",
        _ => "deck-spreads-and-parameters-combined-v1",
    }
}

fn scalable_dc_value(spec: &SourceSpec) -> Option<Value> {
    match spec {
        SourceSpec::Dc(value) => Some(*value),
        SourceSpec::DcAc { dc_value, .. } => Some(*dc_value),
        _ => None,
    }
}

impl Engine {
    /// Run Monte Carlo analysis
    ///
    /// Every trial redraws the spreads the circuit writes and its devices
    /// use. A circuit that writes none has its parameters varied by a
    /// Gaussian of 1 %.
    pub fn run_monte_carlo(
        &self,
        netlist: &Netlist,
        num_runs: usize,
        seed: u64,
    ) -> Result<MonteCarloResult, SimulationError> {
        let options = MonteCarloRunConfig {
            first_trial: 0,
            num_runs,
            seed,
            distribution: Distribution::Gaussian { sigma: 0.01 },
            generic_spread: GenericSpread::WhereNoneIsWritten,
            parameter_filter: None,
            environment: None,
            settled: None,
        };
        self.run_monte_carlo_voltages_with_abort(netlist, &options, &NoAbort)
    }

    /// Run Monte Carlo analysis with configurable distribution and parameter filter.
    ///
    /// The distribution varies the circuit's plain parameters, beside the
    /// spreads the circuit writes itself. It selects defined, finite, real,
    /// nonzero parameters; without a filter, each of them independently.
    /// A selected parameter may have no influence on the circuit output.
    pub fn run_monte_carlo_with_options(
        &self,
        netlist: &Netlist,
        num_runs: usize,
        seed: u64,
        distribution: Distribution,
        parameter_filter: Option<&[String]>,
    ) -> Result<MonteCarloResult, SimulationError> {
        self.run_monte_carlo_with_options_and_abort(
            netlist,
            num_runs,
            seed,
            distribution,
            parameter_filter,
            &NoAbort,
        )
    }

    /// Run Monte Carlo analysis with cooperative cancellation during deck
    /// generation and independent operating-point solves.
    pub fn run_monte_carlo_with_options_and_abort(
        &self,
        netlist: &Netlist,
        num_runs: usize,
        seed: u64,
        distribution: Distribution,
        parameter_filter: Option<&[String]>,
        abort: &dyn AbortSignal,
    ) -> Result<MonteCarloResult, SimulationError> {
        self.run_monte_carlo_with_options_environment_and_abort(
            netlist,
            num_runs,
            seed,
            distribution,
            parameter_filter,
            None,
            abort,
        )
    }

    /// Run Monte Carlo under one exact operating environment. Parameter
    /// perturbation reparses the authored source per trial, so the environment
    /// is deliberately applied after that reparse and before each solve.
    // The two thinner entry points above delegate here, and both are called
    // from crates outside this package; bundling the run would change their
    // public signatures too.
    #[allow(clippy::too_many_arguments)]
    pub fn run_monte_carlo_with_options_environment_and_abort(
        &self,
        netlist: &Netlist,
        num_runs: usize,
        seed: u64,
        distribution: Distribution,
        parameter_filter: Option<&[String]>,
        environment: Option<MonteCarloEnvironment>,
        abort: &dyn AbortSignal,
    ) -> Result<MonteCarloResult, SimulationError> {
        let options = MonteCarloRunConfig {
            first_trial: 0,
            num_runs,
            seed,
            distribution,
            generic_spread: GenericSpread::Requested,
            parameter_filter,
            environment: environment.as_ref(),
            settled: None,
        };
        self.run_monte_carlo_voltages_with_abort(netlist, &options, abort)
    }

    /// Run a contiguous batch, preserving original sample identities.
    /// Earlier parameter-stream draws are advanced without solving their circuits.
    pub fn run_monte_carlo_voltages_with_abort(
        &self,
        netlist: &Netlist,
        options: &MonteCarloRunConfig<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<MonteCarloResult, SimulationError> {
        let num_runs = options.num_runs;
        let trials = self.run_monte_carlo_trials_with_abort(
            netlist,
            options,
            abort,
            |engine, trial, _, abort| {
                let result = engine.run_dc_op_with_abort(trial, abort)?;
                let excluded = (1..result.node_names.len())
                    .filter(|&node| result.event_only_node_kind(node).is_some())
                    .collect();
                Ok((result.node_voltages, result.node_names, excluded))
            },
        )?;
        let successful_trial_indices = trials
            .outcomes
            .iter()
            .enumerate()
            .filter_map(|(index, outcome)| outcome.as_ref().map(|_| options.first_trial + index))
            .collect();
        let mut result = self.monte_carlo_result_from_observed_trials(
            trials.outcomes.into_iter().flatten(),
            num_runs,
        )?;
        result.successful_trial_indices = Some(successful_trial_indices);
        result.sampling = Some(trials.sampling);
        result.draws = trials.draws;
        result.varied = Some(trials.varied);
        result.compute_mean_confidence(
            95.0,
            MeanConfidenceMethod::StudentT,
            self.config.resource_limits,
            abort,
        )?;
        Ok(result)
    }

    /// Materialize each circuit once, then let its evaluator run the complete
    /// analysis and prerequisite chain against that same statistical draw.
    fn run_monte_carlo_trials_with_abort<T: Send, F>(
        &self,
        netlist: &Netlist,
        options: &MonteCarloRunConfig<'_>,
        abort: &dyn AbortSignal,
        evaluate: F,
    ) -> Result<TrialOutcomes<T>, SimulationError>
    where
        F: Fn(&Engine, &Netlist, usize, &dyn AbortSignal) -> Result<T, SimulationError> + Sync,
    {
        self.run_monte_carlo_trials_journaled_with_abort(netlist, options, abort, None, evaluate)
    }

    fn run_monte_carlo_trials_journaled_with_abort<T: Send, F>(
        &self,
        netlist: &Netlist,
        options: &MonteCarloRunConfig<'_>,
        abort: &dyn AbortSignal,
        journal: Option<MonteCarloTrialJournal<'_, T>>,
        evaluate: F,
    ) -> Result<TrialOutcomes<T>, SimulationError>
    where
        F: Fn(&Engine, &Netlist, usize, &dyn AbortSignal) -> Result<T, SimulationError> + Sync,
    {
        let MonteCarloRunConfig {
            first_trial,
            num_runs,
            seed,
            distribution,
            generic_spread,
            parameter_filter,
            environment,
            settled,
        } = *options;
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        self.ensure_valid_configuration()?;
        if num_runs == 0 {
            return Err(SimulationError::Circuit(
                "Monte Carlo requires at least one run".to_string(),
            ));
        }
        first_trial.checked_add(num_runs).ok_or_else(|| {
            SimulationError::Circuit(
                "Monte Carlo trial range overflows the supported index range".into(),
            )
        })?;
        self.ensure_batch_runs(num_runs)?;

        // Supply scaling still occurs once per trial.
        let temperature_netlist = self.deck_at_temperature(netlist, environment, abort)?;
        let netlist = temperature_netlist.as_deref().unwrap_or(netlist);
        let normalized_filter: Option<HashSet<String>> = parameter_filter.and_then(|params| {
            let normalized: HashSet<String> = params
                .iter()
                .map(|p| p.trim().to_ascii_uppercase())
                .filter(|p| !p.is_empty())
                .collect();
            if normalized.is_empty() {
                None
            } else {
                Some(normalized)
            }
        });
        // What the circuit writes varies in every trial. Its plain parameters
        // vary beside it where the study asks, and alone where it writes
        // nothing.
        let settled = settled
            // Which parameters are plain is not settled beforehand.
            .filter(|settled| !settled.parameters || normalized_filter.is_some());
        let written = match settled {
            Some(settled) => WrittenSpreads::settled(netlist, settled),
            None => self.written_spreads(netlist, abort)?,
        };
        let has_spectre_statistics = !netlist.spectre_statistics.variations.is_empty();
        let varies_parameters = match settled {
            Some(settled) => settled.parameters,
            None => {
                generic_spread == GenericSpread::Requested
                    || normalized_filter.is_some()
                    || !written.any()
            }
        };
        let worst_case = matches!(distribution, Distribution::WorstCase { .. });
        if varies_parameters {
            distribution.validate()?;
        }

        let mut all_eligible_params: Vec<(String, Value)> = if !varies_parameters {
            Vec::new()
        } else {
            netlist
                .params
                .all_params()
                .into_iter()
                .filter(|(name, value)| {
                    // A run temperature installs TEMP, TEMPER and VT together.
                    // Only an explicit TEMP draw may move that coordinate.
                    // An ordinary .param VT (or TNOM) still owns its own draw.
                    if matches!(name.as_str(), "TEMP" | "TEMPER" | "VT" | "TNOM")
                        && netlist.params.is_temperature_default(name)
                        && (name != "TNOM" || normalized_filter.is_none())
                    {
                        return false;
                    }
                    value.is_finite()
                        && value.abs() > 0.0
                        && netlist
                            .params
                            .get_complex(name)
                            .is_some_and(|value| value.im == 0.0)
                })
                .collect()
        };
        // A TC-only device can consume the run temperature without ever
        // asking the parser to install TEMP. An explicit draw starts at the
        // actual operating temperature in either case.
        if environment.is_none()
            && normalized_filter
                .as_ref()
                .is_some_and(|filter| filter.contains("TEMP"))
            && netlist.params.is_temperature_default("TEMP")
        {
            let nominal = self.resolved_temperature_celsius(netlist);
            if nominal.is_finite() && nominal != 0.0 {
                all_eligible_params.push(("TEMP".into(), nominal));
            }
        }
        // A parameter with a spread of its own varies by that one alone, a
        // part's by its .TOLERANCE line. A worst-case study pushes each part
        // to an end of its stated band.
        let part_tolerances = &netlist.options.part_tolerances;
        all_eligible_params.retain(|(name, _)| !written.carries(&name.to_ascii_uppercase()));
        all_eligible_params.sort_by(|a, b| a.0.cmp(&b.0));
        let mut part_draws = Vec::with_capacity(part_tolerances.len());
        for tolerance in part_tolerances.iter().filter(|t| t.relative > 0.0) {
            let nominal = if tolerance.parameter == "TEMP" && environment.is_some() {
                return Err(SimulationError::Circuit(
                    ".TOLERANCE TEMP cannot vary a fixed Monte Carlo environment temperature"
                        .into(),
                ));
            } else if tolerance.parameter == "TEMP" && netlist.params.is_temperature_default("TEMP")
            {
                self.resolved_temperature_celsius(netlist)
            } else {
                netlist
                    .params
                    .get_complex(&tolerance.parameter)
                    .filter(|value| value.im == 0.0 && value.re.is_finite())
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            ".TOLERANCE names {}, which is not a real parameter of this circuit",
                            tolerance.parameter
                        ))
                    })?
                    .re
            };
            let part_distribution = match tolerance.distribution {
                _ if worst_case => Distribution::WorstCase {
                    tolerance: tolerance.relative,
                },
                crate::netlist::PartToleranceDistribution::Gaussian { sigmas } => {
                    Distribution::Gaussian {
                        sigma: tolerance.relative / sigmas,
                    }
                }
                crate::netlist::PartToleranceDistribution::Uniform => Distribution::Uniform {
                    tolerance: tolerance.relative,
                },
            };
            part_distribution.validate()?;
            part_draws.push((tolerance.parameter.clone(), nominal, part_distribution));
        }

        if let Some(filter) = &normalized_filter {
            let available: HashSet<String> = all_eligible_params
                .iter()
                .map(|(name, _)| name.clone())
                .collect();
            let mut unknown: Vec<String> = filter
                .iter()
                .filter(|name| !available.contains(*name))
                .cloned()
                .collect();
            unknown.sort();
            if let Some(refusal) = unknown.iter().find_map(|name| written.refusal(name)) {
                return Err(SimulationError::Circuit(refusal));
            }
            if !unknown.is_empty() {
                return Err(SimulationError::Circuit(format!(
                    "Monte Carlo parameter(s) not defined or not eligible: {}",
                    unknown.join(", ")
                )));
            }
        }

        let shared_params: Vec<(String, Value)> = all_eligible_params
            .into_iter()
            .filter(|(name, _)| {
                normalized_filter
                    .as_ref()
                    .map(|filter| filter.contains(name))
                    .unwrap_or(true)
            })
            .collect();

        if normalized_filter.is_some() && shared_params.is_empty() {
            return Err(SimulationError::Circuit(
                "Monte Carlo parameter filter did not match any eligible parameters".to_string(),
            ));
        }
        // The shared parameters vary with the process; the rest by their
        // parts' own tolerances.
        let shared_count = shared_params.len();
        let monte_params: Vec<(String, Value, Distribution)> = shared_params
            .into_iter()
            .map(|(name, nominal)| (name, nominal, distribution))
            .chain(part_draws)
            .collect();
        let parts: HashMap<_, _> = part_tolerances
            .iter()
            .map(|part| (part.parameter.as_str(), part))
            .collect();
        let parameter_quantities: Vec<_> = monte_params
            .iter()
            .enumerate()
            .map(|(position, (name, nominal, distribution))| {
                let quantity = parameter_quantity(
                    name,
                    *nominal,
                    *distribution,
                    if position < shared_count {
                        DrawKind::Process
                    } else {
                        DrawKind::Tolerance
                    },
                );
                match parts.get(name.as_str()) {
                    Some(part) => part.recorded_quantity(quantity),
                    None => (quantity, 1.0),
                }
            })
            .collect();

        // Phase 1 (serial): draw every run's compact variation vector from
        // the seeded stream. Sampling order remains byte-identical across
        // worker counts, but full netlists are no longer cloned and retained
        // for every run. Each worker materializes one deck immediately before
        // its solve and drops it immediately afterward.
        let mut rng = Xorshift128Plus::new(seed);
        let mut run_variations = if monte_params.is_empty() {
            Vec::new()
        } else {
            Vec::with_capacity(num_runs)
        };
        if !monte_params.is_empty() {
            self.ensure_result_shape(num_runs, monte_params.len())?;
            // Replaying a shared stream must include rejected Box-Muller draws.
            // Advance precisely as the original batch did; retain and solve only
            // the requested range. Cancellation/deadlines also cover this phase.
            for _run in 0..first_trial {
                for (_, nominal, distribution) in &monte_params {
                    if abort.is_aborted() {
                        return Err(SimulationError::from_abort(abort));
                    }
                    distribution.sample(&mut rng, *nominal);
                }
            }
            for _run in 0..num_runs {
                if abort.is_aborted() {
                    return Err(SimulationError::from_abort(abort));
                }
                let variations: Vec<Value> = monte_params
                    .iter()
                    .map(|(_, nominal, distribution)| distribution.sample(&mut rng, *nominal))
                    .collect();
                run_variations.push(variations);
            }
        }

        let inherited_statistical_axes = netlist
            .spectre_statistical_coordinate
            .as_ref()
            .map(|coordinate| coordinate.axes.clone())
            .unwrap_or_default();
        let temperature_column = monte_params.iter().position(|(name, _, _)| name == "TEMP");
        let physical_temperature = |offset: usize| {
            environment
                .map(|point| point.temperature_celsius)
                .or_else(|| temperature_column.map(|column| run_variations[offset][column]))
        };
        let materialize_run =
            |offset: usize| -> Result<std::borrow::Cow<'_, Netlist>, SimulationError> {
                use std::borrow::Cow;
                let run_index = first_trial + offset;
                let mut trial = Cow::Borrowed(netlist);
                // One reading of the source takes both what its random
                // functions draw and what the parameters are set to.
                if written.redraws_source || !monte_params.is_empty() {
                    let overrides: Vec<(String, Value)> = monte_params
                        .iter()
                        .zip(run_variations.get(offset).into_iter().flatten())
                        .map(|((name, _, _), value)| (name.clone(), *value))
                        .collect();
                    let (statistical_mode, seed) = if written.redraws_source {
                        (
                            Some(crate::netlist::StatisticalParamMode::Sample),
                            Some(monte_carlo_deck_trial_seed(seed, run_index)),
                        )
                    } else {
                        (None, None)
                    };
                    trial = Cow::Owned(
                        Self::replay_parameter_overrides_with_seed(
                            netlist,
                            &overrides,
                            ReplayCapture {
                                temperature: self.replay_temperature(netlist, None),
                                statistical_mode,
                                ..ReplayCapture::default()
                            },
                            seed,
                            self.config.resource_limits,
                            abort,
                        )?
                        .0,
                    );
                }
                // Apply the supply only after the last replay, including part tolerances.
                if let Some(environment) = environment {
                    Self::apply_monte_carlo_environment(trial.to_mut(), environment, abort)?;
                }
                if has_spectre_statistics {
                    let temperature_celsius = physical_temperature(offset)
                        .unwrap_or_else(|| self.resolved_temperature_celsius(&trial));
                    trial.to_mut().spectre_statistical_coordinate =
                        Some(crate::netlist::SpectreStatisticalCoordinate {
                            seed,
                            monte_carlo_run: run_index as u64,
                            temperature_celsius,
                            axes: inherited_statistical_axes.clone(),
                            sampling: Default::default(),
                        });
                }
                if !written.tolerances.is_empty() {
                    trial.to_mut().tolerance_trial = Some(crate::netlist::ToleranceTrial {
                        seed,
                        run: run_index as u64,
                        sampling: Default::default(),
                        device: true,
                        lot: true,
                        ends: worst_case,
                    });
                }
                Ok(trial)
            };

        // Phase 2 (parallel): solve the independent runs across worker
        // threads, each with its own engine. Index-addressed slots keep
        // results in run order, so statistics match a serial sweep exactly;
        // failed runs are skipped just as before.
        // None retains the identity of a failed solve or measurement.
        type RunOutcome<T> = Result<Option<T>, SimulationError>;
        let trial_draws = std::sync::Mutex::new(Vec::<(usize, TrialDraws)>::new());
        // One trial is the run itself, and says what it is doing; of several,
        // the study counts them.
        let counted = num_runs > 1;
        let trial_signal = super::progress::PartSignal::member(abort);
        let evaluate_run = |engine: &Engine, offset: usize| -> RunOutcome<T> {
            let index = first_trial + offset;
            // Serial or on a worker, a sample's lines and notices say which
            // sample raised them.
            let _sample =
                crate::log_scope::enter_member(index as u64, || format!("sample {}", index + 1));
            // The trial records what it draws: the sampler's parameters here,
            // the deck's statistics as its circuit is parsed and built.
            let recorder = DrawRecorder::new();
            let _recording = recorder.install();
            if let Some(values) = run_variations.get(offset) {
                for ((quantity, scale), value) in parameter_quantities.iter().zip(values) {
                    crate::statistical_draws::record(|| Draw {
                        quantity: quantity.clone(),
                        value: *value * scale,
                    });
                }
            }
            let keep_draws = || {
                trial_draws
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((index, recorder.take()));
            };
            // A trial restored from the journal is not built again, so it
            // keeps only what the sampler drew for it.
            if let Some(outcome) = journal
                .as_ref()
                .and_then(|journal| (journal.restore)(index))
            {
                keep_draws();
                return Ok(outcome);
            }
            let trial = materialize_run(offset)?;
            let selected = physical_temperature(offset)
                .map(|celsius| engine.temperature_point_engine(&trial, celsius))
                .transpose()?;
            let outcome = evaluate(
                selected.as_ref().unwrap_or(engine),
                &trial,
                index,
                if counted { &trial_signal } else { abort },
            );
            keep_draws();
            let outcome = match outcome {
                Ok(values) => Some(values),
                Err(error @ SimulationError::Aborted)
                | Err(error @ SimulationError::TimeLimitExceeded)
                | Err(error @ SimulationError::ResourceLimit(_))
                | Err(error @ SimulationError::Configuration(_)) => return Err(error),
                Err(_) => None,
            };
            if let Some(journal) = &journal {
                (journal.commit)(index, &outcome)?;
            }
            Ok(outcome)
        };

        let done = std::sync::Mutex::new(0_usize);
        let trial_done = || {
            if counted {
                let mut done = done
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *done += 1;
                abort.observe_phase(crate::abort_signal::EnginePhase::Trials {
                    done: *done,
                    trials: num_runs,
                });
            }
        };
        if counted {
            abort.observe_phase(crate::abort_signal::EnginePhase::Trials {
                done: 0,
                trials: num_runs,
            });
        }

        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(self.config.resource_limits.max_parallel_workers)
            .min(num_runs.max(1));
        let mut run_outcomes: Vec<RunOutcome<T>> = Vec::new();
        if workers <= 1 {
            for run_index in 0..num_runs {
                if abort.is_aborted() {
                    return Err(SimulationError::from_abort(abort));
                }
                run_outcomes.push(Ok(evaluate_run(self, run_index)
                    .map_err(|error| error.with_abort_reason(abort))?));
                trial_done();
            }
        } else {
            use std::sync::Mutex;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            let next = AtomicUsize::new(0);
            let stopped = AtomicBool::new(false);
            let slots: Vec<Mutex<Option<RunOutcome<T>>>> =
                (0..num_runs).map(|_| Mutex::new(None)).collect();
            let mut worker_config = self.config().clone();
            // Independent Monte Carlo runs already consume the complete
            // worker budget. Keep each child engine serial so the selected
            // analysis and its prerequisites cannot multiply the thread count.
            worker_config.resource_limits.max_parallel_workers = 1;
            // A worker's lines and notices belong to the run that spawned it.
            let log_scope = crate::log_scope::capture();

            std::thread::scope(|scope| {
                let (next, stopped, slots, log_scope, evaluate_run, trial_done) = (
                    &next,
                    &stopped,
                    &slots,
                    &log_scope,
                    &evaluate_run,
                    &trial_done,
                );
                for _ in 0..workers {
                    // Retain the run's override precedence and diagnostic sinks.
                    let engine = self.try_sweep_engine(worker_config.clone(), None)?;
                    scope.spawn(move || {
                        let _log_scope = crate::log_scope::enter(log_scope.clone());
                        // The run's Stop reaches a Verilog-A loop on this thread too.
                        super::with_loop_abort(abort, || {
                            loop {
                                if stopped.load(Ordering::Acquire) || abort.is_aborted() {
                                    break;
                                }
                                let index = next.fetch_add(1, Ordering::SeqCst);
                                if index >= num_runs {
                                    break;
                                }
                                let outcome = evaluate_run(&engine, index);
                                let fatal = outcome.is_err();
                                *slots[index].lock().expect("mc slot") = Some(outcome);
                                if fatal {
                                    stopped.store(true, Ordering::Release);
                                    break;
                                }
                                trial_done();
                            }
                        })
                    });
                }
                Ok::<_, SimulationError>(())
            })?;

            run_outcomes = slots
                .into_iter()
                .filter_map(|slot| slot.into_inner().expect("mc slot lock"))
                .collect();
        }

        // A fatal outcome stops scheduling immediately. Unstarted parallel
        // slots are absent; preserve the recorded error before aggregating.
        let run_outcomes = run_outcomes
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.with_abort_reason(abort))?;
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }

        let draws = MonteCarloDraws::from_trials(
            trial_draws
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut varied = written.in_words(netlist, &draws.quantities, worst_case);
        varied.extend(
            parameter_quantities
                .iter()
                .zip(&monte_params)
                .enumerate()
                .filter(|(position, ((quantity, _), (name, _, _)))| {
                    quantity.spread.value() != 0.0
                        && (*position < shared_count || written.uses_part(name))
                })
                .map(|(_, ((quantity, _), _))| VariedSpread::of_quantity(quantity, worst_case)),
        );
        if options.settled.is_none() {
            say_what_varies(&varied);
        }
        Ok(TrialOutcomes {
            outcomes: run_outcomes,
            sampling: MonteCarloSampling {
                first_trial,
                seed,
                policy: sampling_policy(
                    written.redraws_source,
                    has_spectre_statistics,
                    !written.tolerances.is_empty(),
                    !monte_params.is_empty(),
                ),
            },
            draws: (!draws.quantities.is_empty()).then_some(draws),
            varied,
        })
    }

    /// `netlist` read at the temperature its trials solve at, where that is
    /// another reading. Temperature participates in parameters, model
    /// expressions and source conditionals, so it is resolved before nominal
    /// values are sampled or statistical expressions replayed.
    fn deck_at_temperature(
        &self,
        netlist: &Netlist,
        environment: Option<&MonteCarloEnvironment>,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Box<Netlist>>, SimulationError> {
        match environment {
            Some(point) => self
                .step_temperature_netlist(netlist, point.temperature_celsius, abort)
                .map(|(deck, _)| Some(Box::new(deck))),
            None => self.statistical_deck(netlist, abort),
        }
    }

    fn apply_monte_carlo_environment(
        netlist: &mut Netlist,
        environment: &MonteCarloEnvironment,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::from_abort(abort));
        }
        if !environment.temperature_celsius.is_finite()
            || crate::constants::celsius_to_kelvin(environment.temperature_celsius) <= 0.0
        {
            return Err(SimulationError::Circuit(
                "Monte Carlo environment temperature must be finite and above absolute zero"
                    .to_owned(),
            ));
        }
        netlist.options.temp = Some(environment.temperature_celsius);
        match (
            environment.supply_voltage,
            environment.nominal_supply_voltage,
        ) {
            (Some(supply), Some(nominal)) => {
                apply_supply_voltage_scale_with_abort(
                    netlist,
                    supply,
                    nominal,
                    &environment.supply_source_names,
                    abort,
                )?;
            }
            (None, None) => {}
            _ => {
                return Err(SimulationError::Circuit(
                    "Monte Carlo environment supply and nominal voltage must be provided together"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Aggregate the converged trials into the reported distribution.
    ///
    /// Both Monte Carlo drivers reach this. They differ only in how a trial's
    /// deck is produced — one perturbs eligible parameter values numerically,
    /// the other redraws the deck's own statistical expressions from a fresh
    /// seed — so what a reported mean, sigma, or histogram means has one owner
    /// rather than one per driver.
    ///
    /// `requested_runs` is the number of trials asked for, which is what makes
    /// the failure count and the all-converged flag answerable here.
    ///
    /// Event-domain placeholder rows are excluded: the third tuple member
    /// contains original MNA node indices with no analog voltage. Keeping the
    /// full basis preserves numeric aliases of analog nodes.
    pub fn monte_carlo_result_from_observed_trials(
        &self,
        trials: impl IntoIterator<Item = (Vec<Value>, Vec<String>, Vec<usize>)>,
        requested_runs: usize,
    ) -> Result<MonteCarloResult, SimulationError> {
        if requested_runs == 0 {
            return Err(SimulationError::Circuit(
                "Monte Carlo requires at least one requested trial".to_owned(),
            ));
        }
        self.ensure_batch_runs(requested_runs)?;
        let mut results = Vec::new();
        let mut first_node_names: Option<Vec<String>> = None;
        let mut excluded_nodes: Option<HashSet<usize>> = None;
        let mut retained_values = 0usize;
        for (trial_index, (node_voltages, node_names, excluded)) in trials.into_iter().enumerate() {
            if trial_index >= requested_runs {
                return Err(SimulationError::Circuit(
                    "Monte Carlo returned more converged trials than requested".to_owned(),
                ));
            }
            if node_names.is_empty() || node_names.len() != node_voltages.len() {
                return Err(SimulationError::Circuit(format!(
                    "Monte Carlo trial {} returned {} node names for {} voltages",
                    trial_index + 1,
                    node_names.len(),
                    node_voltages.len()
                )));
            }
            let excluded: HashSet<_> = excluded.into_iter().collect();
            if excluded
                .iter()
                .any(|&node| node == 0 || node >= node_names.len())
            {
                return Err(SimulationError::Circuit(
                    "Monte Carlo event-only node index is outside the solved basis".into(),
                ));
            }
            if excluded_nodes
                .as_ref()
                .is_some_and(|expected| *expected != excluded)
            {
                return Err(SimulationError::Circuit(
                    "Monte Carlo trial changed its analog observation basis".into(),
                ));
            }
            if excluded_nodes.is_none() {
                excluded_nodes = Some(excluded);
            }
            if node_voltages.iter().any(|value| !value.is_finite()) {
                return Err(SimulationError::Circuit(format!(
                    "Monte Carlo trial {} returned a non-finite node voltage",
                    trial_index + 1
                )));
            }
            let mut normalized_names = std::collections::HashSet::with_capacity(node_names.len());
            if node_names.iter().any(|name| {
                let normalized = name.trim().to_ascii_uppercase();
                normalized.is_empty() || !normalized_names.insert(normalized)
            }) {
                return Err(SimulationError::Circuit(format!(
                    "Monte Carlo trial {} returned an empty or duplicate node identity",
                    trial_index + 1
                )));
            }
            if let Some(reference_names) = &first_node_names {
                if node_names.len() != reference_names.len()
                    || node_names
                        .iter()
                        .zip(reference_names)
                        .any(|(actual, expected)| !actual.eq_ignore_ascii_case(expected))
                {
                    return Err(SimulationError::Circuit(format!(
                        "Monte Carlo trial {} changed the solved node basis",
                        trial_index + 1
                    )));
                }
            } else {
                first_node_names = Some(node_names);
            }
            retained_values = retained_values.saturating_add(node_voltages.len());
            self.ensure_result_values(retained_values)?;
            results.push(node_voltages);
        }
        // Compute statistics for each non-ground node.
        // node_voltages[0] is always ground.
        let max_node_id = results
            .first()
            .map(|r| r.len().saturating_sub(1))
            .unwrap_or(0);
        let mut variables: HashMap<String, VariableStatistics> = HashMap::new();
        let mut output_values = 0usize;

        let variable_value_count = |statistics: &VariableStatistics| {
            statistics
                .samples
                .len()
                .saturating_add(statistics.histogram.len())
                .saturating_add(statistics.bin_edges.len())
                .saturating_add(4)
        };

        // Authored identities own their labels, including numeric node names.
        // An internal node index is only a compatibility alias when no actual
        // node has that name.
        let node_names = first_node_names.as_deref().unwrap_or_default();
        let authored_names: HashSet<_> = node_names
            .iter()
            .map(|name| format!("V({})", name.to_ascii_uppercase()))
            .collect();
        for node_id in 1..=max_node_id {
            if excluded_nodes
                .as_ref()
                .is_some_and(|excluded| excluded.contains(&node_id))
            {
                continue;
            }
            let samples: Vec<Value> = results.iter().map(|result| result[node_id]).collect();

            if !samples.is_empty() {
                let named_key = format!("V({})", node_names[node_id]);
                let stats = VariableStatistics::from_samples(&named_key, samples, 20);
                output_values = output_values.saturating_add(variable_value_count(&stats));
                self.ensure_result_values(retained_values.saturating_add(output_values))?;
                let numeric_name = format!("V({node_id})");
                if !authored_names.contains(&numeric_name) {
                    output_values = output_values.saturating_add(variable_value_count(&stats));
                    self.ensure_result_values(retained_values.saturating_add(output_values))?;
                    let mut alias_stats = stats.clone();
                    alias_stats.name.clone_from(&numeric_name);
                    variables.insert(numeric_name, alias_stats);
                }
                variables.insert(named_key, stats);
            }
        }

        Ok(MonteCarloResult {
            successful_trial_indices: None,
            num_runs: requested_runs,
            variables,
            all_converged: results.len() == requested_runs,
            num_failures: requested_runs - results.len(),
            sampling: None,
            confidence: None,
            draws: None,
            varied: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimulationConfig;
    use crate::abort_signal::NoAbort;

    fn dc_sources(netlist: &Netlist) -> Vec<Value> {
        netlist
            .elements
            .iter()
            .filter_map(|element| match &element.kind {
                ElementKind::VoltageSource(spec) => scalable_dc_value(spec),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn supply_scaling_changes_only_explicitly_bound_sources() {
        let mut netlist =
            Netlist::parse("scale\nVDD vdd 0 1\nVFLOAT a b 3\nR1 vdd 0 1k\nR2 a b 1k\n.end\n")
                .expect("deck parses");

        apply_supply_voltage_scale_with_abort(
            &mut netlist,
            2.0,
            1.0,
            &["VDD".to_owned()],
            &NoAbort,
        )
        .expect("scale applies");

        assert_eq!(dc_sources(&netlist), vec![2.0, 3.0]);
    }

    #[test]
    fn supply_scaling_supports_explicit_floating_supply_domains() {
        let mut netlist = Netlist::parse("scale\nV1 a b 1\nV2 c d 3\nR1 a b 1k\nR2 c d 1k\n.end\n")
            .expect("deck parses");

        apply_supply_voltage_scale_with_abort(
            &mut netlist,
            0.5,
            1.0,
            &["V1".to_owned(), "V2".to_owned()],
            &NoAbort,
        )
        .expect("bound scale applies");

        assert_eq!(dc_sources(&netlist), vec![0.5, 1.5]);
    }

    #[test]
    fn supply_scaling_refuses_an_unbound_or_stale_domain_without_mutation() {
        let mut netlist =
            Netlist::parse("scale\nVDD vdd 0 1\nVBIAS bias 0 0.5\n.end\n").expect("deck parses");
        let original = dc_sources(&netlist);

        let error = apply_supply_voltage_scale_with_abort(
            &mut netlist,
            0.9,
            1.0,
            &["VMISSING".to_owned()],
            &NoAbort,
        )
        .expect_err("stale binding is refused");

        assert!(error.to_string().contains("VMISSING"));
        assert_eq!(dc_sources(&netlist), original);
    }

    #[test]
    fn supply_scaling_preserves_typed_abort() {
        let mut netlist =
            Netlist::parse("scale\nV1 a 0 1\nR1 a 0 1k\n.end\n").expect("deck parses");

        assert!(matches!(
            apply_supply_voltage_scale_with_abort(
                &mut netlist,
                2.0,
                1.0,
                &["VDD".to_owned()],
                &crate::abort_signal::ImmediateAbort,
            ),
            Err(SimulationError::Aborted)
        ));
    }

    /// A sample logs into the run that started it, labelled with its number,
    /// whether a worker thread solves it or the run's own thread does.
    #[test]
    fn every_sample_executes_in_the_run_scope_at_its_own_point() {
        let deck = Netlist::parse("scoped divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n")
            .expect("divider parses");
        for workers in [1, 4] {
            let mut config = SimulationConfig::default();
            config.resource_limits.max_parallel_workers = workers;
            let _run = crate::log_scope::enter(Some(crate::log_scope::LogScope::new(
                std::sync::Arc::new("this run"),
            )));
            let options = MonteCarloRunConfig {
                first_trial: 2,
                num_runs: 6,
                seed: 7,
                distribution: Distribution::Gaussian { sigma: 0.01 },
                generic_spread: GenericSpread::Requested,
                parameter_filter: None,
                environment: None,
                settled: None,
            };
            let trials = Engine::new(config)
                .run_monte_carlo_trials_with_abort(&deck, &options, &NoAbort, |_, _, _, _| {
                    let scope = crate::log_scope::capture().expect("a sample runs in the run");
                    let owner = scope.owner().downcast_ref::<&str>().copied();
                    Ok((owner, scope.point().map(str::to_owned)))
                })
                .expect("the trials run");
            let seen: Vec<_> = trials.outcomes.into_iter().flatten().collect();
            let expected: Vec<_> = (3..=8)
                .map(|sample| (Some("this run"), Some(format!("sample {sample}"))))
                .collect();
            assert_eq!(seen, expected, "{workers} workers");
            assert_eq!(
                crate::log_scope::capture().and_then(|scope| scope.point().map(str::to_owned)),
                None,
                "a sample's label does not outlive the sample"
            );
        }
    }

    /// A compiler finding a sample reports reaches the run's handler once,
    /// whether a worker thread solves the sample or the run's own thread does.
    #[cfg(feature = "veriloga")]
    #[test]
    fn every_sample_reports_compiler_findings_to_the_run() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let deck = Netlist::parse("findings divider\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n")
            .expect("divider parses");
        let finding = rspice_veriloga::SourceCompileDiagnostic {
            severity: rspice_veriloga::CompileDiagnosticSeverity::Warning,
            phase: rspice_veriloga::CompileDiagnosticPhase::Semantic,
            code: "VA-SEM-NO-EFFECT-SYSTEM-TASK".into(),
            message: "task is discarded".into(),
            path: Some("model.va".into()),
            byte_start: Some(0),
            byte_end: Some(1),
            line: Some(1),
            column: Some(1),
        };
        for workers in [1, 4] {
            let mut config = SimulationConfig::default();
            config.resource_limits.max_parallel_workers = workers;
            let notified = Arc::new(AtomicUsize::new(0));
            let engine = Engine::new(config).with_compiler_diagnostic_handler({
                let notified = Arc::clone(&notified);
                move |_| {
                    notified.fetch_add(1, Ordering::Relaxed);
                }
            });
            let options = MonteCarloRunConfig {
                first_trial: 0,
                num_runs: 6,
                seed: 7,
                distribution: Distribution::Gaussian { sigma: 0.01 },
                generic_spread: GenericSpread::Requested,
                parameter_filter: None,
                environment: None,
                settled: None,
            };
            engine
                .run_monte_carlo_trials_with_abort(&deck, &options, &NoAbort, |engine, _, _, _| {
                    engine.record_compiler_diagnostics(std::slice::from_ref(&finding));
                    Ok(())
                })
                .expect("the trials run");
            assert_eq!(notified.load(Ordering::Relaxed), 1, "{workers} workers");
            assert_eq!(
                engine.compiler_diagnostics(),
                vec![finding.clone()],
                "{workers} workers"
            );
        }
    }

    #[test]
    fn native_spectre_monte_carlo_is_seeded_and_parallel_order_independent() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "rtop".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("100".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let deck = Netlist::parse(&format!(
            "native Spectre Monte Carlo\n.param rtop=1k\n.RSPICE_SPECTRE_STAT {}\nV1 in 0 1\nR1 in out {{rtop}}\nR2 out 0 1k\n.end\n",
            plan.encode_internal()
        ))
        .expect("statistical divider parses");

        let mut serial_config = SimulationConfig::default();
        serial_config.resource_limits.max_parallel_workers = 1;
        let mut parallel_config = serial_config.clone();
        parallel_config.resource_limits.max_parallel_workers = 4;
        let serial = Engine::new(serial_config)
            .run_monte_carlo(&deck, 24, 0x1234_5678)
            .expect("serial Monte Carlo converges");
        let replay = Engine::new(parallel_config.clone())
            .run_monte_carlo(&deck, 24, 0x1234_5678)
            .expect("parallel Monte Carlo converges");
        let mut unrelated = deck.clone();
        unrelated.params.set("UNRELATED_NOMINAL", 999.0);
        let unrelated_replay = Engine::new(parallel_config.clone())
            .run_monte_carlo(&unrelated, 24, 0x1234_5678)
            .expect("unrelated nominal parameter does not alter the run coordinate");
        let mut outer_axis_one = deck.clone();
        outer_axis_one.spectre_statistical_coordinate =
            Some(crate::netlist::SpectreStatisticalCoordinate {
                axes: vec![("outer_step".into(), 1.0)],
                ..Default::default()
            });
        let mut outer_axis_two = outer_axis_one.clone();
        outer_axis_two
            .spectre_statistical_coordinate
            .as_mut()
            .expect("outer coordinate exists")
            .axes[0]
            .1 = 2.0;
        let axis_one = Engine::new(parallel_config.clone())
            .run_monte_carlo(&outer_axis_one, 24, 0x1234_5678)
            .expect("first composed outer coordinate converges");
        let axis_two = Engine::new(parallel_config.clone())
            .run_monte_carlo(&outer_axis_two, 24, 0x1234_5678)
            .expect("second composed outer coordinate converges");
        let changed_seed = Engine::new(parallel_config)
            .run_monte_carlo(&deck, 24, 0x1234_5679)
            .expect("changed-seed Monte Carlo converges");

        let bits = |result: &MonteCarloResult| {
            result
                .variables
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("V(out)"))
                .expect("named output node is reported")
                .1
                .samples
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(serial.num_runs, 24);
        assert_eq!(serial.num_failures, 0);
        assert_eq!(bits(&serial), bits(&replay));
        assert_eq!(bits(&serial), bits(&unrelated_replay));
        assert_ne!(bits(&axis_one), bits(&axis_two));
        assert_ne!(bits(&serial), bits(&changed_seed));
    }
}
