//! The supplies a design draws that nothing in it sets the voltage of.
//!
//! A supply symbol names a net and gives it no voltage: a `5V` symbol no
//! source reaches runs at 0 V and looks like any other. The question is asked
//! of the whole walk, because a supply is one node of the design and its
//! source is often drawn in another cellview.
//!
//! A supply is judged to have a source wherever one may set it: at once,
//! through a part that carries a current, or through the switches and
//! rectifiers of a converter. A part whose inside is not read here, as one
//! of a model file, may be a regulator and counts as a source at every pin it
//! does not declare an input. What is left has no source beyond doubt.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::input::ComponentInfo;
use super::super::types::{DrcLocation, DrcViolation, DrcViolationType};
use super::walk::{InstanceGraph, SUBJECT};
use crate::connectivity::ExtractedConnectivity;
use crate::hierarchy::HierarchySource;
use crate::schematic::component_type::ComponentType;
use crate::schematic::design_note::DesignNoteKind;
use crate::schematic::document::SchematicDocument;
use crate::schematic::ground_names::is_ground_reference;
use crate::schematic::port::PortDirection;

/// How one net may set the voltage of another.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// A current passes from the one to the other.
    Current,
    /// It passes one way, or part of the time.
    Switched,
    /// Only a change passes. What comes behind a switch or a rectifier can
    /// make a voltage of it, as a charge pump or a flyback converter does.
    Change,
}

/// Pins of a part, by their names.
#[derive(Clone, Copy)]
enum Pins {
    All,
    These(&'static [&'static str]),
}
use Pins::{All, These};

/// What a kind of part does between its pins. Any other pin only senses.
struct Conduct {
    paths: &'static [(Pins, Way)],
    /// The pins it sets the voltage or the current of.
    drives: Pins,
}

const fn conduct(kind: ComponentType) -> Conduct {
    use ComponentType as Kind;
    const fn path(paths: &'static [(Pins, Way)]) -> Conduct {
        let drives = These(&[]);
        Conduct { paths, drives }
    }
    match kind {
        Kind::Resistor
        | Kind::Inductor
        | Kind::SaturableInductor
        | Kind::Transformer
        | Kind::Memristor
        | Kind::LoopProbe
        | Kind::DiffLoopProbe
        | Kind::ElectronicLoad
        | Kind::TransmissionLine
        | Kind::LossyTransmissionLine
        | Kind::CoupledTransmissionLine => path(&[(All, Way::Current)]),
        Kind::Capacitor => path(&[(All, Way::Change)]),
        Kind::Diode | Kind::GenericSwitch => path(&[(All, Way::Switched)]),
        Kind::NpnBjt
        | Kind::PnpBjt
        | Kind::NpnBjt4
        | Kind::PnpBjt4
        | Kind::NpnBjt5
        | Kind::PnpBjt5 => path(&[(These(&["C", "E"]), Way::Switched)]),
        Kind::Nmos
        | Kind::Pmos
        | Kind::Njfet
        | Kind::Pjfet
        | Kind::Nmesfet
        | Kind::Pmesfet
        | Kind::NVdmos
        | Kind::PVdmos
        | Kind::NmosSoi
        | Kind::PmosSoi => path(&[(These(&["D", "S"]), Way::Switched)]),
        Kind::VSwitch => path(&[(These(&["1", "2"]), Way::Switched)]),
        Kind::ISwitch => path(&[
            (These(&["1", "2"]), Way::Switched),
            (These(&["c+", "c-"]), Way::Current),
        ]),
        Kind::Vcvs | Kind::Vccs => Conduct {
            paths: &[],
            drives: These(&["O+", "O-"]),
        },
        Kind::Ccvs | Kind::Cccs => Conduct {
            paths: &[(These(&["C+", "C-"]), Way::Current)],
            drives: These(&["O+", "O-"]),
        },
        Kind::OpAmp => Conduct {
            paths: &[],
            drives: These(&["out"]),
        },
        Kind::CoupledInductor | Kind::Ground | Kind::Port => path(&[]),
        // A source of any shape drives both its ends. A cell is asked by its
        // own drawing or its pins before it comes here.
        _ => Conduct {
            paths: &[],
            drives: All,
        },
    }
}

/// A supply as the first cellview that draws it does.
struct Drawn {
    view: usize,
    label: String,
    node: usize,
}

/// A pin of a placed cell: its name, the net it is on, and whether the cell
/// declares it an input.
type CellPin = (String, Option<usize>, bool);

/// The nets of the walk, and what lies between them. The copies of a cellview
/// are taken as one, which joins nets and never parts them.
#[derive(Default)]
pub(super) struct SupplyNets {
    /// By cellview, or `None` for a global, and folded name.
    nodes: HashMap<(Option<usize>, String), usize>,
    ways: Vec<Vec<(usize, Way)>>,
    driven: Vec<bool>,
    /// A pin of a part is on it.
    used: Vec<bool>,
    supplies: BTreeMap<String, Drawn>,
    cells: HashMap<(usize, String), Vec<CellPin>>,
    /// The net of each interface port, by its cellview and its folded name.
    ports: HashMap<usize, HashMap<String, usize>>,
}

impl SupplyNets {
    pub(super) fn collect(
        &mut self,
        view: usize,
        schematic: &SchematicDocument,
        connectivity: &ExtractedConnectivity,
        components: &[ComponentInfo],
        globals: &HashSet<String>,
        hierarchy: &HierarchySource<'_>,
    ) {
        for label in &schematic.net_labels {
            if label.kind.supply_glyph().is_none() {
                continue;
            }
            let declared = label.global_declaration();
            let Some(global) = declared.and_then(|name| hierarchy.canonical_global_label(&name))
            else {
                continue;
            };
            let Some(node) = self.node(None, &global) else {
                continue;
            };
            let drawn = self.supplies.entry(global.to_ascii_lowercase());
            drawn.or_insert_with(|| Drawn {
                view,
                label: label.name.trim().to_owned(),
                node,
            });
            // The net it stands on may be written under another name.
            if let Some(net) = connectivity.net_at(label.pos) {
                match self.net(view, &net.spice_name(), globals) {
                    Some(net) => self.join(node, net, Way::Current),
                    None => self.driven[node] = true,
                }
            }
        }

        let kinds = schematic.components.iter().map(|part| (part.id, part.kind));
        let kinds = kinds.collect::<HashMap<_, _>>();
        let coupled = kinds
            .values()
            .any(|kind| *kind == ComponentType::CoupledInductor);
        let core = coupled.then(|| self.keyed((Some(view), String::new())));
        for part in components {
            let Some(kind) = kinds.get(&part.id).copied() else {
                continue;
            };
            let nets = (part.pins.iter())
                .map(|pin| (pin.name.as_str(), self.net(view, &pin.net_name, globals)))
                .collect::<Vec<_>>();
            for net in nets.iter().filter_map(|(_, net)| *net) {
                self.used[net] |= kind != ComponentType::Port;
            }
            if part.is_interface_port {
                for net in nets.iter().filter_map(|(_, net)| *net) {
                    // Whatever places the design drives its pins.
                    self.driven[net] |= view == SUBJECT;
                    let ports = self.ports.entry(view).or_default();
                    ports.insert(part.name.to_ascii_lowercase(), net);
                }
                continue;
            }
            if kind == ComponentType::CellInstance {
                let pins = part.pins.iter().zip(&nets);
                let pins = pins.map(|(pin, (_, net))| {
                    (
                        pin.name.clone(),
                        *net,
                        pin.direction == Some(PortDirection::In),
                    )
                });
                self.cells.insert((view, part.name.clone()), pins.collect());
                continue;
            }
            let conduct = conduct(kind);
            let on = |pins: Pins| {
                let these = nets.iter().filter(move |(pin, _)| match pins {
                    All => true,
                    These(names) => names.contains(pin),
                });
                these.filter_map(|(_, net)| *net).collect::<Vec<_>>()
            };
            for net in on(conduct.drives) {
                self.driven[net] = true;
            }
            for (pins, way) in conduct.paths {
                for pair in on(*pins).windows(2) {
                    self.join(pair[0], pair[1], *way);
                }
            }
            if matches!(
                kind,
                ComponentType::Inductor | ComponentType::SaturableInductor
            ) && let Some(core) = core
            {
                for net in on(All) {
                    self.join(core, net, Way::Change);
                }
            }
        }

        // An element card on the sheet may be the source.
        let notes = (schematic.design_notes.iter())
            .filter(|note| note.kind == DesignNoteKind::SpiceDirective);
        let cards = notes.flat_map(|note| note.text.lines()).filter(|line| {
            let first = line.trim_start().chars().next();
            first.is_some_and(|first| first.is_ascii_alphabetic() || first == '+')
        });
        for word in cards.flat_map(|line| line.split([' ', '\t', '(', ')', ',', '='])) {
            if globals.contains(&word.to_ascii_lowercase())
                && let Some(node) = self.node(None, word)
            {
                self.driven[node] = true;
            }
        }
    }

    /// Each supply something is connected to and nothing drives, by its
    /// folded global name, at the cellview that draws it first.
    pub(super) fn without_source(
        mut self,
        graph: &InstanceGraph<'_>,
    ) -> BTreeMap<String, (usize, DrcViolation)> {
        let ports = std::mem::take(&mut self.ports);
        for (parent, child, instance) in graph.placements() {
            let Some(pins) = self.cells.remove(&(parent, instance.to_owned())) else {
                continue;
            };
            let ports = ports.get(&child);
            for (pin, net, _) in pins {
                let Some(net) = net else { continue };
                match ports.and_then(|ports| ports.get(&pin.to_ascii_lowercase())) {
                    Some(port) => self.join(net, *port, Way::Current),
                    None => self.driven[net] = true,
                }
            }
        }
        // A cell the walk did not enter.
        for (_, net, input) in std::mem::take(&mut self.cells).into_values().flatten() {
            if let Some(net) = net {
                self.driven[net] |= !input;
            }
        }
        let supplies = std::mem::take(&mut self.supplies);
        let undriven = supplies.into_iter().filter_map(|(global, drawn)| {
            let (used, driven) = self.reach(drawn.node);
            let finding = || {
                DrcViolation::new(
                    0,
                    DrcViolationType::SupplyWithoutSource,
                    format!(
                        "Supply {0} has no source; place a voltage source on it",
                        drawn.label
                    ),
                    DrcLocation::NetLabel {
                        name: drawn.label.clone(),
                    },
                )
            };
            (used && !driven).then(|| (global, (drawn.view, finding())))
        });
        undriven.collect()
    }

    /// Whether a part is on the net of `supply`, and whether something may set
    /// its voltage.
    fn reach(&self, supply: usize) -> (bool, bool) {
        let mut met = HashSet::from([(supply, false)]);
        let mut next = vec![(supply, false)];
        let on_net = |net: usize| self.used[net];
        let same = self.ways[supply].iter();
        let used = on_net(supply)
            || same
                .filter(|(_, way)| *way == Way::Current)
                .any(|(net, _)| on_net(*net));
        while let Some((net, switched)) = next.pop() {
            if self.driven[net] {
                return (used, true);
            }
            for (onward, way) in &self.ways[net] {
                let state = match way {
                    Way::Current => (*onward, switched),
                    Way::Switched => (*onward, true),
                    Way::Change if switched => (*onward, true),
                    Way::Change => continue,
                };
                if met.insert(state) {
                    next.push(state);
                }
            }
        }
        (used, false)
    }

    fn join(&mut self, one: usize, other: usize, way: Way) {
        if one != other {
            self.ways[one].push((other, way));
            self.ways[other].push((one, way));
        }
    }

    /// The node of the net `name` of a cellview, or `None` for ground.
    fn net(&mut self, view: usize, name: &str, globals: &HashSet<String>) -> Option<usize> {
        let shared = globals.contains(&name.to_ascii_lowercase());
        self.node((!shared).then_some(view), name)
    }

    fn node(&mut self, view: Option<usize>, name: &str) -> Option<usize> {
        (!is_ground_reference(name)).then(|| self.keyed((view, name.to_ascii_lowercase())))
    }

    fn keyed(&mut self, key: (Option<usize>, String)) -> usize {
        *self.nodes.entry(key).or_insert_with(|| {
            self.ways.push(Vec::new());
            self.driven.push(false);
            self.used.push(false);
            self.driven.len() - 1
        })
    }
}
