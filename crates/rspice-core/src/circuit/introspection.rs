//! Read-only queries over an assembled [`CircuitData`].
//!
//! Device and node counts, sorted node and branch name listings, matrix and
//! RHS allocation sized from the topology, and the per-device operating-point
//! summary ([`DeviceOpEntry`] / [`DeviceOpReport`]) that frontends render as
//! an `.OP` table. Nothing here mutates circuit state.

use super::*;

mod dc_branch_loops;
mod electronic_loads;
mod instance_parameters;
pub(crate) use instance_parameters::visit_instance_parameters;
mod intrinsic_voltages;
mod nports;
mod power;

pub use dc_branch_loops::DcBranchVoltageLoop;
pub(crate) use power::{RowStamp, StampedFamily};

/// What the devices' companions carried at a transient's last accepted
/// point, by family, in the order each family stores its devices.
#[derive(Clone, Copy)]
pub(crate) struct AcceptedDeviceCurrents<'a> {
    pub(crate) diode_displacement: &'a [Value],
    pub(crate) bjt_terminals: &'a [Option<[Value; 4]>],
    pub(crate) bjt_external_bc: Option<&'a [Value]>,
    pub(crate) jfet_displacement: Option<[&'a [Value]; 3]>,
    pub(crate) mosfet_displacement: Option<&'a [[Value; 5]]>,
}

/// One device's operating-point summary line.
#[derive(Debug, Clone)]
pub struct DeviceOpEntry {
    /// Instance name as written in the netlist (hierarchical after flatten).
    pub name: String,
    /// Device family label ("MOSFET", "BJT", "DIODE", ...).
    pub device_kind: &'static str,
    /// Operating region, when the device family defines one.
    pub region: Option<&'static str>,
    /// Named operating-point quantities in display order.
    pub params: Vec<(&'static str, Value)>,
    /// What a Verilog-A instance reports under its module's own names: every
    /// quantity of a runtime-compiled one, the described outputs of a
    /// generated one at a solved point. `None` for every other device.
    pub module: Option<ModuleOpReport>,
}

/// A runtime-compiled Verilog-A instance's operating point, named by its
/// module: the current entering each terminal, then each module variable the
/// source describes as an output, in declaration order.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleOpReport {
    /// The module's name.
    pub module: String,
    pub quantities: Vec<ModuleOpQuantity>,
}

/// One quantity a module reports, with the units and description its source
/// gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleOpQuantity {
    /// `i` and the port name for a terminal current (`iout`), the variable's
    /// own name for an output (`gm`). `@x1[name]` reads it.
    pub name: String,
    pub value: Value,
    /// Empty when the source gives none.
    pub units: String,
    /// Empty when the source gives none.
    pub description: String,
    /// The port a terminal current enters, as the module names it: `out` for
    /// the current `I(X1:out)` reads. `None` for a variable or a branch.
    pub port: Option<String>,
}

impl ModuleOpReport {
    /// The quantity `name` names, compared as a deck compares names.
    pub fn quantity(&self, name: &str) -> Option<&ModuleOpQuantity> {
        self.quantities
            .iter()
            .find(|quantity| quantity.name.eq_ignore_ascii_case(name))
    }
}

impl DeviceOpEntry {
    /// Build an entry from the canonical label vocabulary.
    ///
    /// Labels arrive typed rather than as free strings because frontends
    /// persist this report and restore it by interning: text outside
    /// [`OP_LABELS`] is text the reader cannot turn back into a label, so an
    /// emitter is given no way to write it. Reporting a new quantity therefore
    /// starts by naming it in the vocabulary, which is what keeps the reader in
    /// step.
    pub fn new(
        name: String,
        device_kind: OpLabel,
        region: Option<OpLabel>,
        params: Vec<(OpLabel, Value)>,
    ) -> Self {
        Self {
            name,
            device_kind: device_kind.as_str(),
            region: region.map(OpLabel::as_str),
            params: params
                .into_iter()
                .map(|(label, value)| (label.as_str(), value))
                .collect(),
            module: None,
        }
    }

    /// The entry of a runtime-compiled Verilog-A instance, which names its
    /// quantities itself.
    pub fn module(name: String, module: ModuleOpReport) -> Self {
        Self {
            name,
            device_kind: OpLabel::VERILOGA.as_str(),
            region: None,
            params: Vec::new(),
            module: Some(module),
        }
    }

    /// What a table lists the device as: a Verilog-A instance's module, any
    /// other device's family.
    pub fn family(&self) -> &str {
        self.module
            .as_ref()
            .map_or(self.device_kind, |module| module.module.as_str())
    }

    /// Every reported quantity in display order: the family's, each without
    /// units of its own, then a module's, each with the units its source
    /// gives it.
    pub fn quantities(&self) -> impl Iterator<Item = (&str, Value, Option<&str>)> + '_ {
        self.params
            .iter()
            .map(|(name, value)| (*name, *value, None))
            .chain(self.module.iter().flat_map(|module| {
                module.quantities.iter().map(|quantity| {
                    (
                        quantity.name.as_str(),
                        quantity.value,
                        Some(quantity.units.as_str()),
                    )
                })
            }))
    }

    /// True when every label this entry carries can be read back.
    ///
    /// The typed constructor already guarantees it; this re-checks the finished
    /// entry so a struct literal written inside the crate, or a generated
    /// catalog label with no catalog behind it, cannot slip past unnoticed.
    pub fn labels_resolve(&self) -> bool {
        resolve_op_label(self.device_kind).is_some()
            && self
                .region
                .is_none_or(|region| resolve_op_label(region).is_some())
            && self
                .params
                .iter()
                .all(|(name, _)| resolve_op_label(name).is_some())
    }
}

/// Per-device operating-point report for an entire solved circuit —
/// the data behind a Spectre-style OP info table.
#[derive(Debug, Clone, Default)]
pub struct DeviceOpReport {
    pub entries: Vec<DeviceOpEntry>,
}

impl DeviceOpReport {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// True when every label in the report can be read back by a frontend that
    /// persisted it. See [`DeviceOpEntry::labels_resolve`].
    pub fn labels_resolve(&self) -> bool {
        self.entries.iter().all(DeviceOpEntry::labels_resolve)
    }
}

impl CircuitData {
    fn accumulate_floating_component_current(
        component_by_node: &[Option<usize>],
        net_current: &mut [Value],
        current_scale: &mut [Value],
        node_pos: NodeId,
        node_neg: NodeId,
        current: Value,
    ) {
        let component_of = |node: NodeId| component_by_node.get(node).copied().flatten();
        let component_pos = component_of(node_pos);
        let component_neg = component_of(node_neg);
        if component_pos.is_some() && component_pos == component_neg {
            // A source wholly inside one conductive component establishes
            // differential behavior but contributes neither net current nor
            // tolerance scale to that component's common-mode KCL.
            return;
        }
        let mut add = |node: NodeId, signed_current: Value| {
            let Some(Some(component)) = component_by_node.get(node) else {
                return;
            };
            net_current[*component] += signed_current;
            current_scale[*component] += current.abs();
        };
        add(node_pos, current);
        add(node_neg, -current);
    }

    fn driven_floating_component_nodes(
        &self,
        net_current: &[Value],
        current_scale: &[Value],
        unresolved_current: &[bool],
        abstol: Value,
        reltol: Value,
    ) -> Vec<String> {
        self.dc_floating_component_nodes
            .iter()
            .enumerate()
            .filter(|(component, _)| {
                if unresolved_current[*component]
                    || !self
                        .dc_floating_component_is_certain
                        .get(*component)
                        .copied()
                        .unwrap_or(false)
                {
                    return false;
                }
                let net = net_current[*component];
                let scale = current_scale[*component];
                !net.is_finite() || net.abs() > abstol.max(0.0) + reltol.max(0.0) * scale.abs()
            })
            .flat_map(|(_, nodes)| nodes.iter().cloned())
            .collect()
    }

    /// Floating components with an unbalanced installed independent-source
    /// current and no controlled current crossing their boundary. Feedback or
    /// another prescribed current can balance the independent drive; those
    /// components require the installed-equation audit after solving instead.
    /// Uses loaded PWL/PAT snapshots and live `.DC` sweep values.
    pub(crate) fn independent_dc_drive_nodes(&self, abstol: Value, reltol: Value) -> Vec<String> {
        let component_count = self.dc_floating_component_nodes.len();
        if component_count == 0 || self.current_sources.is_empty() {
            return Vec::new();
        }
        let mut net_current = vec![0.0; component_count];
        let mut current_scale = vec![0.0; component_count];
        for index in 0..self.current_sources.len() {
            Self::accumulate_floating_component_current(
                &self.dc_floating_component_by_node,
                &mut net_current,
                &mut current_scale,
                self.current_sources.node_pos[index],
                self.current_sources.node_neg[index],
                self.current_sources.dc_values[index],
            );
        }
        // A compiled module can carry a current into its terminal's component
        // that no deck element shows, as a controlled source can.
        let mut unresolved_current = self.dc_floating_component_has_module_terminal.clone();
        unresolved_current.resize(component_count, false);
        let controlled_outputs = self
            .vccs
            .node_pos
            .iter()
            .copied()
            .zip(self.vccs.node_neg.iter().copied())
            .chain(
                self.cccs
                    .node_pos
                    .iter()
                    .copied()
                    .zip(self.cccs.node_neg.iter().copied()),
            )
            .chain(
                self.behavioral_sources
                    .current_sources
                    .iter()
                    .map(|source| (source.node_pos, source.node_neg)),
            );
        for (positive, negative) in controlled_outputs {
            let component_of = |node: NodeId| {
                self.dc_floating_component_by_node
                    .get(node)
                    .copied()
                    .flatten()
            };
            let positive = component_of(positive);
            let negative = component_of(negative);
            if positive == negative {
                // Internal source currents cancel in component common-mode KCL.
                continue;
            }
            for component in [positive, negative].into_iter().flatten() {
                unresolved_current[component] = true;
            }
        }
        self.driven_floating_component_nodes(
            &net_current,
            &current_scale,
            &unresolved_current,
            abstol,
            reltol,
        )
    }

    /// Nodes that no chain of DC-conducting elements ties to ground.
    ///
    /// This is a passive-conduction diagnostic: controlled-source feedback
    /// can still determine these voltages. The installed equations decide
    /// whether an accepted bias depends on numerical conditioning.
    pub fn no_dc_path_nodes(&self) -> &[String] {
        &self.no_dc_path_nodes
    }

    /// Floating-component identifier for one nodal matrix row.
    pub(crate) fn dc_floating_component_for_matrix_row(&self, row: usize) -> Option<usize> {
        let component = self
            .dc_floating_component_by_node
            .get(row.checked_add(1)?)
            .copied()
            .flatten()?;
        self.dc_floating_component_is_certain
            .get(component)
            .copied()
            .unwrap_or(false)
            .then_some(component)
    }

    /// Nodal matrix rows belonging to one statically identified floating
    /// component after final node remapping.
    pub(crate) fn dc_floating_component_matrix_rows(&self, component: usize) -> Vec<usize> {
        self.dc_floating_component_by_node
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(node, candidate)| (*candidate == Some(component)).then_some(node - 1))
            .collect()
    }

    /// No-DC-path nodes with an unbalanced independent current and no possible
    /// controlled-current contribution across their component boundary.
    ///
    /// Unlike an unforced capacitive island, these nodes cannot be assigned a
    /// finite operating point without making the result depend on the solver's
    /// conditioning shunt. The DC driver rejects them unless the deck supplies
    /// an explicit global shunt through `.OPTIONS RSHUNT`.
    pub fn fatal_no_dc_path_nodes(&self) -> &[String] {
        &self.fatal_no_dc_path_nodes
    }

    /// Conductance installed from `.OPTIONS RSHUNT` and `GSHUNT`, in siemens.
    ///
    /// This is part of the assembled physical circuit and is zero when the
    /// option is absent. It is kept separate from numerical GMIN so callers
    /// can explain effective topology and checkpoint identity precisely.
    pub fn global_shunt_conductance(&self) -> Value {
        self.global_shunt_conductance
    }

    pub(crate) fn set_global_shunts(&mut self, rshunt_conductance: Value, gshunt: Value) {
        // The rounded sum can lose RSHUNT entirely. Keep its value for
        // small-signal stamping and for its independent thermal source.
        self.small_signal_shunt_conductance = rshunt_conductance;
        self.global_shunt_conductance = rshunt_conductance + gshunt;
    }

    /// DC sensitivity differentiates the actual resistor laws at the bias.
    pub(crate) fn linearize_the_operating_point(&mut self) {
        self.linearize_for_dc_transfer();
        self.use_bias_resistances();
    }

    /// LTspice's `.TF` retains a resistor's `AC=` override even at zero
    /// frequency. Keep the DC shunts and integral values, and let a
    /// transistor's base resistance follow its bias.
    pub(crate) fn linearize_for_dc_transfer(&mut self) {
        self.small_signal_shunt_conductance = self.global_shunt_conductance;
        self.capacitors.holds_states_at_dc = true;
        for bjt in &mut self.bjts.devices {
            bjt.follow_base_resistance(true);
        }
    }

    /// Make the small-signal matrix the derivative of a transient step.
    pub(crate) fn linearize_as_the_transient_solves(&mut self) {
        self.small_signal_shunt_conductance = self.global_shunt_conductance;
        self.use_bias_resistances();
    }

    fn use_bias_resistances(&mut self) {
        let resistors = &mut self.resistors;
        (resistors.small_signal_conductances).clone_from(&resistors.conductances);
        resistors.unsupported_ac_short = None;
        let branches = &mut self.resistor_branches;
        (branches.small_signal_resistances).clone_from(&branches.resistances);
        for resistor in self.behavioral_resistors.values_mut() {
            resistor.ac_resistance = None;
        }
    }

    /// Whether this zero-based matrix row owns an authored global shunt.
    pub(crate) fn has_global_shunt_at(&self, index: usize) -> bool {
        self.dc_shunt_at(index) != 0.0
    }

    pub(crate) fn dc_shunt_at(&self, index: usize) -> Value {
        self.shunt_at(index, self.global_shunt_conductance)
    }

    /// Apply the selected DC or small-signal loading at a zero-based row.
    pub(crate) fn shunt_at(&self, index: usize, selected: Value) -> Value {
        if selected == 0.0 || !self.accepts_global_shunt_at(index) {
            return 0.0;
        }
        self.intrinsic_rshunt_at(index).unwrap_or(selected)
    }

    /// A model's internal lead takes only RSHUNT, even when it is zero.
    pub(crate) fn intrinsic_rshunt_at(&self, index: usize) -> Option<Value> {
        let device = self.intrinsic_shunts.as_deref()?;
        device.nodes.contains(&(index + 1)).then_some(device.rshunt)
    }

    /// A shunt with zero nominal conductance can still have a direction.
    pub(crate) fn accepts_global_shunt_at(&self, index: usize) -> bool {
        !self.is_non_electrical_state_matrix_index(index)
            && !self.terminal_probe_nodes.contains_key(&(index + 1))
            && self
                .private_series_nodes
                .binary_search(&(index + 1))
                .is_err()
    }

    /// Whether this zero-based matrix row takes the numerical nodal GMIN floor.
    ///
    /// A current meter's private node is not a node of the circuit the deck
    /// describes: it is the deck's node, carried through a zero-volt source to
    /// the terminal it meters. A floor there would leak current around the
    /// meter, which would then read the device's current plus that leak. The
    /// deck's node keeps its own floor, so the conditioned circuit is the
    /// unmetered one.
    ///
    /// A compact model's private node takes no floor either
    /// ([`Self::is_compact_model_private_node`]). The model owns that node's
    /// topology and its own GMIN, as an OSDI or native model load does, and
    /// ngspice ends its continuation with no diagonal GMIN at all
    /// (`CKTdiagGmin = CKTgshunt`, `cktop.c`). A floor there deforms the
    /// root: BSIM-SOI's floating body balances junction currents of about
    /// 1e-18 A, and the 1e-15 S floor held it at 1.2 mV instead of 35 mV,
    /// which took 31% off its drain current.
    #[inline]
    pub(crate) fn receives_nodal_gmin(&self, index: usize) -> bool {
        self.receives_homotopy_gmin(index) && !self.is_compact_model_private_node(index)
    }

    /// Whether this zero-based matrix row takes a homotopy GMIN stage above
    /// the final floor: every electrical node but a current meter's private
    /// one, a compact model's private nodes included, as ngspice's diagonal
    /// GMIN stepping shunts every node until its last stage.
    #[inline]
    pub(crate) fn receives_homotopy_gmin(&self, index: usize) -> bool {
        !self.is_non_electrical_state_matrix_index(index)
            && (self.terminal_probe_nodes.is_empty()
                || !self.terminal_probe_nodes.contains_key(&(index + 1)))
    }

    /// Whether this zero-based matrix row is a node a Verilog-A or generated
    /// compact model's instance owns ([`Self::compact_model_private_nodes`]).
    #[inline]
    pub(crate) fn is_compact_model_private_node(&self, index: usize) -> bool {
        !self.compact_model_private_nodes.is_empty()
            && self.compact_model_private_nodes.contains(&(index + 1))
    }

    /// Record how far one compact-model instance's stamps reach into its own
    /// nodes `private`: `dc_rows` are the nodes whose row one of its equations
    /// can write a Jacobian entry into at DC, `read` those whose voltage one of
    /// its stamp locations reads. Nodes outside `private` are ignored.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn record_compact_model_stamp_reach(
        &mut self,
        private: &[NodeId],
        dc_rows: impl IntoIterator<Item = NodeId>,
        read: impl IntoIterator<Item = NodeId>,
    ) {
        let owned = |node: &NodeId| *node > 0 && private.contains(node);
        self.compact_model_dc_driven_nodes
            .extend(dc_rows.into_iter().filter(owned));
        self.compact_model_read_nodes
            .extend(read.into_iter().filter(owned));
    }

    /// Whether `.OPTIONS RSHUNT` or `GSHUNT` supplies a DC path to ground.
    pub fn has_global_shunt(&self) -> bool {
        self.global_shunt_conductance > 0.0
    }

    /// Whether a matrix row inside the nodal prefix represents a private
    /// non-electrical DAE state rather than an electrical node voltage.
    ///
    /// Solver-wide electrical aids such as nodal GMIN and voltage clamps must
    /// not alter these rows. The state still lives in the nodal prefix so it
    /// can reuse the sparse topology and capacitor companion infrastructure.
    pub(crate) fn is_non_electrical_state_matrix_index(&self, index: usize) -> bool {
        self.non_electrical_state_nodes.contains(&(index + 1))
    }

    /// Explicit potential and flow limits, independently minimized over
    /// the declarations connected to a physical node, before solver options.
    pub fn node_nature_tolerances(
        &self,
        node: NodeId,
    ) -> rspice_veriloga_runtime::NatureTolerances {
        self.nature_tolerances
            .get(&node)
            .copied()
            .unwrap_or_default()
            .limits
    }

    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn record_node_tolerances(
        &mut self,
        entries: impl Iterator<Item = (NodeId, rspice_veriloga_runtime::NatureTolerances)>,
    ) {
        for (node, limits) in entries {
            if node != 0 {
                self.has_nature_flow_limits |= limits.flow.is_some();
                self.nature_tolerances
                    .entry(node)
                    .or_default()
                    .limits
                    .tighten(limits);
            }
        }
    }

    /// What each node identity holds when a Verilog-A instance owns it as a
    /// solver unknown, indexed by node ID with ground at 0.
    pub(crate) fn instance_unknown_kinds(&self) -> Vec<Option<crate::solver::InstanceUnknown>> {
        let mut kinds = vec![None; self.num_nodes() + 1];
        for (name, kind) in &self.veriloga_instance_unknowns {
            if let Some(&node) = self.node_map.get(name)
                && node > 0
                && let Some(slot) = kinds.get_mut(node)
            {
                *slot = Some(*kind);
            }
        }
        kinds
    }

    /// Record that `node`'s potential is in `units` rather than volts, under
    /// the node's name; ground and an unnamed node are left out.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    pub(crate) fn record_potential_units(&mut self, node: NodeId, units: &str) {
        let name = self
            .node_map
            .iter()
            .find(|&(_, &id)| id == node && node > 0)
            .map(|(name, _)| name.clone());
        if let Some(name) = name {
            self.veriloga_potential_units.push((name, units.to_owned()));
        }
    }

    /// The units of each node's potential where a Verilog-A discipline makes
    /// it something other than a voltage (`K` on a thermal net), indexed by
    /// node ID with ground at 0; `None` is volts.
    pub(crate) fn potential_units(&self) -> Vec<Option<String>> {
        let mut units = vec![None; self.num_nodes() + 1];
        for (name, unit) in &self.veriloga_potential_units {
            if let Some(&node) = self.node_map.get(name)
                && node > 0
                && let Some(slot) = units.get_mut(node)
            {
                *slot = Some(unit.clone());
            }
        }
        units
    }

    pub(crate) fn non_electrical_state_mask(&self) -> Vec<bool> {
        let mut mask = vec![false; self.num_nodes()];
        for node in &self.non_electrical_state_nodes {
            if *node > 0
                && let Some(slot) = mask.get_mut(*node - 1)
            {
                *slot = true;
            }
        }
        mask
    }

    /// Linearize every behavioral source at the DC operating point so the
    /// small-signal (AC/noise/sensitivity) assembly can read the cached
    /// partials immutably. One-shot per analysis for frequency-invariant
    /// expressions; frequency-dependent sources are selectively refreshed
    /// at each analysis point.
    pub(crate) fn prepare_behavioral_small_signal(
        &mut self,
        dc_solution: &[Value],
    ) -> Result<(), String> {
        self.linearize_behavioral_sources_at(dc_solution, self.small_signal_time, 0.)?;
        self.capacitors.prepare_solution_dependent_small_signal(
            dc_solution,
            self.small_signal_time,
            0.0,
        )
    }

    /// Refresh behavioral-source Jacobians for one AC frequency point.
    ///
    /// Most behavioral expressions are frequency-independent. Re-evaluating
    /// here is nevertheless required for Xyce `FREQ`/`HERTZ` parameter
    /// graphs and behavioralized passive values, whose small-signal
    /// conductance can change at every point.
    pub(crate) fn prepare_behavioral_small_signal_at_frequency(
        &mut self,
        dc_solution: &[Value],
        frequency: Value,
    ) -> Result<(), String> {
        for source in &mut self.behavioral_sources.voltage_sources {
            if source.is_frequency_dependent() {
                source
                    .linearize_at_state_time_and_frequency(
                        dc_solution,
                        self.small_signal_time,
                        frequency,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
        for source in &mut self.behavioral_sources.current_sources {
            if source.is_frequency_dependent() {
                source
                    .linearize_at_state_time_and_frequency(
                        dc_solution,
                        self.small_signal_time,
                        frequency,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
        for resistor in self.behavioral_resistors.values_mut() {
            if resistor.ac_resistance.is_some() && resistor.law().is_frequency_dependent() {
                resistor
                    .conductance_mut()?
                    .linearize_at_state_time_and_frequency(
                        dc_solution,
                        self.small_signal_time,
                        frequency,
                    )
                    .map_err(|error| error.to_string())?;
            }
        }
        self.prepare_integral_small_signals(self.small_signal_time)?;
        if frequency == 0.0
            && let Some(name) = self.source_integrating_small_signal()
        {
            return Err(format!(
                "the gain through the integral in behavioral source '{name}' is infinite at 0 Hz, \
                 so the circuit has no small-signal response there"
            ));
        }
        self.capacitors.prepare_solution_dependent_small_signal(
            dc_solution,
            self.small_signal_time,
            frequency,
        )
    }

    /// Let each source's integrals answer the small signal at the state it
    /// was last linearized at.
    fn prepare_integral_small_signals(&mut self, time: Value) -> Result<(), String> {
        for source in &mut self.behavioral_sources.voltage_sources {
            source
                .prepare_integral_small_signal(time)
                .map_err(|error| error.to_string())?;
        }
        for source in &mut self.behavioral_sources.current_sources {
            source
                .prepare_integral_small_signal(time)
                .map_err(|error| error.to_string())?;
        }
        for resistor in self.behavioral_resistors.values_mut() {
            if resistor.ac_resistance.is_some() {
                resistor
                    .conductance_mut()?
                    .prepare_integral_small_signal(time)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    /// The name of a source that answers a small signal through an integral.
    fn source_integrating_small_signal(&self) -> Option<&str> {
        let sources = &self.behavioral_sources;
        let voltages = sources
            .voltage_sources
            .iter()
            .filter(|source| source.integrates_small_signal())
            .map(|source| source.name.as_str());
        let currents = sources
            .current_sources
            .iter()
            .filter(|source| source.integrates_small_signal())
            .map(|source| source.name.as_str());
        voltages.chain(currents).next()
    }

    /// Linearize every behavioral source at an arbitrary state and active
    /// frequency. Distortion uses this for nearby bias states, where even a
    /// frequency-invariant expression must be refreshed because its inputs
    /// have changed.
    pub(crate) fn prepare_behavioral_small_signal_state_at_frequency(
        &mut self,
        state: &[Value],
        frequency: Value,
    ) -> Result<(), String> {
        self.linearize_behavioral_sources_at(state, self.small_signal_time, frequency)?;
        self.prepare_integral_small_signals(self.small_signal_time)?;
        self.capacitors.prepare_solution_dependent_small_signal(
            state,
            self.small_signal_time,
            frequency,
        )
    }

    /// Linearize every behavioral source and expression capacitor at an
    /// instant of a periodic orbit: its state there, the instant itself,
    /// which an expression of `time` reads where an AC analysis reads t = 0,
    /// and the active frequency. The solution-controlled capacitors' laws
    /// come back for the orbit's rates
    /// ([`super::storage::Capacitors::prepare_small_signal_at_instant`]).
    pub(crate) fn prepare_behavioral_small_signal_at_instant(
        &mut self,
        state: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<Vec<super::CapacitanceAtInstant>, String> {
        self.linearize_behavioral_sources_at(state, time, frequency)?;
        self.capacitors
            .prepare_small_signal_at_instant(state, time, frequency)
    }

    fn linearize_behavioral_sources_at(
        &mut self,
        state: &[Value],
        time: Value,
        frequency: Value,
    ) -> Result<(), String> {
        for source in &mut self.behavioral_sources.voltage_sources {
            source
                .linearize_at_state_time_and_frequency(state, time, frequency)
                .map_err(|error| error.to_string())?;
        }
        for source in &mut self.behavioral_sources.current_sources {
            source
                .linearize_at_state_time_and_frequency(state, time, frequency)
                .map_err(|error| error.to_string())?;
        }
        for resistor in self.behavioral_resistors.values_mut() {
            if resistor.ac_resistance.is_some() {
                resistor
                    .conductance_mut()?
                    .linearize_at_state_time_and_frequency(state, time, frequency)
                    .map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }

    /// Build the per-device operating-point report from the device state
    /// cached by the last accepted Newton solution. Call after a DC
    /// operating point (or any analysis that leaves devices at a solution).
    pub fn device_op_report(&self) -> DeviceOpReport {
        self.device_op_report_at(None, &|_| true)
    }

    /// [`Self::device_op_report`] of the devices `wants` names, with those
    /// whose last load may have stopped short of `solution` reported there.
    pub(super) fn device_op_report_at(
        &self,
        solution: Option<&[Value]>,
        wants: &dyn Fn(&str) -> bool,
    ) -> DeviceOpReport {
        let mut entries = Vec::new();

        for mosfet in &self.mosfets.devices {
            if !wants(&mosfet.name) {
                continue;
            }
            let op = mosfet.op_values();
            let [id, ig, is, ib] = mosfet.reported_currents(op.id);
            entries.push(DeviceOpEntry::new(
                mosfet.name.clone(),
                mosfet.device_kind(),
                Some(op.region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::IG, ig),
                    (OpLabel::IS, is),
                    (OpLabel::IB, ib),
                    (OpLabel::VGS, op.vgs),
                    (OpLabel::VDS, op.vds),
                    (OpLabel::VBS, op.vbs),
                    (OpLabel::VTH, op.vth),
                    (OpLabel::VDSAT, op.vdsat),
                    (OpLabel::GM, op.gm),
                    (OpLabel::GDS, op.gds),
                    (OpLabel::GMB, op.gmb),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(
                            mosfet.vt / crate::constants::thermal_voltage(1.0),
                        ),
                    ),
                ],
            ));
        }

        for dev in &self.bsim3v3.devices {
            if !wants(&dev.name) {
                continue;
            }
            let (id, vgs, vds, vbs, vth, vdsat, gm, gds, gmbs, region) = dev.op_values();
            entries.push(DeviceOpEntry::new(
                dev.name.clone(),
                OpLabel::BSIM3,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::VBS, vbs),
                    (OpLabel::VTH, vth),
                    (OpLabel::VDSAT, vdsat),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::GMB, gmbs),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(dev.core.model_temp.temp),
                    ),
                ],
            ));
        }

        for dev in &self.bsim4v8.devices {
            if !wants(&dev.name) {
                continue;
            }
            let (id, vgs, vds, vbs, vth, vdsat, output_vdsat, gm, gds, gmbs, region) =
                solution.map_or_else(|| dev.op_values(), |solution| dev.op_values_at(solution));
            entries.push(DeviceOpEntry::new(
                dev.name.clone(),
                OpLabel::BSIM4,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::VBS, vbs),
                    (OpLabel::VTH, vth),
                    (OpLabel::VDSAT, vdsat),
                    (OpLabel::OUTPUT_VDSAT, output_vdsat),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::GMB, gmbs),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(dev.core.model_temp.temp),
                    ),
                ],
            ));
        }

        for dev in &self.b3soi_fd.devices {
            if !wants(&dev.name) {
                continue;
            }
            let (id, vgs, vds, vbs, vth, vdsat, gm, gds, gmbs, region) = dev.op_values();
            entries.push(DeviceOpEntry::new(
                dev.name.clone(),
                OpLabel::B3SOIFD,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::IS, -id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::VBS, vbs),
                    (OpLabel::VTH, vth),
                    (OpLabel::VDSAT, vdsat),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::GMB, gmbs),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(dev.operating_temperature_kelvin()),
                    ),
                ],
            ));
        }

        for dev in &self.b3soi.devices {
            if !wants(&dev.name) {
                continue;
            }
            let (id, vgs, vds, vbs, vth, vdsat, gm, gds, gmbs, region) = dev.op_values();
            entries.push(DeviceOpEntry::new(
                dev.name.clone(),
                OpLabel::B3SOIDD,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::IS, -id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::VBS, vbs),
                    (OpLabel::VTH, vth),
                    (OpLabel::VDSAT, vdsat),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::GMB, gmbs),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(dev.operating_temperature_kelvin()),
                    ),
                ],
            ));
        }

        for dev in &self.b3soi_pd.devices {
            if !wants(&dev.name) {
                continue;
            }
            let (id, vgs, vds, vbs, vth, vdsat, gm, gds, gmbs, region) = dev.op_values();
            entries.push(DeviceOpEntry::new(
                dev.name.clone(),
                OpLabel::B3SOIPD,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::IS, -id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::VBS, vbs),
                    (OpLabel::VTH, vth),
                    (OpLabel::VDSAT, vdsat),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::GMB, gmbs),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(dev.operating_temperature_kelvin()),
                    ),
                ],
            ));
        }

        for vdmos in &self.vdmoses.devices {
            if !wants(&vdmos.name) {
                continue;
            }
            let (id, vgs, vds, diode_id, power, region) = vdmos.op_values();
            entries.push(DeviceOpEntry::new(
                vdmos.name.clone(),
                OpLabel::VDMOS,
                Some(region),
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::IDIODE, diode_id),
                    (OpLabel::POWER, power),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(vdmos.d1_temperature_kelvin),
                    ),
                ],
            ));
        }

        for bjt in &self.bjts.devices {
            if !wants(&bjt.name) {
                continue;
            }
            let (vbe, vbc, ic, ib, gm) = bjt.op_values();
            let (gpi, gmu, _, go) = bjt.op_conductances();
            let [_, _, ie, is] = bjt.operating_point_terminal_currents();
            // Multiplicity scales both currents; it must not erase a finite
            // current gain. Retain the zero-current convention only at zero IB.
            let beta = if ib != 0.0 { ic / ib } else { 0.0 };
            let mut params = vec![
                (OpLabel::IC, ic),
                (OpLabel::IB, ib),
                (OpLabel::IE, ie),
                (OpLabel::IS, is),
                (OpLabel::VBE, vbe),
                (OpLabel::VCE, vbe - vbc),
                (OpLabel::BETA, beta),
                (OpLabel::GM, gm),
                (OpLabel::GPI, gpi),
                (OpLabel::GMU, gmu),
                (OpLabel::GO, go),
                (
                    OpLabel::TEMP,
                    crate::constants::kelvin_to_celsius(bjt.operating_temperature_kelvin()),
                ),
            ];
            if let Some((qbe, qbc, cpi, cmu)) = bjt.op_charges() {
                params.extend([
                    (OpLabel::QBE, qbe),
                    (OpLabel::QBC, qbc),
                    (OpLabel::CPI, cpi),
                    (OpLabel::CMU, cmu),
                ]);
            }
            entries.push(DeviceOpEntry::new(
                bjt.name.clone(),
                OpLabel::BJT,
                None,
                params,
            ));
        }

        // A diode whose RSW splits its sidewall onto a node of its own is
        // still one device: ID is the whole anode current and the sidewall
        // junction's own values ride along as its *SW fields.
        let sidewalls = self.diodes.split_sidewall_indices();
        for (diode, sidewall) in self.diodes.devices.iter().zip(&sidewalls) {
            if diode.split_sidewall_owner().is_some() || !wants(&diode.name) {
                continue;
            }
            let (vd, id, gd, cd) = diode.op_values();
            let sidewall_charge = sidewall.map(|index| self.diodes.devices[index].op_charge());
            let sidewall = sidewall.map(|index| self.diodes.devices[index].op_values());
            let mut params = vec![
                (OpLabel::VD, vd),
                (
                    OpLabel::ID,
                    id + sidewall.map_or(0.0, |(_, idsw, _, _)| idsw),
                ),
                (OpLabel::GD, gd),
                (OpLabel::CD, cd),
                (
                    OpLabel::QD,
                    diode.op_charge() + sidewall_charge.unwrap_or(0.0),
                ),
                (
                    OpLabel::TEMP,
                    crate::constants::kelvin_to_celsius(diode.operating_temperature_kelvin()),
                ),
            ];
            if let Some((vdsw, idsw, gdsw, cdsw)) = sidewall {
                params.extend([
                    (OpLabel::VDSW, vdsw),
                    (OpLabel::IDSW, idsw),
                    (OpLabel::GDSW, gdsw),
                    (OpLabel::CDSW, cdsw),
                ]);
            }
            entries.push(DeviceOpEntry::new(
                diode.name.clone(),
                OpLabel::DIODE,
                None,
                params,
            ));
        }

        // Xyce LEVEL=2 self-consistent thermal resistors expose their
        // material resistance and temperature through the ordinary device-op
        // channel.  Ordinary scalar resistors remain derived branch values;
        // only devices with an actual thermal state are reported here.
        for (index, name) in self.resistors.names.iter().enumerate() {
            let Some(state) = self.resistors.thermal.get(index).and_then(Option::as_ref) else {
                continue;
            };
            if !wants(name) {
                continue;
            }
            entries.push(DeviceOpEntry::new(
                name.clone(),
                OpLabel::RESISTOR,
                None,
                vec![
                    (OpLabel::R, state.output_resistance),
                    (OpLabel::TEMP, state.temperature_celsius),
                ],
            ));
        }

        for jfet in &self.jfets {
            if !wants(&jfet.name) {
                continue;
            }
            let (vgs, vds, _, gm, gds, _, _) = jfet.op_values();
            let [id, ig, is, igs, igd] = jfet.reported_currents([0.0; 3]);
            let device_kind = match jfet.params.channel_model {
                crate::device::JfetChannelModel::ShichmanHodges
                | crate::device::JfetChannelModel::XyceSydney => OpLabel::JFET,
                crate::device::JfetChannelModel::ParkerSkellern => OpLabel::JFET2,
                crate::device::JfetChannelModel::XyceModifiedShockley => OpLabel::JFET2_XYCE,
                crate::device::JfetChannelModel::LegacyMesfet => OpLabel::MESFET,
                crate::device::JfetChannelModel::Hfet1 if jfet.params.hfet_level == 6 => {
                    OpLabel::HFET2
                }
                crate::device::JfetChannelModel::Hfet1 => OpLabel::HFET1,
            };
            entries.push(DeviceOpEntry::new(
                jfet.name.clone(),
                device_kind,
                None,
                vec![
                    (OpLabel::ID, id),
                    (OpLabel::IG, ig),
                    (OpLabel::IS, is),
                    (OpLabel::VGS, vgs),
                    (OpLabel::VDS, vds),
                    (OpLabel::GM, gm),
                    (OpLabel::GDS, gds),
                    (OpLabel::IGS, igs),
                    (OpLabel::IGD, igd),
                    (
                        OpLabel::TEMP,
                        crate::constants::kelvin_to_celsius(jfet.resolved_instance_temperature()),
                    ),
                ],
            ));
        }

        // A solution-dependent capacitor exposes its effective instantaneous
        // C value through the same operating-point trace channel used by
        // compact-model parameters. The transient engine refreshes this value
        // on every accepted point before collecting the report.
        for (index, name) in self.capacitors.names.iter().enumerate() {
            if !wants(name) {
                continue;
            }
            if self.capacitors.is_internal(index)
                || self
                    .capacitors
                    .value_expressions
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_none()
            {
                continue;
            }
            entries.push(DeviceOpEntry::new(
                name.clone(),
                OpLabel::CAPACITOR,
                None,
                vec![(
                    OpLabel::C,
                    self.capacitors
                        .effective_capacitances
                        .get(index)
                        .copied()
                        .unwrap_or(Value::NAN),
                )],
            ));
        }

        // Xyce reports H/B in Oersted/Gauss unless BHSIUNITS selects SI.
        // Keep the model's order of operations. It converts H *before*
        // forming Gauss-valued B, a material distinction at high fields.
        const XYCE_H_CGS_FACTOR: Value = 0.012566370614359;
        const XYCE_B_CGS_FACTOR: Value = 10000.0;
        const XYCE_MU_0: Value = 4.0e-7 * std::f64::consts::PI;
        let mut record_core =
            |name: &str, device: &crate::device::passive::JilesAthertonInductor, si: bool| {
                if !wants(name) {
                    return;
                }
                let h_si = device.magnetic_field();
                let h = if si { h_si } else { XYCE_H_CGS_FACTOR * h_si };
                let m = device.xyce_core_reported_magnetization();
                let b = if si {
                    device.flux_density()
                } else {
                    XYCE_B_CGS_FACTOR * (XYCE_MU_0 * (h + m))
                };
                // LEVEL=1 exposes the hidden solver coordinates, with no M
                // vector if INCLUDEMEQU/CLIM removed its equation. LEVEL=2
                // exposes its accepted store instead, with M in A/m.
                let mut values = Vec::with_capacity(4);
                if device.is_xyce_core_level2() {
                    values.push((OpLabel::M, m));
                } else if device.has_xyce_core_m_equation() {
                    values.push((OpLabel::M, m / device.xyce_core_m_var_scaling()));
                }
                values.extend([
                    (OpLabel::H, h),
                    (OpLabel::B, b),
                    (OpLabel::R, device.xyce_core_reported_rate()),
                ]);
                entries.push(DeviceOpEntry::new(
                    name.to_string(),
                    OpLabel::NONLINEAR_CORE,
                    None,
                    values,
                ));
            };
        for binding in &self.jiles_atherton_inductors {
            if let Some(name) = binding.core_output_name.as_deref() {
                record_core(name, &binding.device, binding.core_bh_si_units);
            }
        }
        for group in &self.xyce_core_groups {
            record_core(
                &group.core_output_name,
                &group.device,
                group.core_bh_si_units,
            );
        }

        // Generated compact models expose every external lead current from
        // the exact Verilog-A flow contributions captured during stamping.
        // Canonical parameter names come from module-port metadata, never the
        // instance designator or a presumed D/G/S/B position. A compatible
        // SPICE card route may add a small set of explicit conventional
        // aliases (for example diode ID -> current entering terminal `a`).
        //
        // These labels are the one family the fixed vocabulary cannot name,
        // because the catalog compiled into the build decides them. They are
        // resolved back out of that same catalog on read.
        #[cfg(feature = "veriloga-builtins-base")]
        for device in self.generated_veriloga_devices.iter() {
            if !wants(&device.instance_name) {
                continue;
            }
            let currents = device.terminal_currents();
            let terminals = device.external_terminals();
            debug_assert_eq!(terminals.len(), currents.len());
            let mut params = terminals
                .iter()
                .zip(currents.iter().copied())
                .map(|(terminal, current)| {
                    (OpLabel::generated(terminal.current_parameter), current)
                })
                .collect::<Vec<_>>();
            for alias in device.terminal_current_aliases() {
                if params
                    .iter()
                    .any(|(parameter, _)| parameter.as_str().eq_ignore_ascii_case(alias.parameter))
                {
                    continue;
                }
                if let Some((index, _)) = terminals
                    .iter()
                    .enumerate()
                    .find(|(_, terminal)| terminal.name.eq_ignore_ascii_case(alias.terminal))
                    && let Some(current) = currents.get(index).copied()
                {
                    params.push((OpLabel::generated(alias.parameter), current));
                }
            }
            entries.push(DeviceOpEntry::new(
                device.instance_name.clone(),
                OpLabel::generated(device.model_name),
                None,
                params,
            ));
        }

        // The code models that report a bias, the multi-bit converters.
        entries.extend(self.xspice_instances.iter().filter_map(|instance| {
            if !wants(&instance.name) {
                return None;
            }
            let (kind, params) = instance.op_report()?;
            Some(DeviceOpEntry::new(
                instance.name.clone(),
                kind,
                None,
                params,
            ))
        }));

        let report = DeviceOpReport { entries };
        debug_assert!(
            report.labels_resolve(),
            "an operating-point report carries a label no reader can restore; \
             name it in the label vocabulary"
        );
        report
    }

    /// Report the authored JFET leads from the solved series resistors when
    /// present, and the four MOSFET leads from one device evaluation at the
    /// solution. The public cache-only report remains usable without a solution.
    ///
    /// A runtime Verilog-A instance is evaluated once more for its entry,
    /// which `reads_module` can say nobody reads.
    pub(crate) fn device_op_report_for_solution(
        &mut self,
        solution: &[Value],
        drops: &DcVoltageDrops,
        #[cfg_attr(not(feature = "veriloga"), allow(unused_variables))]
        reads_module: &dyn Fn(&str) -> bool,
    ) -> Result<DeviceOpReport, String> {
        #[cfg_attr(not(feature = "veriloga"), allow(unused_mut))]
        let mut report = self.native_op_report_for_solution(solution, drops, &|_| true)?;
        #[cfg(feature = "veriloga")]
        self.add_runtime_veriloga_operating_points(&mut report, solution, reads_module)?;
        Ok(report)
    }

    /// [`Self::device_op_report_for_solution`] of the devices `wants` names,
    /// without the runtime Verilog-A instances.
    pub(super) fn native_op_report_for_solution(
        &mut self,
        solution: &[Value],
        drops: &DcVoltageDrops,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<DeviceOpReport, String> {
        let mut report = self.device_op_report_at(None, wants);
        self.add_electronic_load_entries(&mut report, solution, wants)?;
        self.add_nport_entries(&mut report, solution, wants)?;
        self.with_dc_terminal_drives(solution, |held| {
            held.replace_jfet_report_currents(&mut report, solution, None, wants)?;
            held.replace_mosfet_report_currents(&mut report, solution, None, wants)?;
            held.apply_veriloga_terminal_meters(&mut report, solution)?;
            held.add_conductive_power_observations(&mut report, solution, true, wants)?;
            held.add_intrinsic_voltage_observations(&mut report, solution, Some(drops), wants)
        })?;
        #[cfg(feature = "veriloga-builtins-base")]
        self.add_generated_veriloga_outputs(&mut report, solution, wants);
        Ok(report)
    }

    /// Add to `report` the names that only a solved point fills: the power,
    /// the intrinsic voltages and a module's outputs. The values are not the
    /// devices'.
    #[cfg(feature = "veriloga")]
    pub(super) fn name_unsolved_quantities(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        wants: &dyn Fn(&str) -> bool,
    ) {
        let loads = self.add_electronic_load_entries(report, solution, wants);
        let nports = self.add_nport_entries(report, solution, wants);
        let power = self.add_conductive_power_observations(report, solution, false, wants);
        if loads.and(nports).and(power).is_err() {
            for entry in &mut report.entries {
                entry.params.push((OpLabel::POWER.as_str(), 0.0));
            }
        }
        let mut places: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, entry) in report.entries.iter().enumerate() {
            places.entry(entry.name.clone()).or_default().push(index);
        }
        self.visit_intrinsic_voltage_nodes(|name, label, _, _| {
            for &index in places.get(name).into_iter().flatten() {
                report.entries[index].params.push((label.as_str(), 0.0));
            }
        });
        #[cfg(feature = "veriloga-builtins-base")]
        self.add_generated_veriloga_outputs(report, solution, wants);
    }

    /// Give each generated Verilog-A instance the operating-point outputs its
    /// module describes at `solution`, under the module's names and units
    /// beside the terminal currents its entry already carries. Like those
    /// currents, they come from the instance's last load: at a solved point,
    /// the evaluation the solver converged from.
    ///
    /// An output that shares a terminal current's label is the module's and
    /// keeps the name, as on a runtime-compiled instance.
    #[cfg(feature = "veriloga-builtins-base")]
    fn add_generated_veriloga_outputs(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        wants: &dyn Fn(&str) -> bool,
    ) {
        for device in self.generated_veriloga_devices.iter() {
            let outputs = device.output_descriptors();
            if outputs.is_empty() || !wants(&device.instance_name) {
                continue;
            }
            let values = device.operating_point_outputs(solution, self.num_nodes);
            let Some(entry) = report.entries.iter_mut().find(|entry| {
                entry.module.is_none()
                    && entry.device_kind == device.model_name
                    && entry.name == device.instance_name
            }) else {
                continue;
            };
            entry.params.retain(|(label, _)| {
                !outputs
                    .iter()
                    .any(|output| output.name.eq_ignore_ascii_case(label))
            });
            entry.module = Some(ModuleOpReport {
                module: device.model_name.to_owned(),
                quantities: outputs
                    .iter()
                    .zip(values)
                    .map(|(output, value)| ModuleOpQuantity {
                        name: output.name.to_owned(),
                        value,
                        units: output.units.to_owned(),
                        description: output.description.to_owned(),
                        port: None,
                    })
                    .collect(),
            });
        }
    }

    fn replace_mosfet_report_currents(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        displacement: Option<&[[Value; 5]]>,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        if displacement.is_some_and(|currents| currents.len() != self.mosfets.len()) {
            return Err("accepted MOSFET displacement current count mismatch".to_string());
        }
        // Classic MOS devices are the leading entries in the canonical report.
        // All four leads come from one evaluation of the device at `solution`
        // under its current junction GMIN, so they satisfy KCL exactly at every
        // reported point. A builder-externalized RD/RS carries the same current
        // as the internal pin it feeds wherever the solution satisfies that
        // device law; where it does not — a transient continued from a
        // periodic orbit solved without the conditioning GMIN — reading
        // ID/IS off the resistor and IG/IB off the device would mix two laws.
        for ((index, mosfet), entry) in self
            .mosfets
            .devices
            .iter()
            .enumerate()
            .filter(|(_, mosfet)| wants(&mosfet.name))
            .zip(&mut report.entries)
        {
            let currents = mosfet.reported_currents_at(
                solution,
                displacement.map_or([0.0; 5], |currents| currents[index]),
            )?;
            for (parameter, value) in &mut entry.params {
                if let Some(index) = ["id", "ig", "is", "ib"]
                    .iter()
                    .position(|label| parameter == label)
                {
                    *value = currents[index];
                }
            }
        }
        Ok(())
    }

    fn replace_jfet_report_currents(
        &self,
        report: &mut DeviceOpReport,
        solution: &[Value],
        displacement: Option<[&[Value]; 3]>,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        if displacement.is_some_and(|columns| {
            columns
                .iter()
                .any(|column| column.len() != self.jfets.len())
        }) {
            return Err("accepted JFET displacement current count mismatch".to_string());
        }
        // The canonical report emits JFET-family entries in storage order.
        let entries = report.entries.iter_mut().filter(|entry| {
            matches!(
                entry.device_kind,
                "JFET" | "JFET2" | "JFET2_XYCE" | "MESFET" | "HFET1" | "HFET2"
            )
        });
        let jfets = self.jfets.iter().enumerate();
        let jfets = jfets.filter(|(_, jfet)| wants(&jfet.name));
        for ((index, jfet), entry) in jfets.zip(entries) {
            let displacement =
                displacement.map_or([0.0; 3], |columns| columns.map(|column| column[index]));
            let currents = jfet.authored_reported_currents(solution, displacement)?;
            for (parameter, value) in &mut entry.params {
                if let Some(index) = ["id", "ig", "is", "igs", "igd"]
                    .iter()
                    .position(|label| parameter == label)
                {
                    *value = currents[index];
                }
            }
        }
        Ok(())
    }

    /// Build an accepted transient report, replacing native diode, MOSFET, JFET and legacy
    /// BJT lead currents with the exact totals from their committed
    /// companions. Ordinary `.OP` and every other parameter retain the static
    /// report; these overrides exist only for this transient sample and cannot
    /// leak into a later analysis. A generated Verilog-A instance lists its
    /// module's outputs at the sample, as at an operating point. Only the
    /// devices `wants` names are reported.
    pub(crate) fn transient_device_op_report(
        &self,
        solution: &[Value],
        accepted: &AcceptedDeviceCurrents<'_>,
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<DeviceOpReport, String> {
        let &AcceptedDeviceCurrents {
            diode_displacement: accepted_diode_displacement_currents,
            bjt_terminals: accepted_bjt_terminal_currents,
            bjt_external_bc: accepted_bjt_external_bc_currents,
            jfet_displacement: accepted_jfet_displacement_currents,
            mosfet_displacement: accepted_mosfet_displacement_currents,
        } = accepted;
        if accepted_diode_displacement_currents.len() != self.diodes.devices.len() {
            return Err(format!(
                "accepted diode current count mismatch: history has {}, circuit has {}",
                accepted_diode_displacement_currents.len(),
                self.diodes.devices.len()
            ));
        }
        let mut report = self.device_op_report_at(Some(solution), wants);
        self.add_electronic_load_entries(&mut report, solution, wants)?;
        self.add_nport_entries(&mut report, solution, wants)?;
        self.add_conductive_power_observations(&mut report, solution, false, wants)?;
        self.add_intrinsic_voltage_observations(&mut report, solution, None, wants)?;
        #[cfg(feature = "veriloga-builtins-base")]
        self.add_generated_veriloga_outputs(&mut report, solution, wants);
        self.replace_mosfet_report_currents(
            &mut report,
            solution,
            accepted_mosfet_displacement_currents,
            wants,
        )?;
        self.replace_jfet_report_currents(
            &mut report,
            solution,
            accepted_jfet_displacement_currents,
            wants,
        )?;
        let node_voltage = |node: NodeId| {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(0.0)
            }
        };
        let junction_current = |index: usize| {
            let diode = &self.diodes.devices[index];
            let voltage = node_voltage(diode.node_anode) - node_voltage(diode.node_cathode);
            diode.stamped_conduction_current(voltage) + accepted_diode_displacement_currents[index]
        };
        let sidewalls = self.diodes.split_sidewall_indices();
        for (index, diode) in self.diodes.devices.iter().enumerate() {
            if diode.split_sidewall_owner().is_some() || !wants(&diode.name) {
                continue;
            }
            let sidewall_current = sidewalls[index].map(junction_current);
            let total_current = junction_current(index) + sidewall_current.unwrap_or(0.0);
            let entry = report
                .entries
                .iter_mut()
                .find(|entry| {
                    entry
                        .device_kind
                        .eq_ignore_ascii_case(OpLabel::DIODE.as_str())
                        && entry.name.eq_ignore_ascii_case(&diode.name)
                })
                .ok_or_else(|| {
                    format!(
                        "native diode '{}' is missing from its transient operating-point report",
                        diode.name
                    )
                })?;
            let id = entry
                .params
                .iter_mut()
                .find(|(parameter, _)| parameter.eq_ignore_ascii_case(OpLabel::ID.as_str()))
                .ok_or_else(|| {
                    format!(
                        "native diode '{}' transient report is missing ID",
                        diode.name
                    )
                })?;
            id.1 = total_current;
            if let Some(sidewall_current) = sidewall_current
                && let Some(idsw) = entry
                    .params
                    .iter_mut()
                    .find(|(parameter, _)| parameter.eq_ignore_ascii_case(OpLabel::IDSW.as_str()))
            {
                idsw.1 = sidewall_current;
            }
        }
        if accepted_bjt_external_bc_currents
            .is_some_and(|currents| currents.len() != self.bjts.devices.len())
        {
            return Err("accepted BJT charge current count mismatch".into());
        }
        for (index, (bjt, intrinsic)) in self
            .bjts
            .devices
            .iter()
            .zip(accepted_bjt_terminal_currents.iter())
            .enumerate()
        {
            let Some(intrinsic) = intrinsic.as_ref().filter(|_| wants(&bjt.name)) else {
                continue;
            };
            let external_bc_current =
                accepted_bjt_external_bc_currents.map_or(0.0, |currents| currents[index]);
            let authored =
                bjt.authored_transient_lead_currents(solution, *intrinsic, external_bc_current)?;
            let Some(entry) = report.entries.iter_mut().find(|entry| {
                entry
                    .device_kind
                    .eq_ignore_ascii_case(OpLabel::BJT.as_str())
                    && entry.name.eq_ignore_ascii_case(&bjt.name)
            }) else {
                continue;
            };
            for (parameter, value) in &mut entry.params {
                if parameter.eq_ignore_ascii_case(OpLabel::IC.as_str()) {
                    *value = authored[0];
                } else if parameter.eq_ignore_ascii_case(OpLabel::IB.as_str()) {
                    *value = authored[1];
                } else if parameter.eq_ignore_ascii_case(OpLabel::IE.as_str()) {
                    *value = authored[2];
                } else if parameter.eq_ignore_ascii_case(OpLabel::IS.as_str()) {
                    *value = authored[3];
                }
            }
        }
        Ok(report)
    }

    /// Initial transient samples have zero companion current. Still route the
    /// cached static C/B/E/S values through builder-externalized RC/RB/RE so
    /// t=0 and checkpoint re-anchor samples observe the authored pins.
    pub(crate) fn initial_transient_device_op_report(
        &self,
        solution: &[Value],
        wants: &dyn Fn(&str) -> bool,
    ) -> Result<DeviceOpReport, String> {
        let currents = self
            .bjts
            .devices
            .iter()
            .map(|bjt| {
                bjt.uses_legacy_gummel_poon()
                    .then(|| bjt.operating_point_terminal_currents())
            })
            .collect::<Vec<_>>();
        let diode_displacement_currents = vec![0.0; self.diodes.devices.len()];
        self.transient_device_op_report(
            solution,
            &AcceptedDeviceCurrents {
                diode_displacement: &diode_displacement_currents,
                bjt_terminals: &currents,
                bjt_external_bc: None,
                jfet_displacement: None,
                mosfet_displacement: None,
            },
            wants,
        )
    }

    /// Read-only access to linear resistor storage (names, nodes, conductances).
    pub fn resistor_storage(&self) -> &Resistors {
        &self.resistors
    }

    /// Read-only access to independent voltage-source storage, for the
    /// parser's checks against the built circuit.
    #[doc(hidden)]
    pub fn voltage_source_storage(&self) -> &VoltageSources {
        &self.voltage_sources
    }

    /// Read-only access to independent current-source storage, for the
    /// parser's checks against the built circuit.
    #[doc(hidden)]
    pub fn current_source_storage(&self) -> &CurrentSources {
        &self.current_sources
    }

    /// The native BSIM4 v4.8 instances in build order, for the device
    /// models' checks against the built circuit.
    #[doc(hidden)]
    pub fn bsim4v8_devices(&self) -> &[crate::device::Bsim4v8Device] {
        &self.bsim4v8.devices
    }

    /// The native B3SOIDD instances in build order, for the device models'
    /// checks against the built circuit.
    #[doc(hidden)]
    pub fn b3soi_dd_devices(&self) -> &[crate::device::B3SoiDd] {
        &self.b3soi.devices
    }

    /// The native B3SOIFD instances in build order, for the device models'
    /// checks against the built circuit.
    #[doc(hidden)]
    pub fn b3soi_fd_devices(&self) -> &[crate::device::B3SoiFd] {
        &self.b3soi_fd.devices
    }

    /// The native B3SOIPD instances in build order, for the device models'
    /// checks against the built circuit.
    #[doc(hidden)]
    pub fn b3soi_pd_devices(&self) -> &[crate::device::B3SoiPd] {
        &self.b3soi_pd.devices
    }

    /// Native diode terminal nodes by instance name, if present.
    pub fn diode_terminal_nodes(&self, name: &str) -> Option<(NodeId, NodeId)> {
        self.diodes
            .devices
            .iter()
            .find(|diode| diode.name.eq_ignore_ascii_case(name))
            .map(|diode| (diode.node_anode, diode.node_cathode))
    }

    /// Read-only access to capacitor storage (names, nodes, capacitances, ICs,
    /// and authored/internal provenance).
    ///
    /// Internal capacitors are canonical integration companions and remain
    /// visible here for diagnostics. Use [`Capacitors::is_internal`] or
    /// [`Capacitors::authored_len`] when presenting authored-device views.
    pub fn capacitor_storage(&self) -> &Capacitors {
        &self.capacitors
    }

    /// Read-only access to inductor storage (names, nodes, inductances, ICs).
    pub fn inductor_storage(&self) -> &Inductors {
        &self.inductors
    }

    /// Read-only access to native diode storage.
    ///
    /// [`Self::diode_terminal_nodes`] answers the common topology question;
    /// this exposes the resolved instances themselves, for callers that need
    /// to see which model parameters a deck actually built into.
    pub fn diode_storage(&self) -> &Diodes {
        &self.diodes
    }

    /// Read-only access to resolved generic-switch instances.
    pub fn generic_switch_storage(&self) -> &[crate::device::GenericSwitch] {
        &self.generic_switches
    }

    /// Every compiled expression the circuit evaluates against node
    /// voltages: behavioral sources (behavioral R and L and the E and G
    /// VALUE, TABLE, POLY, LAPLACE and FREQ forms among them), expression-
    /// controlled switches, capacitor values that read the solution, and the
    /// expressions code models hold, such as an OTA's noise densities. A node
    /// any of them reads is read as a voltage.
    pub(crate) fn expressions(&self) -> impl Iterator<Item = &crate::expr::CompiledExpr> {
        self.behavioral_sources
            .voltage_sources
            .iter()
            .map(|source| &*source.program)
            .chain(
                self.behavioral_sources
                    .current_sources
                    .iter()
                    .map(|source| &*source.program),
            )
            .chain(self.generic_switches.iter().map(|switch| &switch.program))
            .chain(
                self.capacitors
                    .value_expressions
                    .iter()
                    .flatten()
                    .map(|capacitor| &capacitor.program),
            )
            .chain(
                self.xspice_instances
                    .iter()
                    .flat_map(|instance| instance.expressions()),
            )
    }

    /// Borrow one canonical name without cloning and sorting the whole namespace.
    pub(crate) fn node_name_by_id(&self, id: NodeId) -> Option<&str> {
        if id == 0 {
            return Some("0");
        }
        self.node_map
            .iter()
            .filter(|(_, candidate)| **candidate == id)
            .map(|(name, _)| name.as_str())
            .min()
    }

    /// Whether `name` is the private node of an `idt()` or one of the
    /// elements that integrate on it, and so no signal of the deck.
    pub(crate) fn holds_integral(&self, name: &str) -> bool {
        self.integral_nodes.iter().any(|integral| {
            std::iter::once(&integral.node)
                .chain(&integral.elements)
                .any(|own| own.eq_ignore_ascii_case(name))
        })
    }

    /// Get node names sorted by their node index (1, 2, 3, ...)
    /// Returns a Vec where index i contains the name of node (i+1)
    /// This is useful for waveform output labels like V(N001), V(N002)
    pub fn node_names_sorted(&self) -> Vec<String> {
        // Create a vec with one entry per non-ground node
        let mut names: Vec<(NodeId, String)> = self
            .node_map
            .iter()
            .filter(|(_, id)| **id > 0) // Exclude ground (id 0)
            .map(|(name, id)| (*id, name.clone()))
            .collect();

        // Sort by node ID
        names.sort_by_key(|(id, _)| *id);

        // Remove duplicates (keep first occurrence for each ID - in case of aliases like GND/gnd/0)
        names.dedup_by_key(|(id, _)| *id);

        // Extract just the names in order
        names.into_iter().map(|(_, name)| name).collect()
    }

    /// Every elaborated independent voltage and current source, in canonical
    /// case-insensitive name order.
    ///
    /// This is the exact vocabulary the analyses that refer a result to an
    /// excitation accept -- noise input referral resolves its named source
    /// against these two collections and nothing else. Unlike
    /// [`crate::Engine::transient_source_names`] it does not require an
    /// authored transient waveform, so a DC- or AC-only excitation is listed
    /// too.
    pub fn independent_source_names(&self) -> Vec<String> {
        let mut names = self
            .voltage_sources
            .names
            .iter()
            .enumerate()
            .filter(|&(index, _)| !self.is_part_tie(index))
            .map(|(_, name)| name)
            .chain(self.current_sources.names.iter())
            .cloned()
            .collect::<Vec<_>>();
        names.sort_by(|left, right| {
            left.to_ascii_lowercase()
                .cmp(&right.to_ascii_lowercase())
                .then_with(|| left.cmp(right))
        });
        names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
        names
    }

    /// A generated lead meter reports its branch under the measured device's
    /// name. Its internal voltage equation is not an independent drive, and
    /// neither is that of a tie the build added.
    pub(crate) fn voltage_source_is_meter(&self, index: usize) -> bool {
        if self.is_part_tie(index) {
            return true;
        }
        let branch = self.voltage_sources.branch_indices[index];
        self.branch_name_by_ordinal[branch - 1]
            .as_deref()
            .is_some_and(|owner| !owner.eq_ignore_ascii_case(&self.voltage_sources.names[index]))
    }

    /// Get branch names sorted by their branch ordinal (1, 2, 3, ...).
    /// Returns a Vec where index i contains the canonical name of branch (i+1).
    pub fn branch_names_sorted(&self) -> Vec<String> {
        self.branch_name_by_ordinal
            .iter()
            .enumerate()
            .map(|(idx, name)| name.clone().unwrap_or_else(|| format!("BRANCH{}", idx + 1)))
            .collect()
    }

    /// How many device instances this circuit contains.
    ///
    /// One count per element the netlist author wrote, plus every element the
    /// builder synthesizes as a stamping device in its own right rather than
    /// as private state of another one -- a distributed line's lumped
    /// sections, an auto-generated XSPICE bridge.
    ///
    /// A device collection is left out of the sum only when adding it would
    /// count something twice or count something that is not a device. Storage
    /// that re-describes an element another collection already owns is the
    /// first case: an expansion of one authored card into its realization
    /// terms, or a nonlinear overlay bound to a row of ordinary device
    /// storage. Work lists awaiting resolution, frozen load schedules,
    /// per-step residual scratch, and node/topology metadata are the second.
    ///
    /// `tests/devices/device_count_inventory.rs` fails if a `CircuitData` collection
    /// is neither counted by [`Self::device_inventory`] nor named in that
    /// test's exclusion list, so this stays a whole inventory as new device
    /// families arrive.
    pub fn device_count(&self) -> usize {
        self.device_inventory().iter().map(|(_, count)| count).sum()
    }

    /// [`Self::device_count`] by family, under the name a SPICE user knows the
    /// family by, leaving out the families the circuit has none of.
    pub(crate) fn device_inventory(&self) -> Vec<(&'static str, usize)> {
        // A K card is one device however the builder realizes it: `couplings`
        // retains the linear cards whose mutual terms live in
        // `coupled_inductor_pairs`, `xyce_core_groups` holds the multi-winding
        // Core cards, and a single-winding Core reaches the circuit only as
        // the overlay owning a `YMIN!` namespace on its winding's inductor.
        let cores = self.xyce_core_groups.len()
            + self
                .jiles_atherton_inductors
                .iter()
                .filter(|binding| binding.core_output_name.is_some())
                .count();
        let veriloga = 0;
        #[cfg(feature = "veriloga")]
        let veriloga = veriloga + self.veriloga_devices.len();
        #[cfg(feature = "veriloga-builtins-base")]
        let veriloga = veriloga + self.generated_veriloga_devices.len();
        // A mixed Verilog-AMS module is one authored X-card, exactly as an
        // analog Verilog-A instance is, and it is in no other collection: the
        // route that builds one is the branch the device route does not take.
        // Counting the hosts counts the cards.
        #[cfg(feature = "veriloga")]
        let mixed_signal_modules = self.mixed_signal_hosts.len();
        #[cfg(not(feature = "veriloga"))]
        let mixed_signal_modules = 0;
        let mut inventory = vec![
            (
                "resistor",
                self.resistors.len() + self.resistor_branches.len(),
            ),
            // Simulator-generated capacitors integrate another device's
            // private state variable, so capacitors count at authored length.
            ("capacitor", self.capacitors.authored_len()),
            ("inductor", self.inductors.len()),
            (
                "vsource",
                self.voltage_sources.len() - self.part_ties().len(),
            ),
            ("isource", self.current_sources.len()),
            ("vcvs", self.vcvs.len()),
            ("vccs", self.vccs.len()),
            ("cccs", self.cccs.len()),
            ("ccvs", self.ccvs.len()),
            ("bsource", self.behavioral_sources.len()),
            ("diode", self.diodes.len()),
            ("bjt", self.bjts.len()),
            ("mosfet", self.mosfets.len()),
            ("bsim3", self.bsim3v3.len()),
            ("bsim4", self.bsim4v8.len()),
            ("b3soidd", self.b3soi.len()),
            ("b3soifd", self.b3soi_fd.len()),
            ("b3soipd", self.b3soi_pd.len()),
            ("vdmos", self.vdmoses.len()),
            ("jfet", self.jfets.len()),
            ("memristor", self.xyce_memristors.len()),
            ("vswitch", self.vswitches.len()),
            ("iswitch", self.iswitches.len()),
            ("switch", self.generic_switches.len()),
            ("tline", self.tlines.len()),
            ("coupled line", self.coupled_tlines.len()),
            ("nport", self.nports.len()),
            ("coupling", self.couplings.len()),
            ("core", cores),
            ("xspice", self.xspice_instances.len()),
            ("veriloga", veriloga),
            ("mixed-signal module", mixed_signal_modules),
        ];
        inventory.retain(|(_, count)| *count > 0);
        inventory
    }

    /// Which code runs this circuit: the Verilog-A runtime where a
    /// runtime-compiled module has analog equations, the generated compact
    /// models it instantiates, the Verilog host where a module runs discrete
    /// processes, and what the build recorded itself.
    pub(crate) fn execution_backends(&self) -> crate::backends::ExecutionBackends {
        #[allow(unused_mut)]
        let mut ran = self.build_backends.clone();
        #[cfg(feature = "veriloga")]
        {
            use crate::backends::{DigitalBackend, ExecutionBackends};
            let mut modes = self
                .veriloga_devices
                .iter()
                .map(|device| device.limexp_mode())
                .chain(
                    self.mixed_signal_hosts
                        .iter()
                        .map(|host| host.analog_device())
                        .filter(|device| device.has_analog_equations())
                        .map(|device| device.limexp_mode()),
                );
            let runtime_limexp = modes.next();
            let mixed_runtime_limexp =
                runtime_limexp.is_some_and(|first| modes.any(|mode| mode != first));
            let analog = runtime_limexp.map(|_| crate::device::veriloga::runtime_analog_backend());
            ran.merge(&ExecutionBackends {
                analog: analog.into_iter().collect(),
                runtime_limexp,
                mixed_runtime_limexp,
                digital: (!self.mixed_signal_hosts.is_empty())
                    .then_some(DigitalBackend::VerilogHost)
                    .into_iter()
                    .collect(),
                ..ExecutionBackends::default()
            });
        }
        #[cfg(feature = "veriloga-builtins-base")]
        if !self.generated_veriloga_devices.is_empty() {
            let mut models: Vec<String> = self
                .generated_veriloga_devices
                .iter()
                .map(|device| device.model_name.to_owned())
                .collect();
            models.sort_unstable();
            models.dedup();
            ran.merge(&crate::backends::ExecutionBackends {
                analog: vec![crate::backends::AnalogBackend::GeneratedModel],
                generated_models: models,
                generated_limexp: Some(rspice_veriloga_runtime::LimexpMode::Legacy),
                ..crate::backends::ExecutionBackends::default()
            });
        }
        ran
    }

    /// What a run elaborated, in one line: `Circuit: 142 nodes, 318 devices
    /// (120 resistor, 64 bsim4, 40 capacitor, 2 vsource)`.
    ///
    /// Families run largest first, eight at most, and the rest are summed as
    /// `N others` so a mixed-signal deck's line stays one a person reads.
    pub(crate) fn inventory_line(&self) -> String {
        const LISTED_FAMILIES: usize = 8;
        let mut inventory = self.device_inventory();
        inventory.sort_by(|(left_name, left), (right_name, right)| {
            right.cmp(left).then_with(|| left_name.cmp(right_name))
        });
        let devices: usize = inventory.iter().map(|(_, count)| count).sum();
        let mut families: Vec<String> = inventory
            .iter()
            .take(LISTED_FAMILIES)
            .map(|(name, count)| format!("{count} {name}"))
            .collect();
        let others: usize = inventory
            .iter()
            .skip(LISTED_FAMILIES)
            .map(|(_, count)| count)
            .sum();
        if others > 0 {
            families.push(format!(
                "{others} {}",
                if others == 1 { "other" } else { "others" }
            ));
        }
        let nodes = self.num_nodes();
        let mut line = format!(
            "Circuit: {nodes} {}, {devices} {}",
            if nodes == 1 { "node" } else { "nodes" },
            if devices == 1 { "device" } else { "devices" },
        );
        if !families.is_empty() {
            line.push_str(&format!(" ({})", families.join(", ")));
        }
        line
    }

    /// Create a triplet matrix for this circuit
    pub fn create_matrix(&self) -> TripletMatrix {
        let size = self.matrix_size();
        TripletMatrix::new(size)
    }

    /// Create RHS vector for this circuit
    pub fn create_rhs(&self) -> Vec<Value> {
        vec![0.0; self.matrix_size()]
    }

    /// Link all device stamps to a StaticMatrix for O(1) stamping
    /// Call this after build_matrix() to bake CSC indices into devices
    pub fn link_indices(&mut self, matrix: &StaticMatrix) {
        // Linear devices
        self.resistors.link_indices(matrix);
        let num_nodes = self.num_nodes;
        self.resistor_branches
            .link_indices(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.capacitors
            .link_indices(matrix, |br_ordinal| num_nodes + br_ordinal);
        self.voltage_sources
            .link_indices(matrix, |br_ordinal| num_nodes + br_ordinal);

        // Nonlinear devices
        self.diodes.link_all(matrix);
        self.link_dc_terminal_drives();
        self.bjts.link_all(matrix);
        for bjt in &mut self.bjts.devices {
            bjt.resolve_mna_rbi_branch(num_nodes);
        }
        self.mosfets.link_all(matrix);
        for dev in &mut self.b3soi.devices {
            dev.resolve_instance_ic_branches(num_nodes);
        }
        for dev in &mut self.b3soi_fd.devices {
            dev.resolve_instance_ic_branches(num_nodes);
        }
        for dev in &mut self.b3soi_pd.devices {
            dev.resolve_instance_ic_branches(num_nodes);
        }
        #[cfg(feature = "veriloga-builtins-base")]
        {
            let num_nodes = self.num_nodes;
            self.generated_veriloga_devices_mut()
                .link_static_stamps(matrix, num_nodes);
        }
        for jfet in &mut self.jfets {
            jfet.link(matrix);
        }
        for binding in &mut self.coupled_inductor_pairs {
            let branch1_matrix_index = self.num_nodes + binding.branch1_ordinal;
            let branch2_matrix_index = self.num_nodes + binding.branch2_ordinal;
            binding
                .device
                .set_branches(branch1_matrix_index, branch2_matrix_index);
        }
        for binding in &mut self.multi_winding_transformers {
            let branches: Vec<NodeId> = binding
                .branch_ordinals
                .iter()
                .map(|branch_ordinal| self.num_nodes + *branch_ordinal)
                .collect();
            binding
                .device
                .set_branches(branches)
                .expect("canonical transformer branch indices");
        }
        for binding in &mut self.jiles_atherton_inductors {
            let branch_matrix_index = self.num_nodes + binding.branch_ordinal;
            binding.device.set_branch_index(branch_matrix_index);
        }
        for tline in &mut self.tlines {
            if let Some((branch1, branch2)) = tline
                .txl_branch_ordinals()
                .or_else(|| tline.ltra_branch_ordinals())
                .or_else(|| tline.zero_length_branch_ordinals())
                .or_else(|| tline.rg_branch_ordinals())
            {
                tline.set_branches(self.num_nodes + branch1, self.num_nodes + branch2);
            }
        }
        for tline in &mut self.coupled_tlines {
            if let Some(branches) = tline.native_branch_ordinals() {
                let (b1, b2) = branches
                    .matrix_indices_from_ordinals(self.num_nodes)
                    .into_parts();
                tline
                    .set_native_branch_matrix_indices(b1, b2)
                    .expect("validated CPL native branch ordinals resolve to matrix indices");
            }
        }
    }
}
