//! Transactional extraction of selected schematic instances into a child cell.
//!
//! The planner is deliberately independent of the library/workspace owner. It
//! consumes one immutable connectivity receipt and produces complete parent and
//! child candidates. The application validates both candidates against the
//! project hierarchy before publishing either document.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::slice;

use super::{
    component::{Component, LibraryCellInstance},
    component_display::SchematicParameterLabelVisibility,
    component_edit::{self, ComponentPlacement},
    component_type::ComponentType,
    document::SchematicDocument,
    identity::SchematicIdentity,
    ink, junction_edit,
    label_layout::LayoutRect,
    label_side::{LabelGround, placed_label_sides, stand_labels},
    net_label::{NetLabel, NetLabelKind},
    port::{PortContract, PortDirection, PortDiscipline, PortSignalType, PortSpec},
    rotation::Rotation,
    value_label::component_value_label,
    wire_edit,
};
use crate::pin_roles::interface_pin;
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::symbol::generated::generated_interface_document;
use crate::symbol_generation::{InterfacePin, is_amplifier_pin_set};
use rspice_core_base::event_net::PortCarrier;
use rspice_design_model::Point;
use rspice_design_model::symbol_pin::SymbolPinSide;

/// Immutable source document, allocation state and selection facts for planning.
pub struct HierarchySource<'a> {
    pub document: &'a SchematicDocument,
    pub identity: &'a SchematicIdentity,
    pub topology_version: u64,
    pub selected_components: &'a HashSet<u64>,
    pub selected_count: usize,
}

/// A candidate document with its allocator and exact topology invalidation count.
#[derive(Debug)]
pub struct HierarchyDocument {
    pub document: SchematicDocument,
    pub identity: SchematicIdentity,
    pub topology_changes: u64,
}

impl HierarchyDocument {
    fn new(document: SchematicDocument, identity: SchematicIdentity) -> Self {
        Self {
            document,
            identity,
            topology_changes: 0,
        }
    }
    fn repair_document(&mut self) {
        let repaired = self.identity.repair_document(&mut self.document);
        self.topology_changes = self
            .topology_changes
            .wrapping_add(repaired.topology_changes);
    }
    fn add_component(&mut self, kind: ComponentType, position: Point) -> u64 {
        let id = component_edit::add_component(
            &mut self.document,
            &mut self.identity,
            kind,
            ComponentPlacement {
                position,
                rotation: Rotation::default(),
                mirror_h: false,
            },
            None,
        );
        self.topology_changes = self.topology_changes.wrapping_add(1);
        id
    }
    fn add_library_cell_component(
        &mut self,
        position: Point,
        binding: LibraryCellInstance,
        rotation: Rotation,
        mirror_h: bool,
    ) -> u64 {
        let id = component_edit::add_library_cell_component(
            &mut self.document,
            &mut self.identity,
            ComponentPlacement {
                position,
                rotation,
                mirror_h,
            },
            binding,
        );
        self.topology_changes = self.topology_changes.wrapping_add(1);
        id
    }
    fn add_wire(&mut self, points: Vec<Point>) {
        if wire_edit::add_wire(&mut self.document, &mut self.identity, points).is_some() {
            self.topology_changes = self.topology_changes.wrapping_add(1);
        }
    }
    fn add_junction(&mut self, pos: Point) {
        if junction_edit::add_junction(&mut self.document, &mut self.identity, pos).1 {
            self.topology_changes = self.topology_changes.wrapping_add(1);
        }
    }
    fn add_net_label(&mut self, pos: Point, name: String) -> u64 {
        self.topology_changes = self.topology_changes.wrapping_add(1);
        junction_edit::add_net_label(&mut self.document, &mut self.identity, pos, name)
    }
    /// `label` at `pos`, on the side it stood and drawn as it was. A rail
    /// stays a rail; an off-sheet connector names a plain label, since the
    /// new cell has no other sheet for it to continue on.
    fn copy_net_label(&mut self, pos: Point, label: &NetLabel) {
        let id = self.identity.allocate(&self.document);
        let kind = match label.kind {
            NetLabelKind::OffSheet { .. } => NetLabelKind::Local,
            kind => kind,
        };
        self.document.net_labels.push(NetLabel {
            id,
            pos,
            kind,
            ..label.clone()
        });
        self.topology_changes = self.topology_changes.wrapping_add(1);
    }
}

type ComponentObstacle = (u64, (i32, i32, i32, i32));

/// One resolved terminal in the exact source schematic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyExtractionTerminal {
    pub component_id: u64,
    pub terminal_name: String,
    pub point: Point,
    pub direction: Option<PortDirection>,
    pub discipline: PortDiscipline,
}

/// Immutable connectivity facts produced by the canonical net extractor.
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyNetConnectivity {
    /// The net at each place of the sheet in view.
    pub point_to_net: HashMap<Point, String>,
    pub net_segments: HashMap<String, Vec<(Point, Point)>>,
    /// The net at each place of the drawing's other sheets, which lie beside
    /// the one in view: the same net on both goes from sheet to sheet by its
    /// name.
    pub elsewhere: HashMap<Point, String>,
}

/// One inferred child interface port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyExtractionPort {
    pub name: String,
    pub direction: PortDirection,
    pub discipline: PortDiscipline,
    pub source_net: String,
    pub parent_anchor: Point,
    /// The edge of the new block this pin stands on: the side facing where
    /// its net goes on the sheet, or for a supply rail, the rail's edge. An
    /// amplifier's pins keep the places its triangle gives them.
    pub side: SymbolPinSide,
}

/// A reviewed extraction plan. It contains no borrowed state and can therefore
/// be retained by a modal as an exact commit authority.
#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyExtractionPlan {
    pub topology_version: u64,
    pub source_component_ids: Vec<u64>,
    pub source_instance_names: Vec<String>,
    pub source_net_count: usize,
    pub origin: Point,
    pub ports: Vec<HierarchyExtractionPort>,
    point_to_net: HashMap<Point, String>,
    elsewhere: HashMap<Point, String>,
    source_segments_by_net: HashMap<String, Vec<(Point, Point)>>,
    source_bus_segments: Vec<(Point, Point)>,
    source_terminals: Vec<HierarchyExtractionTerminal>,
    source_component_bounds: HashMap<u64, (i32, i32, i32, i32)>,
    nets: Vec<PlannedNet>,
}

impl HierarchyExtractionPlan {
    /// The new cell's pins as its symbol stands them, parallel to `ports`:
    /// each on the edge facing where its net goes, its direction as the
    /// interface states it. A pin set that draws an amplifier keeps its
    /// triangle.
    pub fn interface_pins(&self) -> Vec<InterfacePin> {
        let inferred = self
            .ports
            .iter()
            .map(|port| interface_pin(&port.name, port.direction, false))
            .collect::<Vec<_>>();
        let roles = inferred.iter().map(|pin| pin.role).collect::<Vec<_>>();
        if is_amplifier_pin_set(&roles) {
            return inferred;
        }
        self.ports
            .iter()
            .zip(inferred)
            .map(|(port, pin)| pin.on_side(port.side))
            .collect()
    }

    pub fn internal_source_net_names(&self) -> impl Iterator<Item = &str> {
        self.nets
            .iter()
            .filter(|net| !net.boundary && !net.global_ground)
            .map(|net| net.source_name.as_str())
    }

    /// The nets of the drawing that a part inside the new cell cannot name as
    /// it did: those that stay outside, and those the cell's pins call
    /// something else.
    pub fn nets_lost_inside(&self) -> HashSet<&str> {
        let inside = (self
            .internal_source_net_names()
            .map(str::to_ascii_lowercase))
        .chain(
            (self.ports.iter())
                .filter(|port| port.name.eq_ignore_ascii_case(&port.source_net))
                .map(|port| port.name.to_ascii_lowercase()),
        )
        .collect::<HashSet<_>>();
        (self.point_to_net.values())
            .chain(self.elsewhere.values())
            .map(String::as_str)
            // A global, ground among them, is the same net everywhere.
            .filter(|net| *net != "0" && !net.ends_with('!'))
            .filter(|net| !inside.contains(&net.to_ascii_lowercase()))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
struct PlannedNet {
    source_name: String,
    selected_points: Vec<Point>,
    /// Exact authored conductor geometry that belongs in the extracted cell.
    /// Each path is an original (possibly split) source segment; it is never a
    /// synthesized shortest path between terminals.
    paths: Vec<Vec<Point>>,
    child_junctions: Vec<Point>,
    child_labels: Vec<NetLabel>,
    parent_segments: Vec<(Point, Point)>,
    boundary: bool,
    global_ground: bool,
}

/// Complete non-mutating result ready for project-level validation/publication.
#[derive(Debug)]
pub struct HierarchyExtractionCandidate {
    pub parent: HierarchyDocument,
    pub child: HierarchyDocument,
    pub instance_id: u64,
    pub instance_name: String,
    pub binding: LibraryCellInstance,
    /// Where the instance's pins stand on the parent, in interface order, as
    /// the new cell's symbol puts them.
    pub instance_pins: Vec<Point>,
}

/// Checks that the candidates keep every source net whole and apart.
/// `instance_pins` are where the new instance's pins stand on the parent, in
/// interface order. `child_step` is how far the child's drawing was moved
/// after it was made, to stand on its sheet.
pub fn validate_candidate_connectivity(
    child: &SchematicDocument,
    instance_pins: &[Point],
    plan: &HierarchyExtractionPlan,
    child_step: Point,
    parent: &HierarchyNetConnectivity,
    child_point_to_net: &HashMap<Point, String>,
) -> Result<(), HierarchyExtractionError> {
    if instance_pins.len() != plan.ports.len() {
        return Err(HierarchyExtractionError::CandidateConnectivity(
            "the generated hierarchy symbol does not match the inferred interface".to_owned(),
        ));
    }
    let taken_whole = plan
        .nets
        .iter()
        .filter(|net| !net.boundary && !net.global_ground)
        .map(|net| net.source_name.as_str())
        .collect::<HashSet<_>>();
    let on_the_sheet = (plan.point_to_net.iter())
        .filter(|(_, source)| !taken_whole.contains(source.as_str()))
        .map(|(point, source)| (source, parent.point_to_net.get(point)));
    let on_the_others =
        (plan.elsewhere.iter()).map(|(point, source)| (source, parent.elsewhere.get(point)));
    let mut source_by_candidate = HashMap::<&str, &str>::new();
    let mut candidate_by_source = HashMap::<&str, &str>::new();
    for (source, candidate) in on_the_sheet.chain(on_the_others) {
        let Some(candidate) = candidate else {
            continue;
        };
        if let Some(previous) = source_by_candidate.insert(candidate, source)
            && previous != source
        {
            return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                "automatic hierarchy routing would merge source nets '{previous}' and '{source}'"
            )));
        }
        if let Some(previous) = candidate_by_source.insert(source, candidate)
            && previous != candidate
        {
            return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                "retained source net '{source}' would be split in the parent"
            )));
        }
    }

    // Each pin reaches the net its boundary net keeps on the parent, found
    // by any point the net keeps there: where the block stands in line, the
    // wire it was cut from no longer reaches the cut.
    let mut parent_nets = HashSet::new();
    for (port, &terminal) in plan.ports.iter().zip(instance_pins) {
        let pin_net = parent.point_to_net.get(&terminal).ok_or_else(|| {
            HierarchyExtractionError::CandidateConnectivity(format!(
                "parent pin '{}' is disconnected",
                port.name
            ))
        })?;
        let kept_net = candidate_by_source
            .get(port.source_net.as_str())
            .ok_or_else(|| {
                HierarchyExtractionError::CandidateConnectivity(format!(
                    "retained parent net '{}' keeps no point on the parent",
                    port.source_net
                ))
            })?;
        if pin_net != kept_net {
            return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                "parent pin '{}' does not reach its retained boundary net",
                port.name
            )));
        }
        if !parent_nets.insert(pin_net.clone()) {
            return Err(HierarchyExtractionError::CandidateConnectivity(
                "two distinct boundary nets would be merged in the parent".to_owned(),
            ));
        }
    }

    let child_origin = checked_sub(plan.origin, child_step)?;
    let mut child_net_by_source = HashMap::<&str, String>::new();
    let mut distinct_child_nets = HashSet::new();
    for net in &plan.nets {
        let mut resolved = None::<String>;
        for source_point in &net.selected_points {
            let child_point = checked_sub(*source_point, child_origin)?;
            let actual = child_point_to_net.get(&child_point).ok_or_else(|| {
                HierarchyExtractionError::CandidateConnectivity(format!(
                    "a moved terminal on '{}' is disconnected in the child",
                    net.source_name
                ))
            })?;
            match &resolved {
                Some(expected) if expected != actual => {
                    return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                        "source net '{}' was split in the child",
                        net.source_name
                    )));
                }
                None => resolved = Some(actual.clone()),
                _ => {}
            }
        }
        let actual = resolved.ok_or_else(|| {
            HierarchyExtractionError::CandidateConnectivity(format!(
                "source net '{}' has no moved terminal",
                net.source_name
            ))
        })?;
        if net.global_ground && actual != "0" {
            return Err(HierarchyExtractionError::CandidateConnectivity(
                "global node 0 was not preserved in the extracted cell".to_owned(),
            ));
        }
        if !net.boundary
            && !net.global_ground
            && !auto_net_name(&net.source_name)
            && !actual.eq_ignore_ascii_case(&net.source_name)
        {
            return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                "internal net '{}' lost its canonical name in the child",
                net.source_name
            )));
        }
        if !distinct_child_nets.insert(actual.clone()) {
            return Err(HierarchyExtractionError::CandidateConnectivity(
                "two distinct source nets would be merged in the child".to_owned(),
            ));
        }
        child_net_by_source.insert(net.source_name.as_str(), actual);
    }
    for port in &plan.ports {
        let component = child
            .components
            .iter()
            .find(|component| {
                component.kind == ComponentType::Port
                    && component.value.eq_ignore_ascii_case(&port.name)
            })
            .ok_or_else(|| {
                HierarchyExtractionError::CandidateConnectivity(format!(
                    "child port '{}' is missing",
                    port.name
                ))
            })?;
        let terminal = component
            .terminal_positions()
            .first()
            .map(|(_, point)| *point)
            .ok_or_else(|| {
                HierarchyExtractionError::CandidateConnectivity(format!(
                    "child port '{}' has no terminal",
                    port.name
                ))
            })?;
        let port_net = child_point_to_net.get(&terminal).ok_or_else(|| {
            HierarchyExtractionError::CandidateConnectivity(format!(
                "child port '{}' is disconnected",
                port.name
            ))
        })?;
        if child_net_by_source.get(port.source_net.as_str()) != Some(port_net) {
            return Err(HierarchyExtractionError::CandidateConnectivity(format!(
                "child port '{}' does not reach source net '{}'",
                port.name, port.source_net
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HierarchyExtractionError {
    ReadOnly,
    SelectInstances,
    MissingInstance(u64),
    InterfacePortSelected(String),
    MissingTerminalNet { instance: String, terminal: String },
    InvalidConnectivity(String),
    InvalidPortName(String),
    CoordinateOverflow,
    NoPlacement,
    CandidateConnectivity(String),
}

impl std::fmt::Display for HierarchyExtractionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOnly => formatter.write_str("the active schematic is read-only"),
            Self::SelectInstances => formatter.write_str(
                "select one or more complete instances and no wires, labels, buses, or graphics",
            ),
            Self::MissingInstance(id) => {
                write!(formatter, "selected instance {id} no longer exists")
            }
            Self::InterfacePortSelected(name) => write!(
                formatter,
                "interface port '{name}' belongs to the parent cell contract and cannot move into a child"
            ),
            Self::MissingTerminalNet { instance, terminal } => write!(
                formatter,
                "terminal {instance}.{terminal} has no canonical connectivity identity"
            ),
            Self::InvalidConnectivity(detail) => formatter.write_str(detail),
            Self::InvalidPortName(name) => write!(
                formatter,
                "the inferred boundary name '{name}' is not a valid interface identifier"
            ),
            Self::CoordinateOverflow => {
                formatter.write_str("the extracted geometry exceeds the schematic coordinate range")
            }
            Self::NoPlacement => formatter.write_str(
                "no collision-free parent placement is available near the selected instances",
            ),
            Self::CandidateConnectivity(detail) => formatter.write_str(detail),
        }
    }
}

impl std::error::Error for HierarchyExtractionError {}

impl HierarchySource<'_> {
    /// Plan the exact selected-instance extraction without mutating the document.
    pub fn plan_hierarchy_extraction(
        &self,
        terminals: &[HierarchyExtractionTerminal],
        connectivity: &HierarchyNetConnectivity,
        component_bounds: &HashMap<u64, (i32, i32, i32, i32)>,
    ) -> Result<HierarchyExtractionPlan, HierarchyExtractionError> {
        if self.selected_components.is_empty()
            || self.selected_count != self.selected_components.len()
        {
            return Err(HierarchyExtractionError::SelectInstances);
        }

        let mut source_component_ids = self.selected_components.iter().copied().collect::<Vec<_>>();
        source_component_ids.sort_unstable();
        let selected = source_component_ids.iter().copied().collect::<HashSet<_>>();
        let mut source_components = Vec::with_capacity(source_component_ids.len());
        for id in &source_component_ids {
            let component = self
                .document
                .components
                .iter()
                .find(|component| component.id == *id)
                .ok_or(HierarchyExtractionError::MissingInstance(*id))?;
            if component.kind == ComponentType::Port {
                return Err(HierarchyExtractionError::InterfacePortSelected(
                    component.value.trim().to_owned(),
                ));
            }
            source_components.push(component);
        }

        let origin = snapped_selection_center(&source_components, self.document.grid_size)?;
        let mut terminals_by_net = BTreeMap::<String, Vec<&HierarchyExtractionTerminal>>::new();
        for terminal in terminals
            .iter()
            .filter(|terminal| selected.contains(&terminal.component_id))
        {
            let net = connectivity
                .point_to_net
                .get(&terminal.point)
                .ok_or_else(|| {
                    let instance = source_components
                        .iter()
                        .find(|component| component.id == terminal.component_id)
                        .map_or_else(
                            || terminal.component_id.to_string(),
                            |component| component.name.clone(),
                        );
                    HierarchyExtractionError::MissingTerminalNet {
                        instance,
                        terminal: terminal.terminal_name.clone(),
                    }
                })?;
            terminals_by_net
                .entry(net.clone())
                .or_default()
                .push(terminal);
        }
        if terminals_by_net.is_empty() {
            return Err(HierarchyExtractionError::InvalidConnectivity(
                "the selected instances expose no electrical terminals".to_owned(),
            ));
        }

        let bus_bound_nets = self
            .document
            .bus_taps
            .iter()
            .filter_map(|tap| {
                connectivity
                    .point_to_net
                    .get(&tap.connection_point)
                    .cloned()
            })
            .collect::<HashSet<_>>();
        let nets_elsewhere = connectivity.elsewhere.values().collect::<HashSet<_>>();
        let mut reserved_names = HashSet::<String>::new();
        let mut ports = Vec::new();
        let mut nets = Vec::with_capacity(terminals_by_net.len());
        for (source_name, mut selected_terminals) in terminals_by_net {
            selected_terminals.sort_by_key(|terminal| {
                (
                    terminal.component_id,
                    terminal.terminal_name.to_ascii_lowercase(),
                )
            });
            let mut selected_points = selected_terminals
                .iter()
                .map(|terminal| terminal.point)
                .collect::<Vec<_>>();
            selected_points.sort_by_key(|point| (point.x, point.y));
            selected_points.dedup();
            let global_ground = source_name == "0";
            let boundary = !global_ground
                && (terminals.iter().any(|terminal| {
                    !selected.contains(&terminal.component_id)
                        && connectivity.point_to_net.get(&terminal.point) == Some(&source_name)
                }) || bus_bound_nets.contains(&source_name)
                    || nets_elsewhere.contains(&source_name));
            let mut external_terminal_points = terminals
                .iter()
                .filter(|terminal| {
                    !selected.contains(&terminal.component_id)
                        && connectivity.point_to_net.get(&terminal.point) == Some(&source_name)
                        && !selected_points.contains(&terminal.point)
                })
                .map(|terminal| terminal.point)
                .collect::<HashSet<_>>();
            external_terminal_points.extend(
                self.document
                    .bus_taps
                    .iter()
                    .filter(|tap| {
                        connectivity.point_to_net.get(&tap.connection_point) == Some(&source_name)
                            && !selected_points.contains(&tap.connection_point)
                    })
                    .map(|tap| tap.connection_point),
            );
            let paths = retained_net_geometry(
                &selected_points,
                connectivity
                    .net_segments
                    .get(&source_name)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                !boundary && !global_ground,
                &external_terminal_points,
            );
            let source_segments = connectivity
                .net_segments
                .get(&source_name)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let parent_segments = if boundary {
                source_segments.to_vec()
            } else if global_ground {
                // Ground is global, so its wires are islands the net shares
                // only by name. An island no terminal left on the sheet
                // reaches goes into the cell with the parts it served; left
                // behind, it would be a wire that touches nothing.
                let mut kept_terminals = terminals
                    .iter()
                    .filter(|terminal| {
                        !selected.contains(&terminal.component_id)
                            && connectivity.point_to_net.get(&terminal.point) == Some(&source_name)
                    })
                    .map(|terminal| terminal.point)
                    .collect::<Vec<_>>();
                kept_terminals.extend(
                    self.document
                        .bus_taps
                        .iter()
                        .map(|tap| tap.connection_point)
                        .filter(|point| connectivity.point_to_net.get(point) == Some(&source_name)),
                );
                segments_reached_from(source_segments, &kept_terminals)
            } else {
                Vec::new()
            };
            let point_is_in_child = |point: Point| {
                (!boundary && !global_ground)
                    || selected_points.contains(&point)
                    || paths.iter().any(|path| {
                        path.windows(2)
                            .any(|pair| point_on_segment(point, pair[0], pair[1]))
                    })
            };
            let child_junctions = self
                .document
                .junctions
                .iter()
                .filter(|junction| {
                    connectivity.point_to_net.get(&junction.pos) == Some(&source_name)
                        && point_is_in_child(junction.pos)
                })
                .map(|junction| junction.pos)
                .collect::<Vec<_>>();
            let child_labels = self
                .document
                .net_labels
                .iter()
                .filter(|label| {
                    connectivity.point_to_net.get(&label.pos) == Some(&source_name)
                        && point_is_in_child(label.pos)
                })
                .cloned()
                .collect::<Vec<_>>();

            if boundary {
                let direction = inferred_direction(&source_name, &selected_terminals);
                let discipline = inferred_discipline(&source_name, &selected_terminals)?;
                let base = inferred_port_name(
                    &source_name,
                    source_components.as_slice(),
                    naming_pin(source_components.as_slice(), &selected_terminals),
                    ports.len() + 1,
                );
                let name = unique_port_name(base, &mut reserved_names);
                NetLabel::validate_name(&name, self.document.document_policy.net_naming)
                    .map_err(|_| HierarchyExtractionError::InvalidPortName(name.clone()))?;
                // Where the net goes on the sheet: the pins, taps and labels
                // it still reaches there, or where it leaves the selection
                // when it reaches nothing else.
                let outside = external_terminal_points
                    .iter()
                    .copied()
                    .chain(
                        self.document
                            .net_labels
                            .iter()
                            .filter(|label| {
                                connectivity.point_to_net.get(&label.pos) == Some(&source_name)
                                    && !point_is_in_child(label.pos)
                            })
                            .map(|label| label.pos),
                    )
                    .collect::<Vec<_>>();
                let reach = mean_point(&outside).unwrap_or(selected_points[0]);
                let side = facing_side(
                    interface_pin(&name, direction, false).inferred_side(),
                    i64::from(reach.x) - i64::from(origin.x),
                );
                ports.push((
                    reach,
                    HierarchyExtractionPort {
                        name,
                        direction,
                        discipline,
                        source_net: source_name.clone(),
                        parent_anchor: selected_points[0],
                        side,
                    },
                ));
            }
            nets.push(PlannedNet {
                source_name,
                selected_points,
                paths,
                child_junctions,
                child_labels,
                parent_segments,
                boundary,
                global_ground,
            });
        }

        // The pins on one edge of the block run in the order their nets go
        // on the sheet, top to bottom.
        ports.sort_by_key(|(reach, _)| (reach.y, reach.x));
        let ports = ports.into_iter().map(|(_, port)| port).collect();

        Ok(HierarchyExtractionPlan {
            topology_version: self.topology_version,
            source_component_ids,
            source_instance_names: source_components
                .iter()
                .map(|component| component.name.clone())
                .collect(),
            source_net_count: nets.len(),
            origin,
            ports,
            point_to_net: connectivity.point_to_net.clone(),
            elsewhere: connectivity.elsewhere.clone(),
            source_segments_by_net: connectivity.net_segments.clone(),
            source_bus_segments: self
                .document
                .buses
                .iter()
                .flat_map(|bus| bus.points.windows(2).map(|pair| (pair[0], pair[1])))
                .collect(),
            source_terminals: terminals.to_vec(),
            source_component_bounds: component_bounds.clone(),
            nets,
        })
    }

    /// Materialize complete parent/child candidates from a retained plan.
    /// `symbol` gives the authored symbol a library cell instance is drawn
    /// with, for the new cell's net names to stand clear of.
    pub fn materialize_hierarchy_extraction<'s>(
        &self,
        plan: &HierarchyExtractionPlan,
        library: &str,
        cell: &str,
        view: &str,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
    ) -> Result<HierarchyExtractionCandidate, HierarchyExtractionError> {
        if self.topology_version != plan.topology_version {
            return Err(HierarchyExtractionError::InvalidConnectivity(
                "the schematic changed after the hierarchy preview was created".to_owned(),
            ));
        }
        let selected = plan
            .source_component_ids
            .iter()
            .copied()
            .collect::<HashSet<_>>();
        if *self.selected_components != selected || self.selected_count != selected.len() {
            return Err(HierarchyExtractionError::SelectInstances);
        }

        let mut child = HierarchyDocument::new(
            SchematicDocument::default(),
            SchematicIdentity::with_cursor(1),
        );
        child.document.grid_size = self.document.grid_size;
        child.document.document_policy = self.document.document_policy;
        for component in self
            .document
            .components
            .iter()
            .filter(|component| selected.contains(&component.id))
        {
            let mut moved = component.clone();
            moved.pos = checked_sub(moved.pos, plan.origin)?;
            child.document.components.push(moved);
        }
        child.repair_document();

        for net in &plan.nets {
            for path in &net.paths {
                let translated = path
                    .iter()
                    .map(|point| checked_sub(*point, plan.origin))
                    .collect::<Result<Vec<_>, _>>()?;
                if translated.len() >= 2 {
                    child.add_wire(translated);
                }
            }
            for junction in &net.child_junctions {
                child.add_junction(checked_sub(*junction, plan.origin)?);
            }
            for label in &net.child_labels {
                child.copy_net_label(checked_sub(label.pos, plan.origin)?, label);
            }
        }
        let mut named = Vec::new();
        for net in plan
            .nets
            .iter()
            .filter(|net| !net.boundary && !net.global_ground)
            .filter(|net| !auto_net_name(&net.source_name))
            .filter(|net| {
                !net.child_labels
                    .iter()
                    .any(|label| label.name.eq_ignore_ascii_case(&net.source_name))
            })
        {
            let position = checked_sub(net.selected_points[0], plan.origin)?;
            named.push(child.add_net_label(position, net.source_name.clone()));
        }

        for net in plan.nets.iter().filter(|net| net.global_ground) {
            let selected_ground_is_moved = self.document.components.iter().any(|component| {
                selected.contains(&component.id)
                    && component.kind == ComponentType::Ground
                    && component
                        .terminal_positions()
                        .iter()
                        .any(|(_, point)| plan.point_to_net.get(point) == Some(&net.source_name))
            });
            if !selected_ground_is_moved {
                let terminal = checked_sub(net.selected_points[0], plan.origin)?;
                let component_y = terminal
                    .y
                    .checked_add(10)
                    .ok_or(HierarchyExtractionError::CoordinateOverflow)?;
                child.add_component(ComponentType::Ground, Point::new(terminal.x, component_y));
            }
        }

        child.repair_document();
        let selected_child_terminals = plan
            .source_terminals
            .iter()
            .filter(|terminal| selected.contains(&terminal.component_id))
            .map(|terminal| {
                Ok((
                    terminal.component_id,
                    terminal.terminal_name.clone(),
                    checked_sub(terminal.point, plan.origin)?,
                ))
            })
            .collect::<Result<Vec<_>, HierarchyExtractionError>>()?;
        let child_terminals = |child: &HierarchyDocument| {
            let mut terminals = selected_child_terminals.clone();
            terminals.extend(
                child
                    .document
                    .components
                    .iter()
                    .filter(|component| !selected.contains(&component.id))
                    .flat_map(|component| {
                        component
                            .terminal_positions()
                            .into_iter()
                            .map(move |(name, point)| (component.id, name.to_owned(), point))
                    }),
            );
            terminals
        };
        let source_terminals = plan
            .source_terminals
            .iter()
            .map(|terminal| terminal.point)
            .collect::<HashSet<_>>();
        let cut_in_source = |point: Point| point_is_cut(self.document, &source_terminals, point);
        // The cut ends go before the ports are set, so a port stands beside
        // its pin where a cut wire led away from it.
        let resting = child_terminals(&child)
            .iter()
            .map(|(_, _, point)| *point)
            .collect();
        prune_cut_wire_ends(&mut child, &resting, |point| {
            checked_add(point, plan.origin).is_some_and(cut_in_source)
        });
        place_child_ports(&mut child, plan)?;
        child.repair_document();
        let sides = placed_label_sides(
            LabelGround::of(&child.document, &|_| false),
            &named,
            &symbol,
        );
        stand_labels(&mut child.document, sides);

        let child_only_nets = plan
            .nets
            .iter()
            .filter(|net| !net.boundary && !net.global_ground)
            .map(|net| net.source_name.as_str())
            .collect::<HashSet<_>>();
        let mut parent = HierarchyDocument::new(self.document.clone(), self.identity.clone());
        parent
            .document
            .components
            .retain(|component| !selected.contains(&component.id));
        // A ground wire no part left on the sheet reaches went into the cell,
        // with what stands on it.
        let ground_wires = plan
            .nets
            .iter()
            .filter(|net| net.global_ground)
            .filter_map(|net| {
                let source = plan.source_segments_by_net.get(&net.source_name)?;
                Some((net.source_name.as_str(), (source, &net.parent_segments)))
            })
            .collect::<HashMap<_, _>>();
        let on_any = |point: Point, segments: &[(Point, Point)]| {
            segments
                .iter()
                .any(|(start, end)| point_on_segment(point, *start, *end))
        };
        let moved_ground = |point: Point| {
            self.net_name_at_point(point, plan)
                .and_then(|net| ground_wires.get(net))
                .is_some_and(|(source, kept)| on_any(point, source) && !on_any(point, kept))
        };
        parent.document.wires.retain(|wire| {
            !wire.points.iter().any(|point| {
                self.net_name_at_point(*point, plan)
                    .is_some_and(|net| child_only_nets.contains(net))
            }) && !wire.points.iter().all(|point| moved_ground(*point))
        });
        parent.document.junctions.retain(|junction| {
            self.net_name_at_point(junction.pos, plan)
                .is_none_or(|net| !child_only_nets.contains(net))
                && !moved_ground(junction.pos)
        });
        parent.document.net_labels.retain(|label| {
            self.net_name_at_point(label.pos, plan)
                .is_none_or(|net| !child_only_nets.contains(net))
                && !moved_ground(label.pos)
        });
        // A ground the cell takes stays on the sheet as well where parts left
        // there reach it and no other ground serves them, or they would float.
        let kept_terminals = plan
            .source_terminals
            .iter()
            .filter(|terminal| !selected.contains(&terminal.component_id))
            .map(|terminal| terminal.point)
            .collect::<HashSet<_>>();
        let grounds_left = |island: &[(Point, Point)], point: Point| {
            parent
                .document
                .components
                .iter()
                .filter(|component| component.kind == ComponentType::Ground)
                .flat_map(Component::terminal_positions)
                .any(|(_, ground)| ground == point || on_any(ground, island))
        };
        let mut grounds_kept = Vec::new();
        for ground in self.document.components.iter().filter(|component| {
            selected.contains(&component.id) && component.kind == ComponentType::Ground
        }) {
            let still_needed = ground.terminal_positions().into_iter().any(|(_, point)| {
                let Some((_, kept)) = self
                    .net_name_at_point(point, plan)
                    .and_then(|net| ground_wires.get(net))
                else {
                    return kept_terminals.contains(&point) && !grounds_left(&[], point);
                };
                let island = segments_reached_from(kept, &[point]);
                (kept_terminals.contains(&point) || !island.is_empty())
                    && !grounds_left(&island, point)
            });
            if still_needed {
                grounds_kept.push(ground.clone());
            }
        }
        for mut ground in grounds_kept {
            ground.id = parent.identity.allocate(&parent.document);
            parent.document.components.push(ground);
            parent.topology_changes = parent.topology_changes.wrapping_add(1);
        }

        let ports = plan
            .ports
            .iter()
            .map(|port| PortSpec {
                name: port.name.clone(),
                direction: port.direction,
            })
            .collect::<Vec<_>>();
        // The instance is a plain instance of the new cell; its pins stand
        // where the cell's symbol puts them, each on the edge facing its
        // net. `drawn` is that block, for placing and wiring it here.
        let mut binding = LibraryCellInstance::new(library, cell, view);
        binding.bind_interface(&ports);
        let mut drawn = binding.clone();
        drawn.terminal_roles = plan.interface_pins().iter().map(|pin| pin.role).collect();
        let cleared = self.without_cut_ends(&parent, plan, &cut_in_source);
        let letters = sheet_letters(&parent.document, &symbol);
        let own_symbol = ResolvedCellSymbol::from_authored_document(
            generated_interface_document(&ports, &plan.interface_pins(), |_| None),
            &ports,
        );
        let placement = hierarchy_instance_position(
            &parent,
            plan,
            cleared.as_ref(),
            (&drawn, &own_symbol),
            &letters,
        )?;
        let InstancePlacement {
            position: instance_pos,
            routes: parent_routes,
            moves: run_moves,
            on_cleared,
        } = placement;
        if let Some((sheet, _)) = cleared.filter(|_| on_cleared) {
            parent = sheet;
        }
        // A kept wire the block stands in line with runs on to its pin, cut
        // back or carried on along its own line.
        for (anchor, pin) in run_moves {
            let end = parent.document.wires.iter_mut().find_map(|wire| {
                let index = if wire.points.first() == Some(&anchor) {
                    0
                } else {
                    wire.points.len().checked_sub(1)?
                };
                wire.points.get_mut(index).filter(|end| **end == anchor)
            });
            if let Some(end) = end {
                *end = pin;
                parent.topology_changes = parent.topology_changes.wrapping_add(1);
            }
        }
        // The block stands as its pins were faced: a turn or flip left over
        // from placing parts would put a pin on the side away from its net.
        let instance_id =
            parent.add_library_cell_component(instance_pos, binding.clone(), Rotation::R0, false);
        let instance = parent
            .document
            .components
            .iter()
            .find(|component| component.id == instance_id)
            .expect("new hierarchy instance exists");
        let instance_name = instance.name.clone();
        let instance_terminals = Component::new(instance_id, instance.kind, instance.pos)
            .with_library_cell(drawn)
            .terminal_positions()
            .into_iter()
            .map(|(name, point)| (name.to_owned(), point))
            .collect::<Vec<_>>();
        if instance_terminals.len() != plan.ports.len() {
            return Err(HierarchyExtractionError::CandidateConnectivity(
                "the generated hierarchy symbol does not match the inferred interface".to_owned(),
            ));
        }
        for route in parent_routes {
            if route.len() >= 2 {
                let end = route[route.len() - 1];
                parent.add_wire(route);
                // A wire that meets a kept one where it turns, or on a pin,
                // joins it there.
                let pin = usize::from(kept_terminals.contains(&end));
                if wire_arms_at(&parent.document, end) + pin >= 3 {
                    parent.add_junction(end);
                }
            }
        }
        parent.topology_changes = parent.topology_changes.wrapping_add(1);
        parent.repair_document();
        let mut parent_terminals = plan
            .source_terminals
            .iter()
            .filter(|terminal| !selected.contains(&terminal.component_id))
            .map(|terminal| {
                (
                    terminal.component_id,
                    terminal.terminal_name.clone(),
                    terminal.point,
                )
            })
            .collect::<Vec<_>>();
        let instance_pins = instance_terminals
            .iter()
            .map(|(_, point)| *point)
            .collect::<Vec<_>>();
        parent_terminals.extend(
            instance_terminals
                .into_iter()
                .map(|(name, point)| (instance_id, name, point)),
        );
        // The grounds kept on the sheet beside the parts that need them.
        parent_terminals.extend(
            parent
                .document
                .components
                .iter()
                .filter(|component| {
                    component.id != instance_id
                        && !plan
                            .source_terminals
                            .iter()
                            .any(|terminal| terminal.component_id == component.id)
                })
                .flat_map(|component| {
                    component
                        .terminal_positions()
                        .into_iter()
                        .map(move |(name, point)| (component.id, name.to_owned(), point))
                }),
        );
        prune_cut_wire_ends(
            &mut parent,
            &parent_terminals
                .iter()
                .map(|(_, _, point)| *point)
                .collect(),
            cut_in_source,
        );

        Ok(HierarchyExtractionCandidate {
            parent,
            child,
            instance_id,
            instance_name,
            binding,
            instance_pins,
        })
    }

    /// `parent` without the wire ends the extraction cut, each boundary net's
    /// wire ending where something on the sheet still rests on it, and the
    /// plan that joins the block's pins there. A wire that only led to a part
    /// now in the cell gives its place to the block. None where that would
    /// leave a net nothing to join.
    fn without_cut_ends(
        &self,
        parent: &HierarchyDocument,
        plan: &HierarchyExtractionPlan,
        cut: &impl Fn(Point) -> bool,
    ) -> Option<(HierarchyDocument, HierarchyExtractionPlan)> {
        let mut sheet = HierarchyDocument {
            document: parent.document.clone(),
            identity: parent.identity.clone(),
            topology_changes: parent.topology_changes,
        };
        let terminals = kept_terminals(parent, plan);
        let trimmed = prune_cut_wire_ends(&mut sheet, &terminals, cut);
        let mut plan = plan.clone();
        for port in &mut plan.ports {
            while let Some(end) = trimmed.get(&port.parent_anchor) {
                port.parent_anchor = *end;
            }
            let anchor = port.parent_anchor;
            if wire_arms_at(&sheet.document, anchor) == 0
                && !rests_on_point(&sheet.document, &terminals, anchor)
            {
                return None;
            }
        }
        let mut kept = HashMap::<String, Vec<(Point, Point)>>::new();
        for wire in &sheet.document.wires {
            let net = (wire.points.iter()).find_map(|point| self.net_name_at_point(*point, &plan));
            if let Some(net) = net {
                kept.entry(net.to_owned())
                    .or_default()
                    .extend(wire.points.windows(2).map(|pair| (pair[0], pair[1])));
            }
        }
        for net in (plan.nets.iter_mut()).filter(|net| net.boundary || net.global_ground) {
            net.parent_segments = kept.remove(&net.source_name).unwrap_or_default();
        }
        Some((sheet, plan))
    }

    fn net_name_at_point<'a>(
        &self,
        point: Point,
        plan: &'a HierarchyExtractionPlan,
    ) -> Option<&'a str> {
        plan.point_to_net.get(&point).map(String::as_str)
    }
}

/// What one pin of a placed part carries: how the design types it, and what
/// the deck's card for the part puts on its net.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSignal {
    /// The discipline Create hierarchy and the design rules read: logic for a pin that reads or drives a logic level.
    pub discipline: PortDiscipline,
    /// What the part's own card puts on the pin's net, where that card
    /// decides it: a converter's word, clock and flags are event ports of
    /// its code model. None where the pin is a plain node or a master's
    /// ports decide.
    pub carrier: Option<PortCarrier>,
}

/// What `terminal_name` of `component` carries: the one answer to whether a
/// built-in pin is digital. A converter's word, clock and flags are logic in
/// the design and on their nets. A functional logic part's logic pins are
/// logic in the design, but its subcircuit runs them as analog levels, so
/// their nets stay electrical. A generated Verilog-A model's terminals take
/// the disciplines it declares. Hierarchical instances are resolved against
/// their master's interface by the application, which holds the project and
/// library authority the schematic core does not.
pub fn terminal_signal(component: &Component, terminal_name: &str) -> TerminalSignal {
    let designed = |discipline| TerminalSignal {
        discipline,
        carrier: None,
    };
    let Some(binding) = component.library_cell.as_ref() else {
        return designed(PortDiscipline::Electrical);
    };
    if binding.is_builtin_converter() {
        let discipline = super::converter_catalog::converter_pin_discipline(terminal_name);
        let carrier = if discipline == PortDiscipline::Logic {
            PortCarrier::Logic
        } else {
            PortCarrier::Electrical
        };
        return TerminalSignal {
            discipline,
            carrier: Some(carrier),
        };
    }
    if binding.is_builtin_functional()
        && let Ok(descriptor) =
            super::functional_catalog::validate_builtin_functional_binding(binding)
    {
        let logic = super::functional_catalog::functional_pin_is_logic(
            descriptor,
            &component.params,
            terminal_name,
        );
        return designed(if logic {
            PortDiscipline::Logic
        } else {
            PortDiscipline::Electrical
        });
    }
    if binding.is_generated_veriloga()
        && let Ok(descriptor) =
            super::generated_veriloga_catalog::validate_generated_veriloga_binding(binding)
        && let Some(terminal) = descriptor
            .terminals
            .iter()
            .find(|terminal| terminal.name.eq_ignore_ascii_case(terminal_name))
    {
        return designed(match terminal.discipline.to_ascii_lowercase().as_str() {
            "logic" | "digital" => PortDiscipline::Logic,
            "wreal" | "real" => PortDiscipline::Wreal,
            "thermal" | "temperature" | "heat" => PortDiscipline::Thermal,
            _ => PortDiscipline::Electrical,
        });
    }
    designed(PortDiscipline::Electrical)
}

/// Best available terminal direction. Bound LCV contracts are authoritative;
/// built-in active devices provide conservative electrical intent and passive
/// or ambiguous terminals remain bidirectional.
pub fn hierarchy_terminal_direction(
    component: &Component,
    terminal_name: &str,
) -> Option<PortDirection> {
    if let Some(binding) = component.library_cell.as_ref()
        && binding.terminal_dirs.len() == binding.terminal_order.len()
        && let Some(index) = binding
            .terminal_order
            .iter()
            .position(|name| name.eq_ignore_ascii_case(terminal_name))
    {
        return binding.terminal_dirs.get(index).copied();
    }
    let terminal = terminal_name.to_ascii_lowercase();
    match component.kind {
        ComponentType::OpAmp => match terminal.as_str() {
            "out" => Some(PortDirection::Out),
            "in+" | "in-" => Some(PortDirection::In),
            _ => None,
        },
        ComponentType::Vcvs | ComponentType::Vccs | ComponentType::Ccvs | ComponentType::Cccs => {
            if terminal.starts_with('c') {
                Some(PortDirection::In)
            } else if terminal.starts_with('o') {
                Some(PortDirection::Out)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn inferred_direction(
    source_name: &str,
    terminals: &[&HierarchyExtractionTerminal],
) -> PortDirection {
    let lower = source_name.to_ascii_lowercase();
    if source_name == "0"
        || [
            "vdd", "vss", "vcc", "vee", "gnd", "ground", "avdd", "avss", "dvdd", "dvss",
        ]
        .iter()
        .any(|rail| lower == *rail)
    {
        return PortDirection::Supply;
    }
    let directions = terminals
        .iter()
        .filter_map(|terminal| terminal.direction)
        .collect::<HashSet<_>>();
    if directions.contains(&PortDirection::Supply) {
        PortDirection::Supply
    } else if directions.len() == 1 {
        *directions.iter().next().expect("one direction")
    } else {
        PortDirection::InOut
    }
}

fn inferred_discipline(
    source_name: &str,
    terminals: &[&HierarchyExtractionTerminal],
) -> Result<PortDiscipline, HierarchyExtractionError> {
    let disciplines = terminals
        .iter()
        .map(|terminal| terminal.discipline)
        .collect::<HashSet<_>>();
    if disciplines.len() == 1 {
        return Ok(*disciplines.iter().next().expect("one discipline"));
    }
    let detail = disciplines
        .iter()
        .map(|discipline| discipline.keyword())
        .collect::<Vec<_>>()
        .join(", ");
    Err(HierarchyExtractionError::InvalidConnectivity(format!(
        "boundary net '{source_name}' mixes incompatible disciplines ({detail})"
    )))
}

/// Which of an unnamed net's `pins` names its port: the first that is not a
/// transistor's body, since a body tied to its source is not what the net is
/// for.
pub(super) fn naming_pin<'a>(
    components: &[&Component],
    pins: &[&'a HierarchyExtractionTerminal],
) -> &'a HierarchyExtractionTerminal {
    // A bipolar transistor's base is "B" too; only a part with a gate has a body.
    let is_body = |pin: &HierarchyExtractionTerminal| {
        pin.terminal_name == "B"
            && components
                .iter()
                .find(|component| component.id == pin.component_id)
                .is_some_and(|part| {
                    part.terminal_positions()
                        .iter()
                        .any(|(name, _)| *name == "G")
                })
    };
    pins.iter().find(|pin| !is_body(pin)).unwrap_or(&pins[0])
}

/// A boundary port is named after the net it carries when the author named
/// that net. An unnamed net lends it one of its selected pins instead: its
/// automatic name ("net3") would collide with the child's own unnamed nets,
/// which are numbered afresh inside the child.
pub(super) fn inferred_port_name(
    source_name: &str,
    components: &[&Component],
    first: &HierarchyExtractionTerminal,
    ordinal: usize,
) -> String {
    if source_name == "0" {
        return "VSS".to_owned();
    }
    if !auto_net_name(source_name) {
        return sanitize_identifier(source_name);
    }
    let instance = components
        .iter()
        .find(|component| component.id == first.component_id)
        .map_or("PORT", |component| component.name.as_str());
    let terminal = terminal_word(&first.terminal_name);
    let inferred = if terminal.is_empty() {
        sanitize_identifier(instance)
    } else {
        sanitize_identifier(&format!("{instance}_{terminal}"))
    };
    if inferred.is_empty() {
        format!("PORT{ordinal}")
    } else {
        inferred
    }
}

/// A terminal as a port name can carry it. "+" and "-" are a two-terminal
/// device's positive and negative ends, read as "p" and "n"; any other
/// symbol is dropped. Sanitised to underscores instead, a resistor's "+"
/// made the port "R1__".
fn terminal_word(terminal: &str) -> String {
    match terminal.trim() {
        "+" => "p".to_owned(),
        "-" => "n".to_owned(),
        other => other
            .chars()
            .filter(|character| character.is_ascii_alphanumeric() || *character == '_')
            .collect(),
    }
}

/// The mean of `points`, if there are any.
fn mean_point(points: &[Point]) -> Option<Point> {
    let count = i64::try_from(points.len())
        .ok()
        .filter(|count| *count > 0)?;
    let (x, y) = points.iter().fold((0i64, 0i64), |(x, y), point| {
        (x + i64::from(point.x), y + i64::from(point.y))
    });
    Some(Point::new(
        i32::try_from(x / count).ok()?,
        i32::try_from(y / count).ok()?,
    ))
}

/// The edge a block pin stands on. A rail keeps its edge; any other pin
/// faces the way its net goes, `toward_x` from the block, and keeps
/// `inferred` when the net goes straight up or down.
fn facing_side(inferred: SymbolPinSide, toward_x: i64) -> SymbolPinSide {
    match inferred {
        SymbolPinSide::Top | SymbolPinSide::Bottom => inferred,
        _ if toward_x < 0 => SymbolPinSide::Left,
        _ if toward_x > 0 => SymbolPinSide::Right,
        _ => inferred,
    }
}

pub(super) fn auto_net_name(source_name: &str) -> bool {
    source_name.strip_prefix("net").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|character| character.is_ascii_digit())
    })
}

fn sanitize_identifier(raw: &str) -> String {
    let mut value = raw
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '$' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if value
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        value.insert_str(0, "N_");
    }
    value.truncate(128);
    value
}

pub(super) fn unique_port_name(base: String, reserved: &mut HashSet<String>) -> String {
    let base = if base.is_empty() {
        "PORT".to_owned()
    } else {
        base
    };
    if reserved.insert(base.to_ascii_lowercase()) {
        return base;
    }
    (2..)
        .map(|index| {
            let suffix = format!("_{index}");
            let budget = 128usize.saturating_sub(suffix.len());
            format!(
                "{}{}",
                base.chars().take(budget).collect::<String>(),
                suffix
            )
        })
        .find(|candidate| reserved.insert(candidate.to_ascii_lowercase()))
        .expect("the interface identifier namespace is unbounded")
}

fn snapped_selection_center(
    components: &[&Component],
    grid: i32,
) -> Result<Point, HierarchyExtractionError> {
    let min_x = components
        .iter()
        .map(|component| component.pos.x)
        .min()
        .unwrap_or(0);
    let max_x = components
        .iter()
        .map(|component| component.pos.x)
        .max()
        .unwrap_or(0);
    let min_y = components
        .iter()
        .map(|component| component.pos.y)
        .min()
        .unwrap_or(0);
    let max_y = components
        .iter()
        .map(|component| component.pos.y)
        .max()
        .unwrap_or(0);
    let x = min_x
        .checked_add(max_x)
        .ok_or(HierarchyExtractionError::CoordinateOverflow)?
        / 2;
    let y = min_y
        .checked_add(max_y)
        .ok_or(HierarchyExtractionError::CoordinateOverflow)?
        / 2;
    let pitch = grid.max(1);
    Ok(Point::new((x / pitch) * pitch, (y / pitch) * pitch))
}

fn retained_net_geometry(
    terminals: &[Point],
    segments: &[(Point, Point)],
    include_all: bool,
    external_terminal_points: &HashSet<Point>,
) -> Vec<Vec<Point>> {
    if segments.is_empty() {
        return Vec::new();
    }
    if include_all {
        return segments
            .iter()
            .filter_map(|(start, end)| (*start != *end).then_some(vec![*start, *end]))
            .collect();
    }

    // Preserve every authored segment in each selected physical island. A
    // named net can contain disconnected islands, so boundary/global nets do
    // not pull unrelated parent-only geometry into the child.
    let graph = split_segment_graph(segments, terminals);
    let mut queue = VecDeque::new();
    let mut retained_points = HashSet::new();
    for terminal in terminals {
        if graph.contains_key(terminal) && retained_points.insert(*terminal) {
            queue.push_back(*terminal);
        }
    }
    while let Some(point) = queue.pop_front() {
        for neighbor in graph.get(&point).into_iter().flatten() {
            // A boundary wire remains in the parent. Do not copy the edge
            // entering an unselected terminal into the child; the new
            // explicit port connects at the selected-side anchor instead.
            if external_terminal_points.contains(neighbor) {
                continue;
            }
            if retained_points.insert(*neighbor) {
                queue.push_back(*neighbor);
            }
        }
    }

    let graph_points = graph.keys().copied().collect::<Vec<_>>();
    let mut retained = Vec::new();
    for &(start, end) in segments {
        let mut split_points = graph_points
            .iter()
            .copied()
            .filter(|point| point_on_segment(*point, start, end))
            .collect::<Vec<_>>();
        if start.x == end.x {
            split_points.sort_by_key(|point| point.y);
        } else {
            split_points.sort_by_key(|point| point.x);
        }
        let kept = split_points
            .windows(2)
            .filter(|pair| retained_points.contains(&pair[0]) && retained_points.contains(&pair[1]))
            .map(|pair| (pair[0], pair[1]))
            .collect::<Vec<_>>();
        if kept.len() == split_points.len().saturating_sub(1) {
            retained.push(vec![start, end]);
        } else {
            retained.extend(
                kept.into_iter()
                    .filter(|(a, b)| a != b)
                    .map(|(a, b)| vec![a, b]),
            );
        }
    }
    retained
}

/// How many wire arms meet at `point`: one for a wire ending there, two for
/// one running through it.
fn wire_arms_at(document: &SchematicDocument, point: Point) -> usize {
    document
        .wires
        .iter()
        .flat_map(|wire| wire.points.windows(2))
        .filter(|pair| point_on_segment(point, pair[0], pair[1]))
        .map(|pair| {
            if point == pair[0] || point == pair[1] {
                1
            } else {
                2
            }
        })
        .sum()
}

/// Whether something other than a wire rests at `point`: a pin, a bus tap, a
/// net label or a junction.
fn rests_on_point(document: &SchematicDocument, terminals: &HashSet<Point>, point: Point) -> bool {
    terminals.contains(&point)
        || document
            .bus_taps
            .iter()
            .any(|tap| tap.connection_point == point)
        || document.net_labels.iter().any(|label| label.pos == point)
        || document
            .junctions
            .iter()
            .any(|junction| junction.pos == point)
}

/// Whether a wire ends at `point` touching nothing else.
fn open_wire_end(document: &SchematicDocument, terminals: &HashSet<Point>, point: Point) -> bool {
    wire_arms_at(document, point) == 1 && !rests_on_point(document, terminals, point)
}

/// Whether a wire passes or ends at `point` in `document` and something
/// there carries it on: where an extraction leaves that wire end open, it
/// cut the end, which the drawing did not leave open itself.
fn point_is_cut(document: &SchematicDocument, terminals: &HashSet<Point>, point: Point) -> bool {
    wire_arms_at(document, point) > 0 && !open_wire_end(document, terminals, point)
}

/// Trim every wire end the extraction left open back to where something
/// still rests on the wire, a pin, another wire, a tap, a label or a
/// junction, and drop a wire that reaches nothing. `cut` says whether an
/// open end was cut by the extraction; an end the drawing left open stays.
/// Returns where each trimmed end now is.
fn prune_cut_wire_ends(
    document: &mut HierarchyDocument,
    terminals: &HashSet<Point>,
    cut: impl Fn(Point) -> bool,
) -> HashMap<Point, Point> {
    let mut trimmed = HashMap::new();
    loop {
        let open = document
            .document
            .wires
            .iter()
            .enumerate()
            .find_map(|(index, wire)| {
                let first = *wire.points.first()?;
                let last = *wire.points.last()?;
                [(first, false), (last, true)]
                    .into_iter()
                    .find(|(end, _)| {
                        open_wire_end(&document.document, terminals, *end) && cut(*end)
                    })
                    .map(|(_, from_last)| (index, from_last))
            });
        let Some((index, from_last)) = open else {
            return trimmed;
        };
        let wire = &document.document.wires[index];
        let mut walk = wire.points.clone();
        if from_last {
            walk.reverse();
        }
        let others = OtherWires {
            wires: &document.document.wires,
            skip: index,
        };
        // The first point along the wire, after its open end, that
        // something else rests on.
        let rest = walk.windows(2).enumerate().find_map(|(segment, pair)| {
            let (start, end) = (pair[0], pair[1]);
            let mut resting = others
                .vertices()
                .chain(terminals.iter().copied())
                .chain(
                    document
                        .document
                        .bus_taps
                        .iter()
                        .map(|tap| tap.connection_point),
                )
                .chain(document.document.net_labels.iter().map(|label| label.pos))
                .chain(
                    document
                        .document
                        .junctions
                        .iter()
                        .map(|junction| junction.pos),
                )
                .chain(others.touches(end).then_some(end))
                .filter(|point| *point != walk[0] && point_on_segment(*point, start, end))
                .collect::<Vec<_>>();
            resting.sort_by_key(|point| (point.x - start.x).abs() + (point.y - start.y).abs());
            resting.first().map(|point| (segment, *point))
        });
        let (removed, kept) = match rest {
            Some((segment, point)) => {
                trimmed.insert(walk[0], point);
                let mut removed = walk[..=segment].to_vec();
                removed.push(point);
                let mut kept = vec![point];
                kept.extend(
                    walk[segment + 1..]
                        .iter()
                        .copied()
                        .filter(|next| *next != point),
                );
                (removed, kept)
            }
            None => (walk, Vec::new()),
        };
        if kept.len() < 2 {
            document.document.wires.remove(index);
        } else {
            let mut kept = kept;
            if from_last {
                kept.reverse();
            }
            document.document.wires[index].points = kept;
        }
        // A junction left on the trimmed run, or where fewer than three arms
        // now meet, marks nothing.
        let remaining = &document.document;
        let lone = remaining
            .junctions
            .iter()
            .filter(|junction| {
                let on_trimmed = removed
                    .windows(2)
                    .any(|pair| point_on_segment(junction.pos, pair[0], pair[1]));
                on_trimmed
                    && wire_arms_at(remaining, junction.pos)
                        + usize::from(terminals.contains(&junction.pos))
                        < 3
            })
            .map(|junction| junction.id)
            .collect::<HashSet<_>>();
        document
            .document
            .junctions
            .retain(|junction| !lone.contains(&junction.id));
        document.topology_changes = document.topology_changes.wrapping_add(1);
    }
}

/// The wires of a document but one, as a trimmed wire's neighbours.
struct OtherWires<'a> {
    wires: &'a [super::wire::Wire],
    skip: usize,
}

impl OtherWires<'_> {
    fn others(&self) -> impl Iterator<Item = &super::wire::Wire> {
        self.wires
            .iter()
            .enumerate()
            .filter(move |(index, _)| *index != self.skip)
            .map(|(_, wire)| wire)
    }

    fn vertices(&self) -> impl Iterator<Item = Point> + '_ {
        self.others().flat_map(|wire| wire.points.iter().copied())
    }

    /// Whether one of these wires passes or ends at `point`.
    fn touches(&self, point: Point) -> bool {
        self.others()
            .flat_map(|wire| wire.points.windows(2))
            .any(|pair| point_on_segment(point, pair[0], pair[1]))
    }
}

/// The segments of every island of `segments` that one of `seeds` lies on.
fn segments_reached_from(segments: &[(Point, Point)], seeds: &[Point]) -> Vec<(Point, Point)> {
    let graph = split_segment_graph(segments, seeds);
    let mut reached = HashSet::new();
    let mut queue = seeds
        .iter()
        .copied()
        .filter(|seed| graph.contains_key(seed))
        .collect::<VecDeque<_>>();
    reached.extend(queue.iter().copied());
    while let Some(point) = queue.pop_front() {
        for neighbor in graph.get(&point).into_iter().flatten() {
            if reached.insert(*neighbor) {
                queue.push_back(*neighbor);
            }
        }
    }
    segments
        .iter()
        .copied()
        .filter(|(start, _)| reached.contains(start))
        .collect()
}

fn split_segment_graph(
    segments: &[(Point, Point)],
    terminals: &[Point],
) -> HashMap<Point, Vec<Point>> {
    let mut graph = HashMap::<Point, Vec<Point>>::new();
    let mut candidates = terminals.to_vec();
    candidates.extend(segments.iter().flat_map(|(a, b)| [*a, *b]));
    candidates.sort_by_key(|point| (point.x, point.y));
    candidates.dedup();
    for &(a, b) in segments {
        let mut points = candidates
            .iter()
            .copied()
            .filter(|point| point_on_segment(*point, a, b))
            .collect::<Vec<_>>();
        if a.x == b.x {
            points.sort_by_key(|point| point.y);
        } else {
            points.sort_by_key(|point| point.x);
        }
        for pair in points.windows(2) {
            if pair[0] != pair[1] {
                graph.entry(pair[0]).or_default().push(pair[1]);
                graph.entry(pair[1]).or_default().push(pair[0]);
            }
        }
    }
    graph
}

fn place_child_ports(
    child: &mut HierarchyDocument,
    plan: &HierarchyExtractionPlan,
) -> Result<(), HierarchyExtractionError> {
    if plan.ports.is_empty() {
        return Ok(());
    }
    let obstacles = child
        .document
        .components
        .iter()
        .map(|component| {
            let source = plan
                .source_component_bounds
                .get(&component.id)
                .copied()
                .unwrap_or_else(|| {
                    let translated = component.bounding_box();
                    (
                        translated.0.saturating_add(plan.origin.x),
                        translated.1.saturating_add(plan.origin.y),
                        translated.2.saturating_add(plan.origin.x),
                        translated.3.saturating_add(plan.origin.y),
                    )
                });
            Ok((
                component.id,
                (
                    source
                        .0
                        .checked_sub(plan.origin.x)
                        .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
                    source
                        .1
                        .checked_sub(plan.origin.y)
                        .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
                    source
                        .2
                        .checked_sub(plan.origin.x)
                        .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
                    source
                        .3
                        .checked_sub(plan.origin.y)
                        .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
                ),
            ))
        })
        .collect::<Result<Vec<_>, HierarchyExtractionError>>()?;
    let min_x = obstacles
        .iter()
        .map(|(_, bounds)| bounds.0)
        .min()
        .unwrap_or(-20);
    let max_x = obstacles
        .iter()
        .map(|(_, bounds)| bounds.2)
        .max()
        .unwrap_or(20);
    let min_y = obstacles
        .iter()
        .map(|(_, bounds)| bounds.1)
        .min()
        .unwrap_or(-20);
    let max_y = obstacles
        .iter()
        .map(|(_, bounds)| bounds.3)
        .max()
        .unwrap_or(20);
    let pitch = child.document.grid_size.max(10).saturating_mul(2);
    let grid = child.document.grid_size.max(1);
    let mut port_routes = Vec::<Vec<Point>>::new();
    let mut left = 0i32;
    let mut right = 0i32;
    let mut rail = 0i32;
    for (index, port) in plan.ports.iter().enumerate() {
        let anchor = checked_sub(port.parent_anchor, plan.origin)?;
        let anchor_component_ids = plan
            .source_terminals
            .iter()
            .filter(|source| {
                source.point == port.parent_anchor
                    && plan.source_component_ids.contains(&source.component_id)
            })
            .map(|source| source.component_id)
            .collect::<HashSet<_>>();
        // Beside the pin the port reaches, out from its part the way the pin
        // leads, in line with it and as close as the drawing allows: past
        // the end of a wire that already leads straight out of the pin.
        let pin_part = plan
            .source_terminals
            .iter()
            .find(|source| {
                source.point == port.parent_anchor
                    && plan.source_component_ids.contains(&source.component_id)
            })
            .map(|source| source.component_id);
        let beside = pin_part.and_then(|part| {
            let rect = obstacles.iter().find(|(id, _)| *id == part)?.1;
            let position = child
                .document
                .components
                .iter()
                .find(|component| component.id == part)?
                .pos;
            let outward = pin_outward(anchor, rect, position)?;
            let start = straight_run_end(&child.document.wires, anchor, outward);
            (1..=8).find_map(|pitches| {
                let terminal = offset_by(start, outward, pitch.checked_mul(pitches)?)?;
                let flag_end = offset_by(terminal, outward, PORT_FLAG_LENGTH)?;
                let footprint = [start, flag_end];
                let clear = !obstacles
                    .iter()
                    .any(|(_, rect)| segment_intersects_rect((terminal, flag_end), *rect))
                    && child.document.wires.iter().all(|wire| {
                        wire.points
                            .windows(2)
                            .all(|pair| meets_only_at((start, flag_end), (pair[0], pair[1]), start))
                    })
                    && child_route_is_safe(
                        &footprint,
                        start,
                        &port.source_net,
                        plan,
                        &obstacles,
                        &anchor_component_ids,
                        &port_routes,
                    );
                clear.then_some((terminal, outward, vec![start, terminal]))
            })
        });
        let (terminal, outward, route) = if let Some(beside) = beside {
            beside
        } else {
            let (terminal, outward) = match port.direction {
                PortDirection::In => {
                    let y = exterior_slot(min_y, max_y, left, pitch);
                    left = left.saturating_add(1);
                    (Point::new(min_x.saturating_sub(40), y), Point::new(-1, 0))
                }
                PortDirection::Out | PortDirection::InOut => {
                    let y = exterior_slot(min_y, max_y, right, pitch);
                    right = right.saturating_add(1);
                    (Point::new(max_x.saturating_add(40), y), Point::new(1, 0))
                }
                PortDirection::Supply => {
                    let top = rail % 2 == 0;
                    let distance = rail / 2 + 1;
                    let offset = distance.saturating_mul(pitch);
                    rail = rail.saturating_add(1);
                    if top {
                        (
                            Point::new(min_x.saturating_sub(offset), min_y.saturating_sub(40)),
                            Point::new(0, -1),
                        )
                    } else {
                        (
                            Point::new(max_x.saturating_add(offset), max_y.saturating_add(40)),
                            Point::new(0, 1),
                        )
                    }
                }
            };
            let route = (0..32).find_map(|attempt| {
                let lane = index.saturating_add(attempt * plan.ports.len().max(1));
                let route = orthogonal_path(terminal, anchor, lane, grid);
                child_route_is_safe(
                    &route,
                    anchor,
                    &port.source_net,
                    plan,
                    &obstacles,
                    &anchor_component_ids,
                    &port_routes,
                )
                .then_some(route)
            });
            let Some(route) = route else {
                return Err(HierarchyExtractionError::NoPlacement);
            };
            (terminal, outward, route)
        };
        // The flag stands outside its terminal, its tip on the wire.
        let component_pos = offset_by(terminal, outward, PORT_FLAG_LENGTH / 2)
            .ok_or(HierarchyExtractionError::CoordinateOverflow)?;
        let id = child.add_component(ComponentType::Port, component_pos);
        let component = child
            .document
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("new child port exists");
        component.rotation = facing_rotation(outward);
        component.value.clone_from(&port.name);
        component.params = PortContract {
            direction: port.direction,
            signal_type: if port.direction == PortDirection::Supply {
                PortSignalType::Power
            } else if port.discipline == PortDiscipline::Logic {
                PortSignalType::Logic
            } else {
                PortSignalType::Analog
            },
            discipline: port.discipline,
            netlist_order: Some(index + 1),
            documentation: format!(
                "{} {} {} extracted hierarchy interface port",
                port.name,
                port.direction.keyword(),
                port.discipline.keyword()
            ),
        }
        .encoded_params();
        child.add_wire(route.clone());
        let mut footprint = route;
        footprint.extend(offset_by(terminal, outward, PORT_FLAG_LENGTH));
        port_routes.push(footprint);
    }
    Ok(())
}

/// How far a port's flag reaches out from its terminal.
const PORT_FLAG_LENGTH: i32 = 20;

/// The unit step out of a part `rect`, placed at `position`, the way its pin
/// at `pin` leads: off the edge the pin stands on, else away from the part's
/// origin along the longer axis.
fn pin_outward(pin: Point, rect: (i32, i32, i32, i32), position: Point) -> Option<Point> {
    if let Some(step) = outward_step(pin, rect, 1) {
        return Some(step);
    }
    let dx = i64::from(pin.x) - i64::from(position.x);
    let dy = i64::from(pin.y) - i64::from(position.y);
    if dx == 0 && dy == 0 {
        None
    } else if dx.abs() >= dy.abs() {
        Some(Point::new(if dx > 0 { 1 } else { -1 }, 0))
    } else {
        Some(Point::new(0, if dy > 0 { 1 } else { -1 }))
    }
}

/// Where the wires starting at `from` run on straight along the unit step
/// `direction`: `from` itself when none leads that way.
fn straight_run_end(wires: &[super::wire::Wire], from: Point, direction: Point) -> Point {
    // Each step goes strictly further along `direction`, so the walk ends.
    let ahead = |end: Point| {
        wires
            .iter()
            .flat_map(|wire| wire.points.windows(2))
            .find_map(|pair| {
                let other = if pair[0] == end {
                    pair[1]
                } else if pair[1] == end {
                    pair[0]
                } else {
                    return None;
                };
                let (dx, dy) = (
                    i64::from(other.x) - i64::from(end.x),
                    i64::from(other.y) - i64::from(end.y),
                );
                let (ux, uy) = (i64::from(direction.x), i64::from(direction.y));
                (dx * uy == dy * ux && dx * ux + dy * uy > 0).then_some(other)
            })
    };
    let mut end = from;
    while let Some(next) = ahead(end) {
        end = next;
    }
    end
}

/// `point` moved `distance` along the unit step `direction`.
fn offset_by(point: Point, direction: Point, distance: i32) -> Option<Point> {
    Some(Point::new(
        point.x.checked_add(direction.x.checked_mul(distance)?)?,
        point.y.checked_add(direction.y.checked_mul(distance)?)?,
    ))
}

/// The turn that sets a port's flag outward along `direction` from its
/// tip: the flag's tip is its terminal, on the left at no turn.
fn facing_rotation(direction: Point) -> Rotation {
    if direction.x > 0 {
        Rotation::R0
    } else if direction.x < 0 {
        Rotation::R180
    } else if direction.y > 0 {
        Rotation::R90
    } else {
        Rotation::R270
    }
}

/// Whether segments `a` and `b`, each level or upright, share no point but
/// `point`.
fn meets_only_at(a: (Point, Point), b: (Point, Point), point: Point) -> bool {
    if !segments_intersect(a, b) {
        return true;
    }
    let level = |segment: (Point, Point)| segment.0.y == segment.1.y;
    let upright = |segment: (Point, Point)| segment.0.x == segment.1.x;
    let span = |from: i32, to: i32| (from.min(to), from.max(to));
    if level(a) && level(b) {
        let ((a0, a1), (b0, b1)) = (span(a.0.x, a.1.x), span(b.0.x, b.1.x));
        a0.max(b0) == a1.min(b1) && Point::new(a0.max(b0), a.0.y) == point
    } else if upright(a) && upright(b) {
        let ((a0, a1), (b0, b1)) = (span(a.0.y, a.1.y), span(b.0.y, b.1.y));
        a0.max(b0) == a1.min(b1) && Point::new(a.0.x, a0.max(b0)) == point
    } else if level(a) && upright(b) {
        Point::new(b.0.x, a.0.y) == point
    } else if upright(a) && level(b) {
        Point::new(a.0.x, b.0.y) == point
    } else {
        false
    }
}

fn exterior_slot(minimum: i32, maximum: i32, index: i32, pitch: i32) -> i32 {
    let distance = (index / 2 + 1).saturating_mul(pitch);
    if index % 2 == 0 {
        minimum.saturating_sub(distance)
    } else {
        maximum.saturating_add(distance)
    }
}

fn child_route_is_safe(
    route: &[Point],
    anchor: Point,
    source_net: &str,
    plan: &HierarchyExtractionPlan,
    obstacles: &[ComponentObstacle],
    anchor_component_ids: &HashSet<u64>,
    other_routes: &[Vec<Point>],
) -> bool {
    for segment in route.windows(2).map(|pair| (pair[0], pair[1])) {
        if obstacles.iter().any(|(component_id, rect)| {
            let leaves_anchor_component = anchor_component_ids.contains(component_id)
                && (segment.0 == anchor || segment.1 == anchor);
            segment_intersects_rect(segment, *rect)
                && !leaves_anchor_component
                && !segment_touches_rect_only_at_anchor(segment, anchor, *rect)
        }) {
            return false;
        }
        for net in plan.nets.iter().filter(|net| net.source_name != source_net) {
            let intersects_foreign = net.paths.iter().any(|path| {
                path.windows(2).any(|pair| {
                    let Ok(start) = checked_sub(pair[0], plan.origin) else {
                        return true;
                    };
                    let Ok(end) = checked_sub(pair[1], plan.origin) else {
                        return true;
                    };
                    segments_intersect(segment, (start, end))
                })
            });
            if intersects_foreign {
                return false;
            }
        }
        if other_routes.iter().any(|other| {
            other
                .windows(2)
                .map(|pair| (pair[0], pair[1]))
                .any(|existing| segments_intersect(segment, existing))
        }) {
            return false;
        }
    }
    true
}

fn segment_touches_rect_only_at_anchor(
    segment: (Point, Point),
    anchor: Point,
    rect: (i32, i32, i32, i32),
) -> bool {
    if segment.0 != anchor && segment.1 != anchor {
        return false;
    }
    let other = if segment.0 == anchor {
        segment.1
    } else {
        segment.0
    };
    (anchor.x == rect.0 && other.x <= rect.0 && other.y == anchor.y)
        || (anchor.x == rect.2 && other.x >= rect.2 && other.y == anchor.y)
        || (anchor.y == rect.1 && other.y <= rect.1 && other.x == anchor.x)
        || (anchor.y == rect.3 && other.y >= rect.3 && other.x == anchor.x)
}

/// Whether `segment` meets the part `rect` only on the edge its pin `anchor`
/// stands on and passes none of the other `pins`: a wire may come to a pin
/// along that edge as well as straight on.
fn segment_meets_part_at_pin(
    (from, to): (Point, Point),
    anchor: Point,
    rect: (i32, i32, i32, i32),
    pins: &HashSet<Point>,
) -> bool {
    // The stretch of the segment on the part.
    let low = Point::new(from.x.min(to.x).max(rect.0), from.y.min(to.y).max(rect.1));
    let high = Point::new(from.x.max(to.x).min(rect.2), from.y.max(to.y).min(rect.3));
    let upright =
        low.x == anchor.x && high.x == anchor.x && (anchor.x == rect.0 || anchor.x == rect.2);
    let level =
        low.y == anchor.y && high.y == anchor.y && (anchor.y == rect.1 || anchor.y == rect.3);
    let on_part = (rect.0..=rect.2).contains(&anchor.x) && (rect.1..=rect.3).contains(&anchor.y);
    on_part
        && (upright || level)
        && !pins
            .iter()
            .any(|pin| *pin != anchor && point_on_segment(*pin, from, to))
}

/// A wire the sheet keeps, where it runs out of a cut: its end `anchor`,
/// the way it runs from there, one unit long, and how far it runs that way
/// before it turns or anything else rests on it.
struct KeptRun {
    anchor: Point,
    along: Point,
    free: i32,
    /// Where the run turns or the wire ends.
    end: Point,
}

/// The run of the one wire ending at `anchor` with nothing else there, as
/// the cut left it.
fn kept_run(
    document: &SchematicDocument,
    terminals: &HashSet<Point>,
    anchor: Point,
) -> Option<KeptRun> {
    if wire_arms_at(document, anchor) != 1 || rests_on_point(document, terminals, anchor) {
        return None;
    }
    let (index, next) = document
        .wires
        .iter()
        .enumerate()
        .find_map(|(index, wire)| {
            let points = &wire.points;
            if points.first() == Some(&anchor) {
                Some((index, *points.get(1)?))
            } else if points.last() == Some(&anchor) {
                Some((index, *points.get(points.len().checked_sub(2)?)?))
            } else {
                None
            }
        })?;
    let along = Point::new((next.x - anchor.x).signum(), (next.y - anchor.y).signum());
    if (along.x == 0) == (along.y == 0) {
        return None;
    }
    let others = OtherWires {
        wires: &document.wires,
        skip: index,
    };
    let distance = |point: Point| (point.x - anchor.x).abs() + (point.y - anchor.y).abs();
    let free = others
        .vertices()
        .chain(terminals.iter().copied())
        .chain(document.bus_taps.iter().map(|tap| tap.connection_point))
        .chain(document.net_labels.iter().map(|label| label.pos))
        .chain(document.junctions.iter().map(|junction| junction.pos))
        .filter(|point| *point != anchor && point_on_segment(*point, anchor, next))
        .map(distance)
        .chain(std::iter::once(distance(next)))
        .min()?;
    Some(KeptRun {
        anchor,
        along,
        free,
        end: next,
    })
}

/// The pins left on the parent: the parts' as the source resolved them, and
/// any ground kept beside them.
fn kept_terminals(parent: &HierarchyDocument, plan: &HierarchyExtractionPlan) -> HashSet<Point> {
    let sourced = plan
        .source_terminals
        .iter()
        .map(|terminal| terminal.component_id)
        .collect::<HashSet<_>>();
    plan.source_terminals
        .iter()
        .filter(|terminal| !plan.source_component_ids.contains(&terminal.component_id))
        .map(|terminal| terminal.point)
        .chain(
            parent
                .document
                .components
                .iter()
                .filter(|component| !sourced.contains(&component.id))
                .flat_map(Component::terminal_positions)
                .map(|(_, point)| point),
        )
        .collect()
}

/// Where the block stands in line with the wires the sheet keeps: each pin
/// on the run its net's wire makes out of the cut, that wire cut back or
/// carried on to the pin, so the block takes the parts' place on the same
/// wire lines. Each run's end paired with the pin it moves to. None where a
/// pin has no such run, or the drawing leaves the block no room on them.
fn in_line_position(
    parent: &HierarchyDocument,
    plan: &HierarchyExtractionPlan,
    binding: &LibraryCellInstance,
    terminals: &HashSet<Point>,
    obstacles: &[(i32, i32, i32, i32)],
) -> Option<(Point, Vec<(Point, Point)>)> {
    let document = &parent.document;
    let grid = document.grid_size.max(1);
    let probe = Component::new(u64::MAX, ComponentType::CellInstance, Point::origin())
        .with_library_cell(binding.clone());
    let body = probe.bounding_box();
    let offsets = probe
        .terminal_positions()
        .into_iter()
        .map(|(_, offset)| offset)
        .collect::<Vec<_>>();
    if offsets.is_empty() || offsets.len() != plan.ports.len() {
        return None;
    }
    // Each pin leaves the block the way its run goes on.
    let runs = plan
        .ports
        .iter()
        .zip(&offsets)
        .map(|(port, offset)| {
            let run = kept_run(document, terminals, port.parent_anchor)?;
            (outward_step(*offset, body, 1)? == run.along).then_some(run)
        })
        .collect::<Option<Vec<_>>>()?;
    // A run across fixes the block's height, a run up or down its place
    // across; the other way the block slides along its runs.
    let (mut across, mut down) = (None, None);
    for (run, offset) in runs.iter().zip(&offsets) {
        let (fixed, at) = if run.along.y == 0 {
            (&mut down, run.anchor.y.checked_sub(offset.y)?)
        } else {
            (&mut across, run.anchor.x.checked_sub(offset.x)?)
        };
        if fixed.is_some_and(|value| value != at) {
            return None;
        }
        *fixed = Some(at);
    }
    let reach = grid.saturating_mul(20);
    let slide = |fixed: Option<i32>, base: i32| match fixed {
        Some(value) => vec![value],
        None => (-20..=20)
            .filter_map(|step: i32| base.checked_add(step.checked_mul(grid)?))
            .collect(),
    };
    let xs = slide(across, runs[0].anchor.x.checked_sub(offsets[0].x)?);
    let ys = slide(down, runs[0].anchor.y.checked_sub(offsets[0].y)?);
    let segments = document
        .wires
        .iter()
        .flat_map(|wire| wire.points.windows(2).map(|pair| (pair[0], pair[1])))
        .collect::<Vec<_>>();
    let marks = document
        .net_labels
        .iter()
        .map(|label| label.pos)
        .chain(document.junctions.iter().map(|junction| junction.pos))
        .chain(document.bus_taps.iter().map(|tap| tap.connection_point))
        .collect::<Vec<_>>();
    let placed = |position: Point| {
        let pins = offsets
            .iter()
            .map(|offset| checked_add(position, *offset))
            .collect::<Option<Vec<_>>>()?;
        if pins
            .iter()
            .any(|pin| pin.x.rem_euclid(grid) != 0 || pin.y.rem_euclid(grid) != 0)
        {
            return None;
        }
        // How far each pin stands along its run: cut back where positive,
        // carried on where negative.
        let along = runs
            .iter()
            .zip(&pins)
            .map(|(run, pin)| {
                (pin.x - run.anchor.x) * run.along.x + (pin.y - run.anchor.y) * run.along.y
            })
            .collect::<Vec<_>>();
        if runs
            .iter()
            .zip(&along)
            .any(|(run, along)| *along >= run.free || *along < -reach)
        {
            return None;
        }
        let rect = (
            body.0.checked_add(position.x)?,
            body.1.checked_add(position.y)?,
            body.2.checked_add(position.x)?,
            body.3.checked_add(position.y)?,
        );
        if obstacles
            .iter()
            .any(|obstacle| rectangles_overlap(rect, *obstacle))
            || plan
                .source_bus_segments
                .iter()
                .any(|bus| segment_intersects_rect(*bus, rect))
            || marks.iter().any(|mark| {
                mark.x > rect.0 && mark.x < rect.2 && mark.y > rect.1 && mark.y < rect.3
            })
        {
            return None;
        }
        // Every kept wire keeps off the block but a run ending on its pin,
        // and a run carried on crosses no other wire.
        for &(start, end) in &segments {
            let moved = runs.iter().zip(&pins).find_map(|(run, pin)| {
                let leaves = |from: Point, to: Point| {
                    from == run.anchor
                        && Point::new((to.x - from.x).signum(), (to.y - from.y).signum())
                            == run.along
                };
                if leaves(start, end) {
                    Some(((*pin, end), *pin))
                } else if leaves(end, start) {
                    Some(((start, *pin), *pin))
                } else {
                    None
                }
            });
            match moved {
                Some((segment, pin)) => {
                    if segment_intersects_rect(segment, rect)
                        && !segment_touches_rect_only_at_anchor(segment, pin, rect)
                    {
                        return None;
                    }
                }
                None => {
                    if segment_intersects_rect((start, end), rect) {
                        return None;
                    }
                }
            }
        }
        for ((run, pin), along) in runs.iter().zip(&pins).zip(&along) {
            if *along < 0
                && segments.iter().any(|segment| {
                    segments_intersect((*pin, run.anchor), *segment)
                        && !point_on_segment(run.anchor, segment.0, segment.1)
                })
            {
                return None;
            }
        }
        let farthest = along.iter().map(|along| along.abs()).max().unwrap_or(0);
        let total = along.iter().map(|along| along.abs()).sum::<i32>();
        Some(((farthest, total), pins))
    };
    let (_, position, pins) = xs
        .iter()
        .flat_map(|x| ys.iter().map(move |y| Point::new(*x, *y)))
        .filter_map(|position| placed(position).map(|(cost, pins)| (cost, position, pins)))
        .min_by_key(|(cost, ..)| *cost)?;
    let moves = runs
        .iter()
        .zip(pins)
        .filter(|(run, pin)| run.anchor != *pin)
        .map(|(run, pin)| (run.anchor, pin))
        .collect();
    Some((position, moves))
}

/// Where the new block stands on the parent.
struct InstancePlacement {
    position: Point,
    /// The wires that join its pins to their nets.
    routes: Vec<Vec<Point>>,
    /// Each kept wire end that moves onto a pin.
    moves: Vec<(Point, Point)>,
    /// Whether it stands on the sheet without the wire ends the cut left.
    on_cleared: bool,
}

/// A sheet the block may stand on: the plan that joins its pins there, and
/// for each pin the run its net's kept wire makes out of its cut.
struct InstanceSheet<'a> {
    plan: &'a HierarchyExtractionPlan,
    runs: Vec<Option<KeptRun>>,
    /// Whether the wire ends the cut left are gone from it.
    cleared: bool,
}

/// Place the block, drawn with the `symbol` its cell gets: in line with the
/// wires the parts hung on, else among the places the parts took, else beside
/// them. `cleared` is the sheet without its cut wire ends and the plan for
/// it; those ends stay only where the block finds no place without them.
/// `letters` are the boxes the sheet's texts take. Neither the block nor a
/// wire of it covers a text, its own name and caption among them, where the
/// sheet leaves another way.
fn hierarchy_instance_position(
    parent: &HierarchyDocument,
    plan: &HierarchyExtractionPlan,
    cleared: Option<&(HierarchyDocument, HierarchyExtractionPlan)>,
    (binding, symbol): (&LibraryCellInstance, &ResolvedCellSymbol),
    letters: &[(i32, i32, i32, i32)],
) -> Result<InstancePlacement, HierarchyExtractionError> {
    let grid = parent.document.grid_size.max(1);
    let step = parent.document.grid_size.max(10).saturating_mul(4);
    let rings = std::iter::once(Point::origin()).chain((1i32..=8).flat_map(|ring| {
        let radius = ring.saturating_mul(step);
        [
            Point::new(radius, 0),
            Point::new(-radius, 0),
            Point::new(0, radius),
            Point::new(0, -radius),
            Point::new(radius, radius),
            Point::new(-radius, radius),
            Point::new(radius, -radius),
            Point::new(-radius, -radius),
        ]
    }));
    let obstacles = parent
        .document
        .components
        .iter()
        .map(|component| {
            plan.source_component_bounds
                .get(&component.id)
                .copied()
                .unwrap_or_else(|| component.bounding_box())
        })
        .collect::<Vec<_>>();
    // Best of all, the block takes the parts' place on the wires they hung
    // on, which then run straight onto its pins.
    let kept_pins = kept_terminals(parent, plan);
    if let Some((position, moves)) = in_line_position(parent, plan, binding, &kept_pins, &obstacles)
    {
        return Ok(InstancePlacement {
            position,
            routes: Vec::new(),
            moves,
            on_cleared: false,
        });
    }
    let runs_on = |document: &SchematicDocument, plan: &HierarchyExtractionPlan| {
        plan.ports
            .iter()
            .map(|port| kept_run(document, &kept_pins, port.parent_anchor))
            .collect::<Vec<_>>()
    };
    let name = parent
        .identity
        .clone()
        .generate_name(&parent.document, ComponentType::CellInstance);
    let caption = super::functional_catalog::placement_value(binding);
    let body = symbol.document().drawn_body_bounds();
    let body_at = |at: Point| {
        body.and_then(|(low, high)| {
            let (low, high) = (checked_add(at, low)?, checked_add(at, high)?);
            Some((low.x, low.y, high.x, high.y))
        })
    };
    let routed = |sheet: &InstanceSheet<'_>, position: Point, off_letters: bool| {
        let plan = sheet.plan;
        let mut candidate = Component::new(u64::MAX, ComponentType::CellInstance, position)
            .with_library_cell(binding.clone());
        candidate.name.clone_from(&name);
        candidate.value.clone_from(&caption);
        let bounds = candidate.bounding_box();
        let (own_letters, letters) = if off_letters {
            (letter_bounds(&candidate, Some(symbol)), letters)
        } else {
            (Vec::new(), &[][..])
        };
        let covers = |area: (i32, i32, i32, i32), boxes: &[(i32, i32, i32, i32)]| {
            boxes.iter().any(|other| rectangles_overlap(area, *other))
        };
        if covers(bounds, &obstacles)
            || covers(bounds, letters)
            || own_letters
                .iter()
                .chain(&body_at(position))
                .any(|own| covers(*own, letters))
        {
            return None;
        }
        let crosses_retained_wire = plan.source_segments_by_net.iter().any(|(net, source)| {
            if !net_retained_in_parent(plan, net) {
                return false;
            }
            let segments = plan
                .nets
                .iter()
                .find(|planned| planned.source_name == *net)
                .map_or(source.as_slice(), |planned| {
                    planned.parent_segments.as_slice()
                });
            segments
                .iter()
                .copied()
                .any(|segment| segment_intersects_rect(segment, bounds))
        });
        if crosses_retained_wire
            || plan
                .source_bus_segments
                .iter()
                .copied()
                .any(|segment| segment_intersects_rect(segment, bounds))
        {
            return None;
        }
        let pins = candidate
            .terminal_positions()
            .into_iter()
            .map(|(_, point)| point)
            .collect::<Vec<_>>();
        if pins.len() != plan.ports.len() {
            return None;
        }
        let mut routes = Vec::<Vec<Point>>::new();
        for (index, (port, terminal)) in plan.ports.iter().zip(pins).enumerate() {
            // A wire leaves its pin outward and never crosses the block it
            // leaves: where the net lies behind the pin, it steps out one
            // grid first and goes round.
            let outward = outward_step(terminal, bounds, grid);
            let fits_to = |route: &Vec<Point>, target: Point| {
                route_clears_own_body(route, terminal, bounds)
                    && !route.windows(2).any(|pair| {
                        let wire = (pair[0], pair[1]);
                        crosses_any(wire, &own_letters)
                            || letters.iter().any(|text| {
                                segment_intersects_rect(wire, *text)
                                    && !segment_touches_rect_only_at_anchor(wire, target, *text)
                            })
                    })
                    && route_is_safe(
                        route,
                        target,
                        &port.source_net,
                        plan,
                        &obstacles,
                        &kept_pins,
                        &routes,
                    )
            };
            let fits = |route: &Vec<Point>| fits_to(route, port.parent_anchor);
            let direct = |lane| orthogonal_path(terminal, port.parent_anchor, lane, grid);
            let around = |lane| {
                let step = outward?;
                let start = Point::new(
                    terminal.x.saturating_add(step.x),
                    terminal.y.saturating_add(step.y),
                );
                let mut route = vec![terminal];
                route.extend(orthogonal_path(start, port.parent_anchor, lane, grid));
                Some(simplify_path(route))
            };
            // The plainest wires turn once. Each pin has lanes of its own
            // besides, which keep the wires apart; where the ends of the cut
            // wires still stand in the way, those come first.
            let plain = (0..2).map(direct).chain((0..2).filter_map(around));
            let own_lanes = (0..16)
                .map(|attempt| index.saturating_add(attempt * plan.ports.len().max(1)))
                .flat_map(|lane| std::iter::once(direct(lane)).chain(around(lane)));
            let route = if sheet.cleared {
                plain.chain(own_lanes).find(|route| fits(route))
            } else {
                own_lanes.chain(plain).find(|route| fits(route))
            };
            // Where every such wire would come back along the wire its net
            // keeps, it meets that wire where it turns or ends instead, and
            // the run left between there and the cut is cut back; else it
            // comes into the cut from the side.
            let run = sheet.runs[index].as_ref();
            let route = route.or_else(|| {
                let end = run?.end;
                (0..4).find_map(|lane| {
                    let direct = orthogonal_path(terminal, end, lane, grid);
                    let around = outward.and_then(|step| {
                        let mut route = vec![terminal];
                        route.extend(orthogonal_path(
                            checked_add(terminal, step)?,
                            end,
                            lane,
                            grid,
                        ));
                        Some(simplify_path(route))
                    });
                    std::iter::once(direct)
                        .chain(around)
                        .find(|route| fits_to(route, end))
                })
            });
            let route = route.or_else(|| {
                let across = run.map(|run| Point::new(run.along.y, run.along.x))?;
                let start = outward.map_or(Some(terminal), |step| checked_add(terminal, step))?;
                (1i32..=8).flat_map(|k| [k, -k]).find_map(|k| {
                    let reach = k.checked_mul(grid)?;
                    let side = checked_add(
                        port.parent_anchor,
                        Point::new(across.x.checked_mul(reach)?, across.y.checked_mul(reach)?),
                    )?;
                    (0..4).find_map(|lane| {
                        let mut route = vec![terminal];
                        route.extend(orthogonal_path(start, side, lane, grid));
                        route.push(port.parent_anchor);
                        let route = simplify_path(route);
                        fits(&route).then_some(route)
                    })
                })
            })?;
            routes.push(route);
        }
        Some(routes)
    };

    let probe = Component::new(u64::MAX, ComponentType::CellInstance, Point::origin())
        .with_library_cell(binding.clone());
    let probe_bounds = probe.bounding_box();
    let vacated = vacated_places(plan, probe_bounds, grid);
    // Where the parts stood, the place whose wires are shortest and turn
    // least. A wire one step long is hard to see, so a place with one comes
    // after every place without.
    let among_the_parts = |sheet: &InstanceSheet<'_>, off_letters: bool| {
        vacated
            .iter()
            .enumerate()
            .filter_map(|(order, position)| {
                let routes = routed(sheet, *position, off_letters)?;
                let lengths = routes
                    .iter()
                    .map(|route| wire_length(slice::from_ref(route)));
                let shortest = lengths.min().unwrap_or(i64::MAX);
                let turns = routes.iter().map(|route| route.len() - 2).sum::<usize>();
                let cost = wire_length(&routes) + 2 * i64::from(grid) * turns as i64;
                let rank = (shortest < 2 * i64::from(grid), cost, order);
                (shortest >= i64::from(grid)).then_some((rank, *position, routes))
            })
            .min_by_key(|(rank, ..)| *rank)
            .map(|(_, position, routes)| (position, routes))
    };
    // Beside them, a pin a short straight wire from where its net ends; of
    // those places, the one whose wires are shortest. Else the nearest place
    // around them.
    let beside_them = |sheet: &InstanceSheet<'_>, off_letters: bool| {
        sheet
            .plan
            .ports
            .iter()
            .zip(probe.terminal_positions())
            .flat_map(|(port, (_, offset))| {
                let outward = outward_step(offset, probe_bounds, grid);
                (1i32..=3).filter_map(move |grids| {
                    let step = outward?;
                    let reach = grids.checked_mul(2)?;
                    let pin = Point::new(
                        port.parent_anchor
                            .x
                            .checked_sub(step.x.checked_mul(reach)?)?,
                        port.parent_anchor
                            .y
                            .checked_sub(step.y.checked_mul(reach)?)?,
                    );
                    Some(Point::new(
                        pin.x.checked_sub(offset.x)?,
                        pin.y.checked_sub(offset.y)?,
                    ))
                })
            })
            .filter_map(|position| Some((position, routed(sheet, position, off_letters)?)))
            .min_by_key(|(_, routes)| wire_length(routes))
            .or_else(|| {
                rings.clone().find_map(|delta| {
                    let position = checked_add(plan.origin, delta)?;
                    Some((position, routed(sheet, position, off_letters)?))
                })
            })
    };
    let bare = cleared.map(|(sheet, plan)| InstanceSheet {
        plan,
        runs: runs_on(&sheet.document, plan),
        cleared: true,
    });
    let placed = |sheet: &InstanceSheet<'_>, (position, routes): (Point, Vec<Vec<Point>>)| {
        InstancePlacement {
            position,
            routes,
            moves: Vec::new(),
            on_cleared: sheet.cleared,
        }
    };
    let on_bare = bare.as_ref().and_then(|sheet| {
        [true, false].into_iter().find_map(|off_letters| {
            among_the_parts(sheet, off_letters)
                .or_else(|| beside_them(sheet, off_letters))
                .map(|place| placed(sheet, place))
        })
    });
    on_bare
        .or_else(|| {
            let sheet = InstanceSheet {
                plan,
                runs: runs_on(&parent.document, plan),
                cleared: false,
            };
            [true, false]
                .into_iter()
                .find_map(|off_letters| beside_them(&sheet, off_letters))
                .map(|place| placed(&sheet, place))
        })
        .ok_or(HierarchyExtractionError::NoPlacement)
}

/// The places that stand the block, `body` large, with its middle in the
/// area the parts took, the nearest to the middle of that area first.
fn vacated_places(
    plan: &HierarchyExtractionPlan,
    body: (i32, i32, i32, i32),
    grid: i32,
) -> Vec<Point> {
    let parts = (plan.source_component_ids.iter())
        .filter_map(|id| plan.source_component_bounds.get(id).copied())
        .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
    let Some(area) = parts else {
        return Vec::new();
    };
    // On the grid from the middle out, in coarser steps over a wide area.
    let steps = |low: i32, high: i32, origin: i32, body: (i32, i32)| {
        let middle = body.0.midpoint(body.1);
        let (low, high) = (
            low.saturating_sub(middle).saturating_sub(origin),
            high.saturating_sub(middle).saturating_sub(origin),
        );
        let pitch = (high.saturating_sub(low) / grid / 32 + 1).saturating_mul(grid);
        let steps =
            low.div_euclid(pitch) + i32::from(low.rem_euclid(pitch) != 0)..=high.div_euclid(pitch);
        steps
            .map(|step| (origin + step * pitch, (step * pitch * 2 - low - high).abs()))
            .collect::<Vec<_>>()
    };
    let xs = steps(area.0, area.2, plan.origin.x, (body.0, body.2));
    let ys = steps(area.1, area.3, plan.origin.y, (body.1, body.3));
    let mut places = (xs.iter())
        .flat_map(|(x, dx)| ys.iter().map(move |(y, dy)| (dx + dy, Point::new(*x, *y))))
        .collect::<Vec<_>>();
    places.sort_by_key(|(distance, _)| *distance);
    places.into_iter().map(|(_, place)| place).collect()
}

/// The boxes the texts of `document` take, in whole units: its parts' names
/// and values and its net labels. `symbol` gives the authored symbol a
/// library cell instance is drawn with.
fn sheet_letters<'s>(
    document: &SchematicDocument,
    symbol: &impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
) -> Vec<(i32, i32, i32, i32)> {
    let parts = document.components.iter();
    let labels = document.net_labels.iter();
    parts
        .flat_map(|part| letter_bounds(part, symbol(part)))
        .chain(labels.flat_map(ink::net_label_boxes).map(whole_units))
        .collect()
}

/// The boxes the name and the caption of `block` take, in whole units, drawn
/// with `symbol` where it is a cell with one of its own.
fn letter_bounds(
    block: &Component,
    symbol: Option<&ResolvedCellSymbol>,
) -> Vec<(i32, i32, i32, i32)> {
    ink::lettering_boxes(
        block,
        ink::lettering_symbol(block, || symbol),
        SchematicParameterLabelVisibility::NamesAndValues,
        |part| component_value_label(part).into_owned(),
    )
    .into_iter()
    .map(whole_units)
    .collect()
}

fn whole_units(area: LayoutRect) -> (i32, i32, i32, i32) {
    (
        area.min.x.floor() as i32,
        area.min.y.floor() as i32,
        area.max.x.ceil() as i32,
        area.max.y.ceil() as i32,
    )
}

fn crosses_any(segment: (Point, Point), boxes: &[(i32, i32, i32, i32)]) -> bool {
    boxes
        .iter()
        .any(|bounds| segment_intersects_rect(segment, *bounds))
}

/// The drawn length of `routes`.
fn wire_length(routes: &[Vec<Point>]) -> i64 {
    routes
        .iter()
        .flat_map(|route| route.windows(2))
        .map(|pair| {
            (i64::from(pair[1].x) - i64::from(pair[0].x)).abs()
                + (i64::from(pair[1].y) - i64::from(pair[0].y)).abs()
        })
        .sum()
}

/// The one-grid step from `terminal` away from the block `bounds` it stands
/// on the edge of, where it stands on one.
fn outward_step(terminal: Point, bounds: (i32, i32, i32, i32), grid: i32) -> Option<Point> {
    if terminal.x >= bounds.2 {
        Some(Point::new(grid, 0))
    } else if terminal.x <= bounds.0 {
        Some(Point::new(-grid, 0))
    } else if terminal.y <= bounds.1 {
        Some(Point::new(0, -grid))
    } else if terminal.y >= bounds.3 {
        Some(Point::new(0, grid))
    } else {
        None
    }
}

/// Whether `route` keeps off the block `bounds` its first point is a pin of,
/// touching it only where it leaves that pin outward.
fn route_clears_own_body(route: &[Point], terminal: Point, bounds: (i32, i32, i32, i32)) -> bool {
    route.windows(2).all(|pair| {
        let segment = (pair[0], pair[1]);
        !segment_intersects_rect(segment, bounds)
            || segment_touches_rect_only_at_anchor(segment, terminal, bounds)
    })
}

fn route_is_safe(
    route: &[Point],
    anchor: Point,
    source_net: &str,
    plan: &HierarchyExtractionPlan,
    obstacles: &[(i32, i32, i32, i32)],
    pins: &HashSet<Point>,
    other_routes: &[Vec<Point>],
) -> bool {
    let own = plan
        .nets
        .iter()
        .find(|planned| planned.source_name == source_net)
        .map_or(&[][..], |planned| planned.parent_segments.as_slice());
    let route_segments = route.windows(2).map(|pair| (pair[0], pair[1]));
    for segment in route_segments {
        // A wire to a pin never runs back along a wire its net keeps.
        if own.iter().any(|kept| segments_overlap(segment, *kept)) {
            return false;
        }
        if obstacles.iter().any(|obstacle| {
            segment_intersects_rect(segment, *obstacle)
                && !segment_meets_part_at_pin(segment, anchor, *obstacle, pins)
        }) {
            return false;
        }
        if plan
            .source_bus_segments
            .iter()
            .copied()
            .any(|bus| segments_intersect(segment, bus))
        {
            return false;
        }
        for (net, source_segments) in &plan.source_segments_by_net {
            if net == source_net || !net_retained_in_parent(plan, net) {
                continue;
            }
            let segments = plan
                .nets
                .iter()
                .find(|planned| planned.source_name == *net)
                .map_or(source_segments.as_slice(), |planned| {
                    planned.parent_segments.as_slice()
                });
            if segments
                .iter()
                .copied()
                .any(|existing| segments_intersect(segment, existing))
            {
                return false;
            }
        }
        if other_routes.iter().any(|other| {
            other
                .windows(2)
                .map(|pair| (pair[0], pair[1]))
                .any(|existing| segments_intersect(segment, existing))
        }) {
            return false;
        }
    }
    true
}

fn net_retained_in_parent(plan: &HierarchyExtractionPlan, source_net: &str) -> bool {
    plan.nets
        .iter()
        .find(|net| net.source_name == source_net)
        .is_none_or(|net| net.boundary || net.global_ground)
}

fn orthogonal_path(start: Point, end: Point, lane: usize, grid: i32) -> Vec<Point> {
    if start.x == end.x || start.y == end.y {
        return vec![start, end];
    }
    let horizontal_first = lane.is_multiple_of(2);
    let corner = if horizontal_first {
        Point::new(end.x, start.y)
    } else {
        Point::new(start.x, end.y)
    };
    let mut route = vec![start, corner, end];
    if lane >= 2 {
        let offset = i32::try_from(lane / 2)
            .unwrap_or(i32::MAX)
            .saturating_mul(grid);
        route = if horizontal_first {
            let x = corner.x.saturating_add(offset);
            vec![start, Point::new(x, start.y), Point::new(x, end.y), end]
        } else {
            let y = corner.y.saturating_add(offset);
            vec![start, Point::new(start.x, y), Point::new(end.x, y), end]
        };
    }
    simplify_path(route)
}

fn simplify_path(points: Vec<Point>) -> Vec<Point> {
    let mut result = Vec::with_capacity(points.len());
    for point in points {
        if result.last() == Some(&point) {
            continue;
        }
        while result.len() >= 2 {
            let a = result[result.len() - 2];
            let b = result[result.len() - 1];
            if (a.x == b.x && b.x == point.x) || (a.y == b.y && b.y == point.y) {
                result.pop();
            } else {
                break;
            }
        }
        result.push(point);
    }
    result
}

fn checked_sub(point: Point, origin: Point) -> Result<Point, HierarchyExtractionError> {
    Ok(Point::new(
        point
            .x
            .checked_sub(origin.x)
            .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
        point
            .y
            .checked_sub(origin.y)
            .ok_or(HierarchyExtractionError::CoordinateOverflow)?,
    ))
}

fn checked_add(point: Point, delta: Point) -> Option<Point> {
    Some(Point::new(
        point.x.checked_add(delta.x)?,
        point.y.checked_add(delta.y)?,
    ))
}

pub(super) fn point_on_segment(point: Point, a: Point, b: Point) -> bool {
    if a.x == b.x {
        point.x == a.x && point.y >= a.y.min(b.y) && point.y <= a.y.max(b.y)
    } else if a.y == b.y {
        point.y == a.y && point.x >= a.x.min(b.x) && point.x <= a.x.max(b.x)
    } else {
        point == a || point == b
    }
}

/// Whether `a` and `b` lie along one line and share more than a point.
fn segments_overlap(a: (Point, Point), b: (Point, Point)) -> bool {
    let shared = |a0: i32, a1: i32, b0: i32, b1: i32| {
        a0.max(a1).min(b0.max(b1)) > a0.min(a1).max(b0.min(b1))
    };
    (a.0.y == a.1.y && b.0.y == b.1.y && a.0.y == b.0.y && shared(a.0.x, a.1.x, b.0.x, b.1.x))
        || (a.0.x == a.1.x
            && b.0.x == b.1.x
            && a.0.x == b.0.x
            && shared(a.0.y, a.1.y, b.0.y, b.1.y))
}

fn rectangles_overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> bool {
    a.0 <= b.2 && a.2 >= b.0 && a.1 <= b.3 && a.3 >= b.1
}

fn segment_intersects_rect(segment: (Point, Point), rect: (i32, i32, i32, i32)) -> bool {
    let inside = |point: Point| {
        point.x >= rect.0 && point.x <= rect.2 && point.y >= rect.1 && point.y <= rect.3
    };
    if inside(segment.0) || inside(segment.1) {
        return true;
    }
    let top_left = Point::new(rect.0, rect.1);
    let top_right = Point::new(rect.2, rect.1);
    let bottom_right = Point::new(rect.2, rect.3);
    let bottom_left = Point::new(rect.0, rect.3);
    [
        (top_left, top_right),
        (top_right, bottom_right),
        (bottom_right, bottom_left),
        (bottom_left, top_left),
    ]
    .into_iter()
    .any(|edge| segments_intersect(segment, edge))
}

fn segments_intersect(a: (Point, Point), b: (Point, Point)) -> bool {
    fn orientation(a: Point, b: Point, c: Point) -> i64 {
        (i64::from(b.y) - i64::from(a.y)) * (i64::from(c.x) - i64::from(b.x))
            - (i64::from(b.x) - i64::from(a.x)) * (i64::from(c.y) - i64::from(b.y))
    }
    fn on_segment(point: Point, segment: (Point, Point)) -> bool {
        point.x >= segment.0.x.min(segment.1.x)
            && point.x <= segment.0.x.max(segment.1.x)
            && point.y >= segment.0.y.min(segment.1.y)
            && point.y <= segment.0.y.max(segment.1.y)
    }

    let o1 = orientation(a.0, a.1, b.0);
    let o2 = orientation(a.0, a.1, b.1);
    let o3 = orientation(b.0, b.1, a.0);
    let o4 = orientation(b.0, b.1, a.1);
    if ((o1 > 0 && o2 < 0) || (o1 < 0 && o2 > 0)) && ((o3 > 0 && o4 < 0) || (o3 < 0 && o4 > 0)) {
        return true;
    }
    (o1 == 0 && on_segment(b.0, a))
        || (o2 == 0 && on_segment(b.1, a))
        || (o3 == 0 && on_segment(a.0, b))
        || (o4 == 0 && on_segment(a.1, b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::history::SchematicSnapshot;

    /// A port on a net the author named takes the net's name; a port on an
    /// unnamed net takes its first pin's instance and terminal, a resistor's
    /// "+" and "-" read as "p" and "n". It was "R1__".
    #[test]
    fn boundary_ports_are_named_for_their_net_or_their_pin() {
        let mut document = SchematicDocument::default();
        for (id, name, x) in [(1, "R1", 0), (2, "R2", 200)] {
            let mut component = Component::new(id, ComponentType::Resistor, Point::new(x, 0));
            component.name = name.to_owned();
            document.components.push(component);
        }
        let mut identity = SchematicIdentity::with_cursor(3);
        identity.recalculate(&mut document);
        let selected = HashSet::from([1]);
        let source = HierarchySource {
            document: &document,
            identity: &identity,
            topology_version: 7,
            selected_components: &selected,
            selected_count: 1,
        };
        let terminals = document
            .components
            .iter()
            .flat_map(|component| {
                component
                    .terminal_positions()
                    .into_iter()
                    .map(|(name, point)| HierarchyExtractionTerminal {
                        component_id: component.id,
                        terminal_name: name.to_owned(),
                        point,
                        direction: None,
                        discipline: PortDiscipline::Electrical,
                    })
            })
            .collect::<Vec<_>>();
        // R1's two pins each share a net with one of R2's: one unnamed, one
        // named, so both cross the selection's boundary.
        let nets = ["net4", "out"];
        let connectivity = HierarchyNetConnectivity {
            elsewhere: HashMap::new(),
            point_to_net: terminals
                .iter()
                .map(|terminal| {
                    let pin = usize::from(terminal.terminal_name != "+");
                    (terminal.point, nets[pin].to_owned())
                })
                .collect(),
            net_segments: HashMap::new(),
        };
        let plan = source
            .plan_hierarchy_extraction(&terminals, &connectivity, &HashMap::new())
            .unwrap();
        let mut names = plan
            .ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(names, ["R1_p", "out"]);
    }

    /// A body tied to its source leaves the port the source's name, and a
    /// bipolar transistor's base is no body.
    #[test]
    fn a_port_is_named_after_a_source_before_its_body() {
        let named_by = |kind, pins: [&str; 2]| {
            let part = Component::new(1, kind, Point::new(0, 0));
            let pins = pins.map(|name| HierarchyExtractionTerminal {
                component_id: 1,
                terminal_name: name.to_owned(),
                point: Point::new(0, 0),
                direction: None,
                discipline: PortDiscipline::Electrical,
            });
            naming_pin(&[&part], &[&pins[0], &pins[1]])
                .terminal_name
                .clone()
        };
        assert_eq!(named_by(ComponentType::Nmos, ["B", "S"]), "S");
        assert_eq!(named_by(ComponentType::NpnBjt, ["B", "C"]), "B");
    }

    /// The child names a net the sheet named with no label of its own, and
    /// that name reads away from the pin it is put on, not over the part.
    #[test]
    fn a_name_put_down_in_the_child_stands_clear_of_its_part() {
        use super::super::net_label::NetLabelSide;
        let mut document = SchematicDocument::default();
        // One over the other, joined by a wire.
        for (id, name, y) in [(1, "R1", 0), (2, "R2", 200)] {
            let mut component = Component::new(id, ComponentType::Resistor, Point::new(0, y));
            component.name = name.to_owned();
            component.rotation = Rotation::R90;
            document.components.push(component);
        }
        let mut pins = (document.components.iter())
            .flat_map(Component::terminal_positions)
            .map(|(_, at)| at)
            .collect::<Vec<_>>();
        pins.sort_by_key(|at| at.y);
        let (under_r1, over_r2) = (pins[1], pins[2]);
        document
            .wires
            .push(super::super::wire::Wire::new(3, vec![under_r1, over_r2]));
        let mut identity = SchematicIdentity::with_cursor(4);
        identity.recalculate(&mut document);
        let selected = HashSet::from([1, 2]);
        let source = HierarchySource {
            document: &document,
            identity: &identity,
            topology_version: 7,
            selected_components: &selected,
            selected_count: 2,
        };
        let terminals = (document.components.iter())
            .flat_map(|part| {
                (part.terminal_positions().into_iter()).map(|(name, point)| {
                    HierarchyExtractionTerminal {
                        component_id: part.id,
                        terminal_name: name.to_owned(),
                        point,
                        direction: None,
                        discipline: PortDiscipline::Electrical,
                    }
                })
            })
            .collect::<Vec<_>>();
        let net_at = |point: Point| match point {
            _ if point == under_r1 || point == over_r2 => "mid",
            _ if point.y < 100 => "in",
            _ => "out",
        };
        let connectivity = HierarchyNetConnectivity {
            elsewhere: HashMap::new(),
            point_to_net: (terminals.iter())
                .map(|terminal| (terminal.point, net_at(terminal.point).to_owned()))
                .collect(),
            net_segments: HashMap::from([("mid".to_owned(), vec![(under_r1, over_r2)])]),
        };
        let plan = source
            .plan_hierarchy_extraction(&terminals, &connectivity, &HashMap::new())
            .unwrap();
        let candidate = source
            .materialize_hierarchy_extraction(&plan, "work", "child", "schematic", |_| None)
            .unwrap();
        let labels = &candidate.child.document.net_labels;
        let mid = (labels.iter().find(|label| label.name == "mid")).expect("the child names mid");
        // Beside the wire, on the side of the point the part is not on.
        assert_eq!(mid.pos + plan.origin, under_r1);
        assert_eq!(mid.side, NetLabelSide::BelowRight);
    }

    /// A boxed label comes out in the child on the side it stood, drawn as
    /// it was: a name left of its pin stays left, a rail stays a rail (and
    /// so stays global). An off-sheet connector, with no other sheet in the
    /// new cell, names a plain label.
    #[test]
    fn boxed_labels_keep_their_side_and_kind_in_the_child() {
        let mut document = SchematicDocument::default();
        for (id, name, x) in [(1, "R1", 0), (2, "R2", 200)] {
            let mut component = Component::new(id, ComponentType::Resistor, Point::new(x, 0));
            component.name = name.to_owned();
            document.components.push(component);
        }
        let pins = |id: usize| {
            let positions = document.components[id].terminal_positions();
            (positions[0].1, positions[1].1)
        };
        let ((r1_in, r1_out), (r2_in, r2_out)) = (pins(0), pins(1));
        let middle = Point::new((r1_out.x + r2_in.x) / 2, r1_out.y);
        document
            .wires
            .push(super::super::wire::Wire::new(3, vec![r1_out, r2_in]));
        let mut mid = NetLabel::new(4, middle, "mid");
        mid.side = super::super::net_label::NetLabelSide::Left;
        document.net_labels.push(mid);
        document.net_labels.push(NetLabel::supply(
            5,
            r1_in,
            "VDD",
            super::super::net_label::SupplyGlyph::Arrow,
        ));
        let mut out = NetLabel::off_sheet(
            6,
            r2_out,
            "out",
            rspice_design_model::design_management::CrossSheetPortDirection::Output,
        );
        out.side = super::super::net_label::NetLabelSide::Below;
        document.net_labels.push(out);
        let mut identity = SchematicIdentity::with_cursor(7);
        identity.recalculate(&mut document);
        let selected = HashSet::from([1, 2]);
        let source = HierarchySource {
            document: &document,
            identity: &identity,
            topology_version: 7,
            selected_components: &selected,
            selected_count: 2,
        };
        let terminals = document
            .components
            .iter()
            .flat_map(|component| {
                component
                    .terminal_positions()
                    .into_iter()
                    .map(|(name, point)| HierarchyExtractionTerminal {
                        component_id: component.id,
                        terminal_name: name.to_owned(),
                        point,
                        direction: None,
                        discipline: PortDiscipline::Electrical,
                    })
            })
            .collect::<Vec<_>>();
        let connectivity = HierarchyNetConnectivity {
            elsewhere: HashMap::new(),
            point_to_net: HashMap::from([
                (r1_in, "VDD".to_owned()),
                (r1_out, "mid".to_owned()),
                (middle, "mid".to_owned()),
                (r2_in, "mid".to_owned()),
                (r2_out, "out".to_owned()),
            ]),
            net_segments: HashMap::from([("mid".to_owned(), vec![(r1_out, r2_in)])]),
        };
        let plan = source
            .plan_hierarchy_extraction(&terminals, &connectivity, &HashMap::new())
            .unwrap();
        let candidate = source
            .materialize_hierarchy_extraction(&plan, "work", "child", "schematic", |_| None)
            .unwrap();

        let child = |name: &str| {
            candidate
                .child
                .document
                .net_labels
                .iter()
                .find(|label| label.name == name)
                .unwrap_or_else(|| panic!("no {name} label in the child"))
                .clone()
        };
        let mid = child("mid");
        assert_eq!(mid.side, super::super::net_label::NetLabelSide::Left);
        assert_eq!(mid.kind, NetLabelKind::Local);
        assert_eq!(
            child("VDD").kind,
            NetLabelKind::supply(super::super::net_label::SupplyGlyph::Arrow)
        );
        let out = child("out");
        assert_eq!(out.kind, NetLabelKind::Local);
        assert_eq!(out.side, super::super::net_label::NetLabelSide::Below);
    }

    #[test]
    fn hierarchy_candidates_are_headless_and_leave_source_and_allocator_unchanged() {
        let mut document = SchematicDocument::default();
        let mut component = Component::new(1, ComponentType::Resistor, Point::origin());
        component.name = "R1".to_owned();
        document.components.push(component);
        let mut identity = SchematicIdentity::with_cursor(2);
        identity.recalculate(&mut document);
        let selected = HashSet::from([1]);
        let source = HierarchySource {
            document: &document,
            identity: &identity,
            topology_version: 7,
            selected_components: &selected,
            selected_count: 1,
        };
        let terminals = document.components[0]
            .terminal_positions()
            .into_iter()
            .map(|(name, point)| HierarchyExtractionTerminal {
                component_id: 1,
                terminal_name: name.to_owned(),
                point,
                direction: None,
                discipline: PortDiscipline::Electrical,
            })
            .collect::<Vec<_>>();
        let connectivity = HierarchyNetConnectivity {
            elsewhere: HashMap::new(),
            point_to_net: terminals
                .iter()
                .enumerate()
                .map(|(index, terminal)| (terminal.point, format!("internal_{index}")))
                .collect(),
            net_segments: HashMap::new(),
        };
        let before = SchematicSnapshot::capture(&document);
        let cursor = identity.cursor();
        let plan = source
            .plan_hierarchy_extraction(&terminals, &connectivity, &HashMap::new())
            .unwrap();
        let candidate = source
            .materialize_hierarchy_extraction(&plan, "work", "child", "schematic", |_| None)
            .unwrap();
        assert!(before.is_equal_document(&document));
        assert_eq!(identity.cursor(), cursor);
        assert_eq!(candidate.child.document.components.len(), 1);
        assert_eq!(candidate.child.document.net_labels.len(), 2);
        assert!(candidate.child.document.wires.is_empty());
        assert_eq!(candidate.child.topology_changes, 2);
        assert_eq!(candidate.parent.topology_changes, 2);
        let instance = &candidate.parent.document.components[0];
        assert_eq!(instance.id, cursor);
        assert_eq!(instance.rotation, Rotation::R0);
        assert!(!instance.mirror_h);
        let stale = HierarchySource {
            topology_version: 8,
            ..source
        };
        assert!(matches!(
            stale.materialize_hierarchy_extraction(&plan, "work", "child", "schematic", |_| None),
            Err(HierarchyExtractionError::InvalidConnectivity(_))
        ));
        assert!(before.is_equal_document(&document));
        assert_eq!(identity.cursor(), cursor);
    }
}
