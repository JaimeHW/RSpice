//! The parts of a deck that no element connects to ground.
//!
//! The question here is where a current can flow at any time, not where one
//! flows at DC: a capacitor and a current source connect their nodes. A part
//! none of whose currents can reach ground, the secondary side of a
//! transformer for one, has a voltage difference between any two of its nodes
//! and no voltage of its own, in every analysis. A terminal that only senses
//! carries no current, and neither does magnetic coupling or a transmission
//! line between its two ends, so none of these connects anything.

use super::{Authorship, TerminalNodes, extend_element_terminal_nodes, special_function_terminals};
use crate::Value;
use crate::netlist::{Element, ElementKind};

/// The nodes one element's currents connect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CurrentLinks {
    /// Sets of nodes a current can flow between. A node the element only
    /// senses is a set by itself.
    pub joined: Vec<Vec<String>>,
    /// Nodes a current can flow from to ground.
    pub grounded: Vec<String>,
}

/// What a deck's cards do not say about its elements' currents.
pub trait CurrentReadings {
    /// The nodes `element`'s currents connect, where its card does not say or
    /// says too little. `None` leaves it to the card, and an element whose
    /// card does not tell then counts as connected to ground, so that no part
    /// is called isolated on a guess.
    fn links(&self, _element: &Element) -> Option<CurrentLinks> {
        None
    }

    /// What connects nodes without being one of the deck's elements.
    fn inserted(&self) -> Vec<CurrentLinks> {
        Vec::new()
    }

    /// Whether a voltage source only measures a current and is not the deck's.
    fn is_meter(&self, _source: &Element) -> bool {
        false
    }
}

/// The readings of a deck that is not built: what its cards say.
pub struct CardsAlone;

impl CurrentReadings for CardsAlone {}

/// A part of a deck that no element connects to ground.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsolatedPart {
    /// Its nodes in the order the deck reaches them, in upper case.
    pub nodes: Vec<String>,
    /// The node its voltages are measured from: the negative terminal of its
    /// first voltage source, else of its first inductor, else its first node.
    pub reference: String,
}

/// How many nodes of a part its notice names.
const NAMED_NODES: usize = 4;

impl IsolatedPart {
    /// What to tell the user of this part when its reference is held at
    /// `level` volts.
    pub fn notice(&self, level: Value) -> String {
        let named = self.nodes.len().min(NAMED_NODES);
        let nodes = match &self.nodes[named..] {
            [] => self.nodes.join(", "),
            [last] => format!("{}, {last}", self.nodes[..named].join(", ")),
            rest => format!("{} and {} more", self.nodes[..named].join(", "), rest.len()),
        };
        let (subject, verb) = match self.nodes.len() {
            1 => ("Node", "has"),
            _ => ("Nodes", "have"),
        };
        format!(
            "{subject} {nodes} {verb} no connection to ground; V({}) is taken as {level} V.",
            self.reference
        )
    }
}

/// The parts of `elements` that no element connects to ground, in deck order.
///
/// Ground is `0` and its aliases, and `reference` when given: the net a deck
/// that names no node 0 took as its reference.
pub fn isolated_parts<'a>(
    elements: &'a [Element],
    reference: Option<&'a str>,
    readings: &dyn CurrentReadings,
) -> Vec<IsolatedPart> {
    let read: Vec<Option<CurrentLinks>> = elements
        .iter()
        .map(|element| readings.links(element))
        .collect();
    let inserted = readings.inserted();
    let mut nodes = TerminalNodes::with_capacity(elements.len());
    let ground = nodes.ensure_node("0");
    if let Some(reference) = reference {
        nodes.union_nodes("0", reference);
    }
    // By node index: whether the deck's author wrote it.
    let mut authored: Vec<bool> = Vec::new();
    let mut terminals = Vec::new();
    for (element, read) in elements.iter().zip(&read) {
        terminals.clear();
        extend_element_terminal_nodes(element, &mut terminals);
        match read {
            Some(links) => join_links(&mut nodes, links),
            None => {
                join_by_card(&mut nodes, element, &terminals);
                // A terminal that only senses may be all its node has.
                for node in &terminals {
                    nodes.ensure_node(node);
                }
            }
        }
        let authorship = Authorship::of(element);
        authored.resize(nodes.names.len(), false);
        for node in &terminals {
            if let Some(index) = nodes.index_of(node) {
                authored[index] |= authorship.covers(node) && !is_inside_a_port(node);
            }
        }
    }
    for links in &inserted {
        join_links(&mut nodes, links);
    }
    authored.resize(nodes.names.len(), false);

    let ground = nodes.root_of(ground);
    let mut part_of_root = std::collections::HashMap::new();
    let mut parts: Vec<(IsolatedPart, Option<&'a str>)> = Vec::new();
    for (index, &authored) in authored.iter().enumerate() {
        let root = nodes.root_of(index);
        if root == ground || !authored {
            continue;
        }
        let part = *part_of_root.entry(root).or_insert_with(|| {
            let first = IsolatedPart {
                nodes: Vec::new(),
                reference: nodes.normalized_name(index),
            };
            parts.push((first, None));
            parts.len() - 1
        });
        parts[part].0.nodes.push(nodes.normalized_name(index));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let mut choose = |takes: &dyn Fn(&Element) -> bool| {
        for element in elements {
            if !takes(element) {
                continue;
            }
            let Some(negative) = element.nodes.get(1) else {
                continue;
            };
            let part = nodes
                .index_of(negative)
                .filter(|&index| authored[index])
                .and_then(|index| part_of_root.get(&nodes.root_of(index)));
            if let Some(&part) = part {
                parts[part].1.get_or_insert(negative);
            }
        }
    };
    choose(&|element| {
        matches!(element.kind, ElementKind::VoltageSource(_)) && !readings.is_meter(element)
    });
    choose(&|element| {
        matches!(
            element.kind,
            ElementKind::Inductor { .. } | ElementKind::JilesAthertonInductor { .. }
        )
    });
    parts
        .into_iter()
        .map(|(mut part, chosen)| {
            if let Some(chosen) = chosen {
                part.reference = chosen.to_ascii_uppercase();
            }
            part
        })
        .collect()
}

/// Whether `node` is the one a port's card puts between its source and its
/// impedance.
fn is_inside_a_port(node: &str) -> bool {
    let name = node.rsplit('.').next().unwrap_or(node).as_bytes();
    let (prefix, suffix) = (b"__RSPICE_", b"_PORT");
    name.len() > prefix.len() + suffix.len()
        && name[..prefix.len()].eq_ignore_ascii_case(prefix)
        && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn join_links<'a>(nodes: &mut TerminalNodes<'a>, links: &'a CurrentLinks) {
    for set in &links.joined {
        join(nodes, set);
    }
    ground_each(nodes, links.grounded.iter().map(String::as_str));
}

fn join<'a>(nodes: &mut TerminalNodes<'a>, set: &'a [String]) {
    if let Some((first, rest)) = set.split_first() {
        nodes.ensure_node(first);
        for node in rest {
            nodes.union_nodes(first, node);
        }
    }
}

fn ground_each<'a>(nodes: &mut TerminalNodes<'a>, set: impl IntoIterator<Item = &'a str>) {
    for node in set {
        nodes.union_nodes("0", node);
    }
}

/// Join the nodes `element`'s currents connect, as its card has them. `all`
/// is every terminal it has, those its card lists apart from its nodes too.
fn join_by_card<'a>(nodes: &mut TerminalNodes<'a>, element: &'a Element, all: &[&'a str]) {
    let terminals = element.nodes.as_slice();
    match &element.kind {
        ElementKind::Coupling { .. } => {}
        // Each end carries its own current back to its own return.
        ElementKind::TransmissionLine { .. } if terminals.len() == 4 => {
            join(nodes, &terminals[..2]);
            join(nodes, &terminals[2..]);
        }
        // Each output is a current source between its two nodes.
        ElementKind::StateMachine(_) => {
            for output in terminals.chunks(2) {
                join(nodes, output);
            }
        }
        // The setpoint node only senses.
        ElementKind::ElectronicLoad { .. } => join(nodes, &terminals[..terminals.len().min(2)]),
        // The inputs only sense; the outputs drive against the common node.
        ElementKind::SpecialFunction { function, .. } => {
            join(nodes, special_function_terminals(*function, terminals).1);
        }
        ElementKind::Bjt { .. } if terminals.len() == 4 => join(nodes, terminals),
        // The substrate a card leaves out is node 0, and whether a current
        // reaches it is the model's to say. A fifth node is a temperature.
        ElementKind::Bjt { .. }
        // A model says where these connect, and an N-port's file how many
        // ports it has.
        | ElementKind::NPort { .. }
        | ElementKind::TransmissionLine { .. }
        | ElementKind::Subcircuit { .. }
        | ElementKind::Xspice { .. }
        | ElementKind::DeferredTransfer { .. }
        | ElementKind::UrcLine(_)
        | ElementKind::VoltageSourceDeferred(_)
        | ElementKind::RfPortDeferred { .. }
        | ElementKind::CurrentSourceDeferred(_) => ground_each(nodes, all.iter().copied()),
        ElementKind::Resistor { .. }
        | ElementKind::Capacitor { .. }
        | ElementKind::Inductor { .. }
        | ElementKind::JilesAthertonInductor { .. }
        | ElementKind::VoltageSource(_)
        | ElementKind::CurrentSource(_)
        | ElementKind::Diode { .. }
        | ElementKind::Mosfet { .. }
        | ElementKind::Jfet { .. }
        | ElementKind::Mesfet { .. }
        | ElementKind::XyceMemristor { .. }
        | ElementKind::Vcvs { .. }
        | ElementKind::Vccs { .. }
        | ElementKind::Ccvs { .. }
        | ElementKind::Cccs { .. }
        | ElementKind::BehavioralVoltage { .. }
        | ElementKind::BehavioralCurrent { .. }
        | ElementKind::VSwitch { .. }
        | ElementKind::ISwitch { .. }
        | ElementKind::GenericSwitch { .. } => join(nodes, terminals),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Netlist;

    /// Each isolated part of `deck` as its nodes and its reference.
    fn parts_of(deck: &str) -> Vec<(String, String)> {
        let netlist = Netlist::parse(deck).expect("deck parses");
        let elements = crate::netlist::flatten_netlist(&netlist).expect("deck flattens");
        isolated_parts(&elements, None, &CardsAlone)
            .into_iter()
            .map(|part| (part.nodes.join(" "), part.reference))
            .collect()
    }

    fn part(nodes: &str, reference: &str) -> (String, String) {
        (nodes.to_owned(), reference.to_owned())
    }

    #[test]
    fn a_winding_that_only_its_core_joins_to_ground_is_isolated() {
        assert_eq!(
            parts_of(
                "* transformer\nv1 p 0 sin(0 1 50)\nl1 p 0 1\nl2 a b 1\nk1 l1 l2 1\n\
                 r1 a b 1k\n.end\n"
            ),
            [part("A B", "B")]
        );
    }

    #[test]
    fn a_capacitor_or_a_current_source_to_ground_connects_a_part() {
        for link in ["c1 b 0 1p", "i1 b 0 1m", "g1 b 0 a b 1u"] {
            assert_eq!(
                parts_of(&format!("* linked\nv1 a b 1\nr1 a b 1k\n{link}\n.end\n")),
                [],
                "{link}"
            );
        }
    }

    #[test]
    fn a_terminal_that_only_senses_connects_nothing() {
        for sense in [
            "e1 x 0 a b 2",
            "g1 x 0 a b 2",
            "s1 x 0 a b sw\n.model sw sw",
            "b1 x 0 v=v(a)*v(b)",
        ] {
            assert_eq!(
                parts_of(&format!(
                    "* sensed\nv1 a b 1\nr1 a b 1k\nr2 x 0 1k\n{sense}\n.end\n"
                )),
                [part("A B", "B")],
                "{sense}"
            );
        }
    }

    #[test]
    fn the_grounded_terminals_a_varistor_does_not_drive_connect_nothing() {
        assert_eq!(
            parts_of(
                "* varistor\nv1 a c 1\nr1 b c 1k\nv2 g 0 1\na1 g 0 0 0 0 0 a b varistor\n.end\n"
            ),
            [part("A C B", "C")]
        );
    }

    #[test]
    fn the_node_inside_a_port_is_not_named() {
        assert_eq!(
            parts_of(
                "* ports\np1 a b port=1 z0=50\nr1 a b 1k\nx1 port\n\
                 .subckt port\np1 c d port=2 z0=50\nr1 c d 1k\n.ends\n.end\n"
            ),
            [part("B A", "B"), part("X1.D X1.C", "X1.D")]
        );
    }

    #[test]
    fn a_node_that_is_only_sensed_is_a_part_of_its_own() {
        assert_eq!(
            parts_of("* open input\nv1 a 0 1\nr1 a 0 1k\ne1 x 0 open a 2\nr2 x 0 1k\n.end\n"),
            [part("OPEN", "OPEN")]
        );
    }

    #[test]
    fn the_far_end_of_a_line_is_a_part_of_its_own() {
        assert_eq!(
            parts_of("* line\nv1 a 0 1\nt1 a 0 b c z0=50 td=1n\nr1 b c 50\n.end\n"),
            [part("B C", "B")]
        );
    }

    #[test]
    fn every_isolated_instance_is_a_part_and_the_first_source_names_its_reference() {
        assert_eq!(
            parts_of(
                "* two\nr0 z 0 1\n.subckt cell p n\nl1 p m 1u\nv1 m n 1\n.ends\n\
                 x1 a b cell\nr1 a b 1\nx2 c d cell\nr2 c d 1\n.end\n"
            ),
            [part("A X1.M B", "B"), part("C X2.M D", "D")]
        );
    }

    #[test]
    fn an_element_whose_card_does_not_tell_counts_as_connected() {
        assert_eq!(
            parts_of(
                "* code model\nr0 z 0 1\nv1 a b 1\nr1 a b 1k\na1 a x amp\n\
                 .model amp gain (gain=2)\n.end\n"
            ),
            []
        );
    }
}
