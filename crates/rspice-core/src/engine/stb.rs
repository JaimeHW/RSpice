//! STB (loop stability) analysis: true loop gain via Tian's method.
//!
//! The probe is a designated 0 V voltage source placed in the feedback loop
//! (the Spectre `stb` probe convention — its MNA branch already carries the
//! loop current). At every sweep frequency two small-signal solves run
//! against the same linearized matrix, with every other independent source
//! AC-dead:
//!
//! 1. **Voltage injection**: the probe branch drives a unit series voltage.
//! 2. **Current injection**: a unit current is injected into the probe's
//!    sense terminal.
//!
//! With `v` the sense-terminal voltage and `i` the probe branch current
//! (positive from the + terminal through the source), the loop gain follows
//! Tian, Visvanathan, Hantgan, Kundert, "Striving for Small-Signal
//! Stability", IEEE Circuits & Devices Magazine 17(1), Jan 2001:
//!
//! ```text
//! T = -1 / (1 - 1/(2*(i1*v2 - v1*i2) + v1 + i2))
//! ```
//!
//! implemented in the algebraically equivalent, singularity-free form
//! `T = D/(1 - D)` with `D = 2*(i1*v2 - v1*i2) + v1 + i2`. Unlike single
//! voltage injection, the combination is exact for arbitrary loading and
//! bidirectional transmission at the break, and is independent of the probe
//! orientation. The convention yields phase 0 at DC for a stable inverting
//! loop, so phase margin is `180 deg + arg T` at unity crossover — exactly
//! what `StbAnalyzer` extracts.

use super::progress::StudyProgress;
use super::{Engine, SimulationError};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::stb::{
    CircuitPoleEvidence, CircuitPoleFailure, StbAnalysisError, StbAnalyzer, StbConfig, StbResult,
};
use crate::{Complex64, Netlist, Value};

pub(super) mod loop_gain;

// A completed STB result deliberately retains both its primary sweep and the
// derived Bode/Nyquist records.  Resource accounting must charge the copies
// that remain reachable from `StbAnalysisResult`, not just the three primary
// frequency/complex-loop-gain scalars.
const STB_PRIMARY_VALUES_PER_POINT: usize = 3;
const STB_BODE_VALUES_PER_POINT: usize = 6;
const STB_NYQUIST_VALUES_PER_POINT: usize = 3;
// Two value/frequency pairs and the complex DC return ratio, including absent slots.
const STB_MARGIN_VALUES: usize = 6;
// Reserve the certificate/diagnostic slots even when the spectrum is unavailable.
const STB_CIRCUIT_POLE_VALUES: usize = 4;

fn stb_retained_result_value_count(
    point_count: usize,
    compute_nyquist: bool,
) -> Result<usize, StbAnalysisError> {
    let values_per_point = STB_PRIMARY_VALUES_PER_POINT
        + STB_BODE_VALUES_PER_POINT
        + if compute_nyquist {
            STB_NYQUIST_VALUES_PER_POINT
        } else {
            0
        };
    point_count
        .checked_mul(values_per_point)
        .and_then(|values| values.checked_add(STB_MARGIN_VALUES + STB_CIRCUIT_POLE_VALUES))
        .ok_or(StbAnalysisError::CapacityOverflow {
            object: "STB retained-result value count",
        })
}

fn map_stb_analysis_error(error: StbAnalysisError) -> SimulationError {
    match error {
        StbAnalysisError::Aborted => SimulationError::Aborted,
        StbAnalysisError::FrequencyGrid(error) => error.into_simulation_error("STB frequency grid"),
        StbAnalysisError::InvalidConfiguration(error) => {
            SimulationError::Circuit(format!("Invalid STB config: {error}"))
        }
        StbAnalysisError::Allocation {
            object,
            bytes,
            source,
            ..
        } => SimulationError::Allocation {
            object,
            bytes,
            source,
        },
        StbAnalysisError::InvalidSample { .. } | StbAnalysisError::CapacityOverflow { .. } => {
            SimulationError::Circuit(error.to_string())
        }
    }
}

fn try_reserve_stb_values<T>(
    values: &mut Vec<T>,
    requested: usize,
    object: &'static str,
) -> Result<(), SimulationError> {
    values
        .try_reserve_exact(requested)
        .map_err(|source| SimulationError::reserve_failed(&values, requested, object, source))
}

fn try_owned_probe_name(probe: &str) -> Result<String, SimulationError> {
    let mut owned = String::new();
    owned.try_reserve_exact(probe.len()).map_err(|source| {
        SimulationError::reserve_failed(&owned, probe.len(), "STB probe name", source)
    })?;
    owned.push_str(probe);
    Ok(owned)
}

/// STB analysis result: the Tian loop gain sweep plus extracted margins.
#[derive(Debug, Clone)]
pub struct StbAnalysisResult {
    /// Sweep frequencies (Hz)
    pub frequencies: Vec<Value>,
    /// Complex loop gain at each frequency
    pub loop_gains: Vec<Complex64>,
    /// Bode/Nyquist data and stability margins
    pub result: StbResult,
    /// Name of the probe voltage source
    pub probe_name: String,
}

impl StbAnalysisResult {
    /// All retained primary, derived and circuit-pole numeric values.
    pub fn retained_value_count(&self) -> usize {
        self.frequencies
            .len()
            .saturating_add(self.loop_gains.len().saturating_mul(2))
            .saturating_add(self.result.retained_value_count())
    }
}

impl Engine {
    /// Run loop-stability analysis at the probe source named in
    /// `config.probe_node`.
    ///
    /// The probe must be an existing voltage source with zero DC value: a
    /// nonzero value would mean the element biases the circuit and was
    /// almost certainly not meant as a probe. Any AC specification on the
    /// probe or on other independent sources is ignored — loop gain is a
    /// property of the linearized network, not of the stimuli.
    pub fn run_stb(
        &self,
        netlist: &Netlist,
        config: StbConfig,
    ) -> Result<StbAnalysisResult, SimulationError> {
        self.run_stb_with_abort(netlist, config, &NoAbort)
    }

    /// Cancellable form of [`Self::run_stb`].
    pub fn run_stb_with_abort(
        &self,
        netlist: &Netlist,
        config: StbConfig,
        abort: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        let steady_state = match config.carrier {
            crate::netlist::StbCarrier::OperatingPoint => None,
            crate::netlist::StbCarrier::HarmonicBalance => Some(("HB", ".HB")),
            crate::netlist::StbCarrier::Shooting => Some(("PSS", ".PSS")),
        };
        if let Some((from, card)) = steady_state {
            return Err(SimulationError::Circuit(format!(
                ".STB FROM={from} measures loop gain around the steady state of the {card} \
                 before it, which this route does not solve; run the card in a deck that has \
                 that {card}"
            )));
        }
        let progress = StudyProgress::new(abort)?;
        let setup = progress.stage(0.0, 0.15);
        let abort: &dyn AbortSignal = &setup;
        let StbSweep {
            probe_name,
            frequencies,
            mut loop_gains,
            mut prepared_result,
            retained_result_values,
        } = self.prepare_stb_sweep(&config, abort)?;

        let engine = self.resolved_for_netlist(netlist);
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        if circuit.num_nodes() == 0 {
            return Err(SimulationError::Circuit("Circuit has no nodes".to_string()));
        }
        // Refused before the probe is validated, as they always were; the bias
        // preparation below asks both again on the circuit it solves.
        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Stb)?;
        Self::ensure_supported_dynamic_charges(&circuit, "STB")?;

        let first = resolve_stb_probe(&circuit, &probe_name)?;
        let (node_pos, node_neg, br_ordinal) = (
            first.positive,
            first.negative,
            circuit.voltage_sources.branch_indices[first.source],
        );
        // Loop gain is independent of the probe orientation (Tian's method
        // is symmetric); measure at the + terminal by convention.
        let sense_node = node_pos;
        let pair = resolve_stb_pair(&circuit, &probe_name, &config)?.map(|(second, sign)| {
            (
                (
                    second.positive,
                    second.negative,
                    circuit.voltage_sources.branch_indices[second.source],
                ),
                sign,
            )
        });

        progress.report(0.15)?;
        let bias = progress.stage(0.15, 0.35);
        let abort: &dyn AbortSignal = &bias;
        let super::small_signal_bias::SmallSignalBias {
            mut circuit,
            matrix,
            bias: dc_solution,
        } = engine
            .prepare_small_signal_bias(
                netlist,
                Some(circuit),
                super::CapabilityAnalysis::Stb,
                1,
                super::small_signal_bias::BiasSource::OperatingPoint,
                abort,
            )?
            .with_ac_capacitor_currents(&engine, &frequencies, abort)?;

        let size = circuit.matrix_size();
        progress.report(0.35)?;
        let sweep = progress.stage(0.35, 0.95);
        let abort: &dyn AbortSignal = &sweep;
        let br = circuit.get_branch_matrix_index(br_ordinal);

        let mut ac_matrix = rspice_matrix::ComplexMatrix::from_real_structure(&matrix);
        let batched_value_count = size.checked_mul(2).ok_or_else(|| {
            map_stb_analysis_error(StbAnalysisError::CapacityOverflow {
                object: "STB batched solve workspace",
            })
        })?;
        let mut batched_rhs = Vec::new();
        try_reserve_stb_values(
            &mut batched_rhs,
            batched_value_count,
            "STB batched right-hand side",
        )?;
        batched_rhs.resize(batched_value_count, Complex64::new(0.0, 0.0));
        batched_rhs[br - 1] = Complex64::new(1.0, 0.0);
        batched_rhs[size + sense_node - 1] = Complex64::new(1.0, 0.0);
        // A pair drives its second probe with the loop's sign in both
        // experiments: opposite phase for the differential loop, in phase for
        // the common-mode loop.
        let pair_rows = pair.map(|((positive, negative, ordinal), sign)| {
            let rows = loop_gain::ProbeRows {
                positive: positive - 1,
                negative: negative - 1,
                branch: circuit.get_branch_matrix_index(ordinal) - 1,
            };
            batched_rhs[rows.branch] = Complex64::new(sign, 0.0);
            batched_rhs[size + rows.positive] = Complex64::new(sign, 0.0);
            (rows, sign)
        });
        let first_rows = loop_gain::ProbeRows {
            positive: sense_node - 1,
            negative: node_neg - 1,
            branch: br - 1,
        };
        let mut batched_solution = Vec::new();
        try_reserve_stb_values(
            &mut batched_solution,
            batched_value_count,
            "STB batched solution",
        )?;

        let mut evaluate = |freq: Value| -> Result<Complex64, SimulationError> {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let point = super::ac::SmallSignalFrequency::from_hz(freq);
            circuit.refuse_translated_transfers_at(point.omega)?;
            circuit
                .prepare_behavioral_small_signal_at_frequency(&dc_solution, freq)
                .map_err(SimulationError::Circuit)?;
            Self::try_fill_small_signal_matrix_with_vbic_delay_mode(
                &circuit,
                &mut ac_matrix,
                &dc_solution,
                point,
                super::ac::SmallSignalAnalysisKind::Ac,
                true,
                true,
            )?;

            // Both Tian experiments share the same factorization and run as
            // one batched triangular solve.
            ac_matrix
                .solve_many_into(&batched_rhs, 2, &mut batched_solution)
                .map_err(SimulationError::Solver)?;
            let sol_v = &batched_solution[..size];
            let sol_i = &batched_solution[size..];
            let kcl_row = |rows: &loop_gain::ProbeRows| {
                ac_matrix
                    .row_entries(rows.positive)
                    .map_err(SimulationError::Solver)
            };
            match &pair_rows {
                None => loop_gain::extract(kcl_row(&first_rows)?, sol_v, sol_i, &first_rows, abort),
                Some((second_rows, sign)) => loop_gain::extract_pair(
                    [
                        (kcl_row(&first_rows)?, &first_rows),
                        (kcl_row(second_rows)?, second_rows),
                    ],
                    sol_v,
                    sol_i,
                    *sign,
                    abort,
                ),
            }
        };
        // DC is a separate experiment at zero frequency. A pole or an
        // undefined frequency-dependent expression may prevent this optional
        // measurement while leaving every requested sweep point valid.
        let mut dc_warning = None;
        let dc_loop_gain = match evaluate(0.0) {
            Ok(gain) => Some(gain),
            Err(error @ SimulationError::Circuit(_))
            | Err(
                error @ SimulationError::Solver(
                    rspice_matrix::SolverError::SingularMatrix
                    | rspice_matrix::SolverError::Overflow
                    | rspice_matrix::SolverError::InaccurateSolution(_)
                    | rspice_matrix::SolverError::PivotGrowth,
                ),
            ) => {
                dc_warning = Some(format!("DC loop gain could not be measured: {error}"));
                None
            }
            Err(error) => return Err(error),
        };
        for (frequency_index, &freq) in frequencies.iter().enumerate() {
            loop_gains.push(evaluate(freq)?);
            progress
                .report(0.35 + 0.6 * (frequency_index + 1) as f64 / frequencies.len() as f64)?;
        }

        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }

        let retained_result_values = engine.refine_stb(
            &frequencies,
            &loop_gains,
            &mut prepared_result,
            retained_result_values,
            evaluate,
            abort,
        )?;

        let pole_stage = progress.stage(0.95, 0.975);
        let mut pole_limits = engine.config.resource_limits;
        // The sweep and its reserved Bode/Nyquist copies remain live throughout
        // extraction. Give the optional descriptor only the remaining budget.
        pole_limits.max_result_values = pole_limits
            .max_result_values
            .saturating_sub(retained_result_values);
        let circuit_poles = match Self::pole_spectrum_at_bias(
            &mut circuit,
            &matrix,
            &dc_solution,
            pole_limits,
            &pole_stage,
        ) {
            Ok(spectrum) => CircuitPoleEvidence::Available { spectrum },
            Err(SimulationError::UnsupportedCapability(error)) => {
                CircuitPoleEvidence::Unavailable {
                    cause: CircuitPoleFailure::Unsupported {
                        capability: error.capability.into(),
                        detail: error.detail,
                    },
                }
            }
            Err(SimulationError::ResourceLimit(mut error)) => {
                if error.resource == crate::ResourceKind::ResultValues {
                    error.requested = error.requested.saturating_add(retained_result_values);
                    error.limit = engine.config.resource_limits.max_result_values;
                }
                CircuitPoleEvidence::Unavailable {
                    cause: CircuitPoleFailure::ResourceLimit {
                        resource: error.resource.as_str().into(),
                        requested: error.requested,
                        limit: error.limit,
                    },
                }
            }
            Err(error @ SimulationError::Solver(rspice_matrix::SolverError::OutOfMemory)) => {
                return Err(error);
            }
            Err(SimulationError::Solver(error)) => CircuitPoleEvidence::Unavailable {
                cause: CircuitPoleFailure::Numerical {
                    detail: error.to_string(),
                },
            },
            Err(SimulationError::Circuit(detail)) => CircuitPoleEvidence::Unavailable {
                cause: CircuitPoleFailure::Numerical { detail },
            },
            // Cancellation and allocation failures remain terminal; they are
            // not missing mathematical evidence from an otherwise valid run.
            Err(error) => return Err(error),
        };
        progress.report(0.975)?;
        let projection = progress.stage(0.975, 0.99);
        let result = engine.complete_stb(
            config,
            StbSweep {
                probe_name,
                frequencies,
                loop_gains,
                prepared_result,
                retained_result_values,
            },
            StbEvidence {
                circuit_poles,
                dc_loop_gain,
                warnings: dc_warning.into_iter().collect(),
            },
            &projection,
        )?;
        progress.complete(result)
    }

    /// Everything a loop-gain sweep retains, sized and reserved before any
    /// circuit is built, so a hostile or unallocatable request cannot consume
    /// operating-point or frequency-solve work before it fails. The probe's
    /// name is read here too, in the order the checks have always run.
    pub(super) fn prepare_stb_sweep(
        &self,
        config: &StbConfig,
        abort: &dyn AbortSignal,
    ) -> Result<StbSweep, SimulationError> {
        let frequency_count = config
            .frequency_point_count()
            .map_err(|err| SimulationError::Circuit(format!("Invalid STB config: {err}")))?;
        let retained_result_values =
            stb_retained_result_value_count(frequency_count, config.compute_nyquist)
                .map_err(map_stb_analysis_error)?;
        self.ensure_result_values(retained_result_values)?;

        let probe_name = config
            .probe_node
            .as_deref()
            .ok_or_else(|| {
                SimulationError::Circuit(
                    "STB requires a probe: name a 0 V voltage source placed in the loop"
                        .to_string(),
                )
            })?
            .trim();
        if probe_name.is_empty() {
            return Err(SimulationError::Circuit(
                "STB probe name is empty".to_string(),
            ));
        }
        let probe_name = try_owned_probe_name(probe_name)?;

        let frequencies = config
            .try_frequency_points_with_abort(abort)
            .map_err(map_stb_analysis_error)?;
        if frequencies.len() != frequency_count {
            return Err(map_stb_analysis_error(StbAnalysisError::CapacityOverflow {
                object: "STB frequency grid",
            }));
        }
        let mut loop_gains = Vec::new();
        try_reserve_stb_values(&mut loop_gains, frequency_count, "STB loop-gain result")?;
        let prepared_result = StbResult::try_with_capacity(frequency_count, config.compute_nyquist)
            .map_err(map_stb_analysis_error)?;
        Ok(StbSweep {
            probe_name,
            frequencies,
            loop_gains,
            prepared_result,
            retained_result_values,
        })
    }

    /// Reuse the route's prepared linearization for extra measurements.
    /// Charge each retained frequency and complex ratio before solving.
    pub(super) fn refine_stb(
        &self,
        frequencies: &[Value],
        gains: &[Complex64],
        result: &mut StbResult,
        mut retained: usize,
        mut evaluate: impl FnMut(Value) -> Result<Complex64, SimulationError>,
        abort: &dyn AbortSignal,
    ) -> Result<usize, SimulationError> {
        use crate::analysis::stb::{NyquistPoint, refinement};
        let evidence = &mut result.margin_refinement;
        refinement::walk(
            frequencies.len(),
            |i| (frequencies[i], gains[i]),
            |frequency| {
                retained = retained
                    .checked_add(STB_NYQUIST_VALUES_PER_POINT)
                    .ok_or_else(|| {
                        map_stb_analysis_error(StbAnalysisError::CapacityOverflow {
                            object: "STB margin refinement",
                        })
                    })?;
                self.ensure_result_values(retained)?;
                evidence.try_reserve(1).map_err(|source| {
                    SimulationError::reserve_failed(evidence, 1, "STB margin refinement", source)
                })?;
                let gain = evaluate(frequency)?;
                evidence.push(NyquistPoint::from_loop_gain(gain, frequency));
                Ok(gain)
            },
            |_| {},
            map_stb_analysis_error,
            abort,
        )?;
        Ok(retained)
    }

    /// Bode, Nyquist and margins from a filled sweep, with the evidence the
    /// sweep's own route measured beside it, checked against the resource
    /// limits as one retained result.
    pub(super) fn complete_stb(
        &self,
        config: StbConfig,
        sweep: StbSweep,
        evidence: StbEvidence,
        projection: &dyn AbortSignal,
    ) -> Result<StbAnalysisResult, SimulationError> {
        let StbSweep {
            probe_name,
            frequencies,
            mut loop_gains,
            prepared_result,
            retained_result_values,
        } = sweep;
        let form = config.loop_gain;
        let analyzer = StbAnalyzer::new(config);
        let mut result = analyzer
            .analyze_preallocated_with_abort(&frequencies, &loop_gains, prepared_result, projection)
            .map_err(map_stb_analysis_error)?;
        result.circuit_poles = evidence.circuit_poles;
        result.margins.dc_loop_gain = evidence.dc_loop_gain;
        result.warnings.extend(evidence.warnings);
        // The margins are read off the return ratio; the loop gain is then
        // reported in the form the card names.
        if form == crate::netlist::StbLoopGain::Transmission {
            result.report_loop_transmission();
            for gain in &mut loop_gains {
                *gain = -*gain;
            }
        }

        self.ensure_result_values(
            retained_result_values.saturating_add(
                result
                    .circuit_poles
                    .retained_value_count()
                    .saturating_sub(STB_CIRCUIT_POLE_VALUES),
            ),
        )?;
        let diagnostic_bytes = result
            .warnings
            .iter()
            .fold(result.circuit_poles.diagnostic_bytes(), |total, warning| {
                total.saturating_add(warning.len())
            });
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ExternalDataBytes,
            diagnostic_bytes,
            self.config.resource_limits.max_external_data_bytes,
        )?;
        result
            .validate_with_abort(&self.config.resource_limits, projection)
            .map_err(map_stb_analysis_error)?;
        Ok(StbAnalysisResult {
            frequencies,
            loop_gains,
            result,
            probe_name,
        })
    }
}

/// A loop-gain sweep's retained vectors, reserved before its circuit is built.
pub(super) struct StbSweep {
    pub probe_name: String,
    pub frequencies: Vec<Value>,
    pub loop_gains: Vec<Complex64>,
    pub prepared_result: StbResult,
    pub retained_result_values: usize,
}

/// What a loop-gain route measured beside its sweep.
pub(super) struct StbEvidence {
    pub circuit_poles: CircuitPoleEvidence,
    pub dc_loop_gain: Option<Complex64>,
    pub warnings: Vec<String>,
}

/// Capability named on a periodic loop gain for why it carries no circuit
/// poles.
const PERIODIC_POLES_CAPABILITY: &str = "analysis.stb.periodic_circuit_poles";

/// Why a loop gain around a periodic steady state, smooth or switched,
/// carries no circuit poles.
pub(super) fn periodic_circuit_poles() -> CircuitPoleEvidence {
    CircuitPoleEvidence::Unavailable {
        cause: CircuitPoleFailure::Unsupported {
            capability: PERIODIC_POLES_CAPABILITY.to_string(),
            detail: "A periodically pumped loop has Floquet multipliers rather than poles, so \
                     the operating point's poles would not describe it."
                .to_string(),
        },
    }
}

/// A loop probe resolved against a built circuit: its voltage source's index
/// and its + and - terminal nodes, both circuit nodes.
#[derive(Debug, Clone, Copy)]
pub(super) struct ResolvedProbe {
    pub source: usize,
    pub positive: usize,
    pub negative: usize,
}

/// Each probe of a run, resolved and checked alike: a 0 V source with both
/// terminals on circuit nodes.
pub(super) fn resolve_stb_probe(
    circuit: &crate::circuit::CircuitData,
    probe_name: &str,
) -> Result<ResolvedProbe, SimulationError> {
    let probe_idx = circuit
        .voltage_sources
        .names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(probe_name))
        .ok_or_else(|| {
            SimulationError::Circuit(format!(
                "STB probe '{probe_name}' is not a voltage source in the circuit; \
                 insert a 0 V source in the loop and name it as the probe"
            ))
        })?;

    let dc_value = circuit.voltage_sources.dc_values[probe_idx];
    if dc_value != 0.0 {
        return Err(SimulationError::Circuit(format!(
            "STB probe '{probe_name}' has DC value {dc_value} V; the probe must be \
             a 0 V source so it only senses the loop"
        )));
    }

    let node_pos = circuit.voltage_sources.node_pos[probe_idx];
    let node_neg = circuit.voltage_sources.node_neg[probe_idx];
    if node_pos == 0 || node_neg == 0 {
        // With one terminal on the reference node the method is blind, not
        // merely inaccurate: the zero-volt probe shorts the current injection
        // straight to ground, so the second experiment carries no loop
        // information and the formula degenerates to T = 0 for any circuit.
        // Ground is the nodal reference, not a branch of the loop — there is
        // nothing to break there.
        return Err(SimulationError::Circuit(format!(
            "STB probe '{probe_name}' has a grounded terminal; place the probe in \
             series with the loop's signal path (both terminals on circuit nodes), \
             e.g. between the output and the feedback network"
        )));
    }

    Ok(ResolvedProbe {
        source: probe_idx,
        positive: node_pos,
        negative: node_neg,
    })
}

/// The second probe of a differential or common-mode pair, resolved as the
/// first is, with the sign it is driven with; `None` for one probe.
pub(super) fn resolve_stb_pair(
    circuit: &crate::circuit::CircuitData,
    probe_name: &str,
    config: &StbConfig,
) -> Result<Option<(ResolvedProbe, f64)>, SimulationError> {
    let Some((second, mode)) = &config.probe_pair else {
        return Ok(None);
    };
    let second = second.trim();
    if second.eq_ignore_ascii_case(probe_name) {
        return Err(SimulationError::Circuit(format!(
            "STB probe '{probe_name}' is named as its own second probe; a \
             differential loop is broken by two probes, one in each half"
        )));
    }
    Ok(Some((resolve_stb_probe(circuit, second)?, mode.sign())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::stb::StbSweepType;

    #[test]
    fn stb_projection_allocation_failure_keeps_object_and_allocator_cause() {
        use std::error::Error;
        let error = StbResult::try_with_capacity(usize::MAX, true).unwrap_err();
        let cause = error
            .source()
            .unwrap()
            .downcast_ref::<std::collections::TryReserveError>()
            .unwrap()
            .clone();
        let error = map_stb_analysis_error(error);
        assert_eq!(
            error.descriptor().code,
            crate::SimulationErrorCode::AllocationFailed
        );
        assert_eq!(
            error.descriptor().category,
            crate::SimulationErrorCategory::ResourceLimit
        );
        let SimulationError::Allocation {
            object,
            bytes,
            source,
        } = error
        else {
            panic!("STB projection allocation failure was reported as a circuit error");
        };
        assert_eq!(object, "STB Bode result");
        assert_eq!(
            bytes,
            usize::MAX,
            "a request past the address space saturates"
        );
        assert_eq!(source, cause);
    }

    #[test]
    fn stb_workspace_reservation_failure_preserves_existing_values_and_reuse() {
        let mut values = vec![Complex64::new(2.0, 3.0)];
        let error =
            try_reserve_stb_values(&mut values, usize::MAX, "STB test workspace").unwrap_err();
        assert_eq!(
            error.descriptor().code,
            crate::SimulationErrorCode::AllocationFailed
        );
        let SimulationError::Allocation {
            object,
            bytes,
            source,
        } = error
        else {
            panic!("STB workspace allocation failure was reported as a circuit error");
        };
        assert_eq!(object, "STB test workspace");
        assert_eq!(bytes, usize::MAX);
        let expected = Vec::<Complex64>::new()
            .try_reserve_exact(usize::MAX)
            .unwrap_err();
        assert_eq!(source, expected);
        assert_eq!(values, [Complex64::new(2.0, 3.0)]);
        try_reserve_stb_values(&mut values, 2, "STB test workspace").unwrap();
        values.push(Complex64::new(4.0, 5.0));
        assert_eq!(values, [Complex64::new(2.0, 3.0), Complex64::new(4.0, 5.0)]);
    }

    const RESOURCE_LIMIT_DECK: &str = "STB retained-result resource limit\n\
         EAMP out 0 in 0 10\n\
         VPROBE out fb 0\n\
         RF fb in 10k\n\
         RIN in 0 1k\n\
         .END\n";

    fn resource_limit_config(compute_nyquist: bool) -> StbConfig {
        StbConfig::new()
            .with_sweep(10.0, 1.0e3, 4)
            .with_sweep_type(StbSweepType::Linear)
            .with_probe("VPROBE")
            .with_nyquist(compute_nyquist)
    }

    fn engine_with_result_limit(limit: usize) -> Engine {
        let mut config = crate::engine::SimulationConfig::default();
        config.resource_limits.max_result_values = limit;
        Engine::new(config)
    }

    fn actual_retained_result_values(result: &StbAnalysisResult) -> usize {
        result
            .frequencies
            .len()
            .checked_add(
                result
                    .loop_gains
                    .len()
                    .checked_mul(2)
                    .expect("loop-gain shape"),
            )
            .and_then(|count| {
                count.checked_add(
                    result
                        .result
                        .bode_points
                        .len()
                        .checked_mul(6)
                        .expect("Bode shape"),
                )
            })
            .and_then(|count| {
                count.checked_add(
                    result
                        .result
                        .nyquist_points
                        .len()
                        .checked_mul(3)
                        .expect("Nyquist shape"),
                )
            })
            .and_then(|count| {
                count.checked_add(6 + result.result.circuit_poles.retained_value_count())
            })
            .expect("retained STB result shape")
    }

    #[test]
    fn stb_result_limit_accepts_the_exact_retained_value_count() {
        let netlist = Netlist::parse(RESOURCE_LIMIT_DECK).expect("STB resource deck parses");

        for compute_nyquist in [false, true] {
            let config = resource_limit_config(compute_nyquist);
            let point_count = config
                .frequency_point_count()
                .expect("valid STB point count");
            let exact_limit = stb_retained_result_value_count(point_count, compute_nyquist)
                .expect("small STB result shape is addressable");
            let result = engine_with_result_limit(exact_limit)
                .run_stb(&netlist, config)
                .expect("the exact retained-value limit must admit STB");

            assert_eq!(result.frequencies.len(), point_count);
            assert_eq!(result.loop_gains.len(), point_count);
            assert_eq!(result.result.bode_points.len(), point_count);
            assert_eq!(
                result.result.nyquist_points.len(),
                if compute_nyquist { point_count } else { 0 }
            );
            assert_eq!(actual_retained_result_values(&result), exact_limit);
            assert_eq!(result.retained_value_count(), exact_limit);
        }
    }

    #[test]
    fn stb_result_limit_rejects_one_value_below_before_circuit_work() {
        let netlist = Netlist::parse(RESOURCE_LIMIT_DECK).expect("STB resource deck parses");

        for compute_nyquist in [false, true] {
            let config = resource_limit_config(compute_nyquist);
            let point_count = config
                .frequency_point_count()
                .expect("valid STB point count");
            let requested = stb_retained_result_value_count(point_count, compute_nyquist)
                .expect("small STB result shape is addressable");
            let limit = requested - 1;
            let abort = crate::abort_signal::CountingAbort::new(usize::MAX);

            let error = engine_with_result_limit(limit)
                .run_stb_with_abort(&netlist, config, &abort)
                .expect_err("one value below the exact requirement must fail");

            assert!(matches!(
                error,
                SimulationError::ResourceLimit(resource)
                    if resource.resource == crate::resource::ResourceKind::ResultValues
                        && resource.requested == requested
                        && resource.limit == limit
            ));
            assert_eq!(
                abort.count(),
                1,
                "the result budget must fail after the entry abort check and before circuit construction"
            );
        }
    }

    #[test]
    fn stb_retained_result_count_is_exact_at_boundary_and_rejects_overflow() {
        for compute_nyquist in [false, true] {
            let values_per_point = if compute_nyquist { 12 } else { 9 };
            let fixed_values = STB_MARGIN_VALUES + STB_CIRCUIT_POLE_VALUES;
            let largest = (usize::MAX - fixed_values) / values_per_point;
            assert_eq!(
                stb_retained_result_value_count(largest, compute_nyquist),
                Ok(largest * values_per_point + fixed_values)
            );
            assert!(matches!(
                stb_retained_result_value_count(largest + 1, compute_nyquist),
                Err(StbAnalysisError::CapacityOverflow {
                    object: "STB retained-result value count"
                })
            ));
        }
    }

    #[test]
    fn stb_retained_result_overflow_fails_before_circuit_work() {
        let netlist = Netlist::parse(RESOURCE_LIMIT_DECK).expect("STB resource deck parses");
        let mut limits = crate::ResourceLimits::unlimited();
        limits.max_result_values = usize::MAX;
        let simulation_config = crate::engine::SimulationConfig {
            resource_limits: limits,
            ..Default::default()
        };
        let engine = Engine::new(simulation_config);
        let abort = crate::abort_signal::CountingAbort::new(usize::MAX);
        let error = engine
            .run_stb_with_abort(
                &netlist,
                StbConfig::new()
                    .with_sweep(1.0, 2.0, usize::MAX)
                    .with_sweep_type(StbSweepType::Linear)
                    .with_probe("VPROBE"),
                &abort,
            )
            .expect_err("overflowing retained STB shape must fail");

        assert!(matches!(
            error,
            SimulationError::Circuit(message)
                if message == "STB retained-result value count exceeds addressable capacity"
        ));
        assert_eq!(
            abort.count(),
            1,
            "retained shape must fail after entry cancellation and before circuit construction"
        );
    }

    #[test]
    fn stb_frequency_allocation_failure_precedes_circuit_work() {
        let netlist = Netlist::parse(RESOURCE_LIMIT_DECK).expect("STB resource deck parses");
        let simulation_config = crate::engine::SimulationConfig {
            resource_limits: crate::ResourceLimits::unlimited(),
            ..Default::default()
        };
        let engine = Engine::new(simulation_config);
        let point_count = isize::MAX as usize / std::mem::size_of::<Value>() + 1;
        let abort = crate::abort_signal::CountingAbort::new(usize::MAX);
        let error = engine
            .run_stb_with_abort(
                &netlist,
                StbConfig::new()
                    .with_sweep(1.0, 2.0, point_count)
                    .with_sweep_type(StbSweepType::Linear)
                    .with_probe("VPROBE")
                    .with_nyquist(false),
                &abort,
            )
            .expect_err("unallocatable STB frequency grid must fail");

        assert_eq!(
            error.descriptor().code,
            crate::SimulationErrorCode::AllocationFailed
        );
        let SimulationError::Allocation {
            object,
            bytes,
            source,
        } = error
        else {
            panic!("frequency-grid allocation failure lost its category");
        };
        assert_eq!(object, "frequency grid");
        assert_eq!(
            bytes,
            point_count.saturating_mul(std::mem::size_of::<Value>())
        );
        let expected = Vec::<Value>::new()
            .try_reserve_exact(point_count)
            .unwrap_err();
        assert_eq!(source, expected);
        assert_eq!(
            abort.count(),
            3,
            "allocation must fail during the pre-circuit frequency projection"
        );
    }

    #[test]
    fn stb_refreshes_frequency_dependent_behavioral_conductance() {
        let netlist = Netlist::parse_with_options(
            "live FREQ STB operator\n\
             .PARAM RUNTIME_R={FREQ}\n\
             EAMP out 0 in 0 10\n\
             VPROBE out fb 0\n\
             RF fb in {RUNTIME_R}\n\
             RIN in 0 1k\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..crate::netlist::NetlistParseOptions::default()
            },
        )
        .expect("frequency-dependent STB deck parses");
        let engine = Engine::new(
            crate::engine::SimulationConfig::default()
                .with_spice_dialect(crate::engine::SpiceDialect::Xyce),
        );
        let config = StbConfig::new()
            .with_sweep(10.0, 100.0, 2)
            .with_sweep_type(StbSweepType::Linear)
            .with_probe("VPROBE");
        let result = engine
            .run_stb(&netlist, config)
            .expect("frequency-dependent STB operators solve");
        assert_eq!(result.loop_gains.len(), 2);
        assert!(
            (result.loop_gains[0] - result.loop_gains[1]).norm() > 1.0e-3,
            "STB operator retained a stale FREQ conductance: {:?}",
            result.loop_gains
        );
    }
}
