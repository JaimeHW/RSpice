//! Circuit representation with Struct-of-Arrays design and pre-indexed matrix stamping
//!
//! This module provides high-performance circuit storage using data-oriented design:
//! - Struct-of-Arrays (SoA) for cache-friendly iteration
//! - Pre-computed matrix indices for zero-cost stamping in the hot loop
//! - Separation of topology (static) from values (mutable)

use crate::device::behavioral::BehavioralSources;
use crate::device::{Cccs, Ccvs, MatrixStamper, NonlinearConvergenceCriteria, Vccs, Vcvs};
use crate::numerics::integration::CompanionCoefficients;
use crate::solver::{CscIndex, StaticMatrix, TripletMatrix};
use crate::xspice::{CodeModelRegistry, XspiceInstance};
use crate::{NodeId, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use thiserror::Error;

mod stamp_replay;

/// An electronic load's sink law and the nodes it reads, kept so its
/// operating-point entry can name its current, voltage, power and
/// conductance.
#[derive(Debug, Clone)]
pub(crate) struct ElectronicLoadTerminals {
    pub(crate) name: String,
    pub(crate) law: crate::device::electronic_load::LoadLaw,
    pub(crate) positive: NodeId,
    pub(crate) negative: NodeId,
    pub(crate) setpoint: NodeId,
}
mod storage;
pub(crate) use magnetic::XyceCoreCompanionMode;
pub(crate) use storage::{
    CapacitanceAtInstant, PrescribedParts, PwlSnapshot, ResistorValues,
    SolutionDependentCompanionStep, SourceExcitation, SourceStepLimits, SourceTimeBasis,
    SourceTimeSide, SteadyDrive, ThermalUpdateError, capacitor_loop_sources, inline_pwl_points,
};
pub use storage::{
    Capacitors, CurrentSources, Diodes, InductorIcMode, Inductors, PreparedSourceSpec,
    ResistorBranches, ResistorFlickerNoise, Resistors, ThermalResistorState, VoltageSources,
};
// The nonlinear device arrays are stamping machinery that no frontend names,
// so they stay reachable inside the crate only. `Diodes` is re-exported above
// because the public `CircuitData::diode_storage` returns one.
pub(crate) use storage::{
    B3SoiDds, B3SoiFds, B3SoiPds, Bjts, Bsim3v3s, Bsim4v8s, Mosfets,
    SolutionDependentCapacitorSpec, SolutionDependentCapacitorState, Vdmoses,
};
mod analog_tasks;
mod behavioral_resistor;
#[cfg(feature = "veriloga-builtins-base")]
mod builtin_topology;
mod construction;
#[cfg(feature = "veriloga")]
mod converter_findings;
mod converter_insertion;
#[cfg(all(test, feature = "veriloga"))]
pub(crate) use converter_findings::{ConverterLabel, ThresholdFindingKind};
#[cfg(feature = "veriloga")]
pub(crate) use converter_findings::{
    ThresholdFinding, UnknownDrive, UnknownSite, UnknownSpan, unknown_drive_text,
};
pub(crate) use converter_insertion::record_text;
#[cfg(feature = "veriloga")]
pub(crate) use converter_insertion::{BUILTIN_RULE_SET, si};
pub use converter_insertion::{
    ConverterCause, ConverterGroup, ConverterInsertion, ConverterKind, ConverterParameter,
    ConverterSource, ConverterSupply, converter_report_text,
};
#[cfg(feature = "veriloga")]
pub(crate) use converter_insertion::{PortDiscipline, PortSensitivity, SensitivityNet};
mod model_safety;
pub use model_safety::{
    BjtModelSafetyFamily, DeviceModelSafety, ModelSafetyValue, MosModelSafety, MosModelSafetyFamily,
};
mod terminals;
pub use terminals::{BjtTerminalLayout, MosTerminalLayout};
#[cfg(feature = "veriloga")]
mod module_operating_points;
pub(crate) mod module_variable_units;
mod terminal_meters;
mod translated_transfer;
pub(crate) use terminal_meters::{VerilogATerminalMeter, VerilogAVariableReads};
pub(crate) use translated_transfer::TranslatedTransfer;
mod boundary_edges;
pub(crate) mod dae;
pub(crate) mod device_noise;
mod external_models;
pub(crate) use external_models::{
    VerilogADcAcceptedStateCarrier, XspiceCompanionPolicy, XspiceInstanceSet, XspiceInstances,
    XspiceOutputIterates,
};
mod capacitive_islands;
mod force_accept;
mod introspection;
pub(crate) use introspection::{
    AcceptedDeviceCurrents, RowStamp, StampedFamily, visit_instance_parameters,
};
pub use introspection::{
    DcBranchVoltageLoop, DeviceOpEntry, DeviceOpReport, ModuleOpQuantity, ModuleOpReport,
};
mod linear_stamping;
pub(crate) use linear_stamping::BiasCurrents;
mod magnetic;
pub(crate) mod mixed_checkpoint;
#[cfg(feature = "veriloga")]
mod mixed_signal;
#[cfg(feature = "veriloga")]
pub(crate) use mixed_signal::MixedInspectionRecord;
#[cfg(all(test, feature = "veriloga"))]
pub(crate) use mixed_signal::converter_tests::{elaborated, output_converter};

/// A build without mixed modules has no inspection to record.
#[cfg(not(feature = "veriloga"))]
pub(crate) enum MixedInspectionRecord {}

#[cfg(not(feature = "veriloga"))]
impl CircuitData {
    pub(crate) fn request_mixed_inspection_record(&mut self, _minimum_timestep: Value) {}

    pub(crate) fn take_mixed_inspection_record(&mut self) -> Option<MixedInspectionRecord> {
        None
    }
}
mod net_kind;
mod part_ties;
mod passive_leads;
pub(crate) use part_ties::PartTie;
pub(crate) use passive_leads::DcVoltageDrops;
mod resistor_conditioning;
pub(crate) use resistor_conditioning::DcSourceSweep;
mod scheduler;
mod simprobes;
pub(crate) use scheduler::{Activation, ActivationLanes, AnalogEventLanding, ModelDiscontinuity};
pub(crate) use simprobes::Simprobes;
#[cfg(feature = "veriloga")]
pub(crate) use simprobes::{Simprobe, SimprobeCaller, SimprobeSource};
mod xspice_dispatch;
pub(crate) use net_kind::{NetKind, NetKinds};
mod nonlinear;
pub use crate::op_label::{OP_LABELS, OpLabel};
#[cfg(feature = "veriloga-builtins-base")]
pub(crate) use nonlinear::generated_evaluation_is_nonfinite;
pub(crate) use nonlinear::{AcceptedNativeNonlinearCheckpointStates, NonlinearDeviceStateSnapshot};

/// Resolve persisted text back to the interned label this build emits.
///
/// This is the reader's half of the vocabulary, and the reason the vocabulary
/// outlives its emitters: a label stays resolvable after the family that used
/// to report it changes, so a project written by an older build still opens.
///
/// It lives here rather than beside the vocabulary because the fixed half is a
/// leaf the device families read down into, while this half has to ask the
/// compiled Verilog-A catalog — which sits above them.
pub fn resolve_op_label(text: &str) -> Option<&'static str> {
    crate::op_label::declared_op_label(text).or_else(|| generated_catalog_op_label(text))
}

/// Labels contributed by the Verilog-A models compiled into this build.
///
/// A model's canonical name is its device family, and each external terminal
/// names the current entering it. Both are generated, so the catalog answers
/// for them; a build without the catalog has no such labels to resolve.
fn generated_catalog_op_label(text: &str) -> Option<&'static str> {
    for descriptor in crate::device::veriloga_builtins::generated_veriloga_model_descriptors() {
        if descriptor.model_name == text {
            return Some(descriptor.model_name);
        }
        for terminal in descriptor.terminals {
            if terminal.current_parameter == text {
                return Some(terminal.current_parameter);
            }
        }
    }
    None
}
pub(crate) mod xyce_dae;
pub(crate) mod xyce_load;

pub(crate) use behavioral_resistor::{BehavioralResistor, ConductanceReader};

#[inline]
fn solution_node_voltage(solution: &[Value], node: NodeId) -> Option<Value> {
    if node == 0 {
        Some(0.0)
    } else {
        solution
            .get(node - 1)
            .copied()
            .filter(|value| value.is_finite())
    }
}

#[inline]
fn projection_changed(old: Value, new: Value) -> bool {
    let scale = old.abs().max(new.abs()).max(1.0);
    (new - old).abs() > 64.0 * Value::EPSILON * scale
}

#[inline]
fn project_two_terminal_voltage(
    solution: &mut [Value],
    node_pos: NodeId,
    node_neg: NodeId,
    target_voltage: Value,
) -> bool {
    if !target_voltage.is_finite() {
        return false;
    }

    if node_neg == 0 && node_pos > 0 {
        if let Some(v) = solution.get_mut(node_pos - 1) {
            let changed = projection_changed(*v, target_voltage);
            *v = target_voltage;
            return changed;
        }
        return false;
    }

    if node_pos == 0 && node_neg > 0 {
        if let Some(v) = solution.get_mut(node_neg - 1) {
            let projected = -target_voltage;
            let changed = projection_changed(*v, projected);
            *v = projected;
            return changed;
        }
        return false;
    }

    if node_pos == 0 || node_neg == 0 {
        return false;
    }

    let vp_idx = node_pos - 1;
    let vn_idx = node_neg - 1;
    if vp_idx >= solution.len() || vn_idx >= solution.len() {
        return false;
    }

    let vp = solution[vp_idx];
    let vn = solution[vn_idx];
    if !(vp.is_finite() && vn.is_finite()) {
        return false;
    }

    let midpoint = vp.midpoint(vn);
    let half_diff = 0.5 * target_voltage;
    let projected_vp = midpoint + half_diff;
    let projected_vn = midpoint - half_diff;
    let changed = projection_changed(vp, projected_vp) || projection_changed(vn, projected_vn);
    solution[vp_idx] = projected_vp;
    solution[vn_idx] = projected_vn;
    changed
}

/// Errors in circuit construction
#[derive(Debug, Error)]
pub enum CircuitError {
    #[error("Invalid component: {0}")]
    InvalidComponent(String),

    #[error(transparent)]
    BehavioralReference(Box<crate::device::BehavioralReferenceError>),
}

impl From<crate::device::BehavioralReferenceError> for CircuitError {
    fn from(error: crate::device::BehavioralReferenceError) -> Self {
        Self::BehavioralReference(Box::new(error))
    }
}

/// Pre-computed stamp location (row, col) - used during setup
#[derive(Debug, Clone, Copy)]
pub struct StampLocation {
    pub row: NodeId,
    pub col: NodeId,
}

/// Pre-indexed stamp for a two-terminal device
/// During simulation, we write directly to these matrix positions
#[derive(Debug, Clone, Copy)]
pub struct TwoTerminalStamp {
    /// (node+, node+)
    pub pp: StampLocation,
    /// (node+, node-)
    pub pn: StampLocation,
    /// (node-, node+)
    pub np: StampLocation,
    /// (node-, node-)
    pub nn: StampLocation,
    /// Pre-baked CSC indices for O(1) stamping (populated after matrix build)
    pub csc_pp: Option<CscIndex>,
    pub csc_pn: Option<CscIndex>,
    pub csc_np: Option<CscIndex>,
    pub csc_nn: Option<CscIndex>,
}

impl TwoTerminalStamp {
    pub fn new(node_pos: NodeId, node_neg: NodeId) -> Self {
        Self {
            pp: StampLocation {
                row: node_pos,
                col: node_pos,
            },
            pn: StampLocation {
                row: node_pos,
                col: node_neg,
            },
            np: StampLocation {
                row: node_neg,
                col: node_pos,
            },
            nn: StampLocation {
                row: node_neg,
                col: node_neg,
            },
            csc_pp: None,
            csc_pn: None,
            csc_np: None,
            csc_nn: None,
        }
    }

    /// Link this stamp to a StaticMatrix, caching CSC indices for O(1) access
    pub fn link(&mut self, matrix: &StaticMatrix) {
        let index = |location: StampLocation| {
            if self.pp.row != self.nn.row && location.row > 0 && location.col > 0 {
                matrix.get_index(location.row - 1, location.col - 1)
            } else {
                None
            }
        };
        // Assign every slot: relinking a grounded or tied terminal must clear
        // positions retained from its previous topology.
        self.csc_pp = index(self.pp);
        self.csc_pn = index(self.pn);
        self.csc_np = index(self.np);
        self.csc_nn = index(self.nn);
    }

    /// Stamp a conductance value using pre-baked CSC indices (O(1) per stamp)
    #[inline]
    pub fn stamp_direct(&self, matrix: &mut StaticMatrix, g: Value) {
        if self.pp.row == self.nn.row {
            return;
        }
        if let Some(idx) = self.csc_pp {
            matrix.stamp_direct(idx, g);
        }
        if let Some(idx) = self.csc_pn {
            matrix.stamp_direct(idx, -g);
        }
        if let Some(idx) = self.csc_np {
            matrix.stamp_direct(idx, -g);
        }
        if let Some(idx) = self.csc_nn {
            matrix.stamp_direct(idx, g);
        }
    }

    /// Stamp a conductance value into the matrix
    #[inline]
    pub fn stamp_conductance(&self, matrix: &mut TripletMatrix, g: Value) {
        if self.pp.row == self.nn.row {
            return;
        }
        if self.pp.row != 0 && self.pp.col != 0 {
            matrix.push(self.pp.row - 1, self.pp.col - 1, g);
        }
        if self.pn.row != 0 && self.pn.col != 0 {
            matrix.push(self.pn.row - 1, self.pn.col - 1, -g);
        }
        if self.np.row != 0 && self.np.col != 0 {
            matrix.push(self.np.row - 1, self.np.col - 1, -g);
        }
        if self.nn.row != 0 && self.nn.col != 0 {
            matrix.push(self.nn.row - 1, self.nn.col - 1, g);
        }
    }
}

//=============================================================================
// Main Circuit Data Structure
//=============================================================================

/// LTspice GSHUNT acts at the device terminals. A prime node behind a
/// model lead still takes the separate electrical-node RSHUNT, if present.
#[derive(Debug)]
struct IntrinsicShunts {
    nodes: rustc_hash::FxHashSet<NodeId>,
    rshunt: Value,
}

/// A physical row with at least one explicit discipline tolerance. Peaks
/// belong to the current assembly, including probes that get rolled back.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NatureRow {
    pub limits: rspice_veriloga_runtime::NatureTolerances,
    pub analog_peak: Value,
    pub mixed_peak: Value,
    pub generated_peak: Value,
}

/// High-performance circuit representation using Struct-of-Arrays
#[derive(Debug, Clone)]
pub struct JilesAthertonBinding {
    /// Index into `inductors` SoA arrays that owns this runtime branch/state.
    pub inductor_index: usize,
    /// Branch ordinal (1-indexed) allocated for this inductor.
    pub branch_ordinal: NodeId,
    /// Optional hidden state slot carrying Xyce LEVEL=1 magnetization.  The
    /// slot is appended after the public MNA block so branch ordinals and all
    /// external current/probe mappings remain stable.
    pub hidden_m_slot: Option<usize>,
    /// Optional hidden LEVEL=1 rate slot carrying Xyce's R state.
    pub hidden_r_slot: Option<usize>,
    /// Stateful Jiles-Atherton model used to update effective inductance.
    pub device: crate::device::passive::JilesAthertonInductor,
    /// Xyce nonlinear-core output namespace (`YMIN!<K-name>`), when this
    /// binding originated from a `K ... Core(...)` card.
    pub core_output_name: Option<String>,
    /// Whether the Core model requested SI rather than Xyce's default CGS
    /// B/H output units.
    pub core_bh_si_units: bool,
}

/// One winding in a shared Xyce nonlinear magnetic-core DAE.  The numeric
/// value on an Xyce Core winding is its turn count; the shared device uses
/// these values both for the aggregate ampere-turn field and for the
/// constant mutual charge matrix.
#[derive(Debug, Clone)]
pub struct XyceCoreWindingBinding {
    /// Index into the circuit's inductor SoA storage.
    pub inductor_index: usize,
    /// Effective winding turns: authored L-card count times the CORE model's
    /// TC1/TC2 temperature factor at the analysis temperature.
    pub turns: Value,
}

/// Runtime state for one canonical Xyce `K ... 1 CORE` device.  All windings
/// share one magnetization state and one nonlinear `mid(P)` factor; their
/// branch rows are coupled through the vacuum mutual-inductance matrix.
#[derive(Debug, Clone)]
pub struct XyceCoreGroupBinding {
    /// Canonical internal output namespace (`YMIN!KNAME`).
    pub core_output_name: String,
    /// Shared nonlinear constitutive state.
    pub device: crate::device::passive::JilesAthertonInductor,
    /// Hidden state slot carrying the shared LEVEL=1 magnetization state.
    /// Hidden slots are appended after the public MNA block.
    pub hidden_m_slot: Option<usize>,
    /// Hidden LEVEL=1 rate slot carrying Xyce's shared R state.
    pub hidden_r_slot: Option<usize>,
    /// Winding branches participating in the shared DAE.
    pub windings: Vec<XyceCoreWindingBinding>,
    /// Accepted dense `LOI` entries used as OneStep's charge history.  The
    /// vector is parallel to `windings` and is updated only at accepted
    /// transient endpoints.
    pub xyce_q_history: Vec<Value>,
    /// Scalar coupling value authored on the K-card.  Xyce's level-2
    /// MutIndNonLin2 path treats this as metadata and uses the canonical
    /// unity mutual matrix; retaining it here keeps the parsed topology
    /// available for future model levels without losing source information.
    pub coupling: Value,
    /// Whether Xyce should report B/H in SI rather than its default CGS
    /// output units.
    pub core_bh_si_units: bool,
}

/// Runtime binding for a coupled inductor pair.
#[derive(Debug, Clone)]
pub struct CoupledInductorPairBinding {
    /// Branch ordinal (1-indexed) for winding 1.
    pub branch1_ordinal: NodeId,
    /// Branch ordinal (1-indexed) for winding 2.
    pub branch2_ordinal: NodeId,
    /// Coupled inductor runtime device.
    pub device: crate::device::CoupledInductorPair,
}

/// Runtime binding for a multi-winding transformer.
#[derive(Debug, Clone)]
pub struct MultiWindingTransformerBinding {
    /// Branch ordinals (1-indexed) for each winding current.
    pub branch_ordinals: Vec<NodeId>,
    /// Transformer runtime device.
    pub device: crate::device::MultiWindingTransformer,
}

/// Circuit binding for one native Xyce memristor family.
///
/// `node_x` is integrated by a private unity capacitor in the ordinary
/// capacitor pipeline (`Qx = x`). Xyce's `N(...:R)` value is emitted as a
/// derived store waveform and deliberately does not occupy an MNA unknown.
#[derive(Debug, Clone)]
pub(crate) struct XyceMemristorBinding {
    pub name: String,
    pub node_pos: NodeId,
    pub node_neg: NodeId,
    pub node_x: NodeId,
    pub device: crate::device::XyceMemristor,
    /// Present only for TEAM. The value is trial-mutated before Newton and is
    /// therefore covered by the circuit's ordinary nonlinear rollback image.
    pub resistance_noise: Option<crate::device::XyceTeamResistanceNoiseRuntime>,
    /// Last defined Xyce `N(...:R)` store value. The upstream device updates
    /// this only when incremental conductance is nonzero, so it is persistent
    /// analysis state rather than a stateless derived quantity.
    pub resistance_store: Value,
}

/// One resistor noise policy, shared by all three electrical stamp forms.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResistorNoisePolicy {
    pub(crate) enabled: bool,
    pub(crate) absolute_temperature: Option<Value>,
    pub(crate) temperature_offset: Value,
    pub(crate) flicker: Option<ResistorFlickerNoise>,
}

/// Sparse authored resistor-noise temperatures that must remain absolute.
///
/// Most resistors inherit the analysis temperature, optionally shifted by
/// `DTEMP`, so allocating a parallel array for every circuit would make the
/// exceptional `TEMP` provenance look like device storage. This object owns
/// that exceptional state and keeps its representation canonical: omitted
/// slots are `None`, and trailing omissions are never retained.
#[derive(Debug, Clone, Default)]
struct ResistorNoiseTemperatureProvenance {
    absolute_by_resistor: Vec<Option<Value>>,
}

impl ResistorNoiseTemperatureProvenance {
    fn set_absolute(&mut self, resistor_index: usize, temperature: Value) {
        let materialized_len = resistor_index
            .checked_add(1)
            .expect("a resistor index derived from Vec::len() cannot overflow");
        self.absolute_by_resistor.resize(materialized_len, None);
        self.absolute_by_resistor[resistor_index] = Some(temperature);
    }

    fn clear(&mut self, resistor_index: usize) {
        if let Some(slot) = self.absolute_by_resistor.get_mut(resistor_index) {
            *slot = None;
        }
        self.trim_ambient();
    }

    fn trim_ambient(&mut self) {
        while self
            .absolute_by_resistor
            .last()
            .is_some_and(Option::is_none)
        {
            self.absolute_by_resistor.pop();
        }
    }

    #[inline]
    fn get(&self, resistor_index: usize) -> Option<Value> {
        self.absolute_by_resistor
            .get(resistor_index)
            .copied()
            .flatten()
    }

    #[inline]
    fn materialized_len(&self) -> usize {
        self.absolute_by_resistor.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.absolute_by_resistor.is_empty()
    }
}

/// Whether a Verilog-A or Verilog-AMS instance built so far connects node 0
/// through its own contributions, while the build still has to decide the
/// reference of a deck that names no node 0. A generated model's instance
/// counts as its `.va` source's would.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum GroundCensus {
    /// Nothing to decide: the deck names node 0, or its reference is chosen.
    #[default]
    Settled,
    /// The deck names no node 0, and no instance built so far connects it.
    Open,
    /// This instance's contributions connect node 0.
    Referenced(String),
}

/// A behavioral source whose small-signal transfer is a measured frequency
/// response: small-signal analyses stamp the response's gain times the
/// voltage of `input` in place of the linearization of the source's
/// expression, which realizes a rational fit of the response for the
/// operating point and the transient.
#[derive(Debug, Clone)]
pub(crate) struct FrequencyResponseSource {
    pub(crate) output: BehavioralOutput,
    pub(crate) input: NodeId,
    pub(crate) response: crate::netlist::FrequencyResponse,
}

/// One behavioral source, by family and index in that family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BehavioralOutput {
    Voltage(usize),
    Current(usize),
}

/// High-performance circuit representation using Struct-of-Arrays
///
/// `Clone` exists so embarrassingly-parallel sweeps (AC frequency points)
/// can give each worker thread an independent copy: device evaluation
/// caches use `Cell`/`RefCell` and are not shareable across threads.
#[derive(Debug, Clone)]
pub struct CircuitData {
    /// Node name to ID mapping, Fx-hashed: every terminal of every element
    /// is looked up here while the circuit is built.
    node_map: rustc_hash::FxHashMap<String, NodeId>,
    /// Whether the circuit has its reference node: an element named node 0,
    /// or the build chose one for a deck that names none.
    has_explicit_ground_reference: bool,
    /// Branch element name to branch ordinal mapping (for CCCS/CCVS control lookup)
    /// Keys are element names (e.g., "V1", "L1"), values are branch ordinals (1-indexed)
    branch_names: HashMap<String, NodeId>,
    /// Canonical branch names indexed by branch ordinal - 1.
    branch_name_by_ordinal: Vec<Option<String>>,
    /// Number of nodes (excluding ground)
    num_nodes: usize,
    /// Event-value domains attached to each node identity. The existing
    /// bridge route can attach digital and real representations to the same
    /// electrical node; event-node accessors share this typed record.
    pub(crate) net_kinds: NetKinds,
    /// Node identities an analog stamp reaches, by node id: the terminals of
    /// every flat analog element, the nodes a behavioral source reads, and the
    /// analog ports of every code model, auto-bridges included.
    ///
    /// `None` until a netlist build classifies them. A circuit assembled by
    /// hand therefore claims no event-only net and its analog namespace
    /// keeps every row it has always kept.
    pub(crate) analog_touched_nodes: Option<Vec<bool>>,
    /// Whether a mixed module drives an analog node another device touches,
    /// through a code model that reads an event net the module drives, as
    /// the D/A converter elaboration puts on a module output does. A netlist
    /// build decides it, once its converters are in place.
    #[cfg(feature = "veriloga")]
    pub(crate) mixed_module_drives_analog_load: bool,
    /// Number of branch current variables (voltage sources, inductors)
    num_branches: usize,
    /// Number of private scalar DAE state variables appended after the public
    /// node/branch MNA block.  These are intentionally not branch ordinals.
    hidden_state_count: usize,

    // Linear device storage (SoA for cache efficiency)
    pub(crate) resistors: Resistors,
    /// Selected parameter directions completed at their electrical field owners.
    pub(crate) parameter_direction: Option<Box<crate::netlist::ParameterDirectionCapture>>,
    /// Exceptional authored absolute `TEMP` provenance, allocated lazily and
    /// kept outside the exhaustively constructible public [`Resistors`] API.
    resistor_noise_temperature_provenance: Option<ResistorNoiseTemperatureProvenance>,
    pub(crate) resistor_branches: ResistorBranches,
    pub(crate) capacitors: Capacitors,
    pub(crate) inductors: Inductors,
    pub(crate) voltage_sources: VoltageSources,
    pub(crate) current_sources: CurrentSources,
    /// Parser/synthesis insertion sequence used to build Xyce's logical
    /// reversed-BFT device schedule after final node remapping.
    pub(crate) xyce_topology_order: Vec<xyce_load::XyceDeviceRef>,
    /// Frozen master/instance and independent-source load order.
    pub(crate) xyce_load_plan: xyce_load::XyceLoadPlan,
    /// Cached resistor `F*x` operator using Xyce's row arithmetic order.
    pub(crate) xyce_linear_f_operator: xyce_load::XyceLinearDaeOperator,

    // Nonlinear device storage (require Newton-Raphson iteration)
    pub(crate) diodes: Diodes,
    pub(crate) bjts: Bjts,
    pub(crate) mosfets: Mosfets,
    pub(crate) b3soi: B3SoiDds,
    pub(crate) b3soi_fd: B3SoiFds,
    pub(crate) b3soi_pd: B3SoiPds,
    /// Multiplier applied to the circuit-level device GMIN before it reaches
    /// BSIMSOI3 terminal-GMIN branches. Xyce defaults this to `1e-6`.
    pub(crate) b3soi_gmin_scale: Value,
    /// Nodes that no DC-conducting element ties to ground, as found during
    /// construction from the flattened elements.
    ///
    pub(crate) no_dc_path_nodes: Vec<String>,
    /// Subset of [`Self::no_dc_path_nodes`] whose ungrounded conductive
    /// components are driven by current-source equations and must therefore
    /// be rejected before numerical conditioning invents an operating point.
    pub(crate) fatal_no_dc_path_nodes: Vec<String>,
    /// The components of nodes that no element connects to ground once every
    /// winding holds its `IC=` current, which the initial-condition solve
    /// leaves to the capacitors on them. `None` when no winding has an IC;
    /// components the walk cannot be sure of are left out.
    pub(crate) ic_solve_unset_components: Option<Vec<Vec<String>>>,
    /// The one node the build holds at a fixed voltage in each part of the
    /// circuit that no element connects to ground.
    part_ties: Vec<PartTie>,
    /// Total RSHUNT and GSHUNT conductance on each electrical node in DC
    /// and transient equations, separate from the solver's GMIN diagonal.
    pub(crate) global_shunt_conductance: Value,
    /// RSHUNT alone in frequency-domain analyses. DC and transient
    /// linearizations switch this to the full conductance.
    pub(crate) small_signal_shunt_conductance: Value,
    /// Sorted private junctions behind generated series impedances.
    /// Only the external terminals own global shunts.
    private_series_nodes: Box<[NodeId]>,
    intrinsic_shunts: Option<std::sync::Arc<IntrinsicShunts>>,
    /// Private meter nodes map to their authored external terminal. They add no
    /// physical shunts and must not become the implicit ground reference.
    pub(crate) terminal_probe_nodes: HashMap<NodeId, NodeId>,
    pub(crate) terminal_probe_source_names: HashSet<String>,
    passive_leads: Option<Box<passive_leads::PassiveLeads>>,
    /// Meters on the Verilog-A instance terminals whose currents the deck
    /// names; empty for a deck that names none.
    pub(crate) veriloga_terminal_meters: Vec<VerilogATerminalMeter>,
    /// Each label a meter's current is also read by (`x1:iout`, a card's
    /// `d1:id`), with the meter's index in `veriloga_terminal_meters`: the
    /// meter's branch under another name.
    pub(crate) veriloga_terminal_labels: Vec<(usize, String)>,
    /// The module variables the deck reads of each runtime Verilog-A
    /// instance, beyond what an operating point lists anyway; empty for a
    /// deck that names none.
    pub(crate) veriloga_variable_reads: Vec<VerilogAVariableReads>,
    /// What each `$simprobe` reads; none when no call names anything here.
    pub(crate) simprobes: Option<Box<Simprobes>>,
    pub(crate) mos_terminal_layouts: HashMap<String, MosTerminalLayout>,
    pub(crate) bjt_terminal_layouts: HashMap<String, BjtTerminalLayout>,
    pub(crate) device_model_safety: HashMap<String, DeviceModelSafety>,
    /// Floating DC-conductive component index for each electrical node ID.
    /// Ground and nodes outside a floating component contain `None`.
    pub(crate) dc_floating_component_by_node: Vec<Option<usize>>,
    /// Original node spellings for each floating component, retained for
    /// deterministic diagnostics after circuit assembly.
    pub(crate) dc_floating_component_nodes: Vec<Vec<String>>,
    /// Whether each floating component is untouched by a model-specific DC
    /// terminal grouping and can therefore support a fatal topology proof.
    pub(crate) dc_floating_component_is_certain: Vec<bool>,
    /// Whether the component can translate as a unit without changing
    /// internal branch voltages, so its charge sets its common mode.
    pub(crate) dc_floating_component_is_passive: Vec<bool>,
    /// Whether a compiled module's terminal is on each floating component: the
    /// module can carry a current there that no deck element shows.
    pub(crate) dc_floating_component_has_module_terminal: Vec<bool>,
    pub(crate) bsim3v3: Bsim3v3s,
    pub(crate) bsim4v8: Bsim4v8s,
    /// Recorded matrix offsets of the BSIM4 conductance stamps.
    pub(crate) bsim4_stamp_replay: stamp_replay::StampReplay,
    /// Recorded matrix offsets of the BSIM4 transient charge companions.
    pub(crate) bsim4_charge_replay: std::cell::RefCell<stamp_replay::StampReplay>,
    pub(crate) vdmoses: Vdmoses,
    pub(crate) jfets: Vec<crate::device::Jfet>,
    pub(crate) xyce_memristors: Vec<XyceMemristorBinding>,
    /// Node IDs occupied by private non-electrical DAE state variables.
    /// Maintained alongside node remapping so hot solver classification is O(1).
    pub(crate) non_electrical_state_nodes: HashSet<NodeId>,
    /// Explicit physical limits by bound, non-ground node. Empty for
    /// ordinary SPICE circuits and the default electrical discipline.
    pub(crate) nature_tolerances: rustc_hash::FxHashMap<NodeId, NatureRow>,
    /// Avoid per-contribution observation for potential-only nets.
    pub(crate) has_nature_flow_limits: bool,
    /// The nodes a Verilog-A instance, or an N-port's rational model, creates
    /// for its own solver unknowns rather than for nets, by the name each was
    /// created under: names, not IDs, because a ground remap renumbers nodes
    /// after the builder is done.
    pub(crate) veriloga_instance_unknowns: Vec<(String, crate::solver::InstanceUnknown)>,
    /// The nodes a Verilog-A port or internal node gives a potential that is
    /// not a voltage, with its units (`K` on a thermal net), by name for the
    /// reason [`Self::veriloga_instance_unknowns`] gives.
    pub(crate) veriloga_potential_units: Vec<(String, String)>,
    /// Node IDs a Verilog-A or generated compact model's instance owns: its
    /// internal nodes, and the nets of its own that the terminals a card left
    /// out sit on. None of them takes the final nodal GMIN floor
    /// ([`Self::receives_nodal_gmin`]); the first operating-point assembly
    /// drops from the set any node no equation reaches, which takes the floor
    /// again (`Engine::settle_compact_model_private_nodes`).
    pub(crate) compact_model_private_nodes: HashSet<NodeId>,
    /// The native elements that stand for translated XSPICE code models, by
    /// uppercased name. They are a code model's insides, not devices of their
    /// own, so the linearized `.sens` reports no row for them, as ngspice
    /// reports none for a code model.
    pub(crate) translated_code_model_elements: HashSet<String>,
    /// The rational transfers translated `s_xfer` code models realize, so a
    /// small-signal analysis names the instance whose pole it lands on.
    pub(crate) translated_transfers: Vec<TranslatedTransfer>,
    /// The translated A-cards whose ports connect node 0, for the ground
    /// census of a deck that names no node 0.
    pub(crate) translated_ground_referents: Vec<String>,
    /// The placed code models that stand for a part with noise of its own
    /// and describe none, by instance and code model.
    pub(crate) noiseless_code_models: Vec<(String, &'static str)>,
    /// The nodes the first operating-point assembly dropped from
    /// [`Self::compact_model_private_nodes`] because nothing reads their
    /// voltage, or `None` before that assembly; a node a later assembly's
    /// stamps reach leaves it and rejoins the private set
    /// (`Engine::settle_compact_model_private_nodes`).
    pub(crate) settled_compact_model_private_nodes: Option<Vec<NodeId>>,
    /// The sub-networks of compact-model private nodes among
    /// [`Self::settled_compact_model_private_nodes`] that no DC equation
    /// ties to the rest of the circuit or to ground, each held through GMIN
    /// together until a stamp ties one of them out
    /// (`Engine::settle_compact_model_private_nodes`).
    pub(crate) floating_compact_model_islands: Vec<Vec<NodeId>>,
    /// The deck nets among [`Self::settled_compact_model_private_nodes`]: a
    /// compact model's terminal net no equation reaches, which leaves the
    /// settled set for the deck's nodes, not the private ones.
    pub(crate) settled_compact_model_terminal_nets: Vec<NodeId>,
    /// The GMIN an assembly that stamps no nodal floor installs on each of
    /// [`Self::settled_compact_model_private_nodes`]: the engine's floor
    /// value, `gmin_target` (`Engine::stamp_nodal_gmin`).
    pub(crate) settled_node_gmin: Value,
    /// The ties a held operating point carries its `.IC` nodes through
    /// where the dialect's simulator ties rather than pins them (QSPICE):
    /// each `(row, conductance, voltage)` is a resistor of `1 / conductance`
    /// from the node to a source at the `.IC` value. Empty outside that solve
    /// (`Engine::solve_nonlinear_holding_initial_conditions_and_abort`).
    pub(crate) dc_initial_condition_ties: Vec<(usize, Value, Value)>,
    /// Node IDs with a startup voltage constraint across an unseeded
    /// winding short. Empty outside the initial transient bias solve.
    pub(crate) winding_bias_ties: Vec<NodeId>,
    /// The node rows each floating `.IC` or `.NODESET` group holds together,
    /// its first node the one the group's voltages are measured from. No
    /// group touches ground. An operating point that holds a group keeps the
    /// sum of its nodes' current balances in one row, so the matrix reserves
    /// that sum's positions in each of the group's rows, and those that tie
    /// the group's nodes to each other.
    pub(crate) floating_startup_groups: Vec<Vec<NodeId>>,
    /// The `idt()` integrals of the behavioral sources, each with its
    /// private node.
    pub(crate) integral_nodes: Vec<crate::netlist::IntegralNode>,
    /// Whether the expressions hold those integrals, as a periodic analysis
    /// builds them, so the circuit has none of those nodes and elements.
    pub(crate) integrals_in_expressions: bool,
    /// Of [`Self::compact_model_private_nodes`], those whose row some
    /// equation of the owning model can write a Jacobian entry into at DC,
    /// whatever its bias: the model's stamp pattern, not one evaluation.
    pub(crate) compact_model_dc_driven_nodes: HashSet<NodeId>,
    /// Of [`Self::compact_model_private_nodes`], those whose voltage some
    /// stamp location of the owning model reads, in any analysis.
    pub(crate) compact_model_read_nodes: HashSet<NodeId>,
    /// Selects each family-specific state equation during a DC/startup
    /// operating-point solve instead of its transient dynamic equation.
    pub(crate) xyce_memristor_operating_point_mode: bool,
    /// The DC operating-point solve runs without the nodal GMIN floor, as
    /// ngspice's NIiter does at CKTdiagGmin = 0, while the engine tries its
    /// operating-point solve there.
    pub(crate) zero_dc_nodal_floor: bool,
    /// The solve without the nodal floor failed once on this circuit,
    /// so its later operating points keep the floor.
    pub(crate) dc_nodal_floor_retained: bool,
    /// Zero-based rows of the nodes the operating point solved without the
    /// nodal floor found with no DC path: each takes GMIN alone
    /// ([`Self::settled_node_gmin`]) in every assembly that stamps no nodal
    /// floor, so the rest of the circuit keeps none.
    pub(crate) dc_floor_held_nodes: Vec<usize>,

    // Controlled sources
    pub(crate) vcvs: Vcvs,
    pub(crate) vccs: Vccs,
    pub(crate) cccs: Cccs,
    pub(crate) ccvs: Ccvs,

    // Pending control element resolutions (element name -> CCCS/CCVS indices)
    /// CCCS elements pending control branch resolution: (cccs_index, control_element_name)
    pending_cccs: Vec<(usize, String)>,
    /// CCVS elements pending control branch resolution: (ccvs_index, control_element_name)
    pending_ccvs: Vec<(usize, String)>,
    /// ISWITCH elements pending control branch resolution: (iswitch_index, control_element_name)
    pending_iswitch: Vec<(usize, String)>,

    // Advanced device storage
    pub(crate) vswitches: Vec<crate::device::VoltageSwitch>,
    pub(crate) iswitches: Vec<crate::device::CurrentSwitch>,
    pub(crate) generic_switches: Vec<crate::device::GenericSwitch>,
    pub(crate) tlines: Vec<crate::device::TransmissionLine>,
    pub(crate) coupled_tlines: Vec<crate::device::CoupledTransmissionLine>,
    /// N-port blocks read from Touchstone files.
    pub(crate) nports: Vec<crate::device::nport::NPort>,
    pub(crate) couplings: Vec<crate::device::InductorCoupling>,
    pub(crate) coupled_inductor_pairs: Vec<CoupledInductorPairBinding>,
    pub(crate) multi_winding_transformers: Vec<MultiWindingTransformerBinding>,
    pub(crate) jiles_atherton_inductors: Vec<JilesAthertonBinding>,
    /// Shared nonlinear Xyce Core devices with two or more windings.
    pub(crate) xyce_core_groups: Vec<XyceCoreGroupBinding>,
    /// Whether the most recent transient Newton assembly encountered an
    /// unsolved Xyce Core constitutive endpoint.  A Core trial that cannot
    /// solve its hidden magnetic equation must reject the candidate step;
    /// falling back to the ordinary linear companion would silently solve a
    /// different circuit equation.
    pub(crate) xyce_core_trial_invalid: bool,
    /// Explicit branch residuals from the current Xyce Core transient stamp.
    ///
    /// The correction-form Newton solve uses `J * delta = -F`.  Reconstructing
    /// `-F` as `b - A*x` can erase the small constitutive residual when the
    /// companion/history terms are much larger than the Core equation, so the
    /// stamp retains the exact residual for the branch rows it owns.
    pub(crate) xyce_core_transient_residuals: Vec<(usize, Value)>,
    /// Freshly stamped LEVEL=2 current-coordinate rounding bounds. None
    /// refuses a winding-voltage constraint that does not close. This is
    /// assembly scratch, not accepted device or checkpoint state.
    pub(crate) xyce_core_transient_roundoff: Vec<(usize, Option<Value>)>,
    /// Circuit-level transient step-size hint for synthesized distributed
    /// structures that need finer temporal resolution than the user-level
    /// `.tran` print/max-step request to preserve propagation fidelity.
    pub(crate) transient_max_step_hint: Option<Value>,

    // Behavioral sources (expression-based B-elements)
    pub(crate) behavioral_sources: BehavioralSources,
    pub(crate) behavioral_rhs: crate::device::behavioral::BehavioralRhs,
    /// Indexed by the current source carrying the large-signal law.
    pub(crate) behavioral_resistors: std::collections::BTreeMap<usize, BehavioralResistor>,
    pub(crate) small_signal_time: Value,
    /// Behavioral sources that small-signal analyses answer with a measured
    /// frequency response instead of their expression's linearization.
    pub(crate) frequency_responses: Vec<FrequencyResponseSource>,

    /// Every discrete-event lane, and the questions the analog stepper asks
    /// them: what activation is next, and what interval it may not advance
    /// below.
    ///
    /// The HDL process wheel and the code-model event queue are one owner
    /// because they are one clock's followers. See [`scheduler`].
    pub(crate) scheduler: scheduler::CircuitScheduler,

    // XSPICE code model instances
    /// XSPICE instance storage for code model evaluation
    pub(crate) xspice_instances: XspiceInstances,
    /// The electronic loads among those instances, with the law and nodes
    /// their operating-point entries are read from.
    pub(crate) electronic_loads: Vec<ElectronicLoadTerminals>,
    /// Cached presence of event-driven XSPICE ports.
    pub(crate) xspice_has_event_driven_devices: bool,
    /// What the build decided about which code runs this circuit and no
    /// collection records: the deck's own event-driven code models (the
    /// connect-rule converters a build inserts are XSPICE instances too), and
    /// each card that ran a native port in place of a generated model this
    /// build lacks. [`Self::execution_backends`] adds the rest.
    pub(crate) build_backends: crate::backends::ExecutionBackends,
    /// ngspice-style total LOAD() contribution per event node.
    pub(crate) xspice_event_loads: crate::xspice::EventLoads,
    /// Scratch nodes touched while applying a batch of XSPICE digital events.
    pub(crate) xspice_touched_digital_nodes: Vec<NodeId>,
    /// Scratch nodes touched while applying a batch of XSPICE real-valued events.
    pub(crate) xspice_touched_real_nodes: Vec<NodeId>,
    /// Instances the current settle pass still owes an evaluation. Scratch,
    /// reused across calls.
    pub(crate) xspice_dispatch_pending: XspiceInstanceSet,
    /// The same, accumulated for the next pass.
    pub(crate) xspice_dispatch_next_pending: XspiceInstanceSet,
    /// Code-model outputs of the two most recent Newton iterates at one
    /// candidate point, which is what the XSPICE convergence criterion
    /// compares. Deliberately outside every rollback image, for the reason
    /// [`XspiceOutputIterates`] gives.
    pub(crate) xspice_output_iterates: XspiceOutputIterates,
    /// How far ahead of the clock an instant a code model scheduled is still
    /// the current instant in a transient evaluation
    /// ([`crate::numerics::integration::code_model_coincidence`]). The
    /// transient stepper sets it for each attempt from its floor and its
    /// breakpoint schedule; every other analysis evaluates with the
    /// compatibility window.
    pub(crate) xspice_code_model_coincidence: Value,
    /// End of the segment being solved. A continuation can extend beyond
    /// the original source time basis without changing source defaults.
    pub(crate) xspice_event_stop: Value,
    /// Set while an operating-point Newton load evaluates the XSPICE
    /// instances ([`Self::evaluate_xspice_operating_point_load`]).
    pub(crate) xspice_operating_point_load: bool,
    /// XSPICE code model registry (shared across instances)
    pub(crate) xspice_registry: Arc<CodeModelRegistry>,
    /// First XSPICE evaluation failure seen during the current analysis.
    pub(crate) xspice_evaluation_error: Option<String>,
    /// The last XSPICE evaluation warning already written to the log.
    ///
    /// A code model's failure is not tolerated — it is latched into
    /// `xspice_evaluation_error` and ends the run at the next acceptance. This
    /// field only suppresses the repetition: the same warning was written once
    /// per Newton iteration, which on a failing timepoint buries the log ahead
    /// of the error that explains it. It is cleared at every accepted step and
    /// at every DC solve, so the suppression cannot outlive the point it was
    /// measured at.
    pub(crate) xspice_evaluation_warning: Option<String>,
    /// Time-domain device-noise injection for a `.TRAN … NOISEFMAX=` run.
    ///
    /// Present only while such a transient is running: the engine installs it
    /// after the run's initial operating point — which is therefore the
    /// deterministic one — and refreshes the amplitudes from the solution at
    /// every accepted step. Every other analysis leaves it absent and so
    /// stamps nothing.
    pub(crate) transient_device_noise: Option<Box<device_noise::TransientDeviceNoise>>,
    /// What [`Self::inject_steadily`] adds to the right-hand side of each
    /// solution row beside the independent sources.
    pub(crate) steady_injection: Option<Box<[(usize, crate::Value)]>>,

    // Verilog-A devices (feature-gated)
    #[cfg(feature = "veriloga")]
    pub(crate) veriloga_devices: crate::device::veriloga::VerilogADevices,
    /// The compiled module behind each runtime Verilog-A instance, by the
    /// instance's lower-case name: its operating point reads the module's
    /// outputs through it.
    #[cfg(feature = "veriloga")]
    pub(crate) veriloga_instance_modules: std::collections::HashMap<
        String,
        std::sync::Arc<rspice_veriloga::canonical_ir::CanonicalIrArtifact>,
    >,
    /// Running hosts for instantiated mixed Verilog-AMS modules.
    ///
    /// Beside the analog instances rather than beside `xspice_instances`,
    /// because what a mixed module *is* is one Verilog-A instance whose
    /// discrete half is also executed: it stamps continuous equations through
    /// the same runtime, takes its terminals from the same X-card, and is
    /// selected by the same `.VERILOGA` include. What it borrows from XSPICE is
    /// the transactional idiom, not the storage.
    #[cfg(feature = "veriloga")]
    pub(crate) mixed_signal_hosts: Vec<crate::xspice::verilog::MixedSignalHost>,
    /// See [`GroundCensus`]; the build alone writes and reads it.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) ground_census: GroundCensus,
    #[cfg(feature = "veriloga-builtins-base")]
    pub(crate) generated_veriloga_devices: crate::device::veriloga_builtins::BuiltinVerilogADevices,
    /// Solver-controlled `$simparam` environment. This is deliberately not
    /// part of nonlinear device snapshots: rollback must not change the
    /// continuation stage selected by the engine.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) generated_simulation_parameters:
        rspice_veriloga_runtime::GeneratedSimulationParameters,
    /// The time Verilog-A's `$abstime` reads while the circuit is evaluated
    /// as a frozen-time point (an equilibrium solve, or a small-signal
    /// frequency point around it): zero at the operating point, and the
    /// state's time when a small-signal analysis linearizes around an
    /// accepted transient state, which is the circuit as it is at that time
    /// (Spectre's `actimes`).
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) veriloga_point_time: Value,
    /// Where accepted analog output tasks (`$strobe`, `$display`, ...)
    /// print: the run's HDL output sink, when the run has one.
    pub(crate) analog_task_output: Option<std::sync::Arc<dyn crate::config::HdlOutputSink>>,
    /// Every converter the build inserted on a mixed boundary; see
    /// [`CircuitData::converter_insertions`].
    pub(crate) converter_insertions: Vec<ConverterInsertion>,
    /// Devices built from a model card flagged `noiseless`, upper-cased:
    /// their noise sources stay out of every noise analysis.
    pub(crate) noiseless_devices: std::collections::HashSet<String>,
    /// The `supplySensitivity` and `groundSensitivity` attributes on mixed
    /// modules' ports, for the converters the build inserts on those ports.
    #[cfg(feature = "veriloga")]
    pub(crate) port_sensitivities: Vec<PortSensitivity>,
    /// The discipline each mixed module's port declares, and its module's
    /// default, by instance and port: a connect statement applies only to
    /// the disciplines it names.
    #[cfg(feature = "veriloga")]
    pub(crate) port_disciplines: HashMap<(String, String), PortDiscipline>,
    /// Device evaluation time summed while a transient's phase timings arm
    /// it around one Newton assembly; `None`, reading no clock, otherwise.
    pub(crate) device_evaluation_clock: Option<std::time::Duration>,
}

/// Adapter to use StaticMatrix with MatrixStamper trait
struct StaticMatrixStamper<'a> {
    matrix: &'a mut StaticMatrix,
    rhs: &'a mut [Value],
}

impl<'a> MatrixStamper for StaticMatrixStamper<'a> {
    fn stamp(&mut self, row: NodeId, col: NodeId, value: Value) {
        if row > 0 && col > 0 {
            self.matrix.add(row - 1, col - 1, value);
        }
    }

    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        if index > 0 && index <= self.rhs.len() {
            self.rhs[index - 1] += value;
        }
    }
}

/// Assembly-local rounding errors on shared current rows. Keep them
/// through independent, runtime and mixed stamps: a later family can
/// cancel the high part of any earlier sum. Exact additions store nothing.
#[derive(Default)]
pub(crate) struct StampRemainders(rustc_hash::FxHashMap<usize, Value>);

impl StampRemainders {
    #[inline]
    pub(crate) fn add(&mut self, row: usize, slot: &mut Value, term: Value) {
        let mut error = 0.0;
        crate::numerics::compensated_add(slot, &mut error, term);
        if error != 0.0 {
            *self.0.entry(row).or_default() += error;
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn subtract_from(self, tails: &mut Self, rows: &mut [Value]) {
        for (row, amount) in self.0 {
            tails.add(row, &mut rows[row], -amount);
        }
    }

    pub(crate) fn halve(&mut self) {
        for value in self.0.values_mut() {
            *value *= 0.5;
        }
    }

    pub(crate) fn finish(self, rows: &mut [Value]) {
        for (row, error) in self.0 {
            rows[row] += error;
        }
    }
}

/// The settled mixed residual, with low terms for the full static DAE.
pub(crate) type MixedStatic = (Vec<Value>, StampRemainders);

/// The right-hand side half of [`StaticMatrixStamper`], for a residual that
/// has already read its matrix.
struct RhsStamper<'a> {
    rhs: &'a mut [Value],
}

impl MatrixStamper for RhsStamper<'_> {
    fn stamp(&mut self, _row: NodeId, _col: NodeId, _value: Value) {}

    fn stamp_rhs(&mut self, index: NodeId, value: Value) {
        if index > 0 && index <= self.rhs.len() {
            self.rhs[index - 1] += value;
        }
    }
}

impl Default for CircuitData {
    fn default() -> Self {
        Self::new()
    }
}
