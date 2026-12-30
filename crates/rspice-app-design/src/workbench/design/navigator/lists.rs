//! The four lists under the design tree, one at a time as the switch over
//! them says: the parts, nets and ports of the drawing on the canvas, and
//! the sources of the whole design.
//!
//! A list keeps the order of its rows until what they are read from changes
//! and through a canvas gesture, and words only the rows in view.

use std::collections::{HashMap, HashSet, hash_map};
use std::sync::Arc;

use egui::Ui;
use rspice_design::connectivity::summary::{DesignNet, NetClass};
use rspice_design::connectivity::{deck_bit_name, display_bit_name};
use rspice_design::schematic::bus::BusNotation;
use rspice_design::schematic::component::instance_model_name;
use rspice_design::schematic::selection::Selection;
use rspice_design::schematic::value_label::{component_value_label, source_function_line};
use rspice_vocabulary::natural_order::natural_cmp;
use serde::{Deserialize, Serialize};

use super::hierarchy_tree::master_name;
use super::rows::{self, Column, Lead, Row, VirtualRows};
use super::{
    NavigatorObject, descend_to_placed, excitations, object_menu, port_rows, select_design_net,
    select_navigator_bus, show_navigator_component,
};
use crate::schematic::view::sheet_visibility::{self, SheetScope};
use crate::simulation::placed_sources::duplicate_port_numbers;
use crate::state::{Component, ComponentType, PortDirection};
use crate::workbench::app_state::Model;
use crate::workbench::design::DesignFeature;
use crate::workbench::design_system::WorkbenchIcon;
use crate::workbench::docks::navigator::muted;
use crate::workbench::docks::navigator::rail::{RailDisclosure, RailFold};
use crate::workbench::framework::feature::Cx;
use crate::workbench::state::NavigatorTreeNode;

/// What a list says in place of the rows it cannot have while the design
/// does not resolve. Problems says what is wrong with it.
const DESIGN_HAS_ERRORS: &str = "This design has errors, which are listed in Problems.";

/// The list the switch shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NavigatorList {
    #[default]
    Parts,
    Nets,
    Ports,
    Sources,
}

impl NavigatorList {
    pub const ALL: [Self; 4] = [Self::Parts, Self::Nets, Self::Ports, Self::Sources];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Parts => "Parts",
            Self::Nets => "Nets",
            Self::Ports => "Ports",
            Self::Sources => "Sources",
        }
    }
}

/// What the drawing's rows are read from. Equal reads give equal rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DrawingRead {
    view: String,
    drawing: u64,
    sheets: u64,
    scope: SheetScope,
}

impl DrawingRead {
    fn of(model: &Model, scope: SheetScope) -> Self {
        Self {
            view: model.workspace.content.active_schematic_reference().key(),
            drawing: model.schematic.editor_ref().design.content_stamp(),
            sheets: super::hierarchy_tree::sheets_stamp(model),
            scope,
        }
    }

    /// Whether rows read as `self` still stand. A drag moves the drawing on
    /// every frame and changes no row, so they stand until the drop.
    fn stands(&self, now: &Self, model: &Model) -> bool {
        self == now
            || (model.canvas_gesture_in_progress()
                && self.view == now.view
                && self.sheets == now.sheets
                && self.scope == now.scope)
    }
}

/// The rows each list last had, and what the canvas had selected when it
/// last followed it. Runtime only.
#[derive(Debug, Clone, Default)]
pub struct KeptLists {
    parts: Option<(DrawingRead, Arc<Vec<PartLine>>)>,
    nets: Option<(DrawingRead, NetsRead, Arc<NetLines>)>,
    ports: Option<(DrawingRead, Arc<Vec<super::PortRow>>)>,
    /// The one object the canvas had selected.
    followed: Option<Followed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Followed {
    list: NavigatorList,
    part: Option<u64>,
    net: Option<String>,
}

pub(super) fn show(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>) {
    let list = cx.state.navigator.view.list;
    let follow = follow_canvas(cx, list);
    match list {
        NavigatorList::Parts => parts(ui, cx, follow),
        NavigatorList::Nets => nets(ui, cx, follow),
        NavigatorList::Ports => ports(ui, cx, follow),
        NavigatorList::Sources => sources(ui, cx, follow),
    }
}

/// The part and net the canvas has selected, once: when that changed since
/// this list was last drawn.
fn follow_canvas(cx: &mut Cx<'_, DesignFeature>, list: NavigatorList) -> Option<Followed> {
    let editor = &cx.model.schematic.session.editor;
    let now = Followed {
        list,
        part: editor.selection.single_component(),
        net: editor.net_highlight.selected_net_name.clone(),
    };
    let followed = &mut cx.state.navigator.kept.lists.followed;
    if followed.as_ref() == Some(&now) {
        return None;
    }
    *followed = Some(now.clone());
    Some(now)
}

fn is_selected(model: &Model, component_id: u64) -> bool {
    model
        .schematic
        .session
        .editor
        .selection
        .has_component(component_id)
}

/// One sentence in place of an empty list, naming the sheet when only one is
/// listed.
fn nothing_here(ui: &mut Ui, scope: SheetScope, what: &str) {
    let whose = match scope {
        SheetScope::AllSheets => "drawing",
        SheetScope::ActiveSheet => "sheet",
    };
    muted(ui, &format!("This {whose} has no {what}."));
}

// ------------------------------------------------------------------- parts

/// One part, by its place in the drawing. The place is checked against the
/// id before it is read, as an edit under way may have moved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PartLine {
    place: usize,
    id: u64,
}

impl PartLine {
    fn read(self, model: &Model) -> Option<&Component> {
        let components = &model.schematic.document().components;
        components
            .get(self.place)
            .filter(|component| component.id == self.id)
            .or_else(|| components.iter().find(|component| component.id == self.id))
    }
}

/// The parts of the drawing in natural order of their references. A ground
/// and a port are the net's and the cell's own marks and are listed as such.
fn part_lines(model: &Model, scope: SheetScope) -> Vec<PartLine> {
    let components = &model.schematic.document().components;
    let mut lines = components
        .iter()
        .enumerate()
        .filter(|(_, component)| {
            !matches!(component.kind, ComponentType::Ground | ComponentType::Port)
                && !component.name.is_empty()
                && sheet_visibility::object_is_in_scope(model, scope, component.id)
        })
        .map(|(place, component)| PartLine {
            place,
            id: component.id,
        })
        .collect::<Vec<_>>();
    lines.sort_by(|a, b| natural_cmp(&components[a.place].name, &components[b.place].name));
    lines
}

/// A part's value as the drawing words it, on one line: a source's function
/// and levels, the cell of a block, and the model of a part with no value.
pub(super) fn part_value(component: &Component) -> String {
    if component.kind == ComponentType::CellInstance {
        if let Some(file) = rspice_design::schematic::nport_catalog::placed_file_name(component) {
            return file;
        }
        if let Some(cell) = &component.library_cell {
            return master_name(&cell.library, &cell.cell).to_owned();
        }
    }
    if let Some(line) = source_function_line(component) {
        return line;
    }
    let label = component_value_label(component);
    let line = label
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if line.is_empty() {
        instance_model_name(component).unwrap_or_default()
    } else {
        line
    }
}

pub(super) fn part_icon(component: &Component) -> WorkbenchIcon {
    match component.kind {
        ComponentType::CellInstance => WorkbenchIcon::Instance,
        ComponentType::RfPort => WorkbenchIcon::Target,
        _ => WorkbenchIcon::Component,
    }
}

fn parts(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, follow: Option<Followed>) {
    let scope = cx.state.navigator.scope(cx.model);
    let read = DrawingRead::of(cx.model, scope);
    let kept = &mut cx.state.navigator.kept.lists.parts;
    let lines = match kept {
        Some((held, lines)) if held.stands(&read, cx.model) => Arc::clone(lines),
        _ => {
            let lines = Arc::new(part_lines(cx.model, scope));
            *kept = Some((read, Arc::clone(&lines)));
            lines
        }
    };
    if lines.is_empty() {
        nothing_here(ui, scope, "parts");
        return;
    }
    let picked = follow.and_then(|follow| follow.part);
    let list = VirtualRows {
        scroll_to: picked.and_then(|id| lines.iter().position(|line| line.id == id)),
        ..VirtualRows::flat("workbench.design.navigator.parts", lines.len())
    };
    let clicked = list.show(ui, |ui, index| {
        let line = lines[index];
        let part = line.read(cx.model);
        let (name, value, icon) = part.map_or_else(
            || (String::new(), String::new(), WorkbenchIcon::Component),
            |part| (part.name.clone(), part_value(part), part_icon(part)),
        );
        let block = part
            .filter(|part| part.kind == ComponentType::CellInstance)
            .and_then(|part| part.library_cell.as_ref())
            .map(|cell| (cell.library.clone(), cell.cell.clone()));
        let row = rows::draw(
            ui,
            Row {
                meta: &value,
                selected: is_selected(cx.model, line.id),
                ..Row::new(
                    egui::Id::new(("navigator-part", line.id)),
                    Column::Plain,
                    Lead::Icon(icon),
                    &name,
                )
            },
        )
        .row;
        let block = block
            .as_ref()
            .map(|(library, cell)| (library.as_str(), cell.as_str()));
        object_menu(&row, cx, |model| placed_part(model, line.id), block);
        let clicked = row.clicked().then_some(line.id);
        (row, clicked)
    });
    if let Some(id) = clicked {
        show_navigator_component(cx, id);
    }
}

/// The part `id` of the drawing in front, as a row's menu acts on it.
pub(super) fn placed_part(model: &Model, id: u64) -> Option<NavigatorObject> {
    model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .map(|component| NavigatorObject::Component {
            id,
            label: component.reader_name().to_owned(),
        })
}

// -------------------------------------------------------------------- nets

/// A bus the drawing in front declares (`DATA<3:0>`), however many of its
/// segments carry the declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DeclaredBus {
    /// The declaration as it is written.
    pub label: String,
    pub notation: BusNotation,
    /// The segments drawn with it.
    pub segments: Vec<u64>,
    /// The deck names of its bits, in the order the declaration lists them,
    /// folded for case as net names compare.
    pub bits: Vec<String>,
}

/// Every bus the drawing in front declares, once per declaration.
pub(super) fn declared_buses(model: &Model) -> Vec<DeclaredBus> {
    let mut buses: Vec<DeclaredBus> = Vec::new();
    let mut known = HashMap::<String, usize>::new();
    for bus in &model.schematic.document().buses {
        let Some(declaration) = &bus.declaration else {
            continue;
        };
        let label = declaration.to_string();
        match known.entry(label.to_ascii_lowercase()) {
            hash_map::Entry::Occupied(at) => buses[*at.get()].segments.push(bus.id),
            hash_map::Entry::Vacant(at) => {
                at.insert(buses.len());
                buses.push(DeclaredBus {
                    label,
                    notation: declaration.notation,
                    segments: vec![bus.id],
                    bits: declaration
                        .members()
                        .iter()
                        .map(|member| {
                            deck_bit_name(&declaration.name, member.index).to_ascii_lowercase()
                        })
                        .collect(),
                });
            }
        }
    }
    buses
}

/// What the nets' rows are read from beside the drawing.
#[derive(Debug, Clone)]
struct NetsRead {
    nets: Arc<Vec<DesignNet>>,
    /// What is unfolded.
    folds: u64,
}

/// The rows of the nets list, and what they stand for.
#[derive(Debug)]
struct NetLines {
    nets: Arc<Vec<DesignNet>>,
    buses: Vec<DeclaredBus>,
    lines: Vec<NetLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NetLine {
    /// A bus, by its place in [`NetLines::buses`].
    Bus { bus: usize, unfolded: bool },
    /// A net, by its place in [`NetLines::nets`]; a bit of the bus over it
    /// where it stands under one, in that bus's own spelling.
    Net {
        net: usize,
        bit: Option<String>,
        /// The bus's line, for a bit.
        under: Option<usize>,
        /// `None` for a net with no pin on it.
        unfolded: Option<bool>,
    },
    /// One pin on the net of the line `under`.
    Pin {
        net: usize,
        terminal: usize,
        under: usize,
    },
}

/// Whether `net` is listed: while any wire or pin on it is in scope.
///
/// Membership is a property of an object, and a net is not one: it is what
/// the objects on a sheet add up to. A net crossing a sheet boundary stays
/// listed on both sides rather than disappearing from the sheet that only
/// holds one end of it.
fn net_is_in_scope(model: &Model, scope: SheetScope, net: &DesignNet) -> bool {
    scope == SheetScope::AllSheets
        || net
            .wire_ids
            .iter()
            .copied()
            .chain(net.terminals.iter().map(|terminal| terminal.component_id))
            .any(|id| sheet_visibility::object_is_in_scope(model, scope, id))
}

fn bus_node(bus: &DeclaredBus) -> NavigatorTreeNode {
    NavigatorTreeNode::Bus(bus.label.to_ascii_lowercase())
}

fn net_node(net: &DesignNet) -> NavigatorTreeNode {
    NavigatorTreeNode::Net(net.name.to_ascii_lowercase())
}

/// The nets in scope, each with its pins under it where it is unfolded. A
/// declared bus is one row, standing where its first bit sorts, that folds
/// the nets its bits are, as Virtuoso's navigator lists a bus.
fn net_lines(
    model: &Model,
    scope: SheetScope,
    nets: Arc<Vec<DesignNet>>,
    unfolded: impl Fn(&NavigatorTreeNode) -> bool,
) -> NetLines {
    let buses = declared_buses(model);
    // Which bus each bit's net belongs to, and where among its bits.
    let bits = buses
        .iter()
        .enumerate()
        .flat_map(|(bus, declared)| {
            let bits = declared.bits.iter().enumerate();
            bits.map(move |(index, bit)| (bit.as_str(), (bus, index)))
        })
        .collect::<HashMap<_, _>>();
    enum Entry {
        Net(usize),
        Bus(usize, Vec<(usize, usize)>),
    }
    let mut entries = Vec::new();
    let mut at_bus = HashMap::<usize, usize>::new();
    for (index, net) in nets.iter().enumerate() {
        if !net_is_in_scope(model, scope, net) {
            continue;
        }
        let bit = (!bits.is_empty())
            .then(|| bits.get(net.name.to_ascii_lowercase().as_str()).copied())
            .flatten();
        match bit {
            None => entries.push(Entry::Net(index)),
            Some((bus, bit)) => {
                let at = *at_bus.entry(bus).or_insert_with(|| {
                    entries.push(Entry::Bus(bus, Vec::new()));
                    entries.len() - 1
                });
                if let Entry::Bus(_, listed) = &mut entries[at] {
                    listed.push((bit, index));
                }
            }
        }
    }
    let mut lines = Vec::with_capacity(entries.len());
    let push_net = |lines: &mut Vec<NetLine>, net: usize, bit, under| {
        let listed: &DesignNet = &nets[net];
        let open = (!listed.terminals.is_empty()).then(|| unfolded(&net_node(listed)));
        let at = lines.len();
        lines.push(NetLine::Net {
            net,
            bit,
            under,
            unfolded: open,
        });
        if open == Some(true) {
            lines.extend((0..listed.terminals.len()).map(|terminal| NetLine::Pin {
                net,
                terminal,
                under: at,
            }));
        }
    };
    for entry in entries {
        match entry {
            Entry::Net(net) => push_net(&mut lines, net, None, None),
            Entry::Bus(bus, mut listed) => {
                let open = unfolded(&bus_node(&buses[bus]));
                let at = lines.len();
                lines.push(NetLine::Bus {
                    bus,
                    unfolded: open,
                });
                if open {
                    listed.sort_unstable();
                    for (_, net) in listed {
                        let bit = display_bit_name(&nets[net].name, buses[bus].notation);
                        push_net(&mut lines, net, bit, Some(at));
                    }
                }
            }
        }
    }
    NetLines { nets, buses, lines }
}

/// What a press on a row of the nets list asks for.
enum NetAsk {
    Fold(NavigatorTreeNode),
    Select(usize),
}

fn nets(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, follow: Option<Followed>) {
    // The nets are those the configured design has. A list read from the
    // drawing alone would name conductors the run has no name for.
    let Ok(projection) = cx.model.design_projection_through_gesture() else {
        muted(ui, DESIGN_HAS_ERRORS);
        return;
    };
    let scope = cx.state.navigator.scope(cx.model);
    let nets = crate::workbench::design::inspector::viewed_nets(cx.model, &projection);
    let workspace = cx.wb.workspace;
    let tree = cx.wb.navigator_trees.for_workspace(workspace);
    let read = DrawingRead::of(cx.model, scope);
    let kept = &mut cx.state.navigator.kept.lists.nets;
    let held = kept.as_ref().filter(|(drawing, held, _)| {
        drawing.stands(&read, cx.model)
            && Arc::ptr_eq(&held.nets, &nets)
            && held.folds == tree.revision()
    });
    let list = match held {
        Some((_, _, list)) => Arc::clone(list),
        None => {
            let folds = tree.revision();
            let list = Arc::new(net_lines(cx.model, scope, Arc::clone(&nets), |node| {
                tree.is_expanded(node)
            }));
            *kept = Some((read, NetsRead { nets, folds }, Arc::clone(&list)));
            list
        }
    };
    if list.lines.is_empty() {
        nothing_here(ui, scope, "nets");
        return;
    }
    let picked = follow.and_then(|follow| follow.net).and_then(|name| {
        list.lines.iter().position(|line| match line {
            NetLine::Net { net, .. } => list.nets[*net].name.eq_ignore_ascii_case(&name),
            NetLine::Bus { .. } | NetLine::Pin { .. } => false,
        })
    });
    let rows = VirtualRows {
        salt: "workbench.design.navigator.nets",
        count: list.lines.len(),
        scroll_to: picked,
        parent: &|index| match list.lines[index] {
            NetLine::Bus { .. } => None,
            NetLine::Net { under, .. } => under,
            NetLine::Pin { under, .. } => Some(under),
        },
    };
    let asked = rows.show(ui, |ui, index| net_line(ui, cx, &list, index));
    match asked {
        Some(NetAsk::Fold(node)) => {
            cx.wb.navigator_trees.for_workspace(workspace).toggle(node);
        }
        Some(NetAsk::Select(index)) => match &list.lines[index] {
            NetLine::Bus { bus, .. } => select_navigator_bus(cx, &list.buses[*bus].segments),
            NetLine::Net { net, .. } => select_design_net(cx, &list.nets[*net]),
            NetLine::Pin { net, terminal, .. } => {
                let part = list.nets[*net].terminals[*terminal].component_id;
                show_navigator_component(cx, part);
            }
        },
        None => {}
    }
}

fn net_line(
    ui: &mut Ui,
    cx: &mut Cx<'_, DesignFeature>,
    list: &NetLines,
    index: usize,
) -> (egui::Response, Option<NetAsk>) {
    match &list.lines[index] {
        NetLine::Bus { bus, unfolded } => {
            let bus = &list.buses[*bus];
            let node = bus_node(bus);
            let drawn = rows::draw(
                ui,
                Row {
                    disclosure: Some(RailDisclosure {
                        unfolded: *unfolded,
                        fold: RailFold::Tree(node.clone()),
                    }),
                    meta: &format!("[{}]", bus.bits.len()),
                    selected: bus_is_selected(cx.model, bus),
                    ..Row::new(
                        egui::Id::new(("navigator-bus-row", &node)),
                        Column::Unfolding,
                        Lead::Icon(WorkbenchIcon::Bus),
                        &bus.label,
                    )
                },
            );
            let ask = if drawn.caret_pressed {
                Some(NetAsk::Fold(node))
            } else {
                drawn.row.clicked().then_some(NetAsk::Select(index))
            };
            (drawn.row, ask)
        }
        NetLine::Net {
            net,
            bit,
            under,
            unfolded,
        } => {
            let net = &list.nets[*net];
            let node = net_node(net);
            let ground = net.class == NetClass::Ground;
            let pins = net.pin_count().to_string();
            let drawn = rows::draw(
                ui,
                Row {
                    level: usize::from(under.is_some()),
                    disclosure: unfolded.map(|unfolded| RailDisclosure {
                        unfolded,
                        fold: RailFold::Tree(node.clone()),
                    }),
                    meta: if ground { "gnd" } else { &pins },
                    selected: net_is_selected(cx.model, net),
                    ..Row::new(
                        egui::Id::new(("navigator-net-row", &node)),
                        Column::Unfolding,
                        Lead::Icon(if ground {
                            WorkbenchIcon::Supply
                        } else {
                            WorkbenchIcon::Design
                        }),
                        bit.as_deref().unwrap_or(&net.name),
                    )
                },
            );
            let row = drawn.row.on_hover_text(net.domain.label());
            object_menu(&row, cx, |_| Some(NavigatorObject::of_net(net)), None);
            let ask = if drawn.caret_pressed {
                Some(NetAsk::Fold(node))
            } else {
                row.clicked().then_some(NetAsk::Select(index))
            };
            (row, ask)
        }
        NetLine::Pin {
            net,
            terminal,
            under,
        } => {
            let bit = matches!(list.lines[*under], NetLine::Net { under: Some(_), .. });
            let pin = &list.nets[*net].terminals[*terminal];
            let row = rows::draw(
                ui,
                Row {
                    level: 1 + usize::from(bit),
                    meta: &pin.pin,
                    selected: is_selected(cx.model, pin.component_id),
                    ..Row::new(
                        egui::Id::new(("navigator-net-pin", *net, *terminal)),
                        Column::Unfolding,
                        Lead::Icon(WorkbenchIcon::Pin),
                        &pin.reference,
                    )
                },
            )
            .row;
            let ask = row.clicked().then_some(NetAsk::Select(index));
            (row, ask)
        }
    }
}

fn bus_is_selected(model: &Model, bus: &DeclaredBus) -> bool {
    let editor = &model.schematic.session.editor;
    editor.net_highlight.selected_net_name.is_none()
        && editor.selection.count() == bus.segments.len()
        && bus.segments.iter().all(|id| editor.selection.has_bus(*id))
}

fn net_is_selected(model: &Model, net: &DesignNet) -> bool {
    let editor = &model.schematic.session.editor;
    if editor.net_highlight.selected_net_name.is_some() {
        return model.whole_net_selection_matches(net);
    }
    let selection: &Selection = &editor.selection;
    if net.wire_ids.is_empty() {
        return net
            .terminals
            .iter()
            .any(|terminal| selection.has_component(terminal.component_id));
    }
    // Wires repeat in no net, so equal counts of which each is lit is
    // equality.
    let highlighted = &editor.net_highlight.highlighted_wires;
    !highlighted.is_empty()
        && highlighted.len() == net.wire_ids.iter().collect::<HashSet<_>>().len()
        && net.wire_ids.iter().all(|id| highlighted.contains(id))
}

// ------------------------------------------------------------------- ports

/// The cell's ports, then the RF ports of the whole design: an S-parameter
/// run addresses those by number wherever they are drawn.
fn ports(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, follow: Option<Followed>) {
    let scope = cx.state.navigator.scope(cx.model);
    let read = DrawingRead::of(cx.model, scope);
    let kept = &mut cx.state.navigator.kept.lists.ports;
    let pins = match kept {
        Some((held, pins)) if held.stands(&read, cx.model) => Arc::clone(pins),
        _ => {
            let pins = Arc::new(port_rows(cx.model, scope));
            *kept = Some((read, Arc::clone(&pins)));
            pins
        }
    };
    let excited = cx.model.design_excitations();
    let rf_ports = excited.rf_ports(cx.model.sim_setup.analysis_plan.as_ref());
    let count = pins.len() + rf_ports.len();
    if count == 0 {
        nothing_here(ui, scope, "ports");
        return;
    }
    // Counted over every placed port, as two ports claiming one number is a
    // fact about the design.
    let collisions = duplicate_port_numbers(&rf_ports);
    let picked = follow.and_then(|follow| follow.part).and_then(|id| {
        let of_cell = pins.iter().position(|pin| pin.component_id == id);
        of_cell.or_else(|| {
            rf_ports
                .iter()
                .position(|port| {
                    port.component_id == id
                        && excitations::elsewhere(cx.model, port.occurrence.as_ref()).is_none()
                })
                .map(|at| pins.len() + at)
        })
    });
    let list = VirtualRows {
        scroll_to: picked,
        ..VirtualRows::flat("workbench.design.navigator.ports", count)
    };
    let asked = list.show(ui, |ui, index| match pins.get(index) {
        Some(pin) => {
            let row = port_row(ui, cx, pin);
            let ask = row.clicked().then_some(excitations::Ask {
                occurrence: None,
                component_id: pin.component_id,
            });
            (row, ask)
        }
        None => {
            let port = &rf_ports[index - pins.len()];
            excitations::rf_port_row(ui, cx, port, collisions.contains(&port.port_number))
        }
    });
    if let Some(ask) = asked {
        go_to(cx, ask);
    }
}

fn port_row(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, port: &super::PortRow) -> egui::Response {
    let icon = port_icon(port.spec.direction);
    let row = rows::draw(
        ui,
        Row {
            meta: &port.meta(),
            alert: port.duplicated,
            selected: is_selected(cx.model, port.component_id),
            ..Row::new(
                egui::Id::new(("navigator-port", port.component_id)),
                Column::Plain,
                Lead::Icon(icon),
                &port.spec.name,
            )
        },
    )
    .row
    .on_hover_text(port.tooltip());
    let named = |_: &Model| {
        Some(NavigatorObject::Component {
            id: port.component_id,
            label: port.spec.name.clone(),
        })
    };
    object_menu(&row, cx, named, None);
    row
}

pub(super) const fn port_icon(direction: PortDirection) -> WorkbenchIcon {
    match direction {
        PortDirection::In => WorkbenchIcon::ArrowRight,
        PortDirection::Out => WorkbenchIcon::ArrowLeft,
        PortDirection::Supply => WorkbenchIcon::Supply,
        PortDirection::InOut => WorkbenchIcon::Design,
    }
}

// ----------------------------------------------------------------- sources

/// Every source of the whole design. A run flattens the hierarchy, so a
/// source drawn inside a block drives this circuit too: its row says where
/// it stands and goes there.
fn sources(ui: &mut Ui, cx: &mut Cx<'_, DesignFeature>, follow: Option<Followed>) {
    let excited = cx.model.design_excitations();
    let resolved = excited.whole_design();
    let count = excited.source_count();
    if count > 0 {
        let picked = follow
            .and_then(|follow| follow.part)
            .and_then(|id| excited.open_sheet_source(id));
        let list = VirtualRows {
            scroll_to: picked,
            ..VirtualRows::flat("workbench.design.navigator.sources", count)
        };
        let asked = list.show(ui, |ui, index| {
            let plan = cx.model.sim_setup.analysis_plan.as_ref();
            let source = excited
                .source(index, plan)
                .expect("the list counts its own sources");
            excitations::source_row(ui, cx, &source)
        });
        if let Some(ask) = asked {
            go_to(cx, ask);
        }
    }
    if !resolved {
        muted(ui, DESIGN_HAS_ERRORS);
    } else if count == 0 {
        muted(ui, "This design has no sources.");
    }
}

/// Select and centre what a row names, going into the block that draws it
/// where that is not the drawing in front.
fn go_to(cx: &mut Cx<'_, DesignFeature>, ask: excitations::Ask) {
    match ask.occurrence {
        Some(occurrence) => descend_to_placed(
            cx.state,
            cx.model,
            cx.wb,
            cx.runs,
            &occurrence,
            ask.component_id,
        ),
        None => show_navigator_component(cx, ask.component_id),
    }
}
