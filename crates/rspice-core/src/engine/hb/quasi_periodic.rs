//! Netlist execution and retained independent-phase operating points.
mod autonomous;
mod bindings;
mod envelope;
pub use autonomous::{QpssOscillator, QpssOscillatorSeed};
pub use envelope::{
    EnvelopeCarrierBasis, EnvelopeEventTolerances, EnvelopeSourceEvent, EnvelopeSourceSide,
    NetlistEnvelopeAdvance, NetlistEnvelopeEvent, NetlistEnvelopeMission, NetlistEnvelopeSample,
    NetlistEnvelopeState, NetlistEnvelopeTransition, PreparedSpectralEnvelope,
    SpectralEnvelopeConfig, SpectralEnvelopeMissionConfig, SpectralEnvelopeStepping,
};
mod card;
mod frequency_sweep;
#[cfg(test)]
mod integral_tests;
mod noise_sources;
#[cfg(test)]
mod prescribed_tests;
mod qpac;
mod qpnoise;
mod qpsp;
mod qpxf;
mod refine;
mod sources;
mod state;
#[cfg(test)]
mod tests;

use super::*;
use crate::analysis::quasi_periodic::{
    QuasiPeriodicError, QuasiPeriodicGrid, QuasiPeriodicGridConfig, QuasiPeriodicSolution,
    QuasiPeriodicSolveConfig,
};
pub use qpac::{
    QpacAnalysisResult, QpacInputQuantity, QpacLatticeBounds, QpacOutput, QpacRequest,
    QpacResultMetadata,
};
pub use qpnoise::{
    QpnoiseAnalysisResult, QpnoiseContributor, QpnoiseContributorRank, QpnoiseFrequencyAxis,
    QpnoiseInput, QpnoiseIntegrated, QpnoiseIntegration, QpnoiseIntegrationMethod, QpnoiseLattices,
    QpnoiseNoiseFigure, QpnoiseObservation, QpnoiseOutput, QpnoiseOutputSpectrum, QpnoiseQuantity,
    QpnoiseReference, QpnoiseRequest, QpnoiseResultMetadata, QpnoiseSourceLayout, QpnoiseSources,
    QpnoiseSpectrumLayout, QpnoiseTransferMetadata, QpnoiseUnavailable, QpnoiseValue,
};
pub use qpsp::{
    QpspAnalysisResult, QpspLattices, QpspNoiseParameters, QpspNoiseReference, QpspPort,
    QpspRequest,
};
pub use qpxf::{
    QpxfAnalysisResult, QpxfFrequencyAxis, QpxfGroupDelay, QpxfInputLattices, QpxfInputSource,
    QpxfOutput, QpxfQuantity, QpxfRequest, QpxfResultMetadata, QpxfSources, QpxfTransfer,
};
pub use state::{QpssOperatingPoint, QpssOperatingPointMetadata};
use std::sync::Arc;

/// Explicit assignment of an AC-only source to an independent tone. A
/// waveform with authored clocks obtains its tuple from those frequencies.
/// Multiple entries can deliberately drive several tones from one AC source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpssSourceTone {
    pub source: String,
    pub tone: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QpssInitialState {
    Zero,
    DcOperatingPoint,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpssConfig {
    pub grid: QuasiPeriodicGridConfig,
    pub solver: QuasiPeriodicSolveConfig,
    pub source_tones: Vec<QpssSourceTone>,
    pub initial_state: QpssInitialState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oscillator: Option<QpssOscillator>,
    /// `HARMSTOL=`: the first tone's harmonic count in `grid` is a
    /// starting point, doubled until the sidebands it keeps agree to this
    /// relative tolerance; the solve keeps the count it reached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harmonic_tolerance: Option<Value>,
}

impl QpssConfig {
    pub fn new(frequencies_hz: Vec<Value>, harmonics: Vec<usize>) -> Self {
        Self {
            grid: QuasiPeriodicGridConfig::new(frequencies_hz, harmonics),
            solver: QuasiPeriodicSolveConfig::default(),
            source_tones: Vec::new(),
            // Start from the DC operating point, as .HB, .PSS and Spectre's
            // qpss do. From zero every junction is off: the linearization is
            // nearly singular and its Newton step leaves the devices' range.
            initial_state: QpssInitialState::DcOperatingPoint,
            oscillator: None,
            harmonic_tolerance: None,
        }
    }
}

fn numerical_error(error: QuasiPeriodicError) -> SimulationError {
    match error {
        QuasiPeriodicError::Aborted => SimulationError::Aborted,
        QuasiPeriodicError::ResourceLimit(error) => SimulationError::ResourceLimit(error),
        QuasiPeriodicError::Allocation {
            object,
            bytes,
            source,
        } => SimulationError::Allocation {
            object,
            bytes,
            source,
        },
        QuasiPeriodicError::ConvergenceFailed { iterations, .. } => {
            SimulationError::ConvergenceFailed(iterations)
        }
        other => SimulationError::Circuit(other.to_string()),
    }
}

fn invalid(message: impl Into<String>) -> SimulationError {
    SimulationError::Circuit(format!("QPSS: {}", message.into()))
}

fn check_abort(abort: &dyn AbortSignal) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(())
    }
}

impl Engine {
    /// Solve a quasiperiodic circuit with independent source phases and an
    /// optional free-running oscillator frequency and voltage phase condition.
    /// The returned state retains signed tone tuples, never a fabricated
    /// common fundamental. Authored transient clocks take precedence over AC
    /// annotations. An AC-only large-signal drive requires an explicit tone
    /// assignment so an AC probe is not silently applied to every clock.
    pub fn run_qpss(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        self.run_qpss_with_abort(netlist, config, &NoAbort)
    }

    pub fn run_qpss_with_abort(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        self.run_qpss_with_optional_dc_seed_and_abort(netlist, config, None, abort)
    }

    /// Initialize QPSS from the caller's exact configured OP, without solving
    /// another default OP. The caller must reproduce the OP's physical
    /// temperature and supply environment in this netlist/engine.
    pub fn run_qpss_with_dc_seed_and_abort(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
        seed: &crate::engine::PeriodicDcOperatingPointSeed,
        abort: &dyn AbortSignal,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        check_abort(abort)?;
        if config.initial_state != QpssInitialState::DcOperatingPoint {
            return Err(invalid(
                "an explicit DC seed requires DC operating-point initialization",
            ));
        }
        self.run_qpss_with_optional_dc_seed_and_abort(netlist, config, Some(seed), abort)
    }

    fn run_qpss_with_optional_dc_seed_and_abort(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        match config.harmonic_tolerance {
            Some(tolerance) => {
                config.validate_configuration()?;
                self.run_qpss_refining_first_tone(netlist, config, tolerance, dc_seed, abort)
            }
            None => self.run_qpss_once(netlist, config, dc_seed, abort),
        }
    }

    /// One solve at the configuration's own harmonic counts.
    fn run_qpss_once(
        &self,
        netlist: &Netlist,
        config: QpssConfig,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<QpssOperatingPoint, SimulationError> {
        check_abort(abort)?;
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        config.validate_configuration()?;
        let grid = Arc::new(
            QuasiPeriodicGrid::new_with_abort(
                config.grid.clone(),
                &engine.config.resource_limits,
                abort,
            )
            .map_err(numerical_error)?,
        );
        let producer = state::Producer::capture(netlist, &engine.config, &config)?;
        let circuit = engine.build_circuit_with_abort(netlist, abort)?;
        let bound_seed = dc_seed.map(|seed| seed.for_circuit(&circuit)).transpose()?;
        let dc_seed = bound_seed.as_deref();
        Self::ensure_analysis_capability(
            &circuit,
            crate::engine::CapabilityAnalysis::QuasiPeriodic,
        )?;
        let required_unknowns = circuit
            .num_nodes()
            .saturating_add(circuit.num_branches())
            .saturating_add(Self::hb_periodic_extra_branch_count(&circuit)?)
            .saturating_add(circuit.behavioral_sources.integral_count())
            .saturating_add(circuit.capacitors.periodic_auxiliary_count())
            .saturating_add(Self::hb_device_auxiliary_count(&circuit));
        crate::analysis::quasi_periodic::solve::check_workload(
            required_unknowns,
            &grid,
            &config.solver.linear,
            &engine.config.resource_limits,
        )
        .map_err(numerical_error)?;
        let mut solver = engine.qpss_circuit_solver(&circuit, &grid, false)?;
        let node_names = engine.hb_build_node_names(&circuit, circuit.num_nodes());
        let mut branch_names = solver
            .try_periodic_mna_branch_names()
            .map_err(|error| invalid(error.to_string()))?;
        let unknowns = node_names.len().saturating_add(branch_names.len());
        let integral_names = branch_names.split_off(solver.physical_branch_count());
        engine.ensure_matrix_unknowns(unknowns.saturating_mul(grid.len()))?;
        engine.ensure_result_values(unknowns.saturating_mul(grid.len()).saturating_mul(6))?;
        let sources = sources::build(&engine, &circuit, &config, grid.clone(), abort)?;
        let mut seed = match config.initial_state {
            QpssInitialState::Zero => None,
            QpssInitialState::DcOperatingPoint => Some(engine.qpss_dc_seed(
                netlist,
                &grid,
                &node_names,
                &branch_names,
                circuit.num_branches(),
                dc_seed,
                abort,
            )?),
        };
        if let Some(seed) = &mut seed {
            // An OP contains no integral history. Zero is only the initial
            // guess for these coordinates; the full torus equations decide it.
            seed.resize(unknowns, vec![Complex64::ZERO; grid.len()]);
        }
        let solution = if let Some(oscillator) = &config.oscillator {
            let seed =
                seed.get_or_insert_with(|| vec![vec![Complex64::ZERO; grid.len()]; unknowns]);
            let oscillator = oscillator.prepare_seed(&grid, &node_names, seed)?;
            solver.solve_autonomous_quasi_periodic_with_abort(
                grid,
                &config.solver,
                &oscillator,
                &sources,
                seed,
                &engine.config.resource_limits,
                abort,
            )
        } else {
            let solve = |solver: &mut HbSolver| {
                solver.solve_quasi_periodic_with_abort(
                    grid.clone(),
                    &config.solver,
                    &sources,
                    seed.as_deref(),
                    &engine.config.resource_limits,
                    abort,
                )
            };
            let solved = solve(&mut solver);
            if solver.start_is_missing() {
                let start =
                    engine.qpss_start(netlist, &grid, dc_seed, &node_names, &solver, abort)?;
                solver.set_start_solution(start);
                solve(&mut solver)
            } else {
                solved
            }
        }
        .map_err(|error| match error {
            QuasiPeriodicError::LinearSolve(crate::solver::SolverError::SingularMatrix)
                if config.oscillator.is_some() =>
            {
                engine
                    .open_charge_refusal(&circuit, abort)
                    .unwrap_or_else(|| numerical_error(error))
            }
            other => numerical_error(other),
        })?;
        check_abort(abort)?;
        if producer != state::Producer::capture(netlist, &engine.config, &config)? {
            return Err(invalid("semantic producer inputs changed during the solve"));
        }
        QpssOperatingPoint::bind(
            producer,
            config,
            node_names,
            branch_names,
            integral_names,
            solution,
        )
    }

    /// The unknowns of `solver` where a transient starts: every tone at phase
    /// zero. A circuit without such a start has its operating point's.
    fn qpss_start(
        &self,
        netlist: &Netlist,
        grid: &QuasiPeriodicGrid,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        nodes: &[String],
        solver: &HbSolver,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let slowest = grid
            .config()
            .frequencies_hz
            .iter()
            .copied()
            .fold(Value::INFINITY, Value::min);
        let start = self.hb_transient_start(
            netlist,
            crate::circuit::SourceTimeBasis::new(
                grid.highest_frequency_hz().recip() / 2.0,
                slowest.recip(),
            ),
            abort,
        );
        let (names, solution) = match (start, dc_seed) {
            (Err(SimulationError::Aborted), _) => return Err(SimulationError::Aborted),
            (Err(_), Some(seed)) => (
                (seed.node_names().to_vec(), seed.branch_names().to_vec()),
                seed.solution().to_vec(),
            ),
            (start, _) => start?,
        };
        let branches = &solver.exact_mna_branch_names()[..solver.physical_branch_count()];
        Ok(super::start::named_values(
            (&names.0, &names.1),
            &solution,
            (nodes, branches),
        ))
    }

    /// Which charge leaves the equations of the oscillator `circuit` singular,
    /// if one does.
    fn open_charge_refusal(
        &self,
        circuit: &CircuitData,
        abort: &dyn AbortSignal,
    ) -> Option<SimulationError> {
        let open = self.open_charges_of(circuit, (1.0, 1), &[(0.0, Vec::new())], &[], abort)?;
        let name = open.names.first()?;
        Some(invalid(format!(
            "nothing in the circuit settles {name}, and an oscillator has no start that gives its \
             value. Give it a DC path, for example a large resistor to ground."
        )))
    }

    fn qpss_circuit_solver(
        &self,
        circuit: &CircuitData,
        grid: &QuasiPeriodicGrid,
        response: bool,
    ) -> Result<HbSolver, SimulationError> {
        Self::ensure_bjt_phase_causality(circuit, &crate::abort_signal::NoAbort)?;
        let gaps = if response {
            [
                periodic_capability::periodic_residual_gaps(circuit),
                periodic_capability::periodic_descriptor_gaps(circuit),
            ]
        } else {
            [
                periodic_capability::periodic_carrier_residual_gaps(circuit),
                periodic_capability::periodic_carrier_descriptor_gaps(circuit),
            ]
        };
        for gaps in gaps {
            if let Some(summary) = periodic_capability::summarize(&gaps) {
                return Err(SimulationError::unsupported_capability(
                    "analysis.qpss.device",
                    format!("QPSS exact F/Q and MNA are unavailable for {summary}"),
                ));
            }
        }
        if circuit.num_nodes() == 0 {
            return Err(invalid("circuit has no nodes"));
        }
        // The independent-phase solver uses no HB basis or source array,
        // but F/Q device samplers use the HB frequency to scale the charge
        // companion. A placeholder 1 Hz loses small RF charges when the
        // static stamp is subtracted. Use the fastest validated input tone.
        let carrier = grid
            .config()
            .frequencies_hz
            .iter()
            .copied()
            .fold(0., Value::max);
        let mut solver = self.new_hb_solver(
            HbConfig::new(carrier).with_harmonics(1),
            circuit.num_nodes(),
        )?;
        self.hb_stamp_resistors(circuit, &mut solver);
        self.hb_stamp_capacitors(circuit, &mut solver);
        self.hb_stamp_periodic_mna_branches(circuit, &mut solver)?;
        self.hb_stamp_supported_nonlinear_devices(
            circuit,
            &mut solver,
            circuit.num_nodes(),
            BehavioralBasis::QuasiPeriodic(grid),
        )?;
        solver.set_node_names(self.hb_build_node_names(circuit, circuit.num_nodes()));
        Ok(solver)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "numerical API keeps independent circuit, spectral, and resource inputs explicit"
    )]
    fn qpss_dc_seed(
        &self,
        netlist: &Netlist,
        grid: &QuasiPeriodicGrid,
        nodes: &[String],
        branches: &[String],
        canonical_branches: usize,
        dc_seed: Option<&crate::engine::PeriodicDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Complex64>>, SimulationError> {
        let internal_dc;
        let (dc_nodes, voltages, dc_branches, currents) = if let Some(seed) = dc_seed {
            let (voltages, currents) = seed.solution().split_at(seed.node_names().len());
            (seed.node_names(), voltages, seed.branch_names(), currents)
        } else {
            internal_dc = self.run_dc_op_with_abort(netlist, abort)?;
            (
                internal_dc.node_names.as_slice(),
                internal_dc.node_voltages.as_slice(),
                internal_dc.branch_names.as_slice(),
                internal_dc.branch_currents.as_slice(),
            )
        };
        let mut seed = vec![vec![Complex64::ZERO; grid.len()]; nodes.len() + branches.len()];
        for (names, available, values, offset) in [
            (nodes, dc_nodes, voltages, 0),
            (branches, dc_branches, currents, nodes.len()),
        ] {
            for (row, name) in names.iter().enumerate() {
                check_abort(abort)?;
                let Some(index) = available
                    .iter()
                    .position(|candidate| candidate.eq_ignore_ascii_case(name))
                else {
                    if offset > 0 && row >= canonical_branches {
                        // Distributed-wave auxiliary currents need no DC
                        // history. Zero is an explicit initial guess only;
                        // the full QP equations must still converge.
                        continue;
                    }
                    return Err(invalid(format!(
                        "DC initial state has no coordinate '{name}'"
                    )));
                };
                let value = *values
                    .get(index)
                    .ok_or_else(|| invalid("DC initial-state values are incomplete"))?;
                if !value.is_finite() {
                    return Err(invalid("DC initial state is non-finite"));
                }
                seed[offset + row][grid.dc_index()] = Complex64::new(value, 0.0);
            }
        }
        Ok(seed)
    }
}
