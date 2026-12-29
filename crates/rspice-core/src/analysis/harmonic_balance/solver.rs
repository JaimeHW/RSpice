//! Harmonic Balance Newton Solver
//!
//! Core solver for Harmonic Balance analysis using Newton-Raphson iteration.
//! Solves the frequency-domain circuit equations: G*X + jω*C*X + F_NL(X) = I_S

use super::config::{HbConfig, HbConfigError};
use super::fft::HbFft;
use super::result::{HbResult, SpectralBranchCurrent, SpectralVoltage};
use crate::Value;
use crate::abort_signal::AbortSignal;
#[cfg(test)]
use crate::abort_signal::NoAbort;
use num_complex::Complex64;

mod capacitors;
mod code_models;
mod currents;
mod dc;
mod devices;
mod envelope;
#[cfg(feature = "veriloga-builtins-base")]
mod generated_veriloga;
mod held_charges;
mod integrals;
mod krylov;
mod linear;
mod linear_algebra;
mod native_bjt;
mod newton;
mod nonlinear_api;
mod periodic_ac;
mod quasi_periodic;
mod result_builder;
#[cfg(feature = "veriloga")]
mod veriloga;
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
mod veriloga_integrals;
mod wrapped_phases;

/// The transfer an operator with memory, carried as unknowns of its own,
/// applies at each harmonic.
#[derive(Debug, Clone)]
#[cfg_attr(
    not(any(feature = "veriloga", feature = "veriloga-builtins-base")),
    allow(dead_code)
)]
pub(crate) enum HbOperatorTransfer {
    /// An `idt` the model does not evaluate, its DC output zero, or one that
    /// takes its initial condition for its mean: `1/(jω)`.
    Integral,
    /// An `idt` or an `idtmod` phase: `1/(jω)`, its DC row holding its
    /// input's mean at zero, or at the rate of a phase's whole turns. The
    /// rest of the circuit sets the output's DC term, or the value the
    /// integral starts from does where nothing answers it.
    MeanFreeIntegral,
    /// A rational `laplace_*` filter: `H(jω)`.
    #[cfg(feature = "veriloga")]
    Laplace(Box<rspice_veriloga::laplace::StateSpaceFilter>),
    /// `absdelay` by a fixed delay `τ`: `e^{-jωτ}`.
    #[cfg(feature = "veriloga")]
    Delay(Value),
    /// A `ddt` that is not the derivative of a contributed charge: `jω`.
    Derivative,
}

#[cfg(feature = "veriloga-builtins-base")]
use generated_veriloga::HbGeneratedDevice;
#[cfg(feature = "veriloga-builtins-base")]
pub(crate) use generated_veriloga::generated_site_row_name;
pub(crate) use held_charges::OpenChargeReport;
pub(crate) use native_bjt::bjt_transport_name;
#[cfg(feature = "veriloga")]
use veriloga::HbVerilogADevice;
#[cfg(feature = "veriloga")]
pub(crate) use veriloga::RuntimeOrbitOutput;

#[cfg(feature = "veriloga")]
pub(crate) fn runtime_site_row_name(
    instance: &str,
    site: rspice_veriloga::vm::PeriodicOperatorSite,
    role: &str,
) -> String {
    format!("{instance}:{:?}{}:{role}", site.kind, site.slot)
}

pub(crate) use devices::ScaledNonnegative;
pub(crate) use native_bjt::NativeNoiseDevices;
pub(crate) use periodic_ac::{
    PeriodicCurrentTransfer, PeriodicNoiseOutput, PeriodicNoiseProjection, PeriodicObservation,
    normalize_scaled_noise_waveform,
};

#[cfg(test)]
pub(crate) use periodic_ac::small_signal_spectra_builds;
pub use periodic_ac::{
    PeriodicAcExcitation, PeriodicFlickerNoise, PeriodicNPortNoise, PeriodicNoiseRow,
    PeriodicNoiseSource, StationaryPortNoise,
};

/// What one harmonic-balance Newton inner loop is allowed to do: the gmin it
/// stamps with, the iteration ceiling, the relative and absolute convergence
/// tolerances, and how far the independent sources are ramped in.
#[derive(Clone, Copy)]
struct HbNewtonLimits {
    gmin: Value,
    max_iterations: usize,
    tol: Value,
    abstol: Value,
    source_scale: Value,
}

/// The tolerances a harmonic-balance line search accepts a step against.
#[derive(Clone, Copy)]
struct HbLineSearchLimits {
    gmin: Value,
    source_scale: Value,
    reltol: Value,
    current_abstol: Value,
}

/// The same, for the DC seed solve, which separates the current and voltage
/// absolute tolerances.
#[derive(Clone, Copy)]
struct HbDcLineSearchLimits {
    gmin: Value,
    reltol: Value,
    current_abstol: Value,
    voltage_abstol: Value,
    source_scale: Value,
}

/// The four nodes a harmonic-balance voltage switch spans: the switched branch
/// and the branch it senses.
#[derive(Clone, Copy)]
pub struct HbSwitchNodes {
    pub node_pos: usize,
    pub node_neg: usize,
    pub ctrl_pos: usize,
    pub ctrl_neg: usize,
}

/// A voltage switch's model card: the threshold and hysteresis voltages, the
/// on and off resistances, and the smoothing width (zero for the ideal
/// switch).
#[derive(Clone, Copy)]
pub struct HbVoltageSwitchModel {
    pub vt: Value,
    pub vh: Value,
    pub ron: Value,
    pub roff: Value,
    pub smooth: Value,
}

/// The sideband window a periodic small-signal solve is taken over: the offset
/// from the carrier and the inclusive sideband index range.
#[derive(Clone, Copy)]
pub(crate) struct PeriodicSidebandWindow {
    pub offset_hz: Value,
    pub sideband_min: i32,
    pub sideband_max: i32,
}

/// Conductance used to model an inductor as a DC short across every solve
/// path (full-spectrum residual, Jacobian, DC seed, linear solve). One value
/// everywhere keeps the operating point and the seed solving the same
/// circuit.
pub(crate) const DC_SHORT_CONDUCTANCE: Value = 1e6;

/// Return the DC-short surrogate admittance for one signed inductor-matrix
/// entry. The magnitude of an authored inductance is irrelevant at DC, but
/// the sign still carries the two-terminal topology: diagonal entries are
/// positive and off-diagonal entries are negative. Dropping that sign turns
/// `[+L, -L; -L, +L]` into an all-positive matrix and enforces `V+ = -V-`
/// instead of the physical short-circuit constraint `V+ = V-`.
#[inline]
fn inductor_dc_short_admittance(signed_inductance: Value) -> Value {
    signed_inductance.signum() * DC_SHORT_CONDUCTANCE
}

/// Whether the nonlinear HB kernel may construct a DC operating-point seed
/// before its first full frequency-domain Newton step.
///
/// This is crate-private because netlist semantics are resolved by the engine;
/// direct solver clients retain the historical seeded behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HbDcSeedPolicy {
    Enabled,
    Disabled,
}

/// Error types specific to Harmonic Balance solver
#[derive(Debug, Clone)]
pub enum HbError {
    /// The caller requested cooperative cancellation.
    Aborted,
    /// Newton iteration did not converge
    ConvergenceFailed { iterations: usize, residual: Value },
    /// Matrix is singular
    SingularMatrix,
    /// The current state's linear correction could not be certified, or
    /// left the finite range. Continuation may retry from another state.
    LinearConvergenceFailed(String),
    /// A linear solve failed for a reason that continuation cannot repair.
    LinearSolveFailed(String),
    /// Invalid circuit configuration
    InvalidCircuit(String),
    /// A device or residual evaluated at a state the solver proposed left the
    /// range the periodic system represents: a non-finite value, or one the
    /// Fourier transform cannot hold at a shared scale. A Newton trial that
    /// meets one is a rejected trial, as a transient step whose evaluation
    /// overflows is a rejected step; only a solve that has no other state to
    /// try reports it.
    NonFiniteSample(String),
    /// Invalid numerical solver configuration.
    InvalidConfig(HbConfigError),
    /// Working storage the solve needs could not be reserved. The size came
    /// from the configuration; the allocator, not a policy, refused it.
    Allocation {
        object: &'static str,
        bytes: usize,
        source: std::collections::TryReserveError,
    },
    /// The steady state turns ideal switches (no `SMOOTH`) on and off within
    /// the period. Harmonic balance can change a switch's state only at one
    /// of its `sample_points` samples, so the answer is not the circuit's.
    SwitchesToggle {
        /// The switches, by name, in the order they were registered.
        switches: Vec<String>,
        sample_points: usize,
        /// The first tone, for the shooting card the refusal names.
        fundamental_hz: Value,
        tones: usize,
    },
}

impl std::fmt::Display for HbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Aborted => write!(f, "Harmonic-balance solve aborted by user"),
            Self::ConvergenceFailed {
                iterations,
                residual,
            } => {
                write!(
                    f,
                    "HB convergence failed after {} iterations (residual: {:.3e})",
                    iterations, residual
                )
            }
            Self::SingularMatrix => write!(f, "Singular Jacobian matrix"),
            Self::LinearConvergenceFailed(msg) => write!(f, "Linear convergence failed: {msg}"),
            Self::LinearSolveFailed(msg) => write!(f, "Linear solve failed: {msg}"),
            Self::InvalidCircuit(msg) => write!(f, "Invalid circuit: {}", msg),
            Self::NonFiniteSample(msg) => write!(f, "Non-finite device sample: {msg}"),
            Self::InvalidConfig(error) => write!(f, "Invalid HB config: {error}"),
            Self::Allocation {
                object,
                bytes,
                source,
            } => write!(
                f,
                "Unable to allocate {object}: {bytes} bytes were needed: {source}"
            ),
            Self::SwitchesToggle {
                switches,
                sample_points,
                fundamental_hz,
                tones,
            } => f.write_str(
                &super::switching_refusal(
                    switches,
                    super::SwitchingReason::Sampled {
                        sample_points: *sample_points,
                    },
                    *fundamental_hz,
                    *tones,
                    None,
                )
                .0,
            ),
        }
    }
}

impl HbError {
    /// Only numerical convergence failures may enter the HB continuation ladder.
    pub(crate) fn is_convergence_failure(&self) -> bool {
        matches!(
            self,
            Self::ConvergenceFailed { .. }
                | Self::SingularMatrix
                | Self::LinearConvergenceFailed(_)
                | Self::NonFiniteSample(_)
        )
    }
}

impl std::error::Error for HbError {}

impl From<HbConfigError> for HbError {
    fn from(error: HbConfigError) -> Self {
        Self::InvalidConfig(error)
    }
}

/// Harmonic Balance solver state
#[derive(Debug)]
pub struct HbSolverState {
    /// Spectral voltage solution, indexed `[node][harmonic]`.
    pub x: Vec<Vec<Complex64>>,

    /// Residual vector, indexed `[node][harmonic]`.
    pub residual: Vec<Vec<Complex64>>,

    /// Per-row current scale, indexed `[node][harmonic]`: the sum of the magnitudes of
    /// every individual current contribution into the row, accumulated
    /// alongside the residual. Convergence is judged per row against
    /// abstol + reltol * scale (the SPICE KCL criterion), which a global
    /// norm cannot do: a microamp imbalance at a megohm node hides under
    /// the norm of a circuit whose stiff rows carry amps.
    pub residual_scale: Vec<Vec<Value>>,

    /// Current residual norm
    pub residual_norm: Value,

    /// Number of iterations
    pub iteration: usize,

    /// Total Newton iterations across the DC seed and harmonic continuation
    /// phases, never reset by the convergence ladder.
    pub total_iterations: usize,

    /// Converged flag
    pub converged: bool,

    /// Non-node spectra in the solver's canonical MNA coordinate order.
    /// Physical branch currents form the prefix; solver-owned typed auxiliary
    /// coordinates, when present, form the tail and are not current outputs.
    pub mna_branch_currents: Vec<Vec<Complex64>>,

    /// Residual spectra aligned with the non-node coordinates: physical KVL
    /// equations followed by explicitly registered integral-rate equations.
    pub(crate) mna_branch_residual: Vec<Vec<Complex64>>,

    /// Per-row contribution scales in each equation's own units.
    pub(crate) mna_branch_residual_scale: Vec<Vec<Value>>,

    /// Beginning of the integral-rate rows in the non-node coordinate arrays.
    /// Their absolute tolerance is in integrand units, not KVL volts.
    pub(crate) integral_branch_start: Option<usize>,
    /// Voltage-valued normalized capacitor rates follow expression integrals.
    pub(crate) capacitor_rate_branch_start: Option<usize>,
    /// Physical branch rows whose constitutive equation has current units.
    pub(crate) current_equation_branches: Vec<usize>,
    /// The junction bias each native BJT was evaluated at in each time
    /// sample, while a Newton solve limits them.
    pub(crate) junction_bias: Option<native_bjt::PeriodicJunctionBias>,
    /// Whether the next Newton solve's first iteration evaluates each native
    /// BJT at its own first Newton load rather than at the state's bias: a
    /// zero spectrum carries no junction history to limit against.
    pub(crate) opening_junction_load: bool,
}

impl HbSolverState {
    fn begin_newton_iteration(&mut self, iteration: usize) -> Result<(), HbError> {
        let total = self.total_iterations.checked_add(1).ok_or_else(|| {
            HbError::InvalidCircuit("HB iteration counter exceeds this platform".to_owned())
        })?;
        self.iteration = iteration;
        self.total_iterations = total;
        Ok(())
    }

    /// Create new solver state
    pub fn new(num_nodes: usize, num_harmonics: usize) -> Self {
        Self {
            x: vec![vec![Complex64::new(0.0, 0.0); num_harmonics + 1]; num_nodes],
            residual: vec![vec![Complex64::new(0.0, 0.0); num_harmonics + 1]; num_nodes],
            residual_scale: vec![vec![0.0; num_harmonics + 1]; num_nodes],
            residual_norm: f64::INFINITY,
            iteration: 0,
            total_iterations: 0,
            converged: false,
            mna_branch_currents: Vec::new(),
            mna_branch_residual: Vec::new(),
            mna_branch_residual_scale: Vec::new(),
            integral_branch_start: None,
            capacitor_rate_branch_start: None,
            current_equation_branches: Vec::new(),
            junction_bias: None,
            opening_junction_load: false,
        }
    }

    /// Fallibly allocate or validate the exact-MNA branch portion of this
    /// state without changing its public node-only construction contract.
    ///
    /// Existing branch currents are preserved so an authenticated operating
    /// point can enter a dependent solve. Empty residual workspaces are
    /// allocated transactionally; any nonempty incompatible shape fails
    /// closed instead of truncating or silently reordering state.
    pub(crate) fn try_prepare_mna_branches(
        &mut self,
        num_branches: usize,
        num_harmonics: usize,
    ) -> Result<(), HbError> {
        let width = num_harmonics.checked_add(1).ok_or_else(|| {
            HbError::InvalidCircuit(
                "HB branch-state harmonic width exceeds this platform".to_string(),
            )
        })?;
        let validate_complex_rows =
            |label: &str, rows: &[Vec<Complex64>], allow_empty: bool| -> Result<(), HbError> {
                if allow_empty && rows.is_empty() {
                    return Ok(());
                }
                if rows.len() != num_branches {
                    return Err(HbError::InvalidCircuit(format!(
                        "HB {label} has {} branch rows; expected {num_branches}",
                        rows.len()
                    )));
                }
                for (branch, row) in rows.iter().enumerate() {
                    if row.len() != width {
                        return Err(HbError::InvalidCircuit(format!(
                            "HB {label} branch {branch} has {} harmonics; expected {width}",
                            row.len()
                        )));
                    }
                    if row
                        .iter()
                        .any(|value| !value.re.is_finite() || !value.im.is_finite())
                    {
                        return Err(HbError::InvalidCircuit(format!(
                            "HB {label} branch {branch} contains a non-finite value"
                        )));
                    }
                    if row.first().is_some_and(|value| value.im != 0.0) {
                        return Err(HbError::InvalidCircuit(format!(
                            "HB {label} branch {branch} has a nonzero imaginary DC component"
                        )));
                    }
                }
                Ok(())
            };
        validate_complex_rows("MNA current state", &self.mna_branch_currents, true)?;
        validate_complex_rows("MNA residual state", &self.mna_branch_residual, true)?;
        if !self.mna_branch_residual_scale.is_empty() {
            if self.mna_branch_residual_scale.len() != num_branches {
                return Err(HbError::InvalidCircuit(format!(
                    "HB MNA residual scale has {} branch rows; expected {num_branches}",
                    self.mna_branch_residual_scale.len()
                )));
            }
            for (branch, row) in self.mna_branch_residual_scale.iter().enumerate() {
                if row.len() != width {
                    return Err(HbError::InvalidCircuit(format!(
                        "HB MNA residual scale branch {branch} has {} harmonics; expected {width}",
                        row.len()
                    )));
                }
                if row.iter().any(|value| !value.is_finite() || *value < 0.0) {
                    return Err(HbError::InvalidCircuit(format!(
                        "HB MNA residual scale branch {branch} contains an invalid value"
                    )));
                }
            }
        }

        let allocate_complex_rows = || -> Result<Vec<Vec<Complex64>>, HbError> {
            let mut rows = Vec::new();
            rows.try_reserve_exact(num_branches).map_err(|error| {
                HbError::InvalidCircuit(format!("HB MNA branch-row allocation failed: {error}"))
            })?;
            for _ in 0..num_branches {
                let mut row = Vec::new();
                row.try_reserve_exact(width).map_err(|error| {
                    HbError::InvalidCircuit(format!(
                        "HB MNA branch-spectrum allocation failed: {error}"
                    ))
                })?;
                row.resize(width, Complex64::new(0.0, 0.0));
                rows.push(row);
            }
            Ok(rows)
        };
        let allocate_scale_rows = || -> Result<Vec<Vec<Value>>, HbError> {
            let mut rows = Vec::new();
            rows.try_reserve_exact(num_branches).map_err(|error| {
                HbError::InvalidCircuit(format!(
                    "HB MNA branch-scale row allocation failed: {error}"
                ))
            })?;
            for _ in 0..num_branches {
                let mut row = Vec::new();
                row.try_reserve_exact(width).map_err(|error| {
                    HbError::InvalidCircuit(format!(
                        "HB MNA branch-scale allocation failed: {error}"
                    ))
                })?;
                row.resize(width, 0.0);
                rows.push(row);
            }
            Ok(rows)
        };

        let currents = self
            .mna_branch_currents
            .is_empty()
            .then(allocate_complex_rows)
            .transpose()?;
        let residual = self
            .mna_branch_residual
            .is_empty()
            .then(allocate_complex_rows)
            .transpose()?;
        let residual_scale = self
            .mna_branch_residual_scale
            .is_empty()
            .then(allocate_scale_rows)
            .transpose()?;
        if let Some(rows) = currents {
            self.mna_branch_currents = rows;
        }
        if let Some(rows) = residual {
            self.mna_branch_residual = rows;
        }
        if let Some(rows) = residual_scale {
            self.mna_branch_residual_scale = rows;
        }
        Ok(())
    }

    /// Compute residual norm (L2 over all nodes and harmonics)
    pub fn compute_residual_norm(&mut self) {
        // Accumulating squared magnitudes can overflow even when every
        // residual component is finite (for example, two values near
        // sqrt(f64::MAX)). `hypot` performs a scale-safe L2 accumulation and
        // still propagates non-finite input to a non-finite diagnostic norm.
        self.residual_norm = self
            .residual
            .iter()
            .chain(self.mna_branch_residual.iter())
            .flat_map(|node| node.iter())
            .fold(0.0, |norm, value| norm.hypot(value.re).hypot(value.im));
    }

    /// SPICE-style per-row convergence: every residual entry must satisfy
    /// |res| <= abstol + reltol * (sum of |contribution| into the row), using
    /// the scale accumulated during residual assembly. KCL-current and
    /// KVL-voltage rows each take their own absolute tolerance.
    pub(crate) fn rows_converged_with_branch_tolerances(
        &self,
        reltol: Value,
        current_abstol: Value,
        voltage_abstol: Value,
    ) -> bool {
        if !reltol.is_finite()
            || reltol < 0.0
            || !current_abstol.is_finite()
            || current_abstol < 0.0
            || !voltage_abstol.is_finite()
            || voltage_abstol < 0.0
        {
            return false;
        }
        // A residual taken at limited junctions is not the circuit's, as a
        // limited SPICE load is not converged (Xyce's origFlag, ngspice's
        // CKTnoncon).
        if self
            .junction_bias
            .as_ref()
            .is_some_and(native_bjt::PeriodicJunctionBias::limited)
        {
            return false;
        }
        let current_rows_converged = residual_rows_converged(
            &self.x,
            &self.residual,
            &self.residual_scale,
            reltol,
            current_abstol,
            false,
        );
        current_rows_converged
            && self.non_node_rows_converged(reltol, current_abstol, voltage_abstol, false)
    }

    /// DC convergence certificate with dimensionally distinct KCL-current and
    /// KVL-voltage absolute tolerances.
    pub(crate) fn dc_rows_converged_with_branch_tolerances(
        &self,
        reltol: Value,
        current_abstol: Value,
        voltage_abstol: Value,
    ) -> bool {
        if !reltol.is_finite() || reltol < 0.0 {
            return false;
        }
        if !current_abstol.is_finite()
            || current_abstol < 0.0
            || !voltage_abstol.is_finite()
            || voltage_abstol < 0.0
        {
            return false;
        }
        let current_rows_converged = residual_rows_converged(
            &self.x,
            &self.residual,
            &self.residual_scale,
            reltol,
            current_abstol,
            true,
        );
        current_rows_converged
            && self.non_node_rows_converged(reltol, current_abstol, voltage_abstol, true)
    }

    /// Dimensionless worst-row residual certificate shared by DC and
    /// full-spectrum Newton line searches. KCL and KVL rows use independent
    /// absolute tolerances, so amperes and volts are never added or dotted.
    pub(crate) fn certificate_merit(
        &self,
        reltol: Value,
        current_abstol: Value,
        voltage_abstol: Value,
        dc_only: bool,
    ) -> Result<Value, HbError> {
        if !reltol.is_finite()
            || reltol < 0.0
            || !current_abstol.is_finite()
            || current_abstol <= 0.0
            || !voltage_abstol.is_finite()
            || voltage_abstol <= 0.0
        {
            return Err(HbError::InvalidCircuit(
                "HB residual-certificate tolerances must be finite and positive".to_string(),
            ));
        }
        let current_merit = residual_rows_merit(
            "KCL-current",
            &self.x,
            &self.residual,
            &self.residual_scale,
            reltol,
            current_abstol,
            dc_only,
        )?;
        let voltage_merit = self.non_node_merit(reltol, current_abstol, voltage_abstol, dc_only)?;
        Ok(current_merit.max(voltage_merit))
    }

    /// Total number of spectral coordinates, or `usize::MAX` when publicly
    /// mutable state is malformed or cannot be represented. Resource and
    /// transport authorization must use the fallible internal qualifier.
    pub fn total_unknowns(&self) -> usize {
        self.try_total_unknowns().unwrap_or(usize::MAX)
    }

    /// Fallible coordinate count for resource authorization and transport
    /// validation. Unlike `total_unknowns`, this never treats a saturated
    /// value as evidence that a state fits a caller's resource budget.
    pub(crate) fn try_total_unknowns(&self) -> Result<usize, HbError> {
        if self.x.is_empty() && self.mna_branch_currents.is_empty() {
            return Ok(0);
        }
        let width = self.x.first().map(|row| row.len()).unwrap_or(0);
        if width == 0
            || self.x.iter().any(|row| row.len() != width)
            || self
                .mna_branch_currents
                .iter()
                .any(|row| row.len() != width)
        {
            return Err(HbError::InvalidCircuit(
                "HB solver state is not a nonempty rectangular spectral grid".to_string(),
            ));
        }
        self.x
            .len()
            .checked_add(self.mna_branch_currents.len())
            .and_then(|rows| rows.checked_mul(width))
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "HB solver-state coordinate count exceeds this platform".to_string(),
                )
            })
    }
}

#[inline]
fn residual_entry_converged(
    residual: Complex64,
    scale: Value,
    reltol: Value,
    abstol: Value,
) -> bool {
    if !residual.re.is_finite() || !residual.im.is_finite() || !scale.is_finite() || scale < 0.0 {
        return false;
    }
    let tolerance = abstol + reltol * scale;
    tolerance.is_finite() && residual.norm() <= tolerance
}

fn residual_rows_converged(
    solution: &[Vec<Complex64>],
    residual: &[Vec<Complex64>],
    scale: &[Vec<Value>],
    reltol: Value,
    abstol: Value,
    dc_only: bool,
) -> bool {
    if solution.len() != residual.len() || residual.len() != scale.len() {
        return false;
    }
    solution
        .iter()
        .zip(residual)
        .zip(scale)
        .all(|((solution_row, residual_row), scale_row)| {
            if solution_row.is_empty()
                || solution_row.len() != residual_row.len()
                || residual_row.len() != scale_row.len()
            {
                return false;
            }
            if dc_only {
                residual_entry_converged(residual_row[0], scale_row[0], reltol, abstol)
            } else {
                residual_row
                    .iter()
                    .zip(scale_row)
                    .all(|(&entry, &entry_scale)| {
                        residual_entry_converged(entry, entry_scale, reltol, abstol)
                    })
            }
        })
}

fn residual_rows_merit(
    label: &str,
    solution: &[Vec<Complex64>],
    residual: &[Vec<Complex64>],
    scale: &[Vec<Value>],
    reltol: Value,
    abstol: Value,
    dc_only: bool,
) -> Result<Value, HbError> {
    if solution.len() != residual.len() || residual.len() != scale.len() {
        return Err(HbError::InvalidCircuit(format!(
            "HB {label} certificate row cardinality is inconsistent"
        )));
    }
    let mut merit: Value = 0.0;
    for (row, ((solution_row, residual_row), scale_row)) in
        solution.iter().zip(residual).zip(scale).enumerate()
    {
        if solution_row.is_empty()
            || solution_row.len() != residual_row.len()
            || residual_row.len() != scale_row.len()
        {
            return Err(HbError::InvalidCircuit(format!(
                "HB {label} certificate row {row} has an inconsistent harmonic width"
            )));
        }
        let width = if dc_only { 1 } else { residual_row.len() };
        for harmonic in 0..width {
            let residual = residual_row[harmonic];
            let scale = scale_row[harmonic];
            if !residual.re.is_finite()
                || !residual.im.is_finite()
                || !scale.is_finite()
                || scale < 0.0
            {
                return Err(HbError::InvalidCircuit(format!(
                    "HB {label} certificate row {row}, harmonic {harmonic} is non-finite"
                )));
            }
            if harmonic == 0 && residual.im != 0.0 {
                return Err(HbError::InvalidCircuit(format!(
                    "HB {label} certificate row {row} has a nonzero imaginary DC residual"
                )));
            }
            let tolerance = abstol + reltol * scale;
            if !tolerance.is_finite() || tolerance <= 0.0 {
                return Err(HbError::InvalidCircuit(format!(
                    "HB {label} certificate row {row}, harmonic {harmonic} has an invalid tolerance"
                )));
            }
            let ratio = residual.norm() / tolerance;
            merit = merit.max(if ratio.is_finite() { ratio } else { Value::MAX });
        }
    }
    Ok(merit)
}

#[cfg(test)]
mod solver_state_qualification_tests {
    use super::*;

    #[test]
    fn residual_norm_remains_finite_for_finite_large_components() {
        let mut state = HbSolverState::new(1, 1);
        state.residual[0][0] = Complex64::new(1.0e308, 0.0);
        state.residual[0][1] = Complex64::new(0.0, 1.0e308);

        state.compute_residual_norm();

        assert!(state.residual_norm.is_finite());
        assert!((state.residual_norm / 1.0e308 - 2.0_f64.sqrt()).abs() <= 4.0e-15);
    }

    #[test]
    fn row_certificate_rejects_nonfinite_residuals_scales_and_tolerances() {
        let mut state = HbSolverState::new(1, 0);
        state.residual[0][0] = Complex64::new(1.0, 0.0);
        state.residual_scale[0][0] = Value::INFINITY;
        assert!(!state.rows_converged_with_branch_tolerances(
            1.0,
            Value::INFINITY,
            Value::INFINITY
        ));
        assert!(!state.dc_rows_converged_with_branch_tolerances(
            1.0,
            Value::INFINITY,
            Value::INFINITY
        ));

        state.residual[0][0] = Complex64::new(Value::INFINITY, 0.0);
        state.residual_scale[0][0] = 1.0;
        assert!(!state.rows_converged_with_branch_tolerances(1.0, 0.0, 0.0));
        assert!(!state.dc_rows_converged_with_branch_tolerances(1.0, 0.0, 0.0));

        state.residual[0][0] = Complex64::new(0.0, 0.0);
        assert!(!state.rows_converged_with_branch_tolerances(Value::NAN, 0.0, 0.0));
        assert!(!state.dc_rows_converged_with_branch_tolerances(-1.0, 0.0, 0.0));
    }

    #[test]
    fn branch_state_preparation_and_certificates_are_shape_strict() {
        let mut state = HbSolverState::new(1, 1);
        state
            .try_prepare_mna_branches(1, 1)
            .expect("one exact branch row is allocated");
        assert_eq!(state.try_total_unknowns().unwrap(), 4);
        assert_eq!(
            state
                .certificate_merit(1.0e-3, 1.0e-12, 1.0e-6, false)
                .unwrap(),
            0.0
        );
        assert!(state.rows_converged_with_branch_tolerances(1.0e-3, 1.0e-12, 1.0e-6));

        state.mna_branch_residual_scale[0].pop();
        assert!(!state.rows_converged_with_branch_tolerances(1.0e-3, 1.0e-12, 1.0e-6));
        assert!(
            state
                .certificate_merit(1.0e-3, 1.0e-12, 1.0e-6, false)
                .is_err()
        );
    }

    #[test]
    fn branch_preparation_rejects_nonreal_dc_current_evidence() {
        let mut state = HbSolverState::new(1, 1);
        state.mna_branch_currents =
            vec![vec![Complex64::new(0.0, 1.0e-30), Complex64::new(0.0, 0.0)]];
        let error = state
            .try_prepare_mna_branches(1, 1)
            .expect_err("harmonic zero must be exactly real");
        assert!(error.to_string().contains("imaginary DC"), "{error}");
    }
}

/// Voltage source branch for MNA
///
/// In Modified Nodal Analysis, voltage sources require branch current
/// variables to properly enforce voltage constraints.
#[derive(Debug, Clone, PartialEq)]
pub struct VoltageSourceBranch {
    /// Positive terminal node (1-indexed, 0 = ground)
    pub node_pos: usize,
    /// Negative terminal node (1-indexed, 0 = ground)
    pub node_neg: usize,
    /// Branch current variable index
    pub branch_idx: usize,
    /// DC voltage value
    pub dc_voltage: Value,
    /// AC harmonic spectrum entries `(harmonic_index, complex_voltage)`.
    ///
    /// Harmonic index `1` is the fundamental of the HB basis frequency.
    pub ac_harmonics: Vec<(usize, Complex64)>,
}

/// One canonical exact MNA branch shared by linear HB and the periodic
/// small-signal operators.
///
/// A large-signal registration retains the authored voltage-source spectrum
/// directly. A PAC/PNoise-only registration has `source == None`, because its
/// independent voltage-source row is a zero-valued small-signal constraint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ExactMnaBranch {
    /// Ideal voltage constraint. `source_index` preserves authored
    /// independent-source ordering for PAC excitation lookup.
    VoltageSource {
        branch_ordinal: usize,
        node_pos: usize,
        node_neg: usize,
        source_index: usize,
        source: Option<VoltageSourceBranch>,
    },
    /// Exact `Vpos - Vneg - j*omega*L*I = 0` branch equation.
    Inductor {
        branch_ordinal: usize,
        node_pos: usize,
        node_neg: usize,
        inductance: Value,
    },
    /// Exact `Vpos - Vneg - R*I = 0` resistor branch equation. This avoids a
    /// reciprocal conductance and therefore remains representable for every
    /// finite resistance that the circuit builder routes to branch form,
    /// including the exact-zero ideal constraint.
    Resistor {
        branch_ordinal: usize,
        node_pos: usize,
        node_neg: usize,
        resistance: Value,
        small_signal_resistance: Value,
    },
    /// Dependent ideal-voltage branch. Its zero-valued branch equation and
    /// control coefficients are completed by `exact_mna_static_entries`.
    ControlledVoltageSource {
        branch_ordinal: usize,
        node_pos: usize,
        node_neg: usize,
    },
    /// Port-current unknown with canonical nodal KCL incidence. Its complete
    /// constitutive row comes from a registered nonlinear device or exact
    /// frequency-dependent network.
    ConstitutivePort {
        branch_ordinal: usize,
        node_pos: usize,
        node_neg: usize,
    },
    /// Explicit descriptor coordinate without terminal incidence. Its complete
    /// differential equation comes from device F/Q sampling. A `canonical`
    /// coordinate is one of the circuit's own MNA branches, whose device
    /// stamps its row and its terminals' incidence itself (a generated compact
    /// model's branch); every other one is registered after the circuit's
    /// branches.
    AuxiliaryState {
        branch_ordinal: usize,
        canonical: bool,
    },
}

impl ExactMnaBranch {
    /// A coordinate registered after the circuit's own branches.
    fn is_auxiliary(&self) -> bool {
        matches!(
            self,
            Self::AuxiliaryState {
                canonical: false,
                ..
            }
        )
    }

    /// A coordinate the analysis gives no terminal incidence.
    fn has_no_terminals(&self) -> bool {
        matches!(self, Self::AuxiliaryState { .. })
    }

    fn ordinal_and_terminals(&self) -> (usize, usize, usize) {
        match self {
            Self::AuxiliaryState { branch_ordinal, .. } => (*branch_ordinal, 0, 0),
            Self::VoltageSource {
                branch_ordinal,
                node_pos,
                node_neg,
                ..
            }
            | Self::Inductor {
                branch_ordinal,
                node_pos,
                node_neg,
                ..
            }
            | Self::Resistor {
                branch_ordinal,
                node_pos,
                node_neg,
                ..
            }
            | Self::ControlledVoltageSource {
                branch_ordinal,
                node_pos,
                node_neg,
            }
            | Self::ConstitutivePort {
                branch_ordinal,
                node_pos,
                node_neg,
            } => (*branch_ordinal, *node_pos, *node_neg),
        }
    }
}

/// Exact frequency-domain constitutive network. Each variant emits the direct
/// MNA operator `Y(omega)`; residual/Jacobian paths consume its negative.
#[derive(Debug, Clone)]
pub(crate) enum ExactPeriodicNetwork {
    /// Ibranch - C*d(Vpos-Vneg)/dt = 0. Initial voltage is a startup
    /// constraint, not an additional steady-state voltage source.
    Capacitor {
        name: String,
        node_pos: usize,
        node_neg: usize,
        branch: usize,
        capacitance: Value,
    },
    /// A line of real impedance whose waves keep their shape: lossless, or
    /// distortionless with the frequency-independent `attenuation` in
    /// (0, 1]. `V1 - Z*I1 = attenuation*e^{-jw*delay}*(V2 + Z*I2)` and its
    /// reverse.
    ScalarWave {
        name: String,
        node1_pos: usize,
        node1_neg: usize,
        node2_pos: usize,
        node2_neg: usize,
        branch1: usize,
        branch2: usize,
        impedance: Value,
        delay: Value,
        attenuation: Value,
    },
    ScalarLtra {
        name: String,
        node1_pos: usize,
        node1_neg: usize,
        node2_pos: usize,
        node2_neg: usize,
        branch1: usize,
        branch2: usize,
        total_inductance: Value,
        total_capacitance: Value,
        total_resistance: Value,
    },
    /// An operator with memory carried as two unknowns of its own: the output
    /// row holds `y - T(jω) u = 0`, where `u` is the operator's input, which
    /// the sampler of its device constrains, and `T` its transfer.
    StatefulOperator {
        name: String,
        input: usize,
        output: usize,
        transfer: HbOperatorTransfer,
    },
    /// A legacy Gummel-Poon BJT's forward transport delayed by its PTF
    /// excess phase. `transport` is an unknown whose row the BJT's sampler
    /// holds at the undelayed forward current `I_F(t)`. The device carries
    /// `I_F(t - delay)` from `collector` to `emitter` in its place, so this
    /// adds `(exp(-jω delay) - 1) I_F` to the collector row and takes it
    /// from the emitter row: the transient's exact delay, harmonic by
    /// harmonic.
    GpTransportDelay {
        name: String,
        collector: usize,
        emitter: usize,
        transport: usize,
        delay: Value,
    },
    LosslessCpl {
        name: String,
        near_nodes: Vec<usize>,
        far_nodes: Vec<usize>,
        near_ref: usize,
        far_ref: usize,
        near_branches: Vec<usize>,
        far_branches: Vec<usize>,
        voltage_transform: Vec<Vec<Value>>,
        current_transform: Vec<Vec<Value>>,
        modal_impedances: Vec<Value>,
        modal_delays: Vec<Value>,
    },
    /// An N-port read from a Touchstone file: each port's branch row holds
    /// `b = S(jω)·a` in its voltages and currents, with `S` read from the
    /// data at every harmonic.
    NPort {
        port: std::sync::Arc<crate::device::nport::NPort>,
        /// Each port's branch row, as a solution index.
        branches: Vec<usize>,
    },
}

impl VoltageSourceBranch {
    /// Create new voltage source branch
    pub fn new(node_pos: usize, node_neg: usize, branch_idx: usize, dc_voltage: Value) -> Self {
        Self {
            node_pos,
            node_neg,
            branch_idx,
            dc_voltage,
            ac_harmonics: Vec::new(),
        }
    }

    fn set_harmonic_component(&mut self, harmonic: usize, value: Complex64) {
        if harmonic == 0 {
            return;
        }
        if let Some((_, component)) = self
            .ac_harmonics
            .iter_mut()
            .find(|(index, _)| *index == harmonic)
        {
            *component = value;
        } else {
            self.ac_harmonics.push((harmonic, value));
        }
    }
}

/// Harmonic Balance solver
///
/// HB solver supporting:
/// - Linear elements: R, C, L (with proper jωL admittance)
/// - MNA voltage sources with branch currents
/// - Nonlinear device Newton iteration via FFT/IFFT
#[derive(Debug)]
pub struct HbSolver {
    /// Configuration
    config: HbConfig,

    /// Resolved engine voltage tolerance for branch-equation certificates.
    voltage_abstol: Value,

    /// Authentication failure retained by the backwards-compatible
    /// infallible constructor. Numerical entry points return this as a typed
    /// error before touching the placeholder FFT or storage.
    configuration_error: Option<HbConfigError>,

    /// FFT processor
    fft: HbFft,

    /// Number of nodes
    num_nodes: usize,

    /// Number of harmonics (including DC)
    num_harmonics: usize,

    /// Number of branch currents in the canonical exact-MNA registry.
    num_branches: usize,

    /// Conductance matrix for each node combination
    /// Stored as sparse: (row, col) -> G
    g_matrix: Vec<(usize, usize, Value)>,

    /// Static conductance operator for PAC/PNoise linearization. Ordinary
    /// conductances are inserted identically into both matrices; resistors
    /// with an authored `AC=` override retain their DC conductance above and
    /// their small-signal conductance here.
    periodic_g_matrix: Vec<(usize, usize, Value)>,

    /// Capacitance matrix for each node combination
    /// Stored as sparse: (row, col) -> C
    c_matrix: Vec<(usize, usize, Value)>,

    /// Inductance matrix for each node combination
    /// Stored as sparse: (row, col) -> L
    /// Admittance Y = 1/(jωL) at each harmonic
    l_matrix: Vec<(usize, usize, Value)>,

    /// Voltage source branches for MNA
    /// Each branch may define AC entries on arbitrary HB harmonics.
    voltage_source_branches: Vec<VoltageSourceBranch>,

    /// Authored names aligned with `voltage_source_branches`.
    voltage_source_branch_names: Vec<String>,

    /// Exact branch equations used by PAC and PNoise conversion systems.
    periodic_mna_branches: Vec<ExactMnaBranch>,

    /// Authored names aligned with `periodic_mna_branches` in the circuit's
    /// canonical one-based MNA branch order.
    periodic_mna_branch_names: Vec<String>,

    /// Frequency-independent entries in the augmented node/branch MNA
    /// operator. Indices use the combined layout: nodes first, then branches
    /// in canonical one-based circuit order. Controlled sources use this for
    /// branch-control and current-output couplings that are not ordinary
    /// nodal conductances or branch incidence terms.
    exact_mna_static_entries: Vec<(usize, usize, Value)>,

    /// Frequency-dependent inductance entries in the augmented branch MNA
    /// operator. Indices use the same zero-based combined node/branch layout
    /// as `exact_mna_static_entries`. A value `M` stamps `-j*omega*M` in the
    /// direct HB/PAC operator and `+j*omega*M` in the residual/Jacobian
    /// convention. Coupled-inductor and transformer mutual terms live here;
    /// self-inductance remains owned by each exact branch descriptor.
    exact_mna_inductance_entries: Vec<(usize, usize, Value)>,

    /// Exact arbitrary-frequency distributed-network operators.
    exact_periodic_networks: Vec<ExactPeriodicNetwork>,

    /// The last direct exact Newton matrix, refilled while its pattern holds.
    exact_direct_matrix: Option<newton::ExactDirectMatrix>,

    /// Whether the next exact Newton correction is factored directly before
    /// GMRES is tried: set once GMRES stagnates, cleared once a
    /// factorization fails to certify.
    exact_direct_preferred: bool,

    /// Node names
    node_names: Vec<String>,

    /// Current source spectra, indexed `[node][harmonic]`.
    source_spectra: Vec<Vec<Complex64>>,

    /// Registered nonlinear devices for Newton iteration
    nonlinear_devices: Vec<HbNonlinearDevice>,
    /// Native physical BJT models retain every internal MNA state.
    native_bjts: Vec<crate::device::Bjt>,
    native_bsim3: Vec<crate::device::mosfet::bsim3v3::Bsim3v3Device>,
    native_bsim4: Vec<crate::device::mosfet::bsim4v8::Bsim4v8Device>,
    native_mos: Vec<crate::device::Mosfet>,
    native_vdmos: Vec<crate::device::Vdmos>,
    /// Memoryless code models, sampled through their node voltages.
    code_models: Vec<code_models::HbCodeModel>,
    periodic_capacitors: Vec<capacitors::PeriodicCapacitor>,

    /// Bound constitutive expressions over the complete physical/integral basis.
    behavioral_sources: crate::device::behavioral::BehavioralSources,
    behavioral_phase_dimensions: usize,
    /// The `idtmod` phases among their integrals, each with unknowns for its
    /// input and for the periodic part of its integral.
    behavioral_phases: Vec<wrapped_phases::BehavioralPhasePorts>,
    /// Zero-origin primitives for rates independent of physical coordinates.
    /// Other integrals keep their continuous rate equations and solved constants.
    prescribed_integrals: Vec<Option<integrals::prescribed::PrescribedIntegral>>,
    periodic_integral_budget: Option<usize>,
    quasi_prescribed_integrals: Option<quasi_periodic::prescribed::QuasiPrescribedIntegrals>,
    /// The charges that keep the value they start from, each beside the
    /// balance that leaves it open.
    held_charges: Vec<held_charges::HeldCharge>,
    /// Where a transient of the circuit starts, for the charges it keeps.
    start_solution: Option<Vec<Value>>,
    start_is_missing: bool,
    /// Sorted zero-based temperature/current state nodes. Electrical voltage
    /// limiting and shunt homotopy do not apply to these physical coordinates.
    non_electrical_nodes: Vec<usize>,
    /// Stable contributor owners aligned exactly with `nonlinear_devices`.
    /// Engine clients retain authored instance names; direct solver clients
    /// receive deterministic type-and-registration-index fallbacks.
    nonlinear_device_names: Vec<String>,
    /// Per-device thermal-noise temperature provenance, aligned with
    /// `nonlinear_devices`. Absolute TEMP values are retained directly so an
    /// extreme analysis temperature cannot destroy them through subtraction.
    nonlinear_noise_temperatures: Vec<NonlinearNoiseTemperature>,
    /// Verilog-A instances in the F/Q sampler, each with its primed charge probe.
    #[cfg(feature = "veriloga")]
    veriloga_nonlinear_devices: Vec<HbVerilogADevice>,
    /// Generated compact models in the F/Q sampler, each with its primed
    /// charge probe.
    #[cfg(feature = "veriloga-builtins-base")]
    generated_nonlinear_devices: Vec<HbGeneratedDevice>,
    /// Zero-based nodes of the generated compact models, sorted: the nodes a
    /// Newton step is limited on, as the transient limits them.
    #[cfg(feature = "veriloga-builtins-base")]
    generated_step_nodes: Vec<usize>,
    /// The small-signal conductance and capacitance spectra last built, with
    /// the steady state they linearize; every frequency point and sideband
    /// of a periodic small-signal run reads them from here.
    kept_small_signal_spectra: Option<periodic_ac::SmallSignalSpectraCache>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum NonlinearNoiseTemperature {
    Disabled,
    Ambient,
    Offset(Value),
    Absolute(Value),
}

impl NonlinearNoiseTemperature {
    fn resolve(self, ambient: Value) -> Option<Value> {
        match self {
            Self::Disabled => None,
            Self::Ambient => Some(ambient),
            Self::Offset(offset) => Some(ambient + offset),
            Self::Absolute(temperature) => Some(temperature),
        }
    }
}

/// Runtime representation of a nonlinear device for HB Newton iteration
///
/// This wraps device parameters and provides unified current/Jacobian evaluation.
/// Used during the Newton solve to compute nonlinear contributions in time domain.
#[derive(Debug, Clone)]
pub struct NonlinearDeviceInstance {
    /// Device type
    pub device_type: NonlinearDeviceType,
    /// Terminal nodes (0-indexed, device-specific ordering)
    pub terminals: Vec<usize>,
    /// Device parameters (device-specific interpretation)
    pub params: NonlinearDeviceParams,
}

/// Solver-owned nonlinear-device registration state.
///
/// The public device and parameter structs intentionally remain exhaustive and
/// source-compatible for direct HB clients. Engine-only resolved characteristics
/// live in this private wrapper instead of changing either public struct's layout.
#[derive(Debug, Clone)]
struct HbNonlinearDevice {
    device: NonlinearDeviceInstance,
    resolved_diode_junction: Option<crate::device::semiconductor::ResolvedDiodeJunction>,
    switch_branch: Option<Box<crate::device::VoltageSwitchBranch>>,
}

impl std::ops::Deref for HbNonlinearDevice {
    type Target = NonlinearDeviceInstance;

    fn deref(&self) -> &Self::Target {
        &self.device
    }
}

/// Type of nonlinear device
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NonlinearDeviceType {
    /// Two-terminal diode (anode, cathode)
    Diode,
    /// Four-terminal NMOS (drain, gate, source, bulk)
    Nmos,
    /// Four-terminal PMOS (drain, gate, source, bulk)
    Pmos,
    /// Three-terminal N-channel JFET (drain, gate, source)
    Njfet,
    /// Three-terminal P-channel JFET (drain, gate, source)
    Pjfet,
    /// Four-terminal voltage-controlled switch (p, n, cp, cn)
    VoltageSwitch,
}

/// Depletion-capacitance parameter set for one junction.
///
/// `cj0 = 0` disables the junction charge entirely; `fc` is the forward-bias
/// linearization knee (SPICE FC, default 0.5).
#[derive(Debug, Clone, Copy)]
pub struct DepletionCap {
    /// Zero-bias junction capacitance (F)
    pub cj0: Value,
    /// Built-in potential (V)
    pub vj: Value,
    /// Grading coefficient
    pub m: Value,
    /// Forward-bias depletion linearization coefficient
    pub fc: Value,
}

impl DepletionCap {
    /// A disabled junction (no charge).
    pub fn none() -> Self {
        Self {
            cj0: 0.0,
            vj: 1.0,
            m: 0.5,
            fc: 0.5,
        }
    }

    /// Construct a junction parameter set without mutating authored values.
    ///
    /// Production engine paths validate these values before constructing the
    /// HB solver. Direct solver clients are likewise responsible for passing
    /// finite `cj0 >= 0`, `vj > 0`, `0 <= m <= 1`, and `0 <= fc < 1`.
    pub fn new(cj0: Value, vj: Value, m: Value, fc: Value) -> Self {
        Self { cj0, vj, m, fc }
    }
}

impl Default for DepletionCap {
    fn default() -> Self {
        Self::none()
    }
}

/// Device parameters for nonlinear devices
#[derive(Debug, Clone)]
pub struct NonlinearDeviceParams {
    /// Saturation current (diode or gate-junction Is)
    pub is: Value,
    /// Ideality factor (n for diode)
    pub n: Value,
    /// Thermal voltage
    pub vt: Value,
    /// Threshold voltage (MOSFET)
    pub vth: Value,
    /// Transconductance parameter K = μCox W/L (MOSFET)
    pub kp: Value,
    /// Channel length modulation (MOSFET)
    pub lambda: Value,
    /// Channel thermal-noise coefficient gamma. The white drain-source
    /// density uses `4*k*T*gamma*|gm|` unless channel_noise_gdsnoi selects
    /// the MOS NLEV=3 law. MOS/JFET defaults use gamma=2/3.
    pub channel_noise_gamma: Value,
    /// Some(GDSNOI) selects the MOS1 NLEV=3 inversion-charge noise law;
    /// None retains the transconductance law. Some(0) disables that source.
    pub channel_noise_gdsnoi: Option<Value>,
    /// Body-effect coefficient gamma (MOSFET, V^0.5)
    pub gamma: Value,
    /// Surface potential phi (MOSFET, V)
    pub phi: Value,
    /// Switch ON resistance
    pub ron: Value,
    /// Switch OFF resistance
    pub roff: Value,
    /// Switch hysteresis voltage parameter (stored, currently not stateful in HB)
    pub vh: Value,
    /// Switch transition smoothness
    pub smooth: Value,
    /// Primary junction depletion capacitance (diode junction or JFET G-S)
    pub cap_a: DepletionCap,
    /// Secondary junction depletion capacitance (JFET G-D)
    pub cap_b: DepletionCap,
    /// Secondary-junction saturation current (MOS drain-bulk diode; the
    /// source-bulk diode rides on `is`)
    pub is2: Value,
    /// Total intrinsic oxide capacitance Cox' * W * Leff (MOS channel
    /// charge model; zero disables it)
    pub cox_wl: Value,
    /// Diode transit time (diffusion charge `TT * Id`)
    pub tt_f: Value,
    /// Junction GMIN beside each JFET gate junction (zero disables it)
    pub junction_gmin: Value,
    /// GMIN from a JFET's gate to whichever of source and drain acts as the
    /// source, as QSPICE loads it (zero disables it)
    pub jfet_acting_source_gmin: Value,
}

impl Default for NonlinearDeviceParams {
    fn default() -> Self {
        Self {
            is: 1e-14,
            n: 1.0,
            vt: 0.02585,
            vth: 0.7,
            kp: 2e-5,
            lambda: 0.0,
            channel_noise_gamma: 2.0 / 3.0,
            channel_noise_gdsnoi: None,
            gamma: 0.0,
            phi: 0.6,
            ron: 1.0,
            roff: 1e6,
            vh: 0.0,
            smooth: 0.1,
            cap_a: DepletionCap::none(),
            cap_b: DepletionCap::none(),
            is2: 1e-14,
            cox_wl: 0.0,
            tt_f: 0.0,
            junction_gmin: 0.0,
            jfet_acting_source_gmin: 0.0,
        }
    }
}

impl HbSolver {}
