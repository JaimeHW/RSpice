//! Engine-side adapter for the precompiled Verilog-A model catalog.
//!
//! Nothing here is generated. The generated devices are 60 independent crates
//! under `rspice-veriloga-models`, each depending only on the engine-neutral
//! `rspice-veriloga-runtime` ABI; this module is what teaches `rspice-core` to
//! drive them. It resolves netlist parameters into an instance, owns the
//! per-instance state the engine checkpoints and rolls back, and stamps the
//! result into the solver's matrices.
//!
//! That direction is the reason the adapter lives here and not in a Verilog-A
//! crate: it speaks `crate::netlist` and `crate::solver`, and builds instances
//! into the circuit store. Moving it across would make a generated crate
//! depend on `rspice-core`, closing the cycle
//! `rspice-core -> rspice-veriloga-models -> rspice-core`.
//!
//! What it must *not* name is anything above `device`. Instantiation reaches
//! the circuit store only through `BuiltinTopology`, which `circuit`
//! implements, and its failures leave here as `BuiltinInstantiationError` for
//! the engine to convert at the boundary. (Not intra-doc links: both are gated
//! behind `veriloga-builtins-base` and this module doc is not.)

#[cfg(feature = "veriloga-builtins-base")]
use crate::solver::{ComplexMatrix, StaticMatrix};
#[cfg(feature = "veriloga-builtins-base")]
use std::sync::Arc;

// The registry compiles inside the catalog crate rather than being pulled
// through the crate boundary by `include!`. The old form hard-coded a sibling
// directory layout and made rspice-core's build depend on another crate's
// source path; the catalog's own feature set already gates the same models,
// because every `veriloga-model-*` here forwards to it.
#[cfg(feature = "veriloga-builtins-base")]
pub use rspice_veriloga_models::registry as builtins;

pub use rspice_veriloga_runtime::{
    AnalogEffectJournal, AnalogTaskArgument, AnalogTaskEvent, AnalogTaskInvocation, AnalogTaskKind,
    GENERATED_PERSISTENT_STATE_VERSION, GENERATED_VERILOGA_DESCRIPTOR_ABI_VERSION,
    GeneratedAnalysisKind, GeneratedDdtCoefficients, GeneratedDerivative, GeneratedEvalContext,
    GeneratedEvaluationError, GeneratedEvaluationMode, GeneratedFrequency,
    GeneratedMappedNoiseDescriptor, GeneratedMappedNoiseInjectionDescriptor, GeneratedNoiseComplex,
    GeneratedNoiseDescriptor, GeneratedNoiseEndpoint, GeneratedNoiseEvaluation,
    GeneratedNoiseEvaluationError, GeneratedNoiseEvaluationRef, GeneratedNoiseInjection,
    GeneratedNoiseInjectionDescriptor, GeneratedNoiseInjectionEvaluation, GeneratedNoiseKind,
    GeneratedNoiseProcessDescriptor, GeneratedNoiseProcessEvaluationRef,
    GeneratedNoiseProcessVisitor, GeneratedNoiseTopologyError, GeneratedReactiveStamper,
    GeneratedSimulationParameters, GeneratedStamper, GeneratedStaticStampCache,
    GeneratedVerilogAAcceptedStateShapeIdentity, GeneratedVerilogAEvaluationError,
    GeneratedVerilogAInstanceCheckpoint, GeneratedVerilogAModelDescriptor,
    GeneratedVerilogAParameterBound, GeneratedVerilogAParameterDescriptor,
    GeneratedVerilogAParameterScope, GeneratedVerilogAPersistentState,
    GeneratedVerilogARollbackState, GeneratedVerilogAStampPattern,
    GeneratedVerilogATerminalDescriptor, GeneratedVerilogATerminalDirection, NatureTolerances,
    Value, arithmetic, integer,
};
#[cfg(feature = "veriloga-builtins-base")]
use rspice_veriloga_runtime::{
    ChargeBalance, GeneratedInstanceEnvironment, GeneratedParameterAssignment,
    GeneratedParameterOrigin,
};

#[cfg(feature = "veriloga-builtins-base")]
/// What one generated Verilog-A stamp is being evaluated for: the analysis
/// asking, the simulator parameters it reads, and whether the evaluation is a
/// limited Newton step. The three travel together through every stamp entry
/// point.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct GeneratedEvaluationRequest {
    pub analysis: GeneratedAnalysisKind,
    pub simparams: GeneratedSimulationParameters,
    pub evaluation_mode: GeneratedEvaluationMode,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct BuiltinParameterAssignment {
    pub name: String,
    pub value: crate::netlist::ParametricValue,
    pub origin: GeneratedParameterOrigin,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct GeneratedTerminalCurrentAlias {
    /// Conventional SPICE lead-current parameter (for example `id`).
    pub parameter: &'static str,
    /// Canonical Verilog-A terminal that owns the aliased current.
    pub terminal: &'static str,
}

#[cfg(feature = "veriloga-builtins-base")]
impl BuiltinParameterAssignment {
    #[inline]
    #[doc(hidden)]
    pub fn new(
        name: impl Into<String>,
        value: crate::netlist::ParametricValue,
        origin: GeneratedParameterOrigin,
    ) -> Self {
        Self {
            name: name.into(),
            value,
            origin,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn model_card(name: impl Into<String>, value: crate::netlist::ParametricValue) -> Self {
        Self::new(name, value, GeneratedParameterOrigin::ModelCard)
    }

    #[inline]
    #[doc(hidden)]
    pub fn instance(name: impl Into<String>, value: crate::netlist::ParametricValue) -> Self {
        Self::new(name, value, GeneratedParameterOrigin::Instance)
    }
}

/// Exact catalog contracts compiled into this build.
///
/// An empty slice means no generated-model feature was selected; callers must
/// not present models that the running engine cannot instantiate.
#[cfg(feature = "veriloga-builtins-base")]
pub fn generated_veriloga_model_descriptors() -> &'static [GeneratedVerilogAModelDescriptor] {
    builtins::builtin_descriptors()
}

#[cfg(not(feature = "veriloga-builtins-base"))]
pub fn generated_veriloga_model_descriptors() -> &'static [GeneratedVerilogAModelDescriptor] {
    &[]
}

#[cfg(feature = "veriloga-builtins-base")]
pub fn generated_veriloga_model_descriptor(
    model_name: &str,
) -> Option<&'static GeneratedVerilogAModelDescriptor> {
    builtins::descriptor(model_name)
}

#[cfg(not(feature = "veriloga-builtins-base"))]
pub fn generated_veriloga_model_descriptor(
    _model_name: &str,
) -> Option<&'static GeneratedVerilogAModelDescriptor> {
    None
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Clone)]
pub struct BuiltinVerilogAInstance {
    pub model_name: &'static str,
    pub instance_name: String,
    pub nodes: Vec<usize>,
    pub branches: Vec<usize>,
    temperature: Value,
    /// k/q for `$vt`: the pair the run's dialect gives Verilog-A.
    thermal_voltage_per_kelvin: Value,
    analysis_initial_step: bool,
    analysis_phase: rspice_veriloga_runtime::AnalogAnalysisPhase,
    analysis_final_step: bool,
    static_stamp_cache: Arc<GeneratedStaticStampCache>,
    /// Exact current entering each external terminal during the most recent
    /// static evaluation, in canonical module-port order.
    terminal_currents: Vec<Value>,
    /// Canonical external terminal metadata, in the same module-port order.
    external_terminals: &'static [GeneratedVerilogATerminalDescriptor],
    /// Card-semantics aliases installed only by a compatible SPICE route.
    terminal_current_aliases: &'static [GeneratedTerminalCurrentAlias],
    /// The deck marked this instance with the SPICE `OFF` keyword.
    initial_off: bool,
    /// Xyce's `DEVICE VOLTLIM`: off, the model's `$limit` hands back its
    /// argument in every Newton load.
    voltage_limiting: bool,
    /// Outputs a periodic solver supplies for the model's carried operator
    /// sites, and the record of the last stamp under them; `None` outside
    /// harmonic balance.
    periodic_frame: Option<Box<rspice_veriloga_runtime::GeneratedPeriodicFrame>>,
    /// The `OFF` startup state still owns the next Newton evaluation.
    initial_off_seed_pending: bool,
    /// How many Newton evaluations the startup state has already served.
    initial_off_seed_evaluations: u8,
    /// Instance terminal potentials the startup state was last primed at.
    initial_off_seed_anchor: Option<Vec<Value>>,
    /// Accepted dynamic charge one step further back than the model keeps.
    ///
    /// A generated instance retains `Q(t_n-1)` and `Q(t_n-2)` per `ddt` slot,
    /// which is all its own companion form consumes. An order-two local
    /// truncation error is a third divided difference over four charge
    /// points, so it needs one more; this is that fourth, taken from the
    /// older lane at the moment an accepted step retires it. Empty for a
    /// purely resistive model, which is also what says it has no charge to
    /// hold a timestep to.
    dynamic_charge_third_back: Vec<Value>,
    /// Number of generated `idt` slots, retained so the packed rollback flag
    /// lanes can be decoded without allocating a persistent-state snapshot.
    dynamic_idt_state_count: usize,
    /// Grouped noise processes this instance has reported a negative power
    /// for. Every copy of the instance shares the set, so a run warns once per
    /// process however many frequencies and copies evaluate it.
    negative_noise_reports: Arc<std::sync::Mutex<std::collections::BTreeSet<&'static str>>>,
    /// The model's private switches whose arm this instance fixed at setup,
    /// as bits of `kind.private_switches()`, and the arms it fixed them in
    /// (bit set: potential). Each one's current sits on ground, and a short
    /// held on also shares its nodes' net. Every evaluation checks the arms.
    fixed_switches: u64,
    fixed_switch_kinds: u64,
    /// Internal nodes that share a terminal's net, as `(internal, terminal)`
    /// local indices. What a contribution sends into the internal node enters
    /// the device through the terminal, as the merged short's current did.
    merged_terminal_currents: Box<[(usize, usize)]>,
    /// Every local node's current, the stamper's sink while
    /// `merged_terminal_currents` folds some of them onto terminals.
    local_currents: Vec<Value>,
    kind: builtins::GeneratedBuiltinKind,
}

/// Accepted and trial dynamic charge of one generated instance, per `ddt` slot.
///
/// The four charge points and the accepted companion current are exactly the
/// operands the ngspice charge-truncation walk consumes, in the same roles the
/// native device families hand it.
#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct GeneratedDynamicCharges {
    /// `Q` at the probed solution.
    pub current: Vec<Value>,
    /// `Q` at the last accepted timepoint.
    pub previous: Vec<Value>,
    /// `Q` one accepted timepoint before that.
    pub older: Vec<Value>,
    /// `Q` one accepted timepoint before that again.
    pub third_back: Vec<Value>,
    /// The accepted companion current `dQ/dt` the model last stamped.
    pub companion_previous: Vec<Value>,
}

/// The `ddt` lanes packed into one generated rollback capture.
///
/// `rspice-veriloga`'s state-file emitter writes them in exactly this order —
/// current, previous, older, derivative-current, derivative-previous — ahead
/// of the `idt` lanes, and the generated `restore_rollback_state` splits them
/// back off in the same order against the same `DDT_STATE_COUNT`. That emitter
/// is the single owner of the layout for all 43 models, so reading it here is
/// reading the contract the generated code writes rather than guessing at one.
#[cfg(feature = "veriloga-builtins-base")]
struct GeneratedDdtLanes<'a> {
    current: &'a [Value],
    previous: &'a [Value],
    older: &'a [Value],
    derivative_previous: &'a [Value],
    candidate_valid: &'a [bool],
    /// Whether the site already carried accepted history. The emitter writes
    /// this lane first, ahead of the `idt` flags and both candidate-valid
    /// lanes (`rust_backend::state_file`).
    initialized: &'a [bool],
}

#[cfg(feature = "veriloga-builtins-base")]
impl<'a> GeneratedDdtLanes<'a> {
    fn of(
        state: &'a GeneratedVerilogARollbackState,
        ddt_len: usize,
        idt_len: usize,
    ) -> Option<Self> {
        if ddt_len == 0 {
            return None;
        }
        let packed = state.values.get(..ddt_len.checked_mul(5)?)?;
        let mut lanes = packed.chunks_exact(ddt_len);
        let current = lanes.next()?;
        let previous = lanes.next()?;
        let older = lanes.next()?;
        let _derivative_current = lanes.next()?;
        let derivative_previous = lanes.next()?;
        let candidate_valid_offset = ddt_len.checked_add(idt_len)?;
        let candidate_valid = state
            .flags
            .get(candidate_valid_offset..candidate_valid_offset.checked_add(ddt_len)?)?;
        let initialized = state.flags.get(..ddt_len)?;
        Some(Self {
            current,
            previous,
            older,
            derivative_previous,
            candidate_valid,
            initialized,
        })
    }
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq)]
/// One noise source a generated device contributes at a bias point.
pub struct BuiltinEvaluatedNoiseSource {
    pub mapped: GeneratedMappedNoiseDescriptor,
    pub evaluation: GeneratedNoiseEvaluation,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct BuiltinEvaluatedNoiseInjection {
    pub mapped: GeneratedMappedNoiseInjectionDescriptor,
    pub gain: GeneratedNoiseComplex,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct BuiltinEvaluatedNoiseProcess {
    pub descriptor: GeneratedNoiseProcessDescriptor,
    pub active: bool,
    pub psd: Value,
    pub exponent: Option<Value>,
    pub table_operands: Vec<Value>,
    pub injections: Vec<BuiltinEvaluatedNoiseInjection>,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug)]
/// Why a generated device could not evaluate its noise sources.
pub enum BuiltinNoiseEvaluationError {
    Topology {
        index: usize,
        mechanism: &'static str,
        source: GeneratedNoiseTopologyError,
    },
    Evaluation {
        index: usize,
        mechanism: &'static str,
        source: GeneratedNoiseEvaluationError,
    },
    /// An analog loop found the run stopped while the sources were evaluated.
    Aborted,
}

#[cfg(feature = "veriloga-builtins-base")]
impl std::fmt::Display for BuiltinNoiseEvaluationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Topology {
                index,
                mechanism,
                source,
            } => write!(
                f,
                "noise source {index} ('{mechanism}') has invalid topology: {source}"
            ),
            Self::Evaluation {
                index,
                mechanism,
                source,
            } => write!(
                f,
                "noise source {index} ('{mechanism}') evaluation failed: {source}"
            ),
            Self::Aborted => f.write_str("noise evaluation was stopped inside an analog loop"),
        }
    }
}

#[cfg(feature = "veriloga-builtins-base")]
impl std::error::Error for BuiltinNoiseEvaluationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Topology { source, .. } => Some(source),
            Self::Evaluation { source, .. } => Some(source),
            Self::Aborted => None,
        }
    }
}

#[cfg(feature = "veriloga-builtins-base")]
impl std::fmt::Debug for BuiltinVerilogAInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinVerilogAInstance")
            .field("model_name", &self.model_name)
            .field("instance_name", &self.instance_name)
            .field("nodes", &self.nodes)
            .field("branches", &self.branches)
            .field("temperature", &self.temperature)
            .finish_non_exhaustive()
    }
}

/// What a collection-wide evaluation read: the request, the solution, and
/// the timepoint its instances were prepared for. Two evaluations with equal
/// keys of instances nothing changed in between leave the same state.
#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, Default, PartialEq)]
struct GeneratedEvaluationKey {
    /// `None` for an evaluation that leaves what a probe leaves: a probe, or
    /// a Newton load whose loads repeat. Otherwise the evaluation's own mode.
    distinct_mode: Option<GeneratedEvaluationMode>,
    analysis: u8,
    simparams: GeneratedSimulationParameters,
    record_tasks: bool,
    /// Time, timestep and `ddt` coefficients, as bits.
    timepoint: Option<[u64; 7]>,
    num_nodes: usize,
    solution: Vec<u64>,
}

/// A copy of the generated instances prepared for one small-signal operating
/// point, so a frequency sweep copies them once rather than at every point.
/// Forgotten by every change to the instances; a copy of the owner starts
/// without one.
#[cfg(feature = "veriloga-builtins-base")]
#[derive(Default)]
struct SmallSignalCopy(std::sync::Mutex<Option<(SmallSignalPoint, Vec<BuiltinVerilogAInstance>)>>);

/// What a [`SmallSignalCopy`] was prepared for.
#[cfg(feature = "veriloga-builtins-base")]
#[derive(PartialEq)]
struct SmallSignalPoint {
    analysis: u8,
    simparams: GeneratedSimulationParameters,
    time: u64,
    num_nodes: usize,
    solution: Vec<u64>,
}

#[cfg(feature = "veriloga-builtins-base")]
impl Clone for SmallSignalCopy {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[cfg(feature = "veriloga-builtins-base")]
impl std::fmt::Debug for SmallSignalCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SmallSignalCopy")
    }
}

#[cfg(feature = "veriloga-builtins-base")]
impl SmallSignalCopy {
    fn forget(&mut self) {
        *self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// The generated instances, and the evaluation their state is, if nothing has
/// changed it since.
///
/// The fields are private to this module, and `InstanceStore::get_mut` is
/// the only mutable path to an instance. It forgets the evaluation first, so
/// no method that changes an instance can leave the store claiming it.
#[cfg(feature = "veriloga-builtins-base")]
mod instance_store {
    use super::{BuiltinVerilogAInstance, ChargeBalance, GeneratedEvaluationKey, SmallSignalCopy};

    #[derive(Debug, Clone, Default)]
    pub(super) struct InstanceStore {
        devices: Vec<BuiltinVerilogAInstance>,
        evaluated: GeneratedEvaluationKey,
        holds_evaluation: bool,
        small_signal: SmallSignalCopy,
    }

    impl InstanceStore {
        #[inline]
        pub(super) fn get(&self) -> &[BuiltinVerilogAInstance] {
            &self.devices
        }

        #[inline]
        pub(super) fn get_mut(&mut self) -> &mut Vec<BuiltinVerilogAInstance> {
            self.holds_evaluation = false;
            self.small_signal.forget();
            &mut self.devices
        }

        /// The records of the instances' charges. They are no part of what an
        /// evaluation leaves for others to read, so they do not end one.
        pub(super) fn charge_balances(&mut self) -> impl Iterator<Item = &mut ChargeBalance> {
            self.devices
                .iter_mut()
                .filter_map(|device| device.kind.charge_balance_mut())
        }

        /// The copy small-signal analyses stamp from; see
        /// [`super::BuiltinVerilogADevices::stamp_small_signal_all`].
        #[inline]
        pub(super) fn small_signal(&self) -> &SmallSignalCopy {
            &self.small_signal
        }

        /// Whether the instances hold the evaluation `key` describes.
        #[inline]
        pub(super) fn holds(&self, key: &GeneratedEvaluationKey) -> bool {
            self.holds_evaluation && self.evaluated == *key
        }

        /// Record that the instances now hold the evaluation `key` describes.
        #[inline]
        pub(super) fn remember(&mut self, key: GeneratedEvaluationKey) {
            self.evaluated = key;
            self.holds_evaluation = true;
        }

        /// The key buffer, to refill without allocating. Taking it forgets
        /// the evaluation.
        #[inline]
        pub(super) fn take_key(&mut self) -> GeneratedEvaluationKey {
            self.holds_evaluation = false;
            std::mem::take(&mut self.evaluated)
        }
    }
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, Default)]
#[doc(hidden)]
pub struct BuiltinVerilogADevices {
    devices: instance_store::InstanceStore,
    /// Physical analysis visible to generated models while the numerical DC
    /// operating-point solver assembles their equilibrium equations.
    operating_point_analysis_override: Option<GeneratedAnalysisKind>,
    /// Time, timestep and `ddt` coefficients the instances were last
    /// prepared for, as bits.
    timepoint: Option<[u64; 7]>,
}

#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, Default, PartialEq)]
#[doc(hidden)]
pub struct BuiltinVerilogADevicesRollback {
    states: Vec<GeneratedVerilogARollbackState>,
    terminal_currents: Vec<Value>,
}

#[cfg(feature = "veriloga-builtins-base")]
impl BuiltinVerilogADevices {
    #[inline]
    #[doc(hidden)]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    #[doc(hidden)]
    pub fn add(&mut self, device: BuiltinVerilogAInstance) {
        self.devices.get_mut().push(device);
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.devices.get().is_empty()
    }

    #[inline]
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.devices.get().len()
    }

    /// Whether every instantiated generated model admits Xyce OneStep's
    /// order-two split between dynamic charge and static residual history.
    #[inline]
    #[doc(hidden)]
    pub fn all_one_step_dae_split_safe(&self) -> bool {
        self.devices
            .get()
            .iter()
            .all(|device| device.kind.one_step_dae_split_safe())
    }

    #[doc(hidden)]
    pub fn requires_nodeset_phase(&self) -> bool {
        self.devices
            .get()
            .iter()
            .any(|device| device.kind.requires_nodeset_phase())
    }

    /// Whether an accepted step should restart transient integration history.
    #[doc(hidden)]
    pub fn discontinuity_rising(&self) -> bool {
        self.devices
            .get()
            .iter()
            .any(|device| device.kind.discontinuity_rising())
    }

    /// Explicit integration tolerances are sparse. A catalog with no
    /// enabled controlled operators compiles away the entire walk.
    #[doc(hidden)]
    #[inline]
    pub fn integration_truncation_limit(
        &self,
    ) -> Option<(&str, rspice_veriloga_runtime::IntegrationBound)> {
        if !builtins::GeneratedBuiltinKind::HAS_INTEGRATION_CONTROLS {
            return None;
        }
        self.devices
            .get()
            .iter()
            .filter_map(|device| {
                let bound = device.kind.integration_truncation_limit()?;
                Some((device.instance_name.as_str(), bound))
            })
            .min_by(|a, b| a.1.estimate.limit.total_cmp(&b.1.estimate.limit))
    }

    /// Tightest active generated `$bound_step` request, including zero.
    #[doc(hidden)]
    pub fn transient_step_bound(&self) -> Result<Option<Value>, String> {
        let mut tightest: Option<Value> = None;
        for device in self.devices.get() {
            if let Some(bound) = device.kind.transient_step_bound().map_err(|error| {
                format!(
                    "generated Verilog-A instance '{}' ({}) timestep bound failed: {error}",
                    device.instance_name, device.model_name
                )
            })? {
                tightest = Some(tightest.map_or(bound, |current| current.min(bound)));
            }
        }
        Ok(tightest)
    }

    #[inline]
    #[doc(hidden)]
    pub fn iter(&self) -> impl Iterator<Item = &BuiltinVerilogAInstance> {
        self.devices.get().iter()
    }

    #[inline]
    #[doc(hidden)]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut BuiltinVerilogAInstance> {
        self.devices.get_mut().iter_mut()
    }

    /// Whether a second Newton load of every instance at the same candidate
    /// assembles exactly the first: no instance limits its iterates through
    /// an active `$limit`, which anchors each load at the one before, and
    /// none is marked `OFF`, whose startup state the first loads consume.
    #[inline]
    #[doc(hidden)]
    pub fn newton_loads_repeat(&self) -> bool {
        self.devices
            .get()
            .iter()
            .all(|device| !device.limits_newton_steps() && !device.initial_off)
    }

    #[doc(hidden)]
    pub fn visit_accepted_analog_tasks(&mut self, consume: &mut dyn FnMut(AnalogTaskEvent<'_>)) {
        for device in self.devices.get_mut() {
            device.kind.drain_analog_tasks(&mut |call| {
                consume(AnalogTaskEvent {
                    instance: &device.instance_name,
                    path: "",
                    model: device.model_name,
                    call,
                    source: None,
                    files: None,
                });
            });
        }
    }

    #[doc(hidden)]
    pub fn first_candidate_analog_task(
        &self,
        kind: AnalogTaskKind,
    ) -> Result<Option<AnalogTaskEvent<'_>>, String> {
        for device in self.devices.get() {
            if let Some(call) = device
                .kind
                .candidate_analog_tasks()?
                .iter()
                .find(|call| call.kind == kind)
            {
                return Ok(Some(AnalogTaskEvent {
                    instance: &device.instance_name,
                    path: "",
                    model: device.model_name,
                    call: call.clone(),
                    source: None,
                    files: None,
                }));
            }
        }
        Ok(None)
    }

    /// Exact current entering the first external module terminal from the
    /// most recent complete device evaluation.
    ///
    /// SPICE's generic `I(instance)` projection names the first authored
    /// terminal. Keeping the indexed lookup here makes transient publication
    /// O(1) per device while leaving the generated model as the sole owner of
    /// its flow equations and terminal ordering.
    #[inline]
    #[doc(hidden)]
    pub fn primary_terminal_current(&self, index: usize) -> Option<Value> {
        let device = self.devices.get().get(index)?;
        if device.external_terminals.len() != 2 {
            return None;
        }
        device.terminal_currents.first().copied()
    }

    /// Instance name for a structurally valid generic two-terminal current
    /// projection. Multi-terminal compact devices require an explicit lead
    /// accessor and intentionally fail closed here.
    #[inline]
    #[doc(hidden)]
    pub fn two_terminal_instance_name(&self, index: usize) -> Option<&str> {
        let device = self.devices.get().get(index)?;
        (device.external_terminals.len() == 2).then_some(device.instance_name.as_str())
    }

    #[doc(hidden)]
    pub fn checkpoint_states(&self) -> Vec<GeneratedVerilogAInstanceCheckpoint> {
        self.devices
            .get()
            .iter()
            .map(BuiltinVerilogAInstance::checkpoint_state)
            .collect()
    }

    #[doc(hidden)]
    pub fn accepted_checkpoint_states(
        &self,
    ) -> Result<Vec<GeneratedVerilogAInstanceCheckpoint>, String> {
        for device in self.devices.get() {
            device.validate_checkpoint_boundary()?;
        }
        Ok(self.checkpoint_states())
    }

    #[doc(hidden)]
    pub fn validate_checkpoint_states(
        &self,
        states: &[GeneratedVerilogAInstanceCheckpoint],
    ) -> Result<(), String> {
        if states.len() != self.devices.get().len() {
            return Err(format!(
                "generated Verilog-A checkpoint instance count mismatch: captured {}, circuit has {}",
                states.len(),
                self.devices.get().len()
            ));
        }
        for (index, (device, state)) in self.devices.get().iter().zip(states).enumerate() {
            device.validate_checkpoint_state(state).map_err(|error| {
                format!("generated Verilog-A checkpoint instance {index}: {error}")
            })?;
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn restore_checkpoint_states(
        &mut self,
        states: &[GeneratedVerilogAInstanceCheckpoint],
    ) -> Result<(), String> {
        self.restore_checkpoint_states_impl(states, None)
    }

    #[doc(hidden)]
    pub fn restore_analysis_continuation_states(
        &mut self,
        states: &[GeneratedVerilogAInstanceCheckpoint],
        simparams: GeneratedSimulationParameters,
        num_nodes: usize,
    ) -> Result<(), String> {
        let analysis = self
            .operating_point_analysis_override
            .unwrap_or(GeneratedAnalysisKind::Dc);
        self.restore_checkpoint_states_impl(states, Some((simparams, num_nodes, analysis)))
    }

    fn restore_checkpoint_states_impl(
        &mut self,
        states: &[GeneratedVerilogAInstanceCheckpoint],
        continuation: Option<(GeneratedSimulationParameters, usize, GeneratedAnalysisKind)>,
    ) -> Result<(), String> {
        self.validate_checkpoint_states(states)?;
        let rollback = self.capture_rollback_state();
        for (index, (device, state)) in self.devices.get_mut().iter_mut().zip(states).enumerate() {
            if let Err(error) = device.restore_checkpoint_state(state, continuation) {
                self.restore_rollback_state(rollback);
                return Err(format!(
                    "generated Verilog-A checkpoint instance {index} restore failed: {error}"
                ));
            }
        }
        Ok(())
    }

    #[inline]
    #[doc(hidden)]
    pub fn capture_rollback_state(&self) -> BuiltinVerilogADevicesRollback {
        BuiltinVerilogADevicesRollback {
            states: self
                .devices
                .get()
                .iter()
                .map(|device| device.kind.capture_rollback_state())
                .collect(),
            terminal_currents: self
                .devices
                .get()
                .iter()
                .flat_map(|device| device.terminal_currents.iter().copied())
                .collect(),
        }
    }

    /// Refresh an existing rollback image while retaining its outer storage.
    ///
    /// Transient trial probes capture this state repeatedly after circuit
    /// topology has become immutable. Reusing the per-instance vector avoids
    /// one topology-sized allocation on every rejected Newton point or
    /// timestep while preserving the generated model's exact state packing.
    #[inline]
    #[doc(hidden)]
    pub fn capture_rollback_state_into(&self, rollback: &mut BuiltinVerilogADevicesRollback) {
        let expected_terminal_currents = self
            .devices
            .get()
            .iter()
            .map(|device| device.terminal_currents.len())
            .sum::<usize>();
        if rollback.states.len() != self.devices.get().len()
            || rollback.terminal_currents.len() != expected_terminal_currents
        {
            *rollback = self.capture_rollback_state();
            return;
        }

        for (state, device) in rollback.states.iter_mut().zip(self.devices.get()) {
            // The registry returns an owned image. Move every field, including
            // idtmod, filter trials and the journal, without a second copy.
            *state = device.kind.capture_rollback_state();
        }
        let mut offset = 0;
        for device in self.devices.get() {
            let end = offset + device.terminal_currents.len();
            rollback.terminal_currents[offset..end].copy_from_slice(&device.terminal_currents);
            offset = end;
        }
        debug_assert_eq!(offset, rollback.terminal_currents.len());
    }

    #[inline]
    #[doc(hidden)]
    pub fn restore_rollback_state(&mut self, rollback: BuiltinVerilogADevicesRollback) {
        debug_assert_eq!(self.devices.get().len(), rollback.states.len());
        let expected_terminal_currents: usize = self
            .devices
            .get()
            .iter()
            .map(|device| device.terminal_currents.len())
            .sum();
        debug_assert_eq!(expected_terminal_currents, rollback.terminal_currents.len());
        let mut terminal_currents = rollback.terminal_currents.as_slice();
        for (device, state) in self.devices.get_mut().iter_mut().zip(&rollback.states) {
            device.kind.restore_rollback_state(state);
            let (restored, remaining) = terminal_currents.split_at(device.terminal_currents.len());
            device.terminal_currents.copy_from_slice(restored);
            terminal_currents = remaining;
        }
        debug_assert!(terminal_currents.is_empty());
    }

    #[doc(hidden)]
    pub fn link_static_stamps(&mut self, matrix: &StaticMatrix, num_nodes: usize) {
        for device in self.devices.get_mut() {
            device.link_static_stamps(matrix, num_nodes);
        }
    }

    /// Add all generated devices to the current Newton assembly.
    ///
    /// An error invalidates the entire assembly, including earlier devices,
    /// matrix entries, RHS, and trial outputs. Do not solve or accept that
    /// trial. Discard or clear both buffers and restamp from the beginning.
    /// This also applies to correction form and task-recording probes.
    #[doc(hidden)]
    pub fn stamp_all_with_mode(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        let record_tasks = request.evaluation_mode == GeneratedEvaluationMode::NewtonLimited;
        self.stamp_all_with_task_recording(matrix, rhs, voltages, num_nodes, request, record_tasks)
    }

    /// [`Self::stamp_all_with_mode`] in correction form: `correction` already
    /// holds the Newton correction `b - A*x` of the rest of the system, and
    /// each instance adds its physical residual `-F(x)` to it while its
    /// Jacobian reaches `matrix` (see
    /// [`rspice_veriloga_runtime::GeneratedStamper::with_physical_rhs`]).
    #[doc(hidden)]
    pub fn stamp_all_physical_with_mode(
        &mut self,
        matrix: &mut StaticMatrix,
        correction: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        let record_tasks = request.evaluation_mode == GeneratedEvaluationMode::NewtonLimited;
        self.stamp_all_in_form(
            matrix,
            correction,
            voltages,
            num_nodes,
            request,
            record_tasks,
            true,
            None,
        )
    }

    #[doc(hidden)]
    pub fn has_point_analog_tasks(&self) -> bool {
        self.devices
            .get()
            .iter()
            .any(|device| device.kind.has_point_analog_tasks())
    }

    #[doc(hidden)]
    pub fn stamp_all_with_task_recording(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        self.stamp_all_in_form(
            matrix,
            rhs,
            voltages,
            num_nodes,
            request,
            record_tasks,
            false,
            None,
        )
    }

    /// Companion and correction loads share the same per-branch observer.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn stamp_all_observing(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        physical_rhs: bool,
        observe: &mut dyn FnMut(usize, Value),
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        let record_tasks = request.evaluation_mode == GeneratedEvaluationMode::NewtonLimited;
        self.stamp_all_in_form(
            matrix,
            rhs,
            voltages,
            num_nodes,
            request,
            record_tasks,
            physical_rhs,
            Some(observe),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stamp_all_in_form(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
        physical_rhs: bool,
        mut observe: Option<&mut dyn FnMut(usize, Value)>,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        let request = GeneratedEvaluationRequest {
            analysis: self
                .operating_point_analysis_override
                .unwrap_or(request.analysis),
            ..request
        };
        let mut key = self.devices.take_key();
        self.fill_evaluation_key(&mut key, voltages, num_nodes, request, record_tasks);
        for device in self.devices.get_mut() {
            device
                .stamp_in_form(
                    matrix,
                    rhs,
                    voltages,
                    num_nodes,
                    request,
                    record_tasks,
                    physical_rhs,
                    match &mut observe {
                        Some(callback) => Some(&mut **callback),
                        None => None,
                    },
                )
                .map_err(|source| GeneratedVerilogAEvaluationError {
                    instance_name: device.instance_name.clone(),
                    model_name: device.model_name,
                    source,
                })?;
        }
        if request.evaluation_mode != GeneratedEvaluationMode::StaticDaeProbe {
            self.devices.remember(key);
        }
        Ok(())
    }

    /// Whether the instances already hold what a probe evaluation of
    /// `request` at `voltages` would leave them with, recording tasks or not
    /// as `record_tasks` says: nothing has changed them since an evaluation
    /// of the same analysis, `$simparam` environment, timepoint and solution
    /// that was itself a probe, or a Newton load whose loads repeat (see
    /// [`Self::newton_loads_repeat`]).
    ///
    /// A caller that only wants that state, with no matrix to stamp, can
    /// then skip the evaluation.
    #[doc(hidden)]
    pub fn holds_probe_evaluation(
        &self,
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
    ) -> bool {
        if request.evaluation_mode != GeneratedEvaluationMode::StaticProbe {
            return false;
        }
        let request = GeneratedEvaluationRequest {
            analysis: self
                .operating_point_analysis_override
                .unwrap_or(request.analysis),
            ..request
        };
        let mut key = GeneratedEvaluationKey::default();
        self.fill_evaluation_key(&mut key, voltages, num_nodes, request, record_tasks);
        self.devices.holds(&key)
    }

    fn fill_evaluation_key(
        &self,
        key: &mut GeneratedEvaluationKey,
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
    ) {
        // The mode reaches a generated model only through whether `$limit`
        // limits, and the adapter reads it only to seed an `OFF` state. A
        // Newton load whose instances do neither is a probe's evaluation.
        let leaves_a_probe = match request.evaluation_mode {
            GeneratedEvaluationMode::StaticProbe => true,
            GeneratedEvaluationMode::NewtonLimited => self.newton_loads_repeat(),
            _ => false,
        };
        key.distinct_mode = (!leaves_a_probe).then_some(request.evaluation_mode);
        key.analysis = request.analysis.code();
        key.simparams = request.simparams;
        key.record_tasks = record_tasks;
        key.timepoint = self.timepoint;
        key.num_nodes = num_nodes;
        key.solution.clear();
        key.solution
            .extend(voltages.iter().map(|value| value.to_bits()));
    }

    #[inline]
    #[doc(hidden)]
    pub fn all_converged(&self) -> bool {
        self.devices
            .get()
            .iter()
            .all(BuiltinVerilogAInstance::is_converged)
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_timepoint(
        &mut self,
        time: Value,
        timestep: Value,
        ddt_coefficients: GeneratedDdtCoefficients,
    ) {
        self.timepoint = Some([
            time.to_bits(),
            timestep.to_bits(),
            u64::from(ddt_coefficients.active),
            ddt_coefficients.derivative_scale.to_bits(),
            ddt_coefficients.previous_value_scale.to_bits(),
            ddt_coefficients.older_value_scale.to_bits(),
            ddt_coefficients.previous_derivative_scale.to_bits(),
        ]);
        for device in self.devices.get_mut() {
            device.set_timepoint(time, timestep, ddt_coefficients);
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_analysis_step(&mut self, initial: bool, final_step: bool) {
        for device in self.devices.get_mut() {
            device.set_analysis_step(initial, final_step);
        }
    }

    #[doc(hidden)]
    pub fn set_analysis_phase(&mut self, phase: rspice_veriloga_runtime::AnalogAnalysisPhase) {
        for device in self.devices.get_mut() {
            device.analysis_phase = phase;
        }
    }

    /// Initialize a staged collection before the circuit publishes any new
    /// analysis state. The caller retains the original collection on failure.
    #[doc(hidden)]
    pub fn begin_analysis(
        &mut self,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
        num_nodes: usize,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        for device in self.devices.get_mut() {
            device
                .begin_analysis(analysis, simparams, num_nodes)
                .map_err(|source| GeneratedVerilogAEvaluationError {
                    instance_name: device.instance_name.clone(),
                    model_name: device.model_name,
                    source,
                })?;
        }
        self.operating_point_analysis_override = None;
        Ok(())
    }

    #[cfg(all(
        test,
        any(
            feature = "veriloga-model-diode-cmc",
            feature = "veriloga-model-r2-cmc"
        )
    ))]
    #[inline]
    pub(crate) fn advance_state(&mut self) -> Result<(), String> {
        self.validate_state_acceptance()?;
        self.apply_validated_state_acceptance();
        Ok(())
    }

    /// Override the physical analysis queried by generated models during an
    /// equilibrium operating-point solve. The numerical solver still uses
    /// DC matrix assembly; only Verilog-A analysis predicates change.
    #[inline]
    #[doc(hidden)]
    pub fn set_operating_point_analysis_override(
        &mut self,
        analysis: Option<GeneratedAnalysisKind>,
    ) {
        self.operating_point_analysis_override = analysis;
    }

    /// The physical analysis an equilibrium solve currently presents.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn operating_point_analysis_override(&self) -> Option<GeneratedAnalysisKind> {
        self.operating_point_analysis_override
    }

    /// A step's solve begins: no balance of it has been solved.
    #[doc(hidden)]
    pub fn forget_solved_charges(&mut self) {
        self.devices
            .charge_balances()
            .for_each(ChargeBalance::forget_solved_load);
    }

    /// The linear system about to be solved holds every instance as its last
    /// evaluation stamped it.
    #[doc(hidden)]
    pub fn hold_solved_charges(&mut self) {
        self.devices
            .charge_balances()
            .for_each(ChargeBalance::hold_solved_load);
    }

    /// Keep, of every charge the evaluation at the accepted solution found,
    /// the value the step's last solved balance held; see [`ChargeBalance`].
    #[doc(hidden)]
    pub fn settle_solved_charges(&mut self) {
        for device in self.devices.get_mut() {
            device.kind.settle_solved_charges();
        }
    }

    /// Validate every generated instance before an accepted analysis point is
    /// allowed to mutate any runtime or generated Verilog-A state.
    #[doc(hidden)]
    pub fn validate_state_acceptance(&self) -> Result<(), String> {
        for device in self.devices.get() {
            device.validate_advance_state().map_err(|source| {
                format!(
                    "generated Verilog-A instance '{}' ({}) cannot accept state: {source}",
                    device.instance_name, device.model_name
                )
            })?;
        }
        Ok(())
    }

    /// Apply a state acceptance only after every runtime and generated
    /// instance in the circuit has passed validation.
    #[doc(hidden)]
    pub fn apply_validated_state_acceptance(&mut self) {
        for device in self.devices.get_mut() {
            device.apply_validated_advance_state();
        }
    }

    /// Stamp every instance's small-signal admittance at `frequency` around
    /// `voltages`, at the circuit's point time `time`.
    ///
    /// Stamped from a copy of the instances prepared on the first point of an
    /// operating point and kept until an instance changes, so the instances
    /// themselves are untouched and a sweep copies them once.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn stamp_small_signal_all(
        &self,
        matrix: &mut ComplexMatrix,
        voltages: &[Value],
        num_nodes: usize,
        frequency: impl Into<GeneratedFrequency>,
        time: Value,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedVerilogAEvaluationError> {
        let frequency = frequency.into();
        let mut copy = self
            .devices
            .small_signal()
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prepared = copy.as_ref().is_some_and(|(point, _)| {
            point.analysis == analysis.code()
                && point.simparams == simparams
                && point.time == time.to_bits()
                && point.num_nodes == num_nodes
                && point.solution.len() == voltages.len()
                && point
                    .solution
                    .iter()
                    .zip(voltages)
                    .all(|(&kept, value)| kept == value.to_bits())
        });
        if !prepared {
            let mut devices = self.devices.get().to_vec();
            for device in &mut devices {
                device.set_timepoint(time, 0.0, GeneratedDdtCoefficients::inactive());
            }
            let point = SmallSignalPoint {
                analysis: analysis.code(),
                simparams,
                time: time.to_bits(),
                num_nodes,
                solution: voltages.iter().map(|value| value.to_bits()).collect(),
            };
            *copy = Some((point, devices));
        }
        let (_, devices) = copy.as_mut().expect("prepared above");
        let failure = |device: &BuiltinVerilogAInstance, source| GeneratedVerilogAEvaluationError {
            instance_name: device.instance_name.clone(),
            model_name: device.model_name,
            source,
        };
        for device in devices.iter_mut() {
            device
                .stamp_small_signal_real(matrix, voltages, num_nodes, analysis, simparams)
                .map_err(|source| failure(device, source))?;
        }
        for device in devices.iter_mut() {
            device
                .stamp_small_signal_reactive(
                    matrix, voltages, num_nodes, frequency, analysis, simparams,
                )
                .map_err(|source| failure(device, source))?;
        }
        Ok(())
    }
}

/// A generated instance's state as a shooting period map sees it.
#[cfg(feature = "veriloga-builtins-base")]
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeneratedPeriodicStructure {
    /// The circuit nodes each of its bound source branches ties, a voltage
    /// contribution fixing their difference (ground, 0, for a branch with one
    /// terminal). The difference is the model's to solve, not a state.
    pub ties: Vec<(usize, usize)>,
    /// The circuit nodes, other than ground, that carry its state: those
    /// whose voltages its charges are functions of, and its private unknowns
    /// (a probed flow's current). A private unknown can be the current of a
    /// switch branch, which ties its nodes in its potential arm; the stamp
    /// pattern holds both arms, and
    /// [`BuiltinVerilogAInstance::periodic_structure_at_rest`] reads which
    /// one the parameters choose.
    pub state_nodes: Vec<usize>,
    /// The bound source branches (1-based solution branch indices) whose
    /// equations the reactive stamp can write: each can store flux (an
    /// inductance, a `ddt` of its current in its voltage contribution), whose
    /// current no node voltage fixes.
    /// [`BuiltinVerilogAInstance::flux_storing_branches`] says which do at the
    /// instance's parameters.
    pub flux_branches: Vec<usize>,
}

#[cfg(feature = "veriloga-builtins-base")]
impl BuiltinVerilogAInstance {
    #[doc(hidden)]
    pub fn instance_name(&self) -> &str {
        &self.instance_name
    }

    /// Why harmonic balance cannot sample this model's residual, as the
    /// generator decided for the model: `None` when it proved the residual
    /// `F(x) + dQ(x)/dt` with nothing kept between evaluations.
    #[doc(hidden)]
    pub fn harmonic_balance_refusal(&self) -> Option<&'static str> {
        self.kind.harmonic_balance_refusal()
    }

    /// The operator sites harmonic balance carries as unknowns of their own,
    /// as the generator decided.
    pub fn harmonic_balance_periodic_sites(
        &self,
    ) -> &'static [rspice_veriloga_runtime::GeneratedPeriodicKind] {
        self.kind.harmonic_balance_periodic_sites()
    }

    /// Evaluate the carried operator sites at the outputs the installed
    /// frame supplies from now on (see
    /// [`rspice_veriloga_runtime::GeneratedPeriodicFrame`]).
    pub fn install_periodic_frame(&mut self) {
        let sites = self.harmonic_balance_periodic_sites().len();
        self.periodic_frame = Some(Box::new(
            rspice_veriloga_runtime::GeneratedPeriodicFrame::new(sites),
        ));
    }

    /// The installed periodic frame's record of the last stamp.
    pub fn periodic_frame(&self) -> Option<&rspice_veriloga_runtime::GeneratedPeriodicFrame> {
        self.periodic_frame.as_deref()
    }

    /// The installed periodic frame, to supply outputs and read the record.
    pub fn periodic_frame_mut(
        &mut self,
    ) -> Option<&mut rspice_veriloga_runtime::GeneratedPeriodicFrame> {
        self.periodic_frame.as_deref_mut()
    }

    /// How many `idt` sites this model carries as states of their own: its
    /// carried sites after the `ddt` ones, one per `idt` slot in slot order.
    pub fn periodic_integral_count(&self) -> usize {
        self.harmonic_balance_periodic_sites()
            .iter()
            .filter(|kind| {
                matches!(
                    kind,
                    rspice_veriloga_runtime::GeneratedPeriodicKind::Integral
                )
            })
            .count()
    }

    /// The site of the `index`-th carried `idt`, in the frame's site order.
    fn periodic_integral_site(&self, index: usize) -> usize {
        self.harmonic_balance_periodic_sites().len() - self.periodic_integral_count() + index
    }

    /// Hold each carried `idt`'s output at `values`, one per integral in slot
    /// order, through the evaluations that follow, each recording the
    /// integrand it saw; a carried `ddt` evaluates to zero, as with inactive
    /// coefficients. `seed` gives one integral's output a unit tangent along
    /// one derivative lane, so a seeded stamp differs from a held one, in that
    /// lane's column, by the partials with respect to that output. A shooting
    /// period starts from integrals held so; [`Self::start_held_integrals`]
    /// or [`Self::release_held_integrals`] ends the hold.
    pub fn hold_integrals(&mut self, values: &[Value], seed: Option<(usize, u32)>) {
        let sites = self.harmonic_balance_periodic_sites().len();
        let first = sites - self.periodic_integral_count();
        let mut outputs = vec![0.0; sites];
        let mut seeds = vec![None; sites];
        for (index, &value) in values.iter().enumerate() {
            if let Some(output) = outputs.get_mut(first + index) {
                *output = value;
            }
        }
        if let Some((index, lane)) = seed
            && let Some(slot) = seeds.get_mut(first + index)
        {
            *slot = Some(lane);
        }
        self.periodic_frame
            .get_or_insert_with(|| {
                Box::new(rspice_veriloga_runtime::GeneratedPeriodicFrame::new(sites))
            })
            .prepare(&outputs, &seeds);
    }

    /// The integrand the `index`-th held integral saw at the last held
    /// evaluation, `NaN` when the model did not evaluate it or nothing holds
    /// it.
    pub fn held_integrand(&self, index: usize) -> Value {
        let site = self.periodic_integral_site(index);
        self.periodic_frame
            .as_deref()
            .map_or(Value::NAN, |frame| frame.input(site))
    }

    /// The `index`-th held integral's integrand partial along `lane` at the
    /// last held evaluation, `None` where none was taken.
    pub fn held_integrand_partial(&self, index: usize, lane: u32) -> Option<Value> {
        let site = self.periodic_integral_site(index);
        self.periodic_frame.as_deref()?.input_partial(site, lane)
    }

    /// Every lane the `index`-th held integral's integrand was differentiated
    /// along at the last held evaluation.
    pub fn held_integrand_lanes(&self, index: usize, lanes: &mut Vec<u32>) {
        lanes.clear();
        let site = self.periodic_integral_site(index);
        if let Some(frame) = self.periodic_frame.as_deref() {
            frame.input_lanes(site, lanes);
        }
    }

    /// End a hold without touching accepted state.
    pub fn release_held_integrals(&mut self) {
        self.periodic_frame = None;
    }

    /// End the hold and start each `idt`'s accepted history at `values`, the
    /// value it was held at, with the integrand the last held evaluation
    /// recorded as its previous input, as a transient's first point starts
    /// one at its initial condition. An integral the model did not evaluate
    /// keeps the input it had.
    pub fn start_held_integrals(&mut self, values: &[Value]) -> Result<(), String> {
        let mut state = self.kind.capture_persistent_state();
        if values.len() != state.idt_previous.len()
            || values.len() != self.periodic_integral_count()
        {
            self.periodic_frame = None;
            return Err(format!(
                "generated Verilog-A device '{}' carries {} integrals, not {}",
                self.instance_name,
                state.idt_previous.len(),
                values.len()
            ));
        }
        for (slot, &value) in values.iter().enumerate() {
            let input = self.held_integrand(slot);
            state.idt_previous[slot] = value;
            state.idt_older[slot] = value;
            if input.is_finite() {
                state.idt_input_previous[slot] = input;
            }
            state.idt_initialized[slot] = true;
        }
        self.periodic_frame = None;
        self.kind.restore_persistent_state(&state)
    }

    /// Each `idt`'s accepted integral, in slot order.
    pub fn accepted_integrals(&self) -> Vec<Value> {
        self.kind.capture_persistent_state().idt_previous
    }

    /// The zero-based circuit unknown a derivative lane (a model unknown:
    /// nodes, then branch unknowns) stamps into, or `None` for ground.
    pub fn lane_unknown(&self, lane: u32, num_nodes: usize) -> Option<usize> {
        let lane = usize::try_from(lane).ok()?;
        match self.nodes.get(lane) {
            Some(&node) => node.checked_sub(1),
            None => {
                let branch = *self.branches.get(lane - self.nodes.len())?;
                (branch > 0).then(|| num_nodes + branch - 1)
            }
        }
    }

    /// Whether this instance's contributions connect an electrical port to
    /// node 0: the generator's reading of its module, decided with this
    /// instance's parameter values and the terminals its card connected.
    #[doc(hidden)]
    pub fn references_ground(&self) -> bool {
        struct Inputs<'a>(&'a builtins::GeneratedBuiltinKind);
        impl rspice_veriloga_runtime::GroundReferenceInputs for Inputs<'_> {
            fn parameter(&self, name: &str) -> Option<f64> {
                self.0.parameter_state(name).map(|(value, _)| value)
            }
            fn parameter_given(&self, name: &str) -> Option<bool> {
                self.0.parameter_state(name).map(|(_, given)| given)
            }
            fn port_connected(&self, port: u32) -> Option<bool> {
                self.0.port_connected(usize::try_from(port).ok()?)
            }
        }
        self.kind
            .ground_reference()
            .references_ground(&Inputs(&self.kind))
    }

    #[doc(hidden)]
    pub fn visit_equation_abstols(
        &self,
        num_nodes: usize,
        current_abstol: Value,
        visit: impl FnMut(usize, Value),
    ) {
        self.kind
            .visit_equation_abstols(num_nodes, current_abstol, visit);
    }

    fn validate_checkpoint_boundary(&self) -> Result<(), String> {
        let ddt_len = self.dynamic_charge_third_back.len();
        let idt_len = self.dynamic_idt_state_count;
        let rollback = self.kind.capture_rollback_state();
        if rollback
            .analog_effects
            .as_ref()
            .is_some_and(|journal| journal.has_candidate() || !journal.accepted().is_empty())
        {
            return Err(format!(
                "generated Verilog-A instance '{}' ({}) has pending system tasks; checkpoint capture requires delivery at an accepted boundary",
                self.instance_name, self.model_name
            ));
        }
        let candidate_offset = ddt_len.checked_add(idt_len).ok_or_else(|| {
            format!(
                "generated Verilog-A instance '{}' state shape overflow",
                self.instance_name
            )
        })?;
        let candidate_count = candidate_offset;
        let candidate_end = candidate_offset
            .checked_add(candidate_count)
            .ok_or_else(|| {
                format!(
                    "generated Verilog-A instance '{}' state shape overflow",
                    self.instance_name
                )
            })?;
        let candidates = rollback
            .flags
            .get(candidate_offset..candidate_end)
            .ok_or_else(|| {
                format!(
                    "generated Verilog-A instance '{}' has malformed rollback state",
                    self.instance_name
                )
            })?;
        if candidates.iter().any(|valid| *valid) {
            return Err(format!(
                "generated Verilog-A instance '{}' ({}) has an in-flight DDT/IDT candidate; checkpoint capture requires an accepted boundary",
                self.instance_name, self.model_name
            ));
        }
        Ok(())
    }

    fn checkpoint_state(&self) -> GeneratedVerilogAInstanceCheckpoint {
        let descriptor = generated_veriloga_model_descriptor(self.model_name)
            .expect("instantiated generated model must have a descriptor");
        GeneratedVerilogAInstanceCheckpoint {
            instance_name: self.instance_name.clone(),
            model_name: self.model_name.to_string(),
            descriptor_abi_version: descriptor.abi_version,
            source_identity: descriptor.source_identity.to_string(),
            model_identity: self.kind.checkpoint_model_identity().to_string(),
            accepted_state_shape_identity: self.kind.accepted_state_shape_identity(),
            state_version: GENERATED_PERSISTENT_STATE_VERSION,
            state: self.kind.capture_persistent_state(),
            terminal_currents: self.terminal_currents.clone(),
        }
    }

    fn validate_checkpoint_state(
        &self,
        checkpoint: &GeneratedVerilogAInstanceCheckpoint,
    ) -> Result<(), String> {
        if checkpoint.instance_name != self.instance_name {
            return Err(format!(
                "instance name mismatch: captured '{}', circuit has '{}'",
                checkpoint.instance_name, self.instance_name
            ));
        }
        if checkpoint.model_name != self.model_name {
            return Err(format!(
                "model name mismatch for '{}': captured '{}', circuit has '{}'",
                self.instance_name, checkpoint.model_name, self.model_name
            ));
        }
        let descriptor = generated_veriloga_model_descriptor(self.model_name).ok_or_else(|| {
            format!(
                "generated model descriptor '{}' is unavailable",
                self.model_name
            )
        })?;
        if checkpoint.descriptor_abi_version != descriptor.abi_version {
            return Err(format!(
                "generated descriptor ABI mismatch for '{}' ({}): captured {}, circuit has {}",
                self.instance_name,
                self.model_name,
                checkpoint.descriptor_abi_version,
                descriptor.abi_version,
            ));
        }
        if checkpoint.source_identity != descriptor.source_identity {
            return Err(format!(
                "generated source identity mismatch for '{}' ({}): captured '{}', circuit has '{}'",
                self.instance_name,
                self.model_name,
                checkpoint.source_identity,
                descriptor.source_identity,
            ));
        }
        if checkpoint.model_identity != descriptor.checkpoint_identity {
            return Err(format!(
                "generated model identity mismatch for '{}' ({}): captured '{}', circuit has '{}'",
                self.instance_name,
                self.model_name,
                checkpoint.model_identity,
                descriptor.checkpoint_identity,
            ));
        }
        if checkpoint.accepted_state_shape_identity != descriptor.accepted_state_shape_identity {
            return Err(format!(
                "generated accepted-state shape identity mismatch for '{}' ({}): captured '{}', circuit has '{}'",
                self.instance_name,
                self.model_name,
                checkpoint.accepted_state_shape_identity,
                descriptor.accepted_state_shape_identity,
            ));
        }
        if checkpoint.state_version != GENERATED_PERSISTENT_STATE_VERSION {
            return Err(format!(
                "persistent-state version mismatch for '{}': captured {}, runtime requires {}",
                self.instance_name, checkpoint.state_version, GENERATED_PERSISTENT_STATE_VERSION
            ));
        }
        self.kind
            .validate_persistent_state_shape(&checkpoint.state)?;
        if checkpoint.terminal_currents.len() != self.terminal_currents.len() {
            return Err(format!(
                "terminal-current count mismatch for '{}': captured {}, circuit has {}",
                self.instance_name,
                checkpoint.terminal_currents.len(),
                self.terminal_currents.len()
            ));
        }
        if checkpoint
            .terminal_currents
            .iter()
            .any(|value| !value.is_finite())
        {
            return Err(format!(
                "terminal-current checkpoint for '{}' contains a non-finite value",
                self.instance_name
            ));
        }
        Ok(())
    }

    fn restore_checkpoint_state(
        &mut self,
        checkpoint: &GeneratedVerilogAInstanceCheckpoint,
        continuation: Option<(GeneratedSimulationParameters, usize, GeneratedAnalysisKind)>,
    ) -> Result<(), String> {
        self.validate_checkpoint_state(checkpoint)?;
        if let Some((simparams, num_nodes, analysis)) = continuation {
            // Initialization keys use temperature, analysis, and simulator
            // parameters; no solved voltage or initializer execution is needed.
            let ctx = GeneratedEvalContext::with_analysis_step_simparams_and_mode(
                &[],
                self.temperature,
                num_nodes,
                analysis,
                false,
                false,
                simparams,
                GeneratedEvaluationMode::StaticProbe,
            )
            .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
            .with_analysis_phase(self.analysis_phase);
            self.kind
                .restore_analysis_continuation_state(&checkpoint.state, &ctx)?;
        } else {
            self.kind.restore_persistent_state(&checkpoint.state)?;
        }
        self.terminal_currents
            .copy_from_slice(&checkpoint.terminal_currents);
        Ok(())
    }

    /// Instantiate a built-in outside a netlist, against explicit unknown indices.
    ///
    /// [`instantiate_builtin`] is the netlist path and needs a `CircuitData` and
    /// a `ParamContext` to resolve terminals and parameter expressions. Harnesses
    /// that drive one device directly — throughput benchmarks, the numerical
    /// oracle, model-authoring tools — already know their node and branch rows
    /// and have plain numeric overrides, so they take this instead of
    /// assembling a circuit to borrow from.
    ///
    /// `nodes` and `branches` are matrix row indices, in the generated device's
    /// own order; row 0 is ground by the usual convention.
    pub fn standalone(
        model_name: &str,
        instance_name: impl Into<String>,
        nodes: Vec<usize>,
        branches: Vec<usize>,
        temperature: Value,
        overrides: &[(String, Value)],
    ) -> Result<Self, String> {
        let model_name = builtins::builtin_names()
            .iter()
            .find(|name| name.eq_ignore_ascii_case(model_name))
            .copied()
            .ok_or_else(|| format!("'{model_name}' is not a compiled-in generated built-in"))?;
        let descriptor = builtins::descriptor(model_name)
            .ok_or_else(|| format!("'{model_name}' has no canonical model descriptor"))?;
        let external_terminals = descriptor.terminals;
        let total_nodes = descriptor.total_node_count;
        if total_nodes != external_terminals.len() + descriptor.internal_node_names.len() {
            return Err(format!(
                "'{model_name}' canonical node metadata declares {total_nodes} total nodes but has {} external and {} internal nodes",
                external_terminals.len(),
                descriptor.internal_node_names.len()
            ));
        }
        if total_nodes != nodes.len() {
            return Err(format!(
                "'{model_name}' canonical node metadata has {total_nodes} total nodes, instance has {}",
                nodes.len()
            ));
        }
        if descriptor.branch_count != branches.len() {
            return Err(format!(
                "'{model_name}' canonical branch metadata has {} branches, instance has {}",
                descriptor.branch_count,
                branches.len()
            ));
        }
        let kind = builtins::instantiate(model_name, &nodes, &branches, overrides)?
            .ok_or_else(|| format!("'{model_name}' is not compiled into this binary"))?;
        let persistent_shape = kind.capture_persistent_state();
        let ddt_state_count = persistent_shape.ddt_previous.len();
        let idt_state_count = persistent_shape.idt_previous.len();
        Ok(Self {
            model_name,
            instance_name: instance_name.into(),
            nodes,
            branches,
            temperature,
            thermal_voltage_per_kelvin: rspice_veriloga_runtime::THERMAL_VOLTAGE_PER_K,
            analysis_initial_step: false,
            analysis_phase: rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
            analysis_final_step: false,
            static_stamp_cache: Arc::new(GeneratedStaticStampCache::default()),
            terminal_currents: vec![0.0; external_terminals.len()],
            external_terminals,
            terminal_current_aliases: &[],
            initial_off: false,
            voltage_limiting: true,
            periodic_frame: None,
            initial_off_seed_pending: true,
            initial_off_seed_evaluations: 0,
            initial_off_seed_anchor: None,
            dynamic_charge_third_back: vec![0.0; ddt_state_count],
            dynamic_idt_state_count: idt_state_count,
            negative_noise_reports: Arc::default(),
            fixed_switches: 0,
            fixed_switch_kinds: 0,
            merged_terminal_currents: Box::default(),
            local_currents: Vec::new(),
            kind,
        })
    }

    /// Noise mechanisms this model declares, in evaluation order.
    #[inline]
    pub fn noise_descriptors(&self) -> &'static [GeneratedNoiseDescriptor] {
        self.kind.noise_descriptors()
    }

    /// Whether this generated artifact exposes the additive coherent-process
    /// ABI. A process with fully cancelling routing legitimately has no
    /// injections, so the process table — not the injection table — is the
    /// compatibility signal used by catalogs generated before that ABI.
    #[inline]
    #[doc(hidden)]
    pub fn has_grouped_noise_processes(&self) -> bool {
        Self::grouped_noise_capability(self.kind.grouped_noise_process_descriptors())
    }

    #[inline]
    fn grouped_noise_capability(processes: &[GeneratedNoiseProcessDescriptor]) -> bool {
        !processes.is_empty()
    }

    fn validate_grouped_noise_catalog(
        processes: &[GeneratedNoiseProcessDescriptor],
        injections: &[GeneratedNoiseInjectionDescriptor],
    ) -> Result<(), GeneratedNoiseEvaluationError> {
        for (index, process) in processes.iter().enumerate() {
            if process.process_id != index {
                return Err(GeneratedNoiseEvaluationError::ProcessIdMismatch {
                    index,
                    process_id: process.process_id,
                });
            }
        }
        if let Some(injection) = injections
            .iter()
            .find(|injection| injection.process_id >= processes.len())
        {
            return Err(GeneratedNoiseEvaluationError::ProcessIndexOutOfRange {
                index: injection.process_id,
                count: processes.len(),
            });
        }
        Ok(())
    }

    #[doc(hidden)]
    pub fn grouped_noise_process_catalog(&self) -> Vec<(usize, &'static str)> {
        if !self.has_grouped_noise_processes() {
            return Vec::new();
        }
        self.kind
            .grouped_noise_process_descriptors()
            .iter()
            .filter(|process| {
                self.kind
                    .grouped_noise_injection_descriptors()
                    .iter()
                    .any(|injection| injection.process_id == process.process_id)
            })
            .map(|process| (process.process_id, process.mechanism))
            .collect()
    }

    /// CSC locations this instance writes through, after [`Self::link_static_stamps`].
    #[inline]
    pub fn linked_slot_count(&self) -> usize {
        self.static_stamp_cache.linked_slot_count()
    }

    /// Exact currents entering the external terminals, in canonical module
    /// port order, from the most recent static device evaluation.
    #[inline]
    #[doc(hidden)]
    pub fn terminal_currents(&self) -> &[Value] {
        &self.terminal_currents
    }

    /// Canonical external terminals in Verilog-A module declaration order.
    #[inline]
    #[doc(hidden)]
    pub fn external_terminals(&self) -> &'static [GeneratedVerilogATerminalDescriptor] {
        self.external_terminals
    }

    /// Conventional SPICE lead aliases admitted by the card route that
    /// created this instance. Direct X-device instantiation has no aliases.
    #[inline]
    #[doc(hidden)]
    pub fn terminal_current_aliases(&self) -> &'static [GeneratedTerminalCurrentAlias] {
        self.terminal_current_aliases
    }

    /// The deck marked this instance with the SPICE `OFF` keyword, so its first
    /// Newton evaluation starts from the cut-off state every SPICE junction
    /// device reaches on `MODEINITJCT`.
    ///
    /// `OFF` is a solver directive, not a device parameter: no Verilog-A module
    /// declares it, and the generated instance path rejected it as an unknown
    /// parameter until this existed. The state it selects is the one
    /// `mos1load.c`, `b3ld.c:217`, `b4ld.c:316`, `vdmosload.c:116` and
    /// `bjtload.c` all write outside any compatibility gate — every junction
    /// bias zero, no channel current, no junction current — and the native
    /// MOSFET, VDMOS, JFET and BJT ports of that arm agree.
    #[inline]
    #[doc(hidden)]
    pub fn set_initially_off(&mut self, off: bool) {
        self.initial_off = off;
    }

    /// Apply Xyce's global `DEVICE VOLTLIM` policy: its `voltageLimiterFlag`
    /// gates every `$limit` an ADMS-generated device evaluates, and VBIC
    /// 1.3's initJct seed (N_DEV_ADMSbjt504va.C:4623; N_DEV_ADMSvbic13.C:
    /// 3575, 3588). Off, a Newton load evaluates the model at the solver's
    /// iterate.
    #[inline]
    #[doc(hidden)]
    pub fn set_voltage_limiting_enabled(&mut self, enabled: bool) {
        self.voltage_limiting = enabled;
    }

    /// True when the deck marked this instance `OFF`.
    #[cfg(all(test, feature = "veriloga-model-ekv-va"))]
    #[inline]
    pub(crate) fn is_initially_off(&self) -> bool {
        self.initial_off
    }

    /// True while the `OFF` startup state still owns the next evaluation.
    #[cfg(all(test, feature = "veriloga-model-ekv-va"))]
    #[inline]
    pub(crate) fn initial_off_seed_pending(&self) -> bool {
        self.initial_off && self.initial_off_seed_pending
    }

    /// Solution vector this instance is evaluated at while its `OFF` startup
    /// state is live, or `None` once the state has been retired.
    ///
    /// A generated module reads its terminals through the shared solution
    /// slice, so the cut-off state is expressed by handing the evaluation a
    /// copy of that slice with this instance's own unknowns zeroed. Every
    /// branch voltage the module can form across its own nodes is then exactly
    /// zero, which is the cut-off state; a thermal node's rise is zero for the
    /// same reason, which is what a device carrying no current dissipates.
    /// Zero rather than the source potential is what makes the two agree even
    /// when a terminal is ground, whose entry no vector carries.
    ///
    /// The anchor is a starting point, not a clamp: it is retired as soon as
    /// Newton moves the instance's terminals, and after two evaluations
    /// regardless, so an instance whose terminals an ideal source pins does not
    /// report cut off forever.
    fn initial_off_anchor(
        &mut self,
        voltages: &[Value],
        num_nodes: usize,
        evaluation_mode: GeneratedEvaluationMode,
    ) -> Option<Vec<Value>> {
        if !self.initial_off
            || !self.initial_off_seed_pending
            || evaluation_mode != GeneratedEvaluationMode::NewtonLimited
        {
            return None;
        }
        let terminals = self
            .nodes
            .iter()
            .map(|&node| {
                if node == 0 {
                    0.0
                } else {
                    voltages.get(node - 1).copied().unwrap_or(0.0)
                }
            })
            .collect::<Vec<_>>();
        let moved = self
            .initial_off_seed_anchor
            .as_ref()
            .is_some_and(|previous| *previous != terminals);
        if moved || self.initial_off_seed_evaluations >= 2 {
            self.initial_off_seed_pending = false;
            self.initial_off_seed_anchor = None;
            return None;
        }
        self.initial_off_seed_evaluations += 1;
        self.initial_off_seed_anchor = Some(terminals);

        let mut anchor = voltages.to_vec();
        for &node in &self.nodes {
            if node > 0
                && let Some(slot) = anchor.get_mut(node - 1)
            {
                *slot = 0.0;
            }
        }
        for &branch in &self.branches {
            if branch > 0
                && let Some(slot) = anchor.get_mut(num_nodes + branch - 1)
            {
                *slot = 0.0;
            }
        }
        Some(anchor)
    }

    #[doc(hidden)]
    pub fn set_terminal_current_aliases(
        &mut self,
        aliases: &'static [GeneratedTerminalCurrentAlias],
    ) -> Result<(), String> {
        for alias in aliases {
            if !self
                .external_terminals
                .iter()
                .any(|terminal| terminal.name.eq_ignore_ascii_case(alias.terminal))
            {
                return Err(format!(
                    "generated Verilog-A model '{}' cannot map conventional current '{}' to absent terminal '{}'",
                    self.model_name, alias.parameter, alias.terminal
                ));
            }
        }
        self.terminal_current_aliases = aliases;
        Ok(())
    }

    /// What a shooting period map needs to know of this instance's state,
    /// read from the stamp pattern the generator took from the model's own
    /// calls, so it holds whatever the parameters and bias.
    #[doc(hidden)]
    pub fn periodic_structure(&self) -> GeneratedPeriodicStructure {
        let Some(descriptor) = builtins::descriptor(self.model_name) else {
            return GeneratedPeriodicStructure::default();
        };
        let pattern = descriptor.stamp_pattern;
        let nodes = descriptor.total_node_count.min(self.nodes.len());
        let mut structure = GeneratedPeriodicStructure::default();
        for (local, &branch) in self.branches.iter().enumerate() {
            if branch == 0 {
                continue;
            }
            let axis = descriptor.total_node_count + local;
            let mut terminals = pattern
                .resistive
                .iter()
                .filter(|&&(row, column)| column == axis && row < nodes)
                .map(|&(row, _)| self.nodes[row]);
            match (terminals.next(), terminals.next()) {
                (Some(pos), Some(neg)) if pos != neg => structure.ties.push((pos, neg)),
                (Some(pos), None) if pos != 0 => structure.ties.push((pos, 0)),
                _ => {}
            }
            if pattern
                .reactive
                .iter()
                .any(|&(row, column)| row == axis || column == axis)
            {
                structure.flux_branches.push(branch);
            }
        }
        structure.state_nodes = pattern
            .reactive
            .iter()
            .chain(pattern.dynamic)
            .filter(|&&(_, column)| column < nodes)
            .map(|&(_, column)| self.nodes[column])
            .filter(|&node| node > 0)
            .chain(self.non_electrical_node_indices())
            .collect();
        structure.state_nodes.sort_unstable();
        structure.state_nodes.dedup();
        structure
    }

    /// The source branches of [`GeneratedPeriodicStructure::flux_branches`]
    /// that store flux at the instance's parameters, as 1-based solution
    /// branch indices: a `ddt` operand of the model moves when that branch's
    /// current does. Probed at zero bias on a copy, so the live instance is
    /// untouched; a model that cannot be evaluated there is taken to store
    /// flux in every one.
    #[doc(hidden)]
    pub fn flux_storing_branches(
        &self,
        num_nodes: usize,
        simparams: GeneratedSimulationParameters,
    ) -> Vec<usize> {
        let flux_branches = self.periodic_structure().flux_branches;
        let Some(&last) = flux_branches.iter().max() else {
            return Vec::new();
        };
        let mut solution = vec![0.0; num_nodes + last];
        let Some(at_rest) = self.dynamic_charges_at(&solution, num_nodes, simparams) else {
            return flux_branches;
        };
        flux_branches
            .into_iter()
            .filter(|&branch| {
                solution[num_nodes + branch - 1] = 1.0;
                let moved = self
                    .dynamic_charges_at(&solution, num_nodes, simparams)
                    .is_none_or(|carrying| carrying.current != at_rest.current);
                solution[num_nodes + branch - 1] = 0.0;
                moved
            })
            .collect()
    }

    /// [`Self::periodic_structure`] at the instance's parameters, which
    /// choose each switch branch's arm. A source current whose equation
    /// reads the branch voltage and not the current itself, and which enters
    /// only the nodes its branch joins, is a potential arm's: it ties those
    /// nodes, and the period start solves it from theirs. A private unknown
    /// in that arm leaves [`GeneratedPeriodicStructure::state_nodes`]: fixed
    /// as a state, it would free the very voltage its equation holds. A bound
    /// branch in its flow arm ties nothing (a thermal node a disabled
    /// self-heating would ground keeps its capacitance's state). Probed at
    /// zero bias on a copy, as [`Self::flux_storing_branches`] is; a model that cannot
    /// be evaluated there keeps the stamp pattern's reading.
    #[doc(hidden)]
    pub fn periodic_structure_at_rest(
        &self,
        matrix_size: usize,
        num_nodes: usize,
        simparams: GeneratedSimulationParameters,
    ) -> GeneratedPeriodicStructure {
        let mut structure = self.periodic_structure();
        let Some(descriptor) = builtins::descriptor(self.model_name) else {
            return structure;
        };
        // Each source current's solution column, with the private node it
        // occupies (a bound branch occupies none).
        let currents: Vec<(usize, Option<usize>)> = self
            .branches
            .iter()
            .filter(|&&branch| branch > 0)
            .map(|&branch| (num_nodes + branch - 1, None))
            .chain(
                self.non_electrical_node_indices()
                    .map(|node| (node - 1, Some(node))),
            )
            .filter(|&(column, _)| column < matrix_size)
            .collect();
        if currents.is_empty() {
            return structure;
        }
        let pattern = descriptor.stamp_pattern;
        let axis = |local: usize| {
            if local < descriptor.total_node_count {
                self.nodes
                    .get(local)
                    .copied()
                    .filter(|&node| node > 0)
                    .map(|node| node - 1)
            } else {
                self.branches
                    .get(local - descriptor.total_node_count)
                    .copied()
                    .filter(|&branch| branch > 0)
                    .map(|branch| num_nodes + branch - 1)
            }
        };
        let triplets: Vec<_> = pattern
            .resistive
            .iter()
            .chain(pattern.dynamic)
            .chain(pattern.reactive)
            .filter_map(|&(row, column)| Some((axis(row)?, axis(column)?, 0.0)))
            .filter(|&(row, column, _)| row < matrix_size && column < matrix_size)
            .collect();
        let Ok(mut matrix) = StaticMatrix::from_triplets(matrix_size, matrix_size, &triplets)
        else {
            return structure;
        };
        let mut probe = std::borrow::Cow::Borrowed(self);
        let probe = probe.to_mut();
        probe.link_static_stamps(&matrix, num_nodes);
        let mut rhs = vec![0.0; matrix_size];
        let voltages = vec![0.0; matrix_size];
        if probe
            .stamp_probe(
                &mut matrix,
                &mut rhs,
                &voltages,
                num_nodes,
                GeneratedAnalysisKind::Dc,
                simparams,
            )
            .is_err()
        {
            return structure;
        }
        // Per current: whether its own equation reads it, and the nodes it
        // enters with unit sign (a probe of it elsewhere reads it at other
        // weights, and a private node is no terminal).
        let mut reads_itself = vec![false; currents.len()];
        let mut enters: Vec<Vec<(usize, Value)>> = vec![Vec::new(); currents.len()];
        for (row, column, value) in matrix.stored_entries() {
            if value == 0.0 {
                continue;
            }
            let Some(slot) = currents.iter().position(|&(current, _)| current == column) else {
                continue;
            };
            if row == column {
                reads_itself[slot] = true;
            } else if row < num_nodes
                && value.abs() == 1.0
                && !currents.iter().any(|&(_, node)| node == Some(row + 1))
            {
                enters[slot].push((row + 1, value));
            }
        }
        structure.ties.clear();
        let mut sources = Vec::new();
        for (slot, &(_, node)) in currents.iter().enumerate() {
            if reads_itself[slot] {
                continue;
            }
            let tie = match enters[slot][..] {
                [(pos, _)] => (pos, 0),
                [(pos, first), (neg, second)] if second == -first => (pos, neg),
                _ => continue,
            };
            structure.ties.push(tie);
            sources.extend(node);
        }
        structure.state_nodes.retain(|node| !sources.contains(node));
        structure
    }

    /// Bound circuit node IDs occupied by private mathematical states.
    #[doc(hidden)]
    pub fn non_electrical_node_indices(&self) -> impl Iterator<Item = usize> + '_ {
        let external_count = self.terminal_currents.len();
        builtins::descriptor(self.model_name)
            .map_or(&[][..], |descriptor| descriptor.internal_state_nodes)
            .iter()
            .map(move |&index| self.nodes[external_count + index])
            .filter(|&node| node > 0)
    }

    /// Translate declared physical limits after topology and terminal binding.
    #[doc(hidden)]
    pub fn bound_node_tolerances(&self) -> impl Iterator<Item = (usize, NatureTolerances)> + '_ {
        builtins::descriptor(self.model_name)
            .map_or(&[][..], |descriptor| descriptor.node_tolerances)
            .iter()
            .map(|&(index, limits)| (self.nodes[index], limits))
    }

    /// Each terminal whose potential is not a voltage, with the circuit node
    /// it sits on and that potential's units. The shipped models declare only
    /// `electrical` and `thermal` terminals.
    pub fn non_voltage_terminals(&self) -> impl Iterator<Item = (usize, &'static str)> + '_ {
        builtins::descriptor(self.model_name)
            .map_or(&[][..], |descriptor| descriptor.terminals)
            .iter()
            .zip(&self.nodes)
            .filter(|(terminal, _)| terminal.discipline.eq_ignore_ascii_case("thermal"))
            .map(|(_, &node)| (node, "K"))
    }

    /// The circuit node of each terminal whose potential is a voltage.
    #[doc(hidden)]
    pub fn voltage_terminals(&self) -> impl Iterator<Item = usize> + '_ {
        builtins::descriptor(self.model_name)
            .map_or(&[][..], |descriptor| descriptor.terminals)
            .iter()
            .zip(&self.nodes)
            .filter(|(terminal, _)| !terminal.discipline.eq_ignore_ascii_case("thermal"))
            .map(|(_, &node)| node)
    }

    /// Canonical internal-node names paired with their circuit node IDs.
    /// External terminals occupy the prefix of `nodes`.
    #[doc(hidden)]
    pub fn internal_nodes(&self) -> impl Iterator<Item = (&'static str, usize)> + '_ {
        let external_count = self.terminal_currents.len();
        builtins::descriptor(self.model_name)
            .map_or(&[][..], |descriptor| descriptor.internal_node_names)
            .iter()
            .copied()
            .zip(self.nodes.iter().copied().skip(external_count))
    }

    #[inline]
    pub(crate) fn is_converged(&self) -> bool {
        self.kind.limiter_converged()
    }

    /// Whether the model limits its own junction iterates through an active
    /// `$limit`, as a SPICE device does with pnjlim: never with voltage
    /// limiting off.
    #[inline]
    #[doc(hidden)]
    pub fn limits_newton_steps(&self) -> bool {
        self.voltage_limiting && self.kind.limits_newton_steps()
    }

    #[inline]
    pub fn link_static_stamps(&mut self, matrix: &StaticMatrix, num_nodes: usize) {
        Arc::make_mut(&mut self.static_stamp_cache).link(
            matrix,
            &self.nodes,
            &self.branches,
            num_nodes,
        );
    }

    /// Evaluate this instance's noise sources at a bias point.
    ///
    /// Public for the same reason as the stamp entry points beside it: the
    /// noise power spectral densities are part of what a generated device
    /// computes, so anything auditing a model — a fingerprint capture, a
    /// noise-contribution report — has to be able to observe them without
    /// running an analysis around them.
    pub fn evaluate_noise_sources(
        &self,
        voltages: &[Value],
        num_nodes: usize,
        simparams: GeneratedSimulationParameters,
    ) -> Result<Vec<BuiltinEvaluatedNoiseSource>, BuiltinNoiseEvaluationError> {
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            voltages,
            self.temperature,
            num_nodes,
            GeneratedAnalysisKind::Noise,
            self.analysis_initial_step,
            self.analysis_final_step,
            simparams,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase);
        let descriptors = self.kind.noise_descriptors();
        let mut evaluated = Vec::with_capacity(descriptors.len());
        let mut visitor_error = None;
        self.kind
            .evaluate_noise_sources(
                &ctx,
                &mut |index, evaluation: GeneratedNoiseEvaluationRef<'_>| {
                    let Some(descriptor) = descriptors.get(index).copied() else {
                        visitor_error = Some(BuiltinNoiseEvaluationError::Evaluation {
                            index,
                            mechanism: "<missing descriptor>",
                            source: GeneratedNoiseEvaluationError::SourceIndexOutOfRange {
                                index,
                                count: descriptors.len(),
                            },
                        });
                        return false;
                    };
                    let mapped = match descriptor.map_topology(&self.nodes, &self.branches) {
                        Ok(mapped) => mapped,
                        Err(source) => {
                            visitor_error = Some(BuiltinNoiseEvaluationError::Topology {
                                index,
                                mechanism: descriptor.mechanism,
                                source,
                            });
                            return false;
                        }
                    };
                    evaluated.push(BuiltinEvaluatedNoiseSource {
                        mapped,
                        evaluation: evaluation.to_owned(),
                    });
                    true
                },
            )
            .map_err(|source| {
                let (index, mechanism) = match &source {
                    GeneratedNoiseEvaluationError::Evaluation { .. } => (0, "<evaluation>"),
                    GeneratedNoiseEvaluationError::UninitializedAnalogState => {
                        (0, "<analog initialization>")
                    }
                    GeneratedNoiseEvaluationError::SourceIndexOutOfRange { index, .. }
                    | GeneratedNoiseEvaluationError::NonFinite { index, .. }
                    | GeneratedNoiseEvaluationError::NegativePower { index, .. } => (
                        *index,
                        descriptors
                            .get(*index)
                            .map_or("<missing descriptor>", |descriptor| descriptor.mechanism),
                    ),
                    GeneratedNoiseEvaluationError::InvalidMultiplicity { .. } => {
                        (0, "<device multiplicity>")
                    }
                    GeneratedNoiseEvaluationError::InvalidFrequency { .. } => (0, "<frequency>"),
                    GeneratedNoiseEvaluationError::NonFiniteGain { process, .. } => (
                        *process,
                        self.kind
                            .grouped_noise_process_descriptors()
                            .get(*process)
                            .and_then(|descriptor| descriptor.label)
                            .unwrap_or("<grouped process>"),
                    ),
                    GeneratedNoiseEvaluationError::ProcessIndexOutOfRange { index, .. } => {
                        (*index, "<grouped process>")
                    }
                    GeneratedNoiseEvaluationError::ProcessIdMismatch { index, .. } => {
                        (*index, "<grouped process>")
                    }
                    GeneratedNoiseEvaluationError::InjectionIndexOutOfRange { process, .. }
                    | GeneratedNoiseEvaluationError::InjectionProcessMismatch { process, .. } => {
                        (*process, "<grouped process>")
                    }
                };
                BuiltinNoiseEvaluationError::Evaluation {
                    index,
                    mechanism,
                    source,
                }
            })?;
        // A stopped run is recorded on the context rather than returned,
        // because generated noise schedules are split into helpers that cannot
        // propagate a `Result`. It outranks any per-source problem the visitor
        // saw: the loop that saw it broke off, so what followed is not a result.
        if let Some(GeneratedEvaluationError::Aborted { .. }) = ctx.take_evaluation_error() {
            return Err(BuiltinNoiseEvaluationError::Aborted);
        }
        if let Some(error) = visitor_error {
            return Err(error);
        }
        debug_assert_eq!(evaluated.len(), descriptors.len());
        Ok(evaluated)
    }

    /// The module's operating-point outputs, in source declaration order.
    #[doc(hidden)]
    pub fn output_descriptors(
        &self,
    ) -> &'static [rspice_veriloga_runtime::GeneratedVerilogAOutputDescriptor] {
        self.kind.output_descriptors()
    }

    /// Each operating-point output at `solution`, in
    /// [`Self::output_descriptors`] order and scaled by the instance's
    /// multiplicity as its declaration says.
    ///
    /// The module computes them from what its most recent static evaluation
    /// recorded: at a converged point, the load the solver accepted
    /// `solution` from, as a SPICE device reports its operating point. The
    /// load only records; nothing is computed until this asks.
    #[doc(hidden)]
    pub fn operating_point_outputs(&self, solution: &[Value], num_nodes: usize) -> Vec<Value> {
        let mut outputs = vec![0.0; self.kind.output_descriptors().len()];
        if !outputs.is_empty() {
            let ctx = GeneratedEvalContext::new(solution, self.temperature, num_nodes)
                .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin);
            self.kind.operating_point_outputs(&ctx, &mut outputs);
        }
        outputs
    }

    /// Whether this is the first negative power the run meets for the grouped
    /// noise process `mechanism`; every copy of the instance shares the answer.
    #[doc(hidden)]
    pub fn first_negative_noise_power(&self, mechanism: &'static str) -> bool {
        self.negative_noise_reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(mechanism)
    }

    /// Every grouped noise process at `voltages` and `frequency_hz`.
    ///
    /// `periodic`, when given, supplies the output of each operator site
    /// harmonic balance carries as an unknown of its own (see
    /// [`Self::harmonic_balance_periodic_sites`]), so a process whose power or
    /// gain depends on one reads a periodic orbit's value there; without it a
    /// carried `ddt` is zero and a carried `idt` its initial condition, as at
    /// an operating point.
    #[doc(hidden)]
    pub fn evaluate_noise_processes_at_frequency(
        &self,
        voltages: &[Value],
        num_nodes: usize,
        frequency_hz: Value,
        simparams: GeneratedSimulationParameters,
        periodic: Option<&rspice_veriloga_runtime::GeneratedPeriodicFrame>,
    ) -> Result<Vec<BuiltinEvaluatedNoiseProcess>, BuiltinNoiseEvaluationError> {
        if !self.has_grouped_noise_processes() {
            return Ok(Vec::new());
        }
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            voltages,
            self.temperature,
            num_nodes,
            GeneratedAnalysisKind::Noise,
            self.analysis_initial_step,
            self.analysis_final_step,
            simparams,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase)
        .with_periodic_frame(periodic);
        let processes = self.kind.grouped_noise_process_descriptors();
        let injections = self.kind.grouped_noise_injection_descriptors();
        Self::validate_grouped_noise_catalog(processes, injections).map_err(|source| {
            let index = match source {
                GeneratedNoiseEvaluationError::ProcessIdMismatch { index, .. }
                | GeneratedNoiseEvaluationError::ProcessIndexOutOfRange { index, .. } => index,
                _ => unreachable!("grouped catalog validator returned a non-catalog error"),
            };
            BuiltinNoiseEvaluationError::Evaluation {
                index,
                mechanism: processes
                    .get(index)
                    .and_then(|descriptor| descriptor.label)
                    .unwrap_or("<grouped process>"),
                source,
            }
        })?;
        let mut evaluated = Vec::with_capacity(processes.len());
        let mut visitor_error = None;
        self.kind
            .evaluate_noise_processes_at_frequency(
                &ctx,
                frequency_hz,
                &mut |index, evaluation: GeneratedNoiseProcessEvaluationRef<'_>| {
                    let Some(descriptor) = processes.get(index).copied() else {
                        visitor_error = Some(BuiltinNoiseEvaluationError::Evaluation {
                            index,
                            mechanism: "<missing grouped process>",
                            source: GeneratedNoiseEvaluationError::ProcessIndexOutOfRange {
                                index,
                                count: processes.len(),
                            },
                        });
                        return false;
                    };
                    if descriptor.process_id != index {
                        visitor_error = Some(BuiltinNoiseEvaluationError::Evaluation {
                            index,
                            mechanism: descriptor.label.unwrap_or("<grouped process>"),
                            source: GeneratedNoiseEvaluationError::ProcessIdMismatch {
                                index,
                                process_id: descriptor.process_id,
                            },
                        });
                        return false;
                    }
                    let mechanism = descriptor.label.unwrap_or("<grouped process>");
                    let mut mapped_injections = Vec::with_capacity(evaluation.injections.len());
                    for injection in evaluation.injections {
                        let Some(injection_descriptor) =
                            injections.get(injection.descriptor).copied()
                        else {
                            visitor_error = Some(BuiltinNoiseEvaluationError::Evaluation {
                                index,
                                mechanism,
                                source: GeneratedNoiseEvaluationError::InjectionIndexOutOfRange {
                                    process: descriptor.process_id,
                                    injection: injection.descriptor,
                                    count: injections.len(),
                                },
                            });
                            return false;
                        };
                        if injection_descriptor.process_id != descriptor.process_id {
                            visitor_error = Some(BuiltinNoiseEvaluationError::Evaluation {
                                index,
                                mechanism,
                                source: GeneratedNoiseEvaluationError::InjectionProcessMismatch {
                                    process: descriptor.process_id,
                                    injection: injection.descriptor,
                                    owner: injection_descriptor.process_id,
                                },
                            });
                            return false;
                        }
                        let mapped =
                            match injection_descriptor.map_topology(&self.nodes, &self.branches) {
                                Ok(mapped) => mapped,
                                Err(source) => {
                                    visitor_error = Some(BuiltinNoiseEvaluationError::Topology {
                                        index: injection.descriptor,
                                        mechanism,
                                        source,
                                    });
                                    return false;
                                }
                            };
                        mapped_injections.push(BuiltinEvaluatedNoiseInjection {
                            mapped,
                            gain: injection.gain,
                        });
                    }
                    evaluated.push(BuiltinEvaluatedNoiseProcess {
                        descriptor,
                        active: evaluation.active,
                        psd: evaluation.psd,
                        exponent: evaluation.exponent,
                        table_operands: evaluation.table_operands.to_vec(),
                        injections: mapped_injections,
                    });
                    true
                },
            )
            .map_err(|source| {
                let (index, mechanism) = match &source {
                    GeneratedNoiseEvaluationError::Evaluation { .. } => (0, "<evaluation>"),
                    GeneratedNoiseEvaluationError::UninitializedAnalogState => {
                        (0, "<analog initialization>")
                    }
                    GeneratedNoiseEvaluationError::SourceIndexOutOfRange { index, .. }
                    | GeneratedNoiseEvaluationError::NonFinite { index, .. }
                    | GeneratedNoiseEvaluationError::NegativePower { index, .. }
                    | GeneratedNoiseEvaluationError::ProcessIndexOutOfRange { index, .. }
                    | GeneratedNoiseEvaluationError::ProcessIdMismatch { index, .. } => (
                        *index,
                        processes
                            .get(*index)
                            .and_then(|descriptor| descriptor.label)
                            .unwrap_or("<grouped process>"),
                    ),
                    GeneratedNoiseEvaluationError::InjectionIndexOutOfRange { process, .. }
                    | GeneratedNoiseEvaluationError::InjectionProcessMismatch { process, .. }
                    | GeneratedNoiseEvaluationError::NonFiniteGain { process, .. } => (
                        *process,
                        processes
                            .get(*process)
                            .and_then(|descriptor| descriptor.label)
                            .unwrap_or("<grouped process>"),
                    ),
                    GeneratedNoiseEvaluationError::InvalidMultiplicity { .. } => {
                        (0, "<device multiplicity>")
                    }
                    GeneratedNoiseEvaluationError::InvalidFrequency { .. } => (0, "<frequency>"),
                };
                BuiltinNoiseEvaluationError::Evaluation {
                    index,
                    mechanism,
                    source,
                }
            })?;
        if let Some(GeneratedEvaluationError::Aborted { .. }) = ctx.take_evaluation_error() {
            return Err(BuiltinNoiseEvaluationError::Aborted);
        }
        if let Some(error) = visitor_error {
            return Err(error);
        }
        debug_assert_eq!(evaluated.len(), processes.len());
        Ok(evaluated)
    }

    #[inline]
    pub fn stamp(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        self.stamp_with_mode(
            matrix,
            rhs,
            voltages,
            num_nodes,
            GeneratedEvaluationRequest {
                analysis,
                simparams,
                evaluation_mode: GeneratedEvaluationMode::default_for_analysis(analysis),
            },
        )
    }

    /// Stamp with Newton limiting disabled.
    ///
    /// A limited stamp is a function of both the bias and the previous iterate,
    /// which is correct inside Newton and useless to anything that needs the
    /// device's own constitutive relation: a numerical derivative of a limited
    /// stamp differentiates the limiter. Callers that must observe the model
    /// itself — the derivative oracle in `rspice-conformance`'s Verilog-A
    /// suite, small-signal probes — take this entry point instead.
    #[inline]
    pub fn stamp_probe(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        self.stamp_with_mode(
            matrix,
            rhs,
            voltages,
            num_nodes,
            GeneratedEvaluationRequest {
                analysis,
                simparams,
                evaluation_mode: GeneratedEvaluationMode::StaticProbe,
            },
        )
    }

    /// Like [`Self::stamp_probe`], accumulating the physical residual `-F(x)`
    /// in `rhs`. This exposes the model's own contributions before rounding
    /// in the assembled Jacobian can affect a numerical derivative.
    #[inline]
    pub fn stamp_physical_probe(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        self.stamp_in_form(
            matrix,
            rhs,
            voltages,
            num_nodes,
            GeneratedEvaluationRequest {
                analysis,
                simparams,
                evaluation_mode: GeneratedEvaluationMode::StaticProbe,
            },
            false,
            true,
            None,
        )
    }

    fn stamp_with_mode(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
    ) -> Result<(), GeneratedEvaluationError> {
        let record_tasks = request.evaluation_mode == GeneratedEvaluationMode::NewtonLimited;
        self.stamp_with_task_recording(matrix, rhs, voltages, num_nodes, request, record_tasks)
    }

    fn stamp_with_task_recording(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
    ) -> Result<(), GeneratedEvaluationError> {
        self.stamp_in_form(
            matrix,
            rhs,
            voltages,
            num_nodes,
            request,
            record_tasks,
            false,
            None,
        )
    }

    /// Evaluate and stamp; `physical_rhs` writes the instance's physical
    /// residual to `rhs` in place of its companion (see
    /// [`rspice_veriloga_runtime::GeneratedStamper::with_physical_rhs`]).
    #[allow(clippy::too_many_arguments)]
    fn stamp_in_form(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        voltages: &[Value],
        num_nodes: usize,
        request: GeneratedEvaluationRequest,
        record_tasks: bool,
        physical_rhs: bool,
        observe: Option<&mut dyn FnMut(usize, Value)>,
    ) -> Result<(), GeneratedEvaluationError> {
        let GeneratedEvaluationRequest {
            analysis,
            simparams,
            evaluation_mode,
        } = request;
        if !self
            .static_stamp_cache
            .axis_indices_match(&self.nodes, &self.branches, num_nodes)
        {
            let cache = Arc::make_mut(&mut self.static_stamp_cache);
            cache.rebuild_axis_indices(&self.nodes, &self.branches, num_nodes);
            cache.clear_linked_slots();
        }
        // An `OFF` instance is linearized at its cut-off state rather than at
        // the solver's iterate. Evaluation and stamp share the same anchor, so
        // the tangent plane the matrix receives is the device's own at that
        // state, exactly as a native junction device's first load is.
        let initial_off_anchor = self.initial_off_anchor(voltages, num_nodes, evaluation_mode);
        // A physical residual is formed at the solver's iterate even where
        // the model is linearized at its anchor.
        let physical_iterate = initial_off_anchor.is_some().then_some(voltages);
        let voltages = initial_off_anchor.as_deref().unwrap_or(voltages);
        let ctx = GeneratedEvalContext::with_analysis_step_simparams_and_mode(
            voltages,
            self.temperature,
            num_nodes,
            analysis,
            self.analysis_initial_step,
            self.analysis_final_step,
            simparams,
            evaluation_mode,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase)
        .with_analog_task_recording(record_tasks)
        .with_voltage_limiting(self.voltage_limiting)
        .with_periodic_frame(self.periodic_frame.as_deref());
        // A StaticDaeProbe is a discarded F(x)-B(t) observation used by the
        // OneStep history path. It must not replace any candidate produced by
        // the preceding complete transient evaluation, including ordinary
        // event-controlled variables, DDT/IDT history, or limiter anchors.
        let static_dae_probe = evaluation_mode == GeneratedEvaluationMode::StaticDaeProbe;
        let static_dae_state = static_dae_probe.then(|| self.kind.capture_rollback_state());
        // Static history observes the settled candidate, including event
        // variables and integration state. Only a new dynamic evaluation
        // restarts those lanes from accepted history.
        if ctx.dynamic_operators_enabled() {
            self.kind.begin_stateful_evaluation();
        }
        // Generated code refuses checked faults before stamping. Ordinary
        // floating-point arithmetic and the sink's own linearization can
        // still overflow. Reject that whole assembly before a solve.
        let non_finite_contribution = if static_dae_probe {
            // OneStep history capture evaluates only F(x)-B(t), with dynamic
            // operators intentionally suppressed. It is not a physical
            // device operating point and must not replace the complete lead
            // currents retained by the preceding accepted transient stamp.
            let mut stamper = GeneratedStamper::new_with_static_cache(
                matrix,
                rhs,
                voltages,
                self.static_stamp_cache.as_ref(),
            );
            if physical_rhs {
                stamper = stamper.with_physical_rhs(physical_iterate);
            }
            if let Some(observe) = observe {
                stamper = stamper.with_flow_observer(observe);
            }
            self.kind.stamp(&ctx, &mut stamper);
            stamper.non_finite_contribution()
        } else {
            // With nodes merged onto a terminal, the stamper observes every
            // local node and the merged ones fold onto their terminals.
            let currents = if self.merged_terminal_currents.is_empty() {
                self.terminal_currents.fill(0.0);
                &mut self.terminal_currents[..]
            } else {
                self.local_currents.fill(0.0);
                &mut self.local_currents[..]
            };
            let mut stamper = GeneratedStamper::new_with_static_cache_and_terminal_currents(
                matrix,
                rhs,
                voltages,
                self.static_stamp_cache.as_ref(),
                currents,
            );
            if physical_rhs {
                stamper = stamper.with_physical_rhs(physical_iterate);
            }
            if let Some(observe) = observe {
                stamper = stamper.with_flow_observer(observe);
            }
            self.kind.stamp(&ctx, &mut stamper);
            let non_finite = stamper.non_finite_contribution();
            if !self.merged_terminal_currents.is_empty() {
                let external = self.terminal_currents.len();
                self.terminal_currents
                    .copy_from_slice(&self.local_currents[..external]);
                for &(internal, terminal) in self.merged_terminal_currents.iter() {
                    self.terminal_currents[terminal] += self.local_currents[internal];
                }
            }
            non_finite
        };
        // A fixed switch has no unknown to fall back on: once its arm moves,
        // the circuit this instance was built into is no longer the model's.
        // The arms are read through the model's own stages, which report
        // nothing once an evaluation has failed: that failure, at a trial
        // iterate the solver recovers from, stays the model's to report.
        let arm_moved = self.fixed_switches != 0 && !ctx.evaluation_failed() && {
            let kinds = self.kind.private_switch_kinds(&ctx);
            !ctx.evaluation_failed() && (kinds ^ self.fixed_switch_kinds) & self.fixed_switches != 0
        };
        let evaluation_error = ctx.take_evaluation_error();
        if let Some(state) = static_dae_state.as_ref() {
            self.kind.restore_rollback_state(state);
        }
        if arm_moved {
            return Err(GeneratedEvaluationError::FixedSwitchArmMoved);
        }
        match evaluation_error {
            Some(error) => Err(error),
            // A typed refusal the module raised for itself is the more
            // specific diagnostic and names the operator; the audit only
            // speaks when nothing else did.
            None => match non_finite_contribution {
                Some(target) => Err(GeneratedEvaluationError::NonFiniteContribution { target }),
                None => Ok(()),
            },
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_temperature(&mut self, temperature: Value) {
        let _ = self.try_set_thermal_context(temperature, self.thermal_voltage_per_kelvin);
    }

    /// Give `$vt` the k/q the run's dialect gives Verilog-A (see
    /// `SpiceDialect::verilog_a_physical_constants`). Set once, beside the
    /// temperature, before the instance is first evaluated.
    #[inline]
    #[doc(hidden)]
    pub fn set_thermal_voltage_per_kelvin(&mut self, thermal_voltage_per_kelvin: Value) {
        let _ = self.try_set_thermal_context(self.temperature, thermal_voltage_per_kelvin);
    }

    /// Update the parameter setup and the values seen by the analog process
    /// together. A failed range check leaves both at their previous values.
    pub fn try_set_thermal_context(
        &mut self,
        temperature: Value,
        thermal_voltage_per_kelvin: Value,
    ) -> Result<(), String> {
        self.kind
            .set_thermal_context(temperature, thermal_voltage_per_kelvin)?;
        self.temperature = temperature;
        self.thermal_voltage_per_kelvin = thermal_voltage_per_kelvin;
        Ok(())
    }

    /// Start a fresh analysis without changing the model's configuration.
    pub fn begin_analysis(
        &mut self,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
        num_nodes: usize,
    ) -> Result<(), GeneratedEvaluationError> {
        // Access functions are forbidden in pre-simulation initialization,
        // so initialization requires no solution-sized voltage buffer.
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            &[],
            self.temperature,
            num_nodes,
            analysis,
            false,
            false,
            simparams,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase);
        self.kind.begin_analysis(&ctx);
        if let Some(error) = ctx.take_evaluation_error() {
            return Err(error);
        }
        self.analysis_initial_step = false;
        self.analysis_final_step = false;
        self.terminal_currents.fill(0.0);
        self.dynamic_charge_third_back.fill(0.0);
        self.initial_off_seed_pending = true;
        self.initial_off_seed_evaluations = 0;
        self.initial_off_seed_anchor = None;
        Ok(())
    }

    #[inline]
    pub fn set_timepoint(
        &mut self,
        time: Value,
        timestep: Value,
        ddt_coefficients: GeneratedDdtCoefficients,
    ) {
        self.kind.set_timepoint(time, timestep, ddt_coefficients);
    }

    /// Select the analysis boundary events for the next evaluation.
    ///
    /// Standalone callers must mark the initial operating point so models can
    /// initialize values in `@(initial_step)`, just as the circuit driver does.
    #[inline]
    pub fn set_analysis_step(&mut self, initial: bool, final_step: bool) {
        self.analysis_initial_step = initial;
        self.analysis_final_step = final_step;
    }

    /// Accept a successfully evaluated standalone instance's candidate state.
    ///
    /// Call after the initial operating point before clearing `initial_step`,
    /// so event-controlled initialization survives subsequent evaluations.
    /// Circuit drivers validate and accept the complete collection atomically.
    pub fn advance_state(&mut self) -> Result<(), String> {
        self.validate_advance_state()?;
        self.apply_validated_advance_state();
        Ok(())
    }

    #[inline]
    fn validate_advance_state(&self) -> Result<(), String> {
        self.kind.validate_advance_state()
    }

    #[inline]
    fn apply_validated_advance_state(&mut self) {
        // The rotation about to run promotes older to previous and drops what
        // older held, so this is the only moment the fourth charge point still
        // exists. Taking it here is what lets an order-two truncation estimate
        // read four accepted points from a model that stores two.
        //
        // A site's first accepted point has no fourth charge behind it, and a
        // zero is not a neutral placeholder for one: it is a full-scale step
        // away from the operating-point charge the other three lanes hold, and
        // the third-order divided difference built from it collapses the
        // timestep. The rotation itself seeds an uninitialized site's older
        // lane from the candidate input rather than from a zero, so the fourth
        // point takes the same seed and the differences start flat, exactly as
        // the native families' operating-point seeding makes them.
        if !self.dynamic_charge_third_back.is_empty() {
            let retiring = self.kind.capture_rollback_state();
            if let Some(lanes) = GeneratedDdtLanes::of(
                &retiring,
                self.dynamic_charge_third_back.len(),
                self.dynamic_idt_state_count,
            ) {
                for (index, third_back) in self.dynamic_charge_third_back.iter_mut().enumerate() {
                    if lanes.candidate_valid[index] {
                        *third_back = if lanes.initialized[index] {
                            lanes.older[index]
                        } else {
                            lanes.current[index]
                        };
                    }
                }
            }
        }
        self.kind.apply_validated_advance_state();
    }

    /// Dynamic charge of this instance at `voltages`, with its accepted history.
    ///
    /// `None` when the model declares no `ddt` operand, which is the same thing
    /// as saying it has no charge for a timestep to be held to.
    ///
    /// The probe runs on a copy: the live instance's `ddt` state, limiter
    /// anchors and static caches are all left exactly as the last real
    /// evaluation left them, so asking a device what it would store at a trial
    /// point cannot change what it did store at the accepted one. History comes
    /// off the live instance before the copy evaluates, because a model whose
    /// dynamic operators are inactive writes the trial value straight into its
    /// own previous lane and would otherwise report a charge that never moved.
    #[doc(hidden)]
    pub fn dynamic_charges_at(
        &self,
        voltages: &[Value],
        num_nodes: usize,
        simparams: GeneratedSimulationParameters,
    ) -> Option<GeneratedDynamicCharges> {
        let ddt_len = self.dynamic_charge_third_back.len();
        let accepted = self.kind.capture_rollback_state();
        let accepted = GeneratedDdtLanes::of(&accepted, ddt_len, self.dynamic_idt_state_count)?;
        let previous = accepted.previous.to_vec();
        let older = accepted.older.to_vec();
        let companion_previous = accepted.derivative_previous.to_vec();

        // A one-entry sink absorbs the stamp. Every matrix write a generated
        // model can make is position- or index-checked and every RHS write is
        // bounds-checked, so a caller that only needs the model's own `ddt`
        // operands left behind does not have to own the circuit's matrix, and
        // cannot disturb the one the solver is assembling.
        let mut sink = StaticMatrix::from_triplets(1, 1, &[(0, 0, 0.0)]).ok()?;
        let mut sink_rhs = [0.0];
        // The copy is taken through `Cow` rather than by calling `clone`
        // directly, and the difference only shows in a build with no
        // `veriloga-model-*` feature on. `GeneratedBuiltinKind` has no variants
        // there, so this type has no inhabitants and no such instance can
        // exist, which makes an expression producing one *by value* dead code
        // the compiler reports. `Cow::to_mut` hands back a `&mut Self`, a
        // reference type that stays inhabited either way. It clones exactly
        // once, here, in every build that compiles a model in.
        let mut probe = std::borrow::Cow::Borrowed(self);
        let probe = probe.to_mut();
        probe
            .stamp_probe(
                &mut sink,
                &mut sink_rhs,
                voltages,
                num_nodes,
                GeneratedAnalysisKind::Tran,
                simparams,
            )
            .ok()?;
        let probed = probe.kind.capture_rollback_state();
        let probed = GeneratedDdtLanes::of(&probed, ddt_len, self.dynamic_idt_state_count)?;
        Some(GeneratedDynamicCharges {
            current: probed.current.to_vec(),
            previous,
            older,
            third_back: self.dynamic_charge_third_back.clone(),
            companion_previous,
        })
    }

    /// Model diagnostics carry more detail than a non-finite matrix entry.
    /// Both passes must check the actual stamp even if no operator failed.
    #[inline]
    fn small_signal_stamp_result(
        ctx: &GeneratedEvalContext<'_>,
        non_finite: bool,
    ) -> Result<(), GeneratedEvaluationError> {
        match ctx.take_evaluation_error() {
            Some(error) => Err(error),
            None if non_finite => Err(GeneratedEvaluationError::NonFiniteContribution {
                target: "small-signal Jacobian entry",
            }),
            None => Ok(()),
        }
    }

    #[inline]
    pub(crate) fn stamp_small_signal_real(
        &mut self,
        matrix: &mut ComplexMatrix,
        voltages: &[Value],
        num_nodes: usize,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            voltages,
            self.temperature,
            num_nodes,
            analysis,
            self.analysis_initial_step,
            self.analysis_final_step,
            simparams,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase)
        // A shooting recurrence holds its carried integrals here.
        .with_periodic_frame(self.periodic_frame.as_deref());
        if !self
            .static_stamp_cache
            .axis_indices_match(&self.nodes, &self.branches, num_nodes)
        {
            let cache = Arc::make_mut(&mut self.static_stamp_cache);
            cache.rebuild_axis_indices(&self.nodes, &self.branches, num_nodes);
            cache.clear_linked_slots();
        }
        let mut stamper = GeneratedStamper::new_ac_real_with_static_cache(
            matrix,
            voltages,
            self.static_stamp_cache.as_ref(),
        );
        // Small-signal real evaluation can execute final-step event bodies,
        // while any transient integration candidate must remain untouched.
        self.kind.begin_event_state_evaluation();
        self.kind.stamp(&ctx, &mut stamper);
        Self::small_signal_stamp_result(&ctx, stamper.has_non_finite_matrix_entry())
    }

    #[inline]
    pub fn stamp_reactive(
        &mut self,
        matrix: &mut ComplexMatrix,
        voltages: &[Value],
        num_nodes: usize,
        omega: Value,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        self.stamp_small_signal_reactive(
            matrix,
            voltages,
            num_nodes,
            omega.into(),
            GeneratedAnalysisKind::Ac,
            simparams,
        )
    }

    #[inline]
    pub(crate) fn stamp_small_signal_reactive(
        &mut self,
        matrix: &mut ComplexMatrix,
        voltages: &[Value],
        num_nodes: usize,
        frequency: GeneratedFrequency,
        analysis: GeneratedAnalysisKind,
        simparams: GeneratedSimulationParameters,
    ) -> Result<(), GeneratedEvaluationError> {
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            voltages,
            self.temperature,
            num_nodes,
            analysis,
            self.analysis_initial_step,
            self.analysis_final_step,
            simparams,
        )
        .with_thermal_voltage_per_kelvin(self.thermal_voltage_per_kelvin)
        .with_analysis_phase(self.analysis_phase)
        // A shooting recurrence holds its carried integrals here.
        .with_periodic_frame(self.periodic_frame.as_deref());
        if !self
            .static_stamp_cache
            .axis_indices_match(&self.nodes, &self.branches, num_nodes)
        {
            let cache = Arc::make_mut(&mut self.static_stamp_cache);
            cache.rebuild_axis_indices(&self.nodes, &self.branches, num_nodes);
            cache.clear_linked_slots();
        }
        let mut stamper = GeneratedReactiveStamper::new_with_local_maps_and_static_cache(
            matrix,
            &self.nodes,
            &self.branches,
            num_nodes,
            frequency,
            self.static_stamp_cache.as_ref(),
        );
        self.kind.stamp_reactive(&ctx, &mut stamper);
        Self::small_signal_stamp_result(&ctx, stamper.has_non_finite_matrix_entry())
    }
}

/// Why a netlist card could not be turned into a generated Verilog-A instance.
///
/// This exists so the adapter does not have to name `engine::SimulationError`.
/// `device` sits at rank 8 in the crate's layer order and `engine` at rank 12,
/// so returning the engine's error type here would be an upward edge — the
/// exact inversion `tests/contracts/module_layering.rs` exists to forbid. The engine
/// converts on the way out, which is the direction the ranking allows, and both
/// call sites keep the `?` they already had.
///
/// Every case is a malformed or unresolvable instantiation, so one message
/// carries it; a runtime evaluation failure is [`GeneratedEvaluationError`] and
/// a different thing entirely.
#[cfg(feature = "veriloga-builtins-base")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinInstantiationError(pub String);

#[cfg(feature = "veriloga-builtins-base")]
impl std::fmt::Display for BuiltinInstantiationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(feature = "veriloga-builtins-base")]
impl std::error::Error for BuiltinInstantiationError {}

/// What building a generated instance does to the circuit it joins.
///
/// Instantiation names nets, allocates branch currents, records which nets
/// the instance owns and how far its stamps reach into them, and reads the
/// solver's `$simparam` environment. It reads nothing else, so it takes this
/// trait rather than the circuit store: `device` sits below `circuit`, and
/// `circuit` implements it.
#[cfg(feature = "veriloga-builtins-base")]
#[doc(hidden)]
pub trait BuiltinTopology {
    /// The node `name` names, created on first use. A ground name is node 0.
    fn get_or_create_node(&mut self, name: &str) -> crate::NodeId;

    /// A new branch-current unknown, as its 1-based ordinal.
    fn allocate_branch(&mut self) -> crate::NodeId;

    /// Record which of a model's `private` nodes its equations can write a DC
    /// Jacobian row into (`dc_rows`) and which its stamps read (`read`).
    /// Nodes outside `private` are ignored.
    fn record_compact_model_stamp_reach(
        &mut self,
        private: &[crate::NodeId],
        dc_rows: impl IntoIterator<Item = crate::NodeId>,
        read: impl IntoIterator<Item = crate::NodeId>,
    );

    /// Mark `nodes` as nets a compact model owns, which the final nodal GMIN
    /// floor does not reach.
    fn add_compact_model_private_nodes(&mut self, nodes: impl IntoIterator<Item = crate::NodeId>);

    /// The solver-controlled `$simparam` environment a new instance starts
    /// from.
    fn generated_simulation_parameters(&self) -> &GeneratedSimulationParameters;
}

#[cfg(feature = "veriloga-builtins-base")]
pub fn instantiate_builtin(
    model_name: &str,
    instance_name: &str,
    node_names: &[String],
    params: &[(String, crate::netlist::ParametricValue)],
    param_ctx: &crate::netlist::ParamContext,
    circuit: &mut impl BuiltinTopology,
) -> Result<Option<BuiltinVerilogAInstance>, BuiltinInstantiationError> {
    instantiate_builtin_in_environment(
        model_name,
        GeneratedInstanceEnvironment {
            instance_name,
            ..Default::default()
        },
        node_names,
        params,
        param_ctx,
        circuit,
    )
}

/// Instantiate a generated X card with its resolved physical inputs.
#[cfg(feature = "veriloga-builtins-base")]
#[doc(hidden)]
pub fn instantiate_builtin_in_environment(
    model_name: &str,
    environment: GeneratedInstanceEnvironment<'_>,
    node_names: &[String],
    params: &[(String, crate::netlist::ParametricValue)],
    param_ctx: &crate::netlist::ParamContext,
    circuit: &mut impl BuiltinTopology,
) -> Result<Option<BuiltinVerilogAInstance>, BuiltinInstantiationError> {
    let instance_name = environment.instance_name;
    let scoped = params
        .iter()
        .map(|(name, value)| BuiltinParameterAssignment::instance(name, value.clone()))
        .collect::<Vec<_>>();
    // An X card may leave trailing terminals out, as it may on the `.va`
    // route: each sits on a net of the instance's own, and
    // `$port_connected` reads it unconnected.
    let terminals = builtins::builtin_names()
        .iter()
        .find(|name| name.eq_ignore_ascii_case(model_name))
        .and_then(|name| builtins::descriptor(name))
        .map_or(&[][..], |descriptor| descriptor.terminals);
    let mut nodes = node_names.to_vec();
    for (index, terminal) in terminals.iter().enumerate().skip(nodes.len()) {
        nodes.push(unconnected_terminal_net(
            instance_name,
            terminal.name,
            index,
        ));
    }
    instantiate_builtin_scoped_in_environment(
        model_name,
        GeneratedInstanceEnvironment {
            connected_terminals: Some(node_names.len()),
            ..environment
        },
        &nodes,
        &scoped,
        param_ctx,
        circuit,
        &[],
    )
}

/// The net a generated instance's terminal sits on when the card leaves it
/// out: one of the instance's own, named as its internal nets are. The
/// Verilog-AMS LRM makes an unconnected port's net an implicit net local to
/// the instance, as an OSDI simulator builds it, and the `.va` route builds
/// the same card the same way. Node 0 would turn a module's own tie of the
/// port, `Temp(t) <+ 0`, into a branch from ground to ground.
///
/// `index` names a terminal whose declared name is unknown.
#[cfg(feature = "veriloga-builtins-base")]
#[doc(hidden)]
pub fn unconnected_terminal_net(instance_name: &str, terminal: &str, index: usize) -> String {
    if terminal.is_empty() {
        format!("{instance_name}.__port{}.internal", index + 1)
    } else {
        format!("{instance_name}.__{terminal}.internal")
    }
}

/// The net each local node of a generated instance takes once its private
/// switches are fixed in the arms `kinds` reads (bit set: potential), and
/// which of them were.
///
/// Nodes are device-local, terminals first, and `bound` marks the ones already
/// on a net: every terminal and each internal node the card binds, on the
/// circuit node `circuit_nodes` names. Entry `i` is `None` for ground, and
/// otherwise the node whose net `i` shares (itself when it keeps its own).
/// Bound nodes on one circuit node share its net from the start, and one the
/// card ties to node 0 is ground. A switch in its flow arm only grounds its
/// current. A short held on also merges its two sides, unless both already
/// reach different bound nets or ground: that would join two of the
/// circuit's own nets, so the switch keeps its current instead. A short whose
/// two sides already share a net holds itself, so its current is grounded, as
/// Xyce collapses the node a `V(a,b) <+ 0` ties. A potential arm that is not
/// a short keeps its current too.
#[cfg(feature = "veriloga-builtins-base")]
fn fix_private_switches(
    switches: &[rspice_veriloga_runtime::GeneratedPrivateSwitch],
    kinds: u64,
    bound: &[bool],
    circuit_nodes: &[usize],
) -> (Vec<Option<usize>>, u64) {
    fn root(parent: &mut [usize], mut node: usize) -> usize {
        while parent[node] != node {
            parent[node] = parent[parent[node]];
            node = parent[node];
        }
        node
    }
    let ground = bound.len();
    let anchored = |node: usize| node == ground || bound[node];
    let mut parent: Vec<usize> = (0..=ground).collect();
    for node in (0..ground).filter(|&node| bound[node]) {
        parent[node] = match circuit_nodes[node] {
            0 => ground,
            net => (0..node)
                .find(|&other| bound[other] && circuit_nodes[other] == net)
                .unwrap_or(node),
        };
    }
    let mut grounded = vec![false; ground];
    let mut fixed = 0;
    for (bit, switch) in switches.iter().enumerate().take(64) {
        let pos = switch.pos.unwrap_or(ground);
        let neg = switch.neg.unwrap_or(ground);
        let potential = kinds & (1 << bit) != 0;
        if (potential && !switch.shorts)
            || pos > ground
            || neg > ground
            || switch.state >= ground
            || bound[switch.state]
        {
            continue;
        }
        if potential {
            let (pos, neg) = (root(&mut parent, pos), root(&mut parent, neg));
            if pos != neg {
                let (keep, join) = match (anchored(pos), anchored(neg)) {
                    (true, true) => continue,
                    (true, false) => (pos, neg),
                    (false, true) => (neg, pos),
                    (false, false) => (pos.min(neg), pos.max(neg)),
                };
                parent[join] = keep;
            }
        }
        grounded[switch.state] = true;
        fixed |= 1 << bit;
    }
    let nets = (0..ground)
        .map(|node| {
            let net = root(&mut parent, node);
            (!grounded[node] && net != ground).then_some(net)
        })
        .collect();
    (nets, fixed)
}

/// Build a generated instance on `node_names`: every external terminal, then
/// any of `optional_internal_nodes` the card binds. The card itself connected
/// the first `connected_terminals` of the external terminals, and
/// `$port_connected` reads the rest unconnected: each sits on the instance's
/// own net ([`unconnected_terminal_net`]), or on node 0 where the card
/// letter's syntax ties it there.
#[cfg(feature = "veriloga-builtins-base")]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn instantiate_builtin_scoped(
    model_name: &str,
    instance_name: &str,
    node_names: &[String],
    params: &[BuiltinParameterAssignment],
    param_ctx: &crate::netlist::ParamContext,
    circuit: &mut impl BuiltinTopology,
    optional_internal_nodes: &[&str],
    connected_terminals: usize,
) -> Result<Option<BuiltinVerilogAInstance>, BuiltinInstantiationError> {
    instantiate_builtin_scoped_in_environment(
        model_name,
        GeneratedInstanceEnvironment {
            instance_name,
            connected_terminals: Some(connected_terminals),
            ..Default::default()
        },
        node_names,
        params,
        param_ctx,
        circuit,
        optional_internal_nodes,
    )
}

/// Bind the same environment for parameter setup and evaluation, including
/// any open terminals padded with solver nodes by the card route.
#[cfg(feature = "veriloga-builtins-base")]
#[doc(hidden)]
pub fn instantiate_builtin_scoped_in_environment(
    model_name: &str,
    environment: GeneratedInstanceEnvironment<'_>,
    node_names: &[String],
    params: &[BuiltinParameterAssignment],
    param_ctx: &crate::netlist::ParamContext,
    circuit: &mut impl BuiltinTopology,
    optional_internal_nodes: &[&str],
) -> Result<Option<BuiltinVerilogAInstance>, BuiltinInstantiationError> {
    let instance_name = environment.instance_name;
    let Some(descriptor_name) = builtins::builtin_names()
        .iter()
        .find(|name| name.eq_ignore_ascii_case(model_name))
        .copied()
    else {
        return Ok(None);
    };

    let descriptor = builtins::descriptor(descriptor_name).ok_or_else(|| {
        BuiltinInstantiationError(format!(
            "Generated Verilog-A model '{}' has no canonical model descriptor",
            descriptor_name
        ))
    })?;
    let external_terminals = descriptor.terminals;
    let expected_nodes = external_terminals.len();
    let connected_terminals = environment
        .connected_terminals
        .unwrap_or(expected_nodes)
        .min(expected_nodes);
    let maximum_nodes = expected_nodes + optional_internal_nodes.len();
    if !(expected_nodes..=maximum_nodes).contains(&node_names.len()) {
        return Err(BuiltinInstantiationError(format!(
            "Generated Verilog-A instance '{}' expects {} terminals for model '{}', found {}",
            instance_name,
            if optional_internal_nodes.is_empty() {
                expected_nodes.to_string()
            } else {
                format!("{expected_nodes}..={maximum_nodes}")
            },
            model_name,
            node_names.len()
        )));
    }
    let internal_node_names = descriptor.internal_node_names;
    let total_nodes = descriptor.total_node_count;
    if total_nodes != expected_nodes + internal_node_names.len() {
        return Err(BuiltinInstantiationError(format!(
            "Generated Verilog-A model '{}' descriptor has {} total nodes but declares {} external and {} internal nodes",
            descriptor_name,
            total_nodes,
            expected_nodes,
            internal_node_names.len()
        )));
    }

    // Optional SPICE connections bind existing local slots; they must not
    // change the generated descriptor's node order or lead-current layout.
    for (index, name) in optional_internal_nodes.iter().enumerate() {
        if !internal_node_names.contains(name) || optional_internal_nodes[..index].contains(name) {
            return Err(BuiltinInstantiationError(format!(
                "Generated Verilog-A model '{}' has an invalid optional internal node '{}'",
                descriptor_name, name
            )));
        }
    }
    let supplied_internal_nodes = &node_names[expected_nodes..];
    let mut nodes = Vec::with_capacity(total_nodes);
    // The nets the instance owns, which no final GMIN floor reaches
    // (`CircuitData::compact_model_private_nodes`): those of the terminals
    // past the ones the card connected, and the internal nodes the card does
    // not bind to a net of its own.
    let mut private_nodes = Vec::new();
    for (index, node_name) in node_names[..expected_nodes].iter().enumerate() {
        let node = if node_name.eq_ignore_ascii_case("0") {
            0
        } else {
            circuit.get_or_create_node(node_name)
        };
        if index >= connected_terminals {
            private_nodes.push(node);
        }
        nodes.push(node);
    }
    // The nodes already on a net: every terminal, and each internal node the
    // card binds. The rest get their nets once the switch shorts are known.
    let mut bound = vec![true; expected_nodes];
    for internal_name in internal_node_names {
        let supplied = optional_internal_nodes
            .iter()
            .position(|name| name == internal_name)
            .and_then(|index| supplied_internal_nodes.get(index));
        let node = match supplied {
            Some(name) if name == "0" => 0,
            Some(name) => circuit.get_or_create_node(name),
            None => 0,
        };
        bound.push(supplied.is_some());
        nodes.push(node);
    }
    debug_assert_eq!(
        nodes.len(),
        total_nodes,
        "generated Verilog-A node metadata is internally inconsistent"
    );

    let mut resolved = Vec::with_capacity(params.len());
    for assignment in params {
        let value = match &assignment.value {
            crate::netlist::ParametricValue::Resolved(value) => *value,
            crate::netlist::ParametricValue::Expression(expr) => {
                crate::netlist::expr::eval_expression(expr, param_ctx).map_err(|error| {
                    BuiltinInstantiationError(format!(
                        "Failed to resolve generated Verilog-A parameter '{}': {}",
                        assignment.name, error
                    ))
                })?
            }
            crate::netlist::ParametricValue::String(_)
            | crate::netlist::ParametricValue::StringExpression(_)
            | crate::netlist::ParametricValue::Array(_) => {
                return Err(BuiltinInstantiationError(format!(
                    "Generated Verilog-A parameter '{}' requires a numeric value",
                    assignment.name
                )));
            }
        };
        resolved.push(GeneratedParameterAssignment::new(
            assignment.name.as_str(),
            value,
            assignment.origin,
        ));
    }

    // A source branch whose current only ground reads, because the card ties
    // every node it reaches to node 0 (a thermal terminal grounded under the
    // model's own `V(t) <+ 0`), joins ground to ground. It takes no unknown,
    // as Xyce collapses the node such a branch ties; one would have an empty
    // row and column, and the matrix would be singular.
    let branch_count = descriptor.branch_count;
    let mut branches = Vec::with_capacity(branch_count);
    for branch in 0..branch_count {
        let axis = total_nodes + branch;
        let mut readers = descriptor
            .stamp_pattern
            .resistive
            .iter()
            .filter(|&&(row, column)| column == axis && row < total_nodes)
            .peekable();
        let grounded =
            readers.peek().is_some() && readers.all(|&(row, _)| bound[row] && nodes[row] == 0);
        branches.push(if grounded {
            0
        } else {
            circuit.allocate_branch()
        });
    }

    let Some(mut kind) = builtins::instantiate_scoped_in_environment(
        descriptor_name,
        &nodes,
        &branches,
        &resolved,
        circuit.generated_simulation_parameters(),
        GeneratedInstanceEnvironment {
            connected_terminals: Some(connected_terminals),
            ..environment
        },
    )
    .map_err(|error| {
        BuiltinInstantiationError(format!(
            "Failed to instantiate generated Verilog-A instance '{}': {}",
            instance_name, error
        ))
    })?
    else {
        return Ok(None);
    };

    // A private switch the parameters hold in one arm needs no current
    // unknown: in the flow arm it injects its current itself, and a short
    // held on merges its two nodes, as a SPICE model collapses a zero
    // resistance. Reading the arms runs the model and instance stages, which
    // read the parameters and connected terminals alone.
    let switches = kind.private_switches();
    let kinds = if switches.is_empty() || bound.iter().all(|&bound| bound) {
        0
    } else {
        kind.private_switch_kinds(&GeneratedEvalContext::new(
            &[],
            crate::constants::TEMP_REFERENCE,
            0,
        ))
    };
    let (nets, fixed_switches) = fix_private_switches(switches, kinds, &bound, &nodes);
    let mut allocated = vec![None; total_nodes];
    let mut merged_terminal_currents = Vec::new();
    for (local, &net) in nets.iter().enumerate().skip(expected_nodes) {
        if bound[local] {
            continue;
        }
        nodes[local] = match net {
            None => 0,
            Some(net) if bound[net] => {
                if net < expected_nodes {
                    merged_terminal_currents.push((local, net));
                }
                nodes[net]
            }
            Some(net) => *allocated[net].get_or_insert_with(|| {
                let node = circuit.get_or_create_node(&format!(
                    "{instance_name}.__{}.internal",
                    internal_node_names[net - expected_nodes]
                ));
                private_nodes.push(node);
                node
            }),
        };
    }
    if bound[expected_nodes..].iter().any(|&bound| !bound) {
        kind.set_node_indices(&nodes);
    }
    // How far the model's stamps reach into those nodes, read from the
    // pattern its calls publish rather than from any one evaluation.
    let pattern = descriptor.stamp_pattern;
    let node_at = |axis: usize| nodes.get(axis).copied();
    circuit.record_compact_model_stamp_reach(
        &private_nodes,
        pattern
            .resistive
            .iter()
            .filter_map(|&(row, _)| node_at(row)),
        pattern
            .resistive
            .iter()
            .chain(pattern.dynamic)
            .filter_map(|&(_, col)| node_at(col)),
    );
    circuit.add_compact_model_private_nodes(private_nodes.into_iter().filter(|&node| node > 0));

    let persistent_shape = kind.capture_persistent_state();
    let ddt_state_count = persistent_shape.ddt_previous.len();
    let idt_state_count = persistent_shape.idt_previous.len();
    let local_currents = if merged_terminal_currents.is_empty() {
        Vec::new()
    } else {
        vec![0.0; total_nodes]
    };

    Ok(Some(BuiltinVerilogAInstance {
        model_name: descriptor_name,
        instance_name: instance_name.to_string(),
        nodes,
        branches,
        temperature: environment.temperature,
        thermal_voltage_per_kelvin: environment.thermal_voltage_per_kelvin,
        analysis_initial_step: false,
        analysis_phase: rspice_veriloga_runtime::AnalogAnalysisPhase::Point,
        analysis_final_step: false,
        static_stamp_cache: Arc::new(GeneratedStaticStampCache::default()),
        terminal_currents: vec![0.0; expected_nodes],
        external_terminals,
        terminal_current_aliases: &[],
        initial_off: false,
        voltage_limiting: true,
        periodic_frame: None,
        initial_off_seed_pending: true,
        initial_off_seed_evaluations: 0,
        initial_off_seed_anchor: None,
        dynamic_charge_third_back: vec![0.0; ddt_state_count],
        dynamic_idt_state_count: idt_state_count,
        negative_noise_reports: Arc::default(),
        fixed_switches,
        fixed_switch_kinds: kinds & fixed_switches,
        merged_terminal_currents: merged_terminal_currents.into_boxed_slice(),
        local_currents,
        kind,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        GeneratedAnalysisKind, GeneratedEvalContext, GeneratedEvaluationError,
        GeneratedEvaluationMode, GeneratedNoiseDescriptor, GeneratedNoiseEndpoint,
        GeneratedNoiseInjection, GeneratedNoiseKind, GeneratedNoiseTopologyError,
        GeneratedSimulationParameters,
    };

    #[cfg(feature = "veriloga-builtins-base")]
    use super::{BuiltinVerilogAInstance, GeneratedNoiseProcessDescriptor};

    // The rest of the adapter's surface is only reachable from a test that
    // instantiates a model, so each import names the models that reach it.
    // A build with `veriloga-builtins-base` and no model compiles every one
    // of those tests out.
    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-r2-cmc",
        feature = "veriloga-model-vbic13",
    ))]
    use super::BuiltinVerilogADevices;
    #[cfg(feature = "veriloga-model-diode-cmc")]
    use super::GeneratedVerilogAAcceptedStateShapeIdentity;

    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-vbic13"
    ))]
    use super::GeneratedEvaluationRequest;
    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-epfl-hemt-10a",
        feature = "veriloga-model-ekv-va",
        feature = "veriloga-model-r2-cmc",
        feature = "veriloga-model-vbic13",
    ))]
    use super::instantiate_builtin;

    /// The circuit store as instantiation sees it, reduced to what these
    /// tests read: nets numbered from 1 in the order they are first named,
    /// ground at 0, branch ordinals from 1, and the default `$simparam`
    /// environment. Which nets an instance owns and how far its stamps reach
    /// is the circuit's bookkeeping, and nothing here reads it.
    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-epfl-hemt-10a",
        feature = "veriloga-model-ekv-va",
        feature = "veriloga-model-r2-cmc",
        feature = "veriloga-model-vbic13",
    ))]
    #[derive(Default)]
    struct TestTopology {
        nodes: std::collections::HashMap<String, crate::NodeId>,
        branches: usize,
        simulation_parameters: GeneratedSimulationParameters,
    }

    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-epfl-hemt-10a",
        feature = "veriloga-model-vbic13"
    ))]
    impl TestTopology {
        /// The nets other than ground, as `CircuitData::num_nodes` counts them.
        fn num_nodes(&self) -> usize {
            self.nodes.len()
        }

        /// The nets other than ground, then the branch currents: the unknowns
        /// `CircuitData::matrix_size` counts when there is no hidden state.
        fn matrix_size(&self) -> usize {
            self.nodes.len() + self.branches
        }
    }

    #[cfg(any(
        feature = "veriloga-model-diode-cmc",
        feature = "veriloga-model-epfl-hemt-10a",
        feature = "veriloga-model-ekv-va",
        feature = "veriloga-model-r2-cmc",
        feature = "veriloga-model-vbic13",
    ))]
    impl super::BuiltinTopology for TestTopology {
        fn get_or_create_node(&mut self, name: &str) -> crate::NodeId {
            if crate::naming::is_spice_ground_name(name) {
                return 0;
            }
            let next = self.nodes.len() + 1;
            *self.nodes.entry(name.to_string()).or_insert(next)
        }

        fn allocate_branch(&mut self) -> crate::NodeId {
            self.branches += 1;
            self.branches
        }

        fn record_compact_model_stamp_reach(
            &mut self,
            _private: &[crate::NodeId],
            _dc_rows: impl IntoIterator<Item = crate::NodeId>,
            _read: impl IntoIterator<Item = crate::NodeId>,
        ) {
        }

        fn add_compact_model_private_nodes(
            &mut self,
            _nodes: impl IntoIterator<Item = crate::NodeId>,
        ) {
        }

        fn generated_simulation_parameters(&self) -> &GeneratedSimulationParameters {
            &self.simulation_parameters
        }
    }

    /// An `OFF` instance is evaluated at its cut-off state until Newton moves.
    ///
    /// This is the generated-device half of the arm the native ports already
    /// hold (`mosfet/construction.rs`'s
    /// `off_instance_holds_its_zero_bias_startup_state_until_newton_moves`):
    /// the operating point primes the seed and re-evaluates at the same
    /// solution before anything is stamped, so the state has to survive that
    /// repeat or the keyword never reaches the matrix.
    #[cfg(all(test, feature = "veriloga-model-ekv-va"))]
    #[test]
    fn off_instance_holds_its_cut_off_startup_state_until_newton_moves() {
        let mut circuit = TestTopology::default();
        let nodes = ["d", "g", "s", "b"].map(str::to_string);
        let mut instance = instantiate_builtin(
            "EKV_VA",
            "m1",
            &nodes,
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated EKV 2.6 instantiates")
        .expect("ekv_va is registered");
        assert!(!instance.is_initially_off());
        instance.set_initially_off(true);
        assert!(instance.is_initially_off());

        // Terminals at 5 V and 1 V: the cut-off state is not "the solver's
        // iterate", it is every branch this module can form reading zero.
        let seed = [5.0, 5.0, 1.0, 1.0];

        // A probe is not a Newton evaluation. It must observe the real device
        // and must not spend the startup state.
        for mode in [
            GeneratedEvaluationMode::StaticProbe,
            GeneratedEvaluationMode::StaticDaeProbe,
            GeneratedEvaluationMode::SmallSignal,
        ] {
            assert!(
                instance.initial_off_anchor(&seed, 4, mode).is_none(),
                "{mode:?} must evaluate the device itself"
            );
            assert!(instance.initial_off_seed_pending());
        }

        for pass in 0..2 {
            let anchor = instance
                .initial_off_anchor(&seed, 4, GeneratedEvaluationMode::NewtonLimited)
                .unwrap_or_else(|| panic!("pass {pass} must keep the cut-off startup state"));
            assert_eq!(
                anchor,
                vec![0.0; 4],
                "pass {pass} must present every instance unknown as cut off"
            );
        }

        // A new iterate retires it, and the device tracks the bias again.
        assert!(
            instance
                .initial_off_anchor(
                    &[5.0, 4.0, 1.0, 1.0],
                    4,
                    GeneratedEvaluationMode::NewtonLimited
                )
                .is_none()
        );
        assert!(!instance.initial_off_seed_pending());
    }

    /// Terminals an ideal source pins never move, so the evaluation count has
    /// to retire the state too; otherwise such an instance reports cut off for
    /// the whole analysis.
    #[cfg(all(test, feature = "veriloga-model-ekv-va"))]
    #[test]
    fn a_cut_off_instance_whose_terminals_never_move_still_retires_its_startup_state() {
        let mut circuit = TestTopology::default();
        let nodes = ["d", "g", "s", "b"].map(str::to_string);
        let mut instance = instantiate_builtin(
            "EKV_VA",
            "m1",
            &nodes,
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated EKV 2.6 instantiates")
        .expect("ekv_va is registered");
        instance.set_initially_off(true);

        let seed = [0.75, 0.75, 0.0, 0.0];
        for pass in 0..2 {
            assert!(
                instance
                    .initial_off_anchor(&seed, 4, GeneratedEvaluationMode::NewtonLimited)
                    .is_some(),
                "pass {pass} must keep the cut-off startup state"
            );
        }
        assert!(
            instance
                .initial_off_anchor(&seed, 4, GeneratedEvaluationMode::NewtonLimited)
                .is_none()
        );
        assert!(!instance.initial_off_seed_pending());
    }

    /// An unmarked instance never diverts its evaluation.
    #[cfg(all(test, feature = "veriloga-model-ekv-va"))]
    #[test]
    fn an_unmarked_generated_instance_is_always_evaluated_at_the_solver_iterate() {
        let mut circuit = TestTopology::default();
        let nodes = ["d", "g", "s", "b"].map(str::to_string);
        let mut instance = instantiate_builtin(
            "EKV_VA",
            "m1",
            &nodes,
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated EKV 2.6 instantiates")
        .expect("ekv_va is registered");
        for _ in 0..4 {
            assert!(
                instance
                    .initial_off_anchor(
                        &[5.0, 5.0, 1.0, 1.0],
                        4,
                        GeneratedEvaluationMode::NewtonLimited
                    )
                    .is_none()
            );
        }
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn generated_catalog_has_complete_canonical_external_terminal_metadata() {
        for model_name in super::builtins::builtin_names() {
            let descriptor = super::builtins::descriptor(model_name)
                .unwrap_or_else(|| panic!("{model_name} has a canonical model descriptor"));
            let terminals = descriptor.terminals;
            assert_eq!(
                terminals.len(),
                super::builtins::node_count(model_name).expect("catalog node count"),
                "{model_name} terminal metadata must match the compiled module"
            );
            assert_eq!(
                descriptor.total_node_count,
                terminals.len() + descriptor.internal_node_names.len(),
                "{model_name} descriptor node partition must be complete"
            );
            let mut current_names = std::collections::HashSet::new();
            for terminal in terminals {
                assert!(!terminal.name.is_empty());
                assert!(current_names.insert(terminal.current_parameter));
            }
        }
    }

    /// Two `DIODE_CMC` instances on their own nodes, for the checkpoint
    /// and rollback tests below.
    ///
    /// The gate names the model, not `veriloga-builtins-base`. That base
    /// feature compiles this adapter and the catalog but selects no model,
    /// so `instantiate_builtin` has nothing to hand back and every caller
    /// here panicked on the `expect`. It also leaves `GeneratedBuiltinKind`
    /// without variants, which makes `BuiltinVerilogAInstance` uninhabited
    /// and every statement after that call unreachable -- three denied
    /// lints on a shard `ci.yml` builds with `--all-targets`. Naming the
    /// model each caller indexes states the real precondition and settles
    /// both, the way the VBIC13 test below names its own.
    #[cfg(feature = "veriloga-model-diode-cmc")]
    fn checkpoint_test_devices() -> BuiltinVerilogADevices {
        let mut circuit = TestTopology::default();
        let mut devices = BuiltinVerilogADevices::new();
        for (name, node) in [("d1", "n1"), ("d2", "n2")] {
            let instance = instantiate_builtin(
                "DIODE_CMC",
                name,
                &[node.to_string(), "0".to_string()],
                &[],
                &crate::netlist::ParamContext::new(),
                &mut circuit,
            )
            .expect("generated diode instantiates")
            .expect("DIODE_CMC is registered");
            devices.add(instance);
        }
        devices
    }

    /// The collection remembers the evaluation its instances hold, so a probe
    /// of the same request at the same timepoint and solution need not run
    /// again. Every public `&mut` path to the instances forgets it first, so
    /// a probe after any of them evaluates, and leaves what the first
    /// evaluation did.
    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn a_probe_repeats_only_an_evaluation_nothing_has_changed_since() {
        let mut circuit = TestTopology::default();
        let mut devices = BuiltinVerilogADevices::new();
        for (name, node) in [("d1", "n1"), ("d2", "n2")] {
            devices.add(
                instantiate_builtin(
                    "DIODE_CMC",
                    name,
                    &[node.to_string(), "0".to_string()],
                    &[],
                    &crate::netlist::ParamContext::new(),
                    &mut circuit,
                )
                .expect("generated diode instantiates")
                .expect("DIODE_CMC is registered"),
            );
        }
        let size = circuit.matrix_size();
        let num_nodes = circuit.num_nodes();
        let triplets = (0..size)
            .flat_map(|row| (0..size).map(move |column| (row, column, 0.0)))
            .collect::<Vec<_>>();
        let mut matrix = super::StaticMatrix::from_triplets(size, size, &triplets)
            .expect("dense generated-device test matrix");
        let pattern = super::StaticMatrix::from_triplets(size, size, &triplets)
            .expect("dense generated-device test matrix");
        let mut rhs = vec![0.0; size];
        let bias = (0..size)
            .map(|unknown| 0.55 + 0.01 * unknown as f64)
            .collect::<Vec<_>>();
        let moved = bias.iter().map(|value| value + 1.0e-3).collect::<Vec<_>>();
        let simparams = GeneratedSimulationParameters::default();
        let request = |evaluation_mode| GeneratedEvaluationRequest {
            analysis: GeneratedAnalysisKind::Tran,
            simparams,
            evaluation_mode,
        };
        let probe = request(GeneratedEvaluationMode::StaticProbe);
        let holds = |devices: &BuiltinVerilogADevices| {
            devices.holds_probe_evaluation(&bias, num_nodes, probe, true)
        };
        let mut evaluate = |devices: &mut BuiltinVerilogADevices, mode| {
            devices
                .stamp_all_with_task_recording(
                    &mut matrix,
                    &mut rhs,
                    &bias,
                    num_nodes,
                    request(mode),
                    true,
                )
                .expect("generated diodes evaluate");
        };

        devices
            .begin_analysis(GeneratedAnalysisKind::Tran, simparams, num_nodes)
            .expect("generated diodes begin a transient");
        let timepoint = super::GeneratedDdtCoefficients::inactive();
        devices.set_timepoint(1.0e-9, 1.0e-9, timepoint);
        let checkpoint = devices.checkpoint_states();
        let fresh = devices.capture_rollback_state();
        assert!(!holds(&devices));

        // A Newton load of instances that neither limit nor start `OFF`
        // leaves what a probe at its solution leaves, and answers only that
        // probe.
        evaluate(&mut devices, GeneratedEvaluationMode::NewtonLimited);
        let evaluated = devices.capture_rollback_state();
        assert_ne!(evaluated, fresh, "the evaluation leaves state to hold");
        assert!(holds(&devices));
        assert!(!devices.holds_probe_evaluation(&bias, num_nodes, probe, false));
        assert!(!devices.holds_probe_evaluation(&moved, num_nodes, probe, true));
        assert!(!devices.holds_probe_evaluation(&bias, num_nodes + 1, probe, true));
        let dc_probe = GeneratedEvaluationRequest {
            analysis: GeneratedAnalysisKind::Dc,
            ..probe
        };
        assert!(!devices.holds_probe_evaluation(&bias, num_nodes, dc_probe, true));
        let newton = request(GeneratedEvaluationMode::NewtonLimited);
        assert!(!devices.holds_probe_evaluation(&bias, num_nodes, newton, true));
        devices.set_operating_point_analysis_override(Some(GeneratedAnalysisKind::Dc));
        assert!(!holds(&devices));
        devices.set_operating_point_analysis_override(None);
        assert!(holds(&devices));

        // A static DAE probe restores what it disturbs, but holds nothing; a
        // probe after it leaves exactly what the Newton load did.
        evaluate(&mut devices, GeneratedEvaluationMode::StaticDaeProbe);
        assert!(!holds(&devices));
        evaluate(&mut devices, GeneratedEvaluationMode::StaticProbe);
        assert!(holds(&devices));
        assert_eq!(devices.capture_rollback_state(), evaluated);

        // Restoring the state from before the evaluation forgets it, so the
        // caller's probe runs and leaves the evaluated state again.
        devices.restore_rollback_state(fresh);
        assert!(!holds(&devices));
        evaluate(&mut devices, GeneratedEvaluationMode::StaticProbe);
        assert_eq!(devices.capture_rollback_state(), evaluated);

        // Every other public `&mut` path forgets it too, even one that
        // leaves the state as it was.
        let mut forgets = |path: &str, forget: &dyn Fn(&mut BuiltinVerilogADevices)| {
            evaluate(&mut devices, GeneratedEvaluationMode::StaticProbe);
            assert!(holds(&devices), "{path}: the probe is held before");
            forget(&mut devices);
            assert!(!holds(&devices), "{path} left the evaluation remembered");
        };
        forgets("set_timepoint", &|devices| {
            devices.set_timepoint(1.0e-9, 1.0e-9, timepoint);
        });
        forgets("set_analysis_step", &|devices| {
            devices.set_analysis_step(false, false);
        });
        forgets("set_analysis_phase", &|devices| {
            devices.set_analysis_phase(rspice_veriloga_runtime::AnalogAnalysisPhase::Point);
        });
        forgets("link_static_stamps", &|devices| {
            devices.link_static_stamps(&pattern, num_nodes);
        });
        forgets("visit_accepted_analog_tasks", &|devices| {
            devices.visit_accepted_analog_tasks(&mut |_| {});
        });
        forgets("restore_rollback_state", &|devices| {
            devices.restore_rollback_state(evaluated.clone());
        });
        forgets("restore_checkpoint_states", &|devices| {
            devices
                .restore_checkpoint_states(&checkpoint)
                .expect("the analysis-start checkpoint restores");
        });
        forgets("apply_validated_state_acceptance", &|devices| {
            devices
                .validate_state_acceptance()
                .expect("the probed state validates");
            devices.apply_validated_state_acceptance();
        });
    }

    /// A generated diode has no `$limit`, so its Newton load repeats at a
    /// candidate, until the deck marks it `OFF` and its first loads are its
    /// cut-off state's instead.
    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn a_generated_diode_load_repeats_until_the_deck_marks_it_off() {
        let mut devices = checkpoint_test_devices();
        assert!(devices.newton_loads_repeat());
        devices.devices.get_mut()[1].set_initially_off(true);
        assert!(!devices.newton_loads_repeat());
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn two_terminal_primary_current_projection_is_exact_and_index_aligned() {
        let mut devices = checkpoint_test_devices();
        devices.devices.get_mut()[0]
            .terminal_currents
            .copy_from_slice(&[1.25, -1.25]);
        devices.devices.get_mut()[1]
            .terminal_currents
            .copy_from_slice(&[-0.5, 0.5]);

        assert_eq!(devices.two_terminal_instance_name(0), Some("d1"));
        assert_eq!(devices.primary_terminal_current(0), Some(1.25));
        assert_eq!(devices.two_terminal_instance_name(1), Some("d2"));
        assert_eq!(devices.primary_terminal_current(1), Some(-0.5));
        assert_eq!(devices.two_terminal_instance_name(2), None);
        assert_eq!(devices.primary_terminal_current(2), None);

        devices
            .advance_state()
            .expect("accepted generated state advances transactionally");
        assert_eq!(devices.two_terminal_instance_name(0), Some("d1"));
        assert_eq!(devices.primary_terminal_current(0), Some(1.25));
        assert_eq!(devices.two_terminal_instance_name(1), Some("d2"));
        assert_eq!(devices.primary_terminal_current(1), Some(-0.5));
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn primary_current_projection_fails_closed_for_multiterminal_metadata() {
        const MULTI_TERMINALS: [super::GeneratedVerilogATerminalDescriptor; 3] = [
            super::GeneratedVerilogATerminalDescriptor {
                name: "D",
                direction: super::GeneratedVerilogATerminalDirection::InOut,
                discipline: "electrical",
                current_parameter: "id",
            },
            super::GeneratedVerilogATerminalDescriptor {
                name: "G",
                direction: super::GeneratedVerilogATerminalDirection::InOut,
                discipline: "electrical",
                current_parameter: "ig",
            },
            super::GeneratedVerilogATerminalDescriptor {
                name: "S",
                direction: super::GeneratedVerilogATerminalDirection::InOut,
                discipline: "electrical",
                current_parameter: "is",
            },
        ];

        let mut devices = checkpoint_test_devices();
        devices.devices.get_mut()[0].external_terminals = &MULTI_TERMINALS;
        devices.devices.get_mut()[0].terminal_currents = vec![1.0, 2.0, -3.0];

        assert_eq!(devices.two_terminal_instance_name(0), None);
        assert_eq!(devices.primary_terminal_current(0), None);
        assert_eq!(devices.two_terminal_instance_name(1), Some("d2"));
        assert_eq!(devices.primary_terminal_current(1), Some(0.0));
    }

    /// Starting an analysis resets every instance's history and adapter state
    /// and clears the equilibrium override. The start here is the one
    /// `CircuitData::begin_veriloga_analysis(2)` makes on a circuit with no
    /// nets: a transient point with the default `$simparam` environment. That
    /// the circuit makes it is the circuit's own test.
    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn analysis_start_resets_generated_history_and_adapter_state() {
        let mut devices = checkpoint_test_devices();
        let fresh = devices.capture_rollback_state();
        for device in devices.devices.get_mut() {
            let mut state = device.kind.capture_persistent_state();
            state.ddt_previous.fill(3.0);
            state.ddt_older.fill(2.0);
            state.ddt_derivative_previous.fill(1.0);
            state.ddt_initialized.fill(true);
            device.kind.restore_persistent_state(&state).unwrap();
            device.dynamic_charge_third_back.fill(4.0);
            device.terminal_currents.fill(5.0);
            device.set_timepoint(2.0, 0.25, super::GeneratedDdtCoefficients::inactive());
            device.set_analysis_step(true, true);
            device.initial_off_seed_pending = false;
            device.initial_off_seed_evaluations = 2;
            device.initial_off_seed_anchor = Some(vec![0.0]);
        }
        devices.set_operating_point_analysis_override(Some(GeneratedAnalysisKind::Ac));
        devices.set_analysis_phase(rspice_veriloga_runtime::AnalogAnalysisPhase::Point);
        devices
            .begin_analysis(
                GeneratedAnalysisKind::Tran,
                GeneratedSimulationParameters::default(),
                0,
            )
            .unwrap();
        assert_eq!(devices.capture_rollback_state(), fresh);
        assert!(devices.operating_point_analysis_override.is_none());
        for device in devices.devices.get() {
            assert!(
                device
                    .dynamic_charge_third_back
                    .iter()
                    .all(|value| *value == 0.0)
            );
            assert!(!device.analysis_initial_step && !device.analysis_final_step);
            assert!(device.initial_off_seed_pending);
            assert_eq!(device.initial_off_seed_evaluations, 0);
            assert!(device.initial_off_seed_anchor.is_none());
        }
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn generated_checkpoint_restore_is_atomic_and_validates_provenance() {
        let mut devices = checkpoint_test_devices();
        devices.devices.get_mut()[0]
            .terminal_currents
            .copy_from_slice(&[1.25, -1.25]);
        devices.devices.get_mut()[1]
            .terminal_currents
            .copy_from_slice(&[-0.5, 0.5]);
        let mut accepted = devices.checkpoint_states();
        accepted[0].state.ddt_previous[0] = 1.25;
        accepted[0].state.ddt_older[0] = -0.0;
        accepted[0].state.ddt_derivative_previous[0] = f64::MIN_POSITIVE;
        accepted[0].state.ddt_initialized[0] = true;
        devices
            .restore_checkpoint_states(&accepted)
            .expect("valid persistent state restores");
        assert_eq!(devices.checkpoint_states(), accepted);

        let baseline = devices.checkpoint_states();
        let mut invalid_cases = Vec::new();
        invalid_cases.push(Vec::new());

        // Version 8 predates runtime simulator queries and their selected
        // fallbacks. Matching source and state shape cannot bridge that change.
        let mut previous_simparam_semantics = baseline.clone();
        previous_simparam_semantics[0].model_identity =
            "53b042acb05222ed6c23bedc359fc1178ee680daf3a7ce9d64f38998fc719ecc".to_string();
        invalid_cases.push(previous_simparam_semantics);

        let mut reordered = baseline.clone();
        reordered.swap(0, 1);
        invalid_cases.push(reordered);

        let mut wrong_name = baseline.clone();
        wrong_name[0].instance_name = "different".to_string();
        invalid_cases.push(wrong_name);

        let mut wrong_model = baseline.clone();
        wrong_model[0].model_name = "different_model".to_string();
        invalid_cases.push(wrong_model);

        let mut wrong_identity = baseline.clone();
        wrong_identity[0].model_identity.push('0');
        invalid_cases.push(wrong_identity);

        let mut wrong_source = baseline.clone();
        wrong_source[0].source_identity.replace_range(..1, "0");
        invalid_cases.push(wrong_source);

        let mut wrong_descriptor_abi = baseline.clone();
        wrong_descriptor_abi[0].descriptor_abi_version -= 1;
        invalid_cases.push(wrong_descriptor_abi);

        let mut wrong_shape_identity = baseline.clone();
        wrong_shape_identity[0].accepted_state_shape_identity =
            GeneratedVerilogAAcceptedStateShapeIdentity::from_bytes([0xff; 32]);
        invalid_cases.push(wrong_shape_identity);

        let mut wrong_version = baseline.clone();
        wrong_version[0].state_version += 1;
        invalid_cases.push(wrong_version);

        let mut wrong_shape = baseline.clone();
        wrong_shape[0].state.ddt_previous.push(0.0);
        invalid_cases.push(wrong_shape);

        let mut non_finite = baseline.clone();
        non_finite[0].state.ddt_previous[0] = f64::INFINITY;
        invalid_cases.push(non_finite);

        let mut wrong_terminal_shape = baseline.clone();
        wrong_terminal_shape[0].terminal_currents.pop();
        invalid_cases.push(wrong_terminal_shape);

        let mut non_finite_terminal_current = baseline.clone();
        non_finite_terminal_current[0].terminal_currents[0] = f64::INFINITY;
        invalid_cases.push(non_finite_terminal_current);

        for invalid in invalid_cases {
            assert!(devices.restore_checkpoint_states(&invalid).is_err());
            assert_eq!(
                devices.checkpoint_states(),
                baseline,
                "failed restore must not partially mutate live generated devices"
            );
        }
    }

    #[cfg(feature = "veriloga-model-r2-cmc")]
    #[test]
    fn generated_tasks_participate_in_rollback_acceptance_and_checkpoint_boundaries() {
        let mut circuit = TestTopology::default();
        let mut devices = BuiltinVerilogADevices::new();
        for name in ["r1", "r2"] {
            devices.add(
                instantiate_builtin(
                    "R2_CMC",
                    name,
                    &["p".to_string(), "0".to_string()],
                    &[],
                    &crate::netlist::ParamContext::new(),
                    &mut circuit,
                )
                .unwrap()
                .unwrap(),
            );
        }
        let mut reused = devices.capture_rollback_state();
        // Reusing a same-length image must replace every operator lane even
        // when the new models have a different set of stateful operators.
        reused.states[0].idtmod.push(Default::default());
        reused.states[0].histories = Some(
            rspice_veriloga_runtime::histories::GeneratedHistories::new([0; 8], &[])
                .unwrap()
                .with_delay(&[false])
                .capture_trial(),
        );
        for device in devices.devices.get_mut() {
            let mut state = device.kind.capture_rollback_state();
            let journal = state.analog_effects.get_or_insert_with(Default::default);
            journal.record_finish(1, 2.0, 0.0).unwrap();
            device.kind.restore_rollback_state(&state);
        }
        devices.capture_rollback_state_into(&mut reused);
        assert_eq!(reused, devices.capture_rollback_state());
        let candidate = devices
            .first_candidate_analog_task(super::AnalogTaskKind::Finish)
            .unwrap()
            .unwrap();
        assert_eq!(candidate.instance, "r1");
        assert_eq!(candidate.call.site, 1);
        assert_eq!(
            reused,
            devices.capture_rollback_state(),
            "inspection must not advance or drain the candidate"
        );
        let valid = devices.devices.get()[1].kind.capture_rollback_state();
        let mut invalid = valid.clone();
        invalid
            .analog_effects
            .as_mut()
            .unwrap()
            .record_finish(1, 2.0, f64::NAN)
            .unwrap_err();
        devices.devices.get_mut()[1]
            .kind
            .restore_rollback_state(&invalid);
        let before = devices.capture_rollback_state();
        assert!(devices.advance_state().is_err());
        assert_eq!(before, devices.capture_rollback_state());
        devices.devices.get_mut()[1]
            .kind
            .restore_rollback_state(&valid);
        devices.advance_state().unwrap();
        assert!(
            devices
                .accepted_checkpoint_states()
                .unwrap_err()
                .contains("pending system tasks")
        );
        let mut delivered = Vec::new();
        devices.visit_accepted_analog_tasks(&mut |event| {
            assert_eq!(event.model, "r2_cmc");
            delivered.push((event.instance.to_string(), event.call));
        });
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0].0, "r1");
        assert_eq!(delivered[1].0, "r2");
        devices.accepted_checkpoint_states().unwrap();
        devices.restore_rollback_state(reused);
        assert!(devices.accepted_checkpoint_states().is_err());
        for device in devices.devices.get_mut() {
            device.kind.reset_analog_tasks();
        }
        devices.accepted_checkpoint_states().unwrap();
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn generated_state_acceptance_validates_every_instance_before_applying_any() {
        let mut devices = checkpoint_test_devices();
        let first_ddt_count = devices.devices.get()[0].dynamic_charge_third_back.len();
        assert!(first_ddt_count > 0, "DIODE_CMC must exercise ddt state");

        let mut first = devices.devices.get()[0].kind.capture_rollback_state();
        first.values[0] = 9.0;
        first.values[first_ddt_count * 3] = 2.0;
        first.flags[first_ddt_count] = true;
        devices.devices.get_mut()[0]
            .kind
            .restore_rollback_state(&first);

        let second_ddt_count = devices.devices.get()[1].dynamic_charge_third_back.len();
        let mut second = devices.devices.get()[1].kind.capture_rollback_state();
        second.values[second_ddt_count] = f64::INFINITY;
        devices.devices.get_mut()[1]
            .kind
            .restore_rollback_state(&second);

        let before = devices.capture_rollback_state();
        let error = devices
            .advance_state()
            .expect_err("non-finite accepted state must reject the whole transaction");
        assert!(
            error.contains("d2"),
            "error must identify the failing instance: {error}"
        );
        assert_eq!(
            devices.capture_rollback_state(),
            before,
            "validation failure must not partially apply an earlier instance"
        );
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn generated_checkpoint_capture_rejects_in_flight_candidates() {
        let mut devices = checkpoint_test_devices();
        devices
            .accepted_checkpoint_states()
            .expect("fresh devices are at an accepted boundary");

        let ddt_count = devices.devices.get()[0].dynamic_charge_third_back.len();
        let idt_count = devices.devices.get()[0].dynamic_idt_state_count;
        assert!(ddt_count > 0, "DIODE_CMC must exercise ddt state");
        let mut speculative = devices.devices.get()[0].kind.capture_rollback_state();
        speculative.flags[ddt_count + idt_count] = true;
        devices.devices.get_mut()[0]
            .kind
            .restore_rollback_state(&speculative);

        let error = devices
            .accepted_checkpoint_states()
            .expect_err("an in-flight generated candidate is not an accepted boundary");
        assert!(error.contains("in-flight DDT/IDT candidate"), "{error}");

        devices.devices.get_mut()[0]
            .kind
            .begin_stateful_evaluation();
        devices
            .accepted_checkpoint_states()
            .expect("beginning a fresh evaluation clears stale candidate validity");
    }

    /// VBIC13 limits its junction iterates through `$limit`, so its Newton
    /// load depends on the load before it and does not repeat at a candidate.
    #[cfg(feature = "veriloga-model-vbic13")]
    #[test]
    fn a_limiting_generated_instance_keeps_newton_loads_from_repeating() {
        let mut circuit = TestTopology::default();
        let mut devices = BuiltinVerilogADevices::new();
        devices.add(
            instantiate_builtin(
                "VBIC13",
                "q1",
                &["c".to_string(), "b".to_string(), "0".to_string()],
                &[],
                &crate::netlist::ParamContext::new(),
                &mut circuit,
            )
            .expect("generated VBIC13 instantiates")
            .expect("VBIC13 is registered"),
        );
        assert!(!devices.newton_loads_repeat());
    }

    /// With voltage limiting off, VBIC13's `$limit` hands back its argument,
    /// so its Newton loads repeat at a candidate as a probe's do.
    #[cfg(feature = "veriloga-model-vbic13")]
    #[test]
    fn an_unlimited_generated_instance_lets_newton_loads_repeat() {
        let mut circuit = TestTopology::default();
        let mut instance = instantiate_builtin(
            "VBIC13",
            "q1",
            &["c".to_string(), "b".to_string(), "0".to_string()],
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated VBIC13 instantiates")
        .expect("VBIC13 is registered");
        instance.set_voltage_limiting_enabled(false);
        assert!(!instance.limits_newton_steps());
        let mut devices = BuiltinVerilogADevices::new();
        devices.add(instance);
        assert!(devices.newton_loads_repeat());
    }

    #[cfg(feature = "veriloga-model-vbic13")]
    #[test]
    fn generated_static_dae_probe_restores_event_candidate_bitwise() {
        let mut circuit = TestTopology::default();
        let mut instance = instantiate_builtin(
            "VBIC13",
            "q1",
            &["0".to_string(), "0".to_string(), "0".to_string()],
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated VBIC13 instantiates")
        .expect("VBIC13 is registered");

        let size = circuit.matrix_size();
        let num_nodes = circuit.num_nodes();
        let triplets = (0..size)
            .flat_map(|row| (0..size).map(move |column| (row, column, 0.0)))
            .collect::<Vec<_>>();
        let mut matrix = super::StaticMatrix::from_triplets(size, size, &triplets)
            .expect("dense generated-device test matrix");
        let mut rhs = vec![0.0; size];
        let voltages = vec![0.0; size];

        instance.set_timepoint(0.0, 0.0, super::GeneratedDdtCoefficients::inactive());
        instance.set_analysis_step(true, false);
        instance
            .stamp_with_mode(
                &mut matrix,
                &mut rhs,
                &voltages,
                num_nodes,
                GeneratedEvaluationRequest {
                    analysis: GeneratedAnalysisKind::Tran,
                    simparams: GeneratedSimulationParameters::default(),
                    evaluation_mode: GeneratedEvaluationMode::NewtonLimited,
                },
            )
            .expect("VBIC13 initial-step state evaluates");
        instance
            .validate_advance_state()
            .expect("VBIC13 initial-step candidate validates");
        instance.apply_validated_advance_state();
        instance.set_analysis_step(false, false);

        let bits = |values: &[f64]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        let accepted_events = instance.kind.capture_persistent_state().event_variables;
        let event_count = accepted_events.len();
        assert!(event_count > 0, "VBIC13 must exercise event-variable state");
        // The state-file emitter packs the rollback values as five `ddt`
        // lanes, six `idt` lanes, then the accepted and the candidate
        // event-variable banks, then any extension's lanes (the junction
        // limiters' previous voltages). Find the banks from the instance's
        // own lane counts and hold the accepted one to the persistent
        // capture, so a layout change fails here instead of writing into
        // another lane.
        let accepted_start =
            5 * instance.dynamic_charge_third_back.len() + 6 * instance.dynamic_idt_state_count;
        let candidate_start = accepted_start + event_count;
        let candidate_end = candidate_start + event_count;
        let mut trial = instance.kind.capture_rollback_state();
        assert!(
            candidate_end <= trial.values.len(),
            "the event banks lie inside the rollback values"
        );
        assert_eq!(
            bits(&trial.values[accepted_start..candidate_start]),
            bits(&accepted_events),
            "the accepted event bank sits where the layout puts it"
        );
        // The probe evaluates the module on this candidate, and a static
        // evaluation refuses a non-finite charge, so the candidate stays one
        // step from what the event body wrote: a zero changes sign and any
        // other value moves by its last mantissa bit. Every candidate then
        // differs from its accepted value in a bit a restore could lose.
        let mut zeros = 0;
        for value in &mut trial.values[candidate_start..candidate_end] {
            let flip = if *value == 0.0 {
                zeros += 1;
                1_u64 << 63
            } else {
                1
            };
            *value = f64::from_bits(value.to_bits() ^ flip);
        }
        assert!(
            zeros > 0 && zeros < event_count,
            "the candidate exercises both a signed zero and a last-bit step"
        );
        instance.kind.restore_rollback_state(&trial);
        let before = instance.kind.capture_rollback_state();
        let before_value_bits = bits(&before.values);
        assert_eq!(
            before_value_bits,
            bits(&trial.values),
            "the instance holds the trial candidate"
        );

        instance
            .stamp_with_mode(
                &mut matrix,
                &mut rhs,
                &voltages,
                num_nodes,
                GeneratedEvaluationRequest {
                    analysis: GeneratedAnalysisKind::Tran,
                    simparams: GeneratedSimulationParameters::default(),
                    evaluation_mode: GeneratedEvaluationMode::StaticDaeProbe,
                },
            )
            .expect("VBIC13 static-DAE probe evaluates");

        let after = instance.kind.capture_rollback_state();
        assert_eq!(
            bits(&after.values),
            before_value_bits,
            "StaticDaeProbe must restore accepted and candidate numeric storage bit-for-bit"
        );
        assert_eq!(
            after.flags, before.flags,
            "StaticDaeProbe must restore candidate-valid flags exactly"
        );
    }

    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn generated_rollback_refresh_reuses_the_instance_vector() {
        let mut devices = checkpoint_test_devices();
        devices.devices.get_mut()[0]
            .terminal_currents
            .copy_from_slice(&[1.25, -1.25]);
        devices.devices.get_mut()[1]
            .terminal_currents
            .copy_from_slice(&[-0.5, 0.5]);
        let expected = devices.capture_rollback_state();
        let mut reusable = expected.clone();
        let original_capacity = reusable.states.capacity();
        let original_storage = reusable.states.as_ptr();
        let original_current_capacity = reusable.terminal_currents.capacity();
        let original_current_storage = reusable.terminal_currents.as_ptr();

        devices.capture_rollback_state_into(&mut reusable);

        assert_eq!(reusable, expected);
        assert_eq!(reusable.states.capacity(), original_capacity);
        assert_eq!(reusable.states.as_ptr(), original_storage);
        assert_eq!(
            reusable.terminal_currents.capacity(),
            original_current_capacity
        );
        assert_eq!(
            reusable.terminal_currents.as_ptr(),
            original_current_storage
        );

        devices.devices.get_mut()[0].terminal_currents.fill(0.0);
        devices.devices.get_mut()[1].terminal_currents.fill(0.0);
        devices.restore_rollback_state(expected);
        assert_eq!(devices.devices.get()[0].terminal_currents, [1.25, -1.25]);
        assert_eq!(devices.devices.get()[1].terminal_currents, [-0.5, 0.5]);
    }

    fn noise_descriptor(
        is_current: bool,
        branch_ordinal: Option<usize>,
    ) -> GeneratedNoiseDescriptor {
        GeneratedNoiseDescriptor {
            mechanism: "WHITE_P_N_SOURCE",
            label: Some("source"),
            kind: GeneratedNoiseKind::White,
            equation: 0,
            is_current,
            branch_ordinal,
            pos: GeneratedNoiseEndpoint {
                local_node: Some(1),
                name: "p",
                is_internal: false,
            },
            neg: GeneratedNoiseEndpoint {
                local_node: None,
                name: "GND",
                is_internal: false,
            },
            table_len: 0,
            table_log_interp: false,
        }
    }

    #[test]
    fn generated_analysis_predicates_match_runtime_contract() {
        let voltages = [0.0];
        let dc = GeneratedEvalContext::with_analysis_step(
            &voltages,
            300.15,
            1,
            GeneratedAnalysisKind::Dc,
            true,
            true,
        );
        assert!(dc.analysis_dc());
        assert!(dc.analysis_static());
        assert!(!dc.analysis_smallsig());
        assert!(dc.analysis_initial_step());
        assert!(dc.analysis_final_step());
        assert!(dc.limiting_enabled());

        let ic = GeneratedEvalContext::with_analysis_step(
            &voltages,
            300.15,
            1,
            GeneratedAnalysisKind::Ic,
            true,
            true,
        );
        assert!(ic.analysis_ic());
        assert!(ic.analysis_static());
        assert!(!ic.analysis_dc());
        assert!(!ic.analysis_smallsig());
        assert!(ic.analysis_initial_step());
        assert!(ic.analysis_final_step());
        assert!(ic.limiting_enabled());

        let ac =
            GeneratedEvalContext::with_analysis(&voltages, 300.15, 1, GeneratedAnalysisKind::Ac);
        assert!(!ac.analysis_static());
        assert!(ac.analysis_smallsig());
        assert!(!ac.analysis_initial_step());
        assert!(!ac.analysis_final_step());
        assert!(!ac.limiting_enabled());

        let dc_probe = GeneratedEvalContext::with_analysis_step_simparams_and_mode(
            &voltages,
            300.15,
            1,
            GeneratedAnalysisKind::Dc,
            false,
            false,
            GeneratedSimulationParameters::default(),
            GeneratedEvaluationMode::StaticProbe,
        );
        assert!(dc_probe.analysis_dc());
        assert!(!dc_probe.limiting_enabled());
    }

    #[test]
    fn generated_evaluation_context_preserves_the_first_recoverable_failure() {
        let voltages = [0.0];
        let ctx =
            GeneratedEvalContext::with_analysis(&voltages, 300.15, 1, GeneratedAnalysisKind::Dc);

        rspice_veriloga_runtime::loop_abort::with_hook(&|| true, || {
            // A trip between polls does not look.
            assert!(!ctx.analog_loop_aborted("transient stamp", 1));
            assert!(ctx.analog_loop_aborted("transient stamp", 0));
            assert!(ctx.analog_loop_aborted("later helper", 1 << 16));
        });

        assert_eq!(
            ctx.take_evaluation_error(),
            Some(GeneratedEvaluationError::Aborted {
                phase: "transient stamp",
            })
        );
        assert_eq!(ctx.take_evaluation_error(), None);
    }

    #[test]
    fn generated_simparams_distinguish_overrides_from_fallbacks() {
        let voltages = [0.0];
        let mut simparams = GeneratedSimulationParameters::default();
        simparams.set_gmin(0.0);
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            &voltages,
            300.15,
            1,
            GeneratedAnalysisKind::Dc,
            false,
            false,
            simparams,
        );

        assert!(ctx.has_simparam("GMIN"));
        assert_eq!(ctx.simparam_or("gmin", 9.0), 0.0);
        assert!(!ctx.has_simparam("pnjmaxi"));
        assert_eq!(ctx.simparam_or("PNJMAXI", 1.0), 1.0);
        assert_eq!(ctx.simparam_or("unknown", 7.0), 7.0);

        simparams.set_pnjmaxi(Some(2.5));
        let ctx = GeneratedEvalContext::with_analysis_step_and_simparams(
            &voltages,
            300.15,
            1,
            GeneratedAnalysisKind::Dc,
            false,
            false,
            simparams,
        );
        assert_eq!(ctx.simparam_or("pnjmaxi", 1.0), 2.5);
    }

    #[test]
    fn generated_noise_topology_maps_nodes_and_ground() {
        let mapped = noise_descriptor(true, None)
            .map_topology(&[41, 73], &[])
            .expect("map current noise topology");

        assert_eq!(
            mapped.injection,
            GeneratedNoiseInjection::Current {
                node_pos: 73,
                node_neg: 0,
            }
        );
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn grouped_noise_capability_survives_fully_cancelled_routing() {
        let processes = [GeneratedNoiseProcessDescriptor {
            process_id: 0,
            mechanism: "WHITE_P_N_CANCELLED",
            label: Some("cancelled"),
            kind: GeneratedNoiseKind::White,
            table_len: 0,
            table_log_interp: false,
        }];

        assert!(BuiltinVerilogAInstance::grouped_noise_capability(
            &processes
        ));
        assert!(!BuiltinVerilogAInstance::grouped_noise_capability(&[]));
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn grouped_noise_catalog_rejects_non_dense_duplicate_process_ids() {
        let process = |process_id| GeneratedNoiseProcessDescriptor {
            process_id,
            mechanism: "WHITE_P_N_DUPLICATE",
            label: Some("duplicate"),
            kind: GeneratedNoiseKind::White,
            table_len: 0,
            table_log_interp: false,
        };
        let error =
            BuiltinVerilogAInstance::validate_grouped_noise_catalog(&[process(0), process(0)], &[])
                .expect_err("duplicate process ID must fail closed");
        assert_eq!(
            error,
            super::GeneratedNoiseEvaluationError::ProcessIdMismatch {
                index: 1,
                process_id: 0,
            }
        );
    }

    #[test]
    fn generated_potential_noise_preserves_branch_ordinal_semantics() {
        let mapped = noise_descriptor(false, Some(1))
            .map_topology(&[41, 73], &[3, 9])
            .expect("map potential noise topology");

        assert_eq!(
            mapped.injection,
            GeneratedNoiseInjection::Potential { branch: 9 }
        );
    }

    #[test]
    fn generated_noise_topology_rejects_invalid_local_indices() {
        let error = noise_descriptor(true, None)
            .map_topology(&[41], &[])
            .expect_err("invalid local endpoint must fail");

        assert_eq!(
            error,
            GeneratedNoiseTopologyError::LocalNodeOutOfRange {
                endpoint: "positive",
                local_node: 1,
                node_count: 1,
            }
        );

        let error = noise_descriptor(false, Some(0))
            .map_topology(&[41], &[3])
            .expect_err("potential source metadata must validate endpoints");
        assert_eq!(
            error,
            GeneratedNoiseTopologyError::LocalNodeOutOfRange {
                endpoint: "positive",
                local_node: 1,
                node_count: 1,
            }
        );
    }

    #[test]
    fn generated_noise_topology_rejects_invalid_branch_contracts() {
        assert_eq!(
            noise_descriptor(false, None)
                .map_topology(&[41, 73], &[3])
                .expect_err("potential source without branch must fail"),
            GeneratedNoiseTopologyError::PotentialSourceMissingBranch
        );
        assert_eq!(
            noise_descriptor(false, Some(2))
                .map_topology(&[41, 73], &[3])
                .expect_err("invalid branch ordinal must fail"),
            GeneratedNoiseTopologyError::BranchOrdinalOutOfRange {
                branch_ordinal: 2,
                branch_count: 1,
            }
        );
        assert_eq!(
            noise_descriptor(true, Some(0))
                .map_topology(&[41, 73], &[3])
                .expect_err("current source branch must fail"),
            GeneratedNoiseTopologyError::CurrentSourceHasBranch { branch_ordinal: 0 }
        );
    }

    #[cfg(feature = "veriloga-model-epfl-hemt-10a")]
    #[test]
    fn generated_small_signal_rejects_a_nonfinite_jacobian_without_poisoning_the_next_trial() {
        let mut circuit = TestTopology::default();
        let mut instance = instantiate_builtin(
            "EPFL_HEMT_10a",
            "m1",
            &["d", "g", "s", "b", "t"].map(String::from),
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .unwrap()
        .unwrap();
        let size = circuit.matrix_size();
        let triplets = (0..size)
            .flat_map(|row| (0..size).map(move |column| (row, column, 0.0)))
            .collect::<Vec<_>>();
        let structure = super::StaticMatrix::from_triplets(size, size, &triplets).unwrap();
        // Driving the internal drain below the source makes ids/Iaccsat
        // negative. Its 1.2 power has no real value on this model card.
        let drain = instance.nodes[5] - 1;
        let mut bias = vec![0.; size];
        for v in [0.0, -0.01, 0.01] {
            bias[drain] = v;
            let mut matrix = super::ComplexMatrix::from_real_structure(&structure);
            let result = instance.stamp_small_signal_real(
                &mut matrix,
                &bias,
                circuit.num_nodes(),
                GeneratedAnalysisKind::Ac,
                GeneratedSimulationParameters::default(),
            );
            if v < 0.0 {
                assert!(
                    matches!(
                        result,
                        Err(GeneratedEvaluationError::NonFiniteContribution { .. })
                    ),
                    "{result:?}"
                );
            } else {
                result.unwrap();
                assert!(
                    matrix
                        .to_dense_real()
                        .iter()
                        .flatten()
                        .all(|x| x.is_finite())
                );
            }
        }
    }

    /// The arm guard of a fixed switch reads the arms through the model's
    /// stages, which come back empty once an evaluation has failed. A trial
    /// iterate the model cannot evaluate must fail with the model's own
    /// error, which the solver recovers from by cutting the step, and never
    /// with the guard's refusal, which ends the analysis.
    #[cfg(feature = "veriloga-model-diode-cmc")]
    #[test]
    fn a_failed_evaluation_keeps_its_own_error_past_the_fixed_switch_guard() {
        let mut circuit = TestTopology::default();
        let mut instance = instantiate_builtin(
            "DIODE_CMC",
            "d1",
            &["a".to_string(), "0".to_string()],
            &[],
            &crate::netlist::ParamContext::new(),
            &mut circuit,
        )
        .expect("generated diode_cmc instantiates")
        .expect("diode_cmc is registered");
        assert_ne!(
            instance.fixed_switches, 0,
            "the default card fixes its series-resistance switches"
        );
        let size = circuit.matrix_size();
        let num_nodes = circuit.num_nodes();
        let triplets = (0..size)
            .flat_map(|row| (0..size).map(move |column| (row, column, 0.0)))
            .collect::<Vec<_>>();
        let mut matrix = super::StaticMatrix::from_triplets(size, size, &triplets)
            .expect("dense generated-device test matrix");
        let mut rhs = vec![0.0; size];
        let request = GeneratedEvaluationRequest {
            analysis: GeneratedAnalysisKind::Dc,
            simparams: GeneratedSimulationParameters::default(),
            evaluation_mode: GeneratedEvaluationMode::NewtonLimited,
        };
        let finite = vec![0.4; size];
        let non_finite = vec![f64::NAN; size];
        instance
            .stamp_with_mode(&mut matrix, &mut rhs, &finite, num_nodes, request)
            .expect("a finite iterate evaluates");
        let error = instance
            .stamp_with_mode(&mut matrix, &mut rhs, &non_finite, num_nodes, request)
            .expect_err("a non-finite iterate fails in the model");
        assert!(
            !matches!(error, GeneratedEvaluationError::FixedSwitchArmMoved),
            "the guard replaced the model's failure: {error}"
        );
        // The failure leaves the arms where the parameters put them.
        instance
            .stamp_with_mode(&mut matrix, &mut rhs, &finite, num_nodes, request)
            .expect("the next finite iterate evaluates");
    }

    #[cfg(feature = "veriloga-builtins-base")]
    #[test]
    fn a_fixed_switch_drops_its_current_and_never_joins_two_bound_nets() {
        let switch = |state, pos, neg, shorts| rspice_veriloga_runtime::GeneratedPrivateSwitch {
            state,
            pos,
            neg,
            shorts,
        };
        // Terminals 0 and 1, free internals 2 and 3, card-bound internal 4,
        // private currents 5 to 10.
        let mut bound = [false; 11];
        bound[..2].fill(true);
        bound[4] = true;
        let switches = [
            switch(5, Some(0), Some(2), true),
            switch(6, Some(2), Some(3), true),
            // These would join the two terminals, and a bound net to ground.
            switch(7, Some(3), Some(1), true),
            switch(8, Some(4), None, true),
            // A potential arm that is not a short keeps its current.
            switch(9, Some(2), Some(4), false),
        ];
        // Each bound node on a circuit node of its own.
        let circuit_nodes: Vec<usize> = (1..=11).collect();
        let (nets, fixed) = super::fix_private_switches(&switches, 0b11111, &bound, &circuit_nodes);
        assert_eq!(fixed, 0b00011);
        assert_eq!(nets[..5], [Some(0), Some(1), Some(0), Some(0), Some(4)]);
        assert_eq!(nets[5..], [None, None, Some(7), Some(8), Some(9), Some(10)]);

        // In the flow arm every switch drops its current and merges nothing.
        let (nets, fixed) = super::fix_private_switches(&switches, 0, &bound, &circuit_nodes);
        assert_eq!(fixed, 0b11111);
        assert_eq!(nets[..5], [Some(0), Some(1), Some(2), Some(3), Some(4)]);
        assert_eq!(nets[5..10], [None; 5]);

        // A free node shorted to ground is ground.
        let to_ground = [switch(10, None, Some(3), true)];
        let (nets, fixed) = super::fix_private_switches(&to_ground, 1, &bound, &circuit_nodes);
        assert_eq!(fixed, 1);
        assert_eq!((nets[2], nets[3], nets[10]), (Some(2), None, None));

        // A short from a terminal the card ties to node 0 to ground holds
        // itself: its current is grounded and nothing else moves. So does a
        // short between two bound nodes the card puts on one net.
        let mut tied = circuit_nodes.clone();
        tied[1] = 0;
        tied[4] = tied[0];
        let held = [
            switch(8, Some(1), None, true),
            switch(9, Some(0), Some(4), true),
        ];
        let (nets, fixed) = super::fix_private_switches(&held, 0b11, &bound, &tied);
        assert_eq!(fixed, 0b11);
        assert_eq!((nets[8], nets[9]), (None, None));
        assert_eq!((nets[2], nets[3]), (Some(2), Some(3)));
    }
}
