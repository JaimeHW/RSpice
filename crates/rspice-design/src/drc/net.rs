//! The per-node facts the rules judge.
//!
//! Folded from the design's one connectivity extraction and the terminals bound
//! to it. There is deliberately no tracing here: a disjoint-set over the
//! drawing's geometry used to live in this module, and its only job was to
//! derive connectivity a second time. Two derivations disagree — over a
//! terminal that sits mid-segment, over which label wins a net — and a checker
//! that disagrees with the netlister signs off on a circuit the engine never
//! runs.

use std::collections::{HashMap, HashSet};

use super::checker::component_identity;
use super::input::ComponentInfo;
use super::types::DrcLocation;
use crate::connectivity::{ExtractedConnectivity, deck_bit_name};
use crate::schematic::port::PortDirection;

/// What the rules know about one electrical node.
#[derive(Debug, Clone, Default)]
pub(super) struct NetInfo {
    /// Placed terminals on this node.
    pub(super) connection_count: usize,
    /// How many of those terminals nothing else in the drawing meets. Such a
    /// terminal is alone on a node of its own, and the open-pin rule already
    /// names it.
    pub(super) unattached_count: usize,
    /// How many of the unattached terminals may be left open: the netlister
    /// writes `null` for such a terminal, so its node never exists, or the
    /// author marked it no-connect.
    pub(super) optional_open_count: usize,
    /// The node continues outside this cellview: an interface port stands on
    /// it, or it is a global the deck declares. That is a connection no
    /// terminal here represents, so the node is not floating for want of it.
    /// Whether a global is touched anywhere else is judged over the whole walk.
    pub(super) continues_outside: bool,
    /// How many instances read this node by name in an expression, as a
    /// behavioral source's `v(b7)` does. Each reads the node as surely as a
    /// terminal on it would, though no terminal stands there.
    pub(super) expression_readers: usize,
    /// How many of those terminals belong to drawn ground symbols. A ground
    /// symbol that reaches nothing else grounds nothing.
    pub(super) ground_symbol_count: usize,
    pub(super) is_ground: bool,
    /// Every placed terminal on this node, where a finding about the node
    /// sends a reader: by component id and pin.
    pub(super) on_node: Vec<DrcLocation>,
    /// The components a declared output on this node belongs to, once each.
    pub(super) output_drivers: HashSet<String>,
    /// The declared outputs on this node, terminal by terminal.
    pub(super) output_pins: Vec<DrcLocation>,
    /// The terminals on this node an interface declares inputs, in the order
    /// their names sort in. A node every terminal of which is one has
    /// receivers and nothing to drive them.
    pub(super) declared_inputs: Vec<DrcLocation>,
    pub(super) wire_ids: Vec<u64>,
    /// A typed bus tap binds this node: a real electrical endpoint that no
    /// placed terminal represents.
    pub(super) tapped: bool,
    /// One conductor of a declared vector, whether written as a member name or
    /// projected from a bus.
    pub(super) bus_member: bool,
    /// The node name as the drawing spells it, which is the one a finding
    /// quotes. It differs from the key only for a projected vector bit.
    pub(super) display_name: String,
    /// The drawing gives this node no name: no label, port or global names
    /// it, and its name is the number the extractor gave it by position.
    pub(super) numbered: bool,
    /// Every placed terminal on this node, by component id and pin, sorted:
    /// what a numbered node is, whatever number it is given.
    pub(super) terminals: Vec<(u64, String)>,
}

impl NetInfo {
    /// Where a finding about this node, written `name`, is located: by the
    /// terminals on it as well, where its name is only a number an unrelated
    /// edit can give another node.
    pub(super) fn location(&self, name: &str) -> DrcLocation {
        DrcLocation::Node {
            net_name: name.to_owned(),
            terminals: if self.numbered {
                self.terminals.clone()
            } else {
                Vec::new()
            },
        }
    }
}

/// Fold the extraction and its terminals into one entry per node name.
///
/// Nodes are keyed by the name the deck writes, because that is the identity
/// every finding quotes and the identity the engine will use. Two extracted
/// nets that resolve to one deck name — separate ground symbols, for instance —
/// are therefore one entry, which is what the simulation will have.
pub(super) fn fold_nets(
    components: &[ComponentInfo],
    connectivity: &ExtractedConnectivity,
) -> HashMap<String, NetInfo> {
    let mut nets: HashMap<String, NetInfo> = HashMap::new();
    for net in &connectivity.nets {
        // A stopped check folds no further; the checker sees the stop.
        if super::stopped() {
            return nets;
        }
        let name = net.spice_name();
        let tapped = connectivity.tapped_nets.contains(&net.id);
        let entry = nets.entry(name.clone()).or_default();
        entry.is_ground |= crate::schematic::ground_names::is_ground_reference(&name);
        entry.wire_ids.extend(net.wires.iter().copied());
        entry.tapped |= tapped;
        entry.numbered |= net.label.is_none();
    }

    // A drawn vector pin has one geometric point, but no scalar terminal
    // there in the deck. Resolve its bus members once per bus, including
    // bits aliased through a tap, label or ground.
    let vectors = &connectivity.vector_nets;
    let conductors: Vec<Vec<String>> = vectors
        .nets
        .iter()
        .map(|vector| {
            if vector.terminals.is_empty() {
                return Vec::new();
            }
            vector
                .declaration
                .members()
                .into_iter()
                .map(|member| {
                    let bit = deck_bit_name(&vector.declaration.name, member.index);
                    connectivity
                        .net_named(&bit)
                        .map_or(bit, crate::connectivity::Net::spice_name)
                })
                .collect()
        })
        .collect();

    for component in components {
        if super::stopped() {
            return nets;
        }
        let identity = component_identity(component);
        for pin in &component.pins {
            let bind = |entry: &mut NetInfo| {
                let terminal = DrcLocation::Terminal {
                    component_id: component.id,
                    component_name: component.name.clone(),
                    pin_name: pin.name.clone(),
                    point: pin.point,
                };
                entry.connection_count += 1;
                entry.terminals.push((component.id, pin.name.clone()));
                if !pin.attached {
                    entry.unattached_count += 1;
                    if pin.optional {
                        entry.optional_open_count += 1;
                    }
                }
                entry.continues_outside |= component.is_interface_port || pin.on_global;
                if component.is_ground_symbol {
                    entry.ground_symbol_count += 1;
                }
                if pin.direction == Some(PortDirection::In) {
                    entry.declared_inputs.push(terminal.clone());
                }
                if pin.drives() {
                    entry.output_drivers.insert(identity.clone());
                    entry.output_pins.push(terminal.clone());
                }
                entry.on_node.push(terminal);
            };
            if let Some(&index) = vectors.terminal_net.get(&(component.id, pin.point)) {
                for name in &conductors[index] {
                    if let Some(entry) = nets.get_mut(name) {
                        bind(entry);
                    }
                }
            } else {
                let entry = nets.entry(pin.net_name.clone()).or_default();
                entry.is_ground |=
                    crate::schematic::ground_names::is_ground_reference(&pin.net_name);
                bind(entry);
            }
        }
    }

    for component in components {
        for read in &component.expression_reads {
            // The deck spells a node as drawn, and the engine reads it
            // whatever the case.
            if let Some(net) = nets
                .iter_mut()
                .find_map(|(name, net)| name.eq_ignore_ascii_case(read).then_some(net))
            {
                net.expression_readers += 1;
            }
        }
    }

    for (name, net) in &mut nets {
        net.display_name = connectivity
            .display_names
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.clone());
        // A projected bit is exactly a node whose deck spelling differs from
        // the drawing's; a member name written by hand parses as a slice.
        net.bus_member = connectivity.display_names.contains_key(name)
            || crate::schematic::bus::BusSlice::parse(name).is_ok_and(|slice| slice.is_scalar());
        for terminals in [
            &mut net.on_node,
            &mut net.output_pins,
            &mut net.declared_inputs,
        ] {
            terminals.sort_by_cached_key(|terminal| terminal.object_name(None));
        }
        net.wire_ids.sort_unstable();
        net.wire_ids.dedup();
        net.terminals.sort();
        net.terminals.dedup();
    }
    nets
}
