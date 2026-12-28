//! Numerical solvers for circuit simulation

pub mod arc_length;
pub mod convergence;
mod newton;
#[doc(hidden)]
pub use rspice_matrix::klu_backend_enabled;
pub use rspice_matrix::{
    CircuitLuOrientation, CircuitLuRobustness, CircuitLuRowScaling, ComplexMatrix, CscIndex,
    CscPatternToken, DivisionPolicy, FactorizationRequest, NumericFactorizationPolicy,
    RealSolverBackend, SolverError, SolverOptions, SparseLuSolver, StaticMatrix, TripletMatrix,
};

/// Compatibility path for the solver benchmark and downstream diagnostics.
pub mod klu {
    pub use rspice_matrix::KluSolver;
}

pub use arc_length::{ArcLengthConfig, ArcLengthContinuation, ArcLengthState};
pub use convergence::{PseudoTransient, SourceStepper};
pub use newton::*;

use crate::Value;
use crate::event_net::{EventOnlyNetKind, EventTraceSurface, event_only_voltage_refusal};
use std::collections::HashMap;
use std::sync::OnceLock;

/// The power of a circuit's parts at its operating point, in watts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PowerBalance {
    /// What the parts that turn power into heat take in together.
    pub dissipated: Value,
    /// The one of them that takes in most, and how much.
    pub largest: Option<(String, Value)>,
    /// What the sources, independent and controlled, deliver together, less
    /// what any of them takes in.
    pub delivered: Value,
    /// How many parts are in neither sum, because their power cannot be
    /// worked out.
    pub uncounted: usize,
}

/// Simulation result containing node voltages and branch currents
#[derive(Debug, Clone)]
pub struct SimulationResult {
    /// Node voltages indexed by node ID (0 = ground = 0V)
    pub node_voltages: Vec<Value>,
    /// Node names indexed by node ID (index 0 = "0" for ground)
    /// This allows mapping `node_voltages[i]` to actual net names from netlist
    pub node_names: Vec<String>,
    /// Branch currents for voltage sources/inductors
    pub branch_currents: Vec<Value>,
    /// Canonical branch names aligned with `branch_currents`
    pub branch_names: Vec<String>,
    /// Named real-valued operating-point observables evaluated from the
    /// converged circuit state. Keys use their canonical SPICE probe form
    /// (for example `I(R1)`, `P(R1)`, `R1:R`, or `N(V1_BRANCH)`).
    ///
    /// Unlike reconstructing a device quantity from the source netlist,
    /// these values preserve the actual per-point circuit configuration for
    /// parameter, temperature, and nested DC sweeps.
    pub dc_observables: Vec<(String, Value)>,
    /// Case-insensitive lookup index for observables populated by the engine.
    /// The ordered public vector remains the export view; this index prevents
    /// large .PRINT DC requests from degrading to an O(columns^2) scan.
    dc_observable_index: OnceLock<HashMap<String, Value>>,
    /// Time points (for transient analysis)
    pub time_points: Vec<Value>,
    /// Voltage waveforms, indexed `[node_id][time_index]`.
    pub voltage_waveforms: Vec<Vec<Value>>,
    /// Which node identities carry events rather than an analog level, in the
    /// domain that owns each, positionally aligned with `node_voltages`.
    ///
    /// A transient result says "this net has no voltage" by leaving its
    /// waveform column empty. This type has no such room: `node_voltages` is
    /// dense and indexed BY NODE ID, and every DC consumer — the sweep
    /// projections, the Monte Carlo driver, the parametric sweeps — reads it
    /// back that way, so dropping a row would renumber every row after it.
    /// The absence is therefore carried beside the values rather than in
    /// them: the slot still holds whatever the assembly closed the
    /// placeholder row with, and this mask is what says that number is not a
    /// voltage. The accessors here refuse it, and every surface that renders
    /// or exports the table skips it.
    ///
    /// Kept private so the invariant — one entry per `node_voltages` slot,
    /// never masking ground — belongs to this type rather than to each of its
    /// producers.
    event_only_nodes: Vec<Option<EventOnlyNetKind>>,
    /// Which node identities are a Verilog-A instance's own solver unknowns
    /// rather than nets, positionally aligned with `node_voltages`.
    ///
    /// Such an unknown takes a node slot because that is how the solver
    /// numbers it, but its value is not a net's voltage: a branch current is
    /// in amperes, and an unknown the module never named is no quantity a
    /// reader asked for. Private for the same reason `event_only_nodes` is.
    instance_unknowns: Vec<Option<InstanceUnknown>>,
    /// The units a node's value is in where its discipline's potential is
    /// not a voltage (`K` for a thermal net), aligned with `node_voltages`;
    /// `None` is volts. Private for the same reason `event_only_nodes` is.
    potential_units: Vec<Option<String>>,
    /// The power of the circuit's parts, where the result is an operating
    /// point solved for itself; `None` for a point of a sweep.
    pub power: Option<PowerBalance>,
}

/// What a node-indexed slot holds when a Verilog-A instance owns it as a
/// solver unknown rather than as a net.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum InstanceUnknown {
    /// The current through a branch the module names (`X1:b`), in amperes.
    BranchCurrent,
    /// An unknown the module never named (`X1:__br1`, `X1.__flow_state0`):
    /// solved for, but not a quantity listed with the circuit's voltages.
    Private,
}

impl InstanceUnknown {
    /// What a node slot holds, as one byte for a digest: 0 a net, 1 a
    /// branch's current, 2 an unknown the module never named.
    pub fn code(unknown: Option<Self>) -> u8 {
        match unknown {
            None => 0,
            Some(Self::BranchCurrent) => 1,
            Some(Self::Private) => 2,
        }
    }
}

impl SimulationResult {
    pub fn new(num_nodes: usize, num_branches: usize) -> Self {
        // Build default node names: "0" for ground, "1", "2", etc. for other nodes
        let node_names: Vec<String> = (0..=num_nodes).map(|i| i.to_string()).collect();
        Self {
            node_voltages: vec![0.0; num_nodes + 1], // +1 for ground
            node_names,
            branch_currents: vec![0.0; num_branches],
            branch_names: vec![String::new(); num_branches],
            dc_observables: Vec::new(),
            dc_observable_index: OnceLock::new(),
            time_points: Vec::new(),
            voltage_waveforms: Vec::new(),
            event_only_nodes: vec![None; num_nodes + 1],
            instance_unknowns: vec![None; num_nodes + 1],
            potential_units: vec![None; num_nodes + 1],
            power: None,
        }
    }

    /// Number of scalar result values retained by this result.
    ///
    /// Names and lookup indexes are metadata; this count tracks numerical
    /// payloads for aggregate resource accounting.
    pub fn retained_value_count(&self) -> usize {
        self.node_voltages
            .len()
            .saturating_add(self.branch_currents.len())
            .saturating_add(self.dc_observables.len())
            .saturating_add(self.time_points.len())
            .saturating_add(
                self.voltage_waveforms
                    .iter()
                    .map(Vec::len)
                    .fold(0usize, usize::saturating_add),
            )
    }

    /// Append an engine-owned DC observable and update its lookup index.
    #[doc(hidden)]
    pub fn push_dc_observable(&mut self, name: String, value: Value) {
        if let Some(index) = self.dc_observable_index.get_mut() {
            index.insert(name.to_ascii_lowercase(), value);
        }
        self.dc_observables.push((name, value));
    }

    /// Keep only the DC observables `keep` names, releasing the rest.
    pub fn retain_dc_observables(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.dc_observables.retain(|(name, _)| keep(name));
        self.dc_observables.shrink_to_fit();
        self.dc_observable_index = OnceLock::new();
    }

    /// Look up a converged DC observable by its SPICE probe name: spelled so
    /// first, then in any case. A Verilog-A module tells `gm` from `GM`.
    /// A differential voltage is stored only when the individual node
    /// values lost precision. A sweep can alternate between the stored
    /// and directly representable forms of the same probe.
    pub fn try_dc_observable_named(&self, name: &str) -> Option<Value> {
        self.stored_dc_observable(name).or_else(|| {
            let (prefix, args) = name.split_once('(')?;
            if !prefix.eq_ignore_ascii_case("V") {
                return None;
            }
            let (a, b) = args.strip_suffix(')')?.split_once(',')?;
            let pair = (a.trim(), b.trim());
            if pair.0.is_empty() || pair.1.is_empty() {
                return None;
            }
            if pair != (a, b)
                && let Some(value) = self.stored_dc_observable(&format!("V({},{})", pair.0, pair.1))
            {
                return Some(value);
            }
            let node = |name: &str| {
                let i = self
                    .node_names
                    .iter()
                    .position(|s| s.eq_ignore_ascii_case(name))?;
                if self.instance_unknown(i).is_some() {
                    return None;
                }
                self.try_voltage(i)
            };
            let value = node(pair.0)? - node(pair.1)?;
            value.is_finite().then_some(value)
        })
    }

    fn stored_dc_observable(&self, name: &str) -> Option<Value> {
        // Most results are never asked, and a large one publishes several
        // names per device, so the index is built at the first lookup.
        let index = self.dc_observable_index.get_or_init(|| {
            self.dc_observables
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), *value))
                .collect()
        });
        if index.len() == self.dc_observables.len() && !index.is_empty() {
            return index.get(&name.to_ascii_lowercase()).copied();
        }
        let find = |same: fn(&str, &str) -> bool| {
            self.dc_observables
                .iter()
                .find_map(|(candidate, value)| same(candidate, name).then_some(*value))
        };
        find(|candidate, name| candidate == name)
            .or_else(|| find(crate::naming::same_device_value))
            .or_else(|| find(str::eq_ignore_ascii_case))
    }

    /// Which event domain owns a node identity outright, if one does.
    ///
    /// `Some(_)` means this analysis solved no voltage for the node: the row
    /// it owns is the placeholder the assembly closes with `v = 0` to restore
    /// rank, and the net's values live in the event domain the kind names.
    /// Ground and every ordinary analog node answer `None`.
    pub fn event_only_node_kind(&self, node: usize) -> Option<EventOnlyNetKind> {
        if node == 0 {
            return None;
        }
        self.event_only_nodes.get(node).copied().flatten()
    }

    /// [`Self::event_only_node_kind`] for the whole table at once, aligned
    /// with `node_voltages`.
    ///
    /// Export and projection surfaces walk the whole namespace, so they read
    /// the mask once rather than asking per node.
    pub fn event_only_nodes(&self) -> &[Option<EventOnlyNetKind>] {
        &self.event_only_nodes
    }

    /// Record which node identities the circuit classified as event-only.
    ///
    /// The engine calls this with the circuit's own classification once a
    /// point is solved; a binding that rebuilds a result from its serialized
    /// state calls it to restore what that state recorded. The vector is
    /// normalized to `node_voltages`, and ground is never masked, so a
    /// producer cannot leave the two out of step.
    pub fn set_event_only_nodes(&mut self, nodes: Vec<Option<EventOnlyNetKind>>) {
        self.event_only_nodes = nodes;
        self.event_only_nodes.resize(self.node_voltages.len(), None);
        if let Some(ground) = self.event_only_nodes.first_mut() {
            *ground = None;
        }
    }

    /// What a Verilog-A instance's solver unknown in this node slot holds, or
    /// `None` for a net (ground included).
    pub fn instance_unknown(&self, node: usize) -> Option<InstanceUnknown> {
        self.instance_unknowns.get(node).copied().flatten()
    }

    /// Record which node identities are Verilog-A instance unknowns, aligned
    /// with `node_voltages`; normalized the way [`Self::set_event_only_nodes`]
    /// normalizes its mask, so ground is never one.
    pub fn set_instance_unknowns(&mut self, unknowns: Vec<Option<InstanceUnknown>>) {
        self.instance_unknowns = unknowns;
        self.instance_unknowns
            .resize(self.node_voltages.len(), None);
        if let Some(ground) = self.instance_unknowns.first_mut() {
            *ground = None;
        }
    }

    /// The units a node's value is in when its discipline's potential is not
    /// a voltage (`K` for a thermal net), or `None` for volts.
    pub fn potential_units(&self, node: usize) -> Option<&str> {
        self.potential_units.get(node).and_then(Option::as_deref)
    }

    /// Record the units of each node whose discipline's potential is not a
    /// voltage, aligned with `node_voltages`; normalized the way
    /// [`Self::set_event_only_nodes`] normalizes its mask.
    pub fn set_potential_units(&mut self, units: Vec<Option<String>>) {
        self.potential_units = units;
        self.potential_units.resize(self.node_voltages.len(), None);
        if let Some(ground) = self.potential_units.first_mut() {
            *ground = None;
        }
    }

    /// Get voltage at a node.
    ///
    /// Panics when `node` is out of range, and when the node carries events
    /// rather than a voltage. Use [`Self::try_voltage`] when probing
    /// dynamically-specified nodes.
    #[track_caller]
    pub fn voltage(&self, node: usize) -> Value {
        if node == 0 {
            return 0.0;
        }

        if let Some(kind) = self.event_only_node_kind(node) {
            let name = self
                .node_names
                .get(node)
                .cloned()
                .unwrap_or_else(|| node.to_string());
            panic!(
                "{}",
                event_only_voltage_refusal(&name, kind, EventTraceSurface::SolvedPoint,)
            );
        }

        self.try_voltage(node).unwrap_or_else(|| {
            panic!(
                "node {} out of range for SimulationResult with {} nodes",
                node,
                self.node_voltages.len().saturating_sub(1)
            )
        })
    }

    /// Get voltage at a node, returning `None` for invalid node IDs and for a
    /// node that carries events rather than a voltage.
    ///
    /// The second case is absence, not error: the slot exists and holds the
    /// placeholder row's number, and answering with it would publish 0 V for
    /// a net that carries logic. Callers that need to say which of the two it
    /// was ask [`Self::event_only_node_kind`].
    pub fn try_voltage(&self, node: usize) -> Option<Value> {
        if node == 0 {
            Some(0.0)
        } else if self.event_only_node_kind(node).is_some() {
            None
        } else {
            self.node_voltages.get(node).copied()
        }
    }

    /// Resolve a node name to a node index, treating common ground aliases as
    /// node 0.
    pub fn node_index_named(&self, name: &str) -> Option<usize> {
        if Self::is_ground_name(name) {
            return Some(0);
        }

        self.node_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))
    }

    /// Get voltage at a node by name, returning `None` when the name does not
    /// resolve to a known node.
    pub fn try_voltage_named(&self, name: &str) -> Option<Value> {
        let node = self.node_index_named(name)?;
        self.try_voltage(node)
    }

    /// Get branch current by index
    ///
    /// Branch currents are stored for voltage sources and inductors
    /// which require additional MNA variables.
    #[inline]
    pub fn branch_current(&self, branch_idx: usize) -> Option<Value> {
        self.branch_currents.get(branch_idx).copied()
    }

    /// Get branch current by canonical element name stored in the result.
    pub fn branch_current_named(&self, name: &str) -> Option<Value> {
        let branch_idx = self
            .branch_names
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(name))?;
        self.branch_current(branch_idx)
    }

    fn is_ground_name(name: &str) -> bool {
        crate::naming::is_spice_ground_name(name)
    }
}

#[cfg(test)]
mod tests {
    use super::SimulationResult;

    #[test]
    fn indexed_dc_observable_lookup_is_case_insensitive() {
        let mut result = SimulationResult::new(0, 0);
        result.push_dc_observable("I(R1)".to_string(), 2.5);

        assert_eq!(result.try_dc_observable_named("i(r1)"), Some(2.5));
    }

    #[test]
    fn direct_dc_observable_append_retains_linear_compatibility() {
        let mut result = SimulationResult::new(0, 0);
        result.dc_observables.push(("I(R2)".to_string(), -1.25));

        assert_eq!(result.try_dc_observable_named("i(r2)"), Some(-1.25));
    }
}
