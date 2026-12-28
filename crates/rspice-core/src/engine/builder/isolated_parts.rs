//! Ties each part of the circuit that no element connects to ground.
//!
//! [`crate::netlist::isolated_parts`] finds the parts from the deck's wiring.
//! What a card does not say, a module's or a code model's currents for one,
//! it asks of the built circuit here. Each part then gets one tie, see
//! [`crate::circuit::part_ties`], so every analysis solves the part as if one
//! of its nodes were grounded.

use std::collections::{HashMap, HashSet};

use super::*;
use crate::netlist::{CurrentLinks, CurrentReadings};

/// The parts of the walk over the deck's DC paths that a tie changes, and the
/// nodes it has yet to warn about.
pub(super) struct DcComponents {
    pub(super) components: Vec<Vec<String>>,
    pub(super) is_certain: Vec<bool>,
    pub(super) has_module_terminal: Vec<bool>,
    /// The nodes to report as lacking a DC path to ground.
    pub(super) unreported: Vec<String>,
}

impl DcComponents {
    /// Take out the component `node` is in, which now has a path to a fixed
    /// voltage. The part's other components, behind a capacitor for one, stay
    /// as they would with `node` grounded.
    fn settle(&mut self, node: &str, circuit: &mut CircuitData) {
        let holds = |nodes: &[String]| nodes.iter().any(|name| name.eq_ignore_ascii_case(node));
        if let Some(index) = self.components.iter().position(|nodes| holds(nodes)) {
            let settled: HashSet<String> = self.components.remove(index).into_iter().collect();
            self.is_certain.remove(index);
            self.has_module_terminal.remove(index);
            self.unreported.retain(|name| !settled.contains(name));
            circuit
                .no_dc_path_nodes
                .retain(|name| !settled.contains(name));
        }
        if let Some(components) = &mut circuit.ic_solve_unset_components {
            components.retain(|nodes| !holds(nodes));
        }
    }

    pub(super) fn report(&self, engine: &Engine) {
        for node in &self.unreported {
            let warning = format!("Voltage Node ({node}) does not have a DC path to ground");
            if engine.first_wiring_warning(&warning) {
                log::warn!("{warning}");
            }
        }
    }
}

impl Engine {
    /// Tie every part of `elements` that no element connects to ground to its
    /// reference node's `.ic` level, or to 0 V.
    pub(super) fn tie_isolated_parts(
        &self,
        netlist: &Netlist,
        elements: &[Element],
        reference: Option<&str>,
        circuit: &mut CircuitData,
        dc: &mut DcComponents,
        modules: &InstanceModules,
    ) {
        // Each of these puts an element from every node to ground.
        let shunted = circuit.global_shunt_conductance != 0.0
            || self
                .config
                .cshunt
                .is_some_and(|value| value.is_finite() && value > 0.0);
        // The walk over DC paths, done before, has a component for each part
        // unless one of these hides it.
        let ground_missing =
            reference.is_none() && !elements.iter().any(ground_reference::names_ground);
        if shunted || dc.components.is_empty() && !ground_missing && !may_differ_from_dc(elements) {
            return;
        }
        let parts = {
            let readings = BuiltReadings::of(circuit, elements, modules);
            crate::netlist::isolated_parts(elements, reference, &readings)
        };
        if parts.is_empty() {
            return;
        }
        let levels: HashMap<usize, Value> = self
            .collect_initial_condition_hints(netlist, circuit)
            .into_iter()
            .filter(|condition| condition.negative == 0)
            .map(|condition| (condition.positive, condition.voltage))
            .collect();
        for mut part in parts {
            let Some(node) = circuit
                .get_node_by_name(&part.reference)
                .map(|node| deck_node(circuit, node))
                .filter(|&node| node != 0)
            else {
                continue;
            };
            let level = levels.get(&node).copied().unwrap_or(0.0);
            dc.settle(&part.reference, circuit);
            if let Some(name) = circuit.node_name_by_id(node) {
                part.reference = name.to_ascii_uppercase();
            }
            part.nodes.retain(|name| {
                circuit
                    .get_node_by_name(name)
                    .is_some_and(|node| !circuit.terminal_probe_nodes.contains_key(&node))
            });
            if !model_policy::topology_already_reported() {
                let notice = part.notice(level);
                if self.first_wiring_warning(&notice) {
                    log::warn!("{notice}");
                }
            }
            circuit.tie_part(node, &part.reference, level);
        }
    }
}

/// Whether the walk over DC paths can call a part grounded that no current
/// connects to ground: it joins the two ends of a line, every port of an
/// N-port, and a transistor's temperature to its currents.
fn may_differ_from_dc(elements: &[Element]) -> bool {
    elements.iter().any(|element| {
        matches!(
            element.kind,
            ElementKind::TransmissionLine { .. } | ElementKind::NPort { .. }
        ) || matches!(element.kind, ElementKind::Bjt { .. }) && element.nodes.len() > 4
    })
}

/// The deck's node behind the private side of an inserted current meter.
fn deck_node(circuit: &CircuitData, mut node: usize) -> usize {
    while let Some(&external) = circuit.terminal_probe_nodes.get(&node) {
        node = external;
    }
    node
}

/// The compiled module each Verilog-A instance was built from, by the
/// instance's name in lower case.
#[cfg(feature = "veriloga")]
pub(super) type InstanceModules = HashMap<String, std::sync::Arc<rspice_veriloga::CompiledModel>>;
#[cfg(not(feature = "veriloga"))]
pub(super) type InstanceModules = HashMap<String, ()>;

/// A device of the built circuit whose card does not say where its currents
/// go.
enum Built<'a> {
    Transistor(&'a crate::device::Bjt),
    NPort(&'a crate::device::nport::NPort),
    CoupledLine(&'a crate::device::CoupledTransmissionLine),
    CodeModel(&'a crate::xspice::XspiceInstance),
    #[cfg(feature = "veriloga-builtins-base")]
    Generated(&'a crate::device::veriloga_builtins::BuiltinVerilogAInstance),
    #[cfg(feature = "veriloga")]
    Module(&'a crate::device::veriloga::VerilogADevice),
}

/// The readings of a built circuit.
struct BuiltReadings<'a> {
    circuit: &'a CircuitData,
    /// By node, from 1.
    names: Vec<String>,
    /// By card name in lower case.
    devices: HashMap<String, Built<'a>>,
    /// The code models no card names: the converters the build inserted.
    inserted: Vec<&'a crate::xspice::XspiceInstance>,
    #[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
    modules: &'a InstanceModules,
}

impl<'a> BuiltReadings<'a> {
    fn of(circuit: &'a CircuitData, elements: &[Element], modules: &'a InstanceModules) -> Self {
        let mut devices = HashMap::new();
        let mut insert = |name: &str, device: Built<'a>| {
            devices.insert(name.to_ascii_lowercase(), device);
        };
        for device in &circuit.bjts.devices {
            insert(&device.name, Built::Transistor(device));
        }
        for device in &circuit.nports {
            insert(&device.name, Built::NPort(device));
        }
        for device in &circuit.coupled_tlines {
            insert(&device.name, Built::CoupledLine(device));
        }
        #[cfg(feature = "veriloga-builtins-base")]
        for device in circuit.generated_veriloga_devices.iter() {
            insert(device.instance_name(), Built::Generated(device));
        }
        #[cfg(feature = "veriloga")]
        for device in circuit.veriloga_devices.iter() {
            insert(&device.name, Built::Module(device));
        }
        let mut inserted = Vec::new();
        if !circuit.xspice_instances.is_empty() {
            let cards: HashSet<String> = elements
                .iter()
                .filter(|element| {
                    matches!(
                        element.kind,
                        ElementKind::Xspice { .. } | ElementKind::SpecialFunction { .. }
                    )
                })
                .map(|element| element.name.to_ascii_lowercase())
                .collect();
            for instance in circuit.xspice_instances.iter() {
                let instance: &crate::xspice::XspiceInstance = instance;
                if cards.contains(&instance.name.to_ascii_lowercase()) {
                    insert(&instance.name, Built::CodeModel(instance));
                } else {
                    inserted.push(instance);
                }
            }
        }
        Self {
            circuit,
            names: circuit.node_names_sorted(),
            devices,
            inserted,
            modules,
        }
    }

    fn name(&self, node: usize) -> String {
        match node.checked_sub(1) {
            Some(index) => self.names[index].clone(),
            None => "0".to_owned(),
        }
    }

    fn named(&self, nodes: impl IntoIterator<Item = usize>) -> Vec<String> {
        nodes.into_iter().map(|node| self.name(node)).collect()
    }

    fn code_model(&self, instance: &crate::xspice::XspiceInstance) -> CurrentLinks {
        let mut links = CurrentLinks::default();
        for (port, connection) in instance.ports().iter().zip(instance.connections()) {
            ground_reference::visit_port_currents(port, connection, &mut |pos, neg| {
                links.joined.push(self.named([pos, neg]));
            });
            for node in ground_reference::port_sensed_nodes(port, connection) {
                links.joined.push(self.named([node]));
            }
        }
        links
    }

    #[cfg(feature = "veriloga")]
    fn module(
        &self,
        element: &Element,
        device: &crate::device::veriloga::VerilogADevice,
    ) -> CurrentLinks {
        let named = |terminals: &[usize]| {
            self.named(
                terminals
                    .iter()
                    .map(|&terminal| device.node_for_terminal(terminal)),
            )
        };
        let instance = element.name.to_ascii_lowercase();
        if let Some(links) = self
            .modules
            .get(&instance)
            .and_then(|model| module_conduction::module_current_links(model))
        {
            return CurrentLinks {
                joined: links.tied.iter().map(|set| named(set)).collect(),
                grounded: named(&links.grounded),
            };
        }
        let all = named(&(0..device.num_terminals()).collect::<Vec<_>>());
        let artifact = self.circuit.veriloga_instance_modules.get(&instance);
        if ground_reference::device_references_ground(artifact.map(|shared| &**shared), device) {
            grounded(all)
        } else {
            joined(all)
        }
    }

    #[cfg(feature = "veriloga-builtins-base")]
    fn generated(
        &self,
        element: &Element,
        device: &crate::device::veriloga_builtins::BuiltinVerilogAInstance,
    ) -> CurrentLinks {
        let electrical = self.named(device.voltage_terminals());
        if electrical.is_empty() {
            return grounded(element.nodes.clone());
        }
        let mut links = if device.references_ground() {
            grounded(electrical)
        } else {
            joined(electrical)
        };
        // A temperature is no voltage of the part, and the model holds it.
        links
            .grounded
            .extend(self.named(device.non_voltage_terminals().map(|(node, _)| node)));
        links
    }
}

fn joined(nodes: Vec<String>) -> CurrentLinks {
    CurrentLinks {
        joined: vec![nodes],
        ..Default::default()
    }
}

#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn grounded(nodes: Vec<String>) -> CurrentLinks {
    CurrentLinks {
        grounded: nodes,
        ..Default::default()
    }
}

impl CurrentReadings for BuiltReadings<'_> {
    fn links(&self, element: &Element) -> Option<CurrentLinks> {
        if self.devices.is_empty() {
            return None;
        }
        Some(
            match self.devices.get(&element.name.to_ascii_lowercase())? {
                Built::Transistor(device) => {
                    let (electrical, temperature) =
                        element.nodes.split_at(element.nodes.len().min(4));
                    let mut links = joined(electrical.to_vec());
                    links.grounded = temperature.to_vec();
                    if device.node_substrate == 0 && device.substrate_carries_current() {
                        links.grounded.extend(electrical.first().cloned());
                    }
                    links
                }
                Built::NPort(device) => CurrentLinks {
                    joined: device
                        .terminals
                        .iter()
                        .map(|&(pos, neg)| self.named([pos, neg]))
                        .collect(),
                    ..Default::default()
                },
                Built::CoupledLine(line) => CurrentLinks {
                    joined: [
                        (&line.near_nodes, line.near_ref),
                        (&line.far_nodes, line.far_ref),
                    ]
                    .into_iter()
                    .map(|(nodes, reference)| self.named(nodes.iter().copied().chain([reference])))
                    .collect(),
                    ..Default::default()
                },
                Built::CodeModel(instance) => {
                    let mut links = self.code_model(instance);
                    // An amplifier's input noise current flows from its common
                    // node, the last one, into both inputs.
                    if matches!(element.kind, ElementKind::SpecialFunction { .. })
                        && let [first, second, .., common] = element.nodes.as_slice()
                        && self.circuit.vccs.names.iter().any(|name| {
                            name.strip_prefix(&element.name)
                                .is_some_and(|rest| rest.starts_with("#ICM"))
                        })
                    {
                        links
                            .joined
                            .push([first, second, common].map(Clone::clone).to_vec());
                    }
                    links
                }
                #[cfg(feature = "veriloga-builtins-base")]
                Built::Generated(device) => self.generated(element, device),
                #[cfg(feature = "veriloga")]
                Built::Module(device) => self.module(element, device),
            },
        )
    }

    fn inserted(&self) -> Vec<CurrentLinks> {
        self.inserted
            .iter()
            .map(|instance| self.code_model(instance))
            .collect()
    }

    fn is_meter(&self, source: &Element) -> bool {
        let [pos, neg] = source.nodes.as_slice() else {
            return false;
        };
        let probes = &self.circuit.terminal_probe_nodes;
        if probes.is_empty() {
            return false;
        }
        let node = |name: &str| self.circuit.get_node_by_name(name).unwrap_or(0);
        let (pos, neg) = (node(pos), node(neg));
        probes.get(&pos) == Some(&neg) || probes.get(&neg) == Some(&pos)
    }
}
