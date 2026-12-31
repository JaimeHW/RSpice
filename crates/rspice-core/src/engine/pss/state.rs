//! Shooting coordinates and accepted physical charge for the PSS traversal.

use super::*;
use crate::engine::transient::BjtTransientHistory;
use crate::numerics::integration::TwoTerminalChargeHistory;

mod delay;
use delay::PssDelayBasis;
mod current;
use current::PssCurrentBasis;
mod voltage;
use voltage::{
    InitialChargeRates, PssDescriptor, PssVoltageConstraintAdmission, PssVoltageConstraintBuilder,
    PssVoltageConstraints,
};
mod forcing;
use forcing::BehavioralForcing;
mod flux;
mod integral;
use flux::PssFluxes;
pub(super) use integral::PssGeneratedIntegrals;
#[cfg(feature = "veriloga-builtins-base")]
pub(in crate::engine) use integral::generated_integral_coordinate_name;

/// The current sources whose currents a winding of `circuit` carries, its
/// switches conducting, so that the winding's voltage follows how fast they
/// change.
pub(in crate::engine) fn winding_current_sources(circuit: &CircuitData) -> Vec<usize> {
    PssCurrentBasis::with_switches(circuit)
        .prescribing_sources()
        .collect()
}

/// For each winding of `circuit`, its switches conducting, the current
/// sources whose currents it carries and the sign each enters it by.
pub(in crate::engine) fn winding_current_source_weights(
    circuit: &CircuitData,
) -> Vec<Vec<(usize, Value)>> {
    PssCurrentBasis::with_switches(circuit).prescribed_weights()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ConstraintSource {
    Voltage,
    Current,
    BehavioralVoltage,
    BehavioralCurrent,
    Diode,
    DiodeVoltage,
}

impl ConstraintSource {
    fn is_behavioral(self) -> bool {
        matches!(self, Self::BehavioralVoltage | Self::BehavioralCurrent)
    }

    fn is_nonlinear(self) -> bool {
        matches!(self, Self::Diode | Self::DiodeVoltage)
    }
}

/// Physical units of a node-coordinate unknown. Thermal equations use kelvin
/// rise and watts; their numerical absolute scale follows the node tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoordinateUnit {
    Voltage,
    Temperature,
    Current,
    ScaledCharge,
}

#[derive(Debug, Clone, Copy)]
enum ChargeBranch {
    Capacitor(usize),
    Diode(usize),
    Bjt {
        device: usize,
        charge: usize,
        pos: usize,
        neg: usize,
    },
    Jfet {
        device: usize,
        charge: usize,
        pos: usize,
        neg: usize,
    },
    Vdmos {
        device: usize,
        charge: usize,
        pos: usize,
        neg: usize,
    },
    Mosfet {
        device: usize,
        port: usize,
        pos: usize,
        neg: usize,
    },
    Bsim3 {
        device: usize,
        port: usize,
        pos: usize,
        neg: usize,
    },
    Bsim4 {
        device: usize,
        port: usize,
        pos: usize,
        neg: usize,
    },
    Bsim3Nqs {
        device: usize,
        node: usize,
    },
    Bsim4Nqs {
        device: usize,
        node: usize,
    },
    /// A node a generated compact model may store charge on, against ground:
    /// the model's charges are a function of its nodes' voltages, which these
    /// coordinates fix at the period start. A build without generated models
    /// has none.
    #[cfg_attr(not(feature = "veriloga-builtins-base"), allow(dead_code))]
    Generated {
        device: usize,
        slot: usize,
        pos: usize,
        neg: usize,
    },
    /// A node a runtime Verilog-A module reaches, against ground: the
    /// shooting gate admits only modules whose state is the charges they
    /// contribute, functions of their nodes' voltages, which these
    /// coordinates fix at the period start. `slot` is the node's place in
    /// the instance, terminals first. A build without runtime modules has
    /// none.
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    Runtime {
        device: usize,
        slot: usize,
        pos: usize,
        neg: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ForestValue {
    Zero,
    State(usize),
    CurrentState(usize),
    SourceDerivative {
        index: usize,
        order: usize,
        kind: ConstraintSource,
    },
    Source(usize),
    BehavioralSource(usize),
}

impl ForestValue {
    fn source(self) -> Option<(ConstraintSource, usize, usize)> {
        match self {
            Self::Source(index) => Some((ConstraintSource::Voltage, index, 0)),
            Self::BehavioralSource(index) => Some((ConstraintSource::BehavioralVoltage, index, 0)),
            Self::SourceDerivative { index, order, kind } => Some((kind, index, order)),
            _ => None,
        }
    }

    fn differentiated(self) -> Result<Self, SimulationError> {
        let Some((kind, index, order)) = self.source() else {
            return Err(SimulationError::Circuit(
                "PSS descriptor attempted to differentiate a free state as forcing".to_owned(),
            ));
        };
        Ok(Self::SourceDerivative {
            index,
            order: order.checked_add(1).ok_or_else(|| {
                SimulationError::Circuit("PSS source derivative order overflow".to_owned())
            })?,
            kind,
        })
    }

    fn forcing(
        self,
        circuit: &CircuitData,
        time: Value,
        extra_order: usize,
    ) -> Result<Value, SimulationError> {
        let Some((kind, index, order)) = self.source().filter(|(kind, _, _)| {
            matches!(kind, ConstraintSource::Voltage | ConstraintSource::Current)
        }) else {
            return Err(SimulationError::Circuit(
                "PSS descriptor forcing is not an independent source".to_owned(),
            ));
        };
        let order = order.checked_add(extra_order).ok_or_else(|| {
            SimulationError::Circuit("PSS source derivative order overflow".to_owned())
        })?;
        let side = if time == 0.0 {
            crate::circuit::SourceTimeSide::RightLimit
        } else {
            crate::circuit::SourceTimeSide::Published
        };
        let (name, value) = if kind == ConstraintSource::Current {
            (
                &circuit.current_sources.names[index],
                if time == 0.0 {
                    circuit
                        .current_sources
                        .time_derivative_at_on_side(index, time, order, side)
                } else {
                    circuit
                        .current_sources
                        .time_derivative_at(index, time, order)
                },
            )
        } else {
            (
                &circuit.voltage_sources.names[index],
                if time == 0.0 {
                    circuit
                        .voltage_sources
                        .time_derivative_at_on_side(index, time, order, side)
                } else {
                    circuit
                        .voltage_sources
                        .time_derivative_at(index, time, order)
                },
            )
        };
        value.filter(|value| value.is_finite()).ok_or_else(|| SimulationError::Circuit(format!(
            "PSS coupled state constraint requires a finite analytic derivative of order {order} for source {name} at t={time:e}"
        )))
    }

    fn evaluate(
        self,
        circuit: &mut CircuitData,
        state: &[Value],
        voltage_count: usize,
    ) -> Result<Value, SimulationError> {
        match self {
            Self::Zero => Ok(0.0),
            Self::State(index) => Ok(state[index]),
            Self::CurrentState(index) => Ok(state[voltage_count + index]),
            Self::Source(_) | Self::SourceDerivative { .. } => self.forcing(circuit, 0.0, 0),
            Self::BehavioralSource(index) => circuit.behavioral_sources.voltage_sources[index]
                .evaluate(&[], 0.0)
                .map_err(|error| SimulationError::Circuit(error.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ForestEdge {
    from: usize,
    to: usize,
    value: ForestValue,
    sign: Value,
}

/// A spanning forest removes redundant storage-node coordinates.
/// Ideal amplifier relations use an exact sparse reduction instead, retaining
/// independent differential charge voltages through cascaded control paths.
/// Independent voltage sources enter the forest first: their prescribed
/// voltages are constraints, never shooting unknowns. Exact zero-ohm branches
/// prescribe zero voltage in the same forest. The remaining branch
/// voltages follow from this forest, including opposite terminal orientations
/// and charge branches parallel to, or in loops with, other branches.
#[derive(Debug, Clone)]
pub(super) struct PssStateBasis {
    charge_branches: Vec<ChargeBranch>,
    node_units: Vec<CoordinateUnit>,
    forest: Vec<ForestEdge>,
    voltage_constraints: Option<PssVoltageConstraints>,
    currents: PssCurrentBasis,
    descriptor: Option<PssDescriptor>,
}

impl PssStateBasis {
    pub(super) fn new(
        circuit: &CircuitData,
        limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        if PssDescriptor::applies(circuit)
            && let Some(basis) = PssDescriptor::build(circuit, limits, abort)?
        {
            return Ok(basis);
        }
        let node_count = circuit.num_nodes() + 1;
        let mut voltage_constraints = if circuit.vcvs.is_empty()
            && circuit.mosfets.is_empty()
            && circuit.bsim3v3.is_empty()
            && circuit.bsim4v8.is_empty()
        {
            None
        } else {
            let mut constraints = PssVoltageConstraintBuilder::new(node_count, limits)?;
            for index in 0..circuit.vcvs.len() {
                constraints.add(
                    [
                        (circuit.vcvs.node_pos[index], 1.0),
                        (circuit.vcvs.node_neg[index], -1.0),
                        (circuit.vcvs.ctrl_pos[index], -circuit.vcvs.gains[index]),
                        (circuit.vcvs.ctrl_neg[index], circuit.vcvs.gains[index]),
                    ],
                    ForestValue::Zero,
                    abort,
                )?;
            }
            Some(constraints)
        };
        let forest_node_count = if voltage_constraints.is_some() {
            0
        } else {
            node_count
        };
        let mut parents: Vec<usize> = (0..forest_node_count).collect();
        fn root(parents: &mut [usize], mut node: usize) -> usize {
            while parents[node] != node {
                parents[node] = parents[parents[node]];
                node = parents[node];
            }
            node
        }
        let mut adjacency = vec![Vec::new(); forest_node_count];
        let mut charge_branches = Vec::new();
        let mut add = |pos: usize, neg: usize, value: ForestValue| {
            if let Some(constraints) = &mut voltage_constraints {
                return constraints.add([(pos, 1.0), (neg, -1.0)], value, abort);
            }
            let rp = root(&mut parents, pos);
            let rn = root(&mut parents, neg);
            if rp == rn {
                return Ok(false);
            }
            parents[rp] = rn;
            adjacency[pos].push((neg, value, -1.0));
            adjacency[neg].push((pos, value, 1.0));
            Ok(true)
        };
        for (index, (&pos, &neg)) in circuit
            .voltage_sources
            .node_pos
            .iter()
            .zip(&circuit.voltage_sources.node_neg)
            .enumerate()
        {
            add(pos, neg, ForestValue::Source(index))?;
        }
        for (index, source) in circuit
            .behavioral_sources
            .voltage_sources
            .iter()
            .enumerate()
        {
            if source.has_frozen_state_voltage() {
                add(
                    source.node_pos,
                    source.node_neg,
                    ForestValue::BehavioralSource(index),
                )?;
            }
        }
        // Use the effective large-signal resistance, not the reported value,
        // AC resistance or branch-selection tolerance. A finite nonzero R
        // still leaves a charge coordinate free, however small it is.
        for ((&pos, &neg), &resistance) in circuit
            .resistor_branches
            .node_pos
            .iter()
            .zip(&circuit.resistor_branches.node_neg)
            .zip(&circuit.resistor_branches.resistances)
        {
            if resistance == 0.0 {
                add(pos, neg, ForestValue::Zero)?;
            }
        }
        // A generated model's source branch in its potential arm, the one its
        // parameters choose, fixes the difference of the nodes it ties (the
        // model solves it from the rest of the state), so those nodes are one
        // before any of them can take a coordinate. In its flow arm it ties
        // nothing: a self-heating model's thermal node keeps its state.
        #[cfg(feature = "veriloga-builtins-base")]
        let generated: Vec<_> = circuit
            .generated_veriloga_devices()
            .iter()
            .map(|instance| {
                instance.periodic_structure_at_rest(
                    circuit.matrix_size(),
                    circuit.num_nodes(),
                    circuit.generated_simulation_parameters,
                )
            })
            .collect();
        #[cfg(feature = "veriloga-builtins-base")]
        for &(pos, neg) in generated.iter().flat_map(|structure| &structure.ties) {
            add(pos, neg, ForestValue::Zero)?;
        }
        for (index, stamp) in circuit.capacitors.stamps.iter().enumerate() {
            if circuit.capacitors.capacitances[index] != 0.0
                && add(
                    stamp.pp.row,
                    stamp.nn.row,
                    ForestValue::State(charge_branches.len()),
                )?
            {
                charge_branches.push(ChargeBranch::Capacitor(index));
            }
        }
        for (index, diode) in circuit.diodes.devices.iter().enumerate() {
            if diode.has_charge_storage()
                && add(
                    diode.node_anode,
                    diode.node_cathode,
                    ForestValue::State(charge_branches.len()),
                )?
            {
                charge_branches.push(ChargeBranch::Diode(index));
            }
        }
        for (device, bjt) in circuit.bjts.devices.iter().enumerate() {
            for (charge, nodes) in bjt.charge_storage_nodes().into_iter().enumerate() {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Bjt {
                        device,
                        charge,
                        pos,
                        neg,
                    });
                }
            }
        }
        for (device, jfet) in circuit.jfets.iter().enumerate() {
            for (charge, nodes) in jfet.classic_charge_storage_nodes().into_iter().enumerate() {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Jfet {
                        device,
                        charge,
                        pos,
                        neg,
                    });
                }
            }
        }
        for (device, vdmos) in circuit.vdmoses.devices.iter().enumerate() {
            for (charge, nodes) in vdmos
                .shooting_charge_storage_nodes()
                .into_iter()
                .enumerate()
            {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Vdmos {
                        device,
                        charge,
                        pos,
                        neg,
                    });
                }
            }
        }
        for (device, mos) in circuit.mosfets.devices.iter().enumerate() {
            for (port, nodes) in mos
                .shooting_terminal_storage_nodes()
                .into_iter()
                .enumerate()
            {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Mosfet {
                        device,
                        port,
                        pos,
                        neg,
                    });
                }
            }
        }
        for (device, mos) in circuit.bsim3v3.devices.iter().enumerate() {
            for (port, nodes) in mos
                .shooting_terminal_storage_nodes()
                .into_iter()
                .enumerate()
            {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Bsim3 {
                        device,
                        port,
                        pos,
                        neg,
                    });
                }
            }
            if mos.uses_trnqs() {
                let node = mos.node_charge_deficit;
                // This node form represents stored charge only during the
                // coordinate projection; set_state restores its raw deficit.
                if add(node, 0, ForestValue::State(charge_branches.len()))? {
                    charge_branches.push(ChargeBranch::Bsim3Nqs { device, node });
                }
            }
        }
        for (device, mos) in circuit.bsim4v8.devices.iter().enumerate() {
            for (port, nodes) in mos
                .shooting_terminal_storage_nodes()
                .into_iter()
                .enumerate()
            {
                if let Some((pos, neg)) = nodes
                    && add(pos, neg, ForestValue::State(charge_branches.len()))?
                {
                    charge_branches.push(ChargeBranch::Bsim4 {
                        device,
                        port,
                        pos,
                        neg,
                    });
                }
            }
            if mos.uses_trnqs() {
                let node = mos.node_charge_deficit;
                // This node form represents stored charge only during the
                // coordinate projection; set_state restores its raw deficit.
                if add(node, 0, ForestValue::State(charge_branches.len()))? {
                    charge_branches.push(ChargeBranch::Bsim4Nqs { device, node });
                }
            }
        }
        // A generated model's state is the voltages its charges are opaque
        // functions of, as its stamp pattern names them, and its private
        // unknowns, so each is a coordinate unless a source, a source branch
        // of the model or another storage branch already fixes it. A node
        // that holds neither is solved at the period start. A private unknown
        // in a potential arm is not among them: it is that source's current
        // and ties its nodes above, as a bound source branch does (DIODE_CMC's
        // zero series resistance, ASM-HEMT's collapsed field plates). Fixed
        // instead, it frees the voltage its equation holds, and the start's
        // consistency matrix is singular.
        #[cfg(feature = "veriloga-builtins-base")]
        for ((device, instance), structure) in circuit
            .generated_veriloga_devices()
            .iter()
            .enumerate()
            .zip(&generated)
        {
            for &pos in &structure.state_nodes {
                if add(pos, 0, ForestValue::State(charge_branches.len()))? {
                    charge_branches.push(ChargeBranch::Generated {
                        device,
                        slot: instance
                            .nodes
                            .iter()
                            .position(|&node| node == pos)
                            .unwrap_or(0),
                        pos,
                        neg: 0,
                    });
                }
            }
        }
        // A runtime module's charges are opaque functions of the voltages of
        // the nodes it reaches, so each is a coordinate unless something
        // already fixes it. The gate refuses a module with a voltage
        // contribution, whose ties these coordinates cannot see.
        #[cfg(feature = "veriloga")]
        for (device, instance) in circuit.veriloga_devices().iter().enumerate() {
            let nodes = (0..instance.num_terminals())
                .map(|terminal| instance.node_for_terminal(terminal))
                .chain(
                    (0..instance.num_internal_nodes())
                        .filter_map(|index| instance.internal_node_index(index)),
                );
            for (slot, pos) in nodes.enumerate() {
                if pos != 0 && add(pos, 0, ForestValue::State(charge_branches.len()))? {
                    charge_branches.push(ChargeBranch::Runtime {
                        device,
                        slot,
                        pos,
                        neg: 0,
                    });
                }
            }
        }
        let mut visited = vec![false; forest_node_count];
        let mut forest = Vec::new();
        let mut pending = Vec::new();
        for start in 0..forest_node_count {
            if visited[start] {
                continue;
            }
            visited[start] = true;
            pending.push(start);
            while let Some(from) = pending.pop() {
                for &(to, value, sign) in &adjacency[from] {
                    if !visited[to] {
                        visited[to] = true;
                        forest.push(ForestEdge {
                            from,
                            to,
                            value,
                            sign,
                        });
                        pending.push(to);
                    }
                }
            }
        }
        let mut node_units = vec![CoordinateUnit::Voltage; node_count];
        for mos in &circuit.bsim3v3.devices {
            if mos.uses_trnqs() {
                node_units[mos.node_charge_deficit] = CoordinateUnit::ScaledCharge;
            }
        }
        for mos in &circuit.bsim4v8.devices {
            if mos.uses_trnqs() {
                node_units[mos.node_charge_deficit] = CoordinateUnit::ScaledCharge;
            }
        }
        for bjt in &circuit.bjts.devices {
            if bjt.node_rth != 0 {
                node_units[bjt.node_rth] = CoordinateUnit::Temperature;
            }
            for node in [bjt.node_xf1, bjt.node_xf2] {
                if node != 0 {
                    node_units[node] = CoordinateUnit::Current;
                }
            }
        }
        Ok(Self {
            charge_branches,
            node_units,
            forest,
            voltage_constraints: voltage_constraints
                .map(|constraints| constraints.finish(circuit, abort))
                .transpose()?,
            currents: PssCurrentBasis::new(circuit),
            descriptor: None,
        })
    }

    pub(super) fn names(&self, circuit: &CircuitData) -> Vec<String> {
        self.charge_branches
            .iter()
            .map(|branch| match *branch {
                ChargeBranch::Capacitor(index) => format!("C:{}", circuit.capacitors.names[index]),
                ChargeBranch::Diode(index) => {
                    format!("D:{}", circuit.diodes.devices[index].reported_label())
                }
                ChargeBranch::Bjt { device, charge, .. } => {
                    const NAMES: [&str; 11] = [
                        "qbe", "qbex", "qbc", "qbcx", "qbep", "qbeo", "qbco", "qbcp", "qcth",
                        "qxf1", "qxf2",
                    ];
                    let bjt = &circuit.bjts.devices[device];
                    let name = if bjt.uses_legacy_gummel_poon() {
                        match charge {
                            3 => "qbx",
                            7 => "qcs",
                            _ => NAMES[charge],
                        }
                    } else {
                        NAMES[charge]
                    };
                    format!("Q:{}:{}", bjt.name, name)
                }
                ChargeBranch::Jfet { device, charge, .. } => {
                    format!(
                        "J:{}:{}",
                        circuit.jfets[device].name,
                        ["qgs", "qgd"][charge]
                    )
                }
                ChargeBranch::Mosfet { device, port, .. } => {
                    format!(
                        "M:{}:{}",
                        circuit.mosfets.devices[device].name,
                        ["vgs", "vgd", "vgb", "vbs", "vbd"][port]
                    )
                }
                ChargeBranch::Vdmos { device, charge, .. } => {
                    format!(
                        "M:{}:{}",
                        circuit.vdmoses.devices[device].name,
                        ["vgs", "vgd", "vgb", "vds", "vbs", "vbd", "vd1"][charge]
                    )
                }
                ChargeBranch::Bsim3 { device, port, .. } => {
                    format!(
                        "M:{}:{}",
                        circuit.bsim3v3.devices[device].name,
                        ["vgd", "vgs", "vgb", "vdb", "vsb"][port]
                    )
                }
                ChargeBranch::Bsim4 { device, port, .. } => {
                    format!(
                        "M:{}:{}",
                        circuit.bsim4v8.devices[device].name,
                        ["vgd", "vgs", "vgb", "vgmd", "vgms", "vgmb", "vddb", "vssb"][port]
                    )
                }
                ChargeBranch::Bsim3Nqs { device, .. } => {
                    format!("M:{}:qchannel/1e-9", circuit.bsim3v3.devices[device].name)
                }
                ChargeBranch::Bsim4Nqs { device, .. } => {
                    format!("M:{}:qchannel/1e-9", circuit.bsim4v8.devices[device].name)
                }
                ChargeBranch::Generated { device, slot, .. } => {
                    #[cfg(feature = "veriloga-builtins-base")]
                    let name = circuit
                        .generated_veriloga_devices()
                        .iter()
                        .nth(device)
                        .map_or("", |instance| instance.instance_name.as_str());
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    let name = {
                        let _ = device;
                        ""
                    };
                    format!("A:{name}:n{slot}")
                }
                ChargeBranch::Runtime { device, slot, .. } => {
                    #[cfg(feature = "veriloga")]
                    let name = circuit
                        .veriloga_devices()
                        .iter()
                        .nth(device)
                        .map_or("", |instance| instance.name.as_str());
                    #[cfg(not(feature = "veriloga"))]
                    let name = {
                        let _ = device;
                        ""
                    };
                    format!("A:{name}:n{slot}")
                }
            })
            .chain(
                self.currents
                    .representatives
                    .iter()
                    .map(|&index| format!("L:{}", circuit.inductors.names[index])),
            )
            .collect()
    }

    fn voltage_nodes(&self, circuit: &CircuitData, index: usize) -> (usize, usize) {
        match self.charge_branches[index] {
            ChargeBranch::Capacitor(index) => {
                let stamp = &circuit.capacitors.stamps[index];
                (stamp.pp.row, stamp.nn.row)
            }
            ChargeBranch::Diode(index) => {
                let diode = &circuit.diodes.devices[index];
                (diode.node_anode, diode.node_cathode)
            }
            ChargeBranch::Bjt { pos, neg, .. }
            | ChargeBranch::Jfet { pos, neg, .. }
            | ChargeBranch::Vdmos { pos, neg, .. }
            | ChargeBranch::Mosfet { pos, neg, .. }
            | ChargeBranch::Bsim3 { pos, neg, .. }
            | ChargeBranch::Bsim4 { pos, neg, .. }
            | ChargeBranch::Generated { pos, neg, .. }
            | ChargeBranch::Runtime { pos, neg, .. } => (pos, neg),
            ChargeBranch::Bsim3Nqs { node, .. } | ChargeBranch::Bsim4Nqs { node, .. } => (node, 0),
        }
    }
}

/// Each shooting coordinate's perturbation of the period start's solution
/// and the pair of solution rows whose difference reads it at the end
/// ([`PssCircuit::charge_coordinate_maps`]).
pub(super) type ChargeCoordinateMaps = (Vec<Vec<Value>>, Vec<(usize, usize)>);

/// Part of each accepted voltage or current increment lost when the
/// correction was added to the absolute Newton iterate. The period's
/// change can be smaller than one ulp of that iterate.
#[derive(Clone, Debug, Default)]
struct PeriodRounding {
    start: Value,
    trial: Value,
    previous: Value,
    total: Value,
}

/// A worker owns its circuit, accepted charge and coordinate basis together.
/// Cloning for a derivative probe captures every accepted semiconductor history
/// lane; each period resets those histories from the supplied shooting state.
#[derive(Debug, Clone)]
pub(in crate::engine) struct PssCircuit {
    /// Boxed, so a worker moves as a pointer through the shooting solver's
    /// results.
    pub(super) circuit: Box<CircuitData>,
    pub(super) diode_history: TwoTerminalChargeHistory,
    pub(super) bjt_history: super::super::transient::BjtTransientHistory,
    pub(super) jfet_history: super::super::transient::JfetTransientHistory,
    pub(super) mosfet_history: super::super::transient::MosfetTransientHistory,
    pub(super) vdmos_history: super::super::transient::VdmosTransientHistory,
    pub(super) bsim3_history: super::super::transient::Bsim3TransientHistory,
    pub(super) bsim4_history: super::super::transient::Bsim4TransientHistory,
    pub(super) bjt_snapshot_cache: Vec<Option<crate::device::semiconductor::BjtChargeSnapshot>>,
    /// Trial currents computed before a small Newton voltage correction is
    /// rounded into the absolute solution. Read only on accepted steps.
    pub(super) capacitor_trial_currents: Vec<Value>,
    /// Free winding-current offsets from the previous accepted sample,
    /// captured before the Newton correction is rounded into absolute current.
    /// Ephemeral: overwritten before every physical trial residual check.
    inductor_trial_offsets: Vec<[Value; 2]>,
    period_rounding: Vec<PeriodRounding>,
    /// Numerical mesh only. Authored source defaults remain in CircuitData's
    /// SourceTimeBasis and must not change when this grid is refined.
    pub(in crate::engine) integration_steps: usize,
    pub(in crate::engine) integration_mesh: Option<PssIntegrationMesh>,
    /// Qualification-only traversal; published and replayed orbits always
    /// use the configured method. Derivative workers clone this choice.
    pub(super) probe_precision_floor: bool,
    /// Set once a driven shooting solve finds its period map's convergence
    /// noise in the way of its tolerance. Every later step's Newton then
    /// iterates past the transient's tests until its update reaches
    /// rounding, so the map is a smooth function of the shooting state.
    /// Derivative workers and replayed orbits clone the choice.
    pub(super) steps_to_rounding: bool,
    basis: PssStateBasis,
    pub(super) delay_basis: PssDelayBasis,
    /// Nominal-orbit amplitudes in each integral's own units. Derivative
    /// workers inherit frozen scales and cannot retune them with trial states.
    integral_probe_scales: Vec<Value>,
    observing_integral_scales: bool,
    /// The `idtmod` phases among those integrals.
    pub(super) phases: PssPhases,
    solution_scratch: Vec<Value>,
    /// The operating point the orbit starts from. The consistency solve at
    /// `t = 0` falls back to it as its Newton guess when the guess its
    /// storage forest gives, every other node at zero, does not converge.
    pub(super) operating_point_seed: Option<Vec<Value>>,
    /// The charges that nothing in the circuit settles.
    pub(super) kept_charges: PssKeptCharges,
    current_balance: Vec<Value>,
    initial_flux_rates: Option<usize>,
    initial_charge_rates: Option<InitialChargeRates>,
    current_source_rates: Vec<Value>,
    current_source_offsets: [Vec<Value>; 3],
    charge_source_rates: Vec<Value>,
    charge_source_offsets: [Vec<Value>; 3],
    current_source_times: [Value; 2],
    /// Solution rows of the electrical nodes generated models reach, whose
    /// Newton steps are limited as the transient limits them.
    pub(super) generated_step_rows: Vec<usize>,
    /// The `idt` sites generated models carry, the coordinates after the
    /// expression integrals.
    pub(super) generated_integrals: PssGeneratedIntegrals,
    /// The currents of the source branches generated models and runtime
    /// modules store flux in, the coordinates after the generated integrals.
    fluxes: PssFluxes,
}

/// See [`PssCircuit::generated_step_rows`]: every node a generated model
/// reaches except the private states it keeps on nodes (a thermal network).
fn generated_step_rows(circuit: &CircuitData) -> Vec<usize> {
    #[cfg(feature = "veriloga-builtins-base")]
    {
        let mut rows = Vec::new();
        for device in circuit.generated_veriloga_devices().iter() {
            let private: Vec<usize> = device.non_electrical_node_indices().collect();
            rows.extend(
                device
                    .nodes
                    .iter()
                    .filter(|&&node| node > 0 && !private.contains(&node))
                    .map(|&node| node - 1),
            );
        }
        rows.sort_unstable();
        rows.dedup();
        rows
    }
    #[cfg(not(feature = "veriloga-builtins-base"))]
    {
        let _ = circuit;
        Vec::new()
    }
}

impl std::ops::Deref for PssCircuit {
    type Target = CircuitData;
    fn deref(&self) -> &Self::Target {
        &self.circuit
    }
}

impl std::ops::DerefMut for PssCircuit {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.circuit
    }
}

impl PssCircuit {
    #[cfg(test)]
    pub(in crate::engine) fn new(circuit: CircuitData) -> Result<Self, SimulationError> {
        Self::new_with_abort(
            circuit,
            crate::resource::ResourceLimits::default(),
            &crate::abort_signal::NoAbort,
        )
    }

    pub(in crate::engine) fn new_with_abort(
        circuit: CircuitData,
        limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        // The periodic state carries every inductor's current, whose rate is
        // its voltage over L; a zero inductor is a short with no such state.
        if let Some(index) = circuit
            .inductors
            .inductances
            .iter()
            .position(|inductance| *inductance == 0.0)
        {
            return Err(SimulationError::Circuit(format!(
                "PSS cannot carry the zero inductor '{}' as a periodic state; give it a nonzero inductance or replace the short with a 0 V source",
                circuit.inductors.names[index]
            )));
        }
        let capacitor_trial_currents = vec![0.0; circuit.capacitors.len()];
        let inductor_trial_offsets = vec![[0.0; 2]; circuit.inductors.len()];
        let basis = PssStateBasis::new(&circuit, limits, abort)?;
        let solution_scratch = vec![0.0; circuit.matrix_size() + 1];
        let current_balance = vec![0.0; basis.currents.workspace_size()];
        let current_source_rates = if basis.descriptor.as_ref().map_or_else(
            || basis.currents.has_prescribed_currents(),
            |descriptor| descriptor.has_prescribed_currents(&circuit),
        ) {
            vec![0.0; circuit.inductors.len()]
        } else {
            Vec::new()
        };
        let current_source_offsets = std::array::from_fn(|_| vec![0.0; current_source_rates.len()]);
        let charge_source_rates = if basis
            .descriptor
            .as_ref()
            .is_some_and(PssDescriptor::has_prescribed_charge)
        {
            vec![0.0; circuit.capacitors.len()]
        } else {
            Vec::new()
        };
        let charge_source_offsets = std::array::from_fn(|_| vec![0.0; charge_source_rates.len()]);
        let diode_history = TwoTerminalChargeHistory::from_biases(
            circuit
                .diodes
                .devices
                .iter()
                .map(|diode| (0.0, diode.junction_charge_and_capacitance(0.0).0)),
        );
        let bjt_history = Engine::initialize_bjt_history(
            &circuit,
            &solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        )?;
        let bjt_snapshot_cache = vec![None; circuit.bjts.len()];
        let jfet_history = Engine::initialize_jfet_history(
            &circuit,
            &solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        let mosfet_history = Engine::initialize_mosfet_history(
            &circuit,
            &solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        let vdmos_history = Engine::initialize_vdmos_history(&circuit, &solution_scratch[1..]);
        let bsim3_history = Engine::initialize_bsim3_history(&circuit, &solution_scratch[1..]);
        let bsim4_history = Engine::initialize_bsim4_history(&circuit, &solution_scratch[1..]);
        let generated_integrals = PssGeneratedIntegrals::new(&circuit);
        let fluxes = PssFluxes::new(&circuit);
        let integral_probe_scales = vec![
            1.0;
            circuit.behavioral_sources.integral_count()
                + circuit.capacitors.integral_count()
                + generated_integrals.dimension()
        ];
        let generated_step_rows = generated_step_rows(&circuit);
        let phases = PssPhases::new(
            &circuit,
            basis.charge_branches.len() + basis.currents.representatives.len(),
        );
        Ok(Self {
            circuit: Box::new(circuit),
            diode_history,
            bjt_history,
            jfet_history,
            mosfet_history,
            vdmos_history,
            bsim3_history,
            bsim4_history,
            bjt_snapshot_cache,
            capacitor_trial_currents,
            inductor_trial_offsets,
            period_rounding: Vec::new(),
            integration_steps: 0,
            integration_mesh: None,
            probe_precision_floor: false,
            steps_to_rounding: false,
            basis,
            delay_basis: PssDelayBasis::default(),
            integral_probe_scales,
            observing_integral_scales: false,
            phases,
            solution_scratch,
            operating_point_seed: None,
            kept_charges: PssKeptCharges::default(),
            current_balance,
            initial_flux_rates: None,
            initial_charge_rates: None,
            current_source_rates,
            current_source_offsets,
            charge_source_rates,
            charge_source_offsets,
            current_source_times: [0.0; 2],
            generated_step_rows,
            generated_integrals,
            fluxes,
        })
    }

    pub(in crate::engine) fn grid_steps(&self, config: &crate::analysis::PssConfig) -> usize {
        self.integration_mesh.as_ref().map_or_else(
            || self.integration_steps.max(config.points_per_period),
            PssIntegrationMesh::steps,
        )
    }

    pub(in crate::engine) fn state_dimension(&self) -> usize {
        self.physical_state_dimension()
            + self.behavioral_sources.integral_count()
            + self.capacitors.integral_count()
            + self.generated_integrals.dimension()
            + self.fluxes.dimension()
            + self.delay_basis.dimension()
    }

    pub(super) fn physical_state_dimension(&self) -> usize {
        self.basis.charge_branches.len() + self.basis.currents.representatives.len()
    }

    /// The coordinates that are the current of a winding a `ddt()` is taken on.
    pub(super) fn derivative_windings(&self) -> impl Iterator<Item = usize> + '_ {
        let first = self.basis.charge_branches.len();
        let windings = self.basis.currents.representatives.iter().enumerate();
        windings
            .filter(|&(_, &winding)| {
                crate::netlist::ddt_operand_source(&self.inductors.names[winding]).is_some()
            })
            .map(move |(index, _)| first + index)
    }

    /// Where the period map's variational recurrence starts and what it
    /// reads, when every shooting coordinate is the voltage of a capacitor
    /// or a generated model's node and the spanning forest alone fixes the
    /// period start's charge-holding nodes from them: each coordinate's
    /// perturbation of the start's solution (rows counted from one, ground
    /// at zero) and the pair of rows whose difference it reads at the end.
    /// A generated model's carried integrals may follow those coordinates;
    /// the maps cover only the voltages. `None` for any other basis: one with
    /// winding currents, expression integrals, delayed waves, a descriptor or
    /// amplifier constraints, or a coordinate
    /// a device's own charge history holds.
    pub(super) fn charge_coordinate_maps(&self) -> Option<ChargeCoordinateMaps> {
        let basis = &self.basis;
        if basis.descriptor.is_some()
            || basis.voltage_constraints.is_some()
            || !basis.currents.representatives.is_empty()
            || self.state_dimension()
                != basis.charge_branches.len() + self.generated_integrals.dimension()
        {
            return None;
        }
        let readout = basis
            .charge_branches
            .iter()
            .map(|branch| match *branch {
                ChargeBranch::Capacitor(index) => {
                    let stamp = &self.circuit.capacitors.stamps[index];
                    Some((stamp.pp.row, stamp.nn.row))
                }
                ChargeBranch::Generated { pos, neg, .. } => Some((pos, neg)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let rows = self.circuit.matrix_size() + 1;
        let mut starts = Vec::with_capacity(readout.len());
        for coordinate in 0..readout.len() {
            let mut start = vec![0.0; rows];
            for edge in &basis.forest {
                let moved = match edge.value {
                    ForestValue::State(index) if index == coordinate => 1.0,
                    ForestValue::State(_) | ForestValue::Zero | ForestValue::Source(_) => 0.0,
                    _ => return None,
                };
                start[edge.to] = start[edge.from] + edge.sign * moved;
            }
            starts.push(start);
        }
        Some((starts, readout))
    }

    pub(in crate::engine) fn state_basis_names(&self) -> Vec<String> {
        self.basis
            .names(&self.circuit)
            .into_iter()
            .chain(self.behavioral_sources.integral_names())
            .chain(self.capacitors.integral_names())
            .chain(self.generated_integrals.names(&self.circuit))
            .chain(self.fluxes.names())
            .chain(self.delay_basis.names(&self.circuit))
            .collect()
    }

    fn is_current_coordinate(&self, index: usize) -> bool {
        if index >= self.physical_state_dimension() {
            // Expression-integral coordinates are not physical amperes; a
            // module's stored flux is its branch current.
            return self.is_flux_coordinate(index);
        }
        if index >= self.basis.charge_branches.len() {
            return true; // Independent winding currents.
        }
        let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
        self.basis.node_units[pos] == CoordinateUnit::Current
            || self.basis.node_units[neg] == CoordinateUnit::Current
    }

    fn is_flux_coordinate(&self, index: usize) -> bool {
        let first = self.physical_state_dimension() + self.integral_probe_scales.len();
        (first..first + self.fluxes.dimension()).contains(&index)
    }

    fn is_charge_coordinate(&self, index: usize) -> bool {
        matches!(
            self.basis.charge_branches.get(index),
            Some(ChargeBranch::Bsim3Nqs { .. } | ChargeBranch::Bsim4Nqs { .. })
        )
    }

    pub(in crate::engine) fn begin_integral_scale_observation(&mut self) {
        self.integral_probe_scales.fill(0.0);
        self.observing_integral_scales = !self.integral_probe_scales.is_empty();
    }

    /// Look at the integrals accepted at `time`, where their amplitudes or
    /// the turns of a phase are wanted.
    pub(super) fn observe_integrals(&mut self, time: Value) {
        let first = self.physical_state_dimension();
        self.phases.observe(&self.circuit, first, time);
        if self.observing_integral_scales {
            let generated = self.generated_integrals.extract(&self.circuit);
            for (scale, value) in self.integral_probe_scales.iter_mut().zip(
                self.circuit
                    .behavioral_sources
                    .accepted_integrals()
                    .chain(self.circuit.capacitors.accepted_integrals())
                    .chain(generated),
            ) {
                *scale = scale.max(value.abs());
            }
        }
    }

    pub(in crate::engine) fn finish_integral_scale_observation(&mut self, period: Value) {
        self.observing_integral_scales = false;
        // A dormant state still needs a nonzero derivative probe. One period
        // of unit input supplies a time-aware fallback instead of one V*s.
        for scale in &mut self.integral_probe_scales {
            if *scale == 0.0 {
                *scale = period;
            }
        }
        // A phase is as large as its turn, wherever in it the orbit starts.
        let first = self.physical_state_dimension();
        for (coordinate, modulus) in self.phases.moduli() {
            self.integral_probe_scales[coordinate - first] = modulus;
        }
    }

    /// Same normalized perturbation for voltage, thermal and current states.
    /// A current's characteristic scale follows ABSTOL/VNTOL instead of an
    /// implicit one ampere. Integral probes use frozen nominal-orbit amplitudes.
    /// Retained states and derivatives stay in their original units.
    pub(in crate::engine) fn perturbation_scale(
        &self,
        index: usize,
        value: Value,
        current_scale: Value,
        charge_scale: Value,
    ) -> Value {
        let physical_count = self.physical_state_dimension();
        let unit = if self.is_flux_coordinate(index) {
            current_scale
        } else if index >= physical_count + self.integral_probe_scales.len() {
            1.0 // Travelling-wave coordinates have voltage units.
        } else if index >= physical_count {
            self.integral_probe_scales[index - physical_count]
        } else if self.is_current_coordinate(index) {
            current_scale
        } else if self.is_charge_coordinate(index) {
            charge_scale / 1e-9
        } else {
            1.0
        };
        unit.max(value.abs())
    }

    pub(super) fn solution_abstol(
        &self,
        index: usize,
        node: Value,
        current: Value,
        charge: Value,
    ) -> Value {
        if index >= self.num_nodes() || self.basis.node_units[index + 1] == CoordinateUnit::Current
        {
            current
        } else if self.basis.node_units[index + 1] == CoordinateUnit::ScaledCharge {
            charge / 1e-9
        } else if !self.nature_tolerances.is_empty() {
            self.node_nature_tolerances(index + 1)
                .potential
                .map_or(node, |limit| node.min(limit))
        } else {
            node
        }
    }

    /// These auxiliary unknowns are voltage rates, not branch currents. Their
    /// convergence is certified by the physical displacement-current residual;
    /// tiny charge coefficients can amplify harmless current roundoff into a
    /// large rate change while the fixed node voltages have already converged.
    pub(super) fn is_initial_charge_rate(&self, index: usize) -> bool {
        self.fluxes.is_pin(index)
            || self.initial_charge_rates.as_ref().is_some_and(|rates| {
                rates
                    .branches
                    .iter()
                    .any(|&branch| index == self.num_nodes() + branch - 1)
            })
    }

    /// Candidate values in the independent shooting-state basis, normalized
    /// for the stabilization estimator's voltage-unit absolute tolerance.
    /// Algebraic reactions (including voltage-source currents) are not states:
    /// their companion-method ringing must not drive the next timestep.
    pub(super) fn stabilization_values(
        &self,
        solution: &[Value],
        values: &mut [Value],
        node_abstol: Value,
        current_abstol: Value,
        charge_abstol: Value,
    ) {
        debug_assert_eq!(values.len(), self.state_dimension());
        for (index, (value, raw)) in values
            .iter_mut()
            .zip(
                self.project_physical_coordinates(solution, None)
                    .chain(self.behavioral_sources.accepted_unwrapped_integrals())
                    .chain(self.capacitors.accepted_integrals())
                    .chain(self.generated_integrals.extract(&self.circuit))
                    .chain(self.fluxes.extract(solution))
                    .chain(self.delay_basis.extract(&self.circuit)),
            )
            .enumerate()
        {
            *value = if self.is_current_coordinate(index) {
                raw * (node_abstol / current_abstol)
            } else if self.is_charge_coordinate(index) {
                raw * (node_abstol * 1e-9 / charge_abstol)
            } else {
                raw
            };
        }
    }

    /// The shooting coordinates where the circuit stands. A phase's is its
    /// integral since the last [`Self::set_state`], wraps undone.
    pub(super) fn extract_state(&self) -> Vec<Value> {
        self.basis
            .charge_branches
            .iter()
            .map(|branch| match *branch {
                ChargeBranch::Capacitor(index) => self.capacitors.v_prev[index],
                ChargeBranch::Diode(index) => self.diode_history.vd_prev[index],
                ChargeBranch::Bjt { pos, neg, .. }
                | ChargeBranch::Jfet { pos, neg, .. }
                | ChargeBranch::Vdmos { pos, neg, .. }
                | ChargeBranch::Mosfet { pos, neg, .. }
                | ChargeBranch::Bsim3 { pos, neg, .. }
                | ChargeBranch::Bsim4 { pos, neg, .. }
                | ChargeBranch::Generated { pos, neg, .. }
                | ChargeBranch::Runtime { pos, neg, .. } => {
                    self.solution_scratch[pos] - self.solution_scratch[neg]
                }
                ChargeBranch::Bsim3Nqs { device, .. } => {
                    self.circuit.bsim3v3.devices[device]
                        .shooting_nqs_state(&self.solution_scratch[1..])
                        .0
                }
                ChargeBranch::Bsim4Nqs { device, .. } => {
                    self.circuit.bsim4v8.devices[device]
                        .shooting_nqs_state(&self.solution_scratch[1..])
                        .0
                }
            })
            .chain(
                self.basis
                    .currents
                    .representatives
                    .iter()
                    .map(|&index| self.inductors.i_prev[index]),
            )
            .chain(self.behavioral_sources.accepted_unwrapped_integrals())
            .chain(self.capacitors.accepted_integrals())
            .chain(self.generated_integrals.extract(&self.circuit))
            .chain(self.fluxes.extract(&self.solution_scratch[1..]))
            .chain(self.delay_basis.extract(&self.circuit))
            .collect()
    }

    pub(super) fn set_state(&mut self, state: &[Value]) -> Result<(), SimulationError> {
        assert_eq!(
            state.len(),
            self.state_dimension(),
            "PSS shooting-state shape must match its basis"
        );
        let bjt_storage = BjtTransientHistory::try_unseeded(self.circuit.bjts.len())?;
        let physical_count = self.physical_state_dimension();
        let behavioral_end = physical_count + self.behavioral_sources.integral_count();
        let integral_end = behavioral_end + self.capacitors.integral_count();
        let generated_end = integral_end + self.generated_integrals.dimension();
        let flux_end = generated_end + self.fluxes.dimension();
        self.delay_basis
            .set(&mut self.circuit, &state[flux_end..])?;
        self.circuit
            .behavioral_sources
            .reset_integrals(&state[physical_count..behavioral_end])
            .map_err(SimulationError::Circuit)?;
        self.circuit
            .capacitors
            .reset_integrals(&state[behavioral_end..integral_end])
            .map_err(SimulationError::Circuit)?;
        for history in self
            .circuit
            .capacitors
            .value_expression_states
            .iter_mut()
            .flatten()
        {
            *history = Default::default();
        }
        if self.basis.descriptor.is_none() {
            self.solution_scratch.fill(0.0);
        }
        if let Some(descriptor) = &self.basis.descriptor {
            self.solution_scratch = descriptor.solve(
                &mut self.circuit,
                state,
                self.basis.charge_branches.len(),
                0.0,
            )?;
        }
        if let Some(constraints) = &self.basis.voltage_constraints {
            constraints.solve(&mut self.solution_scratch, |value| {
                value.evaluate(&mut self.circuit, state, self.basis.charge_branches.len())
            })?;
        }
        for edge in &self.basis.forest {
            let value =
                edge.value
                    .evaluate(&mut self.circuit, state, self.basis.charge_branches.len())?;
            self.solution_scratch[edge.to] = self.solution_scratch[edge.from] + edge.sign * value;
        }
        for (index, branch) in self.basis.charge_branches.iter().enumerate() {
            if let ChargeBranch::Bsim3Nqs { device, node } = *branch {
                self.solution_scratch[node] = self.circuit.bsim3v3.devices[device]
                    .shooting_nqs_seed(state[index], &self.solution_scratch[1..]);
            }
            if let ChargeBranch::Bsim4Nqs { device, node } = *branch {
                self.solution_scratch[node] = self.circuit.bsim4v8.devices[device]
                    .shooting_nqs_seed(state[index], &self.solution_scratch[1..]);
            }
        }
        self.current_source_times = [0.0; 2];
        let circuit = &mut self.circuit;
        for (index, stamp) in circuit.capacitors.stamps.iter().enumerate() {
            let voltage = self.solution_scratch[stamp.pp.row] - self.solution_scratch[stamp.nn.row];
            circuit.capacitors.v_prev[index] = voltage;
            circuit.capacitors.v_prev_prev[index] = voltage;
            circuit.capacitors.v_prev_prev_prev[index] = voltage;
            circuit.capacitors.i_prev[index] = 0.0;
            circuit.capacitors.i_eq[index] = 0.0;
        }
        self.diode_history
            .reset_biases(circuit.diodes.devices.iter().map(|diode| {
                let voltage = self.solution_scratch[diode.node_anode]
                    - self.solution_scratch[diode.node_cathode];
                (voltage, diode.junction_charge_and_capacitance(voltage).0)
            }));
        // The orbit point is a solved bias, so it anchors each junction
        // limiter for the period's first Newton load, as for the MOSFET
        // families below. Without it a fresh diode takes its operating-point
        // MODEINITJCT seed at tVcrit, and any later one limits against a
        // previous integration's last iterate.
        for diode in &mut circuit.diodes.devices {
            let voltage = diode.terminal_voltage(&self.solution_scratch[1..]);
            diode.seed_accepted_periodic_bias(voltage);
        }
        if self.basis.descriptor.is_some() {
            for (index, &branch) in circuit.inductors.branch_indices.iter().enumerate() {
                circuit.inductors.i_prev[index] =
                    self.solution_scratch[circuit.num_nodes() + branch];
            }
        } else {
            self.basis.currents.source_balance(
                &circuit.current_sources,
                &mut self.current_balance,
                false,
            )?;
            self.basis.currents.set_state(
                &state[self.basis.charge_branches.len()..physical_count],
                &mut circuit.inductors.i_prev,
                &mut self.current_balance,
            );
        }
        for index in 0..circuit.inductors.len() {
            let current = circuit.inductors.i_prev[index];
            circuit.inductors.i_prev_prev[index] = current;
            circuit.inductors.i_prev_prev_prev[index] = current;
            circuit.inductors.v_prev[index] = 0.0;
            self.solution_scratch[circuit.num_nodes() + circuit.inductors.branch_indices[index]] =
                current;
        }
        self.fluxes.set(
            &mut self.solution_scratch[1..],
            &state[generated_end..flux_end],
        );
        // Mutual flux shares these physical winding currents. Restart both
        // accepted history generations for each shooting perturbation; a
        // prior period or derivative probe must never leak into the next.
        circuit.reset_coupled_inductor_pair_state(&self.solution_scratch[1..]);
        self.bjt_history = Engine::seed_bjt_history(
            circuit,
            &self.solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
            bjt_storage,
        )?;
        self.bjt_snapshot_cache.fill(None);
        self.jfet_history = Engine::initialize_jfet_history(
            circuit,
            &self.solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        for device in &mut circuit.mosfets.devices {
            device.seed_accepted_periodic_bias(&self.solution_scratch[1..]);
        }
        self.mosfet_history = Engine::initialize_mosfet_history(
            circuit,
            &self.solution_scratch[1..],
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        for device in &mut circuit.bsim3v3.devices {
            device.seed_accepted_periodic_bias(&self.solution_scratch[1..]);
        }
        for device in &mut circuit.bsim4v8.devices {
            device.seed_accepted_periodic_bias(&self.solution_scratch[1..]);
        }
        for device in &mut circuit.vdmoses.devices {
            device.seed_accepted_periodic_bias(&self.solution_scratch[1..]);
        }
        self.vdmos_history = Engine::initialize_vdmos_history(circuit, &self.solution_scratch[1..]);
        self.bsim3_history = Engine::initialize_bsim3_history(circuit, &self.solution_scratch[1..]);
        self.bsim4_history = Engine::initialize_bsim4_history(circuit, &self.solution_scratch[1..]);
        self.generated_integrals.seed(
            circuit,
            &self.solution_scratch[1..],
            &state[integral_end..generated_end],
        )?;
        #[cfg(feature = "veriloga")]
        circuit
            .seed_runtime_veriloga_bias(&self.solution_scratch[1..])
            .map_err(SimulationError::Circuit)?;
        Ok(())
    }

    pub(super) fn seed_charge_history(
        &mut self,
        solution: &[Value],
    ) -> Result<(), SimulationError> {
        let bjt_history = Engine::initialize_bjt_history(
            &self.circuit,
            solution,
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        )?;
        self.solution_scratch[1..].copy_from_slice(solution);
        self.circuit
            .capacitors
            .initialize_solution_dependent_from_dc(solution, 0.0);
        self.bjt_history = bjt_history;
        self.bjt_snapshot_cache.fill(None);
        self.jfet_history = Engine::initialize_jfet_history(
            &self.circuit,
            solution,
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        for diode in &mut self.circuit.diodes.devices {
            let voltage = diode.terminal_voltage(solution);
            diode.seed_accepted_periodic_bias(voltage);
        }
        for device in &mut self.circuit.mosfets.devices {
            device.seed_accepted_periodic_bias(solution);
        }
        self.mosfet_history = Engine::initialize_mosfet_history(
            &self.circuit,
            solution,
            super::super::transient::ReactiveHistorySeed::SolvedBias,
        );
        for device in &mut self.circuit.bsim3v3.devices {
            device.seed_accepted_periodic_bias(solution);
        }
        for device in &mut self.circuit.bsim4v8.devices {
            device.seed_accepted_periodic_bias(solution);
        }
        for device in &mut self.circuit.vdmoses.devices {
            device.seed_accepted_periodic_bias(solution);
        }
        self.vdmos_history = Engine::initialize_vdmos_history(&self.circuit, solution);
        self.bsim3_history = Engine::initialize_bsim3_history(&self.circuit, solution);
        self.bsim4_history = Engine::initialize_bsim4_history(&self.circuit, solution);
        let integrals = self.generated_integrals.extract(&self.circuit);
        self.generated_integrals
            .seed(&mut self.circuit, solution, &integrals)?;
        #[cfg(feature = "veriloga")]
        self.circuit
            .seed_runtime_veriloga_bias(solution)
            .map_err(SimulationError::Circuit)?;
        Ok(())
    }

    pub(in crate::engine) fn bjt_noise_snapshots(
        &self,
    ) -> &[Option<crate::device::semiconductor::BjtChargeSnapshot>] {
        &self.bjt_snapshot_cache
    }

    pub(super) fn accept_node_solution(&mut self, solution: &[Value]) {
        self.solution_scratch[1..].copy_from_slice(solution);
    }

    pub(super) fn initial_solution_guess(&self) -> Vec<Value> {
        let mut solution = vec![0.0; self.matrix_size()];
        solution[..self.solution_scratch.len() - 1].copy_from_slice(&self.solution_scratch[1..]);
        solution
    }

    pub(super) fn descriptor_initial_solution(
        &mut self,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Vec<Value>>, SimulationError> {
        let Some(descriptor) = &self.basis.descriptor else {
            return Ok(None);
        };
        let state = self.extract_state();
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        self.solution_scratch = descriptor.solve(
            &mut self.circuit,
            &state,
            self.basis.charge_branches.len(),
            0.0,
        )?;
        Ok(Some(self.solution_scratch[1..].to_vec()))
    }

    /// A descriptor without independent states specifies every MNA unknown
    /// at the prepared time. This is a candidate for physical certification,
    /// not permission to skip the device residual and companion checks.
    pub(super) fn project_forced_solution(
        &mut self,
        time: Value,
        solution: &mut [Value],
    ) -> Result<bool, SimulationError> {
        if self.state_dimension() != 0 {
            return Ok(false);
        }
        let Some(descriptor) = &self.basis.descriptor else {
            return Ok(false);
        };
        let projected = descriptor.solve(&mut self.circuit, &[], 0, time)?;
        solution.copy_from_slice(&projected[1..]);
        Ok(true)
    }

    /// An exact initialization constraint carries displacement current while
    /// fixing the accepted branch voltage. Adding only forest coordinates
    /// avoids redundant ideal-source loops for parallel charge branches.
    pub(super) fn add_initial_constraints(
        &mut self,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        self.basis.currents.source_balance(
            &self.circuit.current_sources,
            &mut self.current_balance,
            true,
        )?;
        if let Some(constraints) = &self.basis.voltage_constraints {
            let branches = (0..self.basis.charge_branches.len())
                .map(|_| self.circuit.allocate_branch())
                .collect();
            self.initial_charge_rates = Some(InitialChargeRates::new(constraints, branches));
        }
        for index in 0..self.basis.charge_branches.len() {
            if self.initial_charge_rates.is_some() {
                break;
            }
            let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
            let value = match self.basis.charge_branches[index] {
                ChargeBranch::Capacitor(index) => self.capacitors.v_prev[index],
                ChargeBranch::Diode(index) => self.diode_history.vd_prev[index],
                ChargeBranch::Bjt { pos, neg, .. }
                | ChargeBranch::Jfet { pos, neg, .. }
                | ChargeBranch::Vdmos { pos, neg, .. }
                | ChargeBranch::Mosfet { pos, neg, .. }
                | ChargeBranch::Bsim3 { pos, neg, .. }
                | ChargeBranch::Bsim4 { pos, neg, .. }
                | ChargeBranch::Generated { pos, neg, .. }
                | ChargeBranch::Runtime { pos, neg, .. } => {
                    self.solution_scratch[pos] - self.solution_scratch[neg]
                }
                ChargeBranch::Bsim3Nqs { device, .. } => {
                    self.circuit.bsim3v3.devices[device]
                        .shooting_nqs_state(&self.solution_scratch[1..])
                        .0
                }
                ChargeBranch::Bsim4Nqs { device, .. } => {
                    self.circuit.bsim4v8.devices[device]
                        .shooting_nqs_state(&self.solution_scratch[1..])
                        .0
                }
            };
            // An IC capacitor already owns a physical current unknown. Reuse
            // it for the voltage constraint rather than leaving its original
            // row empty beside an unnecessary auxiliary branch.
            let existing_branch = match self.basis.charge_branches[index] {
                ChargeBranch::Capacitor(index) => self.capacitors.ic_branch_indices[index],
                ChargeBranch::Diode(_)
                | ChargeBranch::Bjt { .. }
                | ChargeBranch::Jfet { .. }
                | ChargeBranch::Vdmos { .. }
                | ChargeBranch::Mosfet { .. }
                | ChargeBranch::Bsim3 { .. }
                | ChargeBranch::Bsim3Nqs { .. }
                | ChargeBranch::Bsim4 { .. }
                | ChargeBranch::Bsim4Nqs { .. }
                | ChargeBranch::Generated { .. }
                | ChargeBranch::Runtime { .. } => None,
            };
            let branch = existing_branch.unwrap_or_else(|| self.circuit.allocate_branch());
            self.circuit.voltage_sources.add(
                format!("@pss:charge:{index}"),
                pos,
                neg,
                branch,
                value,
            );
        }
        self.fluxes
            .pin(&mut self.circuit, &self.solution_scratch[1..]);
        if self.basis.currents.needs_flux_rates() {
            let first = self.circuit.allocate_branch();
            self.initial_flux_rates = Some(first);
            for _ in 1..self.inductors.len() {
                self.circuit.allocate_branch();
            }
        }
        Ok(())
    }

    pub(super) fn initial_extra_pattern(&self) -> Vec<(usize, usize)> {
        let mut entries = Vec::new();
        self.basis.currents.initial_matrix(
            &self.circuit,
            self.initial_flux_rates,
            |row, col, _| entries.push((row, col)),
        );
        entries.extend(self.fluxes.pin_pattern());
        if let Some(rates) = &self.initial_charge_rates {
            for (index, &branch) in rates.branches.iter().enumerate() {
                let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
                let nodes = if let ChargeBranch::Bsim3Nqs { device, .. } =
                    self.basis.charge_branches[index]
                {
                    self.circuit.bsim3v3.devices[device]
                        .periodic_coupling_nodes()
                        .to_vec()
                } else if let ChargeBranch::Bsim4Nqs { device, .. } =
                    self.basis.charge_branches[index]
                {
                    self.circuit.bsim4v8.devices[device]
                        .periodic_coupling_nodes()
                        .to_vec()
                } else {
                    vec![pos, neg]
                };
                for node in nodes {
                    if node != 0 {
                        entries.push((self.num_nodes() + branch - 1, node - 1));
                    }
                }
            }
        }
        entries
    }

    pub(super) fn initial_charge_pattern(
        &self,
        matrix: &StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<(usize, usize)>, SimulationError> {
        self.initial_charge_rates.as_ref().map_or_else(
            || Ok(Vec::new()),
            |rates| rates.extra_pattern(matrix, self.num_nodes(), abort),
        )
    }

    pub(super) fn link_initial_charge_pattern(
        &mut self,
        matrix: &StaticMatrix,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if let Some(rates) = &mut self.initial_charge_rates {
            rates.link_pattern(matrix, abort)?;
        }
        Ok(())
    }

    pub(super) fn has_initial_charge_rates(&self) -> bool {
        self.initial_charge_rates.is_some()
    }

    pub(super) fn stamp_initial_charge_constraints(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        solution: &[Value],
        physical_probe: bool,
    ) -> Result<(), SimulationError> {
        let Some(rates) = &self.initial_charge_rates else {
            return Ok(());
        };
        let nodes = self.circuit.num_nodes();
        let mut stamps = Vec::new();
        for device in &self.circuit.bsim3v3.devices {
            device.stamp_shooting_initial_relaxation(
                solution,
                &mut super::super::transient::StaticMatrixChargeStamper { matrix, rhs },
                physical_probe,
            );
        }
        for device in &self.circuit.bsim4v8.devices {
            device.stamp_shooting_initial_relaxation(
                solution,
                &mut super::super::transient::StaticMatrixChargeStamper { matrix, rhs },
                physical_probe,
            );
        }
        for index in 0..self.circuit.capacitors.len() {
            if let Some(linearization) = self
                .circuit
                .capacitors
                .linearize_effective_capacitance(index, solution, 0.0)
            {
                let capacitance = linearization.value;
                if !capacitance.is_finite() || capacitance < 0.0 {
                    return Err(SimulationError::Circuit(format!(
                        "capacitor '{}' has invalid initialization capacitance {capacitance}",
                        self.circuit.capacitors.names[index]
                    )));
                }
                self.circuit.capacitors.effective_capacitances[index] = capacitance;
            }
        }
        let coeff = CompanionCoefficients::for_method(IntegrationMethod::BackwardEuler);
        matrix.with_probe_values(|charge, unused_rhs| {
            self.circuit
                .capacitors
                .stamp_transient_norton_companions(charge, unused_rhs, 1.0, &coeff);
            for (index, expression) in self.circuit.capacitors.value_expressions.iter().enumerate()
            {
                if expression.is_some()
                    && self.circuit.capacitors.ic_branch_indices[index].is_none()
                {
                    self.circuit.capacitors.stamps[index].stamp_direct(
                        charge,
                        self.circuit.capacitors.effective_capacitances[index],
                    );
                }
            }
            for (index, branch) in self.circuit.capacitors.ic_branch_indices.iter().enumerate() {
                if let Some(branch) = branch {
                    let row = nodes + branch - 1;
                    let stamp = &self.circuit.capacitors.stamps[index];
                    let capacitance = if self.circuit.capacitors.value_expression(index).is_some() {
                        self.circuit.capacitors.effective_capacitances[index]
                    } else {
                        self.circuit.capacitors.capacitances[index]
                    };
                    for (node, sign) in [(stamp.pp.row, -1.0), (stamp.nn.row, 1.0)] {
                        if node != 0 {
                            charge.add(row, node - 1, sign * capacitance);
                        }
                    }
                }
            }
            self.circuit.diodes.stamp_charge_companions(
                charge,
                unused_rhs,
                solution,
                &coeff,
                1.0,
                &self.diode_history,
                physical_probe,
            );
            Engine::stamp_bjt_transient_companions(
                super::super::transient::TransientCompanionStamp {
                    circuit: &self.circuit,
                    matrix: charge,
                    rhs: unused_rhs,
                    voltages: solution,
                    coeff: &coeff,
                    dt: 1.0,
                },
                0.0,
                &self.bjt_history,
                &mut self.bjt_snapshot_cache,
                false,
                false,
            )?;
            Engine::stamp_jfet_transient_companions(
                super::super::transient::TransientCompanionStamp {
                    circuit: &self.circuit,
                    matrix: charge,
                    rhs: unused_rhs,
                    voltages: solution,
                    coeff: &coeff,
                    dt: 1.0,
                },
                &self.jfet_history,
                false,
                physical_probe,
            );
            Engine::stamp_vdmos_shooting_companions(
                super::super::transient::TransientCompanionStamp {
                    circuit: &self.circuit,
                    matrix: charge,
                    rhs: unused_rhs,
                    voltages: solution,
                    coeff: &coeff,
                    dt: 1.0,
                },
                &self.vdmos_history,
                physical_probe,
            );
            for device in &self.circuit.mosfets.devices {
                // These storage ports fix all native MOS charge controls.
                // Evaluate their exact shooting values: algebraic roundoff
                // around Vbs=0 must not flip a legacy BSIM charge derivative
                // between the forward- and reverse-body branches.
                device.stamp_shooting_initial_charge(
                    &self.solution_scratch[1..],
                    &mut super::super::transient::StaticMatrixChargeStamper {
                        matrix: charge,
                        rhs: unused_rhs,
                    },
                    true,
                );
            }
            for device in &self.circuit.bsim3v3.devices {
                device.stamp_shooting_initial_charge(
                    solution,
                    &mut super::super::transient::StaticMatrixChargeStamper {
                        matrix: charge,
                        rhs: unused_rhs,
                    },
                    physical_probe,
                );
            }
            for device in &self.circuit.bsim4v8.devices {
                device.stamp_shooting_initial_charge(
                    solution,
                    &mut super::super::transient::StaticMatrixChargeStamper {
                        matrix: charge,
                        rhs: unused_rhs,
                    },
                    physical_probe,
                );
            }
            rates.project(charge.values_mut(), &self.circuit, rhs, &mut stamps)
        })?;
        for (row, col, value) in stamps {
            matrix.add(row, col, value);
        }
        for (index, &branch) in rates.branches.iter().enumerate() {
            let row = nodes + branch - 1;
            if let ChargeBranch::Bsim3Nqs { device, .. } = self.basis.charge_branches[index] {
                let device = &self.circuit.bsim3v3.devices[device];
                let target = device.shooting_nqs_state(&self.solution_scratch[1..]).0;
                let (current, derivatives) = device.shooting_nqs_state(solution);
                rhs[row] = target - current;
                for (node, derivative) in device
                    .periodic_coupling_nodes()
                    .into_iter()
                    .zip(derivatives)
                {
                    if node != 0 {
                        matrix.add(row, node - 1, derivative);
                        rhs[row] += derivative * solution[node - 1];
                    }
                }
                continue;
            }
            if let ChargeBranch::Bsim4Nqs { device, .. } = self.basis.charge_branches[index] {
                let device = &self.circuit.bsim4v8.devices[device];
                let target = device.shooting_nqs_state(&self.solution_scratch[1..]).0;
                let (current, derivatives) = device.shooting_nqs_state(solution);
                rhs[row] = target - current;
                for (node, derivative) in device
                    .periodic_coupling_nodes()
                    .into_iter()
                    .zip(derivatives)
                {
                    if node != 0 {
                        matrix.add(row, node - 1, derivative);
                        rhs[row] += derivative * solution[node - 1];
                    }
                }
                continue;
            }
            let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
            for (node, sign) in [(pos, 1.0), (neg, -1.0)] {
                if node != 0 {
                    matrix.add(row, node - 1, sign);
                }
            }
            rhs[row] = self.solution_scratch[pos] - self.solution_scratch[neg];
        }
        for (index, branch) in self.circuit.capacitors.ic_branch_indices.iter().enumerate() {
            if let Some(branch) = branch {
                let row = nodes + branch - 1;
                let stamp = &self.circuit.capacitors.stamps[index];
                matrix.add(row, row, 1.0);
                for (node, sign) in [(stamp.pp.row, 1.0), (stamp.nn.row, -1.0)] {
                    if node != 0 {
                        matrix.add(node - 1, row, sign);
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn has_initial_flux_rates(&self) -> bool {
        self.initial_flux_rates.is_some()
    }

    pub(super) fn stamp_initial_inductor_constraints(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
    ) -> Result<(), SimulationError> {
        self.basis.currents.initial_matrix(
            &self.circuit,
            self.initial_flux_rates,
            |row, col, weight| matrix.add(row, col, weight),
        );
        for (row, index) in self
            .basis
            .currents
            .current_rows(&self.circuit, self.initial_flux_rates)
        {
            rhs[row] = self.inductors.i_prev[index];
        }
        self.basis.currents.initial_rate_rhs(
            &self.circuit,
            self.initial_flux_rates,
            &self.current_balance,
            |row, value| rhs[row] = value,
        )?;
        self.fluxes.stamp_pins(matrix, rhs);
        Ok(())
    }

    pub(super) fn is_initial_current_row(&self, row: usize) -> bool {
        self.fluxes.is_pin(row)
            || self
                .basis
                .currents
                .is_current_row(&self.circuit, row, self.initial_flux_rates)
            || self.initial_charge_rates.as_ref().is_some_and(|rates| {
                rates.branches.iter().enumerate().any(|(index, &branch)| {
                    row == self.num_nodes() + branch - 1 && self.is_current_coordinate(index)
                })
            })
            || self
                .voltage_sources
                .branch_indices
                .iter()
                .enumerate()
                .any(|(index, &branch)| {
                    row == self.num_nodes() + branch - 1
                        && [
                            self.voltage_sources.node_pos[index],
                            self.voltage_sources.node_neg[index],
                        ]
                        .into_iter()
                        .any(|node| self.basis.node_units[node] == CoordinateUnit::Current)
                })
    }

    pub(super) fn is_initial_charge_row(&self, row: usize) -> bool {
        self.initial_charge_rates.as_ref().is_some_and(|rates| {
            rates.branches.iter().enumerate().any(|(index, &branch)| {
                row == self.num_nodes() + branch - 1 && self.is_charge_coordinate(index)
            })
        })
    }

    pub(super) fn has_prescribed_winding(&self) -> bool {
        !self.current_source_rates.is_empty()
    }

    pub(super) fn initialize_prescribed_currents(&mut self) -> Result<(), SimulationError> {
        if !self.current_source_rates.is_empty() || self.basis.descriptor.is_some() {
            self.set_state(&self.extract_state())?;
        }
        Ok(())
    }

    pub(super) fn ensure_regular_prescribed_currents(
        &self,
        period: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if let Some(descriptor) = &self.basis.descriptor {
            return descriptor.ensure_regular_forcing(&self.circuit, period, abort);
        }
        self.basis
            .currents
            .ensure_regular_forcing(&self.circuit.current_sources, period)
    }

    pub(in crate::engine) fn prepare_prescribed_forcing(
        &mut self,
        time: Value,
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if let Some(descriptor) = &mut self.basis.descriptor {
            descriptor.prepare_forcing(
                &self.circuit,
                [
                    time,
                    self.current_source_times[0],
                    self.current_source_times[1],
                ],
                abort,
            )?;
        }
        Ok(())
    }

    pub(super) fn stamp_prescribed_current_correction(
        &mut self,
        rhs: &mut [Value],
        step: PssCompanionStep<'_>,
    ) -> Result<(), SimulationError> {
        if !self.current_source_rates.is_empty() {
            if let Some(descriptor) = &self.basis.descriptor {
                descriptor.source_companion(
                    &self.circuit,
                    &mut self.current_source_rates,
                    &mut self.current_source_offsets,
                    self.current_source_times,
                    step,
                )?;
            } else {
                self.basis.currents.source_companion(
                    &self.circuit.current_sources,
                    &mut self.current_balance,
                    &mut self.current_source_rates,
                    &mut self.current_source_offsets,
                    self.current_source_times,
                    step,
                )?;
            }
            self.basis.currents.add_flux_rhs(
                &self.circuit,
                |index| {
                    self.current_source_rates[index]
                        - step.coeff.inductor_charge_derivative_correction(
                            1.0,
                            step.dt,
                            self.current_source_offsets[0][index],
                            self.current_source_offsets[1][index],
                            self.current_source_offsets[2][index],
                        )
                },
                rhs,
            )?;
        }
        Ok(())
    }

    pub(super) fn accept_source_time(&mut self, time: Value) {
        self.current_source_times = [time, self.current_source_times[0]];
    }

    pub(super) fn begin_period_rounding(&mut self, affine: bool) {
        self.period_rounding.clear();
        if affine {
            // Freezing a floating plate adds its voltage to another bias.
            // Read back the start that actually went into the companion.
            let voltages = self.basis.charge_branches.iter().map(|branch| {
                let ChargeBranch::Capacitor(index) = *branch else {
                    return None;
                };
                Some(self.circuit.capacitors.v_prev[index])
            });
            let currents = self
                .basis
                .currents
                .representatives
                .iter()
                .map(|&index| Some(self.circuit.inductors.i_prev[index]));
            for value in voltages.chain(currents) {
                let Some(start) = value else {
                    self.period_rounding.clear();
                    return;
                };
                self.period_rounding.push(PeriodRounding {
                    start,
                    ..PeriodRounding::default()
                });
            }
        }
    }

    pub(super) fn period_roundoff(&self) -> impl Fn(usize, Value) -> Value + Sync + '_ {
        let errors = &self.period_rounding;
        move |index, requested| {
            errors
                .get(index)
                .map_or(0., |r| (requested - r.start) + r.total)
        }
    }

    /// Take what `state` leaves open of the phases and charges that nothing
    /// answers as their gaps on this grid, and whether it left any open.
    pub(super) fn take_gaps(&mut self, state: &ShootingState, config: &PssConfig) -> bool {
        let phases = self.phases.take_gaps(state, config);
        self.kept_charges.take_gaps(state, config) || phases
    }

    pub(super) fn compute_period_residual(&self, state: &mut ShootingState) {
        state.compute_residual();
        for ((residual, &end), rounding) in state
            .residual
            .iter_mut()
            .zip(&state.x_t)
            .zip(&self.period_rounding)
        {
            *residual = (end - rounding.start) + rounding.total;
        }
    }

    /// A capacitor can hold nearly the full supply while its other plate
    /// carries a small signal. A correction small relative to the stored
    /// voltage can still exceed the signal. Stop at the spacing of the two
    /// potentials if their difference cannot represent a smaller update.
    pub(super) fn plate_correction_resolved(
        &self,
        waveform: &TransientResult,
        correction: &[Value],
        config: &PssConfig,
    ) -> bool {
        if self.period_rounding.is_empty() {
            return true;
        }
        self.basis.charge_branches.iter().enumerate().all(|(i, _)| {
            let (p, n) = self.basis.voltage_nodes(&self.circuit, i);
            if p == 0 || n == 0 {
                return true;
            }
            let p = waveform.voltages[p - 1][0].abs();
            let n = waveform.voltages[n - 1][0].abs();
            let tolerance = config.abstol + config.tolerance * p.min(n);
            correction[i].abs() <= tolerance.max(4. * Value::EPSILON * p.max(n))
        })
    }

    pub(super) fn accept_period_rounding(&mut self, coeff: &CompanionCoefficients) {
        for rounding in &mut self.period_rounding {
            // Gear's divided difference also reads the previous increment.
            let ratio = coeff.coeff_v_n_minus_1 / coeff.coeff_g;
            rounding.previous = rounding.trial - ratio * rounding.previous;
            rounding.total += rounding.previous;
        }
    }

    fn capture_period_rounding(&mut self, iterate: &[Value], correction: &[Value]) {
        if self.period_rounding.is_empty() {
            return;
        }
        let at = |node| {
            if node == 0 {
                (0., 0.)
            } else {
                (iterate[node - 1], correction[node - 1])
            }
        };
        let (voltages, currents) = self
            .period_rounding
            .split_at_mut(self.basis.charge_branches.len());
        for (r, branch) in voltages.iter_mut().zip(&self.basis.charge_branches) {
            if let ChargeBranch::Capacitor(index) = *branch {
                let stamp = &self.circuit.capacitors.stamps[index];
                let (p, dp) = at(stamp.pp.row);
                let (n, dn) = at(stamp.nn.row);
                let accepted = (p + dp) - (n + dn);
                r.trial = ((p - n) - accepted) + (dp - dn);
            }
        }
        for (r, &index) in currents
            .iter_mut()
            .zip(&self.basis.currents.representatives)
        {
            let (i, di) =
                at(self.circuit.num_nodes() + self.circuit.inductors.branch_indices[index]);
            r.trial = (i - (i + di)) + di;
        }
    }

    pub(super) fn capture_capacitor_trial_currents(
        &mut self,
        iterate: &[Value],
        correction: &[Value],
        step: PssCompanionStep<'_>,
    ) {
        self.capture_period_rounding(iterate, correction);
        let caps = &self.circuit.capacitors;
        let voltage = |values: &[Value], node| if node == 0 { 0.0 } else { values[node - 1] };
        for (index, stamp) in caps.stamps.iter().enumerate() {
            // Expression companions are stamped and physically re-evaluated
            // with the nonlinear network, not reconstructed as constant C*dV.
            if caps.value_expression(index).is_some() {
                continue;
            }
            self.capacitor_trial_currents[index] = if let Some(branch) =
                caps.ic_branch_indices[index]
                && self.charge_source_rates.is_empty()
            {
                let row = self.circuit.num_nodes() + branch - 1;
                iterate[row] + correction[row]
            } else {
                let present = self.capacitor_companion_current(
                    index,
                    voltage(iterate, stamp.pp.row) - voltage(iterate, stamp.nn.row),
                    step,
                );
                step.coeff
                    .capacitor_geq(caps.capacitances[index], step.dt)
                    .mul_add(
                        voltage(correction, stamp.pp.row) - voltage(correction, stamp.nn.row),
                        present,
                    )
            };
        }
    }

    fn capacitor_companion_current(
        &self,
        index: usize,
        present: Value,
        step: PssCompanionStep<'_>,
    ) -> Value {
        let caps = &self.circuit.capacitors;
        let samples = [present, caps.v_prev[index], caps.v_prev_prev[index]];
        let free = if self.charge_source_rates.is_empty() {
            samples
        } else {
            std::array::from_fn(|history| {
                samples[history] - self.charge_source_offsets[history][index]
            })
        };
        let current = step.coeff.capacitor_current(
            caps.capacitances[index],
            step.dt,
            free[0],
            free[1],
            free[2],
            caps.i_prev[index],
        );
        if self.charge_source_rates.is_empty() {
            current
        } else {
            caps.capacitances[index].mul_add(self.charge_source_rates[index], current)
        }
    }

    pub(super) fn stamp_capacitor_correction(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        iterate: &[Value],
        step: PssCompanionStep<'_>,
    ) {
        let voltage = |node| if node == 0 { 0.0 } else { iterate[node - 1] };
        self.circuit
            .capacitors
            .stamp_norton_correction_with_current(matrix, rhs, step.dt, step.coeff, |index| {
                let stamp = &self.circuit.capacitors.stamps[index];
                self.capacitor_companion_current(
                    index,
                    voltage(stamp.pp.row) - voltage(stamp.nn.row),
                    step,
                )
            });
        if !self.charge_source_rates.is_empty() {
            for (index, branch) in self.circuit.capacitors.ic_branch_indices.iter().enumerate() {
                if let Some(branch) = branch {
                    let row = self.num_nodes() + branch - 1;
                    let diagonal = matrix.get_index(row, row).unwrap();
                    let scale = matrix.values_mut()[diagonal.offset()];
                    let stamp = &self.circuit.capacitors.stamps[index];
                    rhs[row] = scale
                        * (self.capacitor_companion_current(
                            index,
                            voltage(stamp.pp.row) - voltage(stamp.nn.row),
                            step,
                        ) - iterate[row]);
                }
            }
        }
    }

    pub(super) fn stamp_charge_forcing(
        &mut self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        step: PssCompanionStep<'_>,
        norton: bool,
    ) -> Result<(), SimulationError> {
        if self.charge_source_rates.is_empty() {
            return Ok(());
        }
        self.basis.descriptor.as_ref().unwrap().charge_companion(
            &self.circuit,
            &mut self.charge_source_rates,
            &mut self.charge_source_offsets,
            self.current_source_times,
            step,
        )?;
        for (index, stamp) in self.circuit.capacitors.stamps.iter().enumerate() {
            let cap = self.circuit.capacitors.capacitances[index];
            let difference = step.coeff.capacitor_current(
                cap,
                step.dt,
                self.charge_source_offsets[0][index],
                self.charge_source_offsets[1][index],
                self.charge_source_offsets[2][index],
                0.0,
            );
            let correction = cap.mul_add(self.charge_source_rates[index], -difference);
            if !correction.is_finite() {
                return Err(SimulationError::Circuit(
                    "PSS prescribed charge correction is non-finite".to_owned(),
                ));
            }
            if let Some(branch) = self.circuit.capacitors.ic_branch_indices[index] {
                if !norton {
                    let row = self.num_nodes() + branch - 1;
                    let diagonal = matrix.get_index(row, row).unwrap();
                    let scale = matrix.values_mut()[diagonal.offset()];
                    rhs[row] += scale * correction;
                }
            } else if norton {
                if stamp.pp.row != 0 {
                    rhs[stamp.pp.row - 1] -= correction;
                }
                if stamp.nn.row != 0 {
                    rhs[stamp.nn.row - 1] += correction;
                }
            }
        }
        Ok(())
    }

    pub(super) fn capacitor_current_residuals<'a>(
        &'a self,
        solution: &'a [Value],
    ) -> impl Iterator<Item = (Value, Value)> + 'a {
        let nodes = self.num_nodes();
        self.circuit
            .capacitors
            .ic_branch_indices
            .iter()
            .enumerate()
            .filter_map(move |(index, branch)| {
                branch
                    .filter(|_| {
                        !self.charge_source_rates.is_empty()
                            || self.circuit.capacitors.value_expression(index).is_some()
                    })
                    .map(|branch| {
                        (
                            solution[nodes + branch - 1],
                            self.capacitor_trial_currents[index],
                        )
                    })
            })
    }

    pub(super) fn capture_inductor_trial_offsets(
        &mut self,
        iterate: &[Value],
        correction: &[Value],
    ) {
        for (index, &branch) in self.circuit.inductors.branch_indices.iter().enumerate() {
            let row = self.circuit.num_nodes() + branch - 1;
            let samples = [
                iterate[row],
                self.circuit.inductors.i_prev[index],
                self.circuit.inductors.i_prev_prev[index],
            ];
            let [present, previous, older] = if self.current_source_rates.is_empty() {
                samples
            } else {
                self.basis.currents.free_current_samples(
                    branch,
                    samples,
                    &self.current_source_offsets,
                )
            };
            self.inductor_trial_offsets[index] =
                [(present - previous) + correction[row], older - previous];
        }
    }

    /// Evaluate winding equations from flux differences, sharing TRAN's
    /// cancellation-resistant residual and the affine forcing stamped by PSS.
    /// The caller has just stamped this same trial, so the forcing workspace
    /// contains its prescribed current samples and analytic rates.
    pub(super) fn stabilize_inductor_correction_rhs(
        &self,
        rhs: &mut [Value],
        iterate: &[Value],
        step: PssCompanionStep<'_>,
        trial: bool,
    ) -> Result<(), SimulationError> {
        self.circuit
            .stabilize_inductor_transient_correction_rhs_with_current_map(
                rhs,
                iterate,
                step.dt,
                step.coeff,
                |branch, samples| {
                    let branch = branch - self.circuit.num_nodes();
                    if trial {
                        let index = self.basis.currents.winding_index(branch);
                        let [present, older] = self.inductor_trial_offsets[index];
                        [present, 0.0, older]
                    } else {
                        let [present, previous, older] = if self.current_source_rates.is_empty() {
                            samples
                        } else {
                            self.basis.currents.free_current_samples(
                                branch,
                                samples,
                                &self.current_source_offsets,
                            )
                        };
                        // Use the same origin in the Newton residual and
                        // its trial certificate. Multiplying absolute
                        // currents by L before differencing would restore
                        // the flux-rounding error on every iteration.
                        [present - previous, 0.0, older - previous]
                    }
                },
            );
        if !self.current_source_rates.is_empty() {
            self.basis.currents.add_flux_rhs(
                &self.circuit,
                |index| self.current_source_rates[index],
                rhs,
            )?;
        }
        Ok(())
    }

    /// Apply the transpose of the instantaneous physical state observation
    /// to the oscillator's adjoint. Return false for bases with additional
    /// rate coordinates that require their own derivative law.
    pub(in crate::engine) fn physical_observation_transpose(
        &self,
        weights: &[Value],
        linearize_at: &[Value],
        rhs: &mut [Value],
    ) -> bool {
        if weights.len() != self.physical_state_dimension() {
            return false;
        }
        rhs.fill(0.0);
        let mut add = |node: usize, weight| {
            if node != 0 {
                rhs[node - 1] += weight;
            }
        };
        for (index, branch) in self.basis.charge_branches.iter().enumerate() {
            let weight = weights[index];
            match *branch {
                ChargeBranch::Bsim3Nqs { device, .. } => {
                    let model = &self.circuit.bsim3v3.devices[device];
                    let (_, derivatives) = model.shooting_nqs_state(linearize_at);
                    for (node, derivative) in
                        model.periodic_coupling_nodes().into_iter().zip(derivatives)
                    {
                        add(node, weight * derivative);
                    }
                }
                ChargeBranch::Bsim4Nqs { device, .. } => {
                    let model = &self.circuit.bsim4v8.devices[device];
                    let (_, derivatives) = model.shooting_nqs_state(linearize_at);
                    for (node, derivative) in
                        model.periodic_coupling_nodes().into_iter().zip(derivatives)
                    {
                        add(node, weight * derivative);
                    }
                }
                _ => {
                    let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
                    add(pos, weight);
                    add(neg, -weight);
                }
            }
        }
        for (&index, &weight) in self
            .basis
            .currents
            .representatives
            .iter()
            .zip(&weights[self.basis.charge_branches.len()..])
        {
            add(
                self.num_nodes() + self.inductors.branch_indices[index],
                weight,
            );
        }
        true
    }

    /// Map an MNA solution perturbation into independent coordinates while
    /// holding expression integrals fixed. Oscillator noise separately projects
    /// their instantaneous input derivatives into the integral-rate coordinates.
    pub(in crate::engine) fn project_perturbation<'a>(
        &'a self,
        solution: &'a [Value],
        linearize_at: &'a [Value],
    ) -> impl Iterator<Item = Value> + 'a {
        self.project_physical_coordinates(solution, Some(linearize_at))
            .chain(std::iter::repeat_n(0.0, self.integral_probe_scales.len()))
            .chain(self.fluxes.extract(solution))
            .chain(std::iter::repeat_n(0.0, self.delay_basis.dimension()))
    }

    fn project_physical_coordinates<'a>(
        &'a self,
        solution: &'a [Value],
        linearize_at: Option<&'a [Value]>,
    ) -> impl Iterator<Item = Value> + 'a {
        let voltage = move |node| if node == 0 { 0.0 } else { solution[node - 1] };
        (0..self.basis.charge_branches.len())
            .map(move |index| {
                if let ChargeBranch::Bsim3Nqs { device, .. } = self.basis.charge_branches[index] {
                    let device = &self.circuit.bsim3v3.devices[device];
                    let Some(linearize_at) = linearize_at else {
                        return device.shooting_nqs_state(solution).0;
                    };
                    let (_, derivatives) = device.shooting_nqs_state(linearize_at);
                    return device
                        .periodic_coupling_nodes()
                        .into_iter()
                        .zip(derivatives)
                        .map(|(node, derivative)| voltage(node) * derivative)
                        .sum();
                }
                if let ChargeBranch::Bsim4Nqs { device, .. } = self.basis.charge_branches[index] {
                    let device = &self.circuit.bsim4v8.devices[device];
                    let Some(linearize_at) = linearize_at else {
                        return device.shooting_nqs_state(solution).0;
                    };
                    let (_, derivatives) = device.shooting_nqs_state(linearize_at);
                    return device
                        .periodic_coupling_nodes()
                        .into_iter()
                        .zip(derivatives)
                        .map(|(node, derivative)| voltage(node) * derivative)
                        .sum();
                }
                let (pos, neg) = self.basis.voltage_nodes(&self.circuit, index);
                voltage(pos) - voltage(neg)
            })
            .chain(
                self.basis
                    .currents
                    .representatives
                    .iter()
                    .map(move |&index| {
                        solution[self.num_nodes() + self.inductors.branch_indices[index] - 1]
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_observation_transpose_matches_direct_differential_and_current_projections() {
        let netlist =
            Netlist::parse("PPV transpose\nC1 a b 1u\nC2 b 0 2u\nL1 a 0 3u\nR1 a b 100\n.end\n")
                .unwrap();
        let engine = Engine::default();
        let circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        let size = circuit.matrix_size();
        let state = vec![0.0; size];
        let weights = [1.25, -0.5, 3.0];
        let mut rhs = vec![Value::NAN; size];
        assert!(circuit.physical_observation_transpose(&weights, &state, &mut rhs));
        for row in 0..size {
            let mut direction = vec![0.0; size];
            direction[row] = 1.0;
            let expected: Value = circuit
                .project_perturbation(&direction, &state)
                .zip(weights)
                .map(|(a, b)| a * b)
                .sum();
            assert_eq!(rhs[row], expected);
        }
    }

    #[test]
    fn bjt_initialization_failure_preserves_shooting_and_bias_state() {
        let netlist = Netlist::parse("PSS BJT allocation\nVc c 0 1\nR1 b 0 1k\nC1 b 0 1p\nL1 c x 1u\nR2 x 0 1k\nQ1 c b 0 vm\n.model vm NPN(LEVEL=4 CJE=10p CJC=20p RCX=0 RCI=0 RBX=0 RBI=0 RBP=0 TF=0 TR=0)\n.end\n").unwrap();
        let engine = Engine::default();
        let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
        let initial = vec![0.1; circuit.state_dimension()];
        circuit.set_state(&initial).unwrap();
        let before = format!("{circuit:?}");
        let changed = vec![0.2; circuit.state_dimension()];
        let bias = vec![0.0; circuit.matrix_size()];
        let reservations = BjtTransientHistory::lane_reservations();
        assert!(reservations > 1);
        for count in 0..reservations {
            let error = BjtTransientHistory::with_allocation_failure_after(count, || {
                circuit.set_state(&changed)
            })
            .unwrap_err();
            assert!(matches!(
                error,
                SimulationError::Allocation {
                    object: "BJT state initialization",
                    ..
                }
            ));
            assert_eq!(format!("{circuit:?}"), before);
            let error = BjtTransientHistory::with_allocation_failure_after(count, || {
                circuit.seed_charge_history(&bias)
            })
            .unwrap_err();
            assert!(matches!(
                error,
                SimulationError::Allocation {
                    object: "BJT state initialization",
                    ..
                }
            ));
            assert_eq!(format!("{circuit:?}"), before);
        }
        circuit.set_state(&changed).unwrap();
        circuit.set_state(&initial).unwrap();
        assert_eq!(circuit.extract_state(), initial);
        circuit.seed_charge_history(&bias).unwrap();
    }

    #[test]
    fn bsim3_nqs_state_preserves_charge_with_algebraic_terminal_motion() {
        let engine = Engine::default();
        for (kind, polarity) in [("NMOS", 1.0), ("PMOS", -1.0)] {
            let netlist = Netlist::parse(&format!(
                "NQS stored coordinate\nVDD supply 0 {}\nVIN in 0 {}\nRD supply d 500\nRG in g 100\nRS s 0 10\nM1 d g s 0 mm L=.18u W=10u M=2\n.model mm {kind}(LEVEL=49 VTH0={} CAPMOD=2 NQSMOD=1 CGDO=0 CGSO=0 CGBO=0 CF=0 CGDL=0 CGSL=0 CJ=0 CJSW=0 CJSWG=0)\n.end\n",
                polarity * 1.8, polarity * 0.7, polarity * 0.4,
            )).unwrap();
            let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
            assert_eq!(circuit.state_dimension(), 1);
            let device = &circuit.bsim3v3.devices[0];
            let nodes = device.periodic_coupling_nodes();
            let mut seed = vec![0.0; circuit.matrix_size()];
            for (node, voltage) in nodes.into_iter().zip([1.2, 0.72, 0.01, 0.0, 1e-6]) {
                if node != 0 {
                    seed[node - 1] = polarity * voltage;
                }
            }
            circuit.seed_charge_history(&seed).unwrap();
            let state = circuit.extract_state();
            let mut direction = vec![0.0; seed.len()];
            for (node, value) in nodes.into_iter().zip([0.3, -0.2, 0.1, 0.0, 1e-5]) {
                if node != 0 {
                    direction[node - 1] = value;
                }
            }
            let projected = circuit
                .project_perturbation(&direction, &seed)
                .next()
                .unwrap();
            let mut rhs = vec![0.0; direction.len()];
            assert!(circuit.physical_observation_transpose(&[1.0], &seed, &mut rhs));
            let transpose: Value = rhs.iter().zip(&direction).map(|(x, y)| x * y).sum();
            assert!((transpose - projected).abs() < 1e-12 * projected.abs().max(1e-10));
            let h = 1e-5;
            let shifted = |sign: Value| {
                seed.iter()
                    .zip(&direction)
                    .map(|(&value, &delta)| value + sign * h * delta)
                    .collect::<Vec<_>>()
            };
            let device = &circuit.bsim3v3.devices[0];
            let fd = (device.shooting_nqs_state(&shifted(1.0)).0
                - device.shooting_nqs_state(&shifted(-1.0)).0)
                / (2.0 * h);
            assert!((projected - fd).abs() < 1e-8 * projected.abs().max(1e-8));
            assert_eq!(circuit.perturbation_scale(0, 0.0, 1e-6, 1e-8), 10.0);
            assert_eq!(
                circuit.solution_abstol(nodes[4] - 1, 1e-6, 1e-12, 1e-14),
                1e-14 / 1e-9
            );
            circuit.set_state(&state).unwrap();
            let solution = engine
                .pss_initial_node_solution(&mut circuit, &NoAbort)
                .unwrap();
            assert!(
                (solution[nodes[0] - 1] - seed[nodes[0] - 1]).abs() > 0.01,
                "drain voltage must remain algebraic"
            );
            assert!(
                (circuit.extract_state()[0] - state[0]).abs() < 1e-12,
                "initial consistency must preserve stored charge"
            );
        }
    }

    #[test]
    fn vcvs_constraints_restore_differential_cascaded_charge_states() {
        let engine = Engine::default();
        for gain in [0.0, 2.0, -0.25, 1e-12] {
            for reversed in [false, true] {
                let control = if reversed { "b a" } else { "a b" };
                let deck = Netlist::parse(&format!(
                    "Differential controlled charge\nVa a 0 2\nRb b 0 1k\nVc c 0 3\nE1 d c {control} {gain:e}\nE2 e 0 d c -2\nC1 a b 1u\nC2 d c 2u\nC3 e 0 3u\nC4 d e 4u\n.end\n"
                )).unwrap();
                let mut circuit =
                    PssCircuit::new(Engine::default().build_circuit(&deck).unwrap()).unwrap();
                assert_eq!(circuit.basis.names(&circuit), ["C:C1"]);
                for voltage in [-0.5, 0.75] {
                    circuit.set_state(&[voltage]).unwrap();
                    let output = if reversed {
                        -gain * voltage
                    } else {
                        gain * voltage
                    };
                    for (&actual, expected) in circuit.capacitors.v_prev.iter().zip([
                        voltage,
                        output,
                        -2.0 * output,
                        3.0 + 3.0 * output,
                    ]) {
                        assert!((actual - expected).abs() <= 2e-15 * expected.abs().max(1.0));
                    }
                    assert!((circuit.extract_state()[0] - voltage).abs() < 1e-15);
                    let solution = engine
                        .pss_initial_node_solution(&mut circuit, &crate::abort_signal::NoAbort)
                        .unwrap();
                    let rate = (2.0 - voltage) / (1e3 * 1e-6) * if reversed { -gain } else { gain };
                    for (index, expected) in [-14e-6 * rate, 18e-6 * rate].into_iter().enumerate() {
                        let current =
                            solution[circuit.num_nodes() + circuit.vcvs.branch_indices[index] - 1];
                        assert!(
                            (current - expected).abs() < 2e-12 * expected.abs().max(1e-6),
                            "gain {gain}, current {current} vs {expected}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn vcvs_initialization_identifies_the_source_without_an_outgoing_derivative() {
        for dialect in [
            crate::config::SpiceDialect::Ngspice,
            crate::config::SpiceDialect::Xyce,
        ] {
            for expression in ["floor(-sin(2*pi*time))", "sqrt(sin(2*pi*time)^2)"] {
                let deck = Netlist::parse(&format!(
                    "Initial source derivative diagnostic\nB1 aux 0 V=1\nRaux aux 0 1\nB2 in 0 V={expression}\nR1 in 0 1\nE1 out 0 in 0 2\nC1 out 0 0.2\n.end\n"
                )).unwrap();
                let engine = Engine::new(
                    super::super::super::SimulationConfig::default().with_spice_dialect(dialect),
                );
                // The descriptor validates supported Taylor programs during
                // construction; legacy operators are diagnosed during the
                // augmented initialization solve. Both must name B2.
                let error = PssCircuit::new(engine.build_circuit(&deck).unwrap())
                    .and_then(|mut circuit| {
                        circuit.set_state(&[])?;
                        engine
                            .pss_initial_node_solution(&mut circuit, &crate::abort_signal::NoAbort)
                    })
                    .unwrap_err();
                let required = if expression.starts_with("floor") {
                    "analytic outgoing derivative"
                } else {
                    "analytic derivative through order 1"
                };
                assert!(
                    matches!(error, SimulationError::Circuit(ref message)
                    if message.contains("source B2") && message.contains(required)),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn vcvs_initialization_retains_ic_capacitor_and_semiconductor_charge_currents() {
        for input in [
            "V1 in 0 SIN(0 0.01 1)",
            "B1 in 0 V=0.01*sin(2*pi*time)",
            "B1 in 0 V=spice_sin(0,0.01,1)",
        ] {
            let deck = Netlist::parse(&format!(
                "Controlled physical initial currents\n{input}\nR1 in 0 1k\nE1 out 0 in 0 2\nC1 out 0 0.2 IC=0\nD1 out 0 DM\nJ1 0 out 0 JM\n.model DM D(IS=0 CJO=0.05 M=0)\n.model JM NJF(CGS=0.07 CGD=0.11)\n.end\n"
            )).unwrap();
            let engine = Engine::new(
                super::super::super::SimulationConfig::default()
                    .with_spice_dialect(crate::config::SpiceDialect::Xyce),
            );
            let mut circuit = PssCircuit::new(engine.build_circuit(&deck).unwrap()).unwrap();
            assert_eq!(circuit.state_dimension(), 0);
            circuit.set_state(&[]).unwrap();
            let solution = engine
                .pss_initial_node_solution(&mut circuit, &crate::abort_signal::NoAbort)
                .unwrap();
            let rate = 0.02 * std::f64::consts::TAU;
            let source = circuit.num_nodes() + circuit.vcvs.branch_indices[0] - 1;
            let capacitor =
                circuit.num_nodes() + circuit.capacitors.ic_branch_indices[0].unwrap() - 1;
            assert!(
                (solution[source] + (0.2 + 0.05 + 0.07 + 0.11) * rate).abs() < 2e-12,
                "{input}: {}",
                solution[source]
            );
            assert!((solution[capacitor] - 0.2 * rate).abs() < 2e-12);
        }
    }

    #[test]
    fn jfet_storage_forest_restores_charge_history_and_removes_redundant_coordinates() {
        for (extra, names) in [
            ("", vec!["J:J1:qgs", "J:J1:qgd"]),
            ("C1 g s 1p\n", vec!["C:C1", "J:J1:qgd"]),
            ("Vgs g s -0.2\n", vec!["J:J1:qgd"]),
            ("Vgs g s -0.2\nVgd g d -0.3\n", Vec::new()),
        ] {
            let netlist = Netlist::parse(&format!(
                "JFET charge forest\nVd d 0 1\nRg g 0 1k\nRs s 0 100\nJ1 d g s jm\n.model jm NJF(CGS=1n CGD=2n)\n{extra}.end\n"
            )).unwrap();
            let engine = Engine::default();
            let mut circuit = PssCircuit::new(engine.build_circuit(&netlist).unwrap()).unwrap();
            assert_eq!(circuit.basis.names(&circuit), names);
            let state = vec![-0.3; names.len()];
            circuit.set_state(&state).unwrap();
            let accepted = circuit.jfet_history.clone();
            for (actual, expected) in circuit.extract_state().iter().zip(&state) {
                assert!((actual - expected).abs() < 1e-15);
            }
            assert_eq!(circuit.clone().jfet_history, accepted);
            circuit.set_state(&vec![-0.7; names.len()]).unwrap();
            circuit.set_state(&state).unwrap();
            assert_eq!(
                circuit.jfet_history, accepted,
                "a prior period/probe cannot leak into a new shooting seed"
            );
        }
    }

    #[test]
    fn jfet_ports_preserve_prescribed_winding_cutsets() {
        let netlist = Netlist::parse(
            "JFET winding cutsets\nI1 0 a SIN(0 1m 1meg)\nL1 a b 1u\nL2 b d 2u\nRg g 0 1k\nJ1 d g 0 jm\n.model jm NJF(CGS=1n CGD=2n)\n.end\n",
        ).unwrap();
        let circuit = PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
        assert_eq!(circuit.basis.names(&circuit), ["J:J1:qgs", "J:J1:qgd"]);
        assert!(circuit.basis.currents.representatives.is_empty());
    }

    #[test]
    fn vbic_thermal_delay_coordinates_preserve_units_and_initial_constraints() {
        for source in ["V1 b 0 0.1", "V1 drive 0 0.1\nE1 b 0 drive 0 1"] {
            let netlist = Netlist::parse(&format!(
                "VBIC physical state basis\n{source}\nVc c 0 1\nQ1 c b 0 vm\n.model vm NPN(LEVEL=4 CJE=10p RCI=0 RBI=0 SELFT=1 RTH=100 CTH=5n TD=400n)\n.end"
            )).unwrap();
            let mut circuit =
                PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
            assert_eq!(
                circuit.state_basis_names(),
                ["Q:Q1:qcth", "Q:Q1:qxf1", "Q:Q1:qxf2"]
            );
            let state = [12.0, 2e-6, 3e-6];
            circuit.set_state(&state).unwrap();
            assert_eq!(circuit.extract_state(), state);
            let perturbation = circuit
                .project_perturbation(
                    &circuit.solution_scratch[1..],
                    &circuit.solution_scratch[1..],
                )
                .collect::<Vec<_>>();
            assert_eq!(perturbation, state);
            assert_eq!(circuit.perturbation_scale(0, 0.0, 1e-6, 1e-8), 1.0);
            assert_eq!(circuit.perturbation_scale(1, 0.0, 1e-6, 1e-8), 1e-6);
            circuit.add_initial_constraints(&NoAbort).unwrap();
            let rows = (circuit.num_nodes()..circuit.matrix_size())
                .filter(|&row| circuit.is_initial_current_row(row))
                .count();
            assert_eq!(
                rows, 2,
                "thermal constraint uses K; both delay constraints use A"
            );
            let history = circuit.bjt_history.clone();
            circuit.set_state(&[8.0, -4e-6, 7e-6]).unwrap();
            assert_ne!(circuit.bjt_history, history);
            circuit.set_state(&state).unwrap();
            assert_eq!(circuit.bjt_history, history);
        }
    }

    #[test]
    fn vbic_storage_forest_removes_constant_charge_and_parallel_coordinates() {
        for (extra, state_names) in [
            ("", vec!["Q:Q1:qbe"]),
            ("C1 b 0 1p\n", vec!["C:C1"]),
            ("Vb b 0 0.1\n", Vec::new()),
        ] {
            let netlist = Netlist::parse(&format!("VBIC state forest\nVc c 0 1\nR1 b 0 1k\nQ1 c b 0 vm\n.model vm NPN(LEVEL=4 CJE=10p CJC=20p CBEO=30p CBCO=40p RCX=0 RCI=0 RBX=0 RBI=0 RBP=0 QCO=1p GAMM=0 TF=0 TR=0)\n{extra}.end\n")).unwrap();
            let mut circuit =
                PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
            assert_eq!(circuit.basis.names(&circuit), state_names);
            let state = vec![0.1; state_names.len()];
            circuit.set_state(&state).unwrap();
            assert_eq!(circuit.extract_state(), state);
            assert_eq!(circuit.clone().bjt_history, circuit.bjt_history);
        }
    }

    #[test]
    fn voltage_forest_reduces_exact_shorts_but_preserves_near_zero_charge() {
        for resistance in [0.0_f64, -0.0, 1e-12, -1e-12] {
            for (first, second) in [("a mid", "mid b"), ("mid a", "b mid")] {
                let netlist = Netlist::parse(&format!(
                    "Shorted charge forest\nV1 a 0 2\nRz1 {first} {resistance:e} AC=0\nRz2 {second} 0\nR1 c 0 1k\nC1 a b 1n\nC2 b c 2n\nC3 a c 3n\nD1 c a dm\n.model dm D(IS=0 CJO=1n M=0)\n.options device zeroresistancetol=1\n.end\n"
                )).unwrap();
                let mut circuit =
                    PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
                let (names, values, first_voltage) = if resistance == 0.0 {
                    (vec!["C:C2"], vec![0.5], 0.0)
                } else {
                    (vec!["C:C1", "C:C2"], vec![0.25, 0.5], 0.25)
                };
                assert_eq!(circuit.basis.names(&circuit), names, "R={resistance}");
                circuit.set_state(&values).unwrap();
                assert_eq!(circuit.extract_state(), values);
                assert_eq!(
                    circuit.capacitors.v_prev,
                    [first_voltage, 0.5, first_voltage + 0.5]
                );
                assert_eq!(circuit.diode_history.vd_prev, [-first_voltage - 0.5]);
                assert!(
                    (circuit.diode_history.qd_prev[0] + (first_voltage + 0.5) * 1e-9).abs() < 1e-24
                );
            }
        }
    }

    #[test]
    fn voltage_forest_preserves_all_charge_branches_in_a_loop() {
        let netlist = Netlist::parse("charge loop\nV1 a 0 2\nR1 b 0 1k\nR2 c 0 1k\nC1 a b 1n\nC2 b c 2n\nC3 a c 3n\nD1 c a dm\n.model dm D(IS=1e-30 CJO=1n M=0)\n.end\n").unwrap();
        let mut circuit =
            PssCircuit::new(Engine::default().build_circuit(&netlist).unwrap()).unwrap();
        assert_eq!(circuit.state_dimension(), 2);
        assert_eq!(circuit.basis.names(&circuit), ["C:C1", "C:C2"]);
        circuit.set_state(&[0.25, -0.5]).unwrap();
        assert_eq!(circuit.capacitors.v_prev, [0.25, -0.5, -0.25]);
        assert_eq!(circuit.diode_history.vd_prev, [0.25]);
        assert!((circuit.diode_history.qd_prev[0] - 0.25e-9).abs() < 1e-24);
        assert_eq!(circuit.extract_state(), [0.25, -0.5]);
        let copy = circuit.clone();
        assert_eq!(copy.diode_history, circuit.diode_history);
        assert_eq!(copy.extract_state(), circuit.extract_state());
    }
}
