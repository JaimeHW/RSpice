//! Per-instance runtime state for an executing model.
//!
//! [`VmContext`] holds everything that varies per device instance and per
//! timepoint: terminal voltages, resolved parameters, operator state for
//! `ddt`/`idt`, the filters and detectors in [`super::filters`], lookup
//! tables, and the [`IntegrationCoefficients`] the engine installs each step.
//! The compiled model stays shared and immutable; this is the only mutable
//! half, which is what lets a thousand instances share one compilation.
//!
//! Time-dependent operators compute from accepted state; only acceptance
//! commits their candidates. Limiters instead advance once per Newton
//! evaluation. Their assignment, value, and derivative programs share a pinned
//! previous-iteration value, independent of how often a program reads it.

use super::error::VmError;
use super::filters::{
    CrossCheckpoint, CrossDetector, DelayBuffer, DelayCheckpoint, SlewCheckpoint, SlewFilter,
    TransitionCheckpoint, TransitionFilter,
};
use super::shared::Shared;
use crate::codegen::LookupTable;
use crate::laplace::{LaplaceCheckpoint, StateSpaceFilter};
use crate::zfilter::ZiCheckpoint;
use rspice_veriloga_runtime::AnalogAnalysisPhase;
use rspice_veriloga_runtime::arithmetic::{IdtModOrigin, IdtModOriginCheckpoint};
use std::collections::BTreeMap;

/// Where the variables that hold accepted state lie, fixed when the instance
/// is built.
#[derive(Debug, Clone, Default)]
struct EventSlots {
    /// Sorted variable slots whose values persist only after an accepted
    /// point because they are written by analog event-control bodies.
    ///
    /// These slots use [`VmContext::accepted_event_variables`] as their committed
    /// lane, including ordinary variables whose entry reads retain a value.
    /// Locals defined before every read do not need this per-trial copy.
    state: Vec<usize>,
    /// Compact state positions of mixed-host digital event flags. The host
    /// owns the settled samples. Only a deferred event pass sees a raised
    /// flag on a nonzero transient step.
    digital: Vec<usize>,
    /// Evaluation-local predicates guarding effects outside event bodies.
    continuation: Vec<usize>,
    /// Compact accepted-state slots owned by ordinary procedural entry inputs.
    inputs: Vec<usize>,
    /// The subset that anchors an `idt` while its reset is active.
    integral_origins: Vec<usize>,
    /// Compiler-owned AD descendants of immutable procedural entry inputs.
    input_derivatives: Vec<usize>,
    /// Event-owned AD descendants reset only when a new numerical pass begins.
    state_derivatives: Vec<usize>,
}

/// Sparse circular-integrator history shared with native evaluation helpers.
#[doc(hidden)]
#[derive(Debug, Clone, Default)]
pub struct IdtModState {
    pub(crate) accepted: IdtModOrigin,
    pub(crate) candidate: Option<IdtModOrigin>,
}

/// A reset or rate change at the landing belongs to the next interval.
/// Keep it separate from the incoming samples used for error estimation.
#[derive(Debug, Clone, Copy)]
struct EventIntegral {
    slot: usize,
    value: f64,
    older: f64,
    rate: f64,
}

/// A changed modulus or offset can move the output immediately. Rewrap
/// the solved integral without advancing or mutating its circular origin.
pub(crate) fn sample_idtmod(
    state: Option<&IdtModState>,
    value: f64,
    modulus: f64,
    offset: f64,
) -> Result<f64, VmError> {
    state
        .and_then(|state| state.candidate.as_ref())
        .ok_or(VmError::InvalidInstruction(
            "missing circular-integrator candidate origin",
        ))?
        .wrapped_value(value, modulus, offset)
        .map_err(|error| VmError::InvalidNumericResult(error.into()))
}

pub(crate) const INTEGRATION_CANDIDATE_NONE: u8 = 0;
pub(crate) const INTEGRATION_CANDIDATE_VALID: u8 = 1;
pub(crate) const INTEGRATION_CANDIDATE_IDLE: u8 = 2;
pub(crate) const LIMITER_HISTORY_UNINITIALIZED: u8 = 3;
pub(crate) const LIMITER_HISTORY_VALID: u8 = 4;
pub(crate) const LIMITER_HISTORY_IDLE: u8 = 5;
/// A failed integration evaluation cannot be accepted until a fresh evaluation.
pub(crate) const INTEGRATION_CANDIDATE_FAILED: u8 = 6;

pub(crate) fn pin_limiter_history(
    status: &mut u8,
    previous: &mut f64,
    current: f64,
    initialized: bool,
) {
    if !matches!(
        *status,
        LIMITER_HISTORY_UNINITIALIZED | LIMITER_HISTORY_VALID
    ) {
        *previous = current;
        *status = if initialized {
            LIMITER_HISTORY_VALID
        } else {
            LIMITER_HISTORY_UNINITIALIZED
        };
    }
}

/// Ground as a terminal-pair endpoint: [`crate::expr_converter::GROUND_NODE`].
pub const CURRENT_PAIR_GROUND: usize = crate::expr_converter::GROUND_NODE;

pub fn terminal_pair_current_index(pos: usize, neg: usize, num_terminals: usize) -> Option<usize> {
    if pos == CURRENT_PAIR_GROUND && neg == CURRENT_PAIR_GROUND {
        return None;
    }

    let width = current_pair_axis_width(num_terminals)?;
    let pos = current_pair_axis_index(pos, num_terminals)?;
    let neg = current_pair_axis_index(neg, num_terminals)?;
    pos.checked_mul(width)?.checked_add(neg)
}

pub fn terminal_pair_current_endpoints(
    pair_index: usize,
    num_terminals: usize,
) -> Option<(usize, usize)> {
    let width = current_pair_axis_width(num_terminals)?;
    let len = terminal_pair_current_len(num_terminals)?;
    if pair_index >= len {
        return None;
    }

    let pos = current_pair_endpoint(pair_index / width, num_terminals)?;
    let neg = current_pair_endpoint(pair_index % width, num_terminals)?;
    (pos != CURRENT_PAIR_GROUND || neg != CURRENT_PAIR_GROUND).then_some((pos, neg))
}

pub fn terminal_pair_current_len(num_terminals: usize) -> Option<usize> {
    if num_terminals == 0 {
        return Some(0);
    }
    let width = current_pair_axis_width(num_terminals)?;
    width.checked_mul(width)
}

fn current_pair_axis_width(num_terminals: usize) -> Option<usize> {
    (num_terminals != 0)
        .then(|| num_terminals.checked_add(1))
        .flatten()
}

fn current_pair_axis_index(endpoint: usize, num_terminals: usize) -> Option<usize> {
    if endpoint == CURRENT_PAIR_GROUND {
        Some(num_terminals)
    } else if endpoint < num_terminals {
        Some(endpoint)
    } else {
        None
    }
}

fn current_pair_endpoint(axis_index: usize, num_terminals: usize) -> Option<usize> {
    if axis_index == num_terminals {
        Some(CURRENT_PAIR_GROUND)
    } else if axis_index < num_terminals {
        Some(axis_index)
    } else {
        None
    }
}

fn terminal_pair_current_storage_len(num_terminals: usize) -> usize {
    terminal_pair_current_len(num_terminals)
        .expect("terminal-pair current table dimensions overflow")
}

/// Runtime companion coefficients for `ddt`, `idt`, and `idtmod`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IntegrationCoefficients {
    pub active: bool,
    pub derivative_scale: f64,
    pub previous_value_scale: f64,
    pub older_value_scale: f64,
    pub previous_derivative_scale: f64,
}

impl From<rspice_veriloga_runtime::GeneratedDdtCoefficients> for IntegrationCoefficients {
    #[inline]
    fn from(coefficients: rspice_veriloga_runtime::GeneratedDdtCoefficients) -> Self {
        Self {
            active: coefficients.active,
            derivative_scale: coefficients.derivative_scale,
            previous_value_scale: coefficients.previous_value_scale,
            older_value_scale: coefficients.older_value_scale,
            previous_derivative_scale: coefficients.previous_derivative_scale,
        }
    }
}

impl From<IntegrationCoefficients> for rspice_veriloga_runtime::GeneratedDdtCoefficients {
    #[inline]
    fn from(coefficients: IntegrationCoefficients) -> Self {
        Self {
            active: coefficients.active,
            derivative_scale: coefficients.derivative_scale,
            previous_value_scale: coefficients.previous_value_scale,
            older_value_scale: coefficients.older_value_scale,
            previous_derivative_scale: coefficients.previous_derivative_scale,
        }
    }
}

impl IntegrationCoefficients {
    pub const fn inactive() -> Self {
        Self {
            active: false,
            derivative_scale: 0.0,
            previous_value_scale: 0.0,
            older_value_scale: 0.0,
            previous_derivative_scale: 0.0,
        }
    }

    /// The Backward Euler companion rule for one transient interval.
    ///
    /// A zero interval is the static-evaluation convention and yields inactive
    /// coefficients; the DC path spells a timepoint that way on purpose. Any
    /// other interval the rule cannot represent is *refused* rather than
    /// reduced to inactive coefficients, through the same floor and error the
    /// generated route's constructor,
    /// `CircuitData::prepare_veriloga_timepoint` and
    /// `mixed_integration_coefficients` refuse with. A module evaluated with
    /// its `ddt` contributions silently dropped is a different circuit: a
    /// charge-storing device abruptly becomes a resistor, and the caller sees a
    /// converged, plausible, wrong answer instead of a failure.
    ///
    /// The shared constructor owns the inclusive minimum interval.
    pub fn backward_euler(
        timestep: f64,
    ) -> Result<Self, rspice_veriloga_runtime::GeneratedDdtTimestepError> {
        rspice_veriloga_runtime::GeneratedDdtCoefficients::from_companion_values(
            1.0, 1.0, 0.0, false, false, timestep,
        )
        .map(Self::from)
    }

    /// Validate the same solver rule as generated models and filters.
    pub fn validate(self) -> Result<(), VmError> {
        rspice_veriloga_runtime::GeneratedDdtCoefficients::from(self)
            .validate()
            .map_err(VmError::InvalidRuntimeConfiguration)
    }
}

/// A checked derivative-stamp and internal-state rule pair shared by devices.
#[derive(Debug, Clone, Copy)]
pub struct IntegrationRules {
    derivative: IntegrationCoefficients,
    state: IntegrationCoefficients,
}

impl IntegrationRules {
    pub fn new(
        derivative: IntegrationCoefficients,
        state: IntegrationCoefficients,
    ) -> Result<Self, VmError> {
        derivative.validate()?;
        state.validate()?;
        if derivative.active != state.active {
            return Err(VmError::InvalidRuntimeConfiguration(
                "derivative and state integration rules must share the active analysis".into(),
            ));
        }
        Ok(Self { derivative, state })
    }

    pub fn coefficients(self) -> (IntegrationCoefficients, IntegrationCoefficients) {
        (self.derivative, self.state)
    }

    /// Prepare once for all devices taking this step, including the initial
    /// Backward Euler rule installed before the solver's selected rules.
    pub fn for_timestep(self, dt: f64) -> Result<PreparedIntegrationStep, VmError> {
        let backward_euler = checked_backward_euler(dt)?;
        if self.derivative.active != backward_euler.active {
            return Err(VmError::InvalidRuntimeConfiguration(
                "integration rules must be inactive exactly when the timestep is zero".into(),
            ));
        }
        Ok(PreparedIntegrationStep {
            dt,
            backward_euler,
            rules: self,
        })
    }
}

/// The `ddt` records of one instance that take Gear's rule while the circuit
/// takes the trapezoid. Every step copies the context of every instance, so
/// one without such a record holds no more than an empty pointer.
#[derive(Debug, Clone, Default)]
pub(crate) struct GearDerivatives(Option<Box<GearRecords>>);

#[derive(Debug, Clone, Default)]
struct GearRecords {
    /// By record.
    slots: Vec<bool>,
    /// Gear's rule for the present step.
    ///
    /// `None` while the circuit's own step is not the trapezoid's at order
    /// two: these records then take the circuit's rule as all others do.
    rule: Option<IntegrationCoefficients>,
}

impl GearDerivatives {
    /// The rule of the record `slot`, where it is not the circuit's.
    #[inline]
    pub(crate) fn of(&self, slot: usize) -> Option<&IntegrationCoefficients> {
        self.rule().filter(|_| self.contains(slot))
    }

    #[inline]
    fn rule(&self) -> Option<&IntegrationCoefficients> {
        self.0.as_ref().and_then(|records| records.rule.as_ref())
    }

    #[inline]
    pub(crate) fn contains(&self, slot: usize) -> bool {
        let records = self.0.as_ref();
        records.is_some_and(|records| records.slots.get(slot).copied().unwrap_or(false))
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Whether `slot` was not here yet.
    pub(crate) fn insert(&mut self, slot: usize) -> bool {
        let slots = &mut self.0.get_or_insert_default().slots;
        if slots.len() <= slot {
            slots.resize(slot + 1, false);
        }
        !std::mem::replace(&mut slots[slot], true)
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    /// The rule for these records, where there are any.
    pub(crate) fn set_rule(&mut self, rule: Option<IntegrationCoefficients>) {
        if let Some(records) = &mut self.0 {
            records.rule = rule;
        }
    }
}

/// Immutable, validated solver input. No device history is shared.
#[derive(Debug)]
pub struct PreparedIntegrationStep {
    dt: f64,
    backward_euler: IntegrationCoefficients,
    rules: IntegrationRules,
}

fn checked_backward_euler(dt: f64) -> Result<IntegrationCoefficients, VmError> {
    if !dt.is_finite() || dt < 0.0 {
        return Err(VmError::InvalidRuntimeConfiguration(format!(
            "transient timestep must be finite and non-negative, got {dt}"
        )));
    }
    let coefficients = IntegrationCoefficients::backward_euler(dt)
        .map_err(|error| VmError::InvalidRuntimeConfiguration(error.to_string()))?;
    coefficients.validate()?;
    Ok(coefficients)
}

impl Default for IntegrationCoefficients {
    fn default() -> Self {
        Self::inactive()
    }
}

#[cfg(feature = "native")]
pub(crate) use rspice_veriloga_runtime::idtmod_wrapped_value;

/// Controls whether named Verilog-A limiter functions participate in an
/// evaluation.
///
/// Newton assembly must use [`Self::NewtonLimited`]. Physical residual
/// probes and small-signal analyses evaluate the unmodified proposal and do
/// not read or update Newton limiter history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerilogAEvaluationMode {
    #[default]
    NewtonLimited,
    StaticProbe,
    /// Observe static DAE terms at the current physical analysis point:
    /// derivatives vanish and integral outputs retain their candidate value.
    /// Device entry points evaluate this mode on an isolated observation copy.
    StaticDaeProbe,
    SmallSignal,
}

impl VerilogAEvaluationMode {
    /// Select the production default for an analysis code
    /// (0=dc, 1=ac, 2=tran, 3=noise, 4=ic).
    pub const fn default_for_analysis(analysis_type: u8) -> Self {
        match analysis_type {
            1 | 3 => Self::SmallSignal,
            _ => Self::NewtonLimited,
        }
    }

    pub(crate) const fn dynamic_operators_enabled(self) -> bool {
        !matches!(self, Self::StaticDaeProbe)
    }

    pub(crate) const fn limiting_enabled(self) -> bool {
        matches!(self, Self::NewtonLimited)
    }
}

/// Execution context providing runtime state to the VM.
#[derive(Debug)]
pub struct VmContext {
    /// Node voltages (indexed by terminal)
    pub voltages: Vec<f64>,
    /// Internal node voltages (for nodes not in port list)
    pub internal_voltages: Vec<f64>,
    /// Branch currents
    pub currents: Vec<f64>,
    /// Solution values of branch-current unknowns (potential
    /// contributions), updated from the circuit solution each iteration
    pub branch_current_values: Vec<f64>,
    /// Terminal-pair branch current lookup table (flattened NxN matrix).
    terminal_pair_currents: Vec<f64>,
    /// Per-terminal instance connection mask used by `$port_connected`.
    pub port_connected: Shared<Vec<u8>>,
    /// Parameter values (indexed by parameter)
    pub parameters: Shared<Vec<f64>>,
    /// Whether each parameter was explicitly set on the instance
    /// One byte per parameter, rather than `Vec<bool>`'s packed bit storage.
    /// Native and secondary-WASM JIT ABIs both address this as a `u8` array.
    pub param_given: Shared<Vec<u8>>,
    /// Variable values (indexed by variable)
    pub variables: super::Variables,
    /// Pre-simulation assignments have completed for this analysis/configuration.
    pub(crate) analysis_initialized: bool,
    /// Variable storage comes from a successful evaluation at the current inputs.
    pub(crate) numerical_evaluation_valid: bool,
    /// Where the variables with accepted state of their own lie.
    event_slots: Shared<EventSlots>,
    /// Accepted values corresponding one-for-one with
    /// [`EventSlots::state`]. Runtime-only: checkpoints retain the
    /// canonical full variable vector after overlaying this committed lane.
    accepted_event_variables: Vec<f64>,
    /// Entry values for the current numerical evaluation. Acceptance may update
    /// committed state, but observations of this evaluation retain these inputs.
    evaluation_state_inputs: Vec<f64>,
    /// Lazily allocated task delivery state. Pure numerical models pay only
    /// for the optional pointer and allocate no effect storage.
    analog_effects: Option<Box<rspice_veriloga_runtime::AnalogEffectJournal>>,
    pub(crate) analog_occurrences: Option<Box<crate::analog_occurrences::AnalogOccurrenceJournal>>,
    /// The instance's open files, which the host installs; transacted with
    /// the event variables (see [`rspice_veriloga_runtime::AnalogFileTable`]).
    pub(crate) analog_files: Option<Box<dyn rspice_veriloga_runtime::AnalogFileTable>>,
    /// What the instance's value-returning system-function calls keep, when
    /// the model makes any; transacted with the event variables (see
    /// [`rspice_veriloga_runtime::AnalogSystemState`]).
    pub(crate) analog_system: Option<Box<rspice_veriloga_runtime::AnalogSystemState>>,
    /// Numerical replay/probe passes preserve the candidate journal and may
    /// not append calls to it. This is separate from the limiter policy.
    pub(crate) record_task_effects: bool,
    /// Current simulation time
    pub time: f64,
    /// Temperature in Kelvin
    pub temperature: f64,
    /// k/q for `$vt`: the pair the run's dialect gives Verilog-A, set once
    /// per instance.
    pub thermal_voltage_per_kelvin: f64,
    /// Simulator-owned values sampled by `$simparam` during evaluation.
    pub simulation_parameters: rspice_veriloga_runtime::GeneratedSimulationParameters,
    /// State variable values (current timestep) - for ddt/idt
    pub state_values: Vec<f64>,
    /// State variable values (previous timestep) - for ddt/idt
    pub state_values_prev: Vec<f64>,
    /// State values from two accepted points ago (Gear-2 history).
    pub state_values_older: Vec<f64>,
    /// Candidate derivative/input values for the current point.
    pub state_derivatives: Vec<f64>,
    /// Derivative/input values at the previous accepted point.
    pub state_derivatives_prev: Vec<f64>,
    /// Per-slot accepted initialization state. Integration operators consult
    /// this only for accepted history; limiters also use their dedicated slots
    /// as immediate Newton-iteration history.
    pub state_initialized: Vec<bool>,
    /// Per-slot evaluation status. Integration uses zero for an unseen slot,
    /// one for a candidate, and two for an idle integration slot. Limiters use
    /// three/four for an uninitialized/initialized previous-Newton snapshot
    /// and five for a limiter whose snapshot is idle. Six marks an integration
    /// evaluation that failed; beginning a new evaluation clears that failure.
    /// These operator families own disjoint slots. Runtime-only.
    pub(crate) state_candidate_valid: Vec<u8>,
    /// Exact older-history lane proposed by the current integration-state
    /// evaluation. This is transactional Newton state: `ddt` and `idt` use the
    /// logical previous value (including startup seeding), while `idtmod` uses
    /// that value translated onto the wrapped candidate's common branch.
    /// A limiter slot instead holds its previous Newton value, pinned before
    /// its first publication in this evaluation. Repeated primal/AD reads must
    /// all use that same history. Runtime-only; never serialized.
    pub(crate) state_older_candidate: Vec<f64>,
    pub(crate) idtmod_origins: BTreeMap<usize, IdtModState>,
    /// Per-evaluation slots the CFG route's prelude publishes into.
    ///
    /// One `f64` per distinct value entry output of a plan built through
    /// `CfgPrelude`, live for exactly one evaluation: the prelude writes every
    /// one of them and each value entry then returns the one it was assigned.
    /// Empty for every postfix plan, which is what production compiles, and
    /// sized by the device from the compiled model's
    /// `NativeRequiredStorage::prelude_slots` rather than from anything the
    /// interpreter knows. Runtime-only, and never serialized: a slot has no
    /// meaning outside the evaluation that wrote it.
    ///
    /// Read only by a JIT backend's evaluation context. The interpreter has no
    /// prelude — it executes each entry's own program — so a build with neither
    /// backend carries the field and never looks at it.
    #[cfg_attr(
        not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) prelude_slots: Vec<f64>,
    /// Current timestep (delta t) for transient analysis
    timestep: f64,
    /// Companion coefficients selected by the transient solver.
    integration: IntegrationCoefficients,
    /// Internal integrators and filters may need a full companion while ddt
    /// stamps participate in an externally weighted F/Q equation.
    state_integration: Option<IntegrationCoefficients>,
    /// The `ddt` records that are off the trapezoid.
    pub(crate) gear_derivatives: GearDerivatives,
    /// Lookup tables for $table_model interpolation
    pub lookup_tables: Shared<Vec<LookupTable>>,
    /// Delay buffers for absdelay function
    /// Each buffer stores (time, value) pairs for interpolation
    pub delay_buffers: Vec<DelayBuffer>,
    /// Transition filters for `transition(...)` state
    pub transition_filters: Vec<TransitionFilter>,
    /// Slew filters for `slew(...)` state
    pub slew_filters: Vec<SlewFilter>,
    /// Cross detectors for `cross(...)` state
    pub cross_detectors: Vec<CrossDetector>,
    /// Physical analysis (0=dc, 1=ac, 2=tran, 3=noise, 4=explicit IC).
    pub analysis_type: u8,
    pub analysis_phase: AnalogAnalysisPhase,
    /// Limiter behavior for the current device evaluation.
    pub evaluation_mode: VerilogAEvaluationMode,
    /// Outputs a periodic solver supplies for the operators with state it
    /// carries as unknowns, and the record of what the evaluation saw. The
    /// interpreter and compiled code read it alike.
    pub(crate) periodic_frame: Option<Box<super::PeriodicOperatorFrame>>,
    /// What the running program's value differentiates along, for the
    /// operators that record it. Native code names it in each call instead.
    pub(crate) derivative_column: super::DerivativeColumn,
    /// The charges each `ddt` of the module had where the step's balance was
    /// loaded, for the charge it keeps at acceptance.
    pub(crate) charge_ledger: super::charge_ledger::ChargeLedger,
    /// Cuts every operator action with memory while a small-signal
    /// linearization is measured; see [`crate::small_signal`].
    pub(crate) small_signal_tape: Option<Box<crate::small_signal::SmallSignalTape>>,
    /// Set when any named limiter changed its proposal during the latest
    /// limited Newton evaluation.
    pub(crate) limiter_active: u8,
    /// Whether the current evaluation is the first point of the analysis.
    pub analysis_initial_step: bool,
    /// Whether the current evaluation is the final point of the analysis.
    pub analysis_final_step: bool,
    /// Laplace state-space filters
    pub laplace_filters: Vec<StateSpaceFilter>,
    /// Instance multiplicity ($mfactor): the number of parallel copies
    /// this instance represents
    pub multiplicity: f64,
    /// Z-domain (sampled-data) filters for the zi_* operators
    pub zi_filters: Vec<crate::zfilter::ZiFilter>,
    /// Earliest absolute timer event requested during the latest evaluation.
    pub(crate) timer_event_bound: f64,
    /// Exact open endpoint of the next timer interval. Recovered from the
    /// accepted checkpoint time, never advanced by a speculative evaluation.
    pub(crate) timer_accepted_time: f64,
    pub(crate) timer_firings: TimerFirings,
    /// Whether this evaluation defers the analog events it finds
    /// ([`EVENT_DEFER`]), whether it found one ([`EVENT_DEFERRED`]), and
    /// whether it reads the operators already solved at this point ([`EVENT_SAMPLE`]).
    /// Speculative: every evaluation sets it afresh; see
    /// [`Self::gate_analog_event`].
    pub(crate) event_deferral: u8,
    /// Set on the copy that runs an accepted point's deferred events, whose
    /// evaluation fires them in place.
    event_pass: EventPass,
    /// The event-state lane the deferred events left at the evaluation's
    /// point, committed in place of the left-limit evaluation's own; see
    /// [`crate::device::VerilogADevice::run_deferred_event_pass`]. Empty
    /// unless the latest evaluation ran an event pass.
    pub(crate) event_lane_after: Vec<f64>,
    /// Changed companions from the same deferred evaluation.
    event_integrals: Vec<EventIntegral>,
    /// Whether [`Self::event_lane_after`] moves a value the equations read:
    /// the point is a discontinuity, and integration restarts from it.
    pub(crate) event_lane_stepped: bool,
    /// Trial (endpoint, width) whose deferred event already requested a
    /// Newton retry. Re-evaluating the event must not request it forever.
    /// Discard on rejection and acceptance. Never serialized.
    pub(crate) event_newton_retry: Option<(f64, f64)>,
    /// Accepted: the time of the accepted point whose events moved the
    /// event-state lane, while the interval leaving it is solved. Every
    /// `transition` dates the step that explains at that time, as it does a
    /// discrete step the mixed host states
    /// ([`Self::set_transition_input_step_origin`]).
    pub(crate) accepted_event_step: Option<f64>,
    /// The origin the mixed host stated for the trial.
    host_input_step_origin: Option<f64>,
}

/// Field by field, so that [`Clone::clone_from`] reuses every buffer the
/// destination already holds: a transient step refreshes its rollback copy of
/// each instance this way, and a copy that allocated its two dozen vectors
/// afresh was most of a small module's cost per step. Both functions name
/// every field, so a new one cannot be left out of either.
impl Clone for VmContext {
    #[allow(clippy::clone_on_copy)]
    fn clone(&self) -> Self {
        let Self {
            voltages,
            internal_voltages,
            currents,
            branch_current_values,
            terminal_pair_currents,
            port_connected,
            parameters,
            param_given,
            variables,
            analysis_initialized,
            numerical_evaluation_valid,
            event_slots,
            accepted_event_variables,
            evaluation_state_inputs,
            analog_effects,
            analog_occurrences,
            analog_files,
            analog_system,
            record_task_effects,
            time,
            temperature,
            thermal_voltage_per_kelvin,
            simulation_parameters,
            state_values,
            state_values_prev,
            state_values_older,
            state_derivatives,
            state_derivatives_prev,
            state_initialized,
            state_candidate_valid,
            state_older_candidate,
            idtmod_origins,
            prelude_slots,
            timestep,
            integration,
            state_integration,
            gear_derivatives,
            lookup_tables,
            delay_buffers,
            transition_filters,
            slew_filters,
            cross_detectors,
            analysis_type,
            analysis_phase,
            evaluation_mode,
            periodic_frame,
            derivative_column,
            charge_ledger,
            small_signal_tape,
            limiter_active,
            analysis_initial_step,
            analysis_final_step,
            laplace_filters,
            multiplicity,
            zi_filters,
            timer_event_bound,
            timer_accepted_time,
            timer_firings,
            event_deferral,
            event_pass,
            event_lane_after,
            event_integrals,
            event_lane_stepped,
            event_newton_retry,
            accepted_event_step,
            host_input_step_origin,
        } = self;
        Self {
            voltages: voltages.clone(),
            internal_voltages: internal_voltages.clone(),
            currents: currents.clone(),
            branch_current_values: branch_current_values.clone(),
            terminal_pair_currents: terminal_pair_currents.clone(),
            port_connected: port_connected.clone(),
            parameters: parameters.clone(),
            param_given: param_given.clone(),
            variables: variables.clone(),
            analysis_initialized: analysis_initialized.clone(),
            numerical_evaluation_valid: numerical_evaluation_valid.clone(),
            event_slots: event_slots.clone(),
            accepted_event_variables: accepted_event_variables.clone(),
            evaluation_state_inputs: evaluation_state_inputs.clone(),
            analog_effects: analog_effects.clone(),
            analog_occurrences: analog_occurrences.clone(),
            analog_files: analog_files.clone(),
            analog_system: analog_system.clone(),
            record_task_effects: record_task_effects.clone(),
            time: time.clone(),
            temperature: temperature.clone(),
            thermal_voltage_per_kelvin: thermal_voltage_per_kelvin.clone(),
            simulation_parameters: simulation_parameters.clone(),
            state_values: state_values.clone(),
            state_values_prev: state_values_prev.clone(),
            state_values_older: state_values_older.clone(),
            state_derivatives: state_derivatives.clone(),
            state_derivatives_prev: state_derivatives_prev.clone(),
            state_initialized: state_initialized.clone(),
            state_candidate_valid: state_candidate_valid.clone(),
            state_older_candidate: state_older_candidate.clone(),
            idtmod_origins: idtmod_origins.clone(),
            prelude_slots: prelude_slots.clone(),
            timestep: timestep.clone(),
            integration: integration.clone(),
            state_integration: state_integration.clone(),
            gear_derivatives: gear_derivatives.clone(),
            lookup_tables: lookup_tables.clone(),
            delay_buffers: delay_buffers.clone(),
            transition_filters: transition_filters.clone(),
            slew_filters: slew_filters.clone(),
            cross_detectors: cross_detectors.clone(),
            analysis_type: analysis_type.clone(),
            analysis_phase: analysis_phase.clone(),
            evaluation_mode: evaluation_mode.clone(),
            periodic_frame: periodic_frame.clone(),
            derivative_column: *derivative_column,
            charge_ledger: charge_ledger.clone(),
            small_signal_tape: small_signal_tape.clone(),
            limiter_active: limiter_active.clone(),
            analysis_initial_step: analysis_initial_step.clone(),
            analysis_final_step: analysis_final_step.clone(),
            laplace_filters: laplace_filters.clone(),
            multiplicity: multiplicity.clone(),
            zi_filters: zi_filters.clone(),
            timer_event_bound: timer_event_bound.clone(),
            timer_accepted_time: timer_accepted_time.clone(),
            timer_firings: timer_firings.clone(),
            event_deferral: event_deferral.clone(),
            event_pass: event_pass.clone(),
            event_lane_after: event_lane_after.clone(),
            event_integrals: event_integrals.clone(),
            event_lane_stepped: event_lane_stepped.clone(),
            event_newton_retry: *event_newton_retry,
            accepted_event_step: accepted_event_step.clone(),
            host_input_step_origin: host_input_step_origin.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            voltages,
            internal_voltages,
            currents,
            branch_current_values,
            terminal_pair_currents,
            port_connected,
            parameters,
            param_given,
            variables,
            analysis_initialized,
            numerical_evaluation_valid,
            event_slots,
            accepted_event_variables,
            evaluation_state_inputs,
            analog_effects,
            analog_occurrences,
            analog_files,
            analog_system,
            record_task_effects,
            time,
            temperature,
            thermal_voltage_per_kelvin,
            simulation_parameters,
            state_values,
            state_values_prev,
            state_values_older,
            state_derivatives,
            state_derivatives_prev,
            state_initialized,
            state_candidate_valid,
            state_older_candidate,
            idtmod_origins,
            prelude_slots,
            timestep,
            integration,
            state_integration,
            gear_derivatives,
            lookup_tables,
            delay_buffers,
            transition_filters,
            slew_filters,
            cross_detectors,
            analysis_type,
            analysis_phase,
            evaluation_mode,
            periodic_frame,
            derivative_column,
            charge_ledger,
            small_signal_tape,
            limiter_active,
            analysis_initial_step,
            analysis_final_step,
            laplace_filters,
            multiplicity,
            zi_filters,
            timer_event_bound,
            timer_accepted_time,
            timer_firings,
            event_deferral,
            event_pass,
            event_lane_after,
            event_integrals,
            event_lane_stepped,
            event_newton_retry,
            accepted_event_step,
            host_input_step_origin,
        } = source;
        self.voltages.clone_from(voltages);
        self.internal_voltages.clone_from(internal_voltages);
        self.currents.clone_from(currents);
        self.branch_current_values.clone_from(branch_current_values);
        self.terminal_pair_currents
            .clone_from(terminal_pair_currents);
        self.port_connected.clone_from(port_connected);
        self.parameters.clone_from(parameters);
        self.param_given.clone_from(param_given);
        self.variables.clone_from(variables);
        self.analysis_initialized.clone_from(analysis_initialized);
        self.numerical_evaluation_valid
            .clone_from(numerical_evaluation_valid);
        self.event_slots.clone_from(event_slots);
        self.accepted_event_variables
            .clone_from(accepted_event_variables);
        self.evaluation_state_inputs
            .clone_from(evaluation_state_inputs);
        self.analog_effects.clone_from(analog_effects);
        self.analog_occurrences.clone_from(analog_occurrences);
        self.analog_files.clone_from(analog_files);
        self.analog_system.clone_from(analog_system);
        self.record_task_effects.clone_from(record_task_effects);
        self.time.clone_from(time);
        self.temperature.clone_from(temperature);
        self.thermal_voltage_per_kelvin
            .clone_from(thermal_voltage_per_kelvin);
        self.simulation_parameters.clone_from(simulation_parameters);
        self.state_values.clone_from(state_values);
        self.state_values_prev.clone_from(state_values_prev);
        self.state_values_older.clone_from(state_values_older);
        self.state_derivatives.clone_from(state_derivatives);
        self.state_derivatives_prev
            .clone_from(state_derivatives_prev);
        self.state_initialized.clone_from(state_initialized);
        self.state_candidate_valid.clone_from(state_candidate_valid);
        self.state_older_candidate.clone_from(state_older_candidate);
        // A map gives up its nodes to be assigned, even to an empty one.
        if !(self.idtmod_origins.is_empty() && idtmod_origins.is_empty()) {
            self.idtmod_origins.clone_from(idtmod_origins);
        }
        self.prelude_slots.clone_from(prelude_slots);
        self.timestep.clone_from(timestep);
        self.integration.clone_from(integration);
        self.state_integration.clone_from(state_integration);
        self.gear_derivatives.clone_from(gear_derivatives);
        self.lookup_tables.clone_from(lookup_tables);
        self.delay_buffers.clone_from(delay_buffers);
        self.transition_filters.clone_from(transition_filters);
        self.slew_filters.clone_from(slew_filters);
        self.cross_detectors.clone_from(cross_detectors);
        self.analysis_type.clone_from(analysis_type);
        self.analysis_phase.clone_from(analysis_phase);
        self.evaluation_mode.clone_from(evaluation_mode);
        self.periodic_frame.clone_from(periodic_frame);
        self.derivative_column = *derivative_column;
        self.charge_ledger.clone_from(charge_ledger);
        self.small_signal_tape.clone_from(small_signal_tape);
        self.limiter_active.clone_from(limiter_active);
        self.analysis_initial_step.clone_from(analysis_initial_step);
        self.analysis_final_step.clone_from(analysis_final_step);
        self.laplace_filters.clone_from(laplace_filters);
        self.multiplicity.clone_from(multiplicity);
        self.zi_filters.clone_from(zi_filters);
        self.timer_event_bound.clone_from(timer_event_bound);
        self.timer_accepted_time.clone_from(timer_accepted_time);
        self.timer_firings.copy_from(timer_firings);
        self.event_deferral.clone_from(event_deferral);
        self.event_pass.clone_from(event_pass);
        self.event_lane_after.clone_from(event_lane_after);
        self.event_integrals.clone_from(event_integrals);
        self.event_lane_stepped.clone_from(event_lane_stepped);
        self.event_newton_retry = *event_newton_retry;
        self.accepted_event_step.clone_from(accepted_event_step);
        self.host_input_step_origin
            .clone_from(host_input_step_origin);
    }
}

/// Eligibility is established by the left-limit solve. A deferred event may
/// change a later timer's inputs, but cannot retroactively arm or cancel an
/// occurrence in the interval just solved. The first word keeps common models
/// allocation-free. Only modules with more than 64 sites need extra words.
/// No bits survive into the next solve or belong in an accepted checkpoint.
#[derive(Clone, Debug, Default)]
pub(crate) struct TimerFirings {
    first: u64,
    extra: Box<[u64]>,
    sites: usize,
    /// Immutable module facts and host resolution survive trial resets.
    pub(crate) live_enables: Option<std::sync::Arc<Vec<bool>>>,
    pub(crate) explicit_tolerances: Option<std::sync::Arc<Vec<bool>>>,
    pub(crate) step_floor: f64,
    /// A rejected solve must not report a resolution error. Check this
    /// only when accepting the point that would actually publish the event.
    pub(crate) resolution_error: Option<Box<str>>,
}

impl TimerFirings {
    // VmContext::clone_from runs on repeated trials. Keep the extra words and
    // shared module facts in place when revisiting the same instance.
    fn copy_from(&mut self, other: &Self) {
        self.first = other.first;
        self.sites = other.sites;
        self.step_floor = other.step_floor;
        if self.extra.len() == other.extra.len() {
            self.extra.copy_from_slice(&other.extra);
        } else {
            self.extra = other.extra.clone();
        }
        for (dest, source) in [
            (&mut self.live_enables, &other.live_enables),
            (&mut self.explicit_tolerances, &other.explicit_tolerances),
        ] {
            match (&*dest, source) {
                (Some(a), Some(b)) if std::sync::Arc::ptr_eq(a, b) => {}
                (None, None) => {}
                _ => dest.clone_from(source),
            }
        }
        self.resolution_error.clone_from(&other.resolution_error);
    }

    pub(crate) fn configure(&mut self, sites: usize) {
        self.sites = sites;
        self.extra = vec![0; sites.div_ceil(64).saturating_sub(1)].into_boxed_slice();
    }

    #[inline]
    fn clear(&mut self) {
        self.first = 0;
        self.extra.fill(0);
        self.resolution_error = None;
    }

    #[inline]
    pub(crate) fn gate(
        &mut self,
        deferral: &mut u8,
        site: usize,
        fired: f64,
    ) -> Result<f64, VmError> {
        if *deferral == 0 {
            return Ok(fired);
        }
        if site >= self.sites {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "timer slot {site} is outside the module's {} timer sites",
                self.sites
            )));
        }
        let word = site / 64;
        let mask = 1_u64 << (site % 64);
        let fired = if *deferral & EVENT_SAMPLE != 0 {
            let bits = if word == 0 {
                self.first
            } else {
                self.extra[word - 1]
            };
            f64::from(bits & mask != 0)
        } else {
            if fired != 0.0 && *deferral & EVENT_DEFER != 0 {
                if word == 0 {
                    self.first |= mask;
                } else {
                    self.extra[word - 1] |= mask;
                }
            }
            fired
        };
        Ok(gate_analog_event(deferral, fired))
    }
}

/// [`VmContext::gate_analog_event`] on a deferral byte the native helpers reach
/// through their evaluation context.
#[inline]
pub(crate) fn gate_analog_event(deferral: &mut u8, fired: f64) -> f64 {
    if fired != 0.0 && *deferral & EVENT_DEFER != 0 {
        *deferral |= EVENT_DEFERRED;
        0.0
    } else {
        fired
    }
}

/// [`VmContext::event_deferral`]: events this evaluation finds are deferred.
pub(crate) const EVENT_DEFER: u8 = 1;
/// [`VmContext::event_deferral`]: this evaluation deferred an event.
pub(crate) const EVENT_DEFERRED: u8 = 2;
/// A zero-duration pass through a transient event. Procedural writes and
/// feedthrough take effect, but no operator can integrate that new input
/// backwards over the interval that just landed.
pub(crate) const EVENT_SAMPLE: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EventPass {
    Ordinary,
    /// Before region promotion only explicit digital events may run.
    ActivePreview,
    Explicit,
    Deferred,
    Continuation,
    /// The digital rounds have run. Deliver independent analog detectors
    /// against the settled bank, appending to the same candidate journals.
    Settled,
}

/// Accepted, trajectory-affecting VM state. Solver proposals, integration
/// coefficients, terminal values, and other recomputable caches are excluded.
#[derive(Debug, Clone, PartialEq)]
pub struct VmAcceptedCheckpoint {
    pub time: f64,
    pub variables: Vec<f64>,
    pub state_values_prev: Vec<f64>,
    pub state_values_older: Vec<f64>,
    pub state_derivatives_prev: Vec<f64>,
    pub state_initialized: Vec<bool>,
    pub idtmod_origins: Vec<(usize, IdtModOriginCheckpoint)>,
    pub delay_buffers: Vec<DelayCheckpoint>,
    pub transition_filters: Vec<TransitionCheckpoint>,
    pub slew_filters: Vec<SlewCheckpoint>,
    pub cross_detectors: Vec<CrossCheckpoint>,
    pub laplace_filters: Vec<LaplaceCheckpoint>,
    pub zi_filters: Vec<ZiCheckpoint>,
    pub timer_event_bound: Option<f64>,
    /// The accepted point whose analog events stepped the event-state lane,
    /// while the interval leaving it is solved ([`VmContext::accepted_event_step`]).
    pub accepted_event_step: Option<f64>,
    /// The value-returning system functions' accepted seeds
    /// ([`rspice_veriloga_runtime::AnalogSystemState::checkpoint_words`]);
    /// empty for a model that calls none.
    pub analog_system: Vec<u64>,
    /// The instance's accepted open files, as its host's table saves them;
    /// `None` when the host gave it no table.
    pub analog_files: Option<String>,
}

impl Default for VmContext {
    fn default() -> Self {
        Self {
            voltages: Vec::new(),
            internal_voltages: Vec::new(),
            currents: Vec::new(),
            branch_current_values: Vec::new(),
            terminal_pair_currents: Vec::new(),
            port_connected: Shared::default(),
            parameters: Shared::default(),
            param_given: Shared::default(),
            variables: Default::default(),
            analysis_initialized: false,
            numerical_evaluation_valid: false,
            event_slots: Shared::default(),
            accepted_event_variables: Vec::new(),
            evaluation_state_inputs: Vec::new(),
            analog_effects: None,
            analog_files: None,
            analog_system: None,
            analog_occurrences: None,
            record_task_effects: false,
            time: 0.0,
            simulation_parameters: Default::default(),
            temperature: 300.15, // 27C default
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            state_values: Vec::new(),
            state_values_prev: Vec::new(),
            state_values_older: Vec::new(),
            state_derivatives: Vec::new(),
            state_derivatives_prev: Vec::new(),
            state_initialized: Vec::new(),
            state_candidate_valid: Vec::new(),
            state_older_candidate: Vec::new(),
            idtmod_origins: BTreeMap::new(),
            prelude_slots: Vec::new(),
            timestep: 0.0,
            integration: IntegrationCoefficients::inactive(),
            state_integration: None,
            gear_derivatives: GearDerivatives::default(),
            lookup_tables: Shared::default(),
            delay_buffers: Vec::new(),
            transition_filters: Vec::new(),
            slew_filters: Vec::new(),
            cross_detectors: Vec::new(),
            analysis_type: 0, // DC by default
            analysis_phase: AnalogAnalysisPhase::Point,
            evaluation_mode: VerilogAEvaluationMode::NewtonLimited,
            periodic_frame: None,
            derivative_column: Default::default(),
            charge_ledger: Default::default(),
            small_signal_tape: None,
            limiter_active: 0,
            analysis_initial_step: false,
            analysis_final_step: false,
            laplace_filters: Vec::new(),
            multiplicity: 1.0,
            zi_filters: Vec::new(),
            timer_event_bound: f64::INFINITY,
            timer_accepted_time: 0.0,
            timer_firings: TimerFirings::default(),
            event_deferral: 0,
            event_pass: EventPass::Ordinary,
            event_lane_after: Vec::new(),
            event_integrals: Vec::new(),
            event_lane_stepped: false,
            event_newton_retry: None,
            accepted_event_step: None,
            host_input_step_origin: None,
        }
    }
}

impl VmContext {
    #[inline]
    pub fn analysis_query_mask(&self) -> u32 {
        rspice_veriloga_runtime::analysis_query_mask(
            self.analysis_type,
            self.analysis_phase,
            self.analysis_initial_step && self.evaluation_mode.dynamic_operators_enabled(),
            self.analysis_final_step && self.evaluation_mode.dynamic_operators_enabled(),
        )
    }

    #[cfg(any(
        feature = "frame-oracle",
        not(feature = "native"),
        all(feature = "wasm-jit", test)
    ))]
    pub(crate) fn record_analog_occurrence(
        &mut self,
        slot: usize,
        value: f64,
        source: Option<crate::analog_occurrences::AnalogOccurrenceSource>,
    ) -> Result<(), VmError> {
        if self.record_task_effects
            && let Some(journal) = &mut self.analog_occurrences
        {
            journal.record(slot, value, source)?;
        }
        Ok(())
    }

    #[cfg(feature = "native")]
    pub(crate) fn analog_occurrences_ptr(
        &mut self,
    ) -> *mut crate::analog_occurrences::AnalogOccurrenceJournal {
        if self.record_task_effects {
            self.analog_occurrences
                .as_deref_mut()
                .map_or(std::ptr::null_mut(), |journal| journal)
        } else {
            std::ptr::null_mut()
        }
    }

    /// Give the instance the deck names `name` the state its value-returning
    /// system-function calls keep, when the model makes any.
    pub(crate) fn configure_system_calls<S>(
        &mut self,
        calls: &[crate::analog_tasks::AnalogSystemCall<S>],
        name: &str,
    ) {
        self.analog_system = (!calls.is_empty()).then(|| {
            Box::new(rspice_veriloga_runtime::AnalogSystemState::new(
                calls.iter().map(|call| call.site.clone()).collect(),
                name,
                crate::semantic::format_string,
            ))
        });
    }

    /// Call the value-returning system function at `site`.
    pub(crate) fn call_system_function(
        &mut self,
        site: u32,
        operands: &[f64],
    ) -> Result<f64, String> {
        match self.analog_system.as_deref_mut() {
            Some(system) => system.call(self.analog_files.as_mut(), site, operands),
            None => Err(format!("the model has no system-function site {site}")),
        }
    }

    /// The text a string variable holding `index` names, when the run read or
    /// built it.
    pub(crate) fn run_time_string(&self, index: f64) -> Option<String> {
        self.analog_system
            .as_deref()?
            .string(index)
            .map(|text| text.to_string())
    }

    /// Output `index` of the latest system-function call at `site`.
    pub(crate) fn system_function_output(&self, site: u32, index: u32, fallback: f64) -> f64 {
        self.analog_system.as_deref().map_or(fallback, |system| {
            system.output(site, index as usize, fallback)
        })
    }

    /// The instance's open files, when the host installed them.
    pub(crate) fn analog_files_mut(
        &mut self,
    ) -> Option<&mut dyn rspice_veriloga_runtime::AnalogFileTable> {
        match &mut self.analog_files {
            Some(files) => Some(files.as_mut()),
            None => None,
        }
    }

    pub(crate) fn analog_effect_journal(
        &mut self,
    ) -> &mut rspice_veriloga_runtime::AnalogEffectJournal {
        self.analog_effects.get_or_insert_with(Default::default)
    }

    pub(crate) fn invalidate_task_candidate(&mut self) {
        if self.record_task_effects
            && let Some(journal) = &mut self.analog_occurrences
        {
            journal.invalidate();
        }
        if self.record_task_effects {
            self.analog_effect_journal()
                .invalidate_candidate(rspice_veriloga_runtime::AnalogEffectError::EvaluationFailed);
        }
    }

    /// Withdraw one rejected evaluation independently of solver-input changes.
    /// Keep accepted histories and the solver's limiter iteration history. The
    /// device restores its captured variables and reporting scalars separately.
    pub(crate) fn discard_trial_candidate(&mut self) {
        self.numerical_evaluation_valid = false;
        self.event_deferral = 0;
        self.timer_firings.clear();
        self.event_lane_after.clear();
        self.event_integrals.clear();
        self.event_lane_stepped = false;
        self.event_newton_retry = None;
        if let Some(journal) = &mut self.analog_occurrences {
            journal.clear();
        }
        if let Some(journal) = &mut self.analog_effects {
            journal.discard_candidate();
        }
        if let Some(files) = &mut self.analog_files {
            files.begin_evaluation();
        }
        if let Some(system) = &mut self.analog_system {
            system.discard();
        }
        for origin in self.idtmod_origins.values_mut() {
            origin.candidate = None;
        }
        for index in 0..self.state_candidate_valid.len() {
            let status = &mut self.state_candidate_valid[index];
            if *status <= INTEGRATION_CANDIDATE_IDLE {
                if *status == INTEGRATION_CANDIDATE_VALID {
                    *status = INTEGRATION_CANDIDATE_IDLE;
                }
                self.state_values[index] = self.state_values_prev[index];
                self.state_derivatives[index] = self.state_derivatives_prev[index];
                self.state_older_candidate[index] = 0.0;
            }
        }
        for buffer in &mut self.delay_buffers {
            buffer.begin_evaluation();
        }
        for filter in &mut self.transition_filters {
            filter.begin_evaluation();
        }
        for filter in &mut self.slew_filters {
            filter.begin_evaluation();
        }
        for detector in &mut self.cross_detectors {
            detector.begin_evaluation();
        }
        for filter in &mut self.laplace_filters {
            filter.begin_evaluation();
        }
        for filter in &mut self.zi_filters {
            filter.begin_evaluation();
        }
    }

    #[cfg(feature = "native")]
    pub(crate) fn analog_effects_ptr(
        &mut self,
    ) -> *mut Option<Box<rspice_veriloga_runtime::AnalogEffectJournal>> {
        if self.record_task_effects {
            &mut self.analog_effects
        } else {
            std::ptr::null_mut()
        }
    }

    /// Capture one analog task without producing an externally visible effect.
    /// Only circuit-wide acceptance publishes calls for host delivery.
    #[cfg(test)]
    pub fn record_analog_task(
        &mut self,
        kind: rspice_veriloga_runtime::AnalogTaskKind,
        site: u32,
        arguments: Box<[rspice_veriloga_runtime::AnalogTaskArgument]>,
    ) -> Result<(), VmError> {
        let invocation = rspice_veriloga_runtime::AnalogTaskInvocation {
            kind,
            site,
            time: self.time,
            arguments,
        };
        self.analog_effects
            .get_or_insert_with(Default::default)
            .record(invocation)
            .map_err(|error| VmError::AnalogTask(error.to_string()))
    }

    /// Inspect a completed candidate without accepting or consuming its calls.
    pub fn candidate_analog_tasks(
        &self,
    ) -> Result<&[rspice_veriloga_runtime::AnalogTaskInvocation], VmError> {
        match &self.analog_effects {
            Some(journal) => journal
                .candidate()
                .map_err(|error| VmError::AnalogTask(error.to_string())),
            None => Ok(&[]),
        }
    }

    /// Keep the `$debug` and `$fdebug` calls `rejected`'s evaluations made,
    /// after a rollback restored this older image of the same instance.
    pub(crate) fn keep_debug_analog_tasks_of(&mut self, rejected: &mut Self) {
        if let Some(journal) = rejected.analog_effects.as_deref_mut() {
            self.analog_effects
                .get_or_insert_with(Default::default)
                .keep_debug_of(journal);
        }
    }

    /// Whether a host has accepted calls waiting for delivery.
    pub fn has_accepted_analog_tasks(&self) -> bool {
        self.analog_effects
            .as_ref()
            .is_some_and(|journal| !journal.accepted().is_empty())
    }

    /// Accepted calls in execution order. Delivery consumes the calls so a
    /// checkpoint/resume cannot replay output already handled by the host.
    pub fn drain_accepted_analog_tasks(
        &mut self,
    ) -> impl Iterator<Item = rspice_veriloga_runtime::AnalogTaskInvocation> + '_ {
        self.analog_effects
            .iter_mut()
            .flat_map(|journal| journal.drain_accepted())
    }

    pub(crate) fn accepted_event_variables(&self) -> &[f64] {
        &self.accepted_event_variables
    }

    #[cfg(any(
        feature = "native",
        all(feature = "wasm-jit", target_arch = "wasm32"),
        test
    ))]
    pub(crate) fn evaluation_state_inputs(&self) -> &[f64] {
        &self.evaluation_state_inputs
    }

    /// Create a new VM context with specified terminal count.
    pub fn new(num_terminals: usize) -> Self {
        Self {
            voltages: vec![0.0; num_terminals],
            internal_voltages: Vec::new(),
            currents: Vec::new(),
            branch_current_values: Vec::new(),
            terminal_pair_currents: vec![
                f64::NAN;
                terminal_pair_current_storage_len(num_terminals)
            ],
            port_connected: vec![1; num_terminals].into(),
            parameters: Shared::default(),
            param_given: Shared::default(),
            variables: Default::default(),
            analysis_initialized: false,
            numerical_evaluation_valid: false,
            event_slots: Shared::default(),
            accepted_event_variables: Vec::new(),
            evaluation_state_inputs: Vec::new(),
            analog_effects: None,
            analog_files: None,
            analog_system: None,
            analog_occurrences: None,
            record_task_effects: false,
            time: 0.0,
            simulation_parameters: Default::default(),
            temperature: 300.15,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            state_values: Vec::new(),
            state_values_prev: Vec::new(),
            state_values_older: Vec::new(),
            state_derivatives: Vec::new(),
            state_derivatives_prev: Vec::new(),
            state_initialized: Vec::new(),
            state_candidate_valid: Vec::new(),
            state_older_candidate: Vec::new(),
            idtmod_origins: BTreeMap::new(),
            prelude_slots: Vec::new(),
            timestep: 0.0,
            integration: IntegrationCoefficients::inactive(),
            state_integration: None,
            gear_derivatives: GearDerivatives::default(),
            lookup_tables: Shared::default(),
            delay_buffers: Vec::new(),
            transition_filters: Vec::new(),
            slew_filters: Vec::new(),
            cross_detectors: Vec::new(),
            analysis_type: 0,
            analysis_phase: AnalogAnalysisPhase::Point,
            evaluation_mode: VerilogAEvaluationMode::NewtonLimited,
            periodic_frame: None,
            derivative_column: Default::default(),
            charge_ledger: Default::default(),
            small_signal_tape: None,
            limiter_active: 0,
            analysis_initial_step: false,
            analysis_final_step: false,
            laplace_filters: Vec::new(),
            multiplicity: 1.0,
            zi_filters: Vec::new(),
            timer_event_bound: f64::INFINITY,
            timer_accepted_time: 0.0,
            timer_firings: TimerFirings::default(),
            event_deferral: 0,
            event_pass: EventPass::Ordinary,
            event_lane_after: Vec::new(),
            event_integrals: Vec::new(),
            event_lane_stepped: false,
            event_newton_retry: None,
            accepted_event_step: None,
            host_input_step_origin: None,
        }
    }

    /// Create with internal nodes.
    pub fn with_internal_nodes(num_terminals: usize, num_internal: usize) -> Self {
        Self {
            internal_voltages: vec![0.0; num_internal],
            ..Self::new(num_terminals)
        }
    }

    /// Create with state variables for transient analysis.
    #[cfg(test)]
    pub fn with_states(num_terminals: usize, num_states: usize) -> Self {
        Self {
            state_values: vec![0.0; num_states],
            state_values_prev: vec![0.0; num_states],
            state_values_older: vec![0.0; num_states],
            state_derivatives: vec![0.0; num_states],
            state_derivatives_prev: vec![0.0; num_states],
            state_initialized: vec![false; num_states],
            state_candidate_valid: vec![0; num_states],
            state_older_candidate: vec![0.0; num_states],
            ..Self::new(num_terminals)
        }
    }

    /// Configure the procedural-variable slots whose values are committed
    /// transactionally with analog operator state.
    pub(crate) fn configure_event_state_variables(
        &mut self,
        indices: &[usize],
    ) -> Result<(), VmError> {
        let mut previous = None;
        for (position, &index) in indices.iter().enumerate() {
            if index >= self.variables.len() {
                return Err(VmError::InvalidRuntimeConfiguration(format!(
                    "event-state variable index {index} at position {position} exceeds variable storage length {}",
                    self.variables.len()
                )));
            }
            if previous.is_some_and(|prior| prior >= index) {
                return Err(VmError::InvalidRuntimeConfiguration(
                    "event-state variable indices must be sorted and unique".into(),
                ));
            }
            previous = Some(index);
        }

        self.event_slots = EventSlots {
            state: indices.to_vec(),
            ..EventSlots::default()
        }
        .into();
        self.accepted_event_variables.clear();
        self.accepted_event_variables
            .extend(indices.iter().map(|&index| self.variables[index]));
        self.evaluation_state_inputs
            .clone_from(&self.accepted_event_variables);
        Ok(())
    }

    /// Declare which variables an evaluation writes: the slots of `compiled`,
    /// and those with accepted state of their own, which
    /// [`Self::begin_stateful_evaluation_with_tasks`] resets.
    #[cfg(feature = "native")]
    pub(crate) fn declare_evaluated_variables(&mut self, compiled: impl Iterator<Item = usize>) {
        let evaluated = compiled
            .chain(self.event_slots.state.iter().copied())
            .chain(self.event_slots.input_derivatives.iter().copied())
            .chain(self.event_slots.state_derivatives.iter().copied())
            .collect();
        self.variables.set_evaluated_slots(evaluated);
    }

    pub(crate) fn configure_digital_events(
        &mut self,
        indices: impl Iterator<Item = usize>,
        names: &[smol_str::SmolStr],
    ) -> Result<(), VmError> {
        for index in indices {
            let slot = self.event_slots.state.binary_search(&index).map_err(|_| {
                VmError::InvalidRuntimeConfiguration(format!(
                    "digital event flag {index} has no accepted state slot"
                ))
            })?;
            self.event_slots.digital.push(slot);
        }
        if !self.event_slots.digital.is_empty() {
            self.event_slots.continuation = self
                .event_slots
                .state
                .iter()
                .enumerate()
                .filter_map(|(slot, &index)| {
                    names
                        .get(index)?
                        .ends_with(crate::semantic::EVENT_CONTINUATION)
                        .then_some(slot)
                })
                .collect();
        }
        Ok(())
    }

    pub(crate) fn configure_evaluation_inputs(
        &mut self,
        variables: &[usize],
        indices: &[usize],
        event_derivatives: &[usize],
    ) -> Result<(), VmError> {
        if variables.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(VmError::InvalidRuntimeConfiguration(
                "evaluation-input variables must be sorted and unique".into(),
            ));
        }
        let slots = variables
            .iter()
            .map(|index| {
                self.event_slots.state.binary_search(index).map_err(|_| {
                    VmError::InvalidRuntimeConfiguration(format!(
                        "evaluation-input variable {index} has no accepted state slot"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if indices.windows(2).any(|pair| pair[0] >= pair[1])
            || event_derivatives.windows(2).any(|pair| pair[0] >= pair[1])
            || event_derivatives
                .iter()
                .any(|index| indices.binary_search(index).is_ok())
            || indices.iter().chain(event_derivatives).any(|&index| {
                index >= self.variables.len()
                    || self.event_slots.state.binary_search(&index).is_ok()
            })
        {
            return Err(VmError::InvalidRuntimeConfiguration(
                "evaluation-input derivative slots must be sorted, unique, in bounds and separate from retained values".into(),
            ));
        }
        self.event_slots.inputs = slots;
        self.event_slots.input_derivatives = indices.to_vec();
        self.event_slots.state_derivatives = event_derivatives.to_vec();
        Ok(())
    }

    pub(crate) fn configure_integral_origins(&mut self, names: &[smol_str::SmolStr]) {
        let slots = &mut *self.event_slots;
        slots.integral_origins = slots
            .inputs
            .iter()
            .copied()
            .filter(|&slot| {
                names
                    .get(slots.state[slot])
                    .is_some_and(|name| crate::semantic::is_integral_origin(name))
            })
            .collect();
    }

    /// Start pre-simulation execution from accepted procedural state, discarding
    /// any Newton candidates left by the previous instance configuration.
    pub(crate) fn begin_initialization(&mut self) {
        self.begin_stateful_evaluation_with_tasks(true);
        self.time = 0.0;
        if let Some(journal) = &mut self.analog_effects {
            journal.begin_evaluation();
        }
        if let Some(files) = &mut self.analog_files {
            files.begin_evaluation();
        }
    }

    /// Publish pre-simulation variable values without advancing analog histories.
    pub(crate) fn commit_initialization(&mut self) -> Result<(), VmError> {
        self.validate_event_state_candidate()?;
        if let Some(journal) = &mut self.analog_effects {
            journal.complete_evaluation();
            journal
                .validate_candidate()
                .map_err(|error| VmError::AnalogTask(error.to_string()))?;
            journal.apply_validated_acceptance();
        }
        if let Some(files) = &mut self.analog_files {
            files.accept();
        }
        if let Some(system) = &mut self.analog_system {
            system.accept();
        }
        for (&index, accepted) in self
            .event_slots
            .state
            .iter()
            .zip(&mut self.accepted_event_variables)
        {
            *accepted = self.variables[index];
        }
        self.evaluation_state_inputs
            .clone_from(&self.accepted_event_variables);
        self.analysis_initialized = true;
        self.numerical_evaluation_valid = false;
        Ok(())
    }

    fn validate_event_state_layout(&self) -> Result<(), VmError> {
        // Accepted-state, commit and checkpoint validation. None of it runs at
        // a Newton trial: by the time it is asked, the point has already been
        // accepted, so there is no iterate left to reject and a retry would
        // spend the whole convergence ladder to report the same message.
        let invalid = |message: String| VmError::InvalidRuntimeOperation(message);
        if self.event_slots.state.len() != self.accepted_event_variables.len()
            || self.event_slots.state.len() != self.evaluation_state_inputs.len()
        {
            return Err(invalid(
                "accepted event-variable storage shape is inconsistent".into(),
            ));
        }
        if self
            .event_slots
            .inputs
            .iter()
            .any(|&slot| slot >= self.event_slots.state.len())
        {
            return Err(invalid(
                "evaluation-input source storage is inconsistent".into(),
            ));
        }
        if self
            .event_slots
            .input_derivatives
            .iter()
            .chain(&self.event_slots.state_derivatives)
            .any(|&index| {
                index >= self.variables.len()
                    || self.event_slots.state.binary_search(&index).is_ok()
            })
        {
            return Err(invalid(
                "evaluation-input derivative storage is inconsistent".into(),
            ));
        }
        let mut previous = None;
        for (position, &index) in self.event_slots.state.iter().enumerate() {
            if index >= self.variables.len() {
                return Err(invalid(format!(
                    "event-state variable index {index} at position {position} exceeds variable storage length {}",
                    self.variables.len()
                )));
            }
            if previous.is_some_and(|prior| prior >= index) {
                return Err(invalid(
                    "event-state variable indices are not sorted and unique".into(),
                ));
            }
            previous = Some(index);
        }
        Ok(())
    }

    fn validate_event_state_candidate(&self) -> Result<(), VmError> {
        if let Some(journal) = &self.analog_occurrences {
            journal.records()?;
        }

        self.validate_event_state_layout()?;
        for (&index, &accepted) in self
            .event_slots
            .state
            .iter()
            .zip(&self.accepted_event_variables)
        {
            if accepted.is_nan() || self.variables[index].is_nan() {
                return Err(VmError::InvalidRuntimeOperation(format!(
                    "event-state variable {index} contains an invalid numeric value"
                )));
            }
        }
        Ok(())
    }

    /// Advance state for a new timestep (copy current to prev).
    pub fn advance_state(&mut self) -> Result<(), VmError> {
        self.validate_advance_state()?;
        self.apply_validated_advance_state();
        Ok(())
    }

    /// Validate every fallible accepted-state action without mutating the VM.
    pub(crate) fn validate_advance_state(&self) -> Result<(), VmError> {
        self.validate_acceptance(false)
    }

    pub(crate) fn validate_acceptance(&self, planned_delays: bool) -> Result<(), VmError> {
        if let Some(error) = &self.timer_firings.resolution_error {
            return Err(VmError::InvalidRuntimeOperation(error.to_string()));
        }
        if let Some(journal) = &self.analog_effects {
            journal
                .validate_candidate()
                .map_err(|error| VmError::AnalogTask(error.to_string()))?;
        }
        if !self.event_lane_after.is_empty()
            && self.event_lane_after.len() != self.event_slots.state.len()
        {
            return Err(VmError::InvalidRuntimeOperation(format!(
                "the deferred events left {} event-state values for {} slots",
                self.event_lane_after.len(),
                self.event_slots.state.len()
            )));
        }
        // Validate every sampled-filter commit before mutating any accepted
        // state. The second pass is deliberately infallible, preserving the
        // all-or-nothing contract without cloning filter histories (and
        // allocating) on every accepted timestep.
        // Accepted-state, commit and checkpoint validation. None of it runs at
        // a Newton trial: by the time it is asked, the point has already been
        // accepted, so there is no iterate left to reject and a retry would
        // spend the whole convergence ladder to report the same message.
        let invalid = |message: String| VmError::InvalidRuntimeOperation(message);
        let time = self.time;
        if !time.is_finite() || time < 0.0 {
            return Err(invalid(format!(
                "cannot commit invalid simulation time {time}"
            )));
        }
        self.validate_event_state_candidate()?;
        let state_count = self.state_values.len();
        if self.state_values_prev.len() != state_count
            || self.state_values_older.len() != state_count
            || self.state_derivatives.len() != state_count
            || self.state_derivatives_prev.len() != state_count
            || self.state_initialized.len() != state_count
            || self.state_candidate_valid.len() != state_count
            || self.state_older_candidate.len() != state_count
        {
            return Err(invalid(
                "candidate integration-state storage shape is inconsistent".into(),
            ));
        }
        if self
            .state_candidate_valid
            .contains(&INTEGRATION_CANDIDATE_FAILED)
        {
            return Err(invalid(
                "cannot accept a failed integration candidate".into(),
            ));
        }
        if self
            .state_candidate_valid
            .iter()
            .any(|status| *status > LIMITER_HISTORY_IDLE)
        {
            return Err(invalid(
                "candidate integration-state validity storage is malformed".into(),
            ));
        }
        if self
            .state_values_prev
            .iter()
            .chain(&self.state_values_older)
            .chain(&self.state_derivatives_prev)
            .any(|value| !value.is_finite())
        {
            return Err(invalid(
                "accepted integration history contains a non-finite value".into(),
            ));
        }
        for (&slot, origin) in &self.idtmod_origins {
            if slot >= state_count
                || (self.state_candidate_valid[slot] == INTEGRATION_CANDIDATE_VALID)
                    != origin.candidate.is_some()
            {
                return Err(invalid(format!(
                    "idtmod state {slot} candidate origin is inconsistent"
                )));
            }
        }
        for change in &self.event_integrals {
            if self.state_candidate_valid.get(change.slot) != Some(&INTEGRATION_CANDIDATE_VALID)
                || !change.value.is_finite()
                || !change.older.is_finite()
                || !change.rate.is_finite()
            {
                return Err(invalid(format!(
                    "invalid outgoing integral state {}",
                    change.slot
                )));
            }
        }
        for index in 0..state_count {
            if self.state_candidate_valid[index] >= LIMITER_HISTORY_UNINITIALIZED
                && !self.state_values[index].is_finite()
            {
                return Err(invalid(format!(
                    "limiter state {index} contains a non-finite value"
                )));
            }
            if self.state_candidate_valid[index] == INTEGRATION_CANDIDATE_VALID
                && (!self.state_values[index].is_finite()
                    || !self.state_derivatives[index].is_finite()
                    || !self.state_older_candidate[index].is_finite())
            {
                return Err(invalid(format!(
                    "candidate integration state {index} contains a non-finite value"
                )));
            }
        }
        if self.timer_event_bound != f64::INFINITY
            && (!self.timer_event_bound.is_finite() || self.timer_event_bound <= time)
        {
            return Err(invalid(format!(
                "timer candidate bound {} is not strictly after accepted time {time}",
                self.timer_event_bound
            )));
        }
        // Preserve the existing Zi error precedence for callers while still
        // completing every validation before any accepted state is mutated.
        for (filter_id, filter) in self.zi_filters.iter().enumerate() {
            filter.validate_commit(time).map_err(|error| {
                VmError::InvalidRuntimeOperation(format!(
                    "zi filter {filter_id} commit failed: {error}"
                ))
            })?;
        }
        for (index, buffer) in self.delay_buffers.iter().enumerate() {
            if planned_delays && self.analysis_type == 2 && buffer.unresolved_bounded_clock() {
                return Err(invalid(format!(
                    "absdelay site {index} cannot certify the moving delay trajectory. Use an instance constant or affine time or inline PWL control."
                )));
            }
            buffer
                .validate_commit(time)
                .map_err(|error| invalid(format!("delay {index} commit failed: {error}")))?;
        }
        for (index, filter) in self.transition_filters.iter().enumerate() {
            filter
                .validate_commit(time)
                .map_err(|error| invalid(format!("transition {index} commit failed: {error}")))?;
        }
        for (index, filter) in self.slew_filters.iter().enumerate() {
            filter
                .validate_commit(time)
                .map_err(|error| invalid(format!("slew {index} commit failed: {error}")))?;
        }
        for (index, detector) in self.cross_detectors.iter().enumerate() {
            detector
                .validate_commit(time)
                .map_err(|error| invalid(format!("cross {index} commit failed: {error}")))?;
        }
        for (index, filter) in self.laplace_filters.iter().enumerate() {
            filter.validate_commit().map_err(|error| {
                invalid(format!("Laplace filter {index} commit failed: {error}"))
            })?;
        }
        Ok(())
    }

    /// Apply an accepted-state action after the circuit has validated every
    /// runtime-compiled instance. This phase is deliberately infallible.
    pub(crate) fn apply_validated_advance_state(&mut self) {
        if let Some(journal) = &mut self.analog_effects {
            journal.apply_validated_acceptance();
        }
        if let Some(files) = &mut self.analog_files {
            files.accept();
        }
        if let Some(system) = &mut self.analog_system {
            system.accept();
        }
        let time = self.time;
        // A point whose deferred events ran commits the lane they left; the
        // left-limit evaluation's own lane is what the step leaves behind.
        let events_ran = !self.event_lane_after.is_empty();
        let mut lane_stepped = false;
        for (position, (&index, accepted)) in self
            .event_slots
            .state
            .iter()
            .zip(&mut self.accepted_event_variables)
            .enumerate()
        {
            let value = if events_ran {
                let after = self.event_lane_after[position];
                let counter = self
                    .analog_occurrences
                    .as_ref()
                    .is_some_and(|journal| journal.counts_in(index));
                lane_stepped |= !counter && after.to_bits() != self.variables[index].to_bits();
                self.variables.write_evaluated(index, after);
                after
            } else {
                self.variables[index]
            };
            *accepted = value;
        }
        self.event_lane_after.clear();
        self.event_lane_stepped = false;
        self.event_newton_retry = None;
        let arrival = self.delay_step_arrives();
        self.accepted_event_step = (lane_stepped || arrival).then_some(time);
        self.timer_accepted_time = time;
        self.timer_firings.clear();
        self.apply_event_integrals();
        for index in 0..self.state_candidate_valid.len() {
            match self.state_candidate_valid[index] {
                INTEGRATION_CANDIDATE_NONE => continue,
                LIMITER_HISTORY_UNINITIALIZED | LIMITER_HISTORY_VALID | LIMITER_HISTORY_IDLE => {
                    self.state_values_prev[index] = self.state_values[index];
                    continue;
                }
                INTEGRATION_CANDIDATE_IDLE => {
                    self.state_values[index] = self.state_values_prev[index];
                    self.state_derivatives[index] = self.state_derivatives_prev[index];
                    self.state_older_candidate[index] = 0.0;
                    continue;
                }
                INTEGRATION_CANDIDATE_VALID => {}
                _ => unreachable!("validated integration candidate status"),
            }
            if let Some(origin) = self.idtmod_origins.get_mut(&index) {
                origin.accepted = origin
                    .candidate
                    .take()
                    .expect("validated idtmod candidate origin");
            }
            self.state_values_older[index] = self.state_older_candidate[index];
            self.state_values_prev[index] = self.state_values[index];
            self.state_derivatives_prev[index] = self.state_derivatives[index];
            self.state_initialized[index] = true;
            self.state_candidate_valid[index] = INTEGRATION_CANDIDATE_IDLE;
            self.state_older_candidate[index] = 0.0;
        }
        for buffer in &mut self.delay_buffers {
            buffer
                .commit()
                .expect("delay candidate was validated before the VM accepted-state transaction");
        }
        for filter in &mut self.transition_filters {
            filter.commit();
        }
        for filter in &mut self.slew_filters {
            filter.commit();
        }
        for detector in &mut self.cross_detectors {
            detector.commit();
        }
        for filter in &mut self.laplace_filters {
            filter.commit();
        }
        for filter in &mut self.zi_filters {
            filter.apply_validated_commit(time);
        }
    }

    pub(crate) fn accepted_checkpoint(&self) -> Result<VmAcceptedCheckpoint, VmError> {
        if self
            .analog_effects
            .as_ref()
            .is_some_and(|journal| journal.has_candidate())
        {
            return Err(VmError::AnalogTask(
                "analog task invocations belong to an in-flight candidate".into(),
            ));
        }
        if self
            .analog_effects
            .as_ref()
            .is_some_and(|journal| !journal.accepted().is_empty())
        {
            return Err(VmError::AnalogTask(
                "deliver accepted analog tasks before capturing a checkpoint".into(),
            ));
        }
        // Accepted-state, commit and checkpoint validation. None of it runs at
        // a Newton trial: by the time it is asked, the point has already been
        // accepted, so there is no iterate left to reject and a retry would
        // spend the whole convergence ladder to report the same message.
        let invalid = |message: String| VmError::InvalidRuntimeOperation(message);
        self.validate_event_state_layout()?;
        if self.state_candidate_valid.len() != self.state_values.len()
            || self.state_older_candidate.len() != self.state_values.len()
            || self.state_values_prev.len() != self.state_values.len()
        {
            return Err(invalid(
                "integration candidate-valid storage shape is inconsistent".into(),
            ));
        }
        if self
            .state_candidate_valid
            .contains(&INTEGRATION_CANDIDATE_FAILED)
        {
            return Err(invalid(
                "cannot accept a failed integration candidate".into(),
            ));
        }
        if self
            .state_candidate_valid
            .iter()
            .any(|status| *status > LIMITER_HISTORY_IDLE)
        {
            return Err(invalid(
                "integration candidate-valid storage is malformed".into(),
            ));
        }
        if self
            .state_candidate_valid
            .contains(&INTEGRATION_CANDIDATE_VALID)
        {
            return Err(invalid(
                "integration state has an in-flight Newton candidate".into(),
            ));
        }
        if self
            .state_older_candidate
            .iter()
            .zip(&self.state_candidate_valid)
            .any(|(value, status)| *status <= INTEGRATION_CANDIDATE_IDLE && *value != 0.0)
        {
            return Err(invalid(
                "integration state has an unapplied older-history candidate".into(),
            ));
        }
        for (index, state) in self.delay_buffers.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("delay {index}: {error}")))?;
        }
        for (index, state) in self.transition_filters.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("transition {index}: {error}")))?;
        }
        for (index, state) in self.slew_filters.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("slew {index}: {error}")))?;
        }
        for (index, state) in self.cross_detectors.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("cross {index}: {error}")))?;
        }
        for (index, state) in self.laplace_filters.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("Laplace filter {index}: {error}")))?;
        }
        for (index, state) in self.zi_filters.iter().enumerate() {
            state
                .validate_checkpoint_ready()
                .map_err(|error| invalid(format!("Zi filter {index}: {error}")))?;
        }
        // The overlay below preserves accepted event variables during a
        // readback. Pairing them with a trial's clock or timer bound would
        // resume past an event whose writes were never committed.
        if self.analysis_type == 2
            && self.periodic_frame.is_none()
            && self.time != self.timer_accepted_time
            && (!self.event_lane_after.is_empty()
                || self.timer_event_bound.is_finite()
                || self
                    .event_slots
                    .state
                    .iter()
                    .zip(&self.accepted_event_variables)
                    .any(|(&slot, &accepted)| self.variables[slot].to_bits() != accepted.to_bits()))
        {
            return Err(invalid(format!(
                "cannot checkpoint unaccepted transient time {} with event state from {}",
                self.time, self.timer_accepted_time
            )));
        }
        let mut variables = self.variables.to_vec();
        for (&index, &accepted) in self
            .event_slots
            .state
            .iter()
            .zip(&self.accepted_event_variables)
        {
            variables[index] = accepted;
        }
        let mut state_values_prev = self.state_values_prev.clone();
        for (index, status) in self.state_candidate_valid.iter().enumerate() {
            if matches!(
                *status,
                LIMITER_HISTORY_UNINITIALIZED | LIMITER_HISTORY_VALID | LIMITER_HISTORY_IDLE
            ) {
                state_values_prev[index] = self.state_values[index];
            }
        }
        let checkpoint = VmAcceptedCheckpoint {
            time: self.time,
            variables,
            state_values_prev,
            state_values_older: self.state_values_older.clone(),
            state_derivatives_prev: self.state_derivatives_prev.clone(),
            state_initialized: self.state_initialized.clone(),
            idtmod_origins: self
                .idtmod_origins
                .iter()
                .map(|(&slot, state)| (slot, state.accepted.checkpoint()))
                .collect(),
            delay_buffers: self
                .delay_buffers
                .iter()
                .map(DelayBuffer::checkpoint)
                .collect(),
            transition_filters: self
                .transition_filters
                .iter()
                .map(TransitionFilter::checkpoint)
                .collect(),
            slew_filters: self
                .slew_filters
                .iter()
                .map(SlewFilter::checkpoint)
                .collect(),
            cross_detectors: self
                .cross_detectors
                .iter()
                .map(CrossDetector::checkpoint)
                .collect(),
            laplace_filters: self
                .laplace_filters
                .iter()
                .map(StateSpaceFilter::checkpoint)
                .collect(),
            zi_filters: self
                .zi_filters
                .iter()
                .map(|filter| filter.checkpoint())
                .collect(),
            timer_event_bound: self
                .timer_event_step_bound()
                .map(|_| self.timer_event_bound),
            accepted_event_step: self.accepted_event_step,
            analog_system: self
                .analog_system
                .as_ref()
                .map(|system| system.checkpoint_words())
                .unwrap_or_default(),
            analog_files: self
                .analog_files
                .as_ref()
                .map(|files| files.checkpoint())
                .transpose()
                .map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!("analog open files: {error}"))
                })?,
        };
        self.validate_accepted_checkpoint(&checkpoint)?;
        Ok(checkpoint)
    }

    pub(crate) fn validate_accepted_checkpoint(
        &self,
        checkpoint: &VmAcceptedCheckpoint,
    ) -> Result<(), VmError> {
        // Accepted-state, commit and checkpoint validation. None of it runs at
        // a Newton trial: by the time it is asked, the point has already been
        // accepted, so there is no iterate left to reject and a retry would
        // spend the whole convergence ladder to report the same message.
        let invalid = |message: String| VmError::InvalidRuntimeOperation(message);
        self.validate_event_state_layout()?;
        if !checkpoint.time.is_finite() || checkpoint.time < 0.0 {
            return Err(invalid(
                "checkpoint time must be finite and non-negative".into(),
            ));
        }
        if checkpoint.variables.len() != self.variables.len()
            || checkpoint.state_values_prev.len() != self.state_values.len()
            || checkpoint.state_values_older.len() != self.state_values.len()
            || checkpoint.state_derivatives_prev.len() != self.state_derivatives.len()
            || checkpoint.state_initialized.len() != self.state_initialized.len()
            || checkpoint.delay_buffers.len() != self.delay_buffers.len()
            || checkpoint.transition_filters.len() != self.transition_filters.len()
            || checkpoint.slew_filters.len() != self.slew_filters.len()
            || checkpoint.cross_detectors.len() != self.cross_detectors.len()
            || checkpoint.laplace_filters.len() != self.laplace_filters.len()
            || checkpoint.zi_filters.len() != self.zi_filters.len()
        {
            return Err(invalid(
                "checkpoint VM/operator shape does not match the device".into(),
            ));
        }
        if !self
            .idtmod_origins
            .keys()
            .copied()
            .eq(checkpoint.idtmod_origins.iter().map(|(slot, _)| *slot))
        {
            return Err(invalid(
                "checkpoint idtmod origin slots do not match the device".into(),
            ));
        }
        for (slot, state) in &checkpoint.idtmod_origins {
            if *slot >= checkpoint.state_initialized.len() {
                return Err(invalid(
                    "checkpoint idtmod origin slot is out of range".into(),
                ));
            }
            let origin = IdtModOrigin::from_checkpoint(state)
                .map_err(|error| invalid(format!("checkpoint idtmod state {slot}: {error}")))?;
            if !checkpoint.state_initialized[*slot] && origin != IdtModOrigin::ZERO {
                return Err(invalid(
                    "uninitialized idtmod state has a nonzero origin".into(),
                ));
            }
        }
        if checkpoint.variables.iter().any(|value| value.is_nan())
            || checkpoint
                .state_values_prev
                .iter()
                .chain(&checkpoint.state_values_older)
                .chain(&checkpoint.state_derivatives_prev)
                .any(|value| !value.is_finite())
        {
            return Err(invalid(
                "checkpoint VM state contains an invalid numeric value".into(),
            ));
        }
        if checkpoint
            .timer_event_bound
            .is_some_and(|bound| !bound.is_finite() || bound <= checkpoint.time)
        {
            return Err(invalid(
                "checkpoint timer bound must be finite and strictly future".into(),
            ));
        }
        if checkpoint
            .accepted_event_step
            .is_some_and(|step| step.to_bits() != checkpoint.time.to_bits())
        {
            return Err(invalid(
                "checkpoint event step must be the accepted point it was taken at".into(),
            ));
        }
        for (index, (target, state)) in self
            .delay_buffers
            .iter()
            .zip(&checkpoint.delay_buffers)
            .enumerate()
        {
            let _ = target;
            DelayBuffer::validate_checkpoint(state)
                .map_err(|error| invalid(format!("delay {index}: {error}")))?;
            if state
                .samples
                .last()
                .is_some_and(|(time, _)| *time > checkpoint.time)
            {
                return Err(invalid(format!(
                    "delay {index} contains a sample later than checkpoint time"
                )));
            }
        }
        for (index, state) in checkpoint.transition_filters.iter().enumerate() {
            TransitionFilter::validate_checkpoint(state)
                .map_err(|error| invalid(format!("transition {index}: {error}")))?;
            if state.initialized && state.time != checkpoint.time {
                return Err(invalid(format!(
                    "transition {index} accepted time does not equal checkpoint time"
                )));
            }
        }
        for (index, state) in checkpoint.slew_filters.iter().enumerate() {
            SlewFilter::validate_checkpoint(state)
                .map_err(|error| invalid(format!("slew {index}: {error}")))?;
            if state.prev_time > checkpoint.time {
                return Err(invalid(format!(
                    "slew {index} accepted time is later than checkpoint time"
                )));
            }
        }
        for (index, state) in checkpoint.cross_detectors.iter().enumerate() {
            CrossDetector::validate_checkpoint(state)
                .map_err(|error| invalid(format!("cross {index}: {error}")))?;
            if state.initialized && state.time > checkpoint.time {
                return Err(invalid(format!(
                    "cross {index} accepted time is later than checkpoint time"
                )));
            }
        }
        for (index, (filter, state)) in self
            .laplace_filters
            .iter()
            .zip(&checkpoint.laplace_filters)
            .enumerate()
        {
            filter
                .validate_checkpoint(state)
                .map_err(|error| invalid(format!("Laplace filter {index}: {error}")))?;
        }
        for (index, (filter, state)) in self
            .zi_filters
            .iter()
            .zip(&checkpoint.zi_filters)
            .enumerate()
        {
            filter
                .validate_checkpoint(state)
                .map_err(|error| invalid(format!("Zi filter {index}: {error}")))?;
            if state
                .accepted_time
                .is_some_and(|time| time != checkpoint.time)
            {
                return Err(invalid(format!(
                    "Zi filter {index} accepted time does not equal checkpoint time"
                )));
            }
        }
        match &self.analog_system {
            Some(system) => system
                .clone()
                .restore_checkpoint_words(&checkpoint.analog_system)
                .map_err(invalid)?,
            None if checkpoint.analog_system.is_empty() => {}
            None => {
                return Err(invalid(
                    "checkpoint carries system-function seeds the model does not keep".into(),
                ));
            }
        }
        if self.analog_files.is_some() != checkpoint.analog_files.is_some() {
            return Err(invalid(
                "checkpoint and instance disagree on whether it keeps open files".into(),
            ));
        }
        Ok(())
    }

    /// Reopen the checkpoint's open files in the instance's table: a file it
    /// wrote is cut back to what it held then, one it read must be unchanged.
    pub(crate) fn restore_checkpoint_files(
        &mut self,
        checkpoint: &VmAcceptedCheckpoint,
    ) -> Result<(), VmError> {
        match (&mut self.analog_files, &checkpoint.analog_files) {
            (Some(files), Some(image)) => files.restore(image).map_err(|error| {
                VmError::InvalidRuntimeOperation(format!("analog open files: {error}"))
            }),
            _ => Ok(()),
        }
    }

    pub(crate) fn restore_accepted_checkpoint(&mut self, checkpoint: &VmAcceptedCheckpoint) {
        self.analysis_initialized = true;
        self.numerical_evaluation_valid = false;
        self.record_task_effects = false;
        if let Some(journal) = &mut self.analog_occurrences {
            journal.clear();
        }
        if let Some(journal) = &mut self.analog_effects {
            journal.reset_analysis();
        }
        if let Some(system) = &mut self.analog_system {
            // Validated with the rest of the checkpoint.
            let restored = system.restore_checkpoint_words(&checkpoint.analog_system);
            debug_assert!(restored.is_ok(), "{restored:?}");
        }
        self.time = checkpoint.time;
        (*self.variables).clone_from(&checkpoint.variables);
        for (&index, accepted) in self
            .event_slots
            .state
            .iter()
            .zip(&mut self.accepted_event_variables)
        {
            *accepted = checkpoint.variables[index];
        }
        self.evaluation_state_inputs
            .clone_from(&self.accepted_event_variables);
        self.state_values.clone_from(&checkpoint.state_values_prev);
        self.state_values_prev
            .clone_from(&checkpoint.state_values_prev);
        self.state_values_older
            .clone_from(&checkpoint.state_values_older);
        self.state_derivatives
            .clone_from(&checkpoint.state_derivatives_prev);
        self.state_derivatives_prev
            .clone_from(&checkpoint.state_derivatives_prev);
        self.state_initialized
            .clone_from(&checkpoint.state_initialized);
        for (slot, state) in &checkpoint.idtmod_origins {
            let origin = self
                .idtmod_origins
                .get_mut(slot)
                .expect("validated idtmod slot");
            origin.accepted =
                IdtModOrigin::from_checkpoint(state).expect("validated idtmod origin");
            origin.candidate = None;
        }
        self.state_candidate_valid.fill(0);
        self.state_older_candidate.fill(0.0);
        for (target, state) in self.delay_buffers.iter_mut().zip(&checkpoint.delay_buffers) {
            target
                .restore_checkpoint(state)
                .expect("delay checkpoint was validated before the VM restoration transaction");
        }
        for (target, state) in self
            .transition_filters
            .iter_mut()
            .zip(&checkpoint.transition_filters)
        {
            target.restore_checkpoint(state);
        }
        for (target, state) in self.slew_filters.iter_mut().zip(&checkpoint.slew_filters) {
            target.restore_checkpoint(state);
        }
        for (target, state) in self
            .cross_detectors
            .iter_mut()
            .zip(&checkpoint.cross_detectors)
        {
            target.restore_checkpoint(state);
        }
        for (target, state) in self
            .laplace_filters
            .iter_mut()
            .zip(&checkpoint.laplace_filters)
        {
            target.restore_checkpoint(state);
        }
        for (target, state) in self.zi_filters.iter_mut().zip(&checkpoint.zi_filters) {
            target.restore_checkpoint(state);
        }
        self.timestep = 0.0;
        self.integration = IntegrationCoefficients::inactive();
        self.analysis_type = 2;
        self.analysis_phase = AnalogAnalysisPhase::Point;
        self.evaluation_mode = VerilogAEvaluationMode::NewtonLimited;
        self.limiter_active = 0;
        self.analysis_initial_step = false;
        self.analysis_final_step = false;
        self.timer_event_bound = checkpoint.timer_event_bound.unwrap_or(f64::INFINITY);
        self.timer_accepted_time = checkpoint.time;
        self.timer_firings.clear();
        self.accepted_event_step = checkpoint.accepted_event_step;
        // Only the model's accepted event belongs to the checkpoint. The
        // host will supply any discrete step for the resumed interval.
        self.host_input_step_origin = None;
        self.event_newton_retry = None;
        self.event_lane_after.clear();
        self.event_integrals.clear();
        self.event_lane_stepped = false;
        self.event_deferral = 0;
    }

    /// Reset every device-owned trajectory and in-flight candidate for a new
    /// analysis while retaining the instance configuration and preallocated
    /// storage shapes.
    ///
    /// Parameters, connectivity, temperature, multiplicity, lookup tables,
    /// compiled filter realizations, and the caller-selected analysis type and
    /// evaluation mode deliberately survive. Terminal/internal voltages and
    /// branch-current unknown values are solver-owned inputs retained as warm
    /// starts and overwritten by the solver before evaluation. Procedural
    /// variables and every analog-operator history start from their
    /// language-defined zero state.
    pub(crate) fn reset_analysis_state(&mut self) {
        self.analysis_initialized = false;
        self.numerical_evaluation_valid = false;
        self.record_task_effects = false;
        if let Some(journal) = &mut self.analog_occurrences {
            journal.clear();
        }
        if let Some(journal) = &mut self.analog_effects {
            journal.reset_analysis();
        }
        if let Some(files) = &mut self.analog_files {
            files.reset_analysis();
        }
        if let Some(system) = &mut self.analog_system {
            system.reset_analysis();
        }
        self.variables.fill(0.0);
        self.accepted_event_variables.fill(0.0);
        self.evaluation_state_inputs.fill(0.0);
        self.time = 0.0;
        self.state_values.fill(0.0);
        self.state_values_prev.fill(0.0);
        self.state_values_older.fill(0.0);
        self.state_derivatives.fill(0.0);
        self.state_derivatives_prev.fill(0.0);
        for origin in self.idtmod_origins.values_mut() {
            *origin = IdtModState::default();
        }
        self.state_initialized.fill(false);
        self.state_candidate_valid.fill(0);
        self.state_older_candidate.fill(0.0);
        self.timestep = 0.0;
        self.integration = IntegrationCoefficients::inactive();

        for buffer in &mut self.delay_buffers {
            buffer.clear();
        }
        for filter in &mut self.transition_filters {
            filter.reset_analysis();
        }
        for filter in &mut self.slew_filters {
            filter.reset_analysis();
        }
        for detector in &mut self.cross_detectors {
            detector.reset_analysis();
        }
        for filter in &mut self.laplace_filters {
            filter.reset();
        }
        for filter in &mut self.zi_filters {
            // A Zi definition may be derived from instance variables and must
            // be frozen again only after the new analysis executes the
            // operator's ordered argument programs.
            filter.invalidate_definition();
        }

        self.currents.clear();
        self.terminal_pair_currents.fill(f64::NAN);
        self.limiter_active = 0;
        self.analysis_initial_step = false;
        self.analysis_final_step = false;
        self.timer_event_bound = f64::INFINITY;
        self.timer_accepted_time = 0.0;
        self.timer_firings.clear();
        self.accepted_event_step = None;
        self.host_input_step_origin = None;
        self.event_newton_retry = None;
        self.event_lane_after.clear();
        self.event_integrals.clear();
        self.event_lane_stepped = false;
        self.event_deferral = 0;
    }

    /// Begin one complete model evaluation, using `evaluation_mode`. Call once
    /// before its assignment, contribution, and derivative programs, rather
    /// than before each program. This invalidates speculative integration
    /// candidates and starts a new previous-Newton history for limiters.
    pub fn begin_stateful_evaluation(&mut self) {
        self.begin_stateful_evaluation_with_tasks(true);
    }

    /// Begin a pass that observes the point an evaluation already published.
    ///
    /// An observation reads the current candidate, including its
    /// integration-valid flags and event variables. It cannot restart that
    /// candidate from accepted history or emit task effects — the acceptance
    /// that may follow rotates exactly that candidate, and an observation
    /// that reopened it would leave nothing to rotate, so
    /// [`Self::apply_validated_advance_state`] would promote accepted history
    /// that is one point stale.
    ///
    /// The two facts this does set are about the pass, not about the
    /// candidate: an observation appends nothing to the task journal, and it
    /// is not the numerical evaluation whose variable image a caller may read
    /// back.
    pub(crate) fn begin_stateful_observation(&mut self) {
        self.record_task_effects = false;
        self.numerical_evaluation_valid = false;
        if let Some(system) = &mut self.analog_system {
            system.begin_observation();
        }
    }

    /// Seed an assignment replay from the original numerical input. Observing
    /// a candidate must not use the assignments' already-published final values.
    /// Event-owned variables and analog operator candidates remain untouched.
    pub(crate) fn prepare_procedural_replay(&mut self) {
        for &slot in &self.event_slots.inputs {
            if let Some(&index) = self.event_slots.state.get(slot) {
                self.variables
                    .write_evaluated(index, self.evaluation_state_inputs[slot]);
            }
        }
        for &index in &self.event_slots.input_derivatives {
            self.variables.write_evaluated(index, 0.0);
        }
    }

    /// The frequency sweep starts a new set of observations after the
    /// initial operating point was accepted. JIT kernels read the event
    /// slots through this compact input vector. A replay of the operating
    /// point itself still needs the old input, so update it only at the
    /// phase boundary and leave per-frequency replays alone.
    pub(crate) fn begin_frequency_observations(&mut self) {
        self.evaluation_state_inputs
            .clone_from(&self.accepted_event_variables);
    }

    /// Present each event-owned variable's candidate as its evaluation input.
    ///
    /// A static DAE probe replays no event body: the analysis-phase events and
    /// every detector read as not firing. An event-owned variable therefore
    /// keeps the value its event body published in the candidate. Executable
    /// CFG kernels read such a variable through its evaluation input, which
    /// the numerical pass pinned to the accepted value, so without this the
    /// probe would observe the accepted value instead of the candidate the
    /// bytecode route reads from the variable itself. Procedural inputs keep
    /// their pinned value; [`Self::prepare_procedural_replay`] replays from it.
    fn present_event_candidates_as_inputs(&mut self) {
        for (slot, &index) in self.event_slots.state.iter().enumerate() {
            if self.event_slots.inputs.binary_search(&slot).is_ok() {
                continue;
            }
            if let (Some(input), Some(&candidate)) = (
                self.evaluation_state_inputs.get_mut(slot),
                self.variables.get(index),
            ) {
                *input = candidate;
            }
        }
    }

    /// [`Self::begin_stateful_evaluation_with_tasks`] for a module that keeps
    /// nothing but the lanes of its `ddt`s and `idt`s: it has no event,
    /// filter, delay, limiter, task or retained variable to begin.
    pub(crate) fn begin_plain_evaluation(&mut self) {
        self.event_lane_stepped = false;
        self.event_deferral = 0;
        self.numerical_evaluation_valid = false;
        self.record_task_effects = true;
        for (status, older) in std::iter::zip(
            &mut self.state_candidate_valid,
            &mut self.state_older_candidate,
        ) {
            if matches!(
                *status,
                INTEGRATION_CANDIDATE_VALID | INTEGRATION_CANDIDATE_FAILED
            ) {
                *status = INTEGRATION_CANDIDATE_IDLE;
            }
            *older = 0.0;
        }
        self.clear_timer_event_bound();
    }

    #[inline]
    pub(crate) fn samples_landing(&self) -> bool {
        self.event_deferral & EVENT_SAMPLE != 0
    }

    pub(crate) fn begin_stateful_evaluation_with_tasks(&mut self, record_tasks: bool) {
        if !self.evaluation_mode.dynamic_operators_enabled() {
            self.begin_stateful_observation();
            self.prepare_procedural_replay();
            self.present_event_candidates_as_inputs();
            return;
        }
        self.evaluation_state_inputs
            .clone_from(&self.accepted_event_variables);
        let transient_step =
            self.analysis_type == 2 && self.timestep > 0.0 && self.periodic_frame.is_none();
        let sample = transient_step
            && !matches!(
                self.event_pass,
                EventPass::Ordinary | EventPass::ActivePreview
            );
        if sample {
            // At release the held initial condition belongs to this landing.
            // Ordinary procedural inputs still replay from their original values.
            for &slot in &self.event_slots.integral_origins {
                self.evaluation_state_inputs[slot] = self
                    .event_lane_after
                    .get(slot)
                    .copied()
                    .unwrap_or(self.variables[self.event_slots.state[slot]]);
            }
        }
        self.event_lane_after.clear();
        self.event_integrals.clear();
        self.event_lane_stepped = false;
        let continuing = matches!(
            self.event_pass,
            EventPass::Continuation | EventPass::Settled
        );
        if continuing {
            for &slot in &self.event_slots.continuation {
                self.evaluation_state_inputs[slot] = 1.0;
            }
        }
        if !sample {
            self.timer_firings.clear();
        }
        self.event_deferral = if sample {
            EVENT_SAMPLE
        } else if transient_step {
            EVENT_DEFER
        } else {
            0
        };
        // Both JITs read the compact inputs. The VM reads the variable
        // vector seeded from them below. Keep the settled samples intact
        // for the event pass, including a coincident timer or crossing.
        if self.event_deferral == EVENT_DEFER {
            for &slot in &self.event_slots.digital {
                let flag = &mut self.evaluation_state_inputs[slot];
                *flag = gate_analog_event(&mut self.event_deferral, *flag);
            }
        }
        if matches!(
            self.event_pass,
            EventPass::ActivePreview | EventPass::Explicit | EventPass::Continuation
        ) {
            // A detector must not influence an assignment that was already
            // published in Active, even if it precedes it in source order.
            self.event_deferral |= EVENT_DEFER;
        }
        self.apply_transition_input_step_origin();
        self.prepare_procedural_replay();
        for &index in &self.event_slots.state_derivatives {
            self.variables.write_evaluated(index, 0.0);
        }
        if !sample {
            for origin in self.idtmod_origins.values_mut() {
                origin.candidate = None;
            }
        }
        if self.evaluation_mode.limiting_enabled() {
            self.limiter_active = 0;
        }
        self.numerical_evaluation_valid = false;
        self.record_task_effects = record_tasks;
        if record_tasks
            && !continuing
            && let Some(journal) = &mut self.analog_effects
        {
            journal.discard_candidate();
        }
        if record_tasks
            && !continuing
            && let Some(files) = &mut self.analog_files
        {
            files.begin_evaluation();
        }
        // A pass that records nothing is an observation of the point: its
        // calls see the accepted state on a copy and leave the candidate.
        if !continuing && let Some(system) = &mut self.analog_system {
            if record_tasks {
                system.begin_evaluation();
            } else {
                system.begin_observation();
            }
        }
        for (&index, &accepted) in self
            .event_slots
            .state
            .iter()
            .zip(&self.evaluation_state_inputs)
        {
            self.variables.write_evaluated(index, accepted);
        }
        if record_tasks
            && !continuing
            && let Some(journal) = &mut self.analog_occurrences
        {
            journal.reset(&self.variables);
        }
        for (status, older_candidate) in self
            .state_candidate_valid
            .iter_mut()
            .zip(&mut self.state_older_candidate)
        {
            if sample && *status == INTEGRATION_CANDIDATE_VALID {
                continue;
            }
            if matches!(
                *status,
                INTEGRATION_CANDIDATE_VALID | INTEGRATION_CANDIDATE_FAILED
            ) {
                *status = INTEGRATION_CANDIDATE_IDLE;
            } else if matches!(
                *status,
                LIMITER_HISTORY_UNINITIALIZED | LIMITER_HISTORY_VALID
            ) {
                *status = LIMITER_HISTORY_IDLE;
            }
            *older_candidate = 0.0;
        }
        for buffer in &mut self.delay_buffers {
            buffer.begin_evaluation();
        }
        for detector in &mut self.cross_detectors {
            if sample {
                detector.sample_landing();
            } else {
                detector.begin_evaluation();
            }
        }
        if !sample {
            for filter in &mut self.transition_filters {
                filter.begin_evaluation();
            }
            for filter in &mut self.slew_filters {
                filter.begin_evaluation();
            }
            for filter in &mut self.laplace_filters {
                filter.begin_evaluation();
            }
            for filter in &mut self.zi_filters {
                filter.begin_evaluation();
            }
        }
        self.clear_timer_event_bound();
    }

    /// Tightest exact sampled-filter edge after the current time.
    #[cfg(test)]
    pub(crate) fn zi_filter_step_bound(&self) -> Result<Option<f64>, VmError> {
        self.zi_filters
            .iter()
            .enumerate()
            .filter(|(_, filter)| filter.participates_in_transient_schedule())
            .map(|(filter_id, filter)| {
                filter.next_sample_step_bound(self.time).map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!(
                        "zi filter {filter_id} breakpoint failed: {error}"
                    ))
                })
            })
            .try_fold(None, |minimum, bound| {
                let bound = bound?;
                Ok(Some(
                    minimum.map_or(bound, |current: f64| current.min(bound)),
                ))
            })
    }

    /// Earliest exact timer, transition corner, sampled-filter, or slew
    /// catch-up event owned by the latest accepted runtime state.
    pub(crate) fn transient_event_time(&self) -> Result<Option<f64>, VmError> {
        let transition = self
            .transition_filters
            .iter()
            .filter_map(|filter| filter.next_event_time(self.time))
            .reduce(f64::min);
        let slew = self
            .slew_filters
            .iter()
            .filter_map(|filter| filter.next_corner_time(self.time))
            .reduce(f64::min);
        let zi = self
            .zi_filters
            .iter()
            .enumerate()
            .filter(|(_, filter)| filter.participates_in_transient_schedule())
            .map(|(filter_id, filter)| {
                filter.next_event_time(self.time).map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!(
                        "zi filter {filter_id} event target failed: {error}"
                    ))
                })
            })
            .try_fold(None, |minimum, target| {
                let target = target?;
                Ok(Some(
                    minimum.map_or(target, |current: f64| current.min(target)),
                ))
            })?;
        let delay = self
            .delay_buffers
            .iter()
            .enumerate()
            .filter(|(_, buffer)| buffer.has_arrival_clock())
            .map(|(index, buffer)| {
                buffer.next_discontinuity_after(self.time).map_err(|error| {
                    VmError::InvalidRuntimeOperation(format!(
                        "delay {index} arrival failed: {error}"
                    ))
                })
            })
            .try_fold(None, |minimum, target| {
                Ok::<_, VmError>(match target? {
                    Some(target) => {
                        Some(minimum.map_or(target, |current: f64| current.min(target)))
                    }
                    None => minimum,
                })
            })?;
        let timer = (self.timer_event_bound.is_finite() && self.timer_event_bound > self.time)
            .then_some(self.timer_event_bound);
        Ok([timer, transition, zi, slew, delay]
            .into_iter()
            .flatten()
            .reduce(f64::min))
    }

    /// Earliest interior zero-crossing target produced by the latest complete
    /// transient evaluation. The request is speculative and is cleared before
    /// every replacement Newton pass.
    pub(crate) fn cross_event_refinement_time(&self) -> Result<Option<f64>, VmError> {
        self.cross_detectors
            .iter()
            .enumerate()
            .filter_map(|(detector_id, detector)| {
                detector
                    .candidate_refinement_time()
                    .map(|target| (detector_id, target))
            })
            .try_fold(None, |minimum, (detector_id, target)| {
                if !target.is_finite() || target < 0.0 || target >= self.time {
                    return Err(VmError::InvalidRuntimeOperation(format!(
                        "cross detector {detector_id} produced invalid refinement target {target} for candidate time {}",
                        self.time
                    )));
                }
                Ok(Some(
                    minimum.map_or(target, |current: f64| current.min(target)),
                ))
            })
    }

    /// Whether any `cross` or `above` of this instance fired at or after
    /// `time` in its accepted history; see [`CrossDetector::fired_since`].
    pub(crate) fn cross_event_fired_since(&self, time: f64) -> bool {
        self.cross_detectors
            .iter()
            .any(|detector| detector.fired_since(time))
    }

    /// Current solver-provided companion coefficients.
    #[inline]
    pub fn integration_coefficients(&self) -> IntegrationCoefficients {
        self.integration
    }

    /// The `ddt` records that take a rule of their own in this evaluation.
    #[inline]
    pub(crate) fn own_rule_derivatives(&self) -> Option<&GearDerivatives> {
        (self.gear_derivatives.rule().is_some() && self.integration.active)
            .then_some(&self.gear_derivatives)
    }

    /// Companion coefficients of the `ddt` record `slot`.
    #[inline]
    pub fn ddt_coefficients(&self, slot: usize) -> IntegrationCoefficients {
        self.own_rule_derivatives()
            .and_then(|own| own.of(slot))
            .copied()
            .unwrap_or(self.integration)
    }

    /// Companion used by internal integral and state-space filter states.
    #[inline]
    pub fn state_integration_coefficients(&self) -> IntegrationCoefficients {
        *self.state_integration_coefficients_ref()
    }

    pub(crate) fn state_integration_coefficients_ref(&self) -> &IntegrationCoefficients {
        self.state_integration.as_ref().unwrap_or(&self.integration)
    }

    /// Current transient timestep.
    #[inline]
    pub fn timestep(&self) -> f64 {
        self.timestep
    }

    /// State the accepted time at which a discrete value the analog block
    /// reads stepped, while the interval leaving it is solved, or `None`. Every
    /// `transition` dates an input change that step explains at that time; see
    /// [`TransitionFilter::set_input_step_origin`].
    pub fn set_transition_input_step_origin(&mut self, origin: Option<f64>) {
        self.host_input_step_origin = origin;
        self.apply_transition_input_step_origin();
    }

    /// State the trial's step origin to every `transition`: the host's, or
    /// else the accepted point whose analog events stepped the event-state
    /// lane while the interval leaving it is solved.
    fn apply_transition_input_step_origin(&mut self) {
        let origin = self.host_input_step_origin.or(self
            .accepted_event_step
            .filter(|&step| self.analysis_type == 2 && step < self.time));
        for filter in &mut self.transition_filters {
            if filter.set_input_step_origin(origin) {
                self.numerical_evaluation_valid = false;
            }
        }
    }

    /// Whether an `absdelay` step arrives at the evaluation's time: the point
    /// there solves its left limit, and the step acts from the next trial
    /// ([`DelayBuffer::eval_with_coefficients`]), so it restarts integration
    /// and completes one edge later, as the step it delays did.
    pub(crate) fn delay_step_arrives(&self) -> bool {
        self.analysis_type == 2
            && self
                .delay_buffers
                .iter()
                .any(|buffer| buffer.step_arrives_at(self.time).unwrap_or(false))
    }

    /// What the deferred events the latest evaluation ran left in variable
    /// `index`, when it is an event-state variable and they ran.
    pub(crate) fn event_lane_value(&self, index: usize) -> Option<f64> {
        if self.event_lane_after.is_empty() {
            return None;
        }
        let position = self
            .event_slots
            .state
            .iter()
            .position(|&slot| slot == index)?;
        self.event_lane_after.get(position).copied()
    }

    /// Whether an evaluation records anything a host acts on or reads once
    /// per evaluation: a task, a file operation, a random draw or an
    /// assignment.
    pub(crate) fn records_tasks(&self) -> bool {
        self.analog_effects.is_some()
            || self.analog_occurrences.is_some()
            || self.analog_files.is_some()
            || self.analog_system.is_some()
    }

    /// Whether the lanes only acceptance writes, and the inputs no step sets,
    /// are those of `image`.
    #[cfg(debug_assertions)]
    pub(crate) fn accepted_state_is_that_of(&self, image: &Self) -> bool {
        let lanes = |context: &Self| {
            [
                &context.state_values_prev,
                &context.state_values_older,
                &context.state_derivatives_prev,
                &context.accepted_event_variables,
                &*context.parameters,
            ]
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>()
            })
        };
        lanes(self) == lanes(image)
            && self.state_initialized == image.state_initialized
            && self.accepted_event_step == image.accepted_event_step
            && self.timer_accepted_time == image.timer_accepted_time
            && self.temperature.to_bits() == image.temperature.to_bits()
            && self.multiplicity.to_bits() == image.multiplicity.to_bits()
            && self.integration.active
    }

    /// Whether both contexts hold one evaluation's results, to the bit.
    #[cfg(debug_assertions)]
    pub(crate) fn holds_the_candidate_of(&self, other: &Self) -> bool {
        let values = |context: &Self| {
            [
                &context.voltages,
                &context.internal_voltages,
                &context.branch_current_values,
                &context.currents,
                &context.terminal_pair_currents,
                &*context.variables,
                &context.state_values,
                &context.state_derivatives,
                &context.state_older_candidate,
            ]
            .map(|values| {
                values
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>()
            })
        };
        let operators = |context: &Self| {
            format!(
                "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                context.state_candidate_valid,
                context.idtmod_origins,
                context.delay_buffers,
                context.transition_filters,
                context.slew_filters,
                context.cross_detectors,
                context.laplace_filters,
                context.zi_filters,
                (&context.timer_firings, context.timer_event_bound),
                context.event_lane_after,
                context.event_integrals,
            )
        };
        values(self) == values(other) && operators(self) == operators(other)
    }

    /// Whether the latest evaluation deferred an analog event.
    pub(crate) fn deferred_an_event(&self) -> bool {
        self.event_deferral & EVENT_DEFERRED != 0
    }

    pub(crate) fn previewing_explicit_events(&self) -> bool {
        self.event_pass == EventPass::ActivePreview
    }

    /// Zero-duration rounds borrow the accepted inputs. Only the ordinary
    /// evaluation's final candidate may later replace the accepted state.
    pub(crate) fn restore_event_inputs(&mut self, inputs: Vec<f64>) {
        self.accepted_event_variables = inputs;
    }

    pub(crate) fn preview_explicit_events(&mut self, active: bool) {
        self.event_deferral &= !EVENT_SAMPLE;
        self.event_pass = if active {
            EventPass::ActivePreview
        } else {
            EventPass::Ordinary
        };
    }

    pub(crate) fn start_event_pass(&mut self) {
        self.event_pass = if self.event_pass == EventPass::ActivePreview {
            EventPass::Explicit
        } else {
            EventPass::Deferred
        };
    }

    pub(crate) fn begin_explicit_rounds(&mut self) -> bool {
        let preview = matches!(
            self.event_pass,
            EventPass::ActivePreview | EventPass::Explicit
        );
        self.event_pass = EventPass::Explicit;
        preview
    }

    /// Preserve the cumulative flag bank before the first Active sample
    /// replaces it. A consumed edge inhibits just its own OR controls when
    /// a coincident analog detector fires.
    pub(crate) fn consumed_digital_edges(&self) -> Vec<usize> {
        self.event_slots
            .digital
            .iter()
            .copied()
            .filter(|&slot| self.accepted_event_variables[slot] != 0.0)
            .collect()
    }

    pub(crate) fn settle_event_pass(&mut self, consumed: &[usize]) {
        self.continue_event_pass();
        self.event_pass = EventPass::Settled;
        for &slot in &self.event_slots.digital {
            self.accepted_event_variables[slot] = 0.0;
        }
        for &slot in consumed {
            self.accepted_event_variables[slot] = -1.0;
        }
    }

    /// Only on the isolated event image: carry forward the procedural
    /// assignments and journals, never rotate the integrator histories.
    pub(crate) fn continue_event_pass(&mut self) {
        self.event_pass = EventPass::Continuation;
        for (position, (&slot, value)) in self
            .event_slots
            .state
            .iter()
            .zip(&mut self.accepted_event_variables)
            .enumerate()
        {
            // Ordinary read-before-write variables begin every evaluation
            // of the same point from the same history. Only event-owned
            // variables carry writes across Active rounds.
            if self.event_slots.inputs.binary_search(&position).is_err() {
                // The first transient preview left the event image in the
                // deferred lane. In-place continuations write the variables.
                *value = self
                    .event_lane_after
                    .get(position)
                    .copied()
                    .unwrap_or(self.variables[slot]);
            }
        }
    }

    pub(crate) fn clear_event_continuation(&mut self) {
        for &slot in &self.event_slots.continuation {
            self.variables
                .write_evaluated(self.event_slots.state[slot], 0.0);
        }
    }

    /// The outgoing side of an edge is an observation after all
    /// event regions. Carry their assignments and any rebased integrals,
    /// without running their detectors or explicit edge bodies again.
    pub(crate) fn begin_outgoing_sample(&mut self) {
        self.continue_event_pass();
        self.analysis_initial_step = false;
        self.analysis_final_step = false;
        for &slot in &self.event_slots.digital {
            self.accepted_event_variables[slot] = 0.0;
        }
        self.apply_event_integrals();
    }

    fn apply_event_integrals(&mut self) {
        for change in self.event_integrals.drain(..) {
            self.state_values[change.slot] = change.value;
            self.state_older_candidate[change.slot] = change.older;
            self.state_derivatives[change.slot] = change.rate;
        }
    }

    pub(crate) fn take_event_companions(&mut self, pass: &mut VmContext, integrals: &[usize]) {
        // A reset can have been released in a later region at the same
        // instant. Keep any rebase and the final outgoing trapezoid rate
        // without changing the solved interval's truncation estimate.
        self.event_integrals.clear();
        if pass.samples_landing() {
            for (filter, image) in self
                .laplace_filters
                .iter_mut()
                .zip(&mut pass.laplace_filters)
            {
                filter.take_event_rate(image);
            }
            for &slot in integrals {
                if self.state_candidate_valid.get(slot) != Some(&INTEGRATION_CANDIDATE_VALID) {
                    continue;
                }
                let value = pass.state_values[slot];
                let older = pass.state_older_candidate[slot];
                let rate = pass.state_derivatives[slot];
                if value.to_bits() != self.state_values[slot].to_bits()
                    || older.to_bits() != self.state_older_candidate[slot].to_bits()
                    || rate.to_bits() != self.state_derivatives[slot].to_bits()
                {
                    self.event_integrals.push(EventIntegral {
                        slot,
                        value,
                        older,
                        rate,
                    });
                }
            }
        }
    }

    /// Keep what the deferred events left on `pass`, the copy that ran them
    /// at this evaluation's point: its event-state lane, committed in place of
    /// this evaluation's own, and its task and assignment journals, which hold
    /// the event bodies' effects and this point's other tasks once.
    pub(crate) fn take_event_pass(
        &mut self,
        pass: &mut VmContext,
        bound_slot: Option<usize>,
        integrals: &[usize],
    ) {
        // Keep the left-limit equations. Both passes constrain the *next*
        // interval. The lowering encodes an invalid request as a negative
        // value so it also survives the minimum across the two passes.
        if let Some(index) = bound_slot {
            let bound = self.variables[index].min(pass.variables[index]);
            self.variables.write_evaluated(index, bound);
        }
        self.take_event_companions(pass, integrals);
        self.event_lane_after.clear();
        let mut stepped = false;
        // Edge flags are trial inputs. A task-only wake must neither
        // request an outgoing step nor leave a flag in committed history.
        for &slot in &self.event_slots.digital {
            pass.variables
                .write_evaluated(self.event_slots.state[slot], 0.0);
        }
        for &index in &self.event_slots.state {
            let after = pass.variables[index];
            // A digital wakeup's counter steps nothing the equations read.
            let counter = self
                .analog_occurrences
                .as_ref()
                .is_some_and(|journal| journal.counts_in(index));
            stepped |= !counter && after.to_bits() != self.variables[index].to_bits();
            self.event_lane_after.push(after);
        }
        self.event_lane_stepped = stepped;
        self.analog_effects = pass.analog_effects.take();
        self.analog_occurrences = pass.analog_occurrences.take();
        // What the bodies did to the open files (a `$fopen`, a `$fscanf`
        // position) is the point's candidate table, as their tasks are.
        if pass.analog_files.is_some() {
            self.analog_files = pass.analog_files.take();
        }
        if pass.analog_system.is_some() {
            self.analog_system = pass.analog_system.take();
        }
        self.timer_event_bound = self.timer_event_bound.min(pass.timer_event_bound);
    }

    /// Defer an analog event this evaluation fired, when it defers events:
    /// answer that it did not fire and record that one is due.
    ///
    /// A transient trial over an interval solves the left limit of its
    /// endpoint: an event found there takes effect at that instant, so the
    /// values its body assigns act from the instant on, not over the interval
    /// that reached it. The evaluation runs no body; the deferred ones run on
    /// a copy at the same point
    /// ([`crate::device::VerilogADevice::run_deferred_event_pass`]), and the
    /// lane they leave acts from the next trial, as a discrete value the
    /// analog block reads at its left limit does.
    #[inline]
    pub(crate) fn gate_analog_event(&mut self, fired: f64) -> f64 {
        gate_analog_event(&mut self.event_deferral, fired)
    }

    /// Set the timestep for transient analysis.
    pub fn set_timestep(&mut self, dt: f64) {
        self.try_set_timestep(dt)
            .unwrap_or_else(|error| panic!("VM context timestep update failed: {error}"));
    }

    /// Checked timestep update. Validation completes before any runtime state
    /// or lifecycle lane is mutated.
    pub fn try_set_timestep(&mut self, dt: f64) -> Result<(), VmError> {
        self.numerical_evaluation_valid = false;
        let coefficients = checked_backward_euler(dt)?;
        self.apply_timestep(dt, coefficients);
        Ok(())
    }

    fn apply_timestep(&mut self, dt: f64, backward_euler: IntegrationCoefficients) {
        self.timestep = dt;
        self.apply_integration_coefficients(backward_euler, backward_euler);
    }

    pub(crate) fn apply_integration_step(&mut self, step: &PreparedIntegrationStep) {
        self.numerical_evaluation_valid = false;
        let (start, rules) = (step.backward_euler, step.rules);
        if self.integration.active && start.active && rules.derivative.active {
            // Between two steps of a running integration all that the two
            // transitions below do is to give up what was evaluated by other
            // coefficients, once for both.
            if self.integration != start
                || self.state_integration_coefficients() != start
                || rules.derivative != start
                || rules.state != start
            {
                self.give_up_integration_candidates();
            }
            self.timestep = step.dt;
            self.integration = rules.derivative;
            self.state_integration = (rules.state != rules.derivative).then_some(rules.state);
            return;
        }
        // Preserve both transitions. Even when the selected rules are
        // unchanged, installing BE can invalidate an earlier trial.
        self.apply_timestep(step.dt, step.backward_euler);
        self.apply_integration_coefficients(step.rules.derivative, step.rules.state);
    }

    /// Select solver-provided companion coefficients for this timepoint.
    pub fn set_integration_coefficients(&mut self, coefficients: IntegrationCoefficients) {
        self.try_set_integration_coefficients(coefficients)
            .unwrap_or_else(|error| {
                panic!("VM context integration-coefficient update failed: {error}")
            });
    }

    /// Checked companion-coefficient update. Validation completes before any
    /// candidate state is promoted or invalidated.
    pub fn try_set_integration_coefficients(
        &mut self,
        coefficients: IntegrationCoefficients,
    ) -> Result<(), VmError> {
        self.try_set_integration_rules(coefficients, coefficients)
    }

    /// Select derivative-stamp and internal-state companions atomically.
    /// They share one physical analysis/timepoint and must both be active or
    /// both inactive. Changing either invalidates candidates made by the old rule.
    pub fn try_set_integration_rules(
        &mut self,
        derivative: IntegrationCoefficients,
        state: IntegrationCoefficients,
    ) -> Result<(), VmError> {
        let rules = IntegrationRules::new(derivative, state)?;
        self.numerical_evaluation_valid = false;
        self.apply_integration_coefficients(rules.derivative, rules.state);
        Ok(())
    }

    fn apply_integration_coefficients(
        &mut self,
        coefficients: IntegrationCoefficients,
        state: IntegrationCoefficients,
    ) {
        if !self.integration.active && coefficients.active {
            // The DC operating-point evaluation establishes each operator's
            // current state but is not an accepted transient step.  Promote
            // that state to both history lanes when transient integration
            // starts so a biased ddt() differentiates from the operating
            // point and idt() starts from its DC initial condition.
            for index in 0..self.state_candidate_valid.len() {
                match self.state_candidate_valid[index] {
                    INTEGRATION_CANDIDATE_NONE => continue,
                    INTEGRATION_CANDIDATE_IDLE => {
                        self.state_values[index] = self.state_values_prev[index];
                        self.state_derivatives[index] = self.state_derivatives_prev[index];
                    }
                    INTEGRATION_CANDIDATE_VALID => {
                        if self.state_values[index].is_finite()
                            && self.state_derivatives[index].is_finite()
                            && self
                                .idtmod_origins
                                .get(&index)
                                .is_none_or(|origin| origin.candidate.is_some())
                        {
                            self.state_values_prev[index] = self.state_values[index];
                            self.state_values_older[index] = self.state_values[index];
                            self.state_derivatives_prev[index] = self.state_derivatives[index];
                            self.state_initialized[index] = true;
                            if let Some(origin) = self.idtmod_origins.get_mut(&index) {
                                origin.accepted = origin
                                    .candidate
                                    .take()
                                    .expect("checked operating-point idtmod origin");
                            }
                        } else {
                            self.state_values[index] = self.state_values_prev[index];
                            self.state_derivatives[index] = self.state_derivatives_prev[index];
                        }
                        self.state_candidate_valid[index] = INTEGRATION_CANDIDATE_IDLE;
                        self.state_older_candidate[index] = 0.0;
                    }
                    _ => {}
                }
            }
            for origin in self.idtmod_origins.values_mut() {
                origin.candidate = None;
            }
            for filter in &mut self.slew_filters {
                filter.promote_operating_point_candidate();
            }
            for filter in &mut self.transition_filters {
                filter.promote_operating_point_candidate();
            }
            for filter in &mut self.laplace_filters {
                filter.promote_operating_point_candidate();
            }
        } else if self.integration != coefficients || self.state_integration_coefficients() != state
        {
            self.give_up_integration_candidates();
        }
        self.integration = coefficients;
        self.state_integration = (state != coefficients).then_some(state);
    }

    /// A candidate evaluated with different companion coefficients cannot be
    /// accepted under the new integration rule.
    fn give_up_integration_candidates(&mut self) {
        self.event_integrals.clear();
        for origin in self.idtmod_origins.values_mut() {
            origin.candidate = None;
        }
        for index in 0..self.state_candidate_valid.len() {
            if self.state_candidate_valid[index] == INTEGRATION_CANDIDATE_VALID {
                self.state_candidate_valid[index] = INTEGRATION_CANDIDATE_IDLE;
                self.state_values[index] = self.state_values_prev[index];
                self.state_derivatives[index] = self.state_derivatives_prev[index];
                self.state_older_candidate[index] = 0.0;
            }
        }
        for filter in &mut self.laplace_filters {
            filter.begin_evaluation();
        }
    }

    /// Reset timer scheduling before a fresh device evaluation.
    pub(crate) fn clear_timer_event_bound(&mut self) {
        self.timer_event_bound = f64::INFINITY;
    }

    /// Record the earliest future timer event requested by any expression.
    pub(crate) fn request_timer_event(&mut self, event_time: f64) {
        if event_time.is_finite() && event_time > self.time {
            self.timer_event_bound = self.timer_event_bound.min(event_time);
        }
    }

    /// Maximum next step needed to land on the earliest scheduled timer.
    pub(crate) fn timer_event_step_bound(&self) -> Option<f64> {
        let bound = self.timer_event_bound - self.time;
        (bound.is_finite() && bound > 0.0).then_some(bound)
    }

    /// Read a limiter's history without publishing or allocating. The first
    /// successful publication pins the previous Newton state for this pass.
    pub(crate) fn limiter_previous(&self, index: usize, proposed: f64) -> Result<f64, VmError> {
        match self.state_candidate_valid.get(index).copied() {
            Some(LIMITER_HISTORY_UNINITIALIZED) => Ok(proposed),
            Some(LIMITER_HISTORY_VALID) => {
                self.state_older_candidate
                    .get(index)
                    .copied()
                    .ok_or(VmError::InvalidInstruction(
                        "limiter iteration history is missing",
                    ))
            }
            _ if self.state_initialized.get(index) == Some(&true) => self
                .state_values
                .get(index)
                .copied()
                .ok_or(VmError::InvalidInstruction("limiter history is missing")),
            _ => Ok(proposed),
        }
    }

    /// Pin history before replacing the candidate. Call only after validating
    /// all operands and ensuring the slot's runtime storage is allocated.
    pub(crate) fn publish_limiter(&mut self, index: usize, proposed: f64, candidate: f64) {
        pin_limiter_history(
            &mut self.state_candidate_valid[index],
            &mut self.state_older_candidate[index],
            self.state_values[index],
            self.state_initialized[index],
        );
        self.limiter_active |= u8::from(candidate != proposed);
        self.state_values[index] = candidate;
        self.state_initialized[index] = true;
    }

    /// Give each never-published limiter in `slots` the initial-junction
    /// load's unknown history, NaN, which its body reads as "start here".
    pub(crate) fn begin_initial_junction_limiting(&mut self, slots: &[usize]) {
        for &slot in slots {
            let (Some(initialized), Some(value)) = (
                self.state_initialized.get_mut(slot),
                self.state_values.get_mut(slot),
            ) else {
                continue;
            };
            if !*initialized {
                *value = f64::NAN;
                *initialized = true;
            }
        }
    }

    /// Allocate state variables.
    pub fn allocate_states(&mut self, count: usize) {
        self.state_values.resize(count, 0.0);
        self.state_values_prev.resize(count, 0.0);
        self.state_values_older.resize(count, 0.0);
        self.state_derivatives.resize(count, 0.0);
        self.state_derivatives_prev.resize(count, 0.0);
        self.state_initialized.resize(count, false);
        self.state_candidate_valid.resize(count, 0);
        self.state_older_candidate.resize(count, 0.0);
    }

    /// Allocate delay buffers used by `absdelay(...)`.
    pub fn allocate_delay_buffers(&mut self, count: usize) {
        self.delay_buffers.resize_with(count, DelayBuffer::default);
    }

    /// Allocate transition filters used by `transition(...)`.
    pub fn allocate_transition_filters(&mut self, count: usize) {
        self.transition_filters
            .resize_with(count, TransitionFilter::default);
    }

    /// Allocate slew filters used by `slew(...)`.
    pub fn allocate_slew_filters(&mut self, count: usize) {
        self.slew_filters.resize_with(count, SlewFilter::default);
    }

    /// Allocate cross detectors used by `cross(...)`.
    pub fn allocate_cross_detectors(&mut self, count: usize) {
        self.cross_detectors
            .resize_with(count, CrossDetector::default);
    }

    /// Clear cached branch current values.
    pub fn clear_currents(&mut self) {
        self.currents.clear();
        self.terminal_pair_currents.fill(f64::NAN);
    }

    /// Prepare fixed-index contribution storage for a fused evaluation pass.
    ///
    /// Unlike [`Self::clear_currents`], this preserves the allocation and
    /// establishes the final logical length up front so native code can write
    /// values by contribution index. Terminal-pair probes are invalidated for
    /// the new pass exactly as they are on the scalar path.
    #[cfg(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32")))]
    pub(crate) fn prepare_indexed_currents(&mut self, count: usize) {
        if self.currents.len() != count {
            self.currents.resize(count, 0.0);
        } else {
            self.currents.fill(0.0);
        }
        self.terminal_pair_currents.fill(f64::NAN);
    }

    /// Set branch current from `pos` to `neg`.
    ///
    /// Also populates the reverse direction with opposite sign.
    pub fn set_branch_current(&mut self, pos: usize, neg: usize, value: f64) {
        let n = self.voltages.len();
        let Some(idx) = terminal_pair_current_index(pos, neg, n) else {
            return;
        };
        let len = terminal_pair_current_storage_len(n);
        if self.terminal_pair_currents.len() != len {
            self.terminal_pair_currents.resize(len, f64::NAN);
        }

        self.terminal_pair_currents[idx] = value;

        if pos != neg
            && let Some(reverse_idx) = terminal_pair_current_index(neg, pos, n)
        {
            self.terminal_pair_currents[reverse_idx] = -value;
        }
    }

    /// Get the voltage difference between two nodes in the unified node
    /// space (terminals first, then internal nodes; `GROUND_NODE` is the
    /// global reference node).
    #[inline]
    pub fn voltage(&self, pos: usize, neg: usize) -> f64 {
        self.try_voltage(pos, neg).unwrap_or(0.0)
    }

    /// Checked voltage difference between two unified node indexes.
    #[inline]
    pub fn try_voltage(&self, pos: usize, neg: usize) -> Result<f64, VmError> {
        Ok(self.try_node_potential(pos)? - self.try_node_potential(neg)?)
    }

    /// Checked potential of a unified node index against the global reference.
    #[inline]
    pub fn try_node_potential(&self, node: usize) -> Result<f64, VmError> {
        if node == crate::expr_converter::GROUND_NODE {
            return Ok(0.0);
        }
        let num_terminals = self.voltages.len();
        if node < num_terminals {
            Ok(self.voltages[node])
        } else {
            self.internal_voltages
                .get(node - num_terminals)
                .copied()
                .ok_or(VmError::InvalidInstruction("missing node voltage slot"))
        }
    }

    /// Get current between terminals.
    #[inline]
    pub fn current(&self, pos: usize, neg: usize) -> f64 {
        self.try_current(pos, neg).unwrap_or(0.0)
    }

    /// Get a previously stamped terminal-pair current.
    ///
    /// `I(pos, neg)` can only read an exact terminal-pair current that was
    /// already produced by a contribution in the same evaluation context.
    /// Falling back to another branch current aliases unrelated equations and
    /// corrupts the model numerics, so missing probes are reported explicitly.
    #[inline]
    pub fn try_current(&self, pos: usize, neg: usize) -> Result<f64, VmError> {
        let n = self.voltages.len();
        if let Some(idx) = terminal_pair_current_index(pos, neg, n) {
            if idx < self.terminal_pair_currents.len() {
                let value = self.terminal_pair_currents[idx];
                if value.is_finite() {
                    return Ok(value);
                }
            }
        }
        Err(VmError::InvalidInstruction(
            "missing terminal-pair current slot",
        ))
    }

    /// Get pointer to the terminal-pair current lookup buffer.
    #[inline]
    pub fn terminal_pair_currents_ptr(&self) -> *const f64 {
        self.terminal_pair_currents.as_ptr()
    }

    /// Get length of the terminal-pair current lookup buffer.
    #[inline]
    pub fn terminal_pair_currents_len(&self) -> usize {
        self.terminal_pair_currents.len()
    }

    /// Get number of terminals in this context.
    #[inline]
    pub fn terminal_count(&self) -> usize {
        self.voltages.len()
    }

    /// Whether a terminal was explicitly connected on this instance.
    #[inline]
    pub fn port_connected(&self, terminal: usize) -> bool {
        self.port_connected.get(terminal).copied().unwrap_or(0) != 0
    }

    /// Read a required simulator parameter with an actionable missing-value error.
    #[inline]
    pub fn simparam(
        &self,
        parameter: rspice_veriloga_runtime::SimulationParameter,
    ) -> Result<f64, super::VmError> {
        self.simulation_parameters
            .get_parameter(parameter)
            .ok_or_else(|| {
                super::VmError::InvalidRuntimeConfiguration(format!(
                    "simulation parameter '{}' is unavailable and has no fallback",
                    parameter.name()
                ))
            })
    }

    /// Get thermal voltage kT/q, with the k/q the run's dialect gives
    /// Verilog-A.
    #[inline]
    pub fn vt(&self) -> f64 {
        self.temperature * self.thermal_voltage_per_kelvin
    }

    /// Set a parameter value.
    pub fn set_param(&mut self, index: usize, value: f64) {
        self.numerical_evaluation_valid = false;
        if self
            .parameters
            .get(index)
            .is_some_and(|previous| *previous != value)
        {
            self.analysis_initialized = false;
        }
        if index >= self.parameters.len() {
            self.parameters.resize(index + 1, 0.0);
        }
        self.parameters[index] = value;
    }

    /// Mark a parameter as explicitly given by the instance.
    pub fn mark_param_given(&mut self, index: usize) {
        self.numerical_evaluation_valid = false;
        if index >= self.param_given.len() {
            self.param_given.resize(index + 1, 0);
        }
        if self.param_given[index] == 0 {
            self.analysis_initialized = false;
        }
        self.param_given[index] = 1;
    }

    /// Whether a parameter was explicitly given by the instance.
    #[inline]
    pub fn is_param_given(&self, index: usize) -> bool {
        self.param_given.get(index).copied().unwrap_or(0) != 0
    }

    /// Sample a discrete-owned input without restarting analog initialization.
    pub(crate) fn sample_discrete_state(
        &mut self,
        index: usize,
        value: f64,
    ) -> Result<(), VmError> {
        let position = self.event_slots.state.binary_search(&index).map_err(|_| {
            VmError::InvalidRuntimeConfiguration(format!(
                "variable slot {index} is not transactional state"
            ))
        })?;
        if !value.is_finite() {
            return Err(VmError::InvalidRuntimeConfiguration(format!(
                "discrete state slot {index} is not finite"
            )));
        }
        self.accepted_event_variables[position] = value;
        self.variables.write_evaluated(index, value);
        self.numerical_evaluation_valid = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        INTEGRATION_CANDIDATE_IDLE, INTEGRATION_CANDIDATE_VALID, IntegrationCoefficients,
        IntegrationRules, VerilogAEvaluationMode, VmContext, VmError,
    };
    use crate::laplace::StateSpaceFilter;
    use crate::timing_contract::SlewRateMagnitudes;
    use crate::zfilter::ZiFilter;
    use rspice_veriloga_runtime::idtmod_wrapped_value;
    use rspice_veriloga_runtime::{
        AnalogEffectJournal, AnalogEffectLimits, AnalogTaskArgument, AnalogTaskInvocation,
        AnalogTaskKind,
    };

    #[test]
    fn timer_trials_reuse_storage_for_large_modules() {
        let mut source = VmContext::default();
        source.timer_firings.configure(129);
        source.timer_firings.live_enables = Some(std::sync::Arc::new(vec![true; 129]));
        let mut trial = VmContext::default();
        trial.clone_from(&source);
        let extra = trial.timer_firings.extra.as_ptr();
        for n in [42, 0, 1] {
            source.timer_firings.extra[1] = n;
            trial.clone_from(&source);
            assert_eq!(trial.timer_firings.extra.as_ptr(), extra);
            assert_eq!(trial.timer_firings.extra[1], n);
            assert!(std::sync::Arc::ptr_eq(
                trial.timer_firings.live_enables.as_ref().unwrap(),
                source.timer_firings.live_enables.as_ref().unwrap()
            ));
        }
        trial.clone_from(&VmContext::default());
        assert!(trial.timer_firings.live_enables.is_none());
        assert!(trial.timer_firings.extra.is_empty());
    }

    fn task_call(site: u32, value: i64) -> AnalogTaskInvocation {
        AnalogTaskInvocation {
            kind: AnalogTaskKind::Display,
            site,
            time: 0.0,
            arguments: Box::new([AnalogTaskArgument::Integer(value)]),
        }
    }

    fn stage_task(context: &mut VmContext, site: u32, value: i64) -> Result<(), VmError> {
        context.record_analog_task(
            AnalogTaskKind::Display,
            site,
            Box::new([AnalogTaskArgument::Integer(value)]),
        )
    }

    #[test]
    fn event_derivatives_reset_at_numerical_entry_and_survive_observation() {
        let mut context = VmContext::new(1);
        context.variables = vec![3.0, 7.0, 11.0].into();
        context.configure_event_state_variables(&[0]).unwrap();
        context.configure_evaluation_inputs(&[], &[], &[1]).unwrap();
        for invalid in [&[0][..], &[3], &[1, 1], &[2, 1]] {
            assert!(
                context
                    .configure_evaluation_inputs(&[], &[], invalid)
                    .is_err()
            );
        }
        assert!(
            context
                .configure_evaluation_inputs(&[], &[1], &[1])
                .is_err()
        );
        context.begin_stateful_evaluation();
        assert_eq!(*context.variables, [3.0, 0.0, 11.0]);
        context.variables[0] = 5.0;
        context.variables[1] = 2.0;
        context.begin_stateful_observation();
        context.prepare_procedural_replay();
        assert_eq!(*context.variables, [5.0, 2.0, 11.0]);
        context.advance_state().unwrap();
        context.begin_stateful_evaluation();
        assert_eq!(*context.variables, [5.0, 0.0, 11.0]);
    }

    #[test]
    fn evaluation_input_derivatives_reset_only_at_numerical_entry() {
        let mut context = VmContext::new(1);
        context.variables = vec![3.0, 7.0, 11.0].into();
        context.configure_event_state_variables(&[0]).unwrap();
        context
            .configure_evaluation_inputs(&[0], &[1], &[])
            .unwrap();
        for invalid in [&[0][..], &[3], &[1, 1], &[2, 1]] {
            assert!(
                context
                    .configure_evaluation_inputs(&[0], invalid, &[])
                    .is_err()
            );
        }
        context.begin_stateful_evaluation_with_tasks(false);
        assert_eq!(*context.variables, [3.0, 0.0, 11.0]);
        context.variables[0] = 5.0;
        context.variables[1] = 2.0;
        context.begin_stateful_observation();
        assert_eq!(*context.variables, [5.0, 2.0, 11.0]);
        context.prepare_procedural_replay();
        assert_eq!(*context.variables, [3.0, 0.0, 11.0]);
        context.variables[0] = 5.0;
        context.advance_state().unwrap();
        context.begin_stateful_evaluation_with_tasks(false);
        assert_eq!(*context.variables, [5.0, 0.0, 11.0]);
        context.variables.truncate(1);
        assert!(context.validate_event_state_layout().is_err());
    }

    #[test]
    fn analog_task_delivery_retains_its_execution_time() {
        let mut context = VmContext::new(2);
        context.time = 1.0;
        stage_task(&mut context, 0, 1).unwrap();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        context.time = 2.0;
        stage_task(&mut context, 0, 2).unwrap();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        let delivered = context.drain_accepted_analog_tasks().collect::<Vec<_>>();
        assert_eq!(
            delivered.iter().map(|call| call.time).collect::<Vec<_>>(),
            [1.0, 2.0]
        );
    }

    #[test]
    fn analog_tasks_follow_the_vm_candidate_and_acceptance_lifecycle() {
        let mut context = VmContext::new(2);
        context.begin_stateful_evaluation();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert!(
            context.analog_effects.is_none(),
            "numerical models allocate no journal"
        );

        stage_task(&mut context, 0, 1).unwrap();
        assert_eq!(context.drain_accepted_analog_tasks().count(), 0);
        context.begin_stateful_evaluation();
        stage_task(&mut context, 1, 2).unwrap();
        stage_task(&mut context, 1, 3).unwrap();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert_eq!(
            context.drain_accepted_analog_tasks().collect::<Vec<_>>(),
            [task_call(1, 2), task_call(1, 3)]
        );
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert_eq!(context.drain_accepted_analog_tasks().count(), 0);
    }

    #[test]
    fn analog_task_resource_failure_prevents_state_acceptance() {
        let mut context = VmContext::new(2);
        context.analog_effects = Some(Box::new(AnalogEffectJournal::with_limits(
            AnalogEffectLimits {
                calls: 1,
                argument_bytes: 1024,
            },
        )));
        stage_task(&mut context, 0, 1).unwrap();
        assert!(matches!(
            stage_task(&mut context, 0, 2),
            Err(VmError::AnalogTask(_))
        ));
        assert!(matches!(
            context.validate_advance_state(),
            Err(VmError::AnalogTask(_))
        ));
        assert_eq!(context.drain_accepted_analog_tasks().count(), 0);
        context.begin_stateful_evaluation();
        stage_task(&mut context, 0, 3).unwrap();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert_eq!(
            context.drain_accepted_analog_tasks().collect::<Vec<_>>(),
            [task_call(0, 3)]
        );
    }

    #[test]
    fn analog_task_checkpoints_require_delivery_and_never_replay_output() {
        let mut context = VmContext::new(2);
        stage_task(&mut context, 0, 1).unwrap();
        assert!(matches!(
            context.accepted_checkpoint(),
            Err(VmError::AnalogTask(_))
        ));
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert!(matches!(
            context.accepted_checkpoint(),
            Err(VmError::AnalogTask(_))
        ));
        assert_eq!(context.drain_accepted_analog_tasks().count(), 1);
        let checkpoint = context.accepted_checkpoint().unwrap();
        stage_task(&mut context, 1, 2).unwrap();
        context.restore_accepted_checkpoint(&checkpoint);
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert_eq!(context.drain_accepted_analog_tasks().count(), 0);
        stage_task(&mut context, 2, 3).unwrap();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        stage_task(&mut context, 3, 4).unwrap();
        context.reset_analysis_state();
        context.validate_advance_state().unwrap();
        context.apply_validated_advance_state();
        assert_eq!(context.drain_accepted_analog_tasks().count(), 0);
    }

    fn slew_rates(rise: f64, fall: f64) -> SlewRateMagnitudes {
        SlewRateMagnitudes { rise, fall }
    }

    #[test]
    fn integration_coefficients_validate_supported_rules_and_tiny_scales() {
        let valid = [
            IntegrationCoefficients::inactive(),
            IntegrationCoefficients::backward_euler(0.25).expect("a representable interval"),
            IntegrationCoefficients {
                active: true,
                derivative_scale: 2.0,
                previous_value_scale: 2.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 1.0,
            },
            IntegrationCoefficients {
                active: true,
                derivative_scale: 1.5,
                previous_value_scale: 2.0,
                older_value_scale: -0.5,
                previous_derivative_scale: 0.0,
            },
            IntegrationCoefficients {
                active: true,
                derivative_scale: 2.5,
                previous_value_scale: 10.0 / 3.0,
                older_value_scale: -5.0 / 6.0,
                previous_derivative_scale: 0.0,
            },
            IntegrationCoefficients {
                active: true,
                derivative_scale: f64::MIN_POSITIVE,
                previous_value_scale: f64::MIN_POSITIVE,
                older_value_scale: 0.0,
                previous_derivative_scale: 0.0,
            },
            IntegrationCoefficients {
                active: true,
                derivative_scale: f64::from_bits(1),
                previous_value_scale: f64::from_bits(1),
                older_value_scale: 0.0,
                previous_derivative_scale: 0.0,
            },
        ];

        for coefficients in valid {
            coefficients
                .validate()
                .unwrap_or_else(|error| panic!("valid coefficients {coefficients:?}: {error}"));
        }
    }

    #[test]
    fn integration_coefficients_reject_catastrophic_history_cancellation() {
        let coefficients = IntegrationCoefficients {
            active: true,
            derivative_scale: 1.0,
            previous_value_scale: f64::MAX,
            older_value_scale: -f64::MAX,
            previous_derivative_scale: 0.0,
        };

        assert!(matches!(
            coefficients.validate(),
            Err(VmError::InvalidRuntimeConfiguration(message))
                if message.contains("must sum to the derivative scale")
        ));

        let overflowing_sum = IntegrationCoefficients {
            active: true,
            derivative_scale: f64::MAX,
            previous_value_scale: f64::MAX,
            older_value_scale: f64::MAX,
            previous_derivative_scale: 0.0,
        };
        assert!(matches!(
            overflowing_sum.validate(),
            Err(VmError::InvalidRuntimeConfiguration(message))
                if message.contains("must sum to the derivative scale")
        ));
    }

    #[test]
    fn prepared_integration_rejects_invalid_rules_and_intervals() {
        let active = IntegrationCoefficients::backward_euler(0.25).unwrap();
        let inactive = IntegrationCoefficients::inactive();
        let malformed = IntegrationCoefficients {
            derivative_scale: f64::NAN,
            ..active
        };
        for (ddt, state) in [
            (active, malformed),
            (malformed, active),
            (inactive, active),
            (active, inactive),
        ] {
            assert!(IntegrationRules::new(ddt, state).is_err());
        }
        let rules = IntegrationRules::new(active, active).unwrap();
        for dt in [f64::NAN, f64::INFINITY, -0.25, 1.0e-21] {
            let mut context = VmContext::with_states(0, 1);
            assert_eq!(
                rules.for_timestep(dt).unwrap_err(),
                context.try_set_timestep(dt).unwrap_err()
            );
        }
        assert!(rules.for_timestep(0.0).is_err());
        let dc = IntegrationRules::new(inactive, inactive).unwrap();
        assert!(dc.for_timestep(0.25).is_err());
        assert!(dc.for_timestep(0.0).is_ok());
    }

    #[test]
    fn prepared_integration_promotes_dc_then_invalidates_repeated_non_euler_trials() {
        // Doubled BE for ddt, trapezoidal for internal states at dt=0.5.
        let derivative = IntegrationCoefficients::backward_euler(0.25).unwrap();
        let state = IntegrationCoefficients {
            previous_derivative_scale: 1.0,
            ..derivative
        };
        let step = IntegrationRules::new(derivative, state)
            .unwrap()
            .for_timestep(0.5)
            .unwrap();
        for bias in [3.0, -2.0] {
            let mut context = VmContext::with_states(0, 1);
            context.state_values[0] = bias;
            context.state_derivatives[0] = 5.0;
            context.state_candidate_valid[0] = INTEGRATION_CANDIDATE_VALID;
            context.apply_integration_step(&step);
            assert_eq!(context.timestep(), 0.5);
            assert_eq!(context.integration_coefficients(), derivative);
            assert_eq!(context.state_integration_coefficients(), state);
            assert_eq!(context.state_values_prev[0], bias);
            assert_eq!(context.state_values_older[0], bias);
            assert!(context.state_initialized[0]);

            context.state_values[0] = 7.0;
            context.state_derivatives[0] = 11.0;
            context.state_candidate_valid[0] = INTEGRATION_CANDIDATE_VALID;
            context.numerical_evaluation_valid = true;
            context.apply_integration_step(&step);
            assert_eq!(context.state_candidate_valid[0], INTEGRATION_CANDIDATE_IDLE);
            assert_eq!(context.state_values[0], bias);
            assert_eq!(context.state_derivatives[0], 5.0);
            assert!(!context.numerical_evaluation_valid);
            assert_eq!(context.state_integration_coefficients(), state);
        }
    }

    /// Between steps the two transitions of a step, to backward Euler and to
    /// its rules, are made at once.
    #[test]
    fn a_step_of_a_running_integration_leaves_what_its_two_transitions_leave() {
        let euler = |dt| IntegrationCoefficients::backward_euler(dt).unwrap();
        let trapezoidal = |dt| IntegrationCoefficients {
            derivative_scale: 2.0 / dt,
            previous_value_scale: 2.0 / dt,
            previous_derivative_scale: 1.0,
            ..euler(dt)
        };
        let mut at_once = VmContext::with_states(0, 3);
        for (dt, derivative, state) in [
            (0.5, euler(0.5), euler(0.5)),
            (0.5, euler(0.5), euler(0.5)),
            (0.5, trapezoidal(0.5), trapezoidal(0.5)),
            (0.5, trapezoidal(0.5), trapezoidal(0.5)),
            (0.5, euler(0.5), trapezoidal(0.5)),
            (0.25, euler(0.25), trapezoidal(0.25)),
            (0.25, trapezoidal(0.25), euler(0.25)),
            (0.25, euler(0.25), euler(0.25)),
        ] {
            let step = IntegrationRules::new(derivative, state)
                .unwrap()
                .for_timestep(dt)
                .unwrap();
            at_once.state_candidate_valid = vec![
                INTEGRATION_CANDIDATE_VALID,
                INTEGRATION_CANDIDATE_IDLE,
                super::INTEGRATION_CANDIDATE_NONE,
            ];
            at_once.state_values[0] += dt;
            at_once.state_derivatives[0] -= dt;
            at_once.numerical_evaluation_valid = true;
            let mut by_two = at_once.clone();
            by_two.numerical_evaluation_valid = false;
            by_two.apply_timestep(step.dt, step.backward_euler);
            by_two.apply_integration_coefficients(step.rules.derivative, step.rules.state);
            at_once.apply_integration_step(&step);
            assert_eq!(format!("{at_once:?}"), format!("{by_two:?}"));
        }
    }

    #[test]
    fn distinct_integration_rules_validate_and_invalidate_as_one_update() {
        let mut context = VmContext::with_states(0, 1);
        let derivative = IntegrationCoefficients::backward_euler(0.25).unwrap();
        let state = IntegrationCoefficients {
            previous_derivative_scale: 1.0,
            ..derivative
        };
        context
            .try_set_integration_rules(derivative, state)
            .unwrap();
        context.state_values[0] = 7.0;
        context.state_values_prev[0] = 3.0;
        context.state_initialized[0] = true;
        context.state_candidate_valid[0] = INTEGRATION_CANDIDATE_VALID;
        context.numerical_evaluation_valid = true;
        let before = format!("{context:?}");
        let invalid = IntegrationCoefficients {
            derivative_scale: f64::NAN,
            ..state
        };
        for (ddt, integral) in [
            (derivative, invalid),
            (invalid, state),
            (derivative, IntegrationCoefficients::inactive()),
            (IntegrationCoefficients::inactive(), state),
        ] {
            assert!(context.try_set_integration_rules(ddt, integral).is_err());
            assert_eq!(format!("{context:?}"), before);
        }
        // Changing only the internal-state rule invalidates its old candidate.
        let be = IntegrationCoefficients::backward_euler(0.5).unwrap();
        context.try_set_integration_rules(derivative, be).unwrap();
        assert_eq!(context.integration_coefficients(), derivative);
        assert_eq!(context.state_integration_coefficients(), be);
        assert!(!context.numerical_evaluation_valid);
        assert_eq!(
            context.state_candidate_valid,
            vec![super::INTEGRATION_CANDIDATE_IDLE]
        );
        assert_eq!(context.state_values, vec![3.0]);
        // Existing APIs select the same rule for both families.
        context
            .try_set_integration_coefficients(derivative)
            .unwrap();
        assert_eq!(context.state_integration_coefficients(), derivative);
        context.try_set_timestep(0.5).unwrap();
        assert_eq!(context.integration_coefficients(), be);
        assert_eq!(context.state_integration_coefficients(), be);
    }

    #[test]
    fn rejected_integration_updates_do_not_mutate_runtime_state() {
        let mut context = VmContext::with_states(0, 1);
        context.try_set_timestep(0.25).unwrap();
        context.state_values[0] = 7.0;
        context.state_values_prev[0] = 3.0;
        context.state_values_older[0] = 2.0;
        context.state_derivatives[0] = 11.0;
        context.state_derivatives_prev[0] = 5.0;
        context.state_initialized[0] = true;
        context.state_candidate_valid[0] = INTEGRATION_CANDIDATE_VALID;
        context.state_older_candidate[0] = 13.0;

        let before = context.clone();
        let nonaffine = IntegrationCoefficients {
            active: true,
            derivative_scale: 1.0,
            previous_value_scale: 2.0,
            older_value_scale: 0.0,
            previous_derivative_scale: 0.0,
        };
        assert!(context.try_set_integration_coefficients(nonaffine).is_err());
        assert_eq!(context.integration, before.integration);
        assert_eq!(context.state_values, before.state_values);
        assert_eq!(context.state_values_prev, before.state_values_prev);
        assert_eq!(context.state_values_older, before.state_values_older);
        assert_eq!(context.state_derivatives, before.state_derivatives);
        assert_eq!(
            context.state_derivatives_prev,
            before.state_derivatives_prev
        );
        assert_eq!(context.state_initialized, before.state_initialized);
        assert_eq!(context.state_candidate_valid, before.state_candidate_valid);
        assert_eq!(context.state_older_candidate, before.state_older_candidate);

        // 1e-21 is not malformed: it is a positive finite interval a
        // picosecond locked grid can genuinely prescribe, and the companion
        // rule cannot build `1/dt` from it. It refuses here for the same reason
        // the other three, and like the malformed ones it refuses before
        // anything is mutated.
        for invalid_timestep in [f64::NAN, f64::INFINITY, -1.0, 1.0e-21] {
            assert!(context.try_set_timestep(invalid_timestep).is_err());
            assert_eq!(context.timestep().to_bits(), before.timestep().to_bits());
            assert_eq!(context.integration, before.integration);
            assert_eq!(context.state_candidate_valid, before.state_candidate_valid);
            assert_eq!(context.state_older_candidate, before.state_older_candidate);
        }
    }

    /// The VM preserves the shared constructor's static convention and boundary.
    #[test]
    fn a_zero_interval_is_static_and_a_sub_floor_one_is_refused() {
        let floor = rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR;

        assert_eq!(
            IntegrationCoefficients::backward_euler(0.0)
                .expect("a zero interval is the static convention, not a refusal"),
            IntegrationCoefficients::inactive()
        );

        let refusal = IntegrationCoefficients::backward_euler(1.0e-21)
            .expect_err("a non-zero interval below the floor cannot be integrated");
        assert_eq!(refusal.timestep, 1.0e-21);
        assert_eq!(refusal.floor, floor);
        let text = refusal.to_string();
        assert!(
            text.contains(&format!("{:.16e}s", 1.0e-21))
                && text.contains(&format!("needs at least {floor:.16e}s")),
            "the refusal names both the interval and the floor: {text}"
        );

        assert!(IntegrationCoefficients::backward_euler(floor.next_down()).is_err());
        for timestep in [floor, floor.next_up()] {
            let coefficients = IntegrationCoefficients::backward_euler(timestep)
                .expect("the minimum supported interval is inclusive");
            assert!(coefficients.active);
            coefficients
                .validate()
                .expect("the rule preserves constants");
        }
    }

    #[test]
    fn limiter_mode_defaults_are_analysis_safe() {
        assert_eq!(
            VerilogAEvaluationMode::default_for_analysis(0),
            VerilogAEvaluationMode::NewtonLimited
        );
        assert_eq!(
            VerilogAEvaluationMode::default_for_analysis(2),
            VerilogAEvaluationMode::NewtonLimited
        );
        assert_eq!(
            VerilogAEvaluationMode::default_for_analysis(4),
            VerilogAEvaluationMode::NewtonLimited
        );
        assert_eq!(
            VerilogAEvaluationMode::default_for_analysis(1),
            VerilogAEvaluationMode::SmallSignal
        );
        assert_eq!(
            VerilogAEvaluationMode::default_for_analysis(3),
            VerilogAEvaluationMode::SmallSignal
        );
        assert!(VerilogAEvaluationMode::NewtonLimited.limiting_enabled());
        assert!(!VerilogAEvaluationMode::StaticProbe.limiting_enabled());
        assert!(!VerilogAEvaluationMode::SmallSignal.limiting_enabled());
    }

    #[test]
    fn fresh_analysis_reset_clears_every_dynamic_pool_and_preserves_configuration() {
        let mut context = VmContext::with_states(2, 2);
        context.voltages = vec![1.0, -2.0];
        context.internal_voltages = vec![3.0];
        context.parameters = vec![4.0].into();
        context.param_given = vec![1].into();
        context.port_connected = vec![1, 0].into();
        context.temperature = 325.0;
        context.multiplicity = 7.0;
        context.branch_current_values = vec![8.0];
        context.variables = vec![9.0, -10.0].into();
        context.time = 1.0;
        context.try_set_timestep(0.25).unwrap();
        context.analysis_type = 1;
        context.evaluation_mode = VerilogAEvaluationMode::SmallSignal;
        context.limiter_active = 1;
        context.analysis_initial_step = true;
        context.analysis_final_step = true;
        context.state_values = vec![11.0, 12.0];
        context.state_values_prev = vec![13.0, 14.0];
        context.state_values_older = vec![15.0, 16.0];
        context.state_derivatives = vec![17.0, 18.0];
        context.state_derivatives_prev = vec![19.0, 20.0];
        context.state_initialized = vec![true, true];
        context.state_candidate_valid = vec![1, 2];
        context.state_older_candidate = vec![1.0, -2.0];
        context.currents = vec![21.0];
        context.set_branch_current(0, 1, 22.0);
        context.request_timer_event(2.0);

        context.allocate_delay_buffers(1);
        context.delay_buffers[0].eval(0.0, 1.0, 0.25, None).unwrap();
        context.delay_buffers[0].commit().unwrap();
        context.delay_buffers[0].eval(1.0, 2.0, 0.25, None).unwrap();
        let delay_capacity = context.delay_buffers[0].allocation_capacity();

        context.allocate_transition_filters(1);
        context.transition_filters[0]
            .eval(1.0, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        context.transition_filters[0].commit();
        context.transition_filters[0]
            .eval(2.0, 0.5, 0.0, 1.0, 1.0)
            .unwrap();

        context.allocate_slew_filters(1);
        context.slew_filters[0].eval(1.0, 1.0, slew_rates(0.5, 0.5));
        context.slew_filters[0].commit();
        context.slew_filters[0].eval(2.0, 1.5, slew_rates(0.5, 0.5));

        context.allocate_cross_detectors(1);
        context.cross_detectors[0].eval(-1.0, 0.0, 0).unwrap();
        context.cross_detectors[0].commit();
        context.cross_detectors[0].eval(1.0, 1.0, 0).unwrap();

        let mut laplace = StateSpaceFilter::integrator(1.0).unwrap();
        laplace.step(2.0, 0.25).unwrap();
        laplace.commit();
        laplace.step(3.0, 0.25).unwrap();
        let laplace_response = laplace.frequency_response(123.0).unwrap();
        context.laplace_filters.push(laplace);

        let mut zi = ZiFilter::new(vec![1.0, 0.5], vec![1.0, -0.25], 1.0).unwrap();
        zi.eval(2.0, 0.0, true).unwrap();
        zi.commit(0.0).unwrap();
        zi.eval(3.0, 0.5, true).unwrap();
        let zi_gain = zi.dc_gain().unwrap();
        context.zi_filters.push(zi);

        context.reset_analysis_state();

        assert_eq!(context.voltages, vec![1.0, -2.0]);
        assert_eq!(context.internal_voltages, vec![3.0]);
        assert_eq!(*context.parameters, vec![4.0]);
        assert_eq!(*context.param_given, vec![1]);
        assert_eq!(*context.port_connected, vec![1, 0]);
        assert_eq!(context.temperature, 325.0);
        assert_eq!(context.multiplicity, 7.0);
        assert_eq!(context.branch_current_values, vec![8.0]);
        assert_eq!(context.analysis_type, 1);
        assert_eq!(context.evaluation_mode, VerilogAEvaluationMode::SmallSignal);

        assert_eq!(*context.variables, vec![0.0, 0.0]);
        assert_eq!(context.time, 0.0);
        assert_eq!(context.state_values, vec![0.0, 0.0]);
        assert_eq!(context.state_values_prev, vec![0.0, 0.0]);
        assert_eq!(context.state_values_older, vec![0.0, 0.0]);
        assert_eq!(context.state_derivatives, vec![0.0, 0.0]);
        assert_eq!(context.state_derivatives_prev, vec![0.0, 0.0]);
        assert_eq!(context.state_initialized, vec![false, false]);
        assert_eq!(context.state_candidate_valid, vec![0, 0]);
        assert_eq!(context.state_older_candidate, vec![0.0, 0.0]);
        assert_eq!(context.timestep(), 0.0);
        assert_eq!(
            context.integration_coefficients(),
            IntegrationCoefficients::inactive()
        );
        assert!(context.currents.is_empty());
        assert!(context.try_current(0, 1).is_err());
        assert_eq!(context.limiter_active, 0);
        assert!(!context.analysis_initial_step);
        assert!(!context.analysis_final_step);
        assert_eq!(context.timer_event_step_bound(), None);
        assert_eq!(context.zi_filter_step_bound().unwrap(), None);

        assert_eq!(
            context.delay_buffers[0].allocation_capacity(),
            delay_capacity
        );
        assert_eq!(context.delay_buffers[0].accepted_sample_count(), 0);
        assert_eq!(
            context.laplace_filters[0]
                .frequency_response(123.0)
                .unwrap(),
            laplace_response,
            "reset must retain the compiled Laplace realization"
        );
        assert_eq!(context.zi_filters[0].dc_gain().unwrap(), zi_gain);
        assert!(
            !context.zi_filters[0].definition_is_frozen(),
            "analysis-specific Zi arguments must be frozen again"
        );

        let reset = context
            .accepted_checkpoint()
            .expect("reset must remove every in-flight operator candidate");
        assert!(reset.delay_buffers[0].samples.is_empty());
        assert_eq!(reset.transition_filters[0].output, 0.0);
        assert!(!reset.transition_filters[0].initialized);
        assert!(reset.transition_filters[0].pending.is_empty());
        assert_eq!(reset.slew_filters[0].output, 0.0);
        assert_eq!(reset.slew_filters[0].prev_time, 0.0);
        assert!(!reset.cross_detectors[0].initialized);
        assert_eq!(reset.cross_detectors[0].last_crossing_time, -1.0);
        assert!(
            reset.laplace_filters[0]
                .state
                .iter()
                .all(|value| *value == 0.0)
        );
        assert!(!reset.zi_filters[0].definition_frozen);
        assert!(
            reset.zi_filters[0]
                .x_hist
                .iter()
                .chain(&reset.zi_filters[0].y_hist)
                .all(|value| *value == 0.0)
        );
        assert_eq!(reset.zi_filters[0].accepted_time, None);
        assert_eq!(reset.timer_event_bound, None);
    }

    #[test]
    fn evaluation_state_inputs_remain_pinned_through_trials_acceptance_and_observation() {
        let mut context = VmContext {
            variables: vec![10.0, 20.0, 30.0].into(),
            ..VmContext::default()
        };
        context.configure_event_state_variables(&[0, 2]).unwrap();
        context.begin_initialization();
        context.variables[0] = 12.0;
        context.commit_initialization().unwrap();
        assert_eq!(context.evaluation_state_inputs(), &[12.0, 30.0]);

        for candidate in [15.0, 99.0, 17.0] {
            context.begin_stateful_evaluation();
            assert_eq!(context.variables[0], 12.0);
            assert_eq!(context.evaluation_state_inputs(), &[12.0, 30.0]);
            context.variables[0] = candidate;
            context.begin_stateful_observation();
            assert_eq!(context.variables[0], candidate);
            assert_eq!(context.evaluation_state_inputs(), &[12.0, 30.0]);
            context.discard_trial_candidate();
        }

        context.begin_stateful_evaluation();
        context.variables[0] = 25.0;
        context.advance_state().unwrap();
        assert_eq!(context.accepted_event_variables(), &[25.0, 30.0]);
        context.begin_stateful_observation();
        assert_eq!(context.evaluation_state_inputs(), &[12.0, 30.0]);
        let mut cloned = context.clone();
        cloned.begin_stateful_observation();
        assert_eq!(cloned.evaluation_state_inputs(), &[12.0, 30.0]);

        let checkpoint = context.accepted_checkpoint().unwrap();
        context.begin_stateful_evaluation();
        assert_eq!(context.evaluation_state_inputs(), &[25.0, 30.0]);
        context.variables[0] = 500.0;
        context.restore_accepted_checkpoint(&checkpoint);
        assert_eq!(context.variables[0], 25.0);
        assert_eq!(context.evaluation_state_inputs(), &[25.0, 30.0]);
        context.reset_analysis_state();
        assert_eq!(context.evaluation_state_inputs(), &[0.0, 0.0]);
    }

    #[test]
    fn event_variables_are_transactional_without_resetting_ordinary_variables() {
        let mut context = VmContext {
            variables: vec![10.0, 20.0, 30.0].into(),
            ..VmContext::default()
        };
        context
            .configure_event_state_variables(&[1])
            .expect("valid event-state layout configures");

        context.variables[0] = 11.0;
        context.variables[1] = 21.0;
        context.begin_stateful_evaluation();
        assert_eq!(*context.variables, vec![11.0, 20.0, 30.0]);

        context.variables[0] = 12.0;
        context.variables[1] = 22.0;
        context.advance_state().expect("candidate commits");

        context.variables[0] = 13.0;
        context.variables[1] = f64::NAN;
        let checkpoint = context
            .accepted_checkpoint()
            .expect("even an invalid speculative event value is excluded from a checkpoint");
        assert_eq!(
            checkpoint.variables,
            vec![13.0, 22.0, 30.0],
            "only event-controlled slots must be overlaid from accepted state"
        );

        context.begin_stateful_evaluation();
        assert_eq!(*context.variables, vec![13.0, 22.0, 30.0]);
    }

    #[test]
    fn event_variable_checkpoint_restore_rebuilds_the_committed_lane() {
        let mut source = VmContext {
            variables: vec![1.0, 2.0, 3.0].into(),
            ..VmContext::default()
        };
        source.configure_event_state_variables(&[0, 2]).unwrap();
        source.variables = vec![4.0, 5.0, 6.0].into();
        source.advance_state().unwrap();
        let checkpoint = source.accepted_checkpoint().unwrap();

        let mut restored = VmContext {
            variables: vec![0.0; 3].into(),
            ..VmContext::default()
        };
        restored.configure_event_state_variables(&[0, 2]).unwrap();
        restored.validate_accepted_checkpoint(&checkpoint).unwrap();
        restored.restore_accepted_checkpoint(&checkpoint);
        restored.variables[0] = 40.0;
        restored.variables[1] = 50.0;
        restored.variables[2] = 60.0;
        restored.begin_stateful_evaluation();

        assert_eq!(*restored.variables, vec![4.0, 50.0, 6.0]);
        restored.reset_analysis_state();
        assert_eq!(*restored.variables, vec![0.0; 3]);
        assert_eq!(restored.accepted_event_variables, vec![0.0; 2]);
    }

    #[test]
    fn malformed_event_variable_layout_is_rejected_without_mutation() {
        let mut context = VmContext {
            variables: vec![1.0, 2.0].into(),
            ..VmContext::default()
        };
        context.configure_event_state_variables(&[0]).unwrap();

        for indices in [&[1, 1][..], &[1, 0][..], &[2][..]] {
            let before = format!("{context:#?}");
            let error = context
                .configure_event_state_variables(indices)
                .expect_err("malformed event-state metadata must fail");
            assert!(
                error.to_string().contains("event-state variable"),
                "got: {error}"
            );
            assert_eq!(format!("{context:#?}"), before);
        }
    }

    #[test]
    fn idtmod_wrap_preserves_finite_phases_across_large_offsets() {
        let wrapped = idtmod_wrapped_value(1.2, 1.0, 0.0).unwrap();
        assert!((wrapped - 0.2).abs() <= f64::EPSILON);

        let raw = f64::MAX;
        let offset = -f64::MAX / 2.0;
        let wrapped = idtmod_wrapped_value(raw, f64::MAX, offset)
            .expect("finite operands remain reducible when raw-offset overflows");
        assert_eq!(wrapped.to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn idtmod_wrap_rejects_invalid_or_unrepresentable_intervals() {
        for modulus in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(
                idtmod_wrapped_value(0.0, modulus, 0.0)
                    .unwrap_err()
                    .contains("modulus")
            );
        }
        assert!(
            idtmod_wrapped_value(0.0, 1.0, f64::NAN)
                .unwrap_err()
                .contains("offset")
        );
        assert!(
            idtmod_wrapped_value(f64::MAX, 1.0, f64::MAX)
                .unwrap_err()
                .contains("interval")
        );
    }

    #[test]
    fn zi_multi_filter_commit_is_atomic_without_cloning_histories() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 0.0,
            zi_filters: vec![
                ZiFilter::new(vec![1.0], vec![1.0], 1.0).unwrap(),
                ZiFilter::new(vec![1.0], vec![1.0], 1.0).unwrap(),
            ],
            ..VmContext::default()
        };
        context.zi_filters[0].eval(2.0, 0.0, true).unwrap();
        context.zi_filters[1].eval(3.0, 0.0, true).unwrap();
        context.zi_filters[1].begin_evaluation();

        assert!(context.advance_state().is_err());
        let first_error = context.zi_filters[0]
            .eval(9.0, 0.5, true)
            .expect_err("first filter must not commit before second filter validation fails");
        assert!(first_error.to_string().contains("sample edge"));

        context.zi_filters[0].eval(2.0, 0.0, true).unwrap();
        context.zi_filters[1].eval(3.0, 0.0, true).unwrap();
        context.advance_state().unwrap();
        assert_eq!(context.zi_filters[0].eval(9.0, 0.5, true).unwrap(), 2.0);
        assert_eq!(context.zi_filters[1].eval(9.0, 0.5, true).unwrap(), 3.0);
    }

    #[test]
    fn final_pass_skip_discards_every_non_zi_candidate() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 1.0,
            ..VmContext::default()
        };
        context.allocate_delay_buffers(1);
        context.allocate_transition_filters(1);
        context.allocate_slew_filters(1);
        context.allocate_cross_detectors(1);
        context
            .laplace_filters
            .push(StateSpaceFilter::integrator(1.0).unwrap());

        context.delay_buffers[0].eval(0.0, 0.0, 0.25, None).unwrap();
        context.delay_buffers[0].commit().unwrap();

        context.begin_stateful_evaluation();
        context.delay_buffers[0].eval(1.0, 1.0, 0.25, None).unwrap();
        context.transition_filters[0]
            .eval(1.0, 1.0, 0.0, 0.0, 0.0)
            .unwrap();
        context.slew_filters[0].eval(1.0, 1.0, slew_rates(10.0, 10.0));
        context.cross_detectors[0].eval(-1.0, 1.0, 0).unwrap();
        context.laplace_filters[0].step(1.0, 0.25).unwrap();
        context.advance_state().unwrap();
        let accepted = context.accepted_checkpoint().unwrap();

        context.begin_stateful_evaluation();
        context.delay_buffers[0].eval(1.0, 9.0, 0.25, None).unwrap();
        context.transition_filters[0]
            .eval(9.0, 1.0, 0.0, 0.0, 0.0)
            .unwrap();
        context.slew_filters[0].eval(9.0, 1.0, slew_rates(10.0, 10.0));
        context.cross_detectors[0].eval(1.0, 1.0, 0).unwrap();
        context.laplace_filters[0].step(9.0, 0.25).unwrap();
        context.request_timer_event(2.0);

        // The final complete pass skips every operator. No candidate or event
        // constraint from the earlier pass may survive acceptance.
        context.begin_stateful_evaluation();
        context.advance_state().unwrap();
        assert_eq!(context.accepted_checkpoint().unwrap(), accepted);
        assert_eq!(context.timer_event_step_bound(), None);
    }

    #[test]
    fn failed_pool_validation_is_atomic_and_a_retry_starts_clean() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 1.0,
            ..VmContext::default()
        };
        context.allocate_delay_buffers(1);
        context.allocate_transition_filters(1);
        context.allocate_slew_filters(1);
        context.allocate_cross_detectors(1);
        context
            .laplace_filters
            .push(StateSpaceFilter::integrator(1.0).unwrap());

        context.delay_buffers[0].eval(0.0, 0.0, 0.25, None).unwrap();
        context.delay_buffers[0].commit().unwrap();

        context.begin_stateful_evaluation();
        context.delay_buffers[0].eval(1.0, 2.0, 0.25, None).unwrap();
        context.transition_filters[0]
            .eval(3.0, 0.5, 0.0, 1.0, 1.0)
            .unwrap();
        context.slew_filters[0].eval(4.0, 1.0, slew_rates(10.0, 10.0));
        context.cross_detectors[0].eval(1.0, 1.0, 0).unwrap();
        context.laplace_filters[0].step(5.0, 0.25).unwrap();

        let before = format!("{context:#?}");
        let error = context
            .advance_state()
            .expect_err("a transition candidate for another time must fail acceptance");
        assert!(error.to_string().contains("transition 0 commit failed"));
        assert_eq!(format!("{context:#?}"), before);

        // A failed-evaluation retry starts a new complete pass. Skipped slots
        // cannot commit the partial candidates produced by the failed pass.
        context.begin_stateful_evaluation();
        context.advance_state().unwrap();
        let accepted = context.accepted_checkpoint().unwrap();
        assert_eq!(accepted.delay_buffers[0].samples, vec![(0.0, 0.0)]);
        assert_eq!(accepted.transition_filters[0].output, 0.0);
        assert_eq!(accepted.slew_filters[0].output, 0.0);
        assert!(!accepted.cross_detectors[0].initialized);
        assert!(
            accepted.laplace_filters[0]
                .state
                .iter()
                .all(|value| *value == 0.0)
        );
    }

    #[test]
    fn duplicate_zi_acceptance_leaves_every_vm_history_unchanged() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 0.0,
            zi_filters: vec![ZiFilter::new(vec![1.0, 0.25], vec![1.0, -0.5], 1.0).unwrap()],
            ..VmContext::default()
        };
        context.zi_filters[0].eval(2.0, 0.0, true).unwrap();
        context.advance_state().unwrap();

        context.state_values = vec![11.0];
        context.state_values_prev = vec![22.0];
        context.state_values_older = vec![33.0];
        context.state_derivatives = vec![44.0];
        context.state_derivatives_prev = vec![55.0];
        context.state_initialized = vec![true];
        context.state_candidate_valid = vec![0];
        context.state_older_candidate = vec![0.0];

        context.allocate_delay_buffers(1);
        context.delay_buffers[0].eval(0.0, 0.0, 0.1, None).unwrap();
        context.delay_buffers[0].commit().unwrap();
        context.delay_buffers[0].eval(0.25, 4.0, 0.1, None).unwrap();
        context.allocate_transition_filters(1);
        context.transition_filters[0]
            .eval(3.0, 0.25, 0.0, 1.0, 1.0)
            .unwrap();
        context.allocate_slew_filters(1);
        context.slew_filters[0].eval(5.0, 0.25, slew_rates(1.0, 1.0));
        context.allocate_cross_detectors(1);
        context.cross_detectors[0].eval(1.0, 0.25, 0).unwrap();
        context
            .laplace_filters
            .push(crate::laplace::StateSpaceFilter::integrator(1.0).unwrap());
        context.laplace_filters[0].step(6.0, 0.25).unwrap();
        context.zi_filters[0].eval(9.0, 0.0, true).unwrap();

        let before = format!("{context:#?}");
        let error = context
            .advance_state()
            .expect_err("duplicate Zi acceptance must fail before any context commit");
        assert!(
            error.to_string().contains("already accepted"),
            "got: {error}"
        );
        assert_eq!(
            format!("{context:#?}"),
            before,
            "Zi, integration, delay, transition, slew, crossing, and Laplace histories must remain atomic"
        );
    }

    #[test]
    fn dormant_zi_slot_neither_schedules_nor_advances_placeholder_clock() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 0.0,
            zi_filters: vec![ZiFilter::new(vec![1.0], vec![1.0], 0.25).unwrap()],
            ..VmContext::default()
        };

        assert_eq!(context.zi_filter_step_bound().unwrap(), None);
        context.advance_state().unwrap();
        assert_eq!(context.zi_filter_step_bound().unwrap(), None);

        assert_eq!(
            context.zi_filters[0].eval(2.0, 0.0, true).unwrap(),
            2.0,
            "the dormant commit must leave the t=0 sample pending"
        );
        assert_eq!(context.zi_filter_step_bound().unwrap(), Some(0.25));
        context.advance_state().unwrap();
        assert_eq!(context.zi_filter_step_bound().unwrap(), Some(0.25));
    }

    #[test]
    fn accepted_checkpoint_refuses_every_speculative_operator_candidate() {
        let mut context = VmContext {
            time: 0.0,
            analysis_type: 2,
            ..VmContext::default()
        };
        context.allocate_delay_buffers(1);
        context.delay_buffers[0].eval(0.0, 1.0, 0.25, None).unwrap();
        let error = context
            .accepted_checkpoint()
            .expect_err("an in-flight delay candidate must block checkpoint capture");
        assert!(error.to_string().contains("in-flight Newton candidate"));

        context.delay_buffers[0].commit().unwrap();
        context.zi_filters = vec![ZiFilter::new(vec![1.0], vec![1.0], 1.0).unwrap()];
        context.zi_filters[0].eval(2.0, 0.0, true).unwrap();
        let error = context
            .accepted_checkpoint()
            .expect_err("an in-flight Zi candidate must block checkpoint capture");
        assert!(error.to_string().contains("in-flight Newton candidate"));
    }

    #[test]
    fn limiter_history_survives_queries_acceptance_and_checkpoint_restore() {
        let mut context = VmContext::with_states(0, 1);
        assert_eq!(context.limiter_previous(0, 2.0).unwrap(), 2.0);
        context.publish_limiter(0, 2.0, 2.0);
        assert_eq!(context.limiter_previous(0, 3.0).unwrap(), 3.0);
        context.begin_stateful_evaluation();
        context.publish_limiter(0, 4.0, 2.25);
        assert_eq!(context.limiter_previous(0, 4.0).unwrap(), 2.0);
        assert_eq!(context.clone().limiter_previous(0, 4.0).unwrap(), 2.0);
        context.advance_state().unwrap();
        assert_eq!(context.limiter_previous(0, 4.0).unwrap(), 2.0);
        let checkpoint = context.accepted_checkpoint().unwrap();
        let mut malformed = context.clone();
        malformed.state_values_prev.clear();
        assert!(
            malformed
                .accepted_checkpoint()
                .unwrap_err()
                .to_string()
                .contains("shape is inconsistent")
        );
        let mut malformed = context.clone();
        malformed.state_values[0] = f64::NAN;
        assert!(
            malformed
                .advance_state()
                .unwrap_err()
                .to_string()
                .contains("limiter state 0")
        );
        assert_eq!(malformed.state_values_prev, context.state_values_prev);
        let mut resumed = VmContext::with_states(0, 1);
        resumed.restore_accepted_checkpoint(&checkpoint);
        assert_eq!(resumed.limiter_previous(0, 4.0).unwrap(), 2.25);
        context.begin_stateful_evaluation();
        assert_eq!(context.limiter_previous(0, 4.0).unwrap(), 2.25);
        // An inactive/probe pass must retain the limiter's identity and value.
        context.begin_stateful_evaluation();
        assert_eq!(
            context.accepted_checkpoint().unwrap().state_values_prev,
            [2.25]
        );
        context.reset_analysis_state();
        assert_eq!(context.limiter_previous(0, 4.0).unwrap(), 4.0);
    }

    #[test]
    fn accepted_checkpoint_rejects_malformed_candidate_status_storage() {
        let mut context = VmContext::with_states(0, 1);
        context.state_candidate_valid.clear();
        let error = context
            .accepted_checkpoint()
            .expect_err("candidate-status shape mismatch must block checkpoint capture");
        assert!(error.to_string().contains("shape is inconsistent"));

        context.state_candidate_valid = vec![u8::MAX];
        let error = context
            .accepted_checkpoint()
            .expect_err("invalid candidate status must block checkpoint capture");
        assert!(error.to_string().contains("malformed"));
    }

    #[test]
    fn zi_iir_checkpoint_resume_is_bit_identical_between_and_on_sample_edges() {
        let mut original = VmContext {
            analysis_type: 2,
            zi_filters: vec![
                ZiFilter::new_with_timing(vec![0.5, 0.25], vec![1.0, -0.5], 1.0, 0.0).unwrap(),
            ],
            time: 0.0,
            ..VmContext::default()
        };
        original.zi_filters[0]
            .eval_with_transition(2.0, 0.0, true, 0.5)
            .unwrap();
        original.advance_state().unwrap();

        let between_checkpoint = original.accepted_checkpoint().unwrap();
        let mut resumed = VmContext {
            analysis_type: 2,
            zi_filters: vec![
                ZiFilter::new_with_timing(vec![0.5, 0.25], vec![1.0, -0.5], 1.0, 0.0).unwrap(),
            ],
            ..VmContext::default()
        };
        resumed
            .validate_accepted_checkpoint(&between_checkpoint)
            .unwrap();
        resumed.restore_accepted_checkpoint(&between_checkpoint);

        original.time = 0.25;
        resumed.time = 0.25;
        let original_between = original.zi_filters[0]
            .eval_with_transition(9.0, 0.25, true, 0.5)
            .unwrap();
        let resumed_between = resumed.zi_filters[0]
            .eval_with_transition(9.0, 0.25, true, 0.5)
            .unwrap();
        assert_eq!(original_between.to_bits(), resumed_between.to_bits());
        original.advance_state().unwrap();
        resumed.advance_state().unwrap();

        original.time = 1.0;
        resumed.time = 1.0;
        let original_edge = original.zi_filters[0]
            .eval_with_transition(4.0, 1.0, true, 0.5)
            .unwrap();
        let resumed_edge = resumed.zi_filters[0]
            .eval_with_transition(4.0, 1.0, true, 0.5)
            .unwrap();
        assert_eq!(original_edge.to_bits(), resumed_edge.to_bits());
        original.advance_state().unwrap();
        resumed.advance_state().unwrap();
        assert_eq!(
            original.accepted_checkpoint().unwrap(),
            resumed.accepted_checkpoint().unwrap()
        );
    }

    #[test]
    fn transition_ramp_and_sub_attosecond_bound_survive_accepted_snapshot() {
        let mut original = VmContext {
            analysis_type: 2,
            time: 0.0,
            ..VmContext::default()
        };
        original.allocate_transition_filters(1);
        original.transition_filters[0]
            .eval(1.0, 0.0, 0.0, 1.0, 1.0)
            .unwrap();
        original.advance_state().unwrap();
        original.zi_filters = vec![ZiFilter::new(vec![1.0], vec![1.0], 5.0e-19).unwrap()];
        original.zi_filters[0].eval(1.0, 0.0, true).unwrap();
        original.advance_state().unwrap();
        assert_eq!(original.zi_filter_step_bound().unwrap(), Some(5.0e-19));

        let checkpoint = original.accepted_checkpoint().unwrap();
        let mut resumed = VmContext {
            analysis_type: 2,
            ..VmContext::default()
        };
        resumed.allocate_transition_filters(1);
        resumed.zi_filters = vec![ZiFilter::new(vec![1.0], vec![1.0], 5.0e-19).unwrap()];
        resumed.validate_accepted_checkpoint(&checkpoint).unwrap();
        resumed.restore_accepted_checkpoint(&checkpoint);
        assert_eq!(resumed.zi_filter_step_bound().unwrap(), Some(5.0e-19));

        original.time = 0.25;
        resumed.time = 0.25;
        let expected = original.transition_filters[0]
            .eval(1.0, 0.25, 0.0, 1.0, 1.0)
            .unwrap();
        let actual = resumed.transition_filters[0]
            .eval(1.0, 0.25, 0.0, 1.0, 1.0)
            .unwrap();
        assert_eq!(expected.to_bits(), actual.to_bits());
    }

    #[test]
    fn cross_refinement_selects_the_earliest_candidate_and_clears_on_replacement() {
        let mut context = VmContext {
            analysis_type: 2,
            time: 0.0,
            ..VmContext::default()
        };
        context.allocate_cross_detectors(2);
        context.cross_detectors[0].eval(-1.0, 0.0, 1).unwrap();
        context.cross_detectors[1].eval(-3.0, 0.0, 1).unwrap();
        context.cross_detectors[0].commit();
        context.cross_detectors[1].commit();

        context.time = 1.0;
        context.cross_detectors[0].eval(1.0, 1.0, 1).unwrap();
        context.cross_detectors[1].eval(1.0, 1.0, 1).unwrap();
        assert_eq!(
            context.cross_event_refinement_time().unwrap(),
            Some(0.5 + 16.0 * f64::EPSILON)
        );

        context.begin_stateful_evaluation();
        assert_eq!(context.cross_event_refinement_time().unwrap(), None);
    }
}
