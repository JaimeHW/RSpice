//! `.ACMATCH`: the spread device mismatch puts on an AC response, frequency
//! by frequency, with ranked contributors.
//!
//! # What is computed
//!
//! The variables are `.DCMATCH`'s: the same `statistics` block, the same
//! moments, the same per-instance mismatch scopes and design-wide process
//! scope, and the same declared correlation. For each variable the analysis
//! displaces it by one standard deviation each way, solves the AC sweep at
//! both displaced designs, and takes the complex central difference
//! `c_i(f) = (H(p_i + sigma_i) - H(p_i - sigma_i)) / 2` — `dH/dp_i * sigma_i`
//! to first order, with `.DCMATCH`'s own step and for its reason: the
//! linearization that matters is the one at the working scale.
//!
//! Each displaced design is a full elaboration followed by its own operating
//! point and AC solve, so a variable that moves the bias moves the
//! small-signal model with it. That is what makes the analysis agree with
//! `.DCMATCH` at low frequency: there a contribution is the derivative of the
//! DC contribution with respect to the source the AC stimulus drives.
//!
//! At every frequency the contributions are split along and across the
//! nominal response, and each part's variance is `.DCMATCH`'s quadratic form
//! `c^T R c` over the variables drawn together. The two parts give the spreads
//! of the magnitude and the phase; their sum is the variance of the complex
//! deviation, and each contributor's share of that sum is its Euler
//! allocation, which does not depend on the split.

use super::dcmatch::moments::{Allocation, Member, allocate};
use super::dcmatch::{
    MismatchProbe, MismatchReport, MismatchScopes, StudyVariable, validate_report,
};
use super::{Engine, SimulationError};
use crate::abort_signal::AbortSignal;
use crate::analysis::acmatch::{AcMatchContributor, AcMatchPoint, AcMatchResult};
use crate::analysis::sensitivity::AcSensitivityOutput;
use crate::netlist::AcMatchCard;
use crate::{Complex64, Netlist, Value};
use rspice_veriloga_runtime::arithmetic::ScaledValue;

/// The card a refusal of `.ACMATCH` names.
const CARD: &str = ".ACMATCH";

impl Engine {
    /// Cost is two AC sweeps, each with its own operating point, per
    /// `(instance, variable)` mismatch pair and per process variable.
    pub fn run_ac_match_with_abort(
        &self,
        netlist: &Netlist,
        card: &AcMatchCard,
        abort: &dyn AbortSignal,
    ) -> Result<AcMatchResult, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let report = &card.report;
        validate_report(
            CARD,
            &MismatchReport {
                mismatch: report.mismatch,
                process: report.process,
                threshold: report.threshold,
                sigma_multiplier: report.sigma_multiplier,
            },
        )?;
        // The sweep is `.AC`'s, so a grid `.AC` refuses is refused here in
        // `.AC`'s words, before anything is solved.
        let frequencies = crate::analysis::ac::try_ac_sweep_frequencies_bounded_with_abort(
            card.variation,
            card.points,
            card.start_freq,
            card.stop_freq,
            self.config.resource_limits.max_result_values,
            abort,
        )
        .map_err(|error| error.into_simulation_error(".ACMATCH sweep"))?;
        let study = self.mismatch_study(
            netlist,
            CARD,
            MismatchScopes {
                mismatch: report.mismatch,
                process: report.process,
            },
            report.moments,
            abort,
        )?;
        let candidate_count = study.variables.len();
        self.ensure_result_values(AcMatchResult::value_count(
            frequencies.len(),
            candidate_count,
        ))?;
        let mut contributions: Vec<Vec<Complex64>> = Vec::new();
        contributions
            .try_reserve_exact(candidate_count)
            .map_err(|source| {
                SimulationError::reserve_failed(
                    &contributions,
                    candidate_count,
                    "AC mismatch contributors",
                    source,
                )
            })?;
        let probe = MismatchProbe {
            node: &report.output_node,
            reference: report.reference_node.as_deref(),
            is_current: report.output_is_current,
        };
        let label = probe.label();
        let output = self.resolve_mismatch_probe(&study.base, &probe, CARD, abort)?;
        let nominal = self.ac_match_response(&study.base, &output, &label, &frequencies, abort)?;

        for variable in &study.variables {
            let response = |value: Value| {
                self.ac_match_response(
                    &variable.displaced(&study.base, value),
                    &output,
                    &label,
                    &frequencies,
                    abort,
                )
                .map_err(|error| {
                    variable.displacement_error(CARD, "re-solve the AC response", error)
                })
            };
            let (upper, lower, half_span) = variable.probe_points(CARD)?;
            let up = response(upper)?;
            let down = response(lower)?;
            contributions.push(central_difference(variable, half_span, &up, &down)?);
        }
        if contributions
            .iter()
            .flatten()
            .all(|contribution| *contribution == Complex64::new(0.0, 0.0))
        {
            return Err(SimulationError::Circuit(format!(
                "{CARD} found nothing that varies {label}: no statistical variable this design \
                 declares moves its AC response at any frequency of the sweep"
            )));
        }
        log::debug!(
            "{CARD} {label}: {candidate_count} contributor(s) over {} frequencies, {} AC sweeps",
            frequencies.len(),
            candidate_count.saturating_mul(2).saturating_add(1)
        );
        assemble(
            report.sigma_multiplier,
            report.threshold,
            report.contributor_limit,
            label,
            &frequencies,
            &nominal,
            &study.variables,
            contributions,
            &study.correlations,
            abort,
        )
    }

    /// The probe's AC response over the sweep, every point at its own
    /// frequency.
    fn ac_match_response(
        &self,
        netlist: &Netlist,
        output: &AcSensitivityOutput,
        label: &str,
        frequencies: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, SimulationError> {
        let results = self.run_ac_with_abort(netlist, frequencies, abort)?;
        if let AcSensitivityOutput::BranchCurrent(element) = output
            && !results.first().is_some_and(|point| {
                point
                    .branch_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(element))
            })
        {
            return Err(SimulationError::Circuit(format!(
                "{CARD} output {label} names no element that carries an AC branch current in \
                 this design"
            )));
        }
        Self::ac_sensitivity_outputs(&results, output, frequencies, abort)
    }
}

/// Scale the complex secant by the requested standard deviation. Form the
/// whole ratio before rounding so a small component survives rescaling.
fn central_difference(
    variable: &StudyVariable,
    half_span: Value,
    up: &[Complex64],
    down: &[Complex64],
) -> Result<Vec<Complex64>, SimulationError> {
    let component = |up: Value, down: Value| {
        rspice_veriloga_runtime::arithmetic::sum_products_ratio(
            [(up, variable.sigma), (-down, variable.sigma)].into_iter(),
            [(2.0, half_span)].into_iter(),
        )
        .ok()
        .filter(|v| v.is_finite() && (*v != 0.0 || up == down))
        .ok_or_else(|| SimulationError::Circuit(format!(
            "{CARD} {} variable '{}' of '{}' displaces the AC response beyond finite representable precision",
            variable.scope.tag(), variable.parameter, variable.instance
        )))
    };
    up.iter()
        .zip(down)
        .map(|(up, down)| {
            Ok(Complex64::new(
                component(up.re, down.re)?,
                component(up.im, down.im)?,
            ))
        })
        .collect()
}

/// A finite binary64 value of an extended-range quantity, or a refusal that
/// names it.
fn finite(quantity: &str, value: ScaledValue) -> Result<Value, SimulationError> {
    let result = value.binary64();
    if !result.is_finite() || (result == 0.0 && !value.is_zero()) {
        return Err(SimulationError::Circuit(format!(
            "{CARD} {quantity} exceeds finite representable precision"
        )));
    }
    Ok(result)
}

/// Form each frequency's spreads and shares, then rank, threshold and trim
/// the contributors as the card asks.
#[allow(clippy::too_many_arguments)]
fn assemble(
    sigma_multiplier: Value,
    threshold: Value,
    contributor_limit: usize,
    output: String,
    frequencies: &[Value],
    nominal: &[Complex64],
    variables: &[StudyVariable],
    mut contributions: Vec<Vec<Complex64>>,
    correlations: &super::dcmatch::ScopeCorrelations,
    abort: &dyn AbortSignal,
) -> Result<AcMatchResult, SimulationError> {
    let members = variables
        .iter()
        .map(|variable| Member {
            scope: variable.scope,
            instance: &variable.instance,
            parameter: &variable.parameter,
        })
        .collect::<Vec<_>>();
    let count = members.len();
    let mut shares = vec![vec![0.0; frequencies.len()]; count];
    let mut along = vec![0.0; count];
    let mut across = vec![0.0; count];
    let mut points = Vec::with_capacity(frequencies.len());
    for (index, (&frequency, &response)) in frequencies.iter().zip(nominal).enumerate() {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let magnitude = response.norm();
        // The unit phasor of the nominal response. A zero response has no
        // direction; the real axis then serves, and only the deviation,
        // which does not depend on the axis, is reported.
        let direction = if magnitude > 0.0 && magnitude.is_finite() {
            response / magnitude
        } else {
            Complex64::new(1.0, 0.0)
        };
        for (row, contribution) in contributions.iter().enumerate() {
            let turned = contribution[index] * direction.conj();
            along[row] = turned.re;
            across[row] = turned.im;
        }
        let in_phase = allocate(&members, &along, correlations, abort)?;
        let quadrature = allocate(&members, &across, correlations, abort)?;
        let total = |allocation: &Allocation| allocation.mismatch.plus(allocation.process);
        let magnitude_variance = total(&in_phase);
        let quadrature_variance = total(&quadrature);
        let deviation_variance = magnitude_variance.plus(quadrature_variance);
        if !deviation_variance.is_zero() {
            for (row, share) in shares.iter_mut().enumerate() {
                share[index] = finite(
                    "variance share",
                    in_phase.members[row]
                        .plus(quadrature.members[row])
                        .divide(deviation_variance),
                )?;
            }
        }
        let sigma_deviation = finite("deviation sigma", deviation_variance.sqrt())?;
        finite(
            "quoted sigma",
            ScaledValue::new(sigma_multiplier).multiply(ScaledValue::new(sigma_deviation)),
        )?;
        // Magnitude and phase are first-order quantities, so they are stated
        // only where the response is larger than its own spread. Below that
        // the linearized phase spread would exceed a radian and the phase can
        // turn a full circle, so neither number describes the population.
        let (sigma_magnitude, sigma_phase_degrees) =
            if magnitude.is_finite() && magnitude > sigma_deviation {
                let phase = quadrature_variance
                    .sqrt()
                    .divide(ScaledValue::new(magnitude))
                    .multiply(ScaledValue::new(180.0 / std::f64::consts::PI))
                    .binary64();
                (
                    Some(finite("magnitude sigma", magnitude_variance.sqrt())?),
                    phase.is_finite().then_some(phase),
                )
            } else {
                (None, None)
            };
        points.push(AcMatchPoint {
            frequency,
            nominal: response,
            sigma_deviation,
            sigma_magnitude,
            sigma_phase_degrees,
        });
    }

    let peak = |row: usize| {
        shares[row]
            .iter()
            .fold(0.0, |peak: Value, share| peak.max(share.abs()))
    };
    let mut order = (0..count).collect::<Vec<_>>();
    order.sort_by(|&left, &right| {
        peak(right)
            .total_cmp(&peak(left))
            .then_with(|| members[left].scope.tag().cmp(members[right].scope.tag()))
            .then_with(|| members[left].instance.cmp(members[right].instance))
            .then_with(|| members[left].parameter.cmp(members[right].parameter))
    });
    order.retain(|&row| peak(row) >= threshold);
    if contributor_limit > 0 {
        order.truncate(contributor_limit);
    }
    let contributors = order
        .into_iter()
        .map(|row| AcMatchContributor {
            instance: variables[row].instance.clone(),
            parameter: variables[row].parameter.clone(),
            scope: variables[row].scope,
            sigma_parameter: variables[row].sigma,
            contributions: std::mem::take(&mut contributions[row]),
            shares: std::mem::take(&mut shares[row]),
        })
        .collect();
    Ok(AcMatchResult {
        output,
        sigma_multiplier,
        points,
        contributors,
        evaluated_contributors: count,
        applied_correlations_mismatch: correlations
            .statements(crate::analysis::dcmatch::DcMatchScope::Mismatch),
        applied_correlations_process: correlations
            .statements(crate::analysis::dcmatch::DcMatchScope::Process),
    })
}

#[cfg(test)]
mod tests;
