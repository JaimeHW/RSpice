//! Periodic Steady-State (PSS) Analysis
//!
//! This module provides PSS analysis using the shooting method.
//!
//! # Overview
//!
//! PSS finds the periodic steady-state solution of a circuit by solving the
//! boundary value problem: x(0) = x(T) where T is the period.
//!
//! # Algorithm
//!
//! 1. **Stabilization phase** (`tstab`): Run transient to approach steady-state
//! 2. **Period detection**: For autonomous oscillators, auto-detect the period
//! 3. **Shooting Newton loop**:
//!    - Simulate one period from current `x0`
//!    - Compute residual `x(T) - x(0)`
//!    - Check convergence
//!    - Compute Jacobian (Monodromy - I) via finite differences
//!    - Solve for Newton step and update `x0`
//! 4. Qualify the solved orbit against a doubled integration grid; refine and
//!    repeat the shooting solve if voltage or current waveforms disagree
//! 5. Verify the retained traversal and build `PssResult` with Floquet evidence

use super::{
    Engine, SimulationError, TransientCheckpoint, TransientResult, UnsupportedCapabilityError,
};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::pss::RefinementTolerance;
use crate::analysis::{
    FloquetOrbitKind, FloquetSpectrumError, FloquetSpectrumEvidence, PeriodDetector,
    PeriodicWaveform, PssConfig, PssResult, ShootingNewtonSolver, ShootingState,
};
use crate::circuit::CircuitData;
use crate::engine::periodic_capability;
use crate::engine::transient::{BreakpointWindow, CheckpointState};
use crate::engine::transient::{netlist_checkpoint_identity, simulation_checkpoint_identity};
use crate::identity::AnalysisKind;
use crate::numerics::integration::CompanionCoefficients;
use crate::numerics::integration::IntegrationMethod;
use crate::numerics::integration::{
    BreakpointManager, LteEstimator, TimestepController, TrapGearController,
};
use crate::solver::{SolverError, StaticMatrix};
use crate::{Netlist, Value};

mod integral_gauge;
#[cfg(test)]
mod integral_replay_tests;
mod kept_charges;
mod phases;
mod state;
use kept_charges::PssKeptCharges;
use phases::PssPhases;
pub(in crate::engine) use state::PssCircuit;
#[cfg(feature = "veriloga-builtins-base")]
pub(in crate::engine) use state::generated_integral_coordinate_name;
pub(in crate::engine) use state::{winding_current_source_weights, winding_current_sources};
mod history_events;
mod mesh;
mod time_control;
mod variational;
pub(in crate::engine) use mesh::PssIntegrationMesh;

/// How far a `ddt()` lags its operand in shooting, in time steps. The error is
/// `DERIVATIVE_LAG * w * h` at a frequency `w`, beside the `(w * h)^2 / 12` of
/// the trapezoidal rule.
const DERIVATIVE_LAG: Value = 2e-3;

type AutonomousNewtonStep = (Vec<Value>, Value, Vec<Vec<Value>>);

/// The largest step a Newton update may move a generated model's node by.
const GENERATED_STEP_LIMIT: Value = 0.5;

/// The rounding a step resolved to rounding settles at, in units of
/// `f64::EPSILON` per unit of a coordinate's size.
const STEP_ROUNDING: Value = 16.0;

/// Whether a Newton update of weighted size `update`, after one of
/// `previous`, leaves its iterate within rounding of the step's solution:
/// the updates' contraction predicts the next one at `update^2 / previous`,
/// and a converging Newton whose updates stop halving has reached rounding.
/// The weights are `abstol + reltol * |x|`, so rounding is
/// `STEP_ROUNDING * EPSILON / reltol` of them.
fn update_reaches_rounding(update: Value, previous: Value, reltol: Value) -> bool {
    let predicted = if previous.is_finite() && previous > 0.0 {
        update * (update / previous).min(1.0)
    } else {
        update
    };
    predicted <= STEP_ROUNDING * Value::EPSILON / reltol || update > 0.5 * previous
}

/// Which shooting solves a PSS.
enum PssRoute {
    /// Event shooting, whose stabilization integrates the circuit the choice
    /// built.
    Event(Box<CircuitData>),
    /// Native shooting, on the circuit the choice built.
    Native(Box<CircuitData>),
}

struct PssGridSolution {
    state: ShootingState,
    waveform: TransientResult,
    iterations: usize,
    jacobian: Option<Vec<Vec<Value>>>,
    /// Whether the traversal the orbit closed on resolved its steps to
    /// rounding (see `PssCircuit::steps_to_rounding`).
    steps_to_rounding: bool,
    /// The turns of each `idtmod` phase on this grid.
    phases: PssPhases,
    kept_charges: PssKeptCharges,
}

/// How a step's Newton system carries the generated Verilog-A rows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PssGeneratedRows {
    /// In the system, as companions `J*x - I`.
    Companion,
    /// Left out of the system: the correction takes them from the devices'
    /// physical residuals once the rest of it is formed (see
    /// `CircuitData::stamp_generated_veriloga_physical`).
    Physical,
}

#[derive(Clone, Copy)]
enum PssSampleMap<'a> {
    Doubled,
    Retained(&'a [usize]),
    Enriched(&'a [usize]),
    Identical,
}

impl PssSampleMap<'_> {
    fn index(self, coarse_index: usize) -> usize {
        match self {
            Self::Doubled => 2 * coarse_index,
            Self::Retained(indices) | Self::Enriched(indices) => indices[coarse_index],
            Self::Identical => coarse_index,
        }
    }
}

/// Accepted-step timing state for the adaptive PSS trajectory.
///
/// Coefficient construction is deliberately read-only: a rejected Newton
/// trial may change the proposed `dt`, but it must not replace the interval
/// between the two most recent accepted solution points. Only `accept` rotates
/// that history.
#[derive(Debug, Clone, Copy, Default)]
struct PssAcceptedStepHistory {
    previous_accepted_dt: Option<Value>,
}

impl PssAcceptedStepHistory {
    #[inline]
    fn coefficients_for_trial(
        &self,
        method: IntegrationMethod,
        dt: Value,
    ) -> CompanionCoefficients {
        match self.previous_accepted_dt {
            Some(previous_dt) => {
                CompanionCoefficients::for_method_with_previous_step(method, dt, previous_dt)
            }
            // Gear2 cannot form a valid second-order stencil until one real
            // interval has been accepted. PSS normally selects BE explicitly
            // for its first step; this fallback keeps the invariant local if
            // the method-selection policy changes later.
            None if method == IntegrationMethod::Gear2 => CompanionCoefficients::backward_euler(),
            None => CompanionCoefficients::for_method(method),
        }
    }

    #[inline]
    fn accept(&mut self, dt: Value) {
        debug_assert!(dt.is_finite() && dt > 0.0);
        self.previous_accepted_dt = (dt.is_finite() && dt > 0.0).then_some(dt);
    }
}

// Central differences balance quadratic truncation against roundoff at cbrt(EPSILON).
// A square-root-sized step loses coupled-current mode precision to cancellation.
const PSS_FD_STEP: Value = 6.055_454_452_393_343e-6;
const PSS_KRYLOV_STATE_THRESHOLD: usize = 12;
const PSS_KRYLOV_REL_TOL: Value = 1e-9;
// Each chord step must cut the residual tenfold.
const PSS_CHORD_CONTRACTION: Value = 0.1;
// Affine period maps keep one Jacobian per mesh, and re-sampled delay bases
// take fixed-point chord steps. A switching orbit's mesh follows its own
// truncation error and is retained with it. A point names the resource
// limits its PSS ran under.
const PSS_OPERATING_POINT_IDENTITY_VERSION: u32 = 110;

fn pss_identity_field(hasher: &mut blake3::Hasher, name: &str, bytes: &[u8]) {
    hasher.update(&(name.len() as u64).to_le_bytes());
    hasher.update(name.as_bytes());
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn pss_config_identity(config: &PssConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rspice-pss-config-v1\0");
    for (name, value) in [
        ("fundamental_freq", config.fundamental_freq),
        ("tstab", config.tstab),
        ("tolerance", config.tolerance),
        ("abstol", config.abstol),
        ("period_guess", config.period_guess),
        ("damping_factor", config.damping_factor),
        ("max_period_change", config.max_period_change),
    ] {
        pss_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    for (name, value) in [
        ("num_harmonics", config.num_harmonics),
        ("max_iterations", config.max_iterations),
        ("tstab_periods", config.tstab_periods),
        ("points_per_period", config.points_per_period),
    ] {
        pss_identity_field(&mut hasher, name, &(value as u64).to_le_bytes());
    }
    pss_identity_field(&mut hasher, "auto_period", &[u8::from(config.auto_period)]);
    match config.oscillator_node.as_deref() {
        Some(node) => {
            pss_identity_field(&mut hasher, "oscillator_node.present", &[1]);
            pss_identity_field(&mut hasher, "oscillator_node.value", node.as_bytes());
        }
        None => pss_identity_field(&mut hasher, "oscillator_node.present", &[0]),
    }
    let integration_method = match config.integration_method {
        None => u8::MAX,
        Some(IntegrationMethod::BackwardEuler) => 0,
        Some(IntegrationMethod::Trapezoidal) => 1,
        Some(IntegrationMethod::Gear2) => 2,
        Some(IntegrationMethod::TrapGear) => 3,
    };
    pss_identity_field(&mut hasher, "integration_method", &[integration_method]);
    pss_identity_field(&mut hasher, "verbose", &[u8::from(config.verbose)]);
    hasher.finalize().to_hex().to_string()
}

fn pss_resolved_simulation_identity(netlist: &Netlist, config: &super::SimulationConfig) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rspice-pss-resolved-simulation-config-v1\0");
    pss_identity_field(
        &mut hasher,
        "transient_config_identity",
        simulation_checkpoint_identity(netlist, config).as_bytes(),
    );
    for (name, value) in [
        ("tolerance", config.tolerance),
        ("min_timestep", config.min_timestep),
        ("matrix_pivot_tolerance", config.matrix_pivot_tolerance),
        (
            "matrix_absolute_pivot_tolerance",
            config.matrix_absolute_pivot_tolerance,
        ),
        ("bypass.reltol", config.bypass_config.reltol),
        ("bypass.abstol", config.bypass_config.abstol),
        ("gmin_initial", config.convergence_config.gmin_initial),
        ("voltage_reltol", config.convergence_config.voltage_reltol),
        ("voltage_abstol", config.convergence_config.voltage_abstol),
        ("current_abstol", config.convergence_config.current_abstol),
        ("charge_abstol", config.convergence_config.charge_abstol),
        ("residual_reltol", config.convergence_config.residual_reltol),
    ] {
        pss_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    pss_identity_field(
        &mut hasher,
        "max_iterations",
        &(config.max_iterations as u64).to_le_bytes(),
    );
    pss_identity_field(
        &mut hasher,
        "cshunt",
        &config
            .cshunt
            .map(f64::to_bits)
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    for (name, value) in [
        ("bypass.enabled", config.bypass_config.enabled),
        ("gmin_stepping", config.convergence_config.gmin_stepping),
        ("source_stepping", config.convergence_config.source_stepping),
        (
            "pseudo_transient",
            config.convergence_config.pseudo_transient,
        ),
        ("arc_length", config.convergence_config.arc_length),
    ] {
        pss_identity_field(&mut hasher, name, &[u8::from(value)]);
    }
    for (name, value) in [
        ("matrix_solver", format!("{:?}", config.matrix_solver)),
        (
            "nonlinear_continuation",
            format!("{:?}", config.convergence_config.nonlinear_continuation),
        ),
        (
            "damping_strategy",
            format!("{:?}", config.convergence_config.damping_strategy),
        ),
    ] {
        pss_identity_field(&mut hasher, name, value.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

fn pss_encode_floquet_evidence(hasher: &mut blake3::Hasher, evidence: &FloquetSpectrumEvidence) {
    match evidence {
        FloquetSpectrumEvidence::NotComputed => {
            pss_identity_field(hasher, "floquet_evidence.kind", &[0]);
        }
        FloquetSpectrumEvidence::NoDynamicModes => {
            pss_identity_field(hasher, "floquet_evidence.kind", &[1]);
        }
        FloquetSpectrumEvidence::Qualified { certificate } => {
            pss_identity_field(hasher, "floquet_evidence.kind", &[2]);
            pss_identity_field(
                hasher,
                "floquet_evidence.problem_order",
                &(certificate.problem_order as u64).to_le_bytes(),
            );
            pss_identity_field(
                hasher,
                "floquet_evidence.max_backward_error",
                &certificate.max_backward_error.to_bits().to_le_bytes(),
            );
            pss_identity_field(
                hasher,
                "floquet_evidence.qualification_tolerance",
                &certificate.qualification_tolerance.to_bits().to_le_bytes(),
            );
        }
    }
}

fn pss_retained_state_identity(
    config: &PssConfig,
    analysis: &PssAnalysisResult,
    shooting_state_basis: &[String],
    shooting_state: &[Value],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"rspice-pss-retained-state-v2\0");
    pss_identity_field(
        &mut hasher,
        "pss_config_identity",
        pss_config_identity(config).as_bytes(),
    );
    for (name, value) in [
        ("analysis.iterations", analysis.iterations),
        ("result.iterations", analysis.result.iterations),
    ] {
        pss_identity_field(&mut hasher, name, &(value as u64).to_le_bytes());
    }
    for (name, value) in [
        ("analysis.final_residual", analysis.final_residual),
        ("analysis.period", analysis.period),
        ("result.period", analysis.result.period),
        ("result.frequency", analysis.result.frequency),
        ("result.residual_norm", analysis.result.residual_norm),
    ] {
        pss_identity_field(&mut hasher, name, &value.to_bits().to_le_bytes());
    }
    pss_identity_field(
        &mut hasher,
        "result.period_detected",
        &[u8::from(analysis.result.period_detected)],
    );
    pss_identity_field(
        &mut hasher,
        "result.time.count",
        &(analysis.result.time.len() as u64).to_le_bytes(),
    );
    for (index, value) in analysis.result.time.iter().enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("result.time[{index}]"),
            &value.to_bits().to_le_bytes(),
        );
    }
    for (kind, names, waveforms) in [
        (
            "node",
            &analysis.result.node_names,
            &analysis.result.waveforms,
        ),
        (
            "branch",
            &analysis.result.branch_names,
            &analysis.result.branch_waveforms,
        ),
    ] {
        pss_identity_field(
            &mut hasher,
            &format!("result.{kind}.count"),
            &(waveforms.len() as u64).to_le_bytes(),
        );
        for (index, (name, waveform)) in names.iter().zip(waveforms).enumerate() {
            pss_identity_field(
                &mut hasher,
                &format!("result.{kind}[{index}].name"),
                name.as_bytes(),
            );
            pss_identity_field(
                &mut hasher,
                &format!("result.{kind}[{index}].count"),
                &(waveform.values.len() as u64).to_le_bytes(),
            );
            for (sample, value) in waveform.values.iter().enumerate() {
                pss_identity_field(
                    &mut hasher,
                    &format!("result.{kind}[{index}].value[{sample}]"),
                    &value.to_bits().to_le_bytes(),
                );
            }
        }
    }
    // Which nodes a Verilog-A instance owns decides how the period is listed,
    // so it is authenticated with the orbit. A result whose nodes are all
    // nets digests as it did before the mark existed.
    if !analysis.result.instance_unknowns.is_empty() {
        pss_identity_field(
            &mut hasher,
            "result.instance_unknown.count",
            &(analysis.result.instance_unknowns.len() as u64).to_le_bytes(),
        );
        for (index, unknown) in analysis.result.instance_unknowns.iter().enumerate() {
            pss_identity_field(
                &mut hasher,
                &format!("result.instance_unknown[{index}]"),
                &[crate::solver::InstanceUnknown::code(*unknown)],
            );
        }
    }
    // The device values a deck reads over the period travel with the orbit,
    // so they are authenticated with it. A result that keeps none digests as
    // it did before they existed.
    if !analysis.result.device_traces.is_empty() {
        pss_identity_field(
            &mut hasher,
            "result.device.count",
            &(analysis.result.device_traces.len() as u64).to_le_bytes(),
        );
        for (index, trace) in analysis.result.device_traces.iter().enumerate() {
            pss_identity_field(
                &mut hasher,
                &format!("result.device[{index}].device"),
                trace.device.as_bytes(),
            );
            pss_identity_field(
                &mut hasher,
                &format!("result.device[{index}].parameter"),
                trace.parameter.as_bytes(),
            );
            if let Some(units) = &trace.variable_units {
                pss_identity_field(
                    &mut hasher,
                    &format!("result.device[{index}].variable_units"),
                    units.as_bytes(),
                );
            }
            pss_identity_field(
                &mut hasher,
                &format!("result.device[{index}].count"),
                &(trace.values.len() as u64).to_le_bytes(),
            );
            for (sample, value) in trace.values.iter().enumerate() {
                pss_identity_field(
                    &mut hasher,
                    &format!("result.device[{index}].value[{sample}]"),
                    &value.to_bits().to_le_bytes(),
                );
            }
        }
    }
    pss_identity_field(
        &mut hasher,
        "result.floquet.count",
        &(analysis.result.floquet_multipliers.len() as u64).to_le_bytes(),
    );
    for (index, value) in analysis.result.floquet_multipliers.iter().enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("result.floquet[{index}].real"),
            &value.re.to_bits().to_le_bytes(),
        );
        pss_identity_field(
            &mut hasher,
            &format!("result.floquet[{index}].imaginary"),
            &value.im.to_bits().to_le_bytes(),
        );
    }
    pss_encode_floquet_evidence(&mut hasher, &analysis.result.floquet_evidence);
    let orbit_kind = match analysis.result.floquet_orbit_kind {
        FloquetOrbitKind::Driven => 0,
        FloquetOrbitKind::Autonomous => 1,
    };
    pss_identity_field(&mut hasher, "result.floquet_orbit_kind", &[orbit_kind]);
    pss_identity_field(
        &mut hasher,
        "result.trivial_floquet_multiplier_index",
        &(analysis
            .result
            .trivial_floquet_multiplier_index
            .map(|value| value as u64)
            .unwrap_or(u64::MAX))
        .to_le_bytes(),
    );
    pss_identity_field(
        &mut hasher,
        "analysis.monodromy.count",
        &(analysis.monodromy.len() as u64).to_le_bytes(),
    );
    for (row_index, row) in analysis.monodromy.iter().enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("analysis.monodromy[{row_index}].count"),
            &(row.len() as u64).to_le_bytes(),
        );
        for (column_index, value) in row.iter().enumerate() {
            pss_identity_field(
                &mut hasher,
                &format!("analysis.monodromy[{row_index}][{column_index}]"),
                &value.to_bits().to_le_bytes(),
            );
        }
    }
    pss_identity_field(
        &mut hasher,
        "analysis.mesh.count",
        &(analysis.mesh.len() as u64).to_le_bytes(),
    );
    for (index, value) in analysis.mesh.iter().enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("analysis.mesh[{index}]"),
            &value.to_bits().to_le_bytes(),
        );
    }
    pss_identity_field(
        &mut hasher,
        "analysis.recurrence_confirmed",
        &[u8::from(analysis.recurrence_confirmed)],
    );
    pss_identity_field(
        &mut hasher,
        "analysis.floquet.count",
        &(analysis.floquet_multipliers.len() as u64).to_le_bytes(),
    );
    for (index, value) in analysis.floquet_multipliers.iter().enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("analysis.floquet[{index}].real"),
            &value.re.to_bits().to_le_bytes(),
        );
        pss_identity_field(
            &mut hasher,
            &format!("analysis.floquet[{index}].imaginary"),
            &value.im.to_bits().to_le_bytes(),
        );
    }
    pss_identity_field(
        &mut hasher,
        "analysis.is_stable",
        &[u8::from(analysis.is_stable)],
    );
    pss_identity_field(
        &mut hasher,
        "shooting_state.count",
        &(shooting_state.len() as u64).to_le_bytes(),
    );
    for (index, (basis, value)) in shooting_state_basis.iter().zip(shooting_state).enumerate() {
        pss_identity_field(
            &mut hasher,
            &format!("shooting_state[{index}].basis"),
            basis.as_bytes(),
        );
        pss_identity_field(
            &mut hasher,
            &format!("shooting_state[{index}].value"),
            &value.to_bits().to_le_bytes(),
        );
    }
    hasher.finalize().to_hex().to_string()
}

fn is_canonical_pss_identity(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Dense LU of the most recently formed shooting Jacobian.  Newton-Krylov
/// uses it only as a right preconditioner; a singular factor disables the
/// matrix-free attempt and sends the caller to the established full-Jacobian
/// path.
pub(in crate::engine) struct PssDenseLu {
    n: usize,
    lu: Vec<Value>,
    pivots: Vec<usize>,
}

impl PssDenseLu {
    pub(in crate::engine) fn factor(matrix: &[Vec<Value>]) -> Option<Self> {
        let n = matrix.len();
        if matrix.iter().any(|row| row.len() != n) {
            return None;
        }
        let mut lu = matrix.iter().flatten().copied().collect::<Vec<_>>();
        let mut pivots = vec![0; n];
        for k in 0..n {
            let mut pivot_row = k;
            let mut pivot_abs = lu[k * n + k].abs();
            for row in (k + 1)..n {
                let candidate = lu[row * n + k].abs();
                if candidate > pivot_abs {
                    pivot_abs = candidate;
                    pivot_row = row;
                }
            }
            if !pivot_abs.is_finite() || pivot_abs <= 1e-15 {
                return None;
            }
            pivots[k] = pivot_row;
            if pivot_row != k {
                for column in 0..n {
                    lu.swap(k * n + column, pivot_row * n + column);
                }
            }
            let pivot = lu[k * n + k];
            for row in (k + 1)..n {
                let multiplier = lu[row * n + k] / pivot;
                lu[row * n + k] = multiplier;
                for column in (k + 1)..n {
                    lu[row * n + column] -= multiplier * lu[k * n + column];
                }
            }
        }
        Some(Self { n, lu, pivots })
    }

    pub(in crate::engine) fn solve(&self, rhs: &[Value]) -> Vec<Value> {
        debug_assert_eq!(rhs.len(), self.n);
        let mut solution = rhs.to_vec();
        for k in 0..self.n {
            if self.pivots[k] != k {
                solution.swap(k, self.pivots[k]);
            }
        }
        for row in 1..self.n {
            let mut value = solution[row];
            for (column, &entry) in solution.iter().enumerate().take(row) {
                value -= self.lu[row * self.n + column] * entry;
            }
            solution[row] = value;
        }
        for row in (0..self.n).rev() {
            let mut value = solution[row];
            for (column, &entry) in solution.iter().enumerate().take(self.n).skip(row + 1) {
                value -= self.lu[row * self.n + column] * entry;
            }
            solution[row] = value / self.lu[row * self.n + row];
        }
        solution
    }
}

#[inline]
fn pss_dot(left: &[Value], right: &[Value]) -> Value {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

#[inline]
fn pss_norm(vector: &[Value]) -> Value {
    pss_dot(vector, vector).sqrt()
}

/// Restarted, right-preconditioned real GMRES for shooting Newton systems.
/// The product is fallible because every J*v evaluates two complete period
/// maps.  A non-converged outcome is `None`, which is a correctness-preserving
/// request for the caller to rebuild and directly solve the dense Jacobian.
/// One Jacobian-vector product for the shooting Newton system. Fallible
/// because evaluating it runs two complete period maps.
type PssMatVec<'a> = dyn FnMut(&[Value]) -> Result<Vec<Value>, SimulationError> + 'a;

fn pss_gmres(
    matvec: &mut PssMatVec<'_>,
    preconditioner: &PssDenseLu,
    rhs: &[Value],
    restart: usize,
    max_outer: usize,
) -> Result<Option<Vec<Value>>, SimulationError> {
    let size = rhs.len();
    let rhs_norm = pss_norm(rhs);
    if rhs_norm == 0.0 {
        return Ok(Some(vec![0.0; size]));
    }
    let restart = restart.clamp(1, size);
    let mut solution = vec![0.0; size];
    let mut residual = rhs.to_vec();
    let mut beta = rhs_norm;

    for _ in 0..max_outer {
        let mut basis = Vec::with_capacity(restart + 1);
        basis.push(
            residual
                .iter()
                .map(|value| value / beta)
                .collect::<Vec<_>>(),
        );
        let mut hessenberg: Vec<Vec<Value>> = Vec::with_capacity(restart);
        let mut cosines: Vec<Value> = Vec::with_capacity(restart);
        let mut sines: Vec<Value> = Vec::with_capacity(restart);
        let mut projected_rhs = vec![0.0; restart + 1];
        projected_rhs[0] = beta;
        let mut used = 0;
        let mut breakdown = false;

        for column in 0..restart {
            used = column + 1;
            let z = preconditioner.solve(&basis[column]);
            let mut image = matvec(&z)?;
            let mut h_column = vec![0.0; column + 2];
            for row in 0..=column {
                let projection = pss_dot(&basis[row], &image);
                h_column[row] = projection;
                for (value, basis_value) in image.iter_mut().zip(&basis[row]) {
                    *value -= projection * basis_value;
                }
            }
            let image_norm = pss_norm(&image);
            h_column[column + 1] = image_norm;
            for row in 0..column {
                let rotated = cosines[row] * h_column[row] + sines[row] * h_column[row + 1];
                h_column[row + 1] = -sines[row] * h_column[row] + cosines[row] * h_column[row + 1];
                h_column[row] = rotated;
            }
            let diagonal_norm = h_column[column].hypot(h_column[column + 1]);
            let (cosine, sine) = if diagonal_norm > 0.0 {
                (
                    h_column[column] / diagonal_norm,
                    h_column[column + 1] / diagonal_norm,
                )
            } else {
                (1.0, 0.0)
            };
            h_column[column] = diagonal_norm;
            h_column[column + 1] = 0.0;
            let projected = projected_rhs[column];
            projected_rhs[column] = cosine * projected;
            projected_rhs[column + 1] = -sine * projected;
            cosines.push(cosine);
            sines.push(sine);
            hessenberg.push(h_column);

            if projected_rhs[column + 1].abs() / rhs_norm < PSS_KRYLOV_REL_TOL
                || image_norm <= 1e-300
            {
                breakdown = true;
                break;
            }
            basis.push(image.into_iter().map(|value| value / image_norm).collect());
        }

        let mut coefficients = vec![0.0; used];
        for row in (0..used).rev() {
            let mut value = projected_rhs[row];
            for column in (row + 1)..used {
                value -= hessenberg[column][row] * coefficients[column];
            }
            let diagonal = hessenberg[row][row];
            if !diagonal.is_finite() || diagonal.abs() <= 1e-300 {
                return Ok(None);
            }
            coefficients[row] = value / diagonal;
        }
        let mut update = vec![0.0; size];
        for (column, coefficient) in coefficients.iter().enumerate() {
            for (value, basis_value) in update.iter_mut().zip(&basis[column]) {
                *value += coefficient * basis_value;
            }
        }
        let update = preconditioner.solve(&update);
        for (value, step) in solution.iter_mut().zip(update) {
            *value += step;
        }

        let image = matvec(&solution)?;
        for ((value, rhs_value), image_value) in residual.iter_mut().zip(rhs).zip(image) {
            *value = rhs_value - image_value;
        }
        let next_beta = pss_norm(&residual);
        if next_beta / rhs_norm < PSS_KRYLOV_REL_TOL {
            return Ok(Some(solution));
        }
        if breakdown || next_beta >= 0.99 * beta {
            return Ok(None);
        }
        beta = next_beta;
    }
    Ok(None)
}

/// Select the PSS integration formula without making the fixed shooting grid
/// depend on state-sensitive TrapGear switching decisions.
fn pss_integration_method(
    first_step: bool,
    fixed_grid: bool,
    requested: Option<IntegrationMethod>,
    adaptive_trapgear_method: IntegrationMethod,
) -> IntegrationMethod {
    if first_step {
        return IntegrationMethod::BackwardEuler;
    }
    match requested {
        Some(IntegrationMethod::TrapGear) if fixed_grid => IntegrationMethod::Trapezoidal,
        Some(IntegrationMethod::TrapGear) => adaptive_trapgear_method,
        Some(method) => method,
        None if fixed_grid => IntegrationMethod::Trapezoidal,
        None => adaptive_trapgear_method,
    }
}

/// How one finite-difference Jacobian column is probed: over which period,
/// under which shooting configuration, and with which perturbation. The step
/// is scaled against the period and the configuration's tolerances, so a
/// caller that supplied it without them would be probing at an unrelated size.
#[derive(Clone, Copy)]
struct PssJacobianProbe<'a> {
    period: Value,
    config: &'a PssConfig,
    fd_step: Value,
}

/// How a sensitivity column differences the fixed-grid period map.
#[derive(Clone, Copy)]
enum PssColumnStencil<'a> {
    /// `(F(x0 + h e_j) - F(x0 - h e_j)) / 2h` with the probe's relative step:
    /// second-order accurate for any smooth map, at two traversals per column.
    Central,
    /// `(F(x0 + s e_j) - F(x0)) / s` at the coordinate's own unit scale `s`,
    /// against the endpoint `F(x0)` the caller already traversed. An affine
    /// map has no curvature for a large step to sample, so this is exact up to
    /// roundoff relative to the orbit, at one traversal per column.
    Affine { endpoint: &'a [Value] },
}

/// The fixed accepted-step grid a PSS traversal replays, when it replays one.
#[derive(Clone, Copy)]
struct PssFixedGrid {
    enabled: bool,
    index: usize,
    steps: usize,
}

/// One companion step of the shooting integration: the coefficients, the time
/// the step lands on, and its size.
#[derive(Clone, Copy)]
pub(in crate::engine) struct PssCompanionStep<'a> {
    pub coeff: &'a CompanionCoefficients,
    pub t_next: Value,
    pub dt: Value,
    pub initialization: bool,
}

/// The Jacobian a chord step of a driven shooting solve uses.
#[derive(Clone, Copy)]
enum PssChord<'a> {
    /// `M - I` differentiated on another mesh of the same shooting basis.
    Mesh(&'a [Vec<Value>]),
    /// The fixed-point step `x0 <- x(T)`, a chord with `M = 0`. A re-sampled
    /// basis has no Jacobian yet; when its orbit's multipliers are small the
    /// next traversal closes it, and the tenfold contraction test says when
    /// they are not.
    FixedPoint,
}

/// What one period traversal is asked to walk: how far, how large a step it
/// may take, whether it replays a fixed grid, and which integration method it
/// is pinned to.
#[derive(Clone, Copy)]
pub(in crate::engine) struct PssTraversal {
    pub tstop: Value,
    pub max_step: Value,
    pub fixed_grid: bool,
    pub integration_method: Option<IntegrationMethod>,
    /// Endpoint sensitivities and state traces need no duplicate waveform.
    pub retain_waveform: bool,
}

fn ensure_pss_traversal_complete(
    time: Value,
    tstop: Value,
    fixed: PssFixedGrid,
    retained_endpoint: Option<Value>,
) -> Result<(), SimulationError> {
    let PssFixedGrid {
        enabled: fixed_grid,
        index: fixed_index,
        steps: fixed_steps,
    } = fixed;
    if time != tstop {
        let reason = if fixed_grid && fixed_index >= fixed_steps {
            format!("exhausted the {fixed_steps}-step fixed grid")
        } else {
            "terminated without an accepted endpoint".to_string()
        };
        return Err(SimulationError::Circuit(format!(
            "PSS transient traversal {reason} at t={time:.17e} before the exact stop t={tstop:.17e}; refusing to publish a partial trajectory"
        )));
    }
    if retained_endpoint != Some(tstop) {
        return Err(SimulationError::Circuit(format!(
            "PSS transient traversal reached tstop={tstop:.17e} without retaining that exact endpoint"
        )));
    }
    Ok(())
}

/// PSS-specific error types
#[derive(Debug, Clone)]
pub enum PssError {
    /// Newton iteration did not converge
    ConvergenceFailed { iterations: usize, residual: Value },
    /// Period detection failed for autonomous oscillator
    PeriodDetectionFailed(String),
    /// Autonomous PSS has no independent dynamic state.
    NoReactiveElements,
    /// An autonomous solve closed on a state that does not move: an
    /// operating point repeats after any period, so it is no oscillation.
    NoOscillation,
    /// Invalid configuration
    InvalidConfig(String),
}

impl std::fmt::Display for PssError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConvergenceFailed {
                iterations,
                residual,
            } => {
                write!(
                    f,
                    "PSS convergence failed after {} iterations (residual: {:.3e})",
                    iterations, residual
                )
            }
            Self::PeriodDetectionFailed(msg) => write!(f, "Period detection failed: {}", msg),
            Self::NoReactiveElements => write!(
                f,
                "Autonomous PSS requires an independent charge or flux state"
            ),
            Self::NoOscillation => write!(
                f,
                "PSS found no oscillation: nothing in the circuit changes over the period, so \
                 the circuit is resting at a DC operating point. Lengthen the stabilization \
                 time (tstab) or the stabilization cycles (tstabperiods) until the oscillator \
                 has started, or start it with a short pulse. If a transient analysis shows \
                 that it never starts, the circuit does not oscillate as built."
            ),
            Self::InvalidConfig(msg) => write!(f, "Invalid PSS config: {}", msg),
        }
    }
}

impl std::error::Error for PssError {}

impl From<PssError> for SimulationError {
    fn from(e: PssError) -> Self {
        match e {
            PssError::ConvergenceFailed { iterations, .. } => {
                SimulationError::ConvergenceFailed(iterations)
            }
            _ => SimulationError::Circuit(e.to_string()),
        }
    }
}

/// Reactive-state and node-solution trajectory recorded on the fixed
/// integration grid, used by the oscillator phase-noise (PPV) machinery.
#[derive(Debug, Default, Clone)]
pub(crate) struct PssStateTrace {
    /// Grid times, starting at 0.
    pub times: Vec<Value>,
    /// Storage, expression-integral and delayed-wave coordinates per grid point.
    pub states: Vec<Vec<Value>>,
    /// Full node/branch solution per grid point.
    pub solutions: Vec<Vec<Value>>,
    /// The length and companion coefficients of the step that reached each
    /// grid point after the first.
    pub steps: Vec<(Value, CompanionCoefficients)>,
}

/// PSS analysis result with detailed convergence info
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize, serde::Deserialize))]
pub struct PssAnalysisResult {
    /// The periodic steady-state solution
    pub result: PssResult,
    /// Total shooting Newton corrections across solved and qualification grids.
    pub iterations: usize,
    /// Final residual norm
    pub final_residual: Value,
    /// Detected/refined period
    pub period: Value,
    /// Monodromy matrix (state transition over one period)
    pub monodromy: Vec<Vec<Value>>,
    /// The time mesh an event-shot orbit was certified on and its monodromy
    /// formed on: where each interval ends, in seconds from the instant the
    /// shooting state belongs to. The steps a switch's change cuts are not on
    /// it. Empty for an orbit native shooting solved.
    #[cfg_attr(feature = "veriloga", serde(default))]
    pub mesh: Vec<Value>,
    /// Whether the monodromy is the variational recurrence's own and the PSS
    /// confirmed it against the period map. PAC, PXF, PNOISE and the loop gain
    /// move a switch's changes by that recurrence, and only where it was
    /// confirmed. `false` for an orbit native shooting solved, which has none.
    pub recurrence_confirmed: bool,
    /// Floquet multipliers (for stability analysis)
    pub floquet_multipliers: Vec<num_complex::Complex64>,
    /// Whether the shared PSS stability verdict is [`PssStabilityVerdict::Stable`](crate::analysis::PssStabilityVerdict::Stable).
    pub is_stable: bool,
}

/// Exact DC operating-point state used to initialize shooting PSS.
///
/// The solution uses the core MNA ordering: one value for every non-ground
/// node, followed by one value for every branch-current unknown. Node and
/// branch names are retained in that same order so the seed can be rejected
/// if it is presented to a different or re-elaborated circuit.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize, serde::Deserialize))]
pub struct PssDcOperatingPointSeed {
    node_names: Vec<String>,
    branch_names: Vec<String>,
    solution: Vec<Value>,
}

/// Shared exact MNA seed for shooting, harmonic balance and quasiperiodic solvers.
/// The original shooting API name remains available for compatibility.
pub type PeriodicDcOperatingPointSeed = PssDcOperatingPointSeed;

impl PssDcOperatingPointSeed {
    /// Construct a structurally self-consistent PSS DC seed.
    ///
    /// Circuit-specific name and dimension checks are intentionally repeated
    /// when the seed is consumed, after the target netlist has been fully
    /// elaborated. This constructor rejects malformed transport payloads
    /// before they can enter the solver boundary.
    pub fn try_new(
        node_names: Vec<String>,
        branch_names: Vec<String>,
        solution: Vec<Value>,
    ) -> Result<Self, SimulationError> {
        let expected_solution_len = node_names
            .len()
            .checked_add(branch_names.len())
            .ok_or_else(|| {
                SimulationError::Circuit("PSS DC seed dimensions overflow the platform".to_owned())
            })?;
        if solution.len() != expected_solution_len {
            return Err(SimulationError::Circuit(format!(
                "PSS DC seed contains {} MNA values, but its {} node names and {} branch names require {expected_solution_len}",
                solution.len(),
                node_names.len(),
                branch_names.len()
            )));
        }
        if solution.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "PSS DC seed contains a non-finite MNA value".to_owned(),
            ));
        }
        Self::validate_names("node", &node_names)?;
        Self::validate_names("branch", &branch_names)?;

        Ok(Self {
            node_names,
            branch_names,
            solution,
        })
    }

    /// Canonical non-ground node names in MNA order.
    pub fn node_names(&self) -> &[String] {
        &self.node_names
    }

    /// Canonical branch-current unknown names in MNA order.
    pub fn branch_names(&self) -> &[String] {
        &self.branch_names
    }

    /// Full MNA solution: node voltages followed by branch currents.
    pub fn solution(&self) -> &[Value] {
        &self.solution
    }

    fn validate_names(kind: &str, names: &[String]) -> Result<(), SimulationError> {
        let mut seen = std::collections::HashSet::with_capacity(names.len());
        for name in names {
            if name.is_empty() || name.trim() != name {
                return Err(SimulationError::Circuit(format!(
                    "PSS DC seed contains a non-canonical {kind} name"
                )));
            }
            let normalized = name.to_ascii_uppercase();
            if !seen.insert(normalized) {
                return Err(SimulationError::Circuit(format!(
                    "PSS DC seed contains duplicate {kind} name '{name}'"
                )));
            }
        }
        Ok(())
    }

    /// The seed in the unknowns of `circuit`, or a refusal when it belongs to
    /// another circuit. An operating point has the private node of every
    /// `idt()`, at zero; a circuit whose expressions hold those integrals
    /// starts them from the same zero and has no such unknown.
    pub(super) fn for_circuit(
        &self,
        circuit: &CircuitData,
    ) -> Result<std::borrow::Cow<'_, Self>, SimulationError> {
        if !circuit.integrals_in_expressions || circuit.integral_nodes.is_empty() {
            self.validate_for_circuit(circuit)?;
            return Ok(std::borrow::Cow::Borrowed(self));
        }
        let private: std::collections::HashSet<String> = circuit
            .integral_nodes
            .iter()
            .flat_map(|integral| [&integral.node, &integral.elements[1]])
            .map(|name| name.to_ascii_uppercase())
            .collect();
        let kept = |name: &String| !private.contains(&name.to_ascii_uppercase());
        let (nodes, branches) = (&self.node_names, &self.branch_names);
        let seed = Self {
            node_names: nodes.iter().filter(|name| kept(name)).cloned().collect(),
            branch_names: branches.iter().filter(|name| kept(name)).cloned().collect(),
            solution: (nodes.iter().chain(branches).zip(&self.solution))
                .filter(|(name, _)| kept(name))
                .map(|(_, &value)| value)
                .collect(),
        };
        seed.validate_for_circuit(circuit)?;
        Ok(std::borrow::Cow::Owned(seed))
    }

    pub(super) fn validate_for_circuit(
        &self,
        circuit: &CircuitData,
    ) -> Result<(), SimulationError> {
        let expected_node_names = circuit.node_names_sorted();
        let expected_branch_names = circuit.branch_names_sorted();
        if self.node_names != expected_node_names {
            return Err(SimulationError::Circuit(format!(
                "PSS DC seed node basis does not match the elaborated circuit: expected {:?}, received {:?}",
                expected_node_names, self.node_names
            )));
        }
        if self.branch_names != expected_branch_names {
            return Err(SimulationError::Circuit(format!(
                "PSS DC seed branch basis does not match the elaborated circuit: expected {:?}, received {:?}",
                expected_branch_names, self.branch_names
            )));
        }
        if self.solution.len() != circuit.matrix_size() {
            return Err(SimulationError::Circuit(format!(
                "PSS DC seed has {} MNA values, but the elaborated circuit requires {}",
                self.solution.len(),
                circuit.matrix_size()
            )));
        }
        if self.solution.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "PSS DC seed contains a non-finite MNA value".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Versioned semantic producer identity for a retained shooting-PSS state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize, serde::Deserialize))]
pub struct PssOperatingPointIdentity {
    version: u32,
    semantic_netlist_identity: String,
    resolved_simulation_identity: String,
    pss_config_identity: String,
    #[cfg_attr(feature = "veriloga", serde(default))]
    retained_state_identity: String,
    /// The resource limits the PSS ran under. Work the PSS's analyses do
    /// again on its behalf, such as forming an event orbit afresh, spends
    /// these, never the limits of the analysis that asks for it. No part of
    /// the semantic identity: an analysis under other limits reads the same
    /// orbit.
    resource_limits: crate::resource::ResourceLimits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PssOperatingPointProducerInputs {
    semantic_netlist_identity: String,
    resolved_simulation_identity: String,
    pss_config_identity: String,
    resource_limits: crate::resource::ResourceLimits,
}

impl PssOperatingPointIdentity {
    /// Canonical transport components: schema version, semantic netlist,
    /// resolved simulation configuration, PSS configuration, and retained
    /// numerical-state identities, in that order.
    pub fn canonical_parts(&self) -> (u32, &str, &str, &str, &str) {
        (
            self.version,
            &self.semantic_netlist_identity,
            &self.resolved_simulation_identity,
            &self.pss_config_identity,
            &self.retained_state_identity,
        )
    }

    fn capture(
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        pss_config: &PssConfig,
    ) -> Result<PssOperatingPointProducerInputs, SimulationError> {
        let semantic_netlist_identity = netlist_checkpoint_identity(netlist);
        Ok(PssOperatingPointProducerInputs {
            semantic_netlist_identity,
            resolved_simulation_identity: pss_resolved_simulation_identity(
                netlist,
                simulation_config,
            ),
            pss_config_identity: pss_config_identity(pss_config),
            resource_limits: simulation_config.resource_limits,
        })
    }

    fn bind(
        producer: PssOperatingPointProducerInputs,
        config: &PssConfig,
        analysis: &PssAnalysisResult,
        shooting_state_basis: &[String],
        shooting_state: &[Value],
    ) -> Self {
        Self {
            version: PSS_OPERATING_POINT_IDENTITY_VERSION,
            semantic_netlist_identity: producer.semantic_netlist_identity,
            resolved_simulation_identity: producer.resolved_simulation_identity,
            pss_config_identity: producer.pss_config_identity,
            retained_state_identity: pss_retained_state_identity(
                config,
                analysis,
                shooting_state_basis,
                shooting_state,
            ),
            resource_limits: producer.resource_limits,
        }
    }

    fn validate(&self) -> Result<(), SimulationError> {
        if self.version != PSS_OPERATING_POINT_IDENTITY_VERSION {
            return Err(SimulationError::Circuit(format!(
                "retained PSS producer identity version {} is unsupported; expected {}",
                self.version, PSS_OPERATING_POINT_IDENTITY_VERSION
            )));
        }
        for (name, value) in [
            ("semantic netlist", &self.semantic_netlist_identity),
            ("resolved simulation", &self.resolved_simulation_identity),
            ("PSS configuration", &self.pss_config_identity),
            ("retained state", &self.retained_state_identity),
        ] {
            if !is_canonical_pss_identity(value) {
                return Err(SimulationError::Circuit(format!(
                    "retained PSS {name} identity is not a canonical BLAKE3 digest"
                )));
            }
        }
        Ok(())
    }
}

/// Exact converged shooting-PSS numerical state retained for dependent
/// analyses. This is deliberately distinct from a display waveform: the
/// reactive shooting state and monodromy matrix are part of the contract and
/// must survive task and worker boundaries without being recomputed.
///
/// Every point is built by one validating constructor, deserialization
/// included, which checks the parts and binds or verifies the retained-state
/// digest once. The fields are private and no method takes `&mut self`, so a
/// point's state is the state its digest was taken from for as long as the
/// point lives.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "veriloga", derive(serde::Serialize))]
pub struct PssOperatingPoint {
    config: PssConfig,
    analysis: PssAnalysisResult,
    /// Independent storage-node coordinates followed by winding currents.
    /// BJT qcth is temperature rise in K; qxf1/qxf2 are transport currents in A.
    /// Other charge-node coordinates are voltages in V.
    #[cfg_attr(feature = "veriloga", serde(default))]
    shooting_state_basis: Vec<String>,
    shooting_state: Vec<Value>,
    /// `None` denotes a parseable legacy artifact that dependent numerical
    /// solves must reject.
    #[cfg_attr(feature = "veriloga", serde(default))]
    producer_identity: Option<PssOperatingPointIdentity>,
    /// For an orbit event shooting solved, what its small-signal analyses
    /// share, kept as the PSS or the first of them formed it. No part of the
    /// point's state: a copy of what its analyses would form again, which a
    /// point read back from storage forms afresh.
    #[cfg_attr(feature = "veriloga", serde(skip))]
    event_orbit: super::pss_event::EventOrbitCache,
}

/// A [`PssOperatingPoint`]'s serialized fields, read before its
/// constructor checks them.
#[cfg(feature = "veriloga")]
#[derive(serde::Deserialize)]
struct PssOperatingPointParts {
    config: PssConfig,
    analysis: PssAnalysisResult,
    #[serde(default)]
    shooting_state_basis: Vec<String>,
    shooting_state: Vec<Value>,
    #[serde(default)]
    producer_identity: Option<PssOperatingPointIdentity>,
}

#[cfg(feature = "veriloga")]
impl<'de> serde::Deserialize<'de> for PssOperatingPoint {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let parts = <PssOperatingPointParts as serde::Deserialize>::deserialize(deserializer)?;
        let identity = match parts.producer_identity {
            Some(identity) => RetainedIdentity::Claimed(identity),
            None => RetainedIdentity::Absent,
        };
        Self::try_from_parts_internal(
            parts.config,
            parts.analysis,
            parts.shooting_state_basis,
            parts.shooting_state,
            identity,
        )
        .map_err(serde::de::Error::custom)
    }
}

/// Where a retained point's producer identity comes from.
enum RetainedIdentity {
    /// A legacy identityless artifact.
    Absent,
    /// A transported identity, whose digest must match the parts.
    Claimed(PssOperatingPointIdentity),
    /// The producer of parts the solver just converged, bound to them here.
    Produced(PssOperatingPointProducerInputs),
}

impl PssOperatingPoint {
    /// Fully materialized shooting configuration that produced this state.
    pub fn config(&self) -> &PssConfig {
        &self.config
    }

    /// Converged periodic result and stability data.
    pub fn analysis(&self) -> &PssAnalysisResult {
        &self.analysis
    }

    /// Reactive state at the authenticated phase origin.
    pub fn shooting_state(&self) -> &[Value] {
        &self.shooting_state
    }

    /// Canonical ordered names for the retained shooting-state coordinates.
    pub fn shooting_state_basis(&self) -> &[String] {
        &self.shooting_state_basis
    }

    /// Authenticated semantic producer identity, or `None` for a legacy
    /// identityless artifact.
    pub fn producer_identity(&self) -> Option<&PssOperatingPointIdentity> {
        self.producer_identity.as_ref()
    }

    /// This point as the PSS retains it where the period map did not confirm
    /// the recurrence, its identity bound to it anew.
    #[cfg(test)]
    pub(in crate::engine) fn with_rejected_recurrence(mut self) -> Self {
        self.analysis.recurrence_confirmed = false;
        if let Some(identity) = &mut self.producer_identity {
            identity.retained_state_identity = pss_retained_state_identity(
                &self.config,
                &self.analysis,
                &self.shooting_state_basis,
                &self.shooting_state,
            );
        }
        self
    }

    /// Whether event shooting solved the orbit: its coordinates are the
    /// event engine's, named with its prefix, which the retained-state
    /// identity authenticates with the rest of the basis.
    pub(in crate::engine) fn is_event_orbit(&self) -> bool {
        self.shooting_state_basis
            .first()
            .is_some_and(|name| name.starts_with(super::pss_event::EVENT_BASIS_PREFIX))
    }

    /// What the small-signal analyses on an event orbit share.
    pub(in crate::engine) fn event_orbit(&self) -> &super::pss_event::EventOrbitCache {
        &self.event_orbit
    }

    /// The resource limits the PSS ran under, which work done again on its
    /// behalf spends; `None` for a legacy identityless point, which no
    /// dependent analysis reads.
    pub(in crate::engine) fn producer_limits(&self) -> Option<crate::resource::ResourceLimits> {
        self.producer_identity
            .as_ref()
            .map(|identity| identity.resource_limits)
    }

    /// Highest Fourier harmonic that can be projected without exceeding the
    /// sampling limit set by the largest retained time interval. Extra local
    /// source corners do not increase the capacity of sparsely sampled phases.
    /// Saved-output harmonic
    /// count is intentionally not part of this capacity: dependent analyses
    /// consume the authenticated orbit, not the optional display spectrum.
    pub fn spectral_harmonic_capacity(&self) -> usize {
        Self::harmonic_capacity(&self.analysis.result.time, self.analysis.period)
    }

    fn harmonic_capacity(time: &[Value], period: Value) -> usize {
        // The endpoint repeats the initial phase. At exactly two clocks
        // per cycle the two quadratures are indistinguishable. Round the
        // largest gap conservatively even when local corners add samples.
        let gap = time
            .windows(2)
            .map(|pair| (pair[1] - pair[0]) / period)
            .fold(0.0, Value::max);
        let gap_limit = (0.5 / (gap + 64.0 * Value::EPSILON)).floor() as usize;
        gap_limit.min(time.len().saturating_sub(2) / 2)
    }

    /// Reconstruct a retained operating point after authenticated transport.
    /// Shape and finiteness checks are repeated here so callers cannot feed a
    /// fabricated partial state into dependent numerical kernels.
    pub fn try_from_parts(
        config: PssConfig,
        analysis: PssAnalysisResult,
        shooting_state: Vec<Value>,
    ) -> Result<Self, SimulationError> {
        Self::try_from_parts_internal(
            config,
            analysis,
            Vec::new(),
            shooting_state,
            RetainedIdentity::Absent,
        )
    }

    /// Reconstruct an authenticated transported PSS operating point.
    ///
    /// The identity is accepted only when its retained-state digest matches
    /// every configuration, orbit, monodromy, Floquet, basis, and shooting
    /// value bit. Consumers additionally compare its semantic producer fields
    /// with the currently resolved circuit before numerical reuse.
    pub fn try_from_authenticated_parts(
        producer_identity: PssOperatingPointIdentity,
        config: PssConfig,
        analysis: PssAnalysisResult,
        shooting_state_basis: Vec<String>,
        shooting_state: Vec<Value>,
    ) -> Result<Self, SimulationError> {
        Self::try_from_parts_internal(
            config,
            analysis,
            shooting_state_basis,
            shooting_state,
            RetainedIdentity::Claimed(producer_identity),
        )
    }

    /// The state a solve just converged, bound to its producer: its
    /// retained-state digest is taken once, from the parts the point keeps.
    fn produced(
        producer: PssOperatingPointProducerInputs,
        config: PssConfig,
        analysis: PssAnalysisResult,
        shooting_state_basis: Vec<String>,
        shooting_state: Vec<Value>,
    ) -> Result<Self, SimulationError> {
        Self::try_from_parts_internal(
            config,
            analysis,
            shooting_state_basis,
            shooting_state,
            RetainedIdentity::Produced(producer),
        )
    }

    fn try_from_parts_internal(
        config: PssConfig,
        analysis: PssAnalysisResult,
        shooting_state_basis: Vec<String>,
        shooting_state: Vec<Value>,
        identity: RetainedIdentity,
    ) -> Result<Self, SimulationError> {
        config.validate().map_err(PssError::InvalidConfig)?;
        Self::validate_parts(&config, &analysis, &shooting_state)?;
        let producer_identity = match identity {
            RetainedIdentity::Absent => None,
            RetainedIdentity::Claimed(identity) => {
                identity.validate()?;
                Self::validate_shooting_state_basis(&shooting_state_basis, shooting_state.len())?;
                if identity.retained_state_identity
                    != pss_retained_state_identity(
                        &config,
                        &analysis,
                        &shooting_state_basis,
                        &shooting_state,
                    )
                {
                    return Err(SimulationError::Circuit(
                        "retained PSS numerical payload does not match its authenticated producer identity"
                            .to_owned(),
                    ));
                }
                Some(identity)
            }
            RetainedIdentity::Produced(producer) => {
                Self::validate_shooting_state_basis(&shooting_state_basis, shooting_state.len())?;
                let identity = PssOperatingPointIdentity::bind(
                    producer,
                    &config,
                    &analysis,
                    &shooting_state_basis,
                    &shooting_state,
                );
                identity.validate()?;
                Some(identity)
            }
        };
        Ok(Self {
            config,
            analysis,
            shooting_state_basis,
            shooting_state,
            producer_identity,
            event_orbit: Default::default(),
        })
    }

    fn validate_shooting_state_basis(
        shooting_state_basis: &[String],
        expected_len: usize,
    ) -> Result<(), SimulationError> {
        if shooting_state_basis.len() != expected_len {
            return Err(SimulationError::Circuit(format!(
                "retained PSS shooting-state basis contains {} name(s) for {expected_len} value(s)",
                shooting_state_basis.len()
            )));
        }
        let mut seen = std::collections::HashSet::with_capacity(shooting_state_basis.len());
        for name in shooting_state_basis {
            if name.is_empty() || name.trim() != name || !seen.insert(name.to_ascii_uppercase()) {
                return Err(SimulationError::Circuit(
                    "retained PSS shooting-state basis contains an empty, non-canonical, or duplicate name"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn validate_parts(
        config: &PssConfig,
        analysis: &PssAnalysisResult,
        shooting_state: &[Value],
    ) -> Result<(), SimulationError> {
        if !analysis.period.is_finite() || analysis.period <= 0.0 {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid period".to_owned(),
            ));
        }
        if !analysis.result.period.is_finite()
            || !analysis.result.frequency.is_finite()
            || analysis.result.period <= 0.0
            || analysis.result.frequency <= 0.0
        {
            return Err(SimulationError::Circuit(
                "retained PSS result has an invalid period or frequency".to_owned(),
            ));
        }
        let period_tolerance =
            (64.0 * Value::EPSILON * analysis.period.abs()).max(Value::MIN_POSITIVE);
        if (analysis.result.period - analysis.period).abs() > period_tolerance
            || (analysis.result.frequency - 1.0 / analysis.period).abs()
                > 64.0 * Value::EPSILON * analysis.result.frequency.abs().max(1.0)
        {
            return Err(SimulationError::Circuit(
                "retained PSS result basis is inconsistent with its shooting period".to_owned(),
            ));
        }
        if !config.is_autonomous() {
            let requested_period = config.period();
            let relative_error = ((analysis.period - requested_period) / requested_period).abs();
            if relative_error > 1.0e-9 {
                return Err(SimulationError::Circuit(format!(
                    "retained PSS period {:.16e} s does not match its driven configuration period {:.16e} s",
                    analysis.period, requested_period
                )));
            }
        }
        if analysis.result.time.len() < 2
            || analysis.result.waveforms.is_empty()
            || analysis.result.node_names.len() != analysis.result.waveforms.len()
            || analysis.result.branch_names.len() != analysis.result.branch_waveforms.len()
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an incomplete periodic orbit".to_owned(),
            ));
        }
        let expected_time_samples = config.points_per_period.checked_add(1).ok_or_else(|| {
            SimulationError::Circuit("retained PSS point count overflows the platform".to_owned())
        })?;
        if analysis.result.time.len() < expected_time_samples {
            return Err(SimulationError::Circuit(format!(
                "retained PSS orbit has {} time samples; its configured grid requires at least {expected_time_samples}",
                analysis.result.time.len()
            )));
        }
        if !analysis.final_residual.is_finite()
            || !analysis.result.residual_norm.is_finite()
            || analysis.final_residual < 0.0
            || analysis.result.residual_norm < 0.0
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid residual".to_owned(),
            ));
        }
        if analysis
            .result
            .floquet_multipliers
            .iter()
            .chain(&analysis.floquet_multipliers)
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has a non-finite Floquet multiplier".to_owned(),
            ));
        }
        if !analysis.result.has_consistent_floquet_contract() {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has inconsistent Floquet evidence or orbit policy"
                    .to_owned(),
            ));
        }
        if analysis.result.floquet_multipliers != analysis.floquet_multipliers {
            return Err(SimulationError::Circuit(
                "retained PSS compatibility Floquet multipliers do not match the canonical result"
                    .to_owned(),
            ));
        }
        if analysis.is_stable != analysis.result.is_stable() {
            return Err(SimulationError::Circuit(
                "retained PSS compatibility stability flag does not match the canonical verdict"
                    .to_owned(),
            ));
        }
        let expected_orbit_kind = if config.is_autonomous() {
            FloquetOrbitKind::Autonomous
        } else {
            FloquetOrbitKind::Driven
        };
        if analysis.result.floquet_orbit_kind != expected_orbit_kind {
            return Err(SimulationError::Circuit(
                "retained PSS Floquet orbit policy does not match its analysis configuration"
                    .to_owned(),
            ));
        }
        for (kind, names) in [
            ("node", &analysis.result.node_names),
            ("branch", &analysis.result.branch_names),
        ] {
            let mut normalized_names = std::collections::HashSet::with_capacity(names.len());
            for name in names {
                let normalized = name.trim().to_ascii_uppercase();
                if normalized.is_empty() || !normalized_names.insert(normalized) {
                    return Err(SimulationError::Circuit(format!(
                        "retained PSS operating point has an empty or duplicate {kind} name"
                    )));
                }
            }
        }
        if analysis.result.time.iter().any(|value| !value.is_finite())
            || analysis
                .result
                .time
                .windows(2)
                .any(|pair| pair[1] <= pair[0])
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid time grid".to_owned(),
            ));
        }
        let first_time = analysis.result.time[0];
        let last_time = *analysis
            .result
            .time
            .last()
            .expect("validated non-empty PSS time grid");
        if first_time != 0.0
            || last_time != analysis.period
            || analysis
                .result
                .time
                .iter()
                .any(|time| *time < -period_tolerance || *time > analysis.period + period_tolerance)
        {
            return Err(SimulationError::Circuit(
                "retained PSS time grid does not span exactly one shooting period".to_owned(),
            ));
        }
        let sample_count = analysis.result.time.len();
        let maximum_phase_gap = 1.0 / config.points_per_period as Value;
        if analysis.result.time.windows(2).any(|pair| {
            (pair[1] - pair[0]) / analysis.period > maximum_phase_gap + 64.0 * Value::EPSILON
        }) {
            return Err(SimulationError::Circuit(
                "retained PSS orbit has an integration gap larger than its configured grid"
                    .to_owned(),
            ));
        }
        if config.num_harmonics > Self::harmonic_capacity(&analysis.result.time, analysis.period) {
            return Err(SimulationError::Circuit(
                "retained PSS grid cannot resolve both quadratures of the requested harmonics"
                    .to_owned(),
            ));
        }
        if analysis
            .result
            .waveforms
            .iter()
            .chain(&analysis.result.branch_waveforms)
            .any(|waveform| {
                waveform.values.len() != sample_count
                    || waveform.values.iter().any(|value| !value.is_finite())
            })
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid waveform payload".to_owned(),
            ));
        }
        if shooting_state.iter().any(|value| !value.is_finite()) {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid reactive state".to_owned(),
            ));
        }
        if analysis
            .mesh
            .iter()
            .try_fold(0.0, |previous, &point| (point > previous).then_some(point))
            .is_none_or(|end| {
                !analysis.mesh.is_empty() && (end / analysis.period - 1.0).abs() > 1.0e-6
            })
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid time mesh".to_owned(),
            ));
        }
        if analysis.monodromy.len() != shooting_state.len()
            || analysis.monodromy.iter().any(|row| {
                row.len() != shooting_state.len() || row.iter().any(|value| !value.is_finite())
            })
        {
            return Err(SimulationError::Circuit(
                "retained PSS operating point has an invalid monodromy matrix".to_owned(),
            ));
        }
        match (&analysis.result.floquet_evidence, analysis.monodromy.len()) {
            (FloquetSpectrumEvidence::Qualified { certificate }, dimension)
                if dimension > 0 && certificate.problem_order == dimension => {}
            (FloquetSpectrumEvidence::NoDynamicModes, 0)
                if analysis.result.floquet_orbit_kind == FloquetOrbitKind::Driven => {}
            _ => {
                return Err(SimulationError::Circuit(
                    "retained PSS operating point lacks complete Floquet evidence for its monodromy matrix"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Authenticate a native-shooting orbit for `analysis` to consume; an
    /// orbit event shooting solved is refused by name, with the instance that
    /// put the circuit on the event carrier.
    pub(in crate::engine) fn authenticate_for_reuse(
        &self,
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        pss_config: &PssConfig,
        analysis: AnalysisKind,
    ) -> Result<(), SimulationError> {
        if self.is_event_orbit() {
            return Err(super::pss_event::native_carrier_refusal(
                netlist,
                simulation_config,
                analysis,
            ));
        }
        self.authenticate_producer(netlist, simulation_config, pss_config)
    }

    /// [`Self::authenticate_for_reuse`] for the analyses that run on an
    /// orbit event shooting solved.
    pub(in crate::engine) fn authenticate_event_orbit_for_reuse(
        &self,
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        pss_config: &PssConfig,
    ) -> Result<(), SimulationError> {
        if !self.is_event_orbit() {
            return Err(SimulationError::Circuit(
                "retained PSS operating point was not solved by event shooting".to_owned(),
            ));
        }
        self.authenticate_producer(netlist, simulation_config, pss_config)
    }

    fn authenticate_producer(
        &self,
        netlist: &Netlist,
        simulation_config: &super::SimulationConfig,
        pss_config: &PssConfig,
    ) -> Result<(), SimulationError> {
        let retained = self.producer_identity.as_ref().ok_or_else(|| {
            SimulationError::Circuit(
                "retained PSS operating point is a legacy identityless artifact and is not trusted for dependent numerical reuse"
                    .to_owned(),
            )
        })?;
        // The point's constructor validated this identity and the basis, and
        // matched the digest to the state the point still holds.
        let current = PssOperatingPointIdentity::capture(netlist, simulation_config, pss_config)?;
        if retained.semantic_netlist_identity != current.semantic_netlist_identity {
            return Err(SimulationError::Circuit(
                "retained PSS semantic circuit identity does not match the currently elaborated netlist"
                    .to_owned(),
            ));
        }
        if retained.resolved_simulation_identity != current.resolved_simulation_identity {
            return Err(SimulationError::Circuit(
                "retained PSS resolved simulation configuration does not match the current engine configuration"
                    .to_owned(),
            ));
        }
        if retained.pss_config_identity != current.pss_config_identity {
            return Err(SimulationError::Circuit(
                "retained PSS analysis configuration does not match the current PSS configuration"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    pub(in crate::engine) fn validate_shooting_basis_for_circuit(
        &self,
        circuit: &PssCircuit,
    ) -> Result<(), SimulationError> {
        let expected = circuit.state_basis_names();
        if self.shooting_state_basis != expected {
            return Err(SimulationError::Circuit(format!(
                "retained PSS shooting-state basis does not match the elaborated circuit: expected {expected:?}, received {:?}",
                self.shooting_state_basis
            )));
        }
        Ok(())
    }
}

/// Phase-consistent state at the end of one converged PSS period, projected
/// onto time zero and ready for
/// the transient integrator's breakpoint-restart continuation contract.
///
/// State families whose accepted histories cannot be projected safely are
/// rejected before this artifact is created. For envelope initialization, the
/// artifact also authenticates the exact independent sources that were frozen
/// at their original time-zero values during PSS and may be reactivated when
/// transient integration starts.
#[derive(Debug, Clone, PartialEq)]
pub struct PssContinuationState {
    period: Value,
    frozen_sources: Vec<String>,
    checkpoint: TransientCheckpoint,
}

impl PssContinuationState {
    /// Converged fundamental period in seconds.
    pub fn period(&self) -> Value {
        self.period
    }

    /// Absolute simulation time represented by this phase-equivalent state.
    pub fn time_origin(&self) -> Value {
        self.checkpoint.time
    }

    /// Canonical independent-source names frozen during the periodic solve.
    pub fn frozen_sources(&self) -> &[String] {
        &self.frozen_sources
    }
}

impl Engine {
    pub(super) fn ensure_pss_source_contract(
        circuit: &CircuitData,
        period: Value,
        points_per_period: usize,
        autonomous: bool,
        abort: &dyn AbortSignal,
    ) -> Result<usize, SimulationError> {
        if !period.is_finite() || period <= 0.0 {
            return Err(SimulationError::Circuit(
                "PSS source period must be finite and positive".to_owned(),
            ));
        }
        let mut required_steps = points_per_period;
        let mut ensure_sampling = |name: &str,
                                   cycles: Value,
                                   interval: Option<Value>|
         -> Result<(), SimulationError> {
            // Periodicity was certified before this check, so a nonzero
            // authored clock has an integral cycle count. Round within that
            // certificate's tolerance to avoid admitting an exact Nyquist
            // clock just because its phase arithmetic rounded downward.
            let nyquist_points = 2.0 * cycles.round();
            let feature_points = interval.map_or(0.0, |interval| 2.0 * (period / interval));
            while !autonomous
                && (nyquist_points >= required_steps as Value
                    || feature_points > required_steps as Value)
            {
                required_steps = required_steps.checked_mul(2).filter(|steps| *steps > 0).ok_or_else(|| {
                    PssError::InvalidConfig(format!(
                        "PSS source '{name}' requires an unrepresentable integration grid for its authored harmonic degree {cycles:e} or waveform interval {interval:?}"
                    ))
                })?;
            }
            Ok(())
        };
        for (index, (name, periodic, cycles, interval)) in circuit
            .independent_source_pss_properties(period, autonomous)
            .enumerate()
        {
            if index & 0x1f == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // Each refusal names the source it refuses, typed, so a frontend
            // can say which source in its own words.
            if !periodic {
                if autonomous {
                    return Err(UnsupportedCapabilityError::new(
                        "analysis.pss.autonomous_source_waveform",
                        format!(
                            "autonomous PSS source '{name}' must be constant throughout the free-running orbit [0, {period:e}] s, including its outgoing endpoint; place startup kicks outside that window or use driven PSS"
                        ),
                    )
                    .for_instance(name)
                    .into());
                }
                return Err(UnsupportedCapabilityError::new(
                    "analysis.pss.driven_source_waveform",
                    format!(
                        "PSS source '{name}' is not certified periodic with period {period:e} s from the source time origin; its frequencies must be integer multiples of the carrier and its startup prefix must repeat"
                    ),
                )
                .for_instance(name)
                .into());
            }
            if interval == Some(0.0) {
                return Err(PssError::InvalidConfig(format!(
                    "PSS source '{name}' has an unrepresentable waveform interval"
                ))
                .into());
            }
            // Independent piecewise source corners are integrated explicitly.
            ensure_sampling(name, cycles, None)?;
        }
        if autonomous && let Some(phase) = circuit.behavioral_sources.phases().first() {
            return Err(UnsupportedCapabilityError::new(
                "analysis.pss.autonomous_phase",
                format!(
                    "autonomous PSS cannot carry idtmod() in behavioral source '{}': the turns \
                     of its phase in a period are not known before the period is. Run PSS at \
                     the fundamental the phase turns at.",
                    phase.source
                ),
            )
            .for_instance(&phase.source)
            .into());
        }
        let behavioral = circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .map(|source| {
                (
                    source.name.as_str(),
                    source.has_periodic_shooting_equation(period, autonomous),
                    source.max_authored_tone_cycles(period),
                    source.minimum_pss_interval(true),
                    source.validate_periodic_integral_rates(),
                )
            })
            .chain(
                circuit
                    .behavioral_sources
                    .current_sources
                    .iter()
                    .map(|source| {
                        (
                            source.name.as_str(),
                            source.has_periodic_shooting_equation(period, autonomous),
                            source.max_authored_tone_cycles(period),
                            source.minimum_pss_interval(true),
                            source.validate_periodic_integral_rates(),
                        )
                    }),
            )
            .chain(
                circuit
                    .capacitors
                    .value_expressions
                    .iter()
                    .flatten()
                    .map(|expression| {
                        (
                            expression.name.as_str(),
                            expression.has_periodic_shooting_equation(period, autonomous),
                            expression.max_authored_tone_cycles(period),
                            expression.minimum_pss_interval(),
                            expression.validate_periodic_integral_rates(),
                        )
                    }),
            );
        for (index, (name, periodic, cycles, interval, integral_rates)) in behavioral.enumerate() {
            if index & 0x1f == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if !periodic {
                return Err(UnsupportedCapabilityError::new(
                    if autonomous {
                        "analysis.pss.autonomous_source_waveform"
                    } else {
                        "analysis.pss.driven_source_waveform"
                    },
                    format!(
                        "PSS behavioral expression '{name}' has no structural certificate for {} with period {period:e} s",
                        if autonomous {
                            "constant explicit-time dependence throughout the free-running orbit"
                        } else {
                            "time periodicity"
                        }
                    ),
                )
                .for_instance(name)
                .into());
            }
            integral_rates.map_err(SimulationError::Circuit)?;
            ensure_sampling(name, cycles, interval)?;
        }
        Ok(required_steps)
    }

    /// Run Periodic Steady-State analysis
    ///
    /// This is the main entry point for PSS simulation. It handles both driven
    /// circuits (known period from source frequency) and autonomous oscillators
    /// (period detected from waveform).
    ///
    /// Independent current sources in winding cutsets prescribe physical
    /// currents without adding shooting coordinates. Their drives must be
    /// continuous and periodic from the solve's time origin; admission rejects
    /// uncertified startup prefixes and current jumps requiring impulse
    /// voltages. Continuous piecewise-linear drives retain finite outgoing
    /// winding voltages at their corners.
    ///
    /// # Arguments
    ///
    /// * `netlist` - The circuit netlist
    /// * `config` - PSS configuration (frequency, tolerances, etc.)
    ///
    /// # Returns
    ///
    /// * `Ok(PssAnalysisResult)` - Converged periodic solution with waveforms
    /// * `Err(SimulationError)` - If convergence fails or circuit is invalid
    pub fn run_pss(
        &self,
        netlist: &Netlist,
        config: PssConfig,
    ) -> Result<PssAnalysisResult, SimulationError> {
        self.run_pss_with_abort(netlist, config, &NoAbort)
    }

    /// Run PSS with cooperative cancellation across stabilization, shooting,
    /// finite-difference columns, and Floquet analysis.
    pub fn run_pss_with_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<PssAnalysisResult, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        let circuit = match engine.pss_route(netlist, &config, abort)? {
            PssRoute::Event(circuit) => {
                return engine
                    .run_event_pss(netlist, Some(circuit), &config, None, abort)
                    .map(|event| event.analysis);
            }
            PssRoute::Native(circuit) => *circuit,
        };
        engine
            .run_pss_with_state_and_frozen_sources_abort(
                netlist,
                config,
                &std::collections::BTreeSet::new(),
                None,
                Some(circuit),
                abort,
            )
            .map(|(result, _, _, _)| result)
    }

    /// Run PSS from an exact, externally retained DC operating point.
    ///
    /// The seed must match the fully elaborated circuit's canonical node and
    /// branch ordering exactly. A valid seed replaces the internal DC solve;
    /// it is used directly to initialize reactive state and stabilization.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_pss_with_dc_seed_and_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        dc_seed: &PssDcOperatingPointSeed,
        abort: &dyn AbortSignal,
    ) -> Result<PssAnalysisResult, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        let circuit = match engine.pss_route(netlist, &config, abort)? {
            PssRoute::Event(circuit) => {
                return engine
                    .run_event_pss(netlist, Some(circuit), &config, Some(dc_seed), abort)
                    .map(|event| event.analysis);
            }
            PssRoute::Native(circuit) => *circuit,
        };
        engine
            .run_pss_with_state_and_frozen_sources_abort(
                netlist,
                config,
                &std::collections::BTreeSet::new(),
                Some(dc_seed),
                Some(circuit),
                abort,
            )
            .map(|(result, _, _, _)| result)
    }

    /// Solve PSS and retain the exact numerical state required by dependent
    /// periodic analyses.
    pub fn run_pss_operating_point_with_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<PssOperatingPoint, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        config.validate().map_err(PssError::InvalidConfig)?;
        let retained_config = config.clone();
        let producer =
            PssOperatingPointIdentity::capture(netlist, &engine.config, &retained_config)?;
        let circuit = match engine.pss_route(netlist, &config, abort)? {
            PssRoute::Event(circuit) => {
                return engine.event_pss_operating_point(netlist, circuit, config, None, abort);
            }
            PssRoute::Native(circuit) => *circuit,
        };
        let (analysis, circuit, _, shooting_state) = engine
            .run_pss_with_state_and_frozen_sources_abort(
                netlist,
                config,
                &std::collections::BTreeSet::new(),
                None,
                Some(circuit),
                abort,
            )?;
        if producer
            != PssOperatingPointIdentity::capture(netlist, &engine.config, &retained_config)?
        {
            return Err(SimulationError::Circuit(
                "PSS semantic producer inputs changed during the periodic solve".to_owned(),
            ));
        }
        let shooting_state_basis = circuit.state_basis_names();
        PssOperatingPoint::produced(
            producer,
            retained_config,
            analysis,
            shooting_state_basis,
            shooting_state,
        )
    }

    /// Solve PSS from an exact DC seed and retain the converged numerical
    /// state required by dependent periodic analyses.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_pss_operating_point_with_dc_seed_and_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        dc_seed: &PssDcOperatingPointSeed,
        abort: &dyn AbortSignal,
    ) -> Result<PssOperatingPoint, SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        config.validate().map_err(PssError::InvalidConfig)?;
        let retained_config = config.clone();
        let producer =
            PssOperatingPointIdentity::capture(netlist, &engine.config, &retained_config)?;
        let circuit = match engine.pss_route(netlist, &config, abort)? {
            PssRoute::Event(circuit) => {
                return engine.event_pss_operating_point(
                    netlist,
                    circuit,
                    config,
                    Some(dc_seed),
                    abort,
                );
            }
            PssRoute::Native(circuit) => *circuit,
        };
        let (analysis, circuit, _, shooting_state) = engine
            .run_pss_with_state_and_frozen_sources_abort(
                netlist,
                config,
                &std::collections::BTreeSet::new(),
                Some(dc_seed),
                Some(circuit),
                abort,
            )?;
        if producer
            != PssOperatingPointIdentity::capture(netlist, &engine.config, &retained_config)?
        {
            return Err(SimulationError::Circuit(
                "PSS semantic producer inputs changed during the periodic solve".to_owned(),
            ));
        }
        let shooting_state_basis = circuit.state_basis_names();
        PssOperatingPoint::produced(
            producer,
            retained_config,
            analysis,
            shooting_state_basis,
            shooting_state,
        )
    }

    /// Run PSS and materialize a phase-consistent transient continuation
    /// state from one final fixed-grid traversal of the converged orbit.
    ///
    /// This is the warm-start contract for analyses such as envelope
    /// simulation. It is intentionally fail-closed for runtime state families
    /// that shooting PSS does not yet advance with the transient integrator's
    /// accepted-step lifecycle; returning a checkpoint for those circuits
    /// would misrepresent stale internal state as periodic.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_pss_with_continuation_state_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(PssAnalysisResult, PssContinuationState), SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pss_with_frozen_source_continuation_state_resolved(netlist, config, &[], abort)
    }

    /// Run PSS with selected independent source waveforms frozen at their
    /// exact time-zero values, then return a continuation artifact authorized
    /// to reactivate only those waveforms against the original netlist.
    ///
    /// This makes a carrier-periodic operating point well-defined when slower
    /// envelope/modulation sources would otherwise make the authored deck
    /// non-periodic. Source names are matched case-insensitively after circuit
    /// elaboration; unknown, empty, or duplicate names are rejected.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_pss_with_frozen_source_continuation_state_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        frozen_source_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(PssAnalysisResult, PssContinuationState), SimulationError> {
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        engine.run_pss_with_frozen_source_continuation_state_resolved(
            netlist,
            config,
            frozen_source_names,
            abort,
        )
    }

    /// Resolved implementation shared by both public continuation-state
    /// boundaries.  Callers must resolve `.OPTIONS` before entering so the
    /// checkpoint identity and both periodic traversals see one configuration.
    fn run_pss_with_frozen_source_continuation_state_resolved(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        frozen_source_names: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<(PssAnalysisResult, PssContinuationState), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        // This identity includes fully elaborated semantics and the bytes of
        // every external dependency (for example PWL FILE data). Capture it
        // before circuit construction reads any of those dependencies, then
        // authenticate the same snapshot after both expensive traversals.
        let authenticated_netlist_identity = Self::pss_continuation_netlist_identity(netlist)?;
        let authenticated_fingerprint = super::transient::netlist_fingerprint(netlist);
        let continuation_config = config.clone();
        let frozen_source_set = Self::validate_pss_frozen_source_names(frozen_source_names)?;
        let built = self.build_time_domain_circuit_with_abort(netlist, abort)?;
        // The transient holds an excess phase beside its unknowns, and has no
        // place for the orbit's two.
        if let Some(bjt) = built
            .bjts
            .devices
            .iter()
            .find(|bjt| bjt.carries_legacy_excess_phase_network())
        {
            return Err(SimulationError::unsupported_capability(
                "analysis.pss.continuation.excess_phase",
                format!(
                    "a transient cannot start from a periodic steady state of BJT '{}', whose \
                     PTF is nonzero",
                    bjt.name
                ),
            ));
        }
        let (analysis, mut circuit, mut matrix, shooting_state) = self
            .run_pss_with_state_and_frozen_sources_abort(
                netlist,
                config,
                &frozen_source_set,
                None,
                Some(built),
                abort,
            )?;
        Self::ensure_pss_continuation_netlist_identity(
            netlist,
            &authenticated_netlist_identity,
            "the periodic solve",
        )?;
        // The pre-solve check in `run_pss_with_state_and_frozen_sources_abort`
        // is the authoritative gate. Repeat it against the returned circuit
        // so a future refactor cannot accidentally bypass the allowlist.
        Self::ensure_pss_state_supported(&circuit)?;
        // A shooting adapter can advance an orbit before its complete history
        // has a checkpoint encoding. Do not return a continuation artifact
        // that ordinary transient integration will refuse to resume.
        Self::transient_checkpoint_capability_for_circuit(&circuit, abort)?
            .require_resumable()
            .map_err(|detail| {
                SimulationError::unsupported_capability(
                    "analysis.tran.checkpoint_capability",
                    detail,
                )
            })?;
        let mut frozen_sources = circuit
            .voltage_sources
            .names
            .iter()
            .chain(&circuit.current_sources.names)
            .filter(|name| frozen_source_set.contains(&name.to_ascii_lowercase()))
            .cloned()
            .collect::<Vec<_>>();
        frozen_sources.sort_by_key(|name| name.to_ascii_lowercase());

        let period = analysis.period;
        let max_step = period / circuit.grid_steps(&continuation_config) as Value;
        self.pss_set_reactive_state(&mut circuit, &shooting_state)?;
        let seed = self.pss_initial_node_solution(&mut circuit, abort)?;
        let mut trace = PssStateTrace::default();
        self.pss_run_tran_internal(
            &mut circuit,
            &mut matrix,
            seed,
            PssTraversal {
                tstop: period,
                max_step,
                fixed_grid: true,
                integration_method: continuation_config.integration_method,
                retain_waveform: false,
            },
            Some(&mut trace),
            abort,
        )?;
        Self::ensure_pss_continuation_netlist_identity(
            netlist,
            &authenticated_netlist_identity,
            "the final converged-orbit traversal",
        )?;
        let endpoint = trace.solutions.last().ok_or_else(|| {
            SimulationError::Circuit(
                "PSS continuation state could not capture the converged orbit endpoint".to_string(),
            )
        })?;
        let lte_reference = self.config.resolved_transient_lte_reference();
        let mut lte_estimator = LteEstimator::with_tolerances_and_reference(
            self.transient_lte_reltol(),
            self.transient_lte_abstol(),
            lte_reference,
        );
        for (index, solution) in trace.solutions.iter().enumerate() {
            let dt = if index == 0 {
                trace.times[1] - trace.times[0]
            } else {
                trace.times[index] - trace.times[index - 1]
            };
            lte_estimator.record(solution, dt);
        }
        let junction_history = Self::capture_accepted_junction_transient_history_checkpoint(
            &circuit,
            crate::engine::transient::AcceptedJunctionHistories {
                bjt_history: &circuit.bjt_history,
                diode_history: &circuit.diode_history,
                jfet_history: &circuit.jfet_history,
                vbic_snapshot_cache: &circuit.bjt_snapshot_cache,
                bsim3_history: &circuit.bsim3_history,
                bsim4_history: &circuit.bsim4_history,
                mosfet_history: &circuit.mosfet_history,
            },
        )?;
        let junction_history =
            Self::normalize_accepted_junction_transient_history_checkpoint_for_order_one(
                &circuit,
                junction_history,
                trace.times[trace.times.len() - 1] - trace.times[trace.times.len() - 2],
            )
            .map_err(SimulationError::Circuit)?;
        circuit
            .behavioral_sources
            .rebase_accepted_history(0.0)
            .map_err(SimulationError::Circuit)?;
        for expression in circuit.capacitors.value_expressions.iter_mut().flatten() {
            expression.rebase_accepted_history(0.0);
        }
        for line in &mut circuit.circuit.tlines {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            line.rebase_lossless_history(0.0)
                .map_err(SimulationError::Circuit)?;
        }
        let checkpoint = TransientCheckpoint::capture_with_junction_history(
            netlist,
            authenticated_fingerprint,
            authenticated_netlist_identity,
            &self.config,
            CheckpointState {
                time: 0.0,
                solution: endpoint,
                circuit: &circuit,
                startup_mode: crate::engine::TransientStartupMode::OperatingPoint,
            },
            Some(&lte_estimator),
            Some(junction_history),
        )
        .map_err(SimulationError::Circuit)?;

        Ok((
            analysis,
            PssContinuationState {
                period,
                frozen_sources,
                checkpoint,
            },
        ))
    }

    /// Continue transient integration for `duration` seconds from a converged
    /// PSS state. Returned sample times remain absolute and start at
    /// `state.time_origin()`.
    ///
    /// Honors `abort` cooperatively.
    pub fn run_tran_from_pss_state_with_abort(
        &self,
        netlist: &Netlist,
        state: &PssContinuationState,
        duration: Value,
        max_step: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, TransientCheckpoint), SimulationError> {
        if !duration.is_finite() || duration <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "PSS continuation duration must be finite and positive, got {duration:e}"
            )));
        }
        let tstop = state.time_origin() + duration;
        if !tstop.is_finite() || tstop <= state.time_origin() {
            return Err(SimulationError::Circuit(format!(
                "PSS continuation stop time overflowed for origin {:e} and duration {duration:e}",
                state.time_origin()
            )));
        }
        let (engine, ref netlist) = self.resolved_for_periodic(netlist, abort)?;
        state
            .checkpoint
            .validate_for_with_config(netlist, &engine.config)
            .map_err(SimulationError::Circuit)?;
        let checkpoint = state
            .checkpoint
            .bind_authenticated_synthetic_origin_max_step(max_step)
            .map_err(SimulationError::Circuit)?;
        let (result, end) =
            engine.run_tran_resume_with_abort(netlist, &checkpoint, tstop, max_step, abort)?;
        Ok((result, end.into_checkpoint()?))
    }

    /// Source timing uses one requested period even when stabilization
    /// runs longer or the shooting mesh is refined.
    pub(super) fn pss_source_basis(config: &PssConfig) -> crate::circuit::SourceTimeBasis {
        crate::circuit::SourceTimeBasis::new(
            config.period() / config.points_per_period as Value,
            config.period(),
        )
    }

    pub(super) fn prepare_pss_sources(
        &self,
        circuit: &mut CircuitData,
        netlist: &Netlist,
        config: &PssConfig,
    ) -> Result<(), SimulationError> {
        let basis = Self::pss_source_basis(config);
        basis.validate().map_err(SimulationError::Circuit)?;
        circuit.set_independent_source_context(
            basis,
            self.source_rules(netlist),
            self.config.resource_limits,
        );
        Ok(())
    }

    /// Which shooting solves this netlist's PSS: event shooting when native
    /// shooting refuses it only for state event shooting carries and event
    /// shooting's own preflight admits it, else native shooting; either on
    /// the circuit built here. A circuit the preflight refuses is refused here, by
    /// name, before any solver work.
    fn pss_route(
        &self,
        netlist: &Netlist,
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<PssRoute, SimulationError> {
        let circuit = self.build_time_domain_circuit_with_abort(netlist, abort)?;
        if !super::pss_event::takes_event_shooting(&circuit) {
            return Ok(PssRoute::Native(Box::new(circuit)));
        }
        let mut circuit = if circuit.integrals_in_expressions && !circuit.integral_nodes.is_empty()
        {
            self.resolved_for_event_shooting(netlist)
                .build_time_domain_circuit_with_abort(netlist, abort)?
        } else {
            circuit
        };
        self.prepare_pss_sources(&mut circuit, netlist, config)?;
        match super::pss_event::admission_refusal(&circuit, config) {
            Some(refusal) => Err(refusal),
            None => Ok(PssRoute::Event(Box::new(circuit))),
        }
    }

    /// Solve PSS by event shooting and retain its orbit as an operating
    /// point whose coordinates name the event engine.
    fn event_pss_operating_point(
        &self,
        netlist: &Netlist,
        circuit: Box<CircuitData>,
        config: PssConfig,
        dc_seed: Option<&PssDcOperatingPointSeed>,
        abort: &dyn AbortSignal,
    ) -> Result<PssOperatingPoint, SimulationError> {
        let producer = PssOperatingPointIdentity::capture(netlist, &self.config, &config)?;
        let event = self.run_event_pss(netlist, Some(circuit), &config, dc_seed, abort)?;
        log::debug!(
            "PSS event shooting: {} corrections, certified {:?}",
            event.analysis.iterations,
            event.certification
        );
        if producer != PssOperatingPointIdentity::capture(netlist, &self.config, &config)? {
            return Err(SimulationError::Circuit(
                "PSS semantic producer inputs changed during the periodic solve".to_owned(),
            ));
        }
        let mut point = PssOperatingPoint::produced(
            producer,
            config,
            event.analysis,
            event.basis,
            event.state,
        )?;
        point.event_orbit = event.orbit;
        Ok(point)
    }

    /// Refuse any orbit whose state the shooting period map cannot carry.
    ///
    /// The blockers come from the declared `PssStateMap` capability of every
    /// family present, so a device family that gains or loses period-map state
    /// changes this answer by editing its declaration, not this function.
    fn ensure_pss_state_supported(circuit: &CircuitData) -> Result<(), SimulationError> {
        match periodic_capability::summarize(&periodic_capability::pss_state_gaps(circuit)) {
            None => Ok(()),
            Some(blockers) => Err(SimulationError::Circuit(format!(
                "PSS state evolution is unavailable because the circuit contains {blockers}; the shooting period map requires a complete accepted-state adapter for every device"
            ))),
        }
    }

    fn pss_continuation_netlist_identity(netlist: &Netlist) -> Result<String, SimulationError> {
        Ok(super::transient::netlist_checkpoint_identity(netlist))
    }

    fn ensure_pss_continuation_netlist_identity(
        netlist: &Netlist,
        expected: &str,
        phase: &str,
    ) -> Result<(), SimulationError> {
        let current = Self::pss_continuation_netlist_identity(netlist)?;
        if current == expected {
            Ok(())
        } else {
            Err(SimulationError::Circuit(format!(
                "PSS continuation input dependencies changed during {phase}; the semantic netlist or external-file content no longer matches the authenticated pre-build snapshot"
            )))
        }
    }

    fn validate_pss_frozen_source_names(
        frozen_source_names: &[String],
    ) -> Result<std::collections::BTreeSet<String>, SimulationError> {
        let mut normalized = std::collections::BTreeSet::new();
        for source in frozen_source_names {
            let source = source.trim().to_ascii_lowercase();
            if source.is_empty() {
                return Err(SimulationError::Circuit(
                    "PSS frozen-source selection contains an empty source name".to_string(),
                ));
            }
            if !normalized.insert(source.clone()) {
                return Err(SimulationError::Circuit(format!(
                    "PSS frozen-source selection contains duplicate source '{source}'"
                )));
            }
        }
        Ok(normalized)
    }

    fn freeze_pss_independent_sources(
        circuit: &mut CircuitData,
        frozen_sources: &std::collections::BTreeSet<String>,
    ) -> Result<(), SimulationError> {
        for source in frozen_sources {
            let value = circuit
                .voltage_sources
                .freeze_transient_source_at_time(source, 0.0)
                .or_else(|| {
                    circuit
                        .current_sources
                        .freeze_transient_source_at_time(source, 0.0)
                })
                .ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "PSS frozen-source selection references unknown independent source '{source}'"
                    ))
                })?;
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "PSS frozen source '{source}' evaluates to non-finite value {value:e} at time zero"
                )));
            }
        }
        Ok(())
    }

    /// Put a load across each winding whose voltage is a `ddt()`.
    ///
    /// The operand's current is all that such a winding carries, so where the
    /// circuit does not answer the voltage, no current is free, no equation
    /// gives the voltage at the start of the period, and the trapezoidal rule
    /// carries an error there through every step with its sign turned. The
    /// load lets the voltage lag its operand by `DERIVATIVE_LAG` of a step and
    /// settles that error.
    fn load_derivative_windings(circuit: &mut CircuitData, step: Value) {
        for index in 0..circuit.inductors.len() {
            let name = &circuit.inductors.names[index];
            let Some((owner, ordinal)) = name
                .rsplit_once(".__LDDT")
                .map(|(owner, ordinal)| (owner.to_owned(), ordinal.to_owned()))
            else {
                continue;
            };
            circuit.resistors.add_device_series(
                &owner,
                format!("{owner}.__RDDT{ordinal}"),
                circuit.inductors.node_pos[index],
                circuit.inductors.node_neg[index],
                circuit.inductors.inductances[index] / (DERIVATIVE_LAG * step),
            );
        }
    }

    /// Native shooting, on `built` when the caller has already built the
    /// circuit from `netlist` with this engine.
    fn run_pss_with_state_and_frozen_sources_abort(
        &self,
        netlist: &Netlist,
        config: PssConfig,
        frozen_sources: &std::collections::BTreeSet<String>,
        dc_seed: Option<&PssDcOperatingPointSeed>,
        built: Option<CircuitData>,
        abort: &dyn AbortSignal,
    ) -> Result<(PssAnalysisResult, PssCircuit, StaticMatrix, Vec<Value>), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        config.validate().map_err(PssError::InvalidConfig)?;

        // Build and prepare circuit
        let mut circuit = match built {
            Some(circuit) => circuit,
            None => self.build_time_domain_circuit_with_abort(netlist, abort)?,
        };
        Self::load_derivative_windings(
            &mut circuit,
            config.period() / config.points_per_period as Value,
        );
        self.prepare_pss_sources(&mut circuit, netlist, &config)?;
        Self::freeze_pss_independent_sources(&mut circuit, frozen_sources)?;
        Self::ensure_analysis_capability(&circuit, super::CapabilityAnalysis::Pss)?;
        Self::ensure_supported_xyce_memristor_small_signal(&circuit, "PSS")?;
        Self::ensure_pss_state_supported(&circuit)?;
        let mut matrix = self.build_matrix(&circuit)?;
        circuit.link_indices(&matrix);

        let mut circuit = PssCircuit::new_with_abort(circuit, self.config.resource_limits, abort)?;
        circuit.ensure_regular_prescribed_currents(config.period(), abort)?;
        // A driven algebraic circuit has a periodic waveform but no shooting
        // coordinates. The existing traversal still solves and qualifies every
        // MNA sample, and its empty monodromy reports NoDynamicModes. An
        // autonomous oscillation, however, needs an independent dynamic state.
        circuit.integration_steps = Self::ensure_pss_source_contract(
            &circuit,
            config.period(),
            config.points_per_period,
            config.is_autonomous(),
            abort,
        )?;
        // POINTS is the starting resolution. Preserve source defaults in
        // config while moving an exact Nyquist request off the boundary.
        if config.num_harmonics >= circuit.integration_steps.div_ceil(2) {
            circuit.integration_steps =
                circuit.integration_steps.checked_mul(2).ok_or_else(|| {
                    PssError::InvalidConfig("PSS starting grid size overflowed".to_owned())
                })?;
        }
        let delay_steps = circuit
            .tlines
            .iter()
            .filter(|line| !line.is_memoryless_two_port())
            .map(|line| (2.0 * config.period() / line.delay()).ceil() as usize)
            .max()
            .unwrap_or(0);
        circuit.integration_steps = circuit
            .integration_steps
            .max(delay_steps)
            .max(self.pss_minimum_grid_steps(config.period())?);
        circuit.integration_mesh =
            self.pss_source_mesh(&circuit, &config, circuit.integration_steps, abort)?;
        circuit.configure_delay_basis(
            config.period(),
            circuit.grid_steps(&config),
            self.config.resource_limits,
            abort,
        )?;
        let state_dimension = circuit.state_dimension();
        if config.is_autonomous() && state_dimension == 0 {
            return Err(PssError::NoReactiveElements.into());
        }
        self.ensure_result_values(
            circuit
                .grid_steps(&config)
                .saturating_mul(
                    circuit
                        .matrix_size()
                        .saturating_add(state_dimension)
                        .saturating_add(2),
                )
                .saturating_add(state_dimension.saturating_mul(state_dimension))
                .saturating_add(state_dimension.saturating_mul(2)),
        )?;

        // Use the exact retained operating point when one was supplied. The
        // basis check happens only after full circuit elaboration and matrix
        // construction, so stale or structurally tampered states fail closed.
        // No fresh DC solve is performed on this path.
        self.ensure_dc_paths_to_ground(&circuit)?;
        // The operating point is the analysis's initial step, as a
        // transient's is: a generated model sets its `@(initial_step)`
        // values there, and every later step of the period keeps them.
        #[cfg(feature = "veriloga-builtins-base")]
        circuit
            .generated_veriloga_devices_mut()
            .set_analysis_step(true, false);
        let initial_solution = match dc_seed {
            Some(seed) => {
                let solution = seed.for_circuit(&circuit)?.into_owned().solution;
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                self.ensure_solved_dc_paths_to_ground(&mut circuit, &mut matrix, &solution)?;
                solution
            }
            None => match circuit.descriptor_initial_solution(abort)? {
                Some(solution) => solution,
                None => self.solve_dc_operating_point_with_abort(
                    netlist,
                    &mut circuit,
                    &mut matrix,
                    abort,
                )?,
            },
        };

        // A closed descriptor supplies a consistent instantaneous seed
        // even when OP-only IC clamps would duplicate ideal source equations.
        self.pss_initialize_reactive_state(&mut circuit, &initial_solution)?;
        circuit.initialize_prescribed_currents()?;
        circuit.kept_charges = PssKeptCharges::starting_from(match dc_seed {
            Some(_) => Some(circuit.extract_state()),
            None if config.is_autonomous() => None,
            None => self.pss_transient_start(netlist, &circuit, abort)?,
        });

        // ==================================================================
        // Phase 1: Stabilization (tstab)
        // ==================================================================
        let period = config.period();
        let (stabilized_waveform, mut current_state) = self.pss_run_stabilization(
            &mut circuit,
            &mut matrix,
            &initial_solution,
            &config,
            abort,
        )?;

        self.pss_fix_phase_turns(
            &mut circuit,
            &mut matrix,
            &mut current_state,
            &config,
            abort,
        )?;

        // ==================================================================
        // Phase 2: Period Detection (for autonomous oscillators)
        // ==================================================================
        let detected_period = if config.is_autonomous() && config.auto_period {
            // Detection only seeds the Newton iteration (the period is now a
            // shooting unknown closed by the phase condition), so a low-
            // confidence detection falls back to the configured guess
            // instead of aborting the analysis.
            self.pss_detect_oscillator_period(&stabilized_waveform, &config)
                .unwrap_or_else(|_| config.period())
        } else {
            period
        };

        // Period detection may move an autonomous seed far from its authored
        // guess, and a phase may turn faster than any authored clock. Resolve
        // the method-of-steps grid before Newton fixes it.
        let detected_delay_steps = circuit
            .tlines
            .iter()
            .filter(|line| !line.is_memoryless_two_port())
            .map(|line| (2.0 * detected_period / line.delay()).ceil() as usize)
            .max()
            .unwrap_or(0)
            .max(self.pss_minimum_grid_steps(detected_period)?)
            .max(
                circuit
                    .phases
                    .more_grid_steps(circuit.grid_steps(&config))?,
            );
        if detected_delay_steps > circuit.integration_steps {
            circuit.integration_steps = detected_delay_steps;
            circuit.integration_mesh =
                self.pss_source_mesh(&circuit, &config, detected_delay_steps, abort)?;
            circuit.configure_delay_basis(
                config.period(),
                circuit.grid_steps(&config),
                self.config.resource_limits,
                abort,
            )?;
            current_state = circuit.extract_state();
            self.ensure_pss_refinement_capacity(&circuit, 0, circuit.grid_steps(&config), false)?;
        }

        // Qualify the discrete orbit against a fully solved refined grid.
        // Source defaults remain authored by config, while the worker-owned
        // integration_steps is shared by every perturbation on a given mesh.
        let mut coarse = self.pss_solve_grid(
            &mut circuit,
            &mut matrix,
            &config,
            ShootingState::new(current_state, detected_period),
            None,
            abort,
        )?;
        let mut iteration = coarse.iterations;
        // The last Jacobian differentiated on a mesh that chord steps have
        // since carried to finer meshes without differentiating them.
        let mut chord_jacobian: Option<Vec<Vec<Value>>> = None;
        loop {
            coarse = self.pss_resolve_delay_corners(
                &mut circuit,
                &mut matrix,
                &config,
                coarse,
                &mut iteration,
                abort,
            )?;
            let steps = circuit.grid_steps(&config);
            let coarse_mesh = circuit.integration_mesh.clone();
            let coarse_delay_basis = circuit.delay_basis.clone();
            let finer_steps = match &coarse_mesh {
                Some(mesh) => mesh.refinement_steps(abort)?,
                None => steps.checked_mul(2).ok_or_else(|| {
                    PssError::InvalidConfig("PSS refinement grid size overflowed".to_owned())
                })?,
            };
            self.ensure_pss_refinement_capacity(&circuit, steps, finer_steps, false)?;
            let refinement = coarse_mesh
                .as_ref()
                .map(|mesh| mesh.refined(abort))
                .transpose()?;
            let retained = refinement.map(|(mesh, indices)| {
                circuit.integration_mesh = Some(mesh);
                indices
            });
            circuit.integration_steps = finer_steps;
            let resamples_delay_basis = circuit
                .tlines
                .iter()
                .any(|line| !line.is_memoryless_two_port());
            let fine_initial_state = if resamples_delay_basis {
                self.pss_set_reactive_state(&mut circuit, &coarse.state.x0)?;
                circuit.delay_basis = circuit
                    .delay_basis
                    .refined(self.config.resource_limits, abort)?;
                circuit.extract_state()
            } else {
                coarse.state.x0.clone()
            };
            self.ensure_pss_refinement_capacity(&circuit, steps, finer_steps, false)?;
            let has_precision_floor = circuit
                .integration_mesh
                .as_ref()
                .map(|mesh| {
                    mesh.refinement_steps(abort)
                        .map(|count| count < 2 * finer_steps)
                })
                .transpose()?
                .unwrap_or(false);
            if has_precision_floor {
                self.ensure_pss_refinement_capacity(&circuit, steps, finer_steps, true)?;
            }
            let fine = self
                .pss_solve_grid(
                    &mut circuit,
                    &mut matrix,
                    &config,
                    ShootingState::new(fine_initial_state, coarse.state.period),
                    // A refined delay basis re-samples the wave coordinates.
                    if resamples_delay_basis {
                        Some(PssChord::FixedPoint)
                    } else {
                        coarse
                            .jacobian
                            .as_deref()
                            .or(chord_jacobian.as_deref())
                            .map(PssChord::Mesh)
                    },
                    abort,
                )
                .map_err(|error| match error {
                    SimulationError::ConvergenceFailed(count) => {
                        SimulationError::ConvergenceFailed(iteration.saturating_add(count))
                    }
                    other => other,
                })?;
            iteration += fine.iterations;
            if has_precision_floor {
                // Adjacent floating-point times cannot be bisected. Preserve
                // both clocks and qualify their effect with a separately
                // solved orbit using BE versus trapezoidal on those intervals.
                circuit.probe_precision_floor = true;
                let probe = self.pss_solve_grid(
                    &mut circuit,
                    &mut matrix,
                    &config,
                    ShootingState::new(fine.state.x0.clone(), fine.state.period),
                    match fine.jacobian.as_deref() {
                        Some(jacobian) => Some(PssChord::Mesh(jacobian)),
                        None if resamples_delay_basis => Some(PssChord::FixedPoint),
                        None => coarse
                            .jacobian
                            .as_deref()
                            .or(chord_jacobian.as_deref())
                            .map(PssChord::Mesh),
                    },
                    abort,
                );
                circuit.probe_precision_floor = false;
                let probe = probe.map_err(|error| match error {
                    SimulationError::ConvergenceFailed(count) => {
                        SimulationError::ConvergenceFailed(iteration.saturating_add(count))
                    }
                    other => other,
                })?;
                iteration += probe.iterations;
                let floor_error = self.pss_grid_refinement_error(
                    &circuit,
                    &fine,
                    &probe,
                    PssSampleMap::Identical,
                    abort,
                )?;
                if floor_error > 1.0 {
                    return Err(PssError::InvalidConfig(format!(
                        "PSS integration reached floating-point time precision: alternate-method waveform error {floor_error:.6e} exceeds tolerance on an interval with no representable refinement point"
                    ))
                    .into());
                }
            }
            let samples = retained
                .as_deref()
                .map_or(PssSampleMap::Doubled, PssSampleMap::Retained);
            if let Some(refusal) = fine
                .phases
                .refusal(&coarse.phases, &config, fine.state.period)
            {
                return Err(refusal);
            }
            if let Some(refusal) =
                fine.kept_charges
                    .refusal(&coarse.kept_charges, &fine.state, &config)
            {
                return Err(refusal);
            }
            let error = self.pss_grid_refinement_error(&circuit, &coarse, &fine, samples, abort)?;
            if config.verbose {
                log::debug!(
                    "PSS grid {steps} -> {finer_steps}: normalized waveform error {error:.6e}"
                );
            }
            if error <= 1.0 && self.pss_waveform_within_step_ceiling(&coarse.waveform) {
                circuit.integration_steps = steps;
                circuit.integration_mesh = coarse_mesh;
                circuit.delay_basis = coarse_delay_basis;
                circuit.phases = coarse.phases.clone();
                circuit.kept_charges = coarse.kept_charges.clone();
                break;
            }
            let previous = std::mem::replace(&mut coarse, fine);
            if coarse.jacobian.is_some() {
                chord_jacobian = None;
            } else if previous.jacobian.is_some() {
                chord_jacobian = previous.jacobian;
            }
        }
        // A finer grid may resolve its steps to rounding after this one
        // closed. The orbit is verified and published on that traversal, so
        // close it there again, from its own state and Jacobian; the
        // refinement verdict stands, the two traversals parting by no more
        // than the transient's tolerance.
        if coarse.steps_to_rounding != circuit.steps_to_rounding {
            let reclosed = self
                .pss_solve_grid(
                    &mut circuit,
                    &mut matrix,
                    &config,
                    ShootingState::new(coarse.state.x0.clone(), coarse.state.period),
                    coarse.jacobian.as_deref().map(PssChord::Mesh),
                    abort,
                )
                .map_err(|error| match error {
                    SimulationError::ConvergenceFailed(count) => {
                        SimulationError::ConvergenceFailed(iteration.saturating_add(count))
                    }
                    other => other,
                })?;
            iteration += reclosed.iterations;
            coarse = PssGridSolution {
                jacobian: reclosed.jacobian.or(coarse.jacobian),
                ..reclosed
            };
        }
        let PssGridSolution {
            state: mut shooting_state,
            jacobian: preconditioner_jacobian,
            waveform: qualified_waveform,
            ..
        } = coarse;
        drop(qualified_waveform);
        let detected_period = shooting_state.period;
        let mut solver = ShootingNewtonSolver::new(config.tolerance)
            .with_abstol(config.abstol)
            .with_damping(config.damping_factor);

        // ==================================================================
        // Phase 4: Build Result
        // ==================================================================
        // Verify a fresh traversal from the reported initial state. Newton's
        // convergence flag alone cannot authenticate an orbit whose cached
        // state or accepted history leaks between shooting evaluations.
        self.pss_set_reactive_state(&mut circuit, &shooting_state.x0)?;
        let (verified_final, waveform) = self.pss_simulate_one_period::<true>(
            &mut circuit,
            &mut matrix,
            detected_period,
            &config,
            abort,
        )?;
        let waveform = waveform.expect("recorded period traversal returns its waveform");
        shooting_state.x_t = verified_final;
        circuit.compute_period_residual(&mut shooting_state);
        if !solver.check_convergence(&shooting_state) {
            return Err(SimulationError::Circuit(format!(
                "PSS orbit verification failed on a fresh traversal: residual {:.6e}",
                shooting_state.residual_norm(),
            )));
        }
        // An oscillator that has not started by the end of stabilization
        // (always so with none: the search then starts at the operating
        // point) closes the period at once on the point it rests at, which
        // repeats after any period. That is not the oscillation asked for,
        // and its period would only be the guess.
        if config.is_autonomous() && self.pss_orbit_holds_still(&waveform, &config) {
            return Err(PssError::NoOscillation.into());
        }
        // A nonlinear Newton Jacobian belongs to the state before its
        // correction, so qualify it again at the reported state and period.
        // For a driven linear circuit the period map is affine in x0: its
        // Jacobian is independent of bias and already describes this orbit.
        // A mesh closed by fixed-point steps alone, such as a delay basis
        // whose reflections contract each period, holds no Jacobian; its
        // affine map uses the variational recurrence when admitted and
        // unit-scale differences otherwise.
        self.pss_set_reactive_state(&mut circuit, &shooting_state.x0)?;
        let affine = Self::pss_period_map_is_affine(&circuit, &config);
        let monodromy = match preconditioner_jacobian.filter(|_| affine) {
            Some(mut jacobian) => {
                for (index, row) in jacobian.iter_mut().enumerate() {
                    row[index] += 1.0;
                }
                jacobian
            }
            None => self.pss_compute_monodromy(
                &circuit,
                &shooting_state,
                PssJacobianProbe {
                    period: detected_period,
                    config: &config,
                    fd_step: PSS_FD_STEP,
                },
                affine,
                abort,
            )?,
        };
        let orbit_kind = if config.is_autonomous() {
            FloquetOrbitKind::Autonomous
        } else {
            FloquetOrbitKind::Driven
        };
        let (floquet_multipliers, floquet_evidence) = if monodromy.is_empty() {
            (Vec::new(), FloquetSpectrumEvidence::NoDynamicModes)
        } else {
            solver
                .compute_floquet_spectrum_with_abort(&monodromy, abort)
                .map_err(|error| match error {
                    FloquetSpectrumError::Aborted => SimulationError::Aborted,
                    FloquetSpectrumError::Numerical(message) => SimulationError::Circuit(format!(
                        "PSS Floquet spectrum qualification failed: {message}"
                    )),
                })?
        };
        // Build PssResult
        let mut pss_result = self.pss_build_result(
            &waveform,
            detected_period,
            iteration,
            shooting_state.residual_norm(),
            config.is_autonomous(),
        );
        Self::publish_label_currents(&mut pss_result, &circuit, netlist);
        Self::mark_instance_unknowns(&mut pss_result, &circuit);
        pss_result.set_floquet_spectrum(floquet_multipliers.clone(), floquet_evidence, orbit_kind);
        let is_stable = pss_result.is_stable();

        Ok((
            PssAnalysisResult {
                result: pss_result,
                iterations: iteration,
                final_residual: shooting_state.residual_norm(),
                period: detected_period,
                monodromy,
                mesh: Vec::new(),
                recurrence_confirmed: false,
                floquet_multipliers,
                is_stable,
            },
            circuit,
            matrix,
            shooting_state.x0.clone(),
        ))
    }

    /// Solve one deterministic mesh. Grid refinement happens only between
    /// complete solves; every Jacobian/monodromy perturbation replays this mesh.
    ///
    /// A driven solve may start from the Jacobian of another mesh of the same
    /// shooting basis, such as the coarser grid whose orbit seeds this one.
    /// The two period maps differ only by their discretization, so chord
    /// steps with that Jacobian close the orbit at one traversal each, where
    /// a fresh central-difference Jacobian costs two traversals per state.
    /// A chord step is repeated only while each one cuts the residual by
    /// `PSS_CHORD_CONTRACTION`; otherwise the solve differentiates its own
    /// mesh. Convergence is certified on this mesh's traversal either way,
    /// and the returned Jacobian is only ever one differentiated on it.
    ///
    /// A driven circuit without nonlinear devices or state-dependent line
    /// interpolation has an affine period map, whose Jacobian on a mesh is a
    /// constant up to the traversal's own roundoff. Such a solve
    /// differentiates its mesh at most once, by one unit-scale traversal per
    /// column, and takes every later direct Newton step with that Jacobian;
    /// a residual random walk at the shooting tolerance then costs one
    /// traversal per step instead of a fresh Jacobian or a matrix-free
    /// refinement. A nonlinear map's reused Jacobian is returned only while
    /// the converged state stays inside the difference stencil it was taken
    /// with; an affine map's is returned wherever the state converged.
    fn pss_solve_grid(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        config: &PssConfig,
        mut shooting_state: ShootingState,
        chord: Option<PssChord<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<PssGridSolution, SimulationError> {
        let mut solver = ShootingNewtonSolver::new(config.tolerance)
            .with_abstol(config.abstol)
            .with_damping(config.damping_factor);

        circuit.phases.clear_gaps();
        circuit.kept_charges.clear_gaps();
        shooting_state.set_least_scales(circuit.phases.scales());
        // The current of a loaded `ddt()` winding differs from its operand by
        // what the lag leaves for the voltage, and that part is what has to
        // meet the tolerance.
        shooting_state.set_fineness(circuit.derivative_windings().map(|coordinate| {
            let lag = DERIVATIVE_LAG / config.points_per_period as Value;
            (coordinate, std::f64::consts::TAU * lag)
        }));
        let mut detected_period = shooting_state.period;
        let mut iteration = 0;
        // A previously materialized Jacobian remains useful as a right
        // preconditioner even after a matrix-free step makes it too stale for
        // Floquet reporting.
        let mut preconditioner_jacobian: Option<Vec<Vec<Value>>> = None;
        let mut chord = chord.filter(|chord| {
            !config.is_autonomous()
                && match chord {
                    PssChord::Mesh(jacobian) => jacobian.len() == shooting_state.dimension(),
                    PssChord::FixedPoint => true,
                }
        });
        let mut chord_residual: Option<Value> = None;
        let affine = Self::pss_period_map_is_affine(circuit, config);
        // A recurrence that states the map's Jacobian exactly needs no
        // matrix-free refinement.
        let exact = affine || self.pss_admits_variational(circuit, config);
        // Set once a direct step reuses the mesh's Jacobian. That Jacobian
        // then belongs to an earlier iterate, and a nonlinear map's is
        // returned for Floquet reporting only when the converged state still
        // lies inside the central-difference stencil it was differentiated
        // with.
        let mut reused_jacobian = false;
        let mut jacobian_origin: Vec<Value> = Vec::new();
        // The residual a Newton step differentiated at its own state left
        // from. A step that does not halve it near an orbit meets the
        // map's convergence noise, which no Jacobian removes.
        let mut newton_residual: Option<Value> = None;

        loop {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // Simulate one nominal period and freeze its integral amplitudes
            // before any finite-difference worker is cloned or perturbed.
            circuit.phases.wrap(&mut shooting_state.x0);
            self.pss_set_reactive_state(circuit, &shooting_state.x0)?;
            circuit.begin_integral_scale_observation();

            let (x_t, waveform) = self.pss_simulate_one_period::<true>(
                circuit,
                matrix,
                detected_period,
                config,
                abort,
            )?;
            let waveform = waveform.expect("recorded period traversal returns its waveform");
            circuit.finish_integral_scale_observation(detected_period);

            shooting_state.x_t = x_t;
            circuit.compute_period_residual(&mut shooting_state);
            let integrals = circuit.physical_state_dimension();
            let integrals = &shooting_state.x0
                [integrals..integrals + circuit.behavioral_sources.integral_count()];
            circuit.kept_charges.observe(&waveform, integrals);
            if let Some(previous) = newton_residual.take()
                && !affine
                && !circuit.steps_to_rounding
                && shooting_state.residual_norm() > (1.0 - 0.5 * solver.damping) * previous
            {
                // This traversal's steps stopped at the transient's tests,
                // so its residual belongs to the map being left: traverse
                // the state again with them resolved to rounding before
                // judging it, lest the orbit close on a traversal no later
                // one repeats.
                circuit.steps_to_rounding = true;
                iteration += 1;
                continue;
            }
            if config.verbose {
                log::debug!(
                    "PSS iteration {}: period={:.6e}s residual={:.6e}",
                    iteration,
                    detected_period,
                    shooting_state.residual_norm()
                );
            }

            // Convergence needs the residual and, on a driven orbit, the
            // state error the latest Jacobian predicts from it: a mode whose
            // Floquet multiplier is near one passes the residual test far
            // from its orbit. A correction outside its tolerance is the next
            // step. A fixed-point chord's Jacobian is `-I`, so its correction
            // is the residual itself; a mesh with no Jacobian yet
            // differentiates its own.
            let residual_converged = solver.check_convergence(&shooting_state);
            let mut correction = None;
            if residual_converged && !config.is_autonomous() && shooting_state.dimension() > 0 {
                let predicted = match (preconditioner_jacobian.as_deref(), chord) {
                    (Some(jacobian), _) | (None, Some(PssChord::Mesh(jacobian))) => self
                        .pss_solve_with_integral_constants(
                            circuit,
                            &shooting_state,
                            jacobian,
                            &shooting_state.residual,
                            config,
                            abort,
                        )?,
                    (None, Some(PssChord::FixedPoint)) => shooting_state.residual.clone(),
                    (None, None) => {
                        let (delta, jacobian) = self.pss_compute_newton_step(
                            circuit,
                            &shooting_state,
                            PssJacobianProbe {
                                period: detected_period,
                                config,
                                fd_step: PSS_FD_STEP,
                            },
                            if affine {
                                PssColumnStencil::Affine {
                                    endpoint: &shooting_state.x_t,
                                }
                            } else {
                                PssColumnStencil::Central
                            },
                            abort,
                        )?;
                        preconditioner_jacobian = Some(jacobian);
                        jacobian_origin.clone_from(&shooting_state.x0);
                        reused_jacobian = false;
                        delta
                    }
                };
                if !solver.check_state_correction(&shooting_state, &predicted)
                    || !circuit.plate_correction_resolved(&waveform, &predicted, config)
                {
                    if config.verbose {
                        log::debug!(
                            "PSS iteration {iteration}: residual converged, predicted state correction {:.6e} exceeds tolerance",
                            predicted
                                .iter()
                                .fold(0.0, |norm: Value, value| norm.max(value.abs()))
                        );
                    }
                    correction = Some(predicted);
                }
            }
            if residual_converged && correction.is_none() {
                let jacobian = preconditioner_jacobian.filter(|_| {
                    !reused_jacobian
                        || affine
                        || self.pss_state_within_jacobian_stencil(
                            circuit,
                            &jacobian_origin,
                            &shooting_state.x0,
                        )
                });
                return Ok(PssGridSolution {
                    state: shooting_state,
                    waveform,
                    iterations: iteration,
                    jacobian,
                    steps_to_rounding: circuit.steps_to_rounding,
                    phases: circuit.phases.clone(),
                    kept_charges: circuit.kept_charges.clone(),
                });
            }
            if iteration >= config.max_iterations {
                return Err(PssError::ConvergenceFailed {
                    iterations: iteration,
                    residual: shooting_state.residual_norm(),
                }
                .into());
            }
            // A nonconverged orbit is not retained while sensitivity workers
            // integrate their state-only perturbations.
            drop(waveform);

            if let Some(delta) = correction {
                if affine || circuit.steps_to_rounding {
                    if chord.is_some() {
                        chord_residual = Some(shooting_state.residual_norm());
                    }
                    shooting_state.update_x0(&delta, solver.damping);
                } else {
                    // A nonlinear map's steps stop at the transient's
                    // tolerance, and a slowly settling mode's correction
                    // reads that noise magnified by 1/(1 - lambda). Resolve
                    // the steps to rounding and traverse the state again.
                    circuit.steps_to_rounding = true;
                }
                iteration += 1;
                continue;
            }

            if let Some(step) = chord {
                let residual = shooting_state.residual_norm();
                if chord_residual
                    .is_none_or(|previous| residual <= PSS_CHORD_CONTRACTION * previous)
                {
                    let delta = match step {
                        PssChord::Mesh(jacobian) => self.pss_solve_with_integral_constants(
                            circuit,
                            &shooting_state,
                            jacobian,
                            &shooting_state.residual,
                            config,
                            abort,
                        )?,
                        PssChord::FixedPoint => shooting_state.residual.clone(),
                    };
                    if solver.check_state_correction(&shooting_state, &delta)
                        && circuit.take_gaps(&shooting_state, config)
                    {
                        iteration += 1;
                        continue;
                    }
                    shooting_state.update_x0(&delta, solver.damping);
                    chord_residual = Some(residual);
                    iteration += 1;
                    continue;
                }
                chord = None;
            }

            // Compute Newton step using a finite-difference Jacobian whose
            // columns integrate perturbed periods in parallel on per-worker
            // circuit clones (pure per-column work — deterministic).
            if config.is_autonomous() {
                // Oscillators: the period is a Newton unknown alongside the
                // state, closed by a Poincare phase condition.
                let krylov_step = if shooting_state.dimension() >= PSS_KRYLOV_STATE_THRESHOLD {
                    if let Some(jacobian) = preconditioner_jacobian.as_deref() {
                        self.pss_compute_autonomous_newton_step_krylov(
                            circuit,
                            &shooting_state,
                            PssJacobianProbe {
                                period: detected_period,
                                config,
                                fd_step: PSS_FD_STEP,
                            },
                            jacobian,
                            abort,
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                let (delta, delta_t) = if let Some(step) = krylov_step {
                    if config.verbose {
                        log::debug!("PSS autonomous Newton-Krylov step accepted");
                    }
                    step
                } else {
                    let (delta, delta_t, jacobian) = self.pss_compute_autonomous_newton_step(
                        circuit,
                        &shooting_state,
                        PssJacobianProbe {
                            period: detected_period,
                            config,
                            fd_step: PSS_FD_STEP,
                        },
                        abort,
                    )?;
                    preconditioner_jacobian = Some(jacobian);
                    (delta, delta_t)
                };
                shooting_state.update_x0(&delta, solver.damping);
                let max_dt = config.max_period_change * detected_period;
                detected_period += (solver.damping * delta_t).clamp(-max_dt, max_dt);
                shooting_state.period = detected_period;
            } else {
                // An affine map's Jacobian is exact at every state, so a
                // direct step with it needs no matrix-free refinement. That
                // refinement cannot hold a phase or a charge that nothing
                // answers.
                let krylov_step = if !affine
                    && !exact
                    && circuit.phases.is_empty()
                    && circuit.kept_charges.is_empty()
                    && shooting_state.dimension() >= PSS_KRYLOV_STATE_THRESHOLD
                {
                    if let Some(jacobian) = preconditioner_jacobian.as_deref() {
                        self.pss_compute_newton_step_krylov(
                            circuit,
                            &shooting_state,
                            PssJacobianProbe {
                                period: detected_period,
                                config,
                                fd_step: PSS_FD_STEP,
                            },
                            jacobian,
                            abort,
                        )?
                    } else {
                        None
                    }
                } else {
                    None
                };
                let delta = if let Some(delta) = krylov_step {
                    if config.verbose {
                        log::debug!("PSS driven Newton-Krylov step accepted");
                    }
                    delta
                } else if affine && let Some(jacobian) = preconditioner_jacobian.as_deref() {
                    reused_jacobian = true;
                    self.pss_solve_with_integral_constants(
                        circuit,
                        &shooting_state,
                        jacobian,
                        &shooting_state.residual,
                        config,
                        abort,
                    )?
                } else {
                    let (delta, jacobian) = self.pss_compute_newton_step(
                        circuit,
                        &shooting_state,
                        PssJacobianProbe {
                            period: detected_period,
                            config,
                            fd_step: PSS_FD_STEP,
                        },
                        if affine {
                            PssColumnStencil::Affine {
                                endpoint: &shooting_state.x_t,
                            }
                        } else {
                            PssColumnStencil::Central
                        },
                        abort,
                    )?;
                    preconditioner_jacobian = Some(jacobian);
                    jacobian_origin.clone_from(&shooting_state.x0);
                    reused_jacobian = false;
                    newton_residual = Some(shooting_state.residual_norm());
                    delta
                };
                if solver.check_state_correction(&shooting_state, &delta)
                    && circuit.take_gaps(&shooting_state, config)
                {
                    iteration += 1;
                    continue;
                }
                shooting_state.update_x0(&delta, solver.damping);
            }

            iteration += 1;
        }
    }

    /// Whether an orbit holds still: no node voltage or branch current moves
    /// over the period by more than the transient's absolute tolerance plus
    /// the shooting tolerance's share of its size, which is less than either
    /// can tell from a state that does not move at all.
    fn pss_orbit_holds_still(&self, waveform: &TransientResult, config: &PssConfig) -> bool {
        let still = |trace: &Vec<Value>, abstol: Value| {
            let (low, high) = trace.iter().fold(
                (Value::INFINITY, Value::NEG_INFINITY),
                |(low, high), &value| (low.min(value), high.max(value)),
            );
            high - low <= abstol + config.tolerance * low.abs().max(high.abs())
        };
        waveform
            .voltages
            .iter()
            .all(|trace| still(trace, self.voltage_abstol()))
            && waveform
                .branch_currents
                .iter()
                .all(|trace| still(trace, self.current_abstol()))
    }

    /// Whether a converged state lies inside the central-difference stencil
    /// of a Jacobian differentiated at `origin`, so that the Jacobian is as
    /// valid there as one differentiated afresh.
    fn pss_state_within_jacobian_stencil(
        &self,
        circuit: &PssCircuit,
        origin: &[Value],
        state: &[Value],
    ) -> bool {
        origin.len() == state.len()
            && origin
                .iter()
                .zip(state)
                .enumerate()
                .all(|(index, (&origin, &state))| {
                    (state - origin).abs()
                        <= PSS_FD_STEP
                            * circuit.perturbation_scale(
                                index,
                                origin,
                                self.current_abstol() / self.voltage_abstol(),
                                self.config.convergence_config.charge_abstol
                                    / self.voltage_abstol(),
                            )
                })
    }

    fn ensure_pss_refinement_capacity(
        &self,
        circuit: &PssCircuit,
        coarse_steps: usize,
        fine_steps: usize,
        precision_floor_probe: bool,
    ) -> Result<(), SimulationError> {
        // Derivative workers retain only endpoint state. Keep the coarse
        // orbit, the current fine orbit, mesh/index storage and dense shooting
        // workspace. Floor qualification retains one additional solved orbit.
        let dimension = circuit.state_dimension();
        self.ensure_result_values(
            coarse_steps
                .saturating_add(fine_steps.saturating_mul(if precision_floor_probe {
                    2
                } else {
                    1
                }))
                .saturating_add(4)
                .saturating_mul(circuit.matrix_size().saturating_add(4))
                .saturating_add(dimension.saturating_mul(dimension).saturating_mul(4))
                .saturating_add(dimension.saturating_mul(6)),
        )
    }

    /// Compare complete solved orbits at identical phase coordinates. Fixed
    /// meshes make the shooting derivatives smooth; adaptation is outside
    /// Newton, and separately controls voltage and current waveform accuracy.
    fn pss_grid_refinement_error(
        &self,
        circuit: &PssCircuit,
        coarse: &PssGridSolution,
        fine: &PssGridSolution,
        samples: PssSampleMap<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<Value, SimulationError> {
        let coarse = &coarse.waveform;
        let fine = &fine.waveform;
        let sample_count_matches = match samples {
            PssSampleMap::Doubled => fine.time.len() == 2 * coarse.time.len().saturating_sub(1) + 1,
            PssSampleMap::Retained(indices) | PssSampleMap::Enriched(indices) => {
                indices.len() == coarse.time.len()
            }
            PssSampleMap::Identical => fine.time.len() == coarse.time.len(),
        };
        if coarse.time.len() < 2
            || !sample_count_matches
            || coarse.voltages.len() != fine.voltages.len()
            || coarse.branch_currents.len() != fine.branch_currents.len()
        {
            return Err(SimulationError::Circuit(
                "PSS refinement trajectories have inconsistent dimensions".to_owned(),
            ));
        }
        for index in 0..coarse.time.len() {
            if index & 0x3ff == 0 && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let mapped = samples.index(index);
            if mapped >= fine.time.len()
                || (index == 0 && mapped != 0)
                || (index > 0 && mapped <= samples.index(index - 1))
                || (index == coarse.time.len() - 1 && mapped != fine.time.len() - 1)
            {
                return Err(SimulationError::Circuit(
                    "PSS refinement trajectories have an invalid sample map".to_owned(),
                ));
            }
        }
        let coarse_period = *coarse.time.last().unwrap();
        let fine_period = *fine.time.last().unwrap();
        let period_scale = coarse_period.max(fine_period);
        let tolerances = self.periodic_refinement_tolerances();
        let reltol = tolerances.reltol;
        let mut error = (coarse_period / period_scale - fine_period / period_scale).abs() / reltol;
        // For a uniform nested grid, taking every second sample folds
        // each unresolved complex bin into one retained bin. Measure those
        // aliases on the fine orbit directly. One plan and workspace serve
        // all channels and the repeated endpoint is excluded.
        let mut spectral = None;
        let channels = coarse
            .voltages
            .iter()
            .zip(&fine.voltages)
            .enumerate()
            .map(|(index, pair)| {
                (
                    pair,
                    circuit.solution_abstol(
                        index,
                        self.voltage_abstol(),
                        self.current_abstol(),
                        self.config.convergence_config.charge_abstol,
                    ),
                )
            })
            .chain(
                coarse
                    .branch_currents
                    .iter()
                    .zip(&fine.branch_currents)
                    .map(|pair| (pair, self.current_abstol())),
            );
        for (index, ((coarse_values, fine_values), abstol)) in channels.enumerate() {
            // The estimator normalizes current/charge states into voltage
            // units. Use that same scale here, and retain the circuit's
            // physical accuracy floor when TIMEINT asks for a looser bound.
            let abstol = tolerances.abstol(abstol);
            if coarse_values.len() != coarse.time.len() || fine_values.len() != fine.time.len() {
                return Err(SimulationError::Circuit(
                    "PSS refinement waveform has an inconsistent sample count".to_owned(),
                ));
            }
            let mut peak: Value = 0.0;
            for (index, &value) in coarse_values.iter().chain(fine_values).enumerate() {
                if index & 0x3ff == 0 && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if !value.is_finite() {
                    return Err(SimulationError::Circuit(
                        "PSS refinement waveform is non-finite".to_owned(),
                    ));
                }
                peak = peak.max(value.abs());
            }
            let tolerance = RefinementTolerance::from_peak(peak, reltol, abstol);
            for (index, &a) in coarse_values.iter().enumerate() {
                if index & 0x3ff == 0 && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let b = fine_values[samples.index(index)];
                error = error.max(tolerance.deviation(a, b));
            }
            // Only node potentials are point samples on every phase.
            // Companion branch currents contain one-sided differences and
            // the trapezoidal derivative's alternating mode. Their shared
            // clocks above still have to agree under step doubling.
            if (index >= coarse.voltages.len() && !matches!(samples, PssSampleMap::Enriched(_)))
                || error > 0.5
                || peak == 0.0
            {
                continue;
            }
            // A prescribed winding current can give the terminal voltage a
            // step (L di/dt) at the end of a linear ramp. The published value
            // there is the outgoing limit. A Fourier tail from that known
            // step does not establish an unresolved interior feature. Only
            // exempt a channel if *every* new clock lies on the sampled
            // line or its incoming one-sided continuation to roundoff.
            if circuit.has_prescribed_winding()
                && matches!(samples, PssSampleMap::Doubled | PssSampleMap::Retained(_))
            {
                let roundoff = RefinementTolerance::from_peak(
                    peak,
                    512.0 * Value::EPSILON,
                    Value::from_bits(1),
                );
                let mut resolved = true;
                for (i, ends) in coarse_values.windows(2).enumerate() {
                    if i & 0x3ff == 0 && abort.is_aborted() {
                        return Err(SimulationError::Aborted);
                    }
                    let a = samples.index(i);
                    let b = samples.index(i + 1);
                    if b == a + 1 {
                        continue;
                    }
                    let dt = fine.time[a + 1] - fine.time[a];
                    let weight = dt / (fine.time[b] - fine.time[a]);
                    if roundoff.deviation_from_line((ends[0], ends[1]), weight, fine_values[a + 1])
                        <= 1.0
                    {
                        continue;
                    }
                    if i > 0 {
                        let previous = fine.time[a] - fine.time[samples.index(i - 1)];
                        let ratio = dt / previous;
                        if ratio <= 1.0
                            && roundoff.deviation_from_line(
                                (ends[0], coarse_values[i - 1]),
                                -ratio,
                                fine_values[a + 1],
                            ) <= 1.0
                        {
                            continue;
                        }
                    }
                    resolved = false;
                    break;
                }
                if resolved {
                    continue;
                }
            }
            if matches!(samples, PssSampleMap::Doubled) {
                let count = fine.time.len() - 1;
                let (fft, data, scratch) = spectral.get_or_insert_with(|| {
                    use rustfft::{FftPlanner, num_complex::Complex};
                    let fft = FftPlanner::<Value>::new().plan_fft_forward(count);
                    let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
                    (fft, vec![Complex::default(); count], scratch)
                });
                for (out, &value) in data.iter_mut().zip(fine_values) {
                    *out = (value / peak).into();
                }
                fft.process_with_scratch(data, scratch);
                // Each alias is a complex coefficient. Test them individually:
                // summing magnitudes would charge unrelated solver roundoff
                // once per bin and could worsen with each refinement.
                let first = (coarse.time.len() - 1).div_ceil(2);
                let largest = data[first..=count - first]
                    .iter()
                    .map(|z| z.norm_sqr())
                    .fold(0.0, Value::max)
                    .sqrt();
                error = error.max(tolerance.deviation(0.0, (largest / count as Value) * peak));
                let old_peak = coarse_values.iter().map(|v| v.abs()).fold(0.0, Value::max);
                // A narrow pulse can distribute its energy over many bins.
                // A peak absent from a coarse mesh with negligible signal is
                // significant even if no one coefficient exceeds tolerance.
                if old_peak < 0.5 * peak {
                    error = error.max(tolerance.deviation(old_peak, peak));
                }
            }
            if let PssSampleMap::Retained(indices) | PssSampleMap::Enriched(indices) = samples {
                // Newly propagated echoes can be narrower than the old grid.
                // Compare them against its interpolated waveform too; checking
                // only old clocks can otherwise certify an entirely missed pulse.
                for (interval, pair) in indices.windows(2).enumerate() {
                    let left = fine.time[pair[0]];
                    let width = fine.time[pair[1]] - left;
                    for (point, &fine_value) in fine_values
                        .iter()
                        .enumerate()
                        .take(pair[1])
                        .skip(pair[0] + 1)
                    {
                        if point & 0x3ff == 0 && abort.is_aborted() {
                            return Err(SimulationError::Aborted);
                        }
                        let lo = coarse_values[interval];
                        let hi = coarse_values[interval + 1];
                        // A jump landing on an authored or delayed corner
                        // need not follow a ramp. Only new extrema outside
                        // the span of the retained endpoints need resolving.
                        if matches!(samples, PssSampleMap::Enriched(_)) {
                            // A newly propagated echo has no corresponding
                            // corner yet. Retain the physical interpolation
                            // check, including the terminal currents.
                            let weight = (fine.time[point] - left) / width;
                            error = error.max(tolerance.deviation_from_line(
                                (lo, hi),
                                weight,
                                fine_value,
                            ));
                        } else {
                            let nearest = fine_value.clamp(lo.min(hi), lo.max(hi));
                            error = error.max(tolerance.deviation(nearest, fine_value));
                        }
                    }
                }
            }
        }
        // A first-order method's coarse error is twice the difference to
        // its doubled grid in the asymptotic regime. This also covers the
        // first BE interval's current error for second-order traversals.
        Ok(2.0 * error)
    }

    /// Initialize reactive element state from DC solution
    fn pss_initialize_reactive_state(
        &self,
        circuit: &mut PssCircuit,
        dc_solution: &[Value],
    ) -> Result<(), SimulationError> {
        circuit.operating_point_seed = Some(dc_solution.to_vec());
        circuit.seed_charge_history(dc_solution)?;
        Self::initialize_tline_history(&mut circuit.circuit, dc_solution, 0.0);
        let PssCircuit {
            circuit,
            diode_history,
            ..
        } = circuit;
        diode_history.reset_biases(circuit.diodes.devices.iter().map(|diode| {
            let voltage = diode.terminal_voltage(dc_solution);
            (voltage, diode.junction_charge_and_capacitance(voltage).0)
        }));
        // Initialize capacitor voltages
        for (cap_idx, cap) in circuit.capacitors.stamps.iter().enumerate() {
            let np = cap.pp.row;
            let nn = cap.nn.row;
            let v_dc = if np == 0 {
                0.0
            } else {
                dc_solution.get(np - 1).copied().unwrap_or(0.0)
            } - if nn == 0 {
                0.0
            } else {
                dc_solution.get(nn - 1).copied().unwrap_or(0.0)
            };
            circuit.capacitors.v_prev[cap_idx] = v_dc;
            circuit.capacitors.v_prev_prev[cap_idx] = v_dc;
            circuit.capacitors.v_prev_prev_prev[cap_idx] = v_dc;
            circuit.capacitors.i_prev[cap_idx] = 0.0;
            circuit.capacitors.i_eq[cap_idx] = 0.0;
        }

        // Initialize inductor currents
        for l_idx in 0..circuit.inductors.names.len() {
            let np = circuit.inductors.node_pos[l_idx];
            let nn = circuit.inductors.node_neg[l_idx];
            let br = circuit.inductors.branch_indices[l_idx];

            let v_dc = if np == 0 {
                0.0
            } else {
                dc_solution.get(np - 1).copied().unwrap_or(0.0)
            } - if nn == 0 {
                0.0
            } else {
                dc_solution.get(nn - 1).copied().unwrap_or(0.0)
            };
            circuit.inductors.v_prev[l_idx] = v_dc;

            if br > 0 {
                let br_idx = circuit.num_nodes() + br - 1;
                let i_dc = dc_solution.get(br_idx).copied().unwrap_or(0.0);
                circuit.inductors.i_prev[l_idx] = i_dc;
                circuit.inductors.i_prev_prev[l_idx] = i_dc;
                circuit.inductors.i_prev_prev_prev[l_idx] = i_dc;
            }
        }
        circuit.reset_coupled_inductor_pair_state(dc_solution);
        Ok(())
    }

    /// Extract independent physical storage coordinates.
    fn pss_extract_reactive_state(&self, circuit: &PssCircuit) -> Vec<Value> {
        circuit.extract_state()
    }

    /// Install independent shooting coordinates and reset all conjugate
    /// history for the first backward-Euler interval of a pure period map.
    pub(in crate::engine) fn pss_set_reactive_state(
        &self,
        circuit: &mut PssCircuit,
        state: &[Value],
    ) -> Result<(), SimulationError> {
        circuit.set_state(state)
    }

    /// Run stabilization phase (`tstab`)
    fn pss_run_stabilization(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        dc_solution: &[Value],
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(TransientResult, Vec<Value>), SimulationError> {
        let period = config.period();
        let tstab = config.effective_tstab();

        if tstab > 0.0 {
            let max_step = circuit.stabilization_step(dc_solution, period)?;
            circuit.record_phases(tstab, period, max_step);
            let waveform = self.pss_run_tran_internal(
                circuit,
                matrix,
                dc_solution.to_vec(),
                PssTraversal {
                    tstop: tstab,
                    max_step,
                    fixed_grid: false,
                    integration_method: config.integration_method,
                    retain_waveform: true,
                },
                None,
                abort,
            )?;

            let final_state = self.pss_extract_reactive_state(circuit);
            Ok((
                waveform.expect("stabilization requested its waveform"),
                final_state,
            ))
        } else {
            let initial_state = self.pss_extract_reactive_state(circuit);

            let waveform = TransientResult {
                instance_unknowns: Vec::new(),
                potential_units: Vec::new(),
                voltage_impulses: None,
                current_impulses: None,
                time: vec![0.0],
                step_sizes: vec![0.0],
                voltages: (0..circuit.num_nodes())
                    .map(|i| vec![dc_solution.get(i).copied().unwrap_or(0.0)])
                    .collect(),
                branch_currents: Vec::new(),
                num_nodes: circuit.num_nodes(),
                branch_names: Vec::new(),
                node_names: circuit.node_names_sorted(),
                digital_traces: Vec::new(),
                digital_buses: Vec::new(),
                real_traces: Vec::new(),
                hdl_sources: Vec::new(),
                event_only_nodes: Vec::new(),
                unsaved_device_ops: Vec::new(),
                device_op_traces: Vec::new(),
                store_traces: Vec::new(),
                steady_state: None,
                energy: None,
                wave_files: Vec::new(),
                fft_results: Vec::new(),
            };

            Ok((waveform, initial_state))
        }
    }

    /// Detect oscillator period from stabilized waveform
    fn pss_detect_oscillator_period(
        &self,
        waveform: &TransientResult,
        config: &PssConfig,
    ) -> Result<Value, SimulationError> {
        if waveform.voltages.is_empty() || waveform.time.len() < 10 {
            return Err(
                PssError::PeriodDetectionFailed("Insufficient waveform data".to_string()).into(),
            );
        }

        let waveform_index = if let Some(requested_node) = config.oscillator_node.as_deref() {
            waveform
                .node_names
                .iter()
                .position(|node| node.eq_ignore_ascii_case(requested_node.trim()))
                .ok_or_else(|| {
                    PssError::PeriodDetectionFailed(format!(
                        "oscillator node '{requested_node}' is not present in the solved circuit"
                    ))
                })?
        } else {
            0
        };
        let values = waveform.voltages.get(waveform_index).ok_or_else(|| {
            PssError::PeriodDetectionFailed(format!(
                "oscillator node waveform index {waveform_index} is unavailable"
            ))
        })?;
        let max_val = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let min_val = values.iter().cloned().fold(f64::INFINITY, f64::min);

        if (max_val - min_val).abs() < 1e-9 {
            return Err(PssError::PeriodDetectionFailed(
                "No oscillation detected (constant voltage)".to_string(),
            )
            .into());
        }

        let detector = PeriodDetector::with_guess(config.period());
        let estimate = detector.detect(&waveform.time, values);

        if estimate.confidence < 0.3 {
            return Err(PssError::PeriodDetectionFailed(format!(
                "Low confidence: {:.1}%",
                estimate.confidence * 100.0
            ))
            .into());
        }

        Ok(estimate.period)
    }

    /// Simulate one complete period
    fn pss_simulate_one_period<const RETAIN_WAVEFORM: bool>(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        period: Value,
        config: &PssConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, Option<TransientResult>), SimulationError> {
        let max_step = period / circuit.grid_steps(config) as Value;
        if config.is_autonomous() {
            Self::ensure_pss_source_contract(
                circuit,
                period,
                config.points_per_period,
                true,
                abort,
            )?;
            circuit.ensure_regular_prescribed_currents(period, abort)?;
        }

        // Node voltages consistent with the frozen reactive state: they seed
        // the first Newton solve and become the genuine t=0 waveform sample.
        let solution = self.pss_initial_node_solution(circuit, abort)?;

        // The period map must vary smoothly with the shooting state: run on
        // the fixed grid (see pss_run_tran_internal).
        circuit.begin_period_rounding(Self::pss_period_map_is_affine(circuit, config));
        let waveform = self.pss_run_tran_internal(
            circuit,
            matrix,
            solution,
            PssTraversal {
                tstop: period,
                max_step,
                fixed_grid: true,
                integration_method: config.integration_method,
                retain_waveform: RETAIN_WAVEFORM,
            },
            None,
            abort,
        )?;

        let mut final_state = self.pss_extract_reactive_state(circuit);
        circuit.phases.close(&mut final_state);
        circuit.kept_charges.close(&mut final_state);
        Ok((final_state, waveform))
    }

    /// Solve the network at t = 0 with the reactive state held frozen.
    ///
    /// Independent storage-node values are imposed by auxiliary branch equations;
    /// inductor equations impose their accepted currents. Their reactions
    /// supply the instantaneous displacement currents and flux derivatives.
    /// No artificial timestep, stiffness or state drift enters this solve.
    /// The private clone keeps rejected evaluator state and auxiliary matrix
    /// indices out of the live traversal.
    pub(in crate::engine) fn pss_initial_node_solution(
        &self,
        circuit: &mut PssCircuit,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        self.ensure_matrix_unknowns(circuit.matrix_size())?;
        if let Some(solution) = circuit.descriptor_initial_solution(abort)? {
            return Ok(solution);
        }
        let size = circuit.matrix_size();
        let mut initial = circuit.clone();
        // A carried integral holds the value its coordinate gave it: the
        // consistency solve reads each `idt`'s output there, not at its
        // initial condition.
        if initial.generated_integrals.dimension() > 0 {
            let integrals = initial.generated_integrals.extract(&initial.circuit);
            initial
                .generated_integrals
                .hold(&mut initial.circuit, &integrals);
        }
        initial.add_initial_constraints(abort)?;
        self.ensure_matrix_unknowns(initial.matrix_size())?;
        let mut extra = initial.initial_extra_pattern();
        if initial.has_initial_charge_rates() {
            let base = self.build_matrix(&initial)?;
            extra.extend(initial.initial_charge_pattern(&base, abort)?);
        }
        let mut matrix = self.build_matrix_with_extra_pattern(&initial, &extra)?;
        initial.link_indices(&matrix);
        initial.link_initial_charge_pattern(&matrix, abort)?;
        let coeff = CompanionCoefficients::for_method(
            crate::numerics::integration::IntegrationMethod::BackwardEuler,
        );
        let start = initial.initial_solution_guess();
        let step = PssCompanionStep {
            coeff: &coeff,
            t_next: 0.0,
            dt: 1.0,
            initialization: true,
        };
        let mut solved = self.pss_newton_trial(&mut initial, &mut matrix, step, &start, abort)?;
        // The forest's guess leaves every node no storage element reaches at
        // zero. A node a saturating stage sets, such as an amplifier's output
        // behind its feedback resistors, can then swing from one limit to the
        // other on each Newton step. The operating point is the guess a
        // transient's first step starts from.
        if solved.is_none()
            && let Some(seed) = circuit.operating_point_seed.as_deref()
        {
            let mut start = vec![0.0; initial.matrix_size()];
            let known = seed.len().min(size);
            start[..known].copy_from_slice(&seed[..known]);
            solved = self.pss_newton_trial(&mut initial, &mut matrix, step, &start, abort)?;
        }
        match solved {
            Some(mut solution) => {
                solution.truncate(size);
                // Cross-coupled device charge also depends on algebraic node
                // biases resolved by this consistency solve.
                circuit.seed_charge_history(&solution)?;
                Ok(solution)
            }
            None => Err(SimulationError::ConvergenceFailed(
                self.config.max_iterations,
            )),
        }
    }

    /// Compute the shooting sensitivity columns by differences on the
    /// fixed-grid period map, with `F = Phi - I` when `subtract_identity` is
    /// set (Newton Jacobian) or `F = Phi` otherwise (monodromy). The default
    /// CENTRAL stencil differences column j as
    /// `(F(x0 + h e_j) - F(x0 - h e_j)) / 2h`; the fixed integration grid
    /// makes Phi smooth in x0, so the O(h^2) central difference reaches
    /// derivative accuracy the adaptive-grid forward difference never could.
    /// An affine map instead takes one unit-scale step per column (see
    /// [`PssColumnStencil::Affine`]).
    ///
    /// Columns are pure functions of `(x0, j)`, so they parallelize across
    /// per-worker circuit clones with deterministic results. `PssCircuit`
    /// is Send-but-not-Sync (Cell-based device caches), so the work is
    /// chunked AC-sweep-style: one owned clone per worker chunk, matrix
    /// rebuilt per worker (StaticMatrix holds factorization workspaces and
    /// is intentionally not Clone).
    fn pss_sensitivity_columns(
        &self,
        circuit: &PssCircuit,
        x0: &[Value],
        probe: PssJacobianProbe<'_>,
        stencil: PssColumnStencil<'_>,
        subtract_identity: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let n = x0.len();
        if n == 0 {
            return Ok(Vec::new());
        }

        let base_roundoff = circuit.period_roundoff();
        let column = |worker_circuit: &mut PssCircuit,
                      worker_matrix: &mut StaticMatrix,
                      j: usize|
         -> Result<Vec<Value>, SimulationError> {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let scale = worker_circuit.perturbation_scale(
                j,
                x0[j],
                self.current_abstol() / self.voltage_abstol(),
                self.config.convergence_config.charge_abstol / self.voltage_abstol(),
            );
            if let PssColumnStencil::Affine { endpoint } = stencil {
                let mut x_plus = x0.to_vec();
                x_plus[j] += scale;
                // Divide by the perturbation the state actually received.
                let step = x_plus[j] - x0[j];
                self.pss_set_reactive_state(worker_circuit, &x_plus)?;
                let (x_t_plus, _) = self.pss_simulate_one_period::<false>(
                    worker_circuit,
                    worker_matrix,
                    period,
                    config,
                    abort,
                )?;
                let roundoff = worker_circuit.period_roundoff();
                return Ok((0..n)
                    .map(|i| {
                        // Difference the changes themselves on the diagonal.
                        // Subtracting one from a rounded Floquet multiplier
                        // erases the entire Jacobian of a very slow mode.
                        let difference = if subtract_identity && i == j {
                            (x_t_plus[i] - x_plus[i]) - (endpoint[i] - x0[i])
                        } else {
                            x_t_plus[i] - endpoint[i]
                        };
                        (difference + (roundoff(i, x_plus[i]) - base_roundoff(i, x0[i]))) / step
                    })
                    .collect());
            }
            let h = fd_step * scale;

            let mut x_plus = x0.to_vec();
            x_plus[j] += h;
            self.pss_set_reactive_state(worker_circuit, &x_plus)?;
            let (x_t_plus, _) = self.pss_simulate_one_period::<false>(
                worker_circuit,
                worker_matrix,
                period,
                config,
                abort,
            )?;

            let mut x_minus = x0.to_vec();
            x_minus[j] -= h;
            self.pss_set_reactive_state(worker_circuit, &x_minus)?;
            let (x_t_minus, _) = self.pss_simulate_one_period::<false>(
                worker_circuit,
                worker_matrix,
                period,
                config,
                abort,
            )?;

            Ok((0..n)
                .map(|i| {
                    let f_plus = if subtract_identity {
                        x_t_plus[i] - x_plus[i]
                    } else {
                        x_t_plus[i]
                    };
                    let f_minus = if subtract_identity {
                        x_t_minus[i] - x_minus[i]
                    } else {
                        x_t_minus[i]
                    };
                    (f_plus - f_minus) / (2.0 * h)
                })
                .collect())
        };

        #[cfg(feature = "parallel")]
        if n >= 2 {
            use rayon::prelude::*;

            let workers = self.parallel_worker_count(n);
            let chunk_len = n.div_ceil(workers);
            let indices: Vec<usize> = (0..n).collect();
            let work: Vec<(PssCircuit, Vec<usize>)> = indices
                .chunks(chunk_len)
                .map(|chunk| (circuit.clone(), chunk.to_vec()))
                .collect();
            // A column's period integration logs to the run, on whichever pool
            // thread solves it.
            let log_scope = crate::log_scope::capture();

            let chunk_columns: Result<Vec<Vec<Vec<Value>>>, SimulationError> = self
                .install_parallel(|| {
                    work.into_par_iter()
                        .map(|(mut worker_circuit, chunk)| {
                            let _log_scope = crate::log_scope::enter(log_scope.clone());
                            // The run's Stop reaches a Verilog-A loop on this thread too.
                            super::with_loop_abort(abort, || {
                                let matrix = self.build_matrix(&worker_circuit)?;
                                worker_circuit.link_indices(&matrix);
                                let mut worker_matrix = matrix;
                                chunk
                                    .into_iter()
                                    .map(|j| column(&mut worker_circuit, &mut worker_matrix, j))
                                    .collect()
                            })
                        })
                        .collect()
                })?;
            return chunk_columns.map(|chunks| chunks.into_iter().flatten().collect());
        }

        let mut worker_circuit = circuit.clone();
        let matrix = self.build_matrix(&worker_circuit)?;
        worker_circuit.link_indices(&matrix);
        let mut worker_matrix = matrix;
        (0..n)
            .map(|j| column(&mut worker_circuit, &mut worker_matrix, j))
            .collect()
    }

    /// A driven circuit without nonlinear devices or state-dependent line
    /// interpolation has an affine period map on a fixed mesh.
    fn pss_period_map_is_affine(circuit: &PssCircuit, config: &PssConfig) -> bool {
        !config.is_autonomous()
            && !circuit.has_nonlinear_devices()
            && !circuit
                .tlines
                .iter()
                .any(|line| line.has_state_dependent_lossless_interpolation())
    }

    /// Matrix-free directional derivative of the fixed-grid shooting map.
    /// The perturbation is scaled so its largest normalized state component
    /// matches the same central-difference step used by explicit columns.
    fn pss_directional_jacobian_product(
        &self,
        worker_circuit: &mut PssCircuit,
        worker_matrix: &mut StaticMatrix,
        x0: &[Value],
        probe: PssJacobianProbe<'_>,
        direction: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let scaled_direction = direction
            .iter()
            .zip(x0)
            .enumerate()
            .map(|(index, (value, state))| {
                value.abs()
                    / worker_circuit.perturbation_scale(
                        index,
                        *state,
                        self.current_abstol() / self.voltage_abstol(),
                        self.config.convergence_config.charge_abstol / self.voltage_abstol(),
                    )
            })
            .fold(0.0_f64, Value::max);
        if scaled_direction == 0.0 {
            return Ok(vec![0.0; x0.len()]);
        }
        let epsilon = fd_step / scaled_direction;
        if !epsilon.is_finite() || epsilon <= 0.0 {
            return Err(SimulationError::Circuit(
                "PSS Newton-Krylov produced an invalid directional perturbation".to_string(),
            ));
        }

        let x_plus = x0
            .iter()
            .zip(direction)
            .map(|(state, vector)| state + epsilon * vector)
            .collect::<Vec<_>>();
        self.pss_set_reactive_state(worker_circuit, &x_plus)?;
        let (phi_plus, _) = self.pss_simulate_one_period::<false>(
            worker_circuit,
            worker_matrix,
            period,
            config,
            abort,
        )?;

        let x_minus = x0
            .iter()
            .zip(direction)
            .map(|(state, vector)| state - epsilon * vector)
            .collect::<Vec<_>>();
        self.pss_set_reactive_state(worker_circuit, &x_minus)?;
        let (phi_minus, _) = self.pss_simulate_one_period::<false>(
            worker_circuit,
            worker_matrix,
            period,
            config,
            abort,
        )?;

        Ok(phi_plus
            .iter()
            .zip(phi_minus)
            .zip(direction)
            .map(|((plus, minus), vector)| (plus - minus) / (2.0 * epsilon) - vector)
            .collect())
    }

    /// Try a preconditioned Newton-Krylov shooting step.  The exact Jacobian
    /// from the previous Newton point is an excellent local preconditioner;
    /// failure to meet the true inner residual returns `None` for a full
    /// central-column rebuild and direct solve.
    fn pss_compute_newton_step_krylov(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        probe: PssJacobianProbe<'_>,
        preconditioner_jacobian: &[Vec<Value>],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let Some(preconditioner) = PssDenseLu::factor(preconditioner_jacobian) else {
            return Ok(None);
        };
        let mut worker = circuit.clone();
        let worker_matrix = self.build_matrix(&worker)?;
        worker.link_indices(&worker_matrix);
        let mut worker_matrix = worker_matrix;
        let rhs = state
            .residual
            .iter()
            .map(|value| -value)
            .collect::<Vec<_>>();
        let mut matvec = |direction: &[Value]| {
            self.pss_directional_jacobian_product(
                &mut worker,
                &mut worker_matrix,
                &state.x0,
                PssJacobianProbe {
                    period,
                    config,
                    fd_step,
                },
                direction,
                abort,
            )
        };
        pss_gmres(
            &mut matvec,
            &preconditioner,
            &rhs,
            state.dimension().min(24),
            4,
        )
    }

    /// Autonomous counterpart of the matrix-free shooting step.  The period
    /// column and Poincare phase row are formed once; only the state block is
    /// evaluated through directional period-map products.
    fn pss_compute_autonomous_newton_step_krylov(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        probe: PssJacobianProbe<'_>,
        preconditioner_jacobian: &[Vec<Value>],
        abort: &dyn AbortSignal,
    ) -> Result<Option<(Vec<Value>, Value)>, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let n = state.dimension();
        let h_t = period * 1e-7;
        let mut worker = circuit.clone();
        let worker_matrix = self.build_matrix(&worker)?;
        worker.link_indices(&worker_matrix);
        let mut worker_matrix = worker_matrix;
        self.pss_set_reactive_state(&mut worker, &state.x0)?;
        let (phi_plus_t, _) = self.pss_simulate_one_period::<false>(
            &mut worker,
            &mut worker_matrix,
            period + h_t,
            config,
            abort,
        )?;
        let dphi_dt = (0..n)
            .map(|index| (phi_plus_t[index] - state.x_t[index]) / h_t)
            .collect::<Vec<_>>();

        let mut augmented = vec![vec![0.0; n + 1]; n + 1];
        for row in 0..n {
            for column in 0..n {
                augmented[row][column] = preconditioner_jacobian[row][column];
            }
            augmented[row][n] = dphi_dt[row];
            augmented[n][row] = dphi_dt[row];
        }
        let Some(preconditioner) = PssDenseLu::factor(&augmented) else {
            return Ok(None);
        };
        let mut rhs = state
            .residual
            .iter()
            .map(|value| -value)
            .collect::<Vec<_>>();
        rhs.push(0.0);
        let mut matvec = |direction: &[Value]| {
            let state_direction = &direction[..n];
            let mut image = self.pss_directional_jacobian_product(
                &mut worker,
                &mut worker_matrix,
                &state.x0,
                PssJacobianProbe {
                    period,
                    config,
                    fd_step,
                },
                state_direction,
                abort,
            )?;
            for row in 0..n {
                image[row] += dphi_dt[row] * direction[n];
            }
            image.push(pss_dot(&dphi_dt, state_direction));
            Ok(image)
        };
        Ok(
            pss_gmres(&mut matvec, &preconditioner, &rhs, (n + 1).min(24), 4)?
                .map(|solution| (solution[..n].to_vec(), solution[n])),
        )
    }

    /// Compute Newton step using a finite-difference shooting Jacobian.
    ///
    /// One period integration per state (the unperturbed trajectory is the
    /// shared base point), with columns evaluated in parallel on per-worker
    /// circuit clones. Returns the step together with the Jacobian so the
    /// caller can recycle it as the monodromy at convergence (J = M - I).
    fn pss_compute_newton_step(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        probe: PssJacobianProbe<'_>,
        stencil: PssColumnStencil<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, Vec<Vec<Value>>), SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let n = state.dimension();
        let exact = self.pss_variational_monodromy(circuit, &state.x0, probe, abort)?;
        // The variational recurrence carries the absolute multiplier.
        // Near unity, difference the per-period increments directly, as
        // in the small affine case, to retain the restoring term.
        if let Some(mut jacobian) = exact
            && !(matches!(stencil, PssColumnStencil::Affine { .. })
                && jacobian
                    .iter()
                    .enumerate()
                    .any(|(i, row)| (row[i] - 1.0).abs() < Value::EPSILON.sqrt()))
        {
            for (index, row) in jacobian.iter_mut().enumerate() {
                row[index] -= 1.0;
            }
            let delta = self.pss_solve_with_integral_constants(
                circuit,
                state,
                &jacobian,
                &state.residual,
                config,
                abort,
            )?;
            return Ok((delta, jacobian));
        }
        let columns = self.pss_sensitivity_columns(
            circuit,
            &state.x0,
            PssJacobianProbe {
                period,
                config,
                fd_step,
            },
            stencil,
            true,
            abort,
        )?;

        let mut jacobian = vec![vec![0.0; n]; n];
        for (j, column) in columns.iter().enumerate() {
            for i in 0..n {
                jacobian[i][j] = column[i];
            }
        }

        circuit.certify_integral_sensitivities(&mut jacobian, true, abort)?;
        // Preserve free integral constants while correcting the physical orbit.
        let delta = self.pss_solve_with_integral_constants(
            circuit,
            state,
            &jacobian,
            &state.residual,
            config,
            abort,
        )?;

        Ok((delta, jacobian))
    }

    /// Newton step for AUTONOMOUS shooting: the period T joins the state as
    /// an unknown, closed by the Poincare phase condition f(x(T))^T ds = 0
    /// (no update component along the orbit, where the period map is
    /// neutrally stable). The augmented system is
    ///
    /// ```text
    /// [ M - I        dPhi/dT ] [ds]   [-r]
    /// [ f(x(T))^T    0       ] [dT] = [ 0]
    /// ```
    ///
    /// with dPhi/dT differenced in T on the fixed grid (the step count stays
    /// constant, so the map is smooth in T) and f(x(T)) = dPhi/dT itself,
    /// the orbit tangent at the endpoint.
    fn pss_compute_autonomous_newton_step(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        probe: PssJacobianProbe<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<AutonomousNewtonStep, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let n = state.dimension();
        let columns = self.pss_sensitivity_columns(
            circuit,
            &state.x0,
            PssJacobianProbe {
                period,
                config,
                fd_step,
            },
            PssColumnStencil::Central,
            true,
            abort,
        )?;

        // dPhi/dT by forward difference; Phi_T(x0) is already in state.x_t.
        let h_t = period * 1e-7;
        let mut worker = circuit.clone();
        let m = self.build_matrix(&worker)?;
        worker.link_indices(&m);
        let mut worker_matrix = m;
        self.pss_set_reactive_state(&mut worker, &state.x0)?;
        let (x_t_plus, _) = self.pss_simulate_one_period::<false>(
            &mut worker,
            &mut worker_matrix,
            period + h_t,
            config,
            abort,
        )?;
        let dphi_dt: Vec<Value> = (0..n).map(|i| (x_t_plus[i] - state.x_t[i]) / h_t).collect();

        let mut jacobian = vec![vec![0.0; n + 1]; n + 1];
        for (j, column) in columns.iter().enumerate() {
            for i in 0..n {
                jacobian[i][j] = column[i];
            }
        }
        for i in 0..n {
            jacobian[i][n] = dphi_dt[i];
            jacobian[n][i] = dphi_dt[i]; // phase row: orbit tangent
        }

        let mut rhs = state.residual.clone();
        rhs.push(0.0); // phase condition has zero residual by construction

        circuit.certify_integral_sensitivities(&mut jacobian, true, abort)?;
        let solution =
            self.pss_solve_with_integral_constants(circuit, state, &jacobian, &rhs, config, abort)?;
        let delta_state = solution[..n].to_vec();
        let delta_t = solution[n];

        // Monodromy reuse: the top-left block is M - I at the current T.
        let mut state_jacobian = vec![vec![0.0; n]; n];
        for i in 0..n {
            for j in 0..n {
                state_jacobian[i][j] = jacobian[i][j];
            }
        }

        Ok((delta_state, delta_t, state_jacobian))
    }

    /// Compute the monodromy matrix via finite differences — the fallback
    /// for an orbit whose qualified mesh holds no Jacobian to recycle as
    /// J + I. The converged trajectory endpoint `state.x_t`, traversed from
    /// `state.x0` on this mesh, is the base of an affine map's one-sided
    /// columns; columns run in parallel on private circuit clones.
    fn pss_compute_monodromy(
        &self,
        circuit: &PssCircuit,
        state: &ShootingState,
        probe: PssJacobianProbe<'_>,
        affine: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<Value>>, SimulationError> {
        let PssJacobianProbe {
            period,
            config,
            fd_step,
        } = probe;
        let n = state.dimension();
        if let Some(monodromy) = self.pss_variational_monodromy(circuit, &state.x0, probe, abort)? {
            return Ok(monodromy);
        }
        let columns = self.pss_sensitivity_columns(
            circuit,
            &state.x0,
            PssJacobianProbe {
                period,
                config,
                fd_step,
            },
            if affine {
                PssColumnStencil::Affine {
                    endpoint: &state.x_t,
                }
            } else {
                PssColumnStencil::Central
            },
            false,
            abort,
        )?;

        let mut monodromy = vec![vec![0.0; n]; n];
        for (j, column) in columns.iter().enumerate() {
            for i in 0..n {
                monodromy[i][j] = column[i];
            }
        }

        circuit.certify_integral_sensitivities(&mut monodromy, false, abort)?;
        Ok(monodromy)
    }

    /// Solve and certify a shooting-Newton linear system.
    ///
    /// The residual convention is `A * step = -b`. No diagonal
    /// regularization is permitted here: a singular shooting Jacobian means
    /// the requested Newton step is not uniquely supported by the physical
    /// period map and must fail closed.
    pub(in crate::engine) fn pss_solve_linear_system(
        &self,
        a: &[Vec<Value>],
        b: &[Value],
    ) -> Result<Vec<Value>, SimulationError> {
        let n = b.len();
        if n == 0 {
            return if a.is_empty() {
                Ok(Vec::new())
            } else {
                Err(SolverError::InvalidCircuit(format!(
                    "PSS Newton system has {} matrix rows but an empty RHS",
                    a.len()
                ))
                .into())
            };
        }
        if a.len() != n {
            return Err(SolverError::InvalidCircuit(format!(
                "PSS Newton dimension mismatch: matrix has {} rows, RHS has {n}",
                a.len()
            ))
            .into());
        }
        if b.iter().any(|value| !value.is_finite()) {
            return Err(SolverError::Overflow.into());
        }

        // Retain every diagonal structurally, including exact zeros, so an
        // empty physical equation reaches factorization and is diagnosed as
        // singular instead of disappearing from the sparse pattern.
        let mut triplets = Vec::with_capacity(n.saturating_mul(n));
        for (row_index, row) in a.iter().enumerate() {
            if row.len() != n {
                return Err(SolverError::InvalidCircuit(format!(
                    "PSS Newton row {row_index} has {} columns; expected {n}",
                    row.len()
                ))
                .into());
            }
            for (col_index, &value) in row.iter().enumerate() {
                if !value.is_finite() {
                    return Err(SolverError::Overflow.into());
                }
                if row_index == col_index || value != 0.0 {
                    triplets.push((row_index, col_index, value));
                }
            }
        }

        let mut matrix = StaticMatrix::from_triplets(n, n, &triplets)?;
        let rhs = b.iter().map(|value| -*value).collect::<Vec<_>>();
        match matrix.solve(&rhs) {
            Ok(solution) => Ok(solution),
            Err(SolverError::InaccurateSolution(_)) => {
                matrix.solve_extended(&rhs).map_err(Into::into)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// One companion-stamped Newton solve at `t_next` with step `dt`.
    ///
    /// Stamps the linear network, time-varying sources, reactive companions
    /// for the given integration coefficients, and nonlinear devices, then
    /// iterates to convergence. Reads — never writes — accepted companion
    /// history, but nonlinear devices and expression evaluators may retain
    /// trial-local caches while assembling the Jacobian. Callers must use
    /// [`Self::pss_newton_trial`] when a rejected or cancelled solve can return
    /// control to a live circuit. Returns `None` when Newton fails to converge
    /// at this step size.
    fn pss_newton_solve(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        step: PssCompanionStep<'_>,
        start: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let size = circuit.matrix_size();
        let mut new_solution = start.to_vec();
        let mut rhs = vec![0.0; size];
        let mut proposal = Vec::with_capacity(size);
        let correction_form = !step.initialization
            && (!circuit.inductors.is_empty() || !circuit.capacitors.is_empty());
        let update_weights = (!step.initialization)
            .then(|| self.transient_newton_update_weights(start, start))
            .flatten();
        let enforce_device_convergence =
            step.initialization || self.transient_enforce_device_convergence();
        let uses_damped_newton =
            update_weights.is_some() && !self.config.transient_nonlinear_nox.unwrap_or(false);
        // A step resolved to rounding takes the generated Verilog-A rows from
        // the devices' physical residuals. Their companions `J*x - I` round a
        // module's milliohm branch, VBIC's collapsed parasitic resistances
        // among them, to `J*|x|*eps`: 1 kS across 2.5 V leaves 3e-13 A in
        // each row, a few nanovolts across a kilohm load. The step's updates
        // then wander at that floor instead of contracting, and the period
        // map carries it as noise of a few parts in 1e9.
        #[cfg(feature = "veriloga-builtins-base")]
        let has_generated_rows = circuit.has_generated_veriloga_devices();
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let has_generated_rows = false;
        let generated_physical =
            !step.initialization && circuit.steps_to_rounding && has_generated_rows;
        let generated = if generated_physical {
            PssGeneratedRows::Physical
        } else {
            PssGeneratedRows::Companion
        };
        let solves_correction = correction_form || uses_damped_newton || generated_physical;

        if !step.initialization
            && circuit.project_forced_solution(step.t_next, &mut new_solution)?
        {
            if circuit.has_nonlinear_devices() {
                circuit.update_nonlinear(&new_solution);
            }
            // A projected descriptor is still a timepoint candidate. Apply
            // Xyce's configured update status after a Newton solve rather
            // than bypassing it through the exact-descriptor shortcut.
            //
            // The device test is not applied here: it compares a device's
            // current with the prediction of its previous Newton
            // linearization, and an exact projection has none at this
            // timepoint, only the last accepted point's. The physical residual
            // below is the certificate for a projected candidate.
            if update_weights.is_none()
                && self.pss_check_physical_candidate(
                    circuit,
                    matrix,
                    step,
                    &new_solution,
                    &mut rhs,
                    &mut proposal,
                    true,
                )?
            {
                if abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                return Ok(Some(new_solution));
            }
        }

        let iteration_budget = if step.initialization {
            self.config.max_iterations
        } else {
            self.transient_newton_iteration_budget(false)
        };
        // The previous update's weighted size, for a step resolved to
        // rounding.
        let mut previous_update = Value::INFINITY;
        let mut refines_solve = false;
        for iteration in 0..iteration_budget {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if correction_form {
                self.pss_stamp_non_norton_system(
                    circuit,
                    matrix,
                    &mut rhs,
                    step,
                    &new_solution,
                    false,
                    None,
                    generated,
                )?;
            } else {
                self.pss_stamp_system_in_form(
                    circuit,
                    matrix,
                    &mut rhs,
                    step,
                    &new_solution,
                    false,
                    None,
                    generated,
                )?;
            }

            let mut solved_correction_norm = None;
            let solved = if solves_correction {
                // Form the static residual before adding large C/dt terms.
                // Charge/flux differences then supply reactive corrections
                // without cancelling absolute companion values.
                matrix.correction_rhs_into(&rhs, &new_solution, &mut proposal)?;
                if correction_form {
                    circuit.stamp_capacitor_correction(matrix, &mut proposal, &new_solution, step);
                    circuit.stabilize_inductor_correction_rhs(
                        &mut proposal,
                        &new_solution,
                        step,
                        false,
                    )?;
                }
                if generated_physical {
                    circuit
                        .stamp_generated_veriloga_physical(
                            matrix,
                            &mut proposal,
                            &new_solution,
                            crate::xspice::AnalysisType::Transient,
                            crate::device::veriloga_builtins::GeneratedEvaluationMode::NewtonLimited,
                        )
                        .map_err(SimulationError::from)?;
                }
                let solved = Self::solve_shooting_newton_iteration(
                    matrix,
                    &proposal,
                    &mut rhs,
                    !circuit.nports.is_empty(),
                );
                if solved.is_ok() {
                    if correction_form {
                        circuit.capture_capacitor_trial_currents(&new_solution, &rhs, step);
                        circuit.capture_inductor_trial_offsets(&new_solution, &rhs);
                    }
                    if uses_damped_newton {
                        solved_correction_norm = self.transient_newton_weighted_correction_norm(
                            &rhs,
                            update_weights.as_deref(),
                        );
                    }
                    for (value, &previous) in rhs.iter_mut().zip(&new_solution) {
                        *value += previous;
                    }
                    if rhs.iter().any(|value| !value.is_finite()) {
                        return Ok(None);
                    }
                    std::mem::swap(&mut proposal, &mut rhs);
                }
                solved
            } else {
                Self::solve_shooting_newton_iteration(
                    matrix,
                    &rhs,
                    &mut proposal,
                    !circuit.nports.is_empty(),
                )
            };
            match solved {
                Ok(()) => {
                    // Weighted transient updates test the actual solver
                    // proposal, including NOX on a native DC configuration.
                    if refines_solve && !solves_correction && update_weights.is_none() {
                        self.refine_newton_solution(circuit, matrix, &rhs, &mut proposal);
                    }
                    Self::pss_limit_generated_step(circuit, &new_solution, &mut proposal);
                    let physical_update_converged =
                        new_solution.iter().zip(&proposal).enumerate().all(
                            |(index, (&old, &new))| {
                                old.is_finite()
                                    && new.is_finite()
                                    && (circuit.is_initial_charge_rate(index)
                                        || (new - old).abs()
                                            <= circuit.solution_abstol(
                                                index,
                                                self.voltage_abstol(),
                                                self.current_abstol(),
                                                self.config.convergence_config.charge_abstol,
                                            ) + self.voltage_reltol() * old.abs().max(new.abs()))
                            },
                        );
                    let settled =
                        !circuit.steps_to_rounding || iteration + 1 == iteration_budget || {
                            let update =
                                self.pss_weighted_update(circuit, &new_solution, &proposal);
                            let settled = update_reaches_rounding(
                                update,
                                previous_update,
                                self.voltage_reltol(),
                            );
                            previous_update = update;
                            settled
                        };
                    let voltage_converged = physical_update_converged
                        && self.nature_update_converged(circuit, &new_solution, &proposal)
                        && (update_weights.is_none()
                            || super::transient::select_xyce_transient_update_norm(
                                uses_damped_newton,
                                solved_correction_norm,
                                || {
                                    self.transient_newton_weighted_update_norm(
                                        &new_solution,
                                        &proposal,
                                        update_weights.as_deref(),
                                    )
                                },
                            )
                            .is_some_and(|norm| norm < self.transient_nonlinear_deltaxtol()));
                    // The correction solve certifies A*delta against its
                    // physical residual. The absolute companion RHS is no
                    // longer in `rhs` on that path; certify the fresh physical
                    // candidate below, rather than comparing unlike systems.
                    let linearized_residual_converged = solves_correction
                        || self
                            .pss_residual_convergence_met(circuit, matrix, &proposal, &rhs, step);

                    std::mem::swap(&mut new_solution, &mut proposal);

                    if circuit.has_nonlinear_devices() {
                        circuit.update_nonlinear(&new_solution);
                    }

                    let device_converged = !enforce_device_convergence
                        || !circuit.has_nonlinear_devices()
                        || circuit.nonlinear_converged(self.device_convergence_criteria());

                    if voltage_converged
                        && device_converged
                        && linearized_residual_converged
                        && settled
                        && self.newton_solve_settled(circuit, matrix, &new_solution)
                        && self.pss_check_physical_candidate(
                            circuit,
                            matrix,
                            step,
                            &new_solution,
                            &mut rhs,
                            &mut proposal,
                            false,
                        )?
                    {
                        return Ok(Some(new_solution));
                    }
                    refines_solve = voltage_converged && device_converged && settled;
                }
                Err(error @ (SolverError::OutOfMemory | SolverError::InvalidCircuit(_))) => {
                    // A timestep retry cannot repair allocation or structural
                    // failures. Preserve their diagnostic; the trial wrapper
                    // restores the nonlinear/evaluator state on this path.
                    return Err(error.into());
                }
                Err(
                    SolverError::SingularMatrix
                    | SolverError::ConvergenceFailed(_)
                    | SolverError::Overflow
                    | SolverError::PivotGrowth
                    | SolverError::InaccurateSolution(_),
                ) => return Ok(None),
            }
        }

        Ok(None)
    }

    /// A Newton update's size in the transient's own tolerance units: the
    /// largest `|new - old| / (abstol + reltol * max(|old|, |new|))` over
    /// the coordinates the update test reads, infinite for a non-finite one.
    fn pss_weighted_update(&self, circuit: &PssCircuit, old: &[Value], new: &[Value]) -> Value {
        old.iter()
            .zip(new)
            .enumerate()
            .filter(|&(index, _)| !circuit.is_initial_charge_rate(index))
            .map(|(index, (&old, &new))| {
                let tolerance = circuit.solution_abstol(
                    index,
                    self.voltage_abstol(),
                    self.current_abstol(),
                    self.config.convergence_config.charge_abstol,
                ) + self.voltage_reltol() * old.abs().max(new.abs());
                let update = (new - old).abs() / tolerance;
                if update.is_finite() {
                    update
                } else {
                    Value::INFINITY
                }
            })
            .fold(0.0, Value::max)
    }

    /// Scale a Newton update so no electrical node a generated model reaches
    /// moves by more than [`GENERATED_STEP_LIMIT`], as the transient and
    /// harmonic balance limit them: a compact model's exponentials overflow
    /// on a full step from far away, where the native families limit their
    /// junctions themselves.
    fn pss_limit_generated_step(circuit: &PssCircuit, old: &[Value], proposal: &mut [Value]) {
        let largest = circuit
            .generated_step_rows
            .iter()
            .map(|&row| (proposal[row] - old[row]).abs())
            .fold(0.0, Value::max);
        if largest > GENERATED_STEP_LIMIT {
            let scale = GENERATED_STEP_LIMIT / largest;
            for (value, &previous) in proposal.iter_mut().zip(old) {
                *value = previous + scale * (*value - previous);
            }
        }
    }

    /// Certify the physical F/Q equations for either a Newton proposal or
    /// an exactly projected forced solution. Limiter companions cannot serve
    /// as the acceptance residual.
    #[allow(clippy::too_many_arguments)]
    fn pss_check_physical_candidate(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        step: PssCompanionStep<'_>,
        solution: &[Value],
        rhs: &mut [Value],
        scratch: &mut Vec<Value>,
        capture_from_solution: bool,
    ) -> Result<bool, SimulationError> {
        let correction_form = !step.initialization
            && (!circuit.inductors.is_empty() || !circuit.capacitors.is_empty());
        if correction_form {
            self.pss_stamp_non_norton_system(
                circuit,
                matrix,
                rhs,
                step,
                solution,
                true,
                None,
                PssGeneratedRows::Companion,
            )?;
            if capture_from_solution {
                scratch.clear();
                scratch.resize(solution.len(), 0.0);
                circuit.capture_capacitor_trial_currents(solution, scratch, step);
                circuit.capture_inductor_trial_offsets(solution, scratch);
            }
            circuit
                .capacitors
                .stamp_norton_currents(rhs, &circuit.capacitor_trial_currents);
        } else {
            self.pss_stamp_system(circuit, matrix, rhs, step, solution, true, None)?;
        }
        if !self.nature_kcl_converged(circuit, matrix, solution, rhs, false)
            || !self.pss_residual_convergence_met(circuit, matrix, solution, rhs, step)
        {
            return Ok(false);
        }
        let check_winding_residual = correction_form && !circuit.inductors.is_empty();
        // An explicit NONLIN-TRAN RHSTOL applies to the shooting
        // trajectory even when the periodic algorithm uses native defaults.
        let check_transient_residual = !step.initialization
            && (self.config.transient_nonlinear_rhstol.is_some()
                || self.config.resolved_numerical_policy().periodic
                    == crate::config::PeriodicPolicy::Xyce);
        if check_winding_residual || check_transient_residual {
            matrix.correction_rhs_into(rhs, solution, scratch)?;
            if check_winding_residual {
                // Replace winding rows with their cancellation-free physical
                // voltage residual before applying the raw RHSTOL norm.
                circuit.stabilize_inductor_correction_rhs(scratch, solution, step, true)?;
                if !self
                    .pss_inductor_residual_convergence_met(circuit, solution, scratch, step.coeff)
                {
                    return Ok(false);
                }
            }
            if check_transient_residual
                && scratch.iter().any(|residual| {
                    !residual.is_finite() || residual.abs() >= self.transient_nonlinear_rhstol()
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A winding's error scale is its physical voltage/flux rate, not the
    /// arbitrarily large absolute L*i/dt terms of its companion equation.
    fn pss_inductor_residual_convergence_met(
        &self,
        circuit: &PssCircuit,
        solution: &[Value],
        correction_rhs: &[Value],
        coeff: &CompanionCoefficients,
    ) -> bool {
        let voltage = |node| if node == 0 { 0.0 } else { solution[node - 1] };
        circuit
            .inductors
            .branch_indices
            .iter()
            .enumerate()
            .all(|(index, &branch)| {
                let residual = correction_rhs[circuit.num_nodes() + branch - 1];
                let present = voltage(circuit.inductors.node_pos[index])
                    - voltage(circuit.inductors.node_neg[index]);
                let previous = coeff.coeff_i_n * circuit.inductors.v_prev[index];
                let derivative = residual + present + previous;
                let scale = present.abs().max(previous.abs()).max(derivative.abs());
                residual.is_finite()
                    && scale.is_finite()
                    && residual.abs() <= self.voltage_abstol() + self.residual_reltol() * scale
            })
    }

    fn pss_residual_convergence_met(
        &self,
        circuit: &PssCircuit,
        matrix: &mut StaticMatrix,
        solution: &[Value],
        rhs: &[Value],
        step: PssCompanionStep<'_>,
    ) -> bool {
        if !step.initialization {
            return circuit
                .capacitor_current_residuals(solution)
                .all(|(actual, expected)| {
                    actual.is_finite()
                        && expected.is_finite()
                        && (actual - expected).abs()
                            <= self.current_abstol()
                                + self.residual_reltol() * actual.abs().max(expected.abs())
                })
                && self.residual_convergence_met(circuit, matrix, solution, rhs);
        }
        let nodes = circuit.num_nodes();
        matrix
            .scaled_residual_inf_norm_by_row(solution, rhs, self.residual_reltol(), |row| {
                // Initialization changes an inductor's voltage equation into
                // a current constraint, so its absolute tolerance has amps.
                if row < nodes || circuit.is_initial_current_row(row) {
                    self.current_abstol()
                } else if circuit.is_initial_charge_row(row) {
                    self.config.convergence_config.charge_abstol / 1e-9
                } else {
                    self.voltage_abstol()
                }
            })
            .is_ok_and(|norm| norm.is_finite() && norm <= 1.0)
    }

    /// Run one PSS Newton trial transactionally.
    ///
    /// A successful solve leaves its converged nonlinear/evaluator state in
    /// place for accepted-step commit. Every non-converged or exceptional
    /// outcome restores the exact pre-trial state so an adaptive retry,
    /// cancellation, or initialization failure cannot leak rejected state.
    #[allow(clippy::too_many_arguments)]
    fn pss_newton_trial(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        step: PssCompanionStep<'_>,
        start: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        circuit.prepare_prescribed_forcing(step.t_next, abort)?;
        let accepted_state = circuit.transient_trial_state_snapshot();
        match self.pss_newton_solve(circuit, matrix, step, start, abort) {
            Ok(Some(solution)) => Ok(Some(solution)),
            Ok(None) => {
                circuit.restore_nonlinear_state(accepted_state);
                Ok(None)
            }
            Err(error) => {
                circuit.restore_nonlinear_state(accepted_state);
                Err(error)
            }
        }
    }

    /// Stamp the full companion-linearized system at one time point:
    /// linear network, time-varying sources, reactive companions for the
    /// given coefficients, and the nonlinear Jacobian linearized at
    /// `linearize_at`. Shared by the Newton iteration and by the
    /// injection-sensitivity solves of the oscillator noise machinery,
    /// which ignore the RHS and solve the stamped matrix against unit
    /// current injections. For those solves, `frozen_capacitors` supplies the
    /// orbit time and terminal voltage rates for the local dynamic law;
    /// ordinary transient solves retain their accepted charge companions.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::engine) fn pss_stamp_system(
        &self,
        pss: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        step: PssCompanionStep<'_>,
        linearize_at: &[Value],
        physical_probe: bool,
        frozen_capacitors: Option<(Value, &[Value])>,
    ) -> Result<(), SimulationError> {
        self.pss_stamp_system_in_form(
            pss,
            matrix,
            rhs,
            step,
            linearize_at,
            physical_probe,
            frozen_capacitors,
            PssGeneratedRows::Companion,
        )
    }

    /// [`Self::pss_stamp_system`] with its generated Verilog-A rows in
    /// `generated` form.
    #[allow(clippy::too_many_arguments)]
    fn pss_stamp_system_in_form(
        &self,
        pss: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        step: PssCompanionStep<'_>,
        linearize_at: &[Value],
        physical_probe: bool,
        frozen_capacitors: Option<(Value, &[Value])>,
        generated: PssGeneratedRows,
    ) -> Result<(), SimulationError> {
        self.pss_stamp_non_norton_system(
            pss,
            matrix,
            rhs,
            step,
            linearize_at,
            physical_probe,
            frozen_capacitors,
            generated,
        )?;
        if !step.initialization {
            // The common capacitor loader includes its explicit branches,
            // which were already loaded above. Add only Norton companions.
            pss.capacitors
                .stamp_transient_norton_companions(matrix, rhs, step.dt, step.coeff);
            pss.stamp_charge_forcing(matrix, rhs, step, true)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn pss_stamp_non_norton_system(
        &self,
        pss: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        step: PssCompanionStep<'_>,
        linearize_at: &[Value],
        physical_probe: bool,
        frozen_capacitors: Option<(Value, &[Value])>,
        generated: PssGeneratedRows,
    ) -> Result<(), SimulationError> {
        matrix.clear_values();
        rhs.fill(0.0);
        if step.initialization {
            pss.stamp_initial_inductor_constraints(matrix, rhs)?;
        }
        let initial_flux_rates = pss.has_initial_flux_rates();
        let initial_charge_rates = pss.has_initial_charge_rates();
        let source_side = if step.t_next == 0.0 {
            crate::circuit::SourceTimeSide::RightLimit
        } else {
            pss.integration_mesh
                .as_ref()
                .map_or(crate::circuit::SourceTimeSide::Published, |mesh| {
                    mesh.source_side(step.t_next)
                })
        };
        let PssCircuit {
            circuit,
            capacitor_trial_currents,
            diode_history,
            bjt_history,
            jfet_history,
            mosfet_history,
            vdmos_history,
            bsim3_history,
            bsim4_history,
            bjt_snapshot_cache,
            ..
        } = pss;
        let PssCompanionStep {
            coeff,
            t_next,
            dt,
            initialization,
        } = step;

        // The transient's floor: none on the circuit's nodes, and GMIN on each
        // node only GMIN holds (a compact model's floating island, a node
        // the operating point found with no DC path). Without it such a
        // node's row is empty and every step's matrix is singular.
        Self::stamp_nodal_gmin(circuit, matrix, 0.0);
        circuit.stamp_transient_linear_direct(matrix, rhs);

        // Evaluate independent sources at the end of this step. Voltage
        // sources overwrite their branch rows; current sources add their
        // complete waveform value to the source-free nodal RHS.
        let num_nodes = circuit.num_nodes();
        circuit.voltage_sources.update_transient_rhs_on_side(
            rhs,
            t_next,
            |br_ordinal| num_nodes + br_ordinal,
            source_side,
        );
        circuit
            .current_sources
            .stamp_transient_rhs_on_side(rhs, t_next, source_side);

        // Every shooting trial reads immutable accepted delay history. Only a
        // converged step appends new outgoing waves to that worker's circuit.
        let line_side = if source_side == crate::circuit::SourceTimeSide::LeftLimit {
            crate::device::TransmissionLineTimeSide::Incoming
        } else {
            crate::device::TransmissionLineTimeSide::Outgoing
        };
        if line_side == crate::device::TransmissionLineTimeSide::Outgoing {
            Self::stamp_tline_companions(circuit, matrix, rhs, t_next, &[]);
        } else {
            Self::stamp_tline_companions_on_side(circuit, matrix, rhs, t_next, &[], line_side);
        }

        // Retain the transient charge law and physical branch-current
        // convention, using the fixed-history step Jacobian for shooting.
        if !initialization {
            circuit
                .capacitors
                .stamp_transient_branch_companions(matrix, rhs, dt, coeff, num_nodes);
            if let Some((time, voltage_rates)) = frozen_capacitors {
                circuit
                    .capacitors
                    .stamp_frozen_noise(
                        matrix,
                        linearize_at,
                        voltage_rates,
                        time,
                        coeff.coeff_g / dt,
                        num_nodes,
                    )
                    .map_err(SimulationError::Circuit)?;
            } else {
                circuit
                    .capacitors
                    .stamp_solution_dependent_shooting_companion(
                        matrix,
                        rhs,
                        linearize_at,
                        crate::circuit::SolutionDependentCompanionStep {
                            time: t_next,
                            dt,
                            coeff,
                            num_nodes,
                        },
                        capacitor_trial_currents,
                        physical_probe,
                    )
                    .map_err(SimulationError::Circuit)?;
            }
        } else if !initial_charge_rates {
            // Only independent voltage constraints carry reactions in this
            // initialization solve. Dependent IC-capacitor current slots are
            // provisional Newton seeds; real steps stamp every physical
            // capacitor-current equation, including these dependent branches.
            for branch in circuit.capacitors.ic_branch_indices.iter().flatten() {
                if !circuit.voltage_sources.branch_indices.contains(branch) {
                    let row = num_nodes + branch - 1;
                    matrix.add(row, row, 1.0);
                }
            }
        }

        // Stamp inductors
        for l_idx in 0..circuit.inductors.names.len() {
            let np = circuit.inductors.node_pos[l_idx];
            let nn = circuit.inductors.node_neg[l_idx];
            let br = circuit.inductors.branch_indices[l_idx];
            let inductance = circuit.inductors.inductances[l_idx];
            let i_n = circuit.inductors.i_prev[l_idx];
            let i_n_minus_1 = circuit.inductors.i_prev_prev[l_idx];
            let v_n = circuit.inductors.v_prev[l_idx];

            let req = coeff.inductor_req(inductance, dt);
            let veq = coeff.inductor_veq(inductance, dt, i_n, i_n_minus_1, v_n);

            if np > 0 && br > 0 {
                let br_idx = circuit.num_nodes() + br - 1;
                if !initialization || initial_flux_rates {
                    matrix.add(br_idx, np - 1, 1.0);
                }
                matrix.add(np - 1, br_idx, 1.0);
            }
            if nn > 0 && br > 0 {
                let br_idx = circuit.num_nodes() + br - 1;
                if !initialization || initial_flux_rates {
                    matrix.add(br_idx, nn - 1, -1.0);
                }
                matrix.add(nn - 1, br_idx, -1.0);
            }
            if br > 0 && !initialization {
                let br_idx = circuit.num_nodes() + br - 1;
                matrix.add(br_idx, br_idx, -req);
                // Branch row sign convention: v - r_eq*i = -v_eq (see
                // Inductors::stamp_transient_companion).
                rhs[br_idx] = -veq;
            }
        }

        // Mutual coupling overlays on top of the standalone inductors.
        if !initialization {
            circuit.stamp_coupled_inductor_pairs_transient(matrix, rhs, dt, coeff);
        }

        // A generated model integrates its own `ddt` sites with this step's
        // companion rule, from the history the period start seeded and each
        // accepted step advanced. The consistency solve, like every native
        // family's, stamps no charge current.
        #[cfg(feature = "veriloga-builtins-base")]
        if circuit.has_generated_veriloga_devices() {
            if initialization {
                circuit.generated_veriloga_devices_mut().set_timepoint(
                    t_next,
                    0.0,
                    crate::device::veriloga_builtins::GeneratedDdtCoefficients::inactive(),
                );
            } else {
                circuit
                    .prepare_generated_veriloga_timepoint(t_next, dt, coeff, 1.0, false, false)
                    .map_err(SimulationError::Circuit)?;
            }
        }
        // A runtime module integrates its `ddt` operands the same way; the
        // consistency solve evaluates it at a zero interval, which carries no
        // companion rule and stamps no charge current.
        #[cfg(feature = "veriloga")]
        if circuit.has_veriloga_devices() {
            let interval = if initialization { 0.0 } else { dt };
            circuit
                .prepare_veriloga_timepoint(t_next, interval, coeff, false, false)
                .map_err(SimulationError::Circuit)?;
        }
        if circuit.has_nonlinear_devices() {
            circuit.update_nonlinear(linearize_at);
            if physical_probe {
                circuit.update_bjt_static_linearizations(linearize_at);
                circuit.try_stamp_static_probe_nonlinear(matrix, rhs, linearize_at)
            } else {
                circuit.stamp_nonlinear(matrix, rhs, linearize_at)
            }
            .map_err(SimulationError::from)?;
        }
        // A code model the period map admits is memoryless: it stamps its
        // linearization at the step's own solution and keeps nothing between
        // steps, so the trial stamp is the accepted one.
        if circuit.has_xspice_devices() {
            circuit
                .stamp_xspice_transient_trial(matrix, rhs, t_next, dt, linearize_at)
                .map_err(SimulationError::from)?;
        }
        if !initialization {
            circuit.diodes.stamp_charge_companions(
                matrix,
                rhs,
                linearize_at,
                coeff,
                dt,
                diode_history,
                physical_probe,
            );
            Self::stamp_bjt_transient_companions(
                super::transient::TransientCompanionStamp {
                    circuit,
                    matrix,
                    rhs,
                    voltages: linearize_at,
                    coeff,
                    dt,
                },
                t_next,
                bjt_history,
                bjt_snapshot_cache,
                false,
                false,
            )?;
            Self::stamp_jfet_transient_companions(
                super::transient::TransientCompanionStamp {
                    circuit,
                    matrix,
                    rhs,
                    voltages: linearize_at,
                    coeff,
                    dt,
                },
                jfet_history,
                false,
                physical_probe,
            );
            Self::stamp_mosfet_shooting_companions(
                super::transient::TransientCompanionStamp {
                    circuit,
                    matrix,
                    rhs,
                    voltages: linearize_at,
                    coeff,
                    dt,
                },
                mosfet_history,
                physical_probe,
            );
            Self::stamp_vdmos_shooting_companions(
                super::transient::TransientCompanionStamp {
                    circuit,
                    matrix,
                    rhs,
                    voltages: linearize_at,
                    coeff,
                    dt,
                },
                vdmos_history,
                physical_probe,
            );
            Self::stamp_bsim3_transient_companions(
                super::transient::TransientCompanionStamp {
                    circuit,
                    matrix,
                    rhs,
                    voltages: linearize_at,
                    coeff,
                    dt,
                },
                bsim3_history,
                physical_probe,
            );
            Self::stamp_bsim4_transient_companions(
                circuit,
                matrix,
                rhs,
                linearize_at,
                super::transient::Bsim4CompanionStep {
                    coeff,
                    trnqs_coeff: coeff,
                    dt,
                },
                bsim4_history,
                physical_probe,
            );
        }
        // B sources remain part of the physical transient equation even when
        // they are solution-independent and therefore do not make the circuit
        // nonlinear. Keep their fallible evaluation on the PSS shooting path
        // instead of omitting time-only sources from the periodic orbit.
        if physical_probe {
            circuit.stamp_behavioral_static_probe(
                matrix,
                rhs,
                linearize_at,
                t_next,
                crate::xspice::AnalysisType::Transient,
            )
        } else if generated == PssGeneratedRows::Physical {
            // The generated rows join the correction once it is formed.
            circuit.stamp_behavioral_sources(matrix, rhs, linearize_at, t_next)
        } else {
            circuit.stamp_behavioral(
                matrix,
                rhs,
                linearize_at,
                t_next,
                crate::xspice::AnalysisType::Transient,
            )
        }
        .map_err(SimulationError::from)?;
        if !initialization {
            pss.stamp_prescribed_current_correction(rhs, step)?;
            pss.stamp_charge_forcing(matrix, rhs, step, false)?;
        } else {
            pss.stamp_initial_charge_constraints(matrix, rhs, linearize_at, physical_probe)?;
        }
        Ok(())
    }

    /// Internal transient simulation
    /// `fixed_grid` integrates on a shared, immutable time mesh with a deterministic
    /// method sequence (backward Euler first step, then the configured method;
    /// TrapGear resolves to trapezoidal on the fixed grid): the
    /// period map then varies SMOOTHLY with the initial state, which is what
    /// makes finite-difference shooting Jacobians and monodromy columns
    /// accurate — an LTE-adaptive grid changes its step decisions
    /// discontinuously under perturbation and floors the achievable
    /// derivative accuracy.
    pub(in crate::engine) fn pss_run_tran_internal(
        &self,
        circuit: &mut PssCircuit,
        matrix: &mut StaticMatrix,
        mut solution: Vec<Value>,
        traversal: PssTraversal,
        mut trace: Option<&mut PssStateTrace>,
        abort: &dyn AbortSignal,
    ) -> Result<Option<TransientResult>, SimulationError> {
        let PssTraversal {
            tstop,
            max_step,
            fixed_grid,
            integration_method,
            retain_waveform,
        } = traversal;
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if !tstop.is_finite() || tstop <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "PSS transient traversal stop time must be finite and positive, got {tstop:e}"
            )));
        }
        if !max_step.is_finite() || max_step <= 0.0 {
            return Err(SimulationError::Circuit(format!(
                "PSS transient traversal maximum step must be finite and positive, got {max_step:e}"
            )));
        }
        // Fixed shooting meshes are bounded before Newton starts and checked
        // again after the autonomous period has converged. Never change their
        // steps inside a derivative worker; only stabilization adapts here.
        let max_step = if fixed_grid {
            max_step
        } else {
            max_step.min(self.pss_step_ceiling())
        };
        if fixed_grid {
            self.pss_promote_line_history_events(
                circuit,
                &solution,
                0.0,
                matrix.solver_options(),
                abort,
            )?;
            if circuit
                .integration_mesh
                .as_ref()
                .is_some_and(PssIntegrationMesh::has_boundary_event)
            {
                self.pss_start_boundary_history(
                    circuit,
                    &solution,
                    matrix.solver_options(),
                    abort,
                )?;
            }
        }
        let num_nodes = circuit.num_nodes();
        circuit
            .behavioral_sources
            .accept_transient_step(&solution, 0.0)
            .map_err(|error| SimulationError::Circuit(error.to_string()))?;
        circuit.observe_integrals(0.0);

        let fixed_steps = if fixed_grid && let Some(mesh) = &circuit.integration_mesh {
            mesh.steps()
        } else {
            (tstop / max_step).round().max(1.0) as usize
        };
        let fixed_dt = tstop / fixed_steps as Value;

        // Retained trajectories and native delay windows share the same run
        // budget. In particular, continuation captures every shooting state;
        // its storage is larger than an ordinary node-only waveform.
        let trajectory_width = if trace.is_some() {
            circuit
                .state_dimension()
                .saturating_add(circuit.matrix_size())
                .saturating_add(1)
        } else {
            0
        }
        .saturating_add(if retain_waveform {
            circuit.matrix_size().saturating_add(2)
        } else {
            0
        });
        let initial_delay_values = circuit.tlines.iter().fold(0usize, |sum, line| {
            sum.saturating_add(line.history_storage_values())
        });
        if fixed_grid {
            self.ensure_result_values(
                fixed_steps
                    .saturating_add(1)
                    .saturating_mul(trajectory_width)
                    .saturating_add(initial_delay_values)
                    .saturating_add(
                        fixed_steps
                            .saturating_mul(
                                circuit
                                    .tlines
                                    .iter()
                                    .filter(|line| !line.is_memoryless_two_port())
                                    .count(),
                            )
                            .saturating_mul(11),
                    ),
            )?;
        }

        let delay_step_limit = circuit
            .tlines
            .iter()
            .filter(|line| !line.is_memoryless_two_port())
            .map(|line| line.delay())
            .fold(Value::INFINITY, Value::min);
        let initial_step = (max_step / 10.0).min(tstop / 100.0).min(delay_step_limit);
        let mut timestep = TimestepController::new(
            initial_step,
            self.config.min_timestep.min(max_step),
            max_step.min(delay_step_limit),
        );
        // Stabilization uses adaptive breakpoint scheduling. Shooting and its
        // derivative workers already share an immutable source-aware mesh;
        // rebuilding the adaptive schedule cannot change those fixed steps.
        let mut breakpoints = BreakpointManager::new();
        if !fixed_grid {
            Self::collect_transient_source_breakpoints(
                circuit,
                BreakpointWindow {
                    tstop,
                    tstep_hint: max_step,
                    rules: circuit.independent_source_rules(self.config.spice_dialect),
                    timestep: self.config.resolved_transient_numerical_policy().timestep,
                },
                &mut breakpoints,
                abort,
                self.config.resource_limits.max_result_values,
                None,
            )?;
        }
        let mut lte_estimator = LteEstimator::with_tolerances_and_reference(
            self.transient_lte_reltol(),
            self.transient_lte_abstol(),
            self.config.resolved_transient_lte_reference(),
        );
        // Control independent dynamic states, not algebraic reactions. An
        // ideal source's companion current can ring under trapezoidal even
        // when its prescribed voltage is exact; shrinking dt cannot damp that
        // mode. Normalize current states into the estimator's voltage scale.
        let mut lte_solution = vec![
            0.0;
            if fixed_grid {
                0
            } else {
                circuit.state_dimension()
            }
        ];
        let mut trapgear = TrapGearController::new();

        let reads_module_values = retain_waveform
            && (!circuit.veriloga_terminal_meters().is_empty()
                || !circuit.veriloga_variable_reads().is_empty());
        let mut result = retain_waveform.then(|| TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0],
            step_sizes: vec![0.0],
            voltages: (0..num_nodes)
                .map(|i| vec![solution.get(i).copied().unwrap_or(0.0)])
                .collect(),
            // The unknowns past the branches are private to their devices.
            branch_currents: solution[num_nodes..num_nodes + circuit.num_branches()]
                .iter()
                .map(|&value| vec![value])
                .collect(),
            num_nodes,
            branch_names: circuit.branch_names_sorted(),
            node_names: circuit.node_names_sorted(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        });
        if fixed_grid && let Some(result) = &mut result {
            self.ensure_result_values(
                fixed_steps
                    .saturating_add(1)
                    .saturating_mul(circuit.matrix_size().saturating_add(2)),
            )?;
            for values in [&mut result.time, &mut result.step_sizes]
                .into_iter()
                .chain(&mut result.voltages)
                .chain(&mut result.branch_currents)
            {
                values.try_reserve_exact(fixed_steps).map_err(|_| {
                    SimulationError::Circuit("PSS waveform allocation failed".to_owned())
                })?;
            }
        }

        let mut t = 0.0;
        let mut total_iterations = 0;
        let mut first_step = true;
        let mut accepted_step_history = PssAcceptedStepHistory::default();

        if let Some(tr) = trace.as_deref_mut() {
            tr.times.push(0.0);
            tr.states.push(self.pss_extract_reactive_state(circuit));
            tr.solutions.push(solution.clone());
        }

        let mut fixed_index = 0usize;
        // Every pass accepts a step, which moves `t` on, or shrinks the next
        // trial until the controller's floor refuses it, as the free
        // transient does: no count of steps decides when a settling circuit
        // has run long enough. The result-value limit bounds what a retained
        // waveform may hold, and the abort signal ends a run the user stops.
        while t < tstop {
            if abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            total_iterations += 1;
            let (dt, t_next) = if fixed_grid {
                if fixed_index >= fixed_steps {
                    return Err(SimulationError::Circuit(format!(
                        "PSS fixed-grid traversal exhausted {fixed_steps} scheduled steps at t={t:.17e} before the exact stop t={tstop:.17e}"
                    )));
                }
                // Anchor each step to the grid so rounding cannot drift the
                // endpoint. The final target is assigned from `tstop`
                // directly rather than reconstructed by multiplication.
                let next_index = fixed_index + 1;
                let t_next = if let Some(mesh) = &circuit.integration_mesh {
                    mesh.time(next_index, tstop)
                } else if next_index == fixed_steps {
                    tstop
                } else {
                    next_index as Value * fixed_dt
                };
                (t_next - t, t_next)
            } else {
                let remaining = tstop - t;
                let (limited_dt, _) = breakpoints.limit_step(t, timestep.dt());
                let dt = limited_dt.min(remaining).min(delay_step_limit);
                let t_next = if dt == remaining { tstop } else { t + dt };
                (dt, t_next)
            };
            if !dt.is_finite() || dt <= 0.0 || !t_next.is_finite() || t_next <= t {
                return Err(SimulationError::Circuit(format!(
                    "PSS transient traversal produced an invalid step dt={dt:.17e} from t={t:.17e} toward tstop={tstop:.17e}"
                )));
            }

            if dt > delay_step_limit * (1.0 + 32.0 * Value::EPSILON) {
                return Err(SimulationError::Circuit(
                    "PSS shooting interval exceeds a transmission-line delay; increase points per period for this period range".into()
                ));
            }

            // First step runs backward Euler: it reads no capacitor-current or
            // inductor-voltage history, so the trajectory depends only on the
            // shooting state that pss_set_reactive_state installed.
            let mut current_method = pss_integration_method(
                first_step,
                fixed_grid,
                integration_method,
                trapgear.current_method(),
            );
            let at_precision_floor = PssIntegrationMesh::refinement_midpoint(t, t_next).is_none();
            let follows_precision_floor =
                accepted_step_history
                    .previous_accepted_dt
                    .is_some_and(|previous| {
                        PssIntegrationMesh::refinement_midpoint(t - previous, t).is_none()
                    });
            if fixed_grid && (at_precision_floor || follows_precision_floor) {
                // A nearly zero event interval cannot reconstruct conjugate
                // history reliably by differencing voltages or currents.
                // BE crosses the event and restarts the outgoing stencil.
                current_method = IntegrationMethod::BackwardEuler;
            }
            if fixed_grid && !first_step && circuit.probe_precision_floor && at_precision_floor {
                current_method = if current_method == IntegrationMethod::BackwardEuler {
                    IntegrationMethod::Trapezoidal
                } else {
                    IntegrationMethod::BackwardEuler
                };
            }
            let coeff = accepted_step_history.coefficients_for_trial(current_method, dt);

            let Some(new_solution) = self.pss_newton_trial(
                circuit,
                matrix,
                PssCompanionStep {
                    coeff: &coeff,
                    t_next,
                    dt,
                    initialization: false,
                },
                &solution,
                abort,
            )?
            else {
                if fixed_grid {
                    // The grid is the contract: a Newton failure on it is a
                    // hard error rather than a silent step change that would
                    // destroy map smoothness.
                    return Err(SimulationError::ConvergenceFailed(total_iterations));
                }
                timestep.force_step(dt * 0.25);
                // force_step clamps to the hard floor. Retrying an identical
                // or larger interval cannot recover this rejected trial.
                if timestep.dt() >= dt {
                    return Err(SimulationError::ConvergenceFailed(total_iterations));
                }
                continue;
            };
            if fixed_grid {
                fixed_index += 1;
                circuit.accept_period_rounding(&coeff);
            }

            t = t_next;
            first_step = false;
            let boundary_history = (fixed_grid
                && t == tstop
                && circuit
                    .integration_mesh
                    .as_ref()
                    .is_some_and(PssIntegrationMesh::has_boundary_event))
            .then(|| circuit.bjt_history.clone());

            if !fixed_grid {
                let delay_values = circuit
                    .tlines
                    .iter()
                    .filter(|line| !line.is_memoryless_two_port())
                    .fold(0usize, |sum, line| {
                        sum.saturating_add(line.history_storage_values().saturating_add(11))
                    });
                self.ensure_result_values(
                    total_iterations
                        .saturating_add(1)
                        .saturating_mul(trajectory_width)
                        .saturating_add(delay_values),
                )?;
            }

            // Update capacitor history with the same companion that built this
            // step. IC capacitors own a solved physical-current branch;
            // Norton currents retain the unrounded Newton correction.
            {
                let trial_currents = &circuit.capacitor_trial_currents;
                let circuit = &mut circuit.circuit;
                for (cap_idx, cap) in circuit.capacitors.stamps.iter().enumerate() {
                    if circuit.capacitors.value_expression(cap_idx).is_some() {
                        continue;
                    }
                    let np = cap.pp.row;
                    let nn = cap.nn.row;
                    let v_new = if np == 0 { 0.0 } else { new_solution[np - 1] }
                        - if nn == 0 { 0.0 } else { new_solution[nn - 1] };

                    let i_eq = coeff.capacitor_ieq(
                        circuit.capacitors.capacitances[cap_idx],
                        dt,
                        circuit.capacitors.v_prev[cap_idx],
                        circuit.capacitors.v_prev_prev[cap_idx],
                        circuit.capacitors.i_prev[cap_idx],
                    );
                    circuit.capacitors.i_prev[cap_idx] = if let Some(branch_ordinal) =
                        circuit.capacitors.ic_branch_indices[cap_idx]
                    {
                        new_solution[num_nodes + branch_ordinal - 1]
                    } else {
                        trial_currents[cap_idx]
                    };
                    circuit.capacitors.i_eq[cap_idx] = i_eq;
                    circuit.capacitors.v_prev_prev_prev[cap_idx] =
                        circuit.capacitors.v_prev_prev[cap_idx];
                    circuit.capacitors.v_prev_prev[cap_idx] = circuit.capacitors.v_prev[cap_idx];
                    circuit.capacitors.v_prev[cap_idx] = v_new;
                }
            }

            let nodes = circuit.num_nodes();
            circuit
                .capacitors
                .update_solution_dependent_state_with_coefficients(
                    &new_solution,
                    t,
                    dt,
                    &coeff,
                    nodes,
                );
            // Retain the same cancellation-free current used to certify this
            // accepted shooting step. IC branches already own solved currents.
            for index in 0..circuit.capacitors.len() {
                if circuit.capacitors.value_expression(index).is_some()
                    && circuit.capacitors.ic_branch_indices[index].is_none()
                {
                    circuit.capacitors.i_prev[index] = circuit.capacitor_trial_currents[index];
                }
            }
            circuit
                .behavioral_sources
                .accept_transient_step(&new_solution, t)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
            circuit.observe_integrals(t);
            circuit.accept_delay_history(&new_solution, t);

            // Evaluate the candidate against history from previously accepted
            // points before rotating that history. `recommend_scale` already
            // returns the multiplicative dt ratio; feeding `lte / scale` into
            // `TimestepController::adjust` applies a second, unrelated error
            // controller and can ratchet a smooth RC/RL stabilization down to
            // the hard minimum timestep. PSS stabilization accepts every
            // Newton-converged point, so retain the point and use the LTE only
            // to size the *next* interval.
            let accepted_step_scale = if fixed_grid {
                None
            } else {
                circuit.stabilization_values(
                    &new_solution,
                    &mut lte_solution,
                    self.voltage_abstol(),
                    self.current_abstol(),
                    self.config.convergence_config.charge_abstol,
                );
                let (lte, _) = lte_estimator.estimate(&lte_solution, dt);
                lte_estimator.record(&lte_solution, dt);
                Some(lte_estimator.recommend_scale(lte / self.transient_trtol()))
            };
            trapgear.update(&new_solution, dt);

            // Update inductor history
            for l_idx in 0..circuit.inductors.names.len() {
                let br = circuit.inductors.branch_indices[l_idx];
                if br > 0 {
                    let br_idx = circuit.num_nodes() + br - 1;
                    let i_new = new_solution[br_idx];
                    circuit.inductors.i_prev_prev_prev[l_idx] =
                        circuit.inductors.i_prev_prev[l_idx];
                    circuit.inductors.i_prev_prev[l_idx] = circuit.inductors.i_prev[l_idx];
                    circuit.inductors.i_prev[l_idx] = i_new;

                    let np = circuit.inductors.node_pos[l_idx];
                    let nn = circuit.inductors.node_neg[l_idx];
                    let v_new = if np == 0 { 0.0 } else { new_solution[np - 1] }
                        - if nn == 0 { 0.0 } else { new_solution[nn - 1] };
                    circuit.inductors.v_prev[l_idx] = v_new;
                }
            }
            circuit.update_coupled_inductor_pair_state(&new_solution);

            {
                let PssCircuit {
                    circuit,
                    diode_history,
                    bjt_history,
                    jfet_history,
                    mosfet_history,
                    vdmos_history,
                    bsim3_history,
                    bsim4_history,
                    bjt_snapshot_cache,
                    ..
                } = circuit;
                for (index, diode) in circuit.diodes.devices.iter().enumerate() {
                    let voltage = diode.terminal_voltage(&new_solution);
                    let (charge, _) = diode.junction_charge_and_capacitance(voltage);
                    diode_history.accept_branch(index, voltage, charge, &coeff, dt);
                }
                diode_history.finish_step(dt);
                Self::accept_bjt_history(
                    circuit,
                    bjt_history,
                    &new_solution,
                    &coeff,
                    dt,
                    t,
                    Some(bjt_snapshot_cache),
                )?;
                Self::accept_jfet_history(circuit, jfet_history, &new_solution, &coeff, dt, false);
                for device in &mut circuit.mosfets.devices {
                    device.seed_accepted_periodic_bias(&new_solution);
                }
                Self::accept_mosfet_shooting_history(
                    circuit,
                    mosfet_history,
                    &new_solution,
                    &coeff,
                    dt,
                );
                for device in &mut circuit.vdmoses.devices {
                    device.seed_accepted_periodic_bias(&new_solution);
                }
                Self::accept_vdmos_history(circuit, vdmos_history, &new_solution, &coeff, dt);
                Self::update_bsim3_history(circuit, &new_solution, &coeff, dt, bsim3_history);
                Self::update_bsim4_history(
                    circuit,
                    &new_solution,
                    super::transient::Bsim4CompanionStep {
                        coeff: &coeff,
                        trnqs_coeff: &coeff,
                        dt,
                    },
                    bsim4_history,
                    None,
                );
                // The step's own companion rule is still installed: the
                // charges and companion currents accepted are this step's.
                #[cfg(feature = "veriloga-builtins-base")]
                if circuit.has_generated_veriloga_devices() {
                    circuit
                        .evaluate_generated_veriloga_timepoint(matrix, &new_solution)
                        .map_err(SimulationError::Circuit)?;
                    let devices = circuit.generated_veriloga_devices_mut();
                    devices
                        .validate_state_acceptance()
                        .map_err(SimulationError::Circuit)?;
                    devices.apply_validated_state_acceptance();
                }
                #[cfg(feature = "veriloga")]
                if circuit.has_veriloga_devices() {
                    circuit
                        .evaluate_veriloga_timepoint(&new_solution)
                        .map_err(SimulationError::Circuit)?;
                    let devices = circuit.veriloga_devices_mut();
                    devices
                        .validate_timestep_acceptance()
                        .map_err(SimulationError::Circuit)?;
                    devices.apply_validated_timestep_acceptance();
                }
            }

            circuit.accept_node_solution(&new_solution);
            solution = new_solution;
            accepted_step_history.accept(dt);
            circuit.accept_source_time(t);

            if fixed_grid {
                self.pss_promote_line_history_events(
                    circuit,
                    &solution,
                    t,
                    matrix.solver_options(),
                    abort,
                )?;
                if let Some(incoming_history) = boundary_history {
                    solution = self.transition_pss_boundary(
                        &mut circuit.circuit,
                        &mut circuit.bjt_history,
                        &mut circuit.diode_history,
                        &incoming_history,
                        &solution,
                        t,
                        dt,
                        matrix.solver_options(),
                        abort,
                    )?;
                    circuit.bjt_snapshot_cache.fill(None);
                    circuit.accept_node_solution(&solution);
                }
            }

            if let Some(tr) = trace.as_deref_mut() {
                tr.times.push(t);
                tr.states.push(self.pss_extract_reactive_state(circuit));
                tr.solutions.push(solution.clone());
                tr.steps.push((dt, coeff));
            }

            if let Some(result) = &mut result {
                result.time.push(t);
                result.step_sizes.push(dt);
                for (i, voltages) in result.voltages.iter_mut().enumerate() {
                    voltages.push(solution.get(i).copied().unwrap_or(0.0));
                }
                for (values, &value) in result
                    .branch_currents
                    .iter_mut()
                    .zip(&solution[num_nodes..])
                {
                    values.push(value);
                }
                // What the deck reads inside a Verilog-A instance, as the
                // transient records it.
                if reads_module_values {
                    let observed = Self::veriloga_terminal_meter_observables(circuit, &solution)?;
                    result.record_device_op_sample(
                        result.time.len(),
                        crate::circuit::DeviceOpReport::default(),
                        &observed,
                    );
                }
            }

            if let Some(scale) = accepted_step_scale {
                // The estimator bounds its recommendation to [0.25, 2.0].
                // Anchor the proposal to the interval that was actually
                // accepted, which is important when a source breakpoint made
                // that interval shorter than the controller's prior proposal.
                timestep.force_step(dt * scale);
            }
        }

        ensure_pss_traversal_complete(
            t,
            tstop,
            PssFixedGrid {
                enabled: fixed_grid,
                index: fixed_index,
                steps: fixed_steps,
            },
            result
                .as_ref()
                .map_or(Some(t), |result| result.time.last().copied()),
        )?;

        Ok(result)
    }

    /// Give the orbit each label the deck reads as a current, `I(X1:ip)`, as
    /// a branch of its own: the period of the meter it labels, `X1:p`. A
    /// label the deck does not read that way is not listed beside the meter.
    pub(super) fn publish_label_currents(
        result: &mut PssResult,
        circuit: &CircuitData,
        netlist: &Netlist,
    ) {
        let meters = circuit.veriloga_terminal_meters();
        for (meter, label) in circuit.veriloga_terminal_labels() {
            if result
                .branch_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(label))
                || !super::ac::deck_names_label_current(
                    netlist,
                    label,
                    crate::netlist::OutputAnalysisKind::Pss,
                )
            {
                continue;
            }
            let Some(source) = meters.get(*meter).map(|meter| meter.source.as_str()) else {
                continue;
            };
            let Some(waveform) = result
                .branch_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(source))
                .and_then(|index| result.branch_waveforms.get(index))
                .cloned()
            else {
                continue;
            };
            result.branch_names.push(label.clone());
            result.branch_waveforms.push(waveform);
        }
    }

    /// Record which of the orbit's nodes a Verilog-A instance owns as a
    /// solver unknown rather than a net, so the period is listed as a
    /// transient lists its own: a branch the module names as a current, and
    /// no unknown it never named. A circuit with none records nothing.
    pub(super) fn mark_instance_unknowns(result: &mut PssResult, circuit: &CircuitData) {
        // Node 0 is ground; the orbit's nodes start at 1.
        let mut unknowns = circuit.instance_unknown_kinds().split_off(1);
        unknowns.truncate(result.node_names.len());
        result.instance_unknowns = if unknowns.iter().any(Option::is_some) {
            unknowns
        } else {
            Vec::new()
        };
    }

    /// Build PssResult from transient waveform
    fn pss_build_result(
        &self,
        waveform: &TransientResult,
        period: Value,
        iterations: usize,
        residual_norm: Value,
        period_detected: bool,
    ) -> PssResult {
        let n_nodes = waveform.num_nodes;
        let n_points = waveform.time.len();

        let mut result = PssResult::new(period, n_nodes, n_points);
        result.time = waveform.time.clone();
        result.iterations = iterations;
        result.residual_norm = residual_norm;
        result.node_names = waveform.node_names.clone();
        result.branch_names = waveform.branch_names.clone();
        result.branch_waveforms = waveform
            .branch_currents
            .iter()
            .cloned()
            .map(PeriodicWaveform::from_values)
            .collect();
        result.period_detected = period_detected;

        for (i, wf) in result.waveforms.iter_mut().enumerate() {
            if i < waveform.voltages.len() {
                *wf = PeriodicWaveform::from_values(waveform.voltages[i].clone());
            }
        }
        let modules = self.module_variable_units();
        result.device_traces = waveform
            .device_op_traces
            .iter()
            .map(|trace| {
                crate::analysis::PssDeviceTrace::over_period(
                    trace.device_name.clone(),
                    trace.parameter.clone(),
                    modules
                        .units_of(&trace.device_name, &trace.parameter)
                        .map(str::to_owned),
                    trace.values.clone(),
                )
            })
            .collect();

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SimulationConfig;

    #[test]
    fn numerical_policy_controls_variational_shooting_on_the_same_circuit() {
        use crate::config::{NumericalPolicy, PeriodicPolicy, SpiceDialect};

        let deck =
            Netlist::parse("forced RC\nV1 in 0 SIN(0 1 1)\nR1 in out 1k\nC1 out 0 1u\n.end\n")
                .unwrap();
        let circuit = PssCircuit::new(Engine::default().build_circuit(&deck).unwrap()).unwrap();
        let config = PssConfig::new(1.);
        for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
            for periodic in [PeriodicPolicy::Native, PeriodicPolicy::Xyce] {
                let policy = NumericalPolicy {
                    periodic,
                    ..NumericalPolicy::NATIVE
                };
                let engine = Engine::new(
                    SimulationConfig::default()
                        .with_spice_dialect(dialect)
                        .with_numerical_policy(policy),
                );
                assert_eq!(
                    engine.pss_admits_variational(&circuit, &config),
                    periodic == PeriodicPolicy::Native
                );
            }
        }
    }

    #[test]
    fn numerical_policy_preserves_explicit_pss_timepoint_rhstol() {
        use crate::config::NumericalPolicy;
        // Native periodic checks and a weighted transient solver. Only
        // RHSTOL in the second trial asks for a tightly converged root.
        let trial = |rhstol: &str| {
            let deck = Netlist::parse(&format!(
                "PSS residual\nB1 out 0 I={{V(out)**2-2}}\nR1 out 0 1e12\n.options RELTOL=0.01 VNTOL=1m ABSTOL=0.01\n.options NONLIN-TRAN NOX=1 RELTOL=1 ABSTOL=1 DELTAXTOL=1 RHSTOL={rhstol} MAXSTEP=20 ENFORCEDEVICECONV=0\n.end\n"
            )).unwrap();
            let engine = Engine::new(
                SimulationConfig::default().with_numerical_policy(NumericalPolicy::NATIVE),
            )
            .resolved_for_netlist(&deck);
            assert_eq!(
                engine.config.resolved_numerical_policy(),
                NumericalPolicy::NATIVE
            );
            let mut circuit = PssCircuit::new(engine.build_circuit(&deck).unwrap()).unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let start = vec![1.; circuit.matrix_size()];
            engine
                .pss_newton_trial(
                    &mut circuit,
                    &mut matrix,
                    PssCompanionStep {
                        coeff: &CompanionCoefficients::backward_euler(),
                        t_next: 1e-6,
                        dt: 1e-6,
                        initialization: false,
                    },
                    &start,
                    &NoAbort,
                )
                .unwrap()
                .unwrap()[0]
        };
        let root = 2.0_f64.sqrt();
        let loose = (trial("1") - root).abs();
        let tight = (trial("1e-12") - root).abs();
        assert!(
            tight < 1e-10 && tight < loose,
            "loose={loose}, tight={tight}"
        );
    }

    #[test]
    fn forced_descriptor_candidates_require_physical_residual_acceptance() {
        let netlist = Netlist::parse("Forced candidate certificate\nV1 in 0 SIN(1 0.5 1)\nE1 out 0 in 0 2\nC1 out 0 1u\n.end\n").unwrap();
        let engine = Engine::default();
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        assert_eq!(circuit.state_dimension(), 0);
        let start = engine
            .pss_initial_node_solution(&mut circuit, &NoAbort)
            .unwrap();
        engine
            .pss_initialize_reactive_state(&mut circuit, &start)
            .unwrap();
        let output = circuit.get_node_by_name("out").unwrap();
        // Deliberately leave the compiled descriptor stale. Its proposed E1
        // current omits this load; the physical check must reject that proposal
        // and let Newton solve the complete, changed circuit.
        circuit.current_sources.add("Iextra".into(), output, 0, 1.0);
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let coeff = CompanionCoefficients::backward_euler();
        let step = PssCompanionStep {
            coeff: &coeff,
            t_next: 0.125,
            dt: 0.125,
            initialization: false,
        };
        let actual = engine
            .pss_newton_trial(&mut circuit, &mut matrix, step, &start, &NoAbort)
            .unwrap()
            .unwrap();
        let phase = std::f64::consts::TAU * step.t_next;
        let branch = circuit.num_nodes() + circuit.vcvs.branch_indices[0] - 1;
        assert!((actual[output - 1] - (2.0 + phase.sin())).abs() < 1e-12);
        assert!((actual[branch] + 1.0 + 1e-6 * std::f64::consts::TAU * phase.cos()).abs() < 1e-12);
    }

    #[test]
    fn pss_vbic_charge_matches_explicit_capacitors_for_both_polarities() {
        // All intrinsic nodes collapse onto the terminals. Zero grading
        // exponents make the junction charges linear, so their sum has an
        // independent ordinary-capacitor equivalent, including overlap and
        // a redundant B-C/B-E state loop.
        let engine = Engine::default();
        for method in [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
        ] {
            for polarity in ["NPN", "PNP"] {
                let devices = [
                    format!(
                        "Q1 0 out 0 vm\n.model vm {polarity}(LEVEL=4 IS=1e-40 IBEI=1e-40 IBCI=1e-40 CJE=100p CJC=20p MJE=0 MJC=0 TF=0 TR=0 CBEO=30p CBCO=9p RCX=0 RCI=0 RBX=0 RBI=0 RE=0 RBP=0 RS=0 CJEP=0 CJCP=0 CCSO=0 QCO=0 GAMM=0 ISP=0)\n"
                    ),
                    "C1 out 0 159p\n".to_owned(),
                ];
                let mut traces = Vec::new();
                for device in devices {
                    let netlist = Netlist::parse(&format!(
                        "VBIC charge oracle\nV1 in 0 SIN(0 0.1 1meg)\nR1 in out 1k\n{device}.end\n"
                    ))
                    .unwrap();
                    let mut circuit =
                        PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
                    assert_eq!(circuit.state_dimension(), 1);
                    circuit.set_state(&[0.04]).unwrap();
                    let mut matrix = engine.build_matrix(&circuit).unwrap();
                    circuit.link_indices(&matrix);
                    let seed = engine
                        .pss_initial_node_solution(&mut circuit, &NoAbort)
                        .unwrap();
                    let mut trace = PssStateTrace::default();
                    engine
                        .pss_run_tran_internal(
                            &mut circuit,
                            &mut matrix,
                            seed,
                            PssTraversal {
                                tstop: 1e-6,
                                max_step: 1e-6 / 64.0,
                                fixed_grid: true,
                                integration_method: Some(method),
                                retain_waveform: false,
                            },
                            Some(&mut trace),
                            &NoAbort,
                        )
                        .unwrap_or_else(|error| panic!("{method:?} {polarity}: {error}"));
                    assert_eq!(circuit.extract_state(), *trace.states.last().unwrap());
                    traces.push(trace);
                }
                assert_eq!(traces[0].times, traces[1].times);
                for (actual, expected) in traces[0].states.iter().zip(&traces[1].states) {
                    assert!(
                        (actual[0] - expected[0]).abs() < 1e-9,
                        "{method:?} {polarity}: {actual:?} != {expected:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn state_only_traversal_preserves_recorded_physics_at_adjacent_clocks() {
        let deck = "state-only traversal\nV1 in 0 SIN(0.2 0.1 1meg)\nR1 in out 1k\nC1 out 0 159p\nD1 out 0 dm\nL1 out load 10u\nR2 load 0 2k\n.model dm D(IS=1e-14 CJO=10p TT=1n)\n";
        let engine = Engine::default();
        let config = PssConfig::new(1e6).with_points_per_period(64);
        let bits = |values: &[Value]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        for method in [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
            IntegrationMethod::Gear2,
        ] {
            for (floor, mutual) in [(false, false), (true, false), (true, true)] {
                let extra = if mutual {
                    "L2 secondary 0 20u\nR3 secondary 0 3k\nK1 L1 L2 0.6\n"
                } else {
                    ""
                };
                let netlist = Netlist::parse(&format!("{deck}{extra}.end\n")).unwrap();
                let mut base = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
                let initial = vec![0.0; base.state_dimension()];
                base.set_state(&initial).unwrap();
                let mut times = (0..=64)
                    .map(|index| index as Value / 64.0 * config.period())
                    .collect::<Vec<_>>();
                if floor {
                    times.push(times[16].next_up());
                }
                times.sort_by(Value::total_cmp);
                base.integration_mesh =
                    Some(PssIntegrationMesh::from_times(config.period(), times).unwrap());
                let mut expected = None;
                for retain_waveform in [true, false] {
                    let mut circuit = base.clone();
                    let mut matrix = engine.build_matrix(&circuit).unwrap();
                    circuit.link_indices(&matrix);
                    let seed = engine
                        .pss_initial_node_solution(&mut circuit, &NoAbort)
                        .unwrap();
                    let mut trace = PssStateTrace::default();
                    let waveform = engine.pss_run_tran_internal(
                        &mut circuit,
                        &mut matrix,
                        seed,
                        PssTraversal {
                            tstop: config.period(),
                            max_step: config.period() / 64.0,
                            fixed_grid: true,
                            integration_method: Some(method),
                            retain_waveform,
                        },
                        Some(&mut trace),
                        &NoAbort,
                    );
                    let waveform = waveform.unwrap_or_else(|error| {
                        panic!("{method:?}, floor={floor}, mutual={mutual}, recorded={retain_waveform}: {error}")
                    });
                    assert_eq!(waveform.is_some(), retain_waveform);
                    assert_eq!(trace.times.last().copied(), Some(config.period()));
                    let samples = trace
                        .states
                        .iter()
                        .chain(&trace.solutions)
                        .map(|row| bits(row))
                        .collect::<Vec<_>>();
                    let history = [
                        bits(&circuit.capacitors.v_prev),
                        bits(&circuit.capacitors.v_prev_prev),
                        bits(&circuit.capacitors.v_prev_prev_prev),
                        bits(&circuit.capacitors.i_prev),
                        bits(&circuit.capacitors.i_eq),
                        bits(&circuit.inductors.i_prev),
                        bits(&circuit.inductors.i_prev_prev),
                        bits(&circuit.inductors.i_prev_prev_prev),
                        bits(&circuit.inductors.v_prev),
                    ];
                    let actual = (
                        bits(&trace.times),
                        samples,
                        history,
                        circuit.diode_history.clone(),
                    );
                    if let Some(expected) = &expected {
                        assert_eq!(&actual, expected);
                    } else {
                        expected = Some(actual);
                    }
                }
            }
        }
    }

    #[test]
    fn engine_shooting_newton_linear_solve_fails_closed_on_singular_system() {
        let engine = Engine::new(SimulationConfig::default());
        assert!(matches!(
            engine.pss_solve_linear_system(&[vec![0.0]], &[1.0]),
            Err(SimulationError::Solver(SolverError::SingularMatrix))
        ));
    }

    #[test]
    fn engine_shooting_newton_linear_solve_preserves_tiny_physical_scale() {
        let engine = Engine::new(SimulationConfig::default());
        let solution = engine
            .pss_solve_linear_system(&[vec![1.0e-18]], &[-1.0])
            .expect("a finite tiny coefficient is nonsingular");
        assert!((solution[0] / 1.0e18 - 1.0).abs() <= 4.0 * Value::EPSILON);
    }

    #[test]
    fn shooting_gmres_matches_direct_lu_with_stale_jacobian_preconditioner() {
        let n = 20;
        let mut current = vec![vec![0.0; n]; n];
        let mut previous = vec![vec![0.0; n]; n];
        for row in 0..n {
            current[row][row] = 3.0 + row as Value * 0.02;
            previous[row][row] = current[row][row] * 0.98;
            if row > 0 {
                current[row][row - 1] = -0.35;
                previous[row][row - 1] = -0.34;
            }
            if row + 1 < n {
                current[row][row + 1] = 0.2;
                previous[row][row + 1] = 0.19;
            }
        }
        let preconditioner = PssDenseLu::factor(&previous).unwrap();
        let rhs = (0..n)
            .map(|index| 0.4 - index as Value * 0.013)
            .collect::<Vec<_>>();
        let mut product = |vector: &[Value]| {
            Ok(current
                .iter()
                .map(|row| row.iter().zip(vector).map(|(a, b)| a * b).sum())
                .collect())
        };
        let iterative = pss_gmres(&mut product, &preconditioner, &rhs, 12, 4)
            .unwrap()
            .expect("preconditioned shooting GMRES should converge");
        let direct_factor = PssDenseLu::factor(&current).unwrap();
        let direct = direct_factor.solve(&rhs);
        for (actual, expected) in iterative.into_iter().zip(direct) {
            let scale = actual.abs().max(expected.abs()).max(1.0);
            assert!((actual - expected).abs() <= 2e-9 * scale);
        }
    }

    #[test]
    fn retained_pss_validates_branch_waveform_shape_values_and_names() {
        let (config, mut analysis, state) = retained_parts();
        analysis.result.branch_names = vec!["V1".to_owned()];
        analysis.result.branch_waveforms = vec![PeriodicWaveform::from_values(vec![
            1.0;
            analysis
                .result
                .time
                .len()
        ])];
        PssOperatingPoint::try_from_parts(config.clone(), analysis.clone(), state.clone()).unwrap();
        for mutation in 0..5 {
            let mut invalid = analysis.clone();
            match mutation {
                0 => {
                    invalid.result.branch_waveforms[0].values.pop();
                }
                1 => invalid.result.branch_waveforms[0].values[0] = Value::NAN,
                2 => invalid.result.branch_names[0] = " ".to_owned(),
                3 => {
                    invalid.result.branch_names.push("v1".to_owned());
                    invalid
                        .result
                        .branch_waveforms
                        .push(invalid.result.branch_waveforms[0].clone());
                }
                _ => invalid.result.branch_names.clear(),
            }
            assert!(
                PssOperatingPoint::try_from_parts(config.clone(), invalid, state.clone()).is_err()
            );
        }
    }

    fn retained_parts() -> (PssConfig, PssAnalysisResult, Vec<Value>) {
        let config = PssConfig::new(1.0)
            .with_harmonics(4)
            .with_points_per_period(16);
        let time = (0..=16)
            .map(|index| index as Value / 16.0)
            .collect::<Vec<_>>();
        let waveform = time
            .iter()
            .map(|time| (2.0 * std::f64::consts::PI * time).sin())
            .collect();
        let result = PssResult {
            period: 1.0,
            frequency: 1.0,
            iterations: 2,
            residual_norm: 1.0e-10,
            time,
            waveforms: vec![PeriodicWaveform::from_values(waveform)],
            node_names: vec!["out".to_owned()],
            instance_unknowns: Vec::new(),
            branch_names: Vec::new(),
            branch_waveforms: Vec::new(),
            period_detected: false,
            floquet_multipliers: Vec::new(),
            floquet_evidence: FloquetSpectrumEvidence::NoDynamicModes,
            floquet_orbit_kind: FloquetOrbitKind::Driven,
            trivial_floquet_multiplier_index: None,
            device_traces: Vec::new(),
        };
        (
            config,
            PssAnalysisResult {
                result,
                iterations: 2,
                final_residual: 1.0e-10,
                period: 1.0,
                monodromy: Vec::new(),
                mesh: Vec::new(),
                recurrence_confirmed: false,
                floquet_multipliers: Vec::new(),
                is_stable: true,
            },
            Vec::new(),
        )
    }

    fn assert_close(actual: Value, expected: Value) {
        let tolerance = 32.0 * Value::EPSILON * expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected:.17e}, got {actual:.17e}"
        );
    }

    #[test]
    fn pss_integration_override_is_honored_without_state_dependent_fixed_grid_switching() {
        assert_eq!(
            pss_integration_method(
                true,
                true,
                Some(IntegrationMethod::Gear2),
                IntegrationMethod::Gear2,
            ),
            IntegrationMethod::BackwardEuler
        );
        assert_eq!(
            pss_integration_method(
                false,
                true,
                Some(IntegrationMethod::Gear2),
                IntegrationMethod::BackwardEuler,
            ),
            IntegrationMethod::Gear2
        );
        assert_eq!(
            pss_integration_method(
                false,
                true,
                Some(IntegrationMethod::TrapGear),
                IntegrationMethod::Gear2,
            ),
            IntegrationMethod::Trapezoidal
        );
        assert_eq!(
            pss_integration_method(
                false,
                false,
                Some(IntegrationMethod::TrapGear),
                IntegrationMethod::Gear2,
            ),
            IntegrationMethod::Gear2
        );
        assert_eq!(
            pss_integration_method(false, true, None, IntegrationMethod::Gear2),
            IntegrationMethod::Trapezoidal
        );
    }

    #[test]
    fn adaptive_pss_gear2_uses_only_the_previous_accepted_timestep() {
        let mut history = PssAcceptedStepHistory::default();

        history.accept(1.0);
        let rejected_trial = history.coefficients_for_trial(IntegrationMethod::Gear2, 2.0);
        assert_close(rejected_trial.coeff_g, 5.0 / 3.0);
        assert_close(rejected_trial.coeff_v_n, 3.0);
        assert_close(rejected_trial.coeff_v_n_minus_1, -4.0 / 3.0);

        // Merely constructing coefficients for the rejected 2x trial cannot
        // rotate the accepted history. Its 0.5x retry still compares against
        // the original accepted 1.0 interval.
        assert_eq!(history.previous_accepted_dt, Some(1.0));
        let retry = history.coefficients_for_trial(IntegrationMethod::Gear2, 0.5);
        assert_close(retry.coeff_g, 4.0 / 3.0);
        assert_close(retry.coeff_v_n, 1.5);
        assert_close(retry.coeff_v_n_minus_1, -1.0 / 6.0);

        history.accept(0.5);
        let next_trial = history.coefficients_for_trial(IntegrationMethod::Gear2, 1.0);
        assert_close(next_trial.coeff_g, 5.0 / 3.0);
        assert_close(next_trial.coeff_v_n, 3.0);
        assert_close(next_trial.coeff_v_n_minus_1, -4.0 / 3.0);
    }

    #[test]
    fn adaptive_pss_gear2_without_accepted_timestep_history_restarts_at_order_one() {
        let history = PssAcceptedStepHistory::default();
        let coefficients = history.coefficients_for_trial(IntegrationMethod::Gear2, 2.0);
        let backward_euler = CompanionCoefficients::backward_euler();

        assert_eq!(coefficients.coeff_g, backward_euler.coeff_g);
        assert_eq!(coefficients.coeff_v_n, backward_euler.coeff_v_n);
        assert_eq!(
            coefficients.coeff_v_n_minus_1,
            backward_euler.coeff_v_n_minus_1
        );
        assert!(!coefficients.needs_two_history);
    }

    #[test]
    fn pss_reactive_state_reset_initializes_complete_capacitor_history() {
        let engine = Engine::new(SimulationConfig::default());
        let netlist = Netlist::parse("PSS history\nR1 out 0 1k\nC1 out 0 1n\n.end\n").unwrap();
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        circuit.capacitors.v_prev = vec![11.0];
        circuit.capacitors.v_prev_prev = vec![12.0];
        circuit.capacitors.v_prev_prev_prev = vec![13.0];
        circuit.capacitors.i_prev = vec![14.0];
        circuit.capacitors.i_eq = vec![15.0];

        engine
            .pss_initialize_reactive_state(&mut circuit, &[2.5])
            .unwrap();
        assert_eq!(circuit.capacitors.v_prev, vec![2.5]);
        assert_eq!(circuit.capacitors.v_prev_prev, vec![2.5]);
        assert_eq!(circuit.capacitors.v_prev_prev_prev, vec![2.5]);
        assert_eq!(circuit.capacitors.i_prev, vec![0.0]);
        assert_eq!(circuit.capacitors.i_eq, vec![0.0]);

        engine
            .pss_set_reactive_state(&mut circuit, &[-0.75])
            .unwrap();
        assert_eq!(circuit.capacitors.v_prev, vec![-0.75]);
        assert_eq!(circuit.capacitors.v_prev_prev, vec![-0.75]);
        assert_eq!(circuit.capacitors.v_prev_prev_prev, vec![-0.75]);
        assert_eq!(circuit.capacitors.i_prev, vec![0.0]);
        assert_eq!(circuit.capacitors.i_eq, vec![0.0]);
    }

    #[test]
    fn pss_accepted_step_rotates_complete_capacitor_history() {
        let netlist = Netlist::parse(
            "complete PSS capacitor history\n\
             V1 out 0 1\n\
             R1 out 0 1k\n\
             C1 out 0 100p\n\
             .end\n",
        )
        .expect("history fixture parses");
        let engine = Engine::new(SimulationConfig::default());
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut circuit = PssCircuit::new(circuit).unwrap();
        let mut matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        circuit.capacitors.v_prev[0] = 3.0;
        circuit.capacitors.v_prev_prev[0] = 2.0;
        circuit.capacitors.v_prev_prev_prev[0] = 1.0;
        circuit.capacitors.i_prev[0] = 0.0;
        circuit.capacitors.i_eq[0] = -1.0;

        engine
            .pss_run_tran_internal(
                &mut circuit,
                &mut matrix,
                vec![0.0; 2],
                PssTraversal {
                    tstop: 1.0e-9,
                    max_step: 1.0e-9,
                    fixed_grid: true,
                    integration_method: Some(IntegrationMethod::BackwardEuler),
                    retain_waveform: true,
                },
                None,
                &NoAbort,
            )
            .expect("one fixed PSS step converges");

        assert!(
            (circuit.capacitors.v_prev[0] - 1.0).abs() <= 8.0 * Value::EPSILON,
            "fixed-grid solve should retain the ideal-source voltage"
        );
        assert_eq!(
            circuit.capacitors.v_prev_prev[0].to_bits(),
            3.0_f64.to_bits()
        );
        assert_eq!(
            circuit.capacitors.v_prev_prev_prev[0].to_bits(),
            2.0_f64.to_bits()
        );
        assert!(circuit.capacitors.i_eq[0].is_finite());
        assert_ne!(circuit.capacitors.i_eq[0].to_bits(), (-1.0_f64).to_bits());
    }

    #[test]
    fn vcvs_initial_charge_rates_obey_the_matrix_unknown_limit() {
        for control in ["", "E1 out 0 in 0 2\nC2 out 0 0.2\n"] {
            let netlist = Netlist::parse(&format!(
                "PSS initialization limit\nI1 0 in SIN(0 1 1)\nR1 in 0 1\nC1 in 0 0.1\nD1 in 0 DM\n.model DM D(IS=0)\n{control}.end\n"
            )).unwrap();
            let mut circuit =
                PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
            let size = circuit.matrix_size();
            let mut config = SimulationConfig::default();
            config.resource_limits.max_matrix_unknowns = size;
            let error = Engine::new(config)
                .pss_initial_node_solution(&mut circuit, &NoAbort)
                .unwrap_err();
            assert!(
                matches!(error, SimulationError::ResourceLimit(ref limit)
                if limit.resource == crate::resource::ResourceKind::MatrixUnknowns),
                "{error}"
            );
            assert_eq!(circuit.matrix_size(), size);
        }
    }

    #[test]
    fn pss_cancelled_newton_trial_restores_behavioral_evaluator_state() {
        let netlist = Netlist::parse(
            "cancelled PSS trial rollback\n\
             B1 out 0 V=1\n\
             R1 out 0 1k\n\
             C1 out 0 100p\n\
             .end\n",
        )
        .expect("rollback fixture parses");
        let engine = Engine::new(SimulationConfig::default());
        let circuit = engine.build_circuit(&netlist).expect("circuit builds");
        let mut circuit = PssCircuit::new(circuit).unwrap();
        let matrix = engine.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let freeze_time = 0.0;
        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0].cached_exact_constraint_at(freeze_time),
            None
        );

        let abort = crate::abort_signal::CountingAbort::new(1);
        let error = engine
            .pss_initial_node_solution(&mut circuit, &abort)
            .expect_err("the second Newton iteration is cancelled");
        assert!(matches!(error, SimulationError::Aborted));
        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0].cached_exact_constraint_at(freeze_time),
            None,
            "the exact consistency solve must not leak its rejected expression cache"
        );
    }

    #[test]
    fn malformed_newton_matrix_preserves_the_solver_error_and_rolls_back_the_trial() {
        let netlist =
            Netlist::parse("invalid PSS matrix\nB1 out 0 V=1\nR1 out 0 1k\nC1 out 0 100p\n.end\n")
                .unwrap();
        let engine = Engine::default();
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        let size = circuit.matrix_size();
        // Keep every valid stamp slot, but give the solver a matrix whose
        // dimension disagrees with the circuit's RHS. This is a structural
        // failure; reducing the timestep or retrying Newton cannot repair it.
        let triplets = (0..=size)
            .flat_map(|row| (0..=size).map(move |column| (row, column, 0.0)))
            .collect::<Vec<_>>();
        let mut malformed = StaticMatrix::from_triplets(size + 1, size + 1, &triplets).unwrap();
        circuit.link_indices(&malformed);
        let coeff = CompanionCoefficients::for_method(IntegrationMethod::BackwardEuler);
        let step = PssCompanionStep {
            coeff: &coeff,
            t_next: 1e-9,
            dt: 1e-9,
            initialization: false,
        };
        let start = vec![0.0; size];
        let error = engine
            .pss_newton_trial(&mut circuit, &mut malformed, step, &start, &NoAbort)
            .expect_err(
                "a malformed sparse solve must not be converted to ordinary nonconvergence",
            );
        assert!(
            matches!(
                error,
                SimulationError::Solver(SolverError::InvalidCircuit(_))
            ),
            "{error}"
        );
        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0].cached_exact_constraint_at(step.t_next),
            None
        );

        let mut fresh = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        let mut fresh_matrix = engine.build_matrix(&fresh).unwrap();
        fresh.link_indices(&fresh_matrix);
        let expected = engine
            .pss_newton_trial(&mut fresh, &mut fresh_matrix, step, &start, &NoAbort)
            .unwrap()
            .unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let actual = engine
            .pss_newton_trial(&mut circuit, &mut matrix, step, &start, &NoAbort)
            .unwrap()
            .unwrap();
        assert_eq!(
            actual, expected,
            "the failed trial must not change a subsequent valid solve"
        );
    }

    #[test]
    fn rejected_prescribed_current_trials_do_not_change_the_retry_flux() {
        let netlist = Netlist::parse(
            "prescribed-current retry\nI1 0 a SIN(1000 1m 1meg 0 0 37)\nL1 a b 100u\nR1 b 0 0.0001\nI2 0 c SIN(-500 2m 1meg 0 0 -23)\nL2 c d 200u\nR2 d 0 0.0001\nK1 L1 L2 0.6\n.end\n"
        ).unwrap();
        let engine = Engine::default();
        for method in [IntegrationMethod::Trapezoidal, IntegrationMethod::Gear2] {
            let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
            circuit.set_state(&[]).unwrap();
            let initial = engine
                .pss_initial_node_solution(&mut circuit, &NoAbort)
                .unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let mut trace = PssStateTrace::default();
            engine
                .pss_run_tran_internal(
                    &mut circuit,
                    &mut matrix,
                    initial,
                    PssTraversal {
                        tstop: 2e-9,
                        max_step: 1e-9,
                        fixed_grid: true,
                        integration_method: Some(method),
                        retain_waveform: true,
                    },
                    Some(&mut trace),
                    &NoAbort,
                )
                .unwrap();
            let start = trace.solutions.last().unwrap();
            let accepted = circuit.clone();
            let coeff = CompanionCoefficients::for_method(method);
            for cancelled in [false, true] {
                let limited = Engine::new(SimulationConfig {
                    spice_dialect: crate::SpiceDialect::Xyce,
                    numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
                    transient_nonlinear_max_iterations: Some(1),
                    ..SimulationConfig::default()
                });
                let abort = crate::abort_signal::CountingAbort::new(1);
                let rejected = if cancelled { &engine } else { &limited }.pss_newton_trial(
                    &mut circuit,
                    &mut matrix,
                    PssCompanionStep {
                        coeff: &coeff,
                        t_next: 10e-9,
                        dt: 8e-9,
                        initialization: false,
                    },
                    start,
                    if cancelled { &abort } else { &NoAbort },
                );
                if cancelled {
                    assert!(matches!(rejected, Err(SimulationError::Aborted)));
                } else {
                    assert!(rejected.unwrap().is_none());
                }
                assert_eq!(circuit.inductors.i_prev, accepted.inductors.i_prev);
                assert_eq!(
                    circuit.inductors.i_prev_prev,
                    accepted.inductors.i_prev_prev
                );
                assert_eq!(circuit.inductors.v_prev, accepted.inductors.v_prev);
                let retry = PssCompanionStep {
                    coeff: &coeff,
                    t_next: 3e-9,
                    dt: 1e-9,
                    initialization: false,
                };
                let actual = engine
                    .pss_newton_trial(&mut circuit, &mut matrix, retry, start, &NoAbort)
                    .unwrap()
                    .unwrap();
                let mut fresh = accepted.clone();
                let mut fresh_matrix = engine.build_matrix(&fresh).unwrap();
                fresh.link_indices(&fresh_matrix);
                let expected = engine
                    .pss_newton_trial(&mut fresh, &mut fresh_matrix, retry, start, &NoAbort)
                    .unwrap()
                    .unwrap();
                assert_eq!(actual, expected, "{method:?}, cancelled={cancelled}");
            }
        }
    }

    /// A solve that misses the linear certificate is left to the step's own
    /// tests. They accept the step's answer and refuse it with any one unknown
    /// wrong.
    fn assert_one_wrong_unknown_is_refused(engine: &Engine, circuit: CircuitData) {
        let mut circuit = PssCircuit::new(circuit).unwrap();
        circuit
            .set_state(&vec![0.0; circuit.state_dimension()])
            .unwrap();
        let start = engine
            .pss_initial_node_solution(&mut circuit, &NoAbort)
            .unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let coeff = CompanionCoefficients::for_method(IntegrationMethod::Trapezoidal);
        let step = PssCompanionStep {
            coeff: &coeff,
            t_next: 1e-9,
            dt: 1e-9,
            initialization: false,
        };
        let solution = engine
            .pss_newton_trial(&mut circuit, &mut matrix, step, &start, &NoAbort)
            .unwrap()
            .unwrap();
        let mut accepts = |candidate: &[Value]| {
            let mut rhs = vec![0.0; candidate.len()];
            engine
                .pss_check_physical_candidate(
                    &mut circuit,
                    &mut matrix,
                    step,
                    candidate,
                    &mut rhs,
                    &mut Vec::new(),
                    false,
                )
                .unwrap()
        };
        assert!(accepts(&solution));
        for unknown in 0..solution.len() {
            let mut wrong = solution.clone();
            wrong[unknown] += 0.01 * wrong[unknown].abs().max(1e-3);
            assert!(!accepts(&wrong), "unknown {unknown} of {solution:?}");
        }
    }

    #[test]
    fn a_step_with_one_unknown_wrong_is_refused() {
        let engine = Engine::default();
        let netlist = Netlist::parse(
            "a line between reactances\nV1 in 0 SIN(0 1 100meg)\nR1 in a 50\nC1 a 0 10p\n\
             L1 a b 50n\nT1 b 0 c 0 Z0=75 TD=0.4n\nR2 c 0 50\n.end\n",
        )
        .unwrap();
        let circuit = engine
            .build_time_domain_circuit_with_abort(&netlist, &NoAbort)
            .unwrap();
        assert_one_wrong_unknown_is_refused(&engine, circuit);
    }

    /// The waves inside a block are unknowns too.
    #[test]
    fn a_step_through_a_block_with_one_unknown_wrong_is_refused() {
        // 10 pF across a 50 Ω line.
        let shunt =
            |f: f64| num_complex::Complex64::new(2.0, std::f64::consts::TAU * f * 10e-12 * 50.0);
        let mut file = String::from("# Hz S RI R 50\n");
        for f in (0..=100).map(|k| f64::from(k) * 1e7) {
            let (s, r) = (2.0 / shunt(f), 2.0 / shunt(f) - 1.0);
            file += &format!(
                "{f} {} {} {} {} {} {} {} {}\n",
                r.re, r.im, s.re, s.im, s.re, s.im, r.re, r.im
            );
        }
        let name = "pss-one-unknown-wrong.s2p";
        crate::xspice::register_data_file(name, &file).unwrap();
        let netlist = Netlist::parse(&format!(
            "block\nV1 in 0 SIN(0 1 100meg)\nR1 in a 50\nS1 a b 0 shunt\nR2 b 0 50\n\
             .model shunt S TSTONEFILE={name}\n.end\n"
        ))
        .unwrap();
        let engine = Engine::default();
        let circuit = engine
            .build_time_domain_circuit_with_abort(&netlist, &NoAbort)
            .unwrap();
        crate::xspice::unregister_data_file(name).unwrap();
        assert_one_wrong_unknown_is_refused(&engine, circuit);
    }

    #[test]
    fn a_large_absolute_flux_companion_cannot_hide_a_physical_voltage_residual() {
        let engine = Engine::default();
        let netlist =
            Netlist::parse("physical flux residual\nI1 0 a 1m\nL1 a b 100u\nR1 b 0 100\n.end\n")
                .unwrap();
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        circuit.set_state(&[]).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let mut solution = vec![0.0; circuit.matrix_size()];
        solution[circuit.get_node_by_name("a").unwrap() - 1] = 20.0;
        solution[circuit.get_node_by_name("b").unwrap() - 1] = 0.1;
        solution[circuit.num_nodes() + circuit.inductors.branch_indices[0] - 1] = 1e-3;
        let coeff = CompanionCoefficients::for_method(IntegrationMethod::BackwardEuler);
        let step = PssCompanionStep {
            coeff: &coeff,
            t_next: 1e-25,
            dt: 1e-25,
            initialization: false,
        };
        let mut rhs = vec![0.0; solution.len()];
        engine
            .pss_stamp_system(
                &mut circuit,
                &mut matrix,
                &mut rhs,
                step,
                &solution,
                true,
                None,
            )
            .unwrap();
        // The absolute matrix is backward-stable while missing almost 20 V:
        // its inductive terms are 1e18 V. Physical DAE certification must not
        // use those absolute-current terms as the voltage error scale.
        assert!(engine.pss_residual_convergence_met(&circuit, &mut matrix, &solution, &rhs, step));
        let mut correction = Vec::new();
        matrix
            .correction_rhs_into(&rhs, &solution, &mut correction)
            .unwrap();
        circuit
            .stabilize_inductor_correction_rhs(&mut correction, &solution, step, false)
            .unwrap();
        assert!(!engine.pss_inductor_residual_convergence_met(
            &circuit,
            &solution,
            &correction,
            &coeff
        ));
        rhs.fill(0.0);
        circuit.capture_inductor_trial_offsets(&solution, &rhs);
        circuit
            .stabilize_inductor_correction_rhs(&mut correction, &solution, step, true)
            .unwrap();
        assert!(!engine.pss_inductor_residual_convergence_met(
            &circuit,
            &solution,
            &correction,
            &coeff
        ));
    }

    #[test]
    fn tiny_pss_intervals_preserve_capacitor_current_and_the_outgoing_stencil() {
        for method in [
            IntegrationMethod::BackwardEuler,
            IntegrationMethod::Trapezoidal,
        ] {
            for bias in [0.0, 1e6] {
                let input = bias + 0.1;
                let initial = bias + 0.05;
                let netlist = Netlist::parse(&format!(
                    "capacitor precision\nV1 in 0 {input:.17e}\nR1 in out 1k\nC1 out 0 1n\n.end\n"
                ))
                .unwrap();
                let engine = Engine::default();
                let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
                let mut matrix = engine.build_matrix(&circuit).unwrap();
                circuit.link_indices(&matrix);
                engine
                    .pss_set_reactive_state(&mut circuit, &[initial])
                    .unwrap();
                let start = engine
                    .pss_initial_node_solution(&mut circuit, &NoAbort)
                    .unwrap();
                let corner = 0.2e-6_f64;
                let times = vec![
                    0.0,
                    corner,
                    Value::from_bits(corner.to_bits() + 8),
                    0.5e-6,
                    1e-6,
                ];
                circuit.integration_mesh =
                    Some(PssIntegrationMesh::from_times(1e-6, times.clone()).unwrap());
                let result = engine
                    .pss_run_tran_internal(
                        &mut circuit,
                        &mut matrix,
                        start,
                        PssTraversal {
                            tstop: 1e-6,
                            max_step: 0.25e-6,
                            fixed_grid: true,
                            integration_method: Some(method),
                            retain_waveform: true,
                        },
                        None,
                        &NoAbort,
                    )
                    .unwrap()
                    .unwrap();
                let output = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("out"))
                    .unwrap();
                let tolerance = 32.0 * Value::EPSILON * (bias + 1.0);
                let mut expected = initial;
                for (index, pair) in times.windows(2).enumerate() {
                    let dt = pair[1] - pair[0];
                    // Exact discrete RC solution, written as a small increment
                    // so the oracle does not cancel absolute companion terms.
                    let fraction = if index == 0 || method == IntegrationMethod::BackwardEuler {
                        dt / (1e-6 + dt)
                    } else {
                        2.0 * dt / (2e-6 + dt)
                    };
                    expected += fraction * (input - expected);
                    assert!(
                        (result.voltages[output][index + 1] - expected).abs() <= tolerance,
                        "{method:?}, bias={bias}, step={index}: actual={} expected={expected}",
                        result.voltages[output][index + 1]
                    );
                }
                let current = (input - expected) / 1e3;
                assert!(
                    (circuit.capacitors.i_prev[0] - current).abs() <= tolerance / 1e3,
                    "{method:?}, bias={bias}: current {} versus {current}",
                    circuit.capacitors.i_prev[0]
                );
            }
        }
    }

    #[test]
    fn adaptive_pss_stops_when_a_failed_trial_cannot_shrink_below_the_timestep_floor() {
        let netlist =
            Netlist::parse("bounded PSS retries\nV1 in 0 1\nR1 in out 1k\nC1 out 0 1n\n.end\n")
                .unwrap();
        let engine = Engine::new(SimulationConfig {
            spice_dialect: crate::SpiceDialect::Xyce,
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            transient_nonlinear_max_iterations: Some(1),
            min_timestep: 1e-12,
            ..SimulationConfig::default()
        });
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        let mut matrix = engine.build_matrix(&circuit).unwrap();
        circuit.link_indices(&matrix);
        let initial = vec![0.0; circuit.matrix_size()];
        // Every trial needs a second Newton iteration to confirm V(in)=1.
        // The abort budget distinguishes bounded convergence failure from
        // repeatedly solving the same minimum-size interval until cancellation.
        let error = engine
            .pss_run_tran_internal(
                &mut circuit,
                &mut matrix,
                initial,
                PssTraversal {
                    tstop: 1e-6,
                    max_step: 1e-6,
                    fixed_grid: false,
                    integration_method: None,
                    retain_waveform: true,
                },
                None,
                &crate::abort_signal::CountingAbort::new(100),
            )
            .unwrap_err();
        assert!(
            matches!(error, SimulationError::ConvergenceFailed(iterations) if iterations <= 16),
            "{error}"
        );
        assert_eq!(circuit.capacitors.v_prev, [0.0]);
        assert_eq!(circuit.capacitors.v_prev_prev, [0.0]);
        assert_eq!(circuit.capacitors.i_prev, [0.0]);
    }

    #[test]
    fn pss_initial_consistency_solve_fails_closed_on_nonconvergence() {
        let netlist = Netlist::parse(
            "nonconverged PSS initialization\n\
             B1 out 0 V=1\n\
             R1 out 0 1k\n\
             C1 out 0 1p\n\
             .end\n",
        )
        .expect("nonconvergence fixture parses");
        let builder = Engine::new(SimulationConfig::default());
        let mut circuit =
            PssCircuit::new(builder.build_circuit(&netlist).expect("circuit builds")).unwrap();
        let matrix = builder.build_matrix(&circuit).expect("matrix builds");
        circuit.link_indices(&matrix);
        let engine = Engine::new(SimulationConfig {
            max_iterations: 1,
            ..SimulationConfig::default()
        });
        let freeze_time = 0.0;
        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0].cached_exact_constraint_at(freeze_time),
            None
        );

        let error = engine
            .pss_initial_node_solution(&mut circuit, &NoAbort)
            .expect_err("a nonconverged frozen-state solve cannot fabricate an all-zero seed");
        assert!(matches!(error, SimulationError::ConvergenceFailed(1)));
        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0].cached_exact_constraint_at(freeze_time),
            None,
            "the nonconverged trial must restore its expression cache"
        );
    }

    #[test]
    fn retained_driven_orbit_without_reactive_state_is_valid_and_reports_nyquist_capacity() {
        let (config, analysis, shooting_state) = retained_parts();
        let operating_point =
            PssOperatingPoint::try_from_parts(config, analysis, shooting_state).unwrap();
        assert!(operating_point.shooting_state().is_empty());
        assert_eq!(operating_point.spectral_harmonic_capacity(), 7);
    }

    #[test]
    fn retained_local_source_corners_do_not_overstate_spectral_capacity() {
        let (config, mut analysis, shooting_state) = retained_parts();
        // Dense samples in the first base interval leave the other gaps intact.
        for index in (1..=32).rev() {
            analysis.result.time.insert(1, index as Value / 1024.0);
            for waveform in &mut analysis.result.waveforms {
                waveform.values.insert(1, 0.0);
            }
        }
        let point = PssOperatingPoint::try_from_parts(
            config.clone(),
            analysis.clone(),
            shooting_state.clone(),
        )
        .unwrap();
        assert_eq!(point.spectral_harmonic_capacity(), 7);
        analysis.result.time[40] += 0.01;
        let error =
            PssOperatingPoint::try_from_parts(config, analysis, shooting_state).unwrap_err();
        assert!(error.to_string().contains("integration gap"), "{error}");
    }

    #[test]
    fn retained_operating_point_rejects_structurally_tampered_numerical_evidence() {
        let (config, mut analysis, shooting_state) = retained_parts();
        analysis.result.frequency = 2.0;
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err()
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.result.node_names[0].clear();
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err()
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.result.floquet_multipliers = vec![num_complex::Complex64::new(Value::NAN, 0.0)];
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err()
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.floquet_multipliers = vec![num_complex::Complex64::new(0.5, 0.0)];
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err(),
            "outer compatibility roots must match the canonical nested vector"
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.is_stable = false;
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err(),
            "outer compatibility bool must match the canonical nested verdict"
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.result.floquet_orbit_kind = FloquetOrbitKind::Autonomous;
        assert!(
            PssOperatingPoint::try_from_parts(config.clone(), analysis, shooting_state.clone())
                .is_err(),
            "orbit policy must match the retained PSS configuration"
        );

        for unqualified_evidence in [
            FloquetSpectrumEvidence::NotComputed,
            FloquetSpectrumEvidence::NoDynamicModes,
        ] {
            let (_, mut analysis, mut nonempty_state) = retained_parts();
            analysis.monodromy = vec![vec![0.5]];
            analysis.result.floquet_evidence = unqualified_evidence;
            analysis.result.floquet_multipliers.clear();
            analysis.floquet_multipliers.clear();
            analysis.is_stable = false;
            nonempty_state.push(0.0);
            assert!(
                PssOperatingPoint::try_from_parts(config.clone(), analysis, nonempty_state,)
                    .is_err(),
                "retained nonempty monodromy must reject unqualified Floquet evidence"
            );
        }

        let (_, mut analysis, autonomous_state) = retained_parts();
        analysis.result.floquet_orbit_kind = FloquetOrbitKind::Autonomous;
        analysis.result.period_detected = true;
        analysis.is_stable = false;
        let autonomous_config = PssConfig::autonomous()
            .with_period_guess(1.0)
            .with_harmonics(4)
            .with_points_per_period(16);
        assert!(
            PssOperatingPoint::try_from_parts(autonomous_config, analysis, autonomous_state)
                .is_err(),
            "an autonomous zero-order orbit cannot authenticate its required phase mode"
        );

        let (_, mut analysis, _) = retained_parts();
        analysis.result.time[8] = 2.0;
        assert!(PssOperatingPoint::try_from_parts(config, analysis, shooting_state).is_err());
    }

    #[test]
    fn pss_delay_capability_retains_distributed_history_guard() {
        let mut circuit = PssCircuit::new(CircuitData::new()).unwrap();
        circuit.tlines.push(crate::device::TransmissionLine::new(
            "T1".to_string(),
            1,
            0,
            2,
            0,
            50.0,
            1.0e-9,
        ));

        Engine::ensure_pss_state_supported(&circuit).unwrap();
        circuit.tlines[0].set_distributed_rlgc(1.0, 1.0, 0.0, 1.0, 1.0);
        let error = Engine::ensure_pss_state_supported(&circuit)
            .expect_err("distributed-line convolution still needs its own state basis");
        assert!(error.to_string().contains("transmission-line convolution"));
    }

    #[test]
    fn affine_rc_tangents_match_central_differences_and_keep_every_mode() {
        // The first network has a fixed drive in common. A resistor between
        // neighbors in the second means a single tangent would be invalid.
        for (states, coupled) in [(12, false), (33, true)] {
            let mut body = String::from("RC sensitivities\nV1 inp 0 SIN(0 1 1k)\n");
            for i in 1..=states {
                body.push_str(&format!("R{i} inp n{i} 1k\nC{i} n{i} 0 {}n\n", 400 + i));
                if coupled && i > 1 {
                    body.push_str(&format!("Rx{i} n{} n{i} 2k\n", i - 1));
                }
            }
            let deck = Netlist::parse(&format!("{body}.end\n")).unwrap();
            let engine = Engine::new(
                SimulationConfig::default()
                    .with_numerical_policy(crate::config::NumericalPolicy::NATIVE),
            );
            let config = PssConfig::new(1e3)
                .with_harmonics(3)
                .with_points_per_period(32)
                .with_tstab_periods(1);
            let (pss, circuit, _, x0) = engine
                .run_pss_with_state_and_frozen_sources_abort(
                    &deck,
                    config.clone(),
                    &std::collections::BTreeSet::new(),
                    None,
                    None,
                    &crate::NoAbort,
                )
                .unwrap();
            assert_eq!(pss.floquet_multipliers.len(), states);
            assert_eq!(pss.monodromy.len(), states);
            let probe = PssJacobianProbe {
                period: pss.period,
                config: &config,
                fd_step: 1e-2,
            };
            let tangent = engine
                .pss_variational_monodromy(&circuit, &x0, probe, &crate::NoAbort)
                .unwrap()
                .expect("the RC monodromy is certified");
            let columns = engine
                .pss_sensitivity_columns(
                    &circuit,
                    &x0,
                    probe,
                    PssColumnStencil::Central,
                    false,
                    &crate::NoAbort,
                )
                .unwrap();
            for (i, row) in tangent.iter().enumerate() {
                for (j, &value) in row.iter().enumerate() {
                    let reference = columns[j][i];
                    assert!(
                        (value - reference).abs() < 1e-8,
                        "entry ({i},{j}): {value} vs {reference}"
                    );
                    assert!((pss.monodromy[i][j] - reference).abs() < 1e-8);
                    if !coupled && i != j {
                        assert_eq!(value, 0.0);
                    }
                }
            }
            if coupled {
                assert!(tangent[0][1].abs() > 1e-3);
            }
        }
    }

    #[test]
    fn affine_delay_monodromy_matches_central_differences() {
        // Reflections contract this line's history every period, so each
        // re-sampled delay basis closes by fixed-point steps and the qualified
        // mesh holds no Newton Jacobian to recycle.
        let deck = Netlist::parse(
            "Reflected pulse\nVIN in 0 PULSE(0 1 710n 5n 5n 20n 1u)\nRS in near 75\nT1 near 0 far 0 Z0=50 TD=137n\nRL far 0 100\n.end\n",
        )
        .unwrap();
        let mut simulation = SimulationConfig::default();
        simulation.resource_limits.max_result_values = 8_000_000;
        let engine = Engine::new(simulation);
        let config = PssConfig::new(1e6)
            .with_harmonics(1)
            .with_points_per_period(16)
            .with_tstab_periods(0)
            .with_tolerance(1e-8);
        let (pss, mut circuit, mut matrix, x0) = engine
            .run_pss_with_state_and_frozen_sources_abort(
                &deck,
                config.clone(),
                &std::collections::BTreeSet::new(),
                None,
                None,
                &crate::NoAbort,
            )
            .unwrap();
        assert!(Engine::pss_period_map_is_affine(&circuit, &config));
        assert!(
            pss.monodromy.len() > 16,
            "the delay owns the shooting basis"
        );
        engine.pss_set_reactive_state(&mut circuit, &x0).unwrap();
        let (x_t, _) = engine
            .pss_simulate_one_period::<false>(
                &mut circuit,
                &mut matrix,
                pss.period,
                &config,
                &crate::NoAbort,
            )
            .unwrap();
        let mut state = ShootingState::new(x0, pss.period);
        state.x_t = x_t;
        // Normwise relative distance from the reported monodromy to a
        // central-difference monodromy with the given relative step.
        let distance = |fd_step: Value| {
            let central = engine
                .pss_compute_monodromy(
                    &circuit,
                    &state,
                    PssJacobianProbe {
                        period: pss.period,
                        config: &config,
                        fd_step,
                    },
                    false,
                    &crate::NoAbort,
                )
                .unwrap();
            let scale = central
                .iter()
                .flatten()
                .fold(0.0_f64, |largest, value| largest.max(value.abs()));
            assert!(scale > 0.0);
            central
                .iter()
                .flatten()
                .zip(pss.monodromy.iter().flatten())
                .fold(0.0_f64, |largest, (c, a)| largest.max((c - a).abs()))
                / scale
        };
        // An affine map has no truncation error at any step, so a wide central
        // stencil is an oracle limited only by roundoff divided by its step.
        let wide = distance(1e-2);
        assert!(wide <= 1e-9, "wide central stencil differs by {wide:.3e}");
        // The production stencil divides the same traversal roundoff by a
        // cube-root-epsilon step, which bounds its own agreement.
        let production = distance(PSS_FD_STEP);
        assert!(
            production <= 1e-6,
            "production central stencil differs by {production:.3e}"
        );
    }

    #[test]
    fn pss_traversal_refuses_a_partial_trajectory() {
        let error = ensure_pss_traversal_complete(
            0.75,
            1.0,
            PssFixedGrid {
                enabled: false,
                index: 0,
                steps: 0,
            },
            Some(0.75),
        )
        .expect_err("the traversal must never publish a partial result");
        let message = error.to_string();
        assert!(message.contains("terminated without an accepted endpoint"));
        assert!(message.contains("refusing to publish a partial trajectory"));
    }

    #[test]
    fn pss_traversal_requires_the_exact_retained_endpoint() {
        let rounded = Value::from_bits(1.0_f64.to_bits() - 1);
        let error = ensure_pss_traversal_complete(
            rounded,
            1.0,
            PssFixedGrid {
                enabled: true,
                index: 32,
                steps: 32,
            },
            Some(rounded),
        )
        .expect_err("a nearby floating endpoint is not an exact completed traversal");
        assert!(
            error
                .to_string()
                .contains("exhausted the 32-step fixed grid")
        );

        ensure_pss_traversal_complete(
            1.0,
            1.0,
            PssFixedGrid {
                enabled: true,
                index: 32,
                steps: 32,
            },
            Some(1.0),
        )
        .expect("the exact retained endpoint is complete");
    }

    #[test]
    fn pss_continuation_recheck_detects_changed_external_dependency_bytes() {
        let path = std::env::temp_dir().join(format!(
            "rspice-pss-identity-unit-{}.csv",
            std::process::id()
        ));
        std::fs::write(&path, "0,0\n1e-6,1\n").expect("temporary PWL file is writable");
        let path_text = path.to_string_lossy().replace('\\', "/");
        let netlist = Netlist::parse(&format!(
            "* external identity test\nV1 out 0 PWL FILE=\"{path_text}\"\nC1 out 0 1p\n.end\n"
        ))
        .expect("external PWL dependency parses");
        let authenticated = Engine::pss_continuation_netlist_identity(&netlist)
            .expect("pre-build dependency snapshot is authenticated");

        // Change both bytes and length so this remains robust on filesystems
        // with coarse metadata granularity or aggressive read caching.
        std::fs::write(&path, "0,0\n1e-6,200\n").expect("temporary PWL file can change");
        let error = Engine::ensure_pss_continuation_netlist_identity(
            &netlist,
            &authenticated,
            "the test traversal",
        )
        .expect_err("changed external bytes must invalidate the pre-build snapshot");
        let _ = std::fs::remove_file(path);
        let message = error.to_string();
        assert!(message.contains("changed during the test traversal"));
        assert!(message.contains("external-file content"));
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn a_deserialized_pss_state_is_verified_when_it_is_read() {
        let netlist = Netlist::parse(
            "retained PSS read\nV1 in 0 DC 1\nR1 in out 1k\nR2 out 0 1k\nC1 out 0 1p\n.end\n",
        )
        .unwrap();
        let engine = Engine::new(SimulationConfig::default());
        let config = PssConfig::new(1.0e6)
            .with_harmonics(4)
            .with_points_per_period(32)
            .with_tstab_periods(0)
            .with_tolerance(1.0e-7);
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config, &NoAbort)
            .unwrap();
        // The producer's identity binds the configuration resolved for the deck.
        let resolved = engine.resolved_for_netlist(&netlist);
        let encoded = serde_json::to_value(&point).unwrap();
        let decoded: PssOperatingPoint = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(decoded, point);
        decoded
            .authenticate_producer(&netlist, &resolved.config, decoded.config())
            .unwrap();

        let mut tampered = encoded.clone();
        let state = tampered["shooting_state"][0].as_f64().unwrap();
        tampered["shooting_state"][0] = serde_json::json!(state + 0.125);
        let error = serde_json::from_value::<PssOperatingPoint>(tampered)
            .expect_err("a tampered retained PSS state must not read");
        assert!(
            error
                .to_string()
                .contains("numerical payload does not match"),
            "{error}"
        );

        let mut legacy = encoded;
        legacy.as_object_mut().unwrap().remove("producer_identity");
        let legacy: PssOperatingPoint = serde_json::from_value(legacy).unwrap();
        assert!(legacy.producer_identity().is_none());
        assert!(
            legacy
                .authenticate_producer(&netlist, &resolved.config, legacy.config())
                .unwrap_err()
                .to_string()
                .contains("legacy identityless artifact")
        );
    }
}
