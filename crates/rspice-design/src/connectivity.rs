//! The one connectivity extraction: geometry, names, and ground, resolved once.
//!
//! Wires, junctions, terminals, net labels, interface ports, typed bus taps,
//! vector projection and the ground symbol become nets here and nowhere else.
//! The emitted deck, the net summary the navigator shows, and the electrical
//! rule check all read this result rather than tracing the drawing again.
//!
//! That single ownership is the invariant. Two extractions of one drawing
//! disagree — over a terminal that sits mid-segment, over which label wins a
//! net, over whether a ground symbol reached the circuit — and a checker that
//! disagrees with the netlister signs off on a circuit the engine never runs.
//! Anything that needs to know what is connected to what asks [`extract`].

use std::collections::{HashMap, HashSet};

use crate::fast_hash::{FastMap, FastSet, xy_order};
use crate::hierarchy::HierarchySource;
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::schematic::bus::{BusNotation, VectorConnectivity, vector_connectivity};
use crate::schematic::component::{Component, LibraryCellInstance};
use crate::schematic::component_type::ComponentType;
use crate::schematic::document::SchematicDocument;
use crate::schematic::document_policy::NetNamingPolicy;
use crate::schematic::ground_names::is_ground_reference;
use crate::schematic::junction_edit::CrossingIndex;
use crate::schematic::net_label::NetLabel;
use crate::schematic::wire::{WireSegment, WiresThrough};
use rspice_design_model::Point;

pub mod bus;
mod net;
pub mod summary;
#[cfg(test)]
mod tests;
mod vector_names;
use bus::{BusConnectivityAnalysis, BusDiagnosticKind, analyze_bus_connectivity};
pub use net::Net;
pub use vector_names::{deck_bit_name, display_bit_name};

/// Extract connectivity with the same symbol and global authority as hierarchical netlisting.
pub fn extract_with_hierarchy(
    schematic: &impl AsRef<SchematicDocument>,
    hierarchy: Option<&HierarchySource<'_>>,
) -> ExtractedConnectivity {
    extract(
        schematic.as_ref(),
        |binding| hierarchy?.resolved_symbol_for(binding),
        |name| hierarchy?.canonical_global_label(name),
    )
}

/// Resolve terminal geometry against the shared hierarchy authority.
pub fn terminal_positions_with_hierarchy(
    component: &Component,
    hierarchy: Option<&HierarchySource<'_>>,
) -> Vec<(String, Point)> {
    terminal_positions(component, &|binding| {
        hierarchy?.resolved_symbol_for(binding)
    })
}

/// Resolve a schematic point, including points between traced wire vertices.
pub fn net_at_schematic_point<'a>(
    schematic: &SchematicDocument,
    nets: &'a [Net],
    point_to_net: &HashMap<Point, usize>,
    point: Point,
) -> Option<&'a Net> {
    if let Some(&id) = point_to_net.get(&point) {
        return nets.iter().find(|net| net.id == id);
    }
    for wire in &schematic.wires {
        if wire.contains_point(point) {
            let first = wire.points.first()?;
            let id = *point_to_net.get(first)?;
            return nets.iter().find(|net| net.id == id);
        }
    }
    None
}

/// One placed terminal, bound to the node the deck emits for it.
#[derive(Debug, Clone)]
pub struct ExtractedTerminal {
    /// Owning component, for selection and cross-probing.
    pub component_id: u64,
    /// Terminal name on that instance.
    pub pin: String,
    /// Where the terminal sits in schematic space.
    pub point: Point,
    /// The node name the deck writes for that net.
    pub net_name: String,
    /// Whether anything else in the drawing meets this terminal: a conductor,
    /// another terminal, a net label, or a typed bus tap. A terminal that meets
    /// nothing is an open pin, and this is the only place that judgement is
    /// made.
    pub attached: bool,
}

/// What a connectivity diagnostic is about.
///
/// The kinds a design check has a rule for are named individually so it can
/// route each to its own finding; everything else the naming pass refuses is
/// [`ConnectivityDiagnosticKind::NetNaming`], which blocks the deck and has no
/// electrical rule of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectivityDiagnosticKind {
    /// Bus geometry or declaration is structurally invalid.
    MalformedBus,
    /// A bus carries no typed declaration.
    UnnamedBus,
    /// Connected declarations, a tap selector, or a label and a typed member
    /// disagree about which conductors a net carries.
    BusRangeConflict,
    /// A bus tap does not terminate on its required target kind.
    DanglingBusTap,
    /// Scalar and vector connectivity are mixed at a bus tap.
    MixedBusTap,
    /// A net label stands on neither a conductor nor a terminal.
    OrphanNetLabel,
    /// A vector join whose two ends declare different conductors.
    VectorWidthMismatch,
    /// A name the deck cannot carry: an anonymous interface port, an invalid
    /// label, or two labels claiming one net.
    NetNaming,
    /// A net label, pin or bus-tap end on a crossing of two wire interiors
    /// with no junction: the drawing does not say which wire it means.
    AmbiguousCrossing,
    /// One wire runs through both pins of a two-terminal part, so the part
    /// is shorted out of the circuit.
    ShortedPart,
}

/// Where a connectivity diagnostic points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectivityAnchor {
    /// A position in schematic space.
    Point(Point),
    /// A drawn bus.
    Bus(u64),
    /// A drawn bus tap.
    BusTap(u64),
    /// A drawn net label, by the name it carries.
    NetLabel(String),
    /// An electrical node, by name.
    Net(String),
    /// A placed component, with its authored reference.
    Component { id: u64, name: String },
    /// A drawn wire.
    Wire(u64),
}

/// One thing the extraction found wrong with the drawing's connectivity.
#[derive(Debug, Clone)]
pub struct ConnectivityDiagnostic {
    /// What the diagnostic is about.
    pub kind: ConnectivityDiagnosticKind,
    /// Whether the deck refuses to emit while this stands.
    pub blocking: bool,
    /// The one rendering of this finding, quoting the spellings the drawing
    /// uses.
    pub message: String,
    /// Where it points.
    pub anchor: ConnectivityAnchor,
    /// The placed component it is about, when it is about one: the port with
    /// a name no net can take, the part whose terminal meets a bus of another
    /// width.
    pub component: Option<u64>,
    /// The other objects it is about: the wire through a shorted part's
    /// pins, the wires of an unmarked crossing, the bus a declaration
    /// conflicts with, the geometry a tap wrongly lands on.
    pub related: Vec<ConnectivityAnchor>,
}

/// Everything one cell view's drawing says about what is connected to what.
#[derive(Debug, Clone, Default)]
pub struct ExtractedConnectivity {
    /// Every electrical net, named as the deck names it.
    pub nets: Vec<Net>,
    /// Node points to net identity. Points between nodes resolve through the
    /// conductor they lie on rather than appearing here.
    pub point_to_net: HashMap<Point, usize>,
    /// Every placed terminal, bound to its net.
    pub terminals: Vec<ExtractedTerminal>,
    /// The vector nets the drawing declares, and the joins that disagree about
    /// width. The projection onto scalar nodes has already happened in `nets`;
    /// this is the declaration-level view the width policy judges.
    pub vector_nets: VectorConnectivity,
    /// What the extraction found wrong, in the order it found it.
    pub diagnostics: Vec<ConnectivityDiagnostic>,
    /// The net the deck emits as node 0, when a ground symbol binds one.
    pub ground_net: Option<usize>,
    /// Nets a typed bus tap binds. A tap is a real electrical endpoint that no
    /// placed terminal represents, so a conductor that reaches one is not
    /// dangling even with no instance on it.
    pub tapped_nets: HashSet<usize>,
    /// Deck node name to the spelling the drawing shows, for the nodes where
    /// the two differ — the projected bits of a vector, whose `#` separator no
    /// one can author. A message that quoted the deck spelling would be naming
    /// a net the drawing does not contain.
    pub display_names: HashMap<String, String>,
}

impl ExtractedConnectivity {
    /// The net a drawn point belongs to.
    ///
    /// Every point the drawing gives meaning to — a wire vertex, a terminal, a
    /// junction, a net-label anchor, a typed bus tap — is a node of the traced
    /// graph, so this is a lookup rather than a second traversal. A coordinate
    /// between nodes belongs to the conductor it lies on, and the caller that
    /// has that conductor asks [`ExtractedConnectivity::net_of_wire`] instead.
    pub fn net_at(&self, point: Point) -> Option<&Net> {
        let id = *self.point_to_net.get(&point)?;
        self.nets.iter().find(|net| net.id == id)
    }

    /// The net a drawn conductor belongs to.
    pub fn net_of_wire(&self, wire_id: u64) -> Option<&Net> {
        self.nets.iter().find(|net| net.wires.contains(&wire_id))
    }
}

/// Resolve one cell view's connectivity.
///
/// The borrowed lookups supply authored symbol geometry and canonical global
/// labels. Returning `None` retains placed geometry and the authored label.
pub fn extract(
    schematic: &SchematicDocument,
    resolve_symbol: impl Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    promote_label: impl Fn(&str) -> Option<String>,
) -> ExtractedConnectivity {
    joined(schematic, &resolve_symbol, &promote_label).finish()
}

/// Each placed terminal that nothing else in the drawing meets, an open pin,
/// as its component and its point, in drawing order. A pin the author marked
/// no-connect is meant to be open and is not one.
///
/// The judgement is [`ExtractedTerminal::attached`], made by the pass
/// [`extract`] makes: every phase that can join a terminal's net runs as it
/// runs there. Only naming the finished nets, which never decides whether
/// anything meets a terminal, is left out.
pub fn open_terminals(
    schematic: &SchematicDocument,
    resolve_symbol: impl Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    promote_label: impl Fn(&str) -> Option<String>,
) -> Vec<(u64, Point)> {
    let marked: FastMap<u64, &Component> = schematic
        .components
        .iter()
        .filter(|component| component.has_no_connects())
        .map(|component| (component.id, component))
        .collect();
    let mut pass = joined(schematic, &resolve_symbol, &promote_label);
    pass.bind_terminals()
        .into_iter()
        .filter(|terminal| !terminal.attached)
        .filter(|terminal| {
            marked
                .get(&terminal.component_id)
                .is_none_or(|component| !component.is_no_connect(&terminal.pin))
        })
        .map(|terminal| (terminal.component_id, terminal.point))
        .collect()
}

/// The pass with every phase that joins nets run: conductors traced, vectors
/// projected, then ports, labels and ground applied, in the label-winner
/// order. Told to stop (see [`crate::interrupt`]), it runs no further phase,
/// and what it joined is unfinished.
fn joined<'a, S, G>(
    schematic: &'a SchematicDocument,
    resolve_symbol: &'a S,
    promote_label: &'a G,
) -> Pass<'a, S, G>
where
    S: Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    G: Fn(&str) -> Option<String>,
{
    let mut pass = Pass::new(schematic, resolve_symbol, promote_label);
    let phases: [fn(&mut Pass<'a, S, G>); 5] = [
        Pass::trace_conductors,
        Pass::project_vector_nets,
        Pass::apply_interface_ports,
        Pass::apply_net_labels,
        Pass::identify_ground,
    ];
    for phase in phases {
        if crate::interrupt::interrupted() {
            break;
        }
        phase(&mut pass);
    }
    pass
}

/// One component's terminal names and positions, resolved through the authored
/// symbol when the lookup supplies one.
pub fn terminal_positions(
    component: &Component,
    resolve_symbol: &impl Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
) -> Vec<(String, Point)> {
    let resolved_symbol = component.library_cell.as_ref().and_then(resolve_symbol);
    component.terminal_positions_resolved(resolved_symbol.as_ref())
}

/// One net name as the drawing spells it.
///
/// A projected bit carries its deck spelling, and `#` is a character no one can
/// author, so a diagnostic that quoted it back would be describing a name the
/// drawing does not contain. The bit is rendered through the notation its own
/// declaration used — the declaration is the authority for the delimiters
/// exactly as it is for the width — and every other name is already the
/// authored form.
pub fn display_net_name(schematic: &SchematicDocument, name: &str) -> String {
    display_bit_name(name, declared_notation(schematic, name)).unwrap_or_else(|| name.to_owned())
}

/// The notation the vector that owns this deck bit was declared in.
///
/// Only declared bus geometry mints a projected bit, so the declaring bus is
/// where the delimiters come from. A name that no declaration claims is not a
/// bit and the answer is never used.
fn declared_notation(schematic: &SchematicDocument, deck_name: &str) -> BusNotation {
    let base = deck_name
        .rsplit_once('#')
        .map_or(deck_name, |(base, _)| base);
    schematic
        .buses
        .iter()
        .filter_map(|bus| bus.declaration.as_ref())
        .find(|declaration| declaration.name == base)
        .map_or(BusNotation::default(), |declaration| declaration.notation)
}

/// Net identity folds ASCII case because the emitted deck does: SPICE node
/// names are case-insensitive, so `Out` and `out` are one node in the
/// simulation whatever the document's naming policy says. That policy is an
/// authoring-syntax rule — which characters a name may contain — and never a
/// statement about which nets are the same net.
fn net_name_key(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Identity again, for a direct comparison: see [`net_name_key`].
fn net_names_equal(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn validate_net_name(name: &str, policy: NetNamingPolicy) -> Result<(), &'static str> {
    NetLabel::validate_name(name, policy)
}

/// A placed terminal bound to its net, and whether anything else meets it.
struct BoundTerminal {
    component_id: u64,
    pin: String,
    point: Point,
    net: usize,
    attached: bool,
}

/// The extraction in progress.
///
/// The phases run in one fixed order, and the order is the label-winner rule:
/// an interface port names its net first because the port list is the cell's
/// contract, then a typed bus member because a tap is an electrical
/// declaration, then the lowest-numbered ordinary label, and finally the
/// ground symbol, which overrides every name with node 0.
struct Pass<'a, S, G> {
    schematic: &'a SchematicDocument,
    resolve_symbol: &'a S,
    promote_label: &'a G,
    buses: BusConnectivityAnalysis,
    /// The nets, each with no points until [`Pass::finish`]: a net's points
    /// are the points `point_to_net` maps to it, and only the finished
    /// extraction is asked for them as a set.
    nets: Vec<Net>,
    point_to_net: FastMap<Point, usize>,
    ground_net: Option<usize>,
    vector_nets: VectorConnectivity,
    diagnostics: Vec<ConnectivityDiagnostic>,
    /// Labels, pins and tap ends on an unmarked crossing: they join neither
    /// wire, and one blocking finding already says so.
    ambiguous_points: FastSet<Point>,
    /// Each component's terminals, by its index in the drawing, resolved once
    /// for every phase that reads them.
    terminals: Vec<Vec<(String, Point)>>,
}

impl<'a, S, G> Pass<'a, S, G>
where
    S: Fn(&LibraryCellInstance) -> Option<ResolvedCellSymbol>,
    G: Fn(&str) -> Option<String>,
{
    fn new(schematic: &'a SchematicDocument, resolve_symbol: &'a S, promote_label: &'a G) -> Self {
        #[cfg(feature = "work-observation")]
        rspice_design_model::work_tally::record(|work| {
            work.connectivity_passes += 1;
            work.connectivity_objects += [
                schematic.components.len(),
                schematic.wires.len(),
                schematic.buses.len(),
                schematic.bus_taps.len(),
                schematic.junctions.len(),
                schematic.net_labels.len(),
            ]
            .into_iter()
            .sum::<usize>();
        });
        let mut buses = analyze_bus_connectivity(schematic);
        buses.scalar_taps.sort_by_key(|binding| binding.tap_id);
        let terminals = schematic
            .components
            .iter()
            .map(|component| terminal_positions(component, resolve_symbol))
            .collect();
        Self {
            schematic,
            resolve_symbol,
            promote_label,
            buses,
            nets: Vec::new(),
            point_to_net: FastMap::default(),
            ground_net: None,
            vector_nets: VectorConnectivity::default(),
            diagnostics: Vec::new(),
            ambiguous_points: FastSet::default(),
            terminals,
        }
    }

    /// Find every label, pin and tap end that sits exactly on a crossing of
    /// two wire interiors with no junction, and report each crossing once.
    ///
    /// Joining it to both wires would short them with no dot; joining it to
    /// one would be a guess. It joins neither, and the finding blocks until
    /// the user marks the crossing or moves the object onto one wire.
    fn find_ambiguous_crossings(&mut self) {
        let schematic = self.schematic;
        let crossings = CrossingIndex::new(&schematic.wires, &schematic.junctions);
        let mut found: Vec<(Point, String)> = Vec::new();
        for (component, terminals) in schematic.components.iter().zip(&self.terminals) {
            for (pin, point) in terminals {
                let point = *point;
                if crossings.is_unmarked_crossing(point) {
                    found.push((point, format!("Pin {pin} of {}", component.name)));
                }
            }
        }
        for label in &schematic.net_labels {
            if crossings.is_unmarked_crossing(label.pos) {
                found.push((label.pos, format!("Net label '{}'", label.name.trim())));
            }
        }
        for binding in &self.buses.scalar_taps {
            if crossings.is_unmarked_crossing(binding.point) {
                found.push((
                    binding.point,
                    format!("The bus tap for '{}'", binding.member_name),
                ));
            }
        }
        found.sort_by_key(|(point, _)| (point.x, point.y));
        for (point, what) in found {
            if self.ambiguous_points.insert(point) {
                // No wire has a vertex on an unmarked crossing, so every wire
                // through the point crosses there.
                let crossing = schematic
                    .wires
                    .iter()
                    .filter(|wire| wire.contains_point(point))
                    .map(|wire| ConnectivityAnchor::Wire(wire.id))
                    .collect();
                self.report_about(
                    ConnectivityDiagnosticKind::AmbiguousCrossing,
                    true,
                    format!(
                        "{what} at ({}, {}) sits where two wires cross with no junction, so it \
                         joins neither: place a junction to join the wires, or move it onto one \
                         wire",
                        point.x, point.y
                    ),
                    ConnectivityAnchor::Point(point),
                    crossing,
                );
            }
        }
    }

    /// Find every two-terminal part with one wire running through both of
    /// its pins. The deck sees both ends on one node, so the part does
    /// nothing; a part dropped onto a wire is the usual way in. A pin left
    /// joining neither wire of an unmarked crossing is not on the wire.
    fn find_shorted_parts(&mut self) {
        let schematic = self.schematic;
        // Asking every wire about both pins of every part would make this
        // the product of the part and wire counts.
        let wires_at = WiresThrough::new(&schematic.wires);
        let mut found = Vec::new();
        for (component, terminals) in schematic.components.iter().zip(&self.terminals) {
            let [(first_pin, first), (second_pin, second)] = terminals.as_slice() else {
                continue;
            };
            if first == second
                || self.ambiguous_points.contains(first)
                || self.ambiguous_points.contains(second)
            {
                continue;
            }
            let through_second = wires_at.indices(*second);
            let shorting = wires_at
                .indices(*first)
                .into_iter()
                .filter(|index| through_second.binary_search(index).is_ok())
                .map(|index| ConnectivityAnchor::Wire(schematic.wires[index].id))
                .collect::<Vec<_>>();
            if !shorting.is_empty() {
                // A message never names an empty reference.
                let identity = if component.name.trim().is_empty() {
                    format!("component #{}", component.id)
                } else {
                    component.name.clone()
                };
                found.push((
                    component.id,
                    component.name.clone(),
                    format!(
                        "{identity} is shorted: one wire runs through both its pins, \
                         {first_pin} and {second_pin}, so it does nothing in the circuit. \
                         Break the wire between the pins, or move the part off it"
                    ),
                    shorting,
                ));
            }
        }
        for (id, name, message, shorting) in found {
            self.report_about(
                ConnectivityDiagnosticKind::ShortedPart,
                false,
                message,
                ConnectivityAnchor::Component { id, name },
                shorting,
            );
        }
    }

    fn report(
        &mut self,
        kind: ConnectivityDiagnosticKind,
        blocking: bool,
        message: String,
        anchor: ConnectivityAnchor,
    ) {
        self.report_about(kind, blocking, message, anchor, Vec::new());
    }

    /// Report a finding that is about `related` as well as about where it
    /// points.
    fn report_about(
        &mut self,
        kind: ConnectivityDiagnosticKind,
        blocking: bool,
        message: String,
        anchor: ConnectivityAnchor,
        related: Vec<ConnectivityAnchor>,
    ) {
        let component = match &anchor {
            ConnectivityAnchor::Component { id, .. } => Some(*id),
            _ => None,
        };
        self.diagnostics.push(ConnectivityDiagnostic {
            kind,
            blocking,
            message,
            anchor,
            component,
            related,
        });
    }

    /// Say that the finding reported last is about the placed `component`.
    fn about_component(&mut self, component: u64) {
        if let Some(diagnostic) = self.diagnostics.last_mut() {
            diagnostic.component = Some(component);
        }
    }

    fn naming_error(&mut self, message: String, anchor: ConnectivityAnchor) {
        self.report(ConnectivityDiagnosticKind::NetNaming, true, message, anchor);
    }

    fn net(&self, id: usize) -> Option<&Net> {
        self.nets.iter().find(|net| net.id == id)
    }

    /// Extract electrical nets from wire connectivity.
    ///
    /// The graph holds only meaningful nodes — wire vertices, component
    /// terminals, junctions, and net-label anchors — and chains each wire
    /// segment through the candidates that lie on it. Connectivity is
    /// identical to enumerating every coordinate along every segment (a point
    /// matters only if some other geometry references it), at a fraction of
    /// the cost and memory.
    fn trace_conductors(&mut self) {
        let schematic = self.schematic;
        for index in 0..self.buses.diagnostics.len() {
            let diagnostic = self.buses.diagnostics[index].clone();
            let kind = match diagnostic.kind {
                BusDiagnosticKind::MalformedBus => ConnectivityDiagnosticKind::MalformedBus,
                BusDiagnosticKind::UnnamedBus => ConnectivityDiagnosticKind::UnnamedBus,
                BusDiagnosticKind::RangeConflict => ConnectivityDiagnosticKind::BusRangeConflict,
                BusDiagnosticKind::DanglingTap => ConnectivityDiagnosticKind::DanglingBusTap,
                BusDiagnosticKind::MixedTap => ConnectivityDiagnosticKind::MixedBusTap,
            };
            let anchor = if let Some(tap_id) = diagnostic.tap_id {
                ConnectivityAnchor::BusTap(tap_id)
            } else if let Some(bus_id) = diagnostic.bus_id {
                ConnectivityAnchor::Bus(bus_id)
            } else {
                ConnectivityAnchor::Point(diagnostic.point)
            };
            let blocking = kind != ConnectivityDiagnosticKind::UnnamedBus;
            self.report_about(
                kind,
                blocking,
                diagnostic.message,
                anchor,
                diagnostic.related,
            );
        }

        self.find_ambiguous_crossings();
        self.find_shorted_parts();
        let ambiguous = &self.ambiguous_points;

        // Every point that can be a node, sorted and deduplicated, so a node
        // is its index here. Seeds — wire vertices and terminals — are always
        // nets, even when isolated (a floating terminal must still get its
        // own SPICE node). Junctions, labels and tap ends join a segment when
        // they lie on it but are not seeds: a label floating in empty space
        // must NOT mint a net (it warns instead).
        let seeds = schematic
            .wires
            .iter()
            .flat_map(|wire| wire.points.iter().copied())
            .chain(self.terminals.iter().flatten().map(|(_, point)| *point))
            .map(|point| (point, true));
        let others = schematic
            .junctions
            .iter()
            .map(|junction| junction.pos)
            .chain(schematic.net_labels.iter().map(|label| label.pos))
            .chain(self.buses.scalar_taps.iter().map(|binding| binding.point))
            .map(|point| (point, false));
        let mut marked: Vec<(Point, bool)> = seeds.chain(others).collect();
        marked.sort_unstable_by_key(|&(point, _)| xy_order(point));
        // One node per point, which anything there may seed.
        let mut points: Vec<Point> = Vec::with_capacity(marked.len());
        let mut is_node: Vec<bool> = Vec::with_capacity(marked.len());
        for (point, seed) in marked {
            if points.last() == Some(&point) {
                if let Some(seeded) = is_node.last_mut() {
                    *seeded |= seed;
                }
            } else {
                points.push(point);
                is_node.push(seed);
            }
        }
        let index_of = |point: Point| {
            points
                .binary_search_by_key(&(point.x, point.y), |node| (node.x, node.y))
                .expect("a wire vertex is a seed")
        };

        // Chain candidates: points that join a segment when they lie on it,
        // by row and by column, each in order along its line because the
        // points are sorted by (x, y). An ambiguous point is not on any
        // segment's chain; a pin there keeps its own node.
        let mut by_row: FastMap<i32, Vec<(i32, usize)>> = FastMap::default();
        let mut by_col: FastMap<i32, Vec<(i32, usize)>> = FastMap::default();
        let mut candidates: Vec<usize> = Vec::new();
        for (index, point) in points.iter().enumerate() {
            if ambiguous.contains(point) {
                continue;
            }
            by_row.entry(point.y).or_default().push((point.x, index));
            by_col.entry(point.x).or_default().push((point.y, index));
            candidates.push(index);
        }

        // Joined points share a root; a point joined to another is a node
        // even when nothing seeds it.
        let mut parent: Vec<usize> = (0..points.len()).collect();
        fn root(parent: &mut [usize], mut node: usize) -> usize {
            while parent[node] != node {
                #[cfg(feature = "work-observation")]
                rspice_design_model::work_tally::record(|work| work.connectivity_steps += 1);
                parent[node] = parent[parent[node]];
                node = parent[node];
            }
            node
        }
        let mut link = |a: usize, b: usize| {
            #[cfg(feature = "work-observation")]
            rspice_design_model::work_tally::record(|work| work.connectivity_steps += 1);
            if a != b {
                is_node[a] = true;
                is_node[b] = true;
                let (a, b) = (root(&mut parent, a), root(&mut parent, b));
                if a != b {
                    parent[a.max(b)] = a.min(b);
                }
            }
        };

        for wire in &schematic.wires {
            for seg in wire.points.windows(2) {
                let (a, b) = (seg[0], seg[1]);
                if a.y == b.y {
                    // Horizontal: chain through candidates on this row.
                    let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
                    let mut prev = index_of(Point::new(x0, a.y));
                    if let Some(row) = by_row.get(&a.y) {
                        let lo = row.partition_point(|&(x, _)| x < x0);
                        let hi = row.partition_point(|&(x, _)| x <= x1);
                        for &(_, index) in &row[lo..hi] {
                            link(prev, index);
                            prev = index;
                        }
                    }
                    link(prev, index_of(Point::new(x1, a.y)));
                } else if a.x == b.x {
                    // Vertical: chain through candidates on this column.
                    let (y0, y1) = (a.y.min(b.y), a.y.max(b.y));
                    let mut prev = index_of(Point::new(a.x, y0));
                    if let Some(column) = by_col.get(&a.x) {
                        let lo = column.partition_point(|&(y, _)| y < y0);
                        let hi = column.partition_point(|&(y, _)| y <= y1);
                        for &(_, index) in &column[lo..hi] {
                            link(prev, index);
                            prev = index;
                        }
                    }
                    link(prev, index_of(Point::new(a.x, y1)));
                } else {
                    // Any-angle conductors have the same exact attachment
                    // semantics as Manhattan conductors. Terminals, labels,
                    // junctions, bus-tap endpoints, and another wire's
                    // endpoint on this segment all split its electrical
                    // chain. Interior/interior crossings stay disconnected
                    // unless an explicit junction is authored there.
                    let segment = WireSegment::new(a, b);
                    #[cfg(feature = "work-observation")]
                    rspice_design_model::work_tally::record(|work| {
                        work.connectivity_steps += candidates.len();
                    });
                    let mut on_segment = candidates
                        .iter()
                        .copied()
                        .filter(|&index| segment.contains_point(points[index]))
                        .collect::<Vec<_>>();
                    on_segment.sort_unstable_by_key(|&index| {
                        let dx = i128::from(points[index].x) - i128::from(a.x);
                        let dy = i128::from(points[index].y) - i128::from(a.y);
                        dx * dx + dy * dy
                    });
                    for pair in on_segment.windows(2) {
                        link(pair[0], pair[1]);
                    }
                }
            }
        }

        // Deterministic numbering is critical because auto-generated node
        // labels (net1, net2, ...) depend on it: nets are numbered from 1 in
        // the order of each one's first point by (x, y).
        let mut net_of_root: Vec<Option<usize>> = vec![None; points.len()];
        let mut nets: Vec<Net> = Vec::new();
        self.point_to_net.reserve(points.len());
        for (index, point) in points.iter().enumerate() {
            if !is_node[index] {
                continue;
            }
            let root = root(&mut parent, index);
            let position = *net_of_root[root].get_or_insert_with(|| {
                nets.push(Net::new(nets.len() + 1));
                nets.len() - 1
            });
            self.point_to_net.insert(*point, nets[position].id);
        }
        self.nets.extend(nets);
    }

    /// Project every vector net of this schematic into named scalar nodes.
    ///
    /// Runs between net extraction and interface-port naming: the bits exist
    /// before any name is resolved, so a scalar tap and a vector port both
    /// resolve onto the same projected node instead of racing to create it.
    fn project_vector_nets(&mut self) {
        let schematic = self.schematic;
        let resolve_symbol = self.resolve_symbol;
        let connectivity =
            vector_connectivity(&schematic.buses, &schematic.components, |component| {
                terminal_positions(component, resolve_symbol)
            });

        for mismatch in &connectivity.mismatches {
            self.report(
                ConnectivityDiagnosticKind::VectorWidthMismatch,
                true,
                mismatch.message(),
                ConnectivityAnchor::Point(mismatch.point),
            );
            self.about_component(mismatch.component);
        }

        let mut taken: HashSet<String> = self
            .nets
            .iter()
            .filter_map(|net| net.label.as_ref())
            .map(|label| label.to_ascii_lowercase())
            .collect();
        let mut next_id = self.nets.iter().map(|net| net.id).max().unwrap_or(0) + 1;
        for vector in &connectivity.nets {
            for member in vector.declaration.members() {
                let name = deck_bit_name(&vector.declaration.name, member.index);
                if !taken.insert(name.to_ascii_lowercase()) {
                    continue;
                }
                let mut projected = Net::new(next_id);
                projected.label = Some(name);
                self.nets.push(projected);
                next_id += 1;
            }
        }
        self.vector_nets = connectivity;
    }

    /// Fold interface ports into the extracted nets.
    ///
    /// A port names its net exactly like a label, and same-name ports connect
    /// their nets. This runs before [`Pass::apply_net_labels`] so the interface
    /// name wins label conflicts — the port list is the cell's contract. An
    /// unnamed port is an error: the interface cannot contain an anonymous pin.
    fn apply_interface_ports(&mut self) {
        let schematic = self.schematic;
        let policy = schematic.document_policy.net_naming;
        let mut name_to_net: HashMap<String, usize> = HashMap::new();
        for (index, component) in schematic.components.iter().enumerate() {
            if component.kind != ComponentType::Port {
                continue;
            }
            let Some(spec) = component.port_spec() else {
                self.naming_error(
                    format!(
                        "Unnamed interface port at ({}, {}) — name it or remove it",
                        component.pos.x, component.pos.y
                    ),
                    ConnectivityAnchor::Point(component.pos),
                );
                self.about_component(component.id);
                continue;
            };
            let Some(&(_, terminal)) = self.terminals[index].first() else {
                continue;
            };
            let Some(&net_id) = self.point_to_net.get(&terminal) else {
                continue;
            };
            // A vector port names no scalar node. Its conductors are the
            // projected bits of the vector net it joins, which already carry
            // the deck names the header declares; writing `DATA[7:0]` onto the
            // terminal's own net would put the authored delimiters — which no
            // probe survives — into the emitted deck.
            if spec.vector().is_some() {
                continue;
            }

            if let Err(error) = validate_net_name(&spec.name, policy) {
                self.naming_error(
                    format!("Invalid interface port name '{}': {error}", spec.name),
                    ConnectivityAnchor::Point(component.pos),
                );
                self.about_component(component.id);
                continue;
            }
            let key = net_name_key(&spec.name);
            match name_to_net.get(&key) {
                // Same port name elsewhere: one interface pin, one net.
                Some(&primary) if primary != net_id => self.merge_nets(primary, net_id),
                _ => {
                    name_to_net.insert(key, net_id);
                    if let Some(net) = self.nets.iter_mut().find(|net| net.id == net_id) {
                        net.label = Some(spec.name.clone());
                    }
                }
            }
        }
    }

    /// Fold user net labels into the extracted nets.
    ///
    /// A label names the net beneath it, and labels sharing a name connect
    /// their nets (standard schematic-label semantics). Conflicts keep the
    /// lowest-numbered label and warn; a label off any wire or terminal is
    /// reported as an orphan.
    fn apply_net_labels(&mut self) {
        let schematic = self.schematic;
        let policy = schematic.document_policy.net_naming;
        // Typed scalar aliases are the electrical contract, so resolve them
        // before ordinary labels. A conflicting free-form label is a blocking
        // error rather than a warning that silently changes DATA[n] into an
        // unrelated scalar node name.
        let typed_bindings = self.buses.scalar_taps.clone();

        // Seed with names already assigned (interface ports run first), so a
        // label matching a port name connects to the port's net instead of
        // minting a same-named twin.
        let mut name_to_net: HashMap<String, usize> = HashMap::new();
        for net in &self.nets {
            let Some(label) = net.label.as_ref() else {
                continue;
            };
            name_to_net.insert(net_name_key(label), net.id);
            // A projected bit is named in the deck spelling, which no one can
            // author; a label reaches it by the spelling its declaration
            // shows, with or without a tap anywhere selecting it.
            let authored = display_net_name(schematic, label);
            if authored != *label {
                name_to_net.entry(net_name_key(&authored)).or_insert(net.id);
            }
        }
        // The authored spelling is what a user could have written, so it is
        // what gets validated, keyed and reported; the deck spelling is what
        // the net is actually named, because `<3>` does not survive a probe.
        for binding in &typed_bindings {
            let name = binding.member_name.as_str();
            let deck_name = binding.deck_name.as_str();
            if let Err(error) = validate_net_name(name, policy) {
                self.naming_error(
                    format!("Invalid typed bus member '{name}': {error}"),
                    ConnectivityAnchor::Point(binding.point),
                );
                continue;
            }
            let bound = self.point_to_net.get(&binding.point).copied();
            let Some(net_id) = bound else {
                if self.ambiguous_points.contains(&binding.point) {
                    continue;
                }
                self.naming_error(
                    format!(
                        "Typed bus member '{name}' at ({}, {}) is not on a scalar net",
                        binding.point.x, binding.point.y
                    ),
                    ConnectivityAnchor::BusTap(binding.tap_id),
                );
                continue;
            };
            let assigned = self.net(net_id).and_then(|net| net.label.clone());
            if let Some(existing) = assigned
                && !net_names_equal(&existing, name)
                && !net_names_equal(&existing, deck_name)
            {
                let existing = display_net_name(schematic, &existing);
                self.report(
                    ConnectivityDiagnosticKind::BusRangeConflict,
                    true,
                    format!("Typed bus member '{name}' conflicts with net name '{existing}'"),
                    ConnectivityAnchor::Net(name.to_owned()),
                );
                continue;
            }

            // The bit this tap selects may already exist as a projected node of
            // its bus. Both spellings are looked up so the tap merges into that
            // node instead of creating a second one under the same deck name.
            let key = net_name_key(name);
            let deck_key = net_name_key(deck_name);
            let effective_net_id = match name_to_net
                .get(&key)
                .or_else(|| name_to_net.get(&deck_key))
                .copied()
            {
                Some(primary) if primary != net_id => {
                    self.merge_nets(primary, net_id);
                    primary
                }
                _ => net_id,
            };
            name_to_net.insert(key, effective_net_id);
            name_to_net.insert(deck_key, effective_net_id);
            if let Some(net) = self.nets.iter_mut().find(|net| net.id == effective_net_id) {
                net.label = Some(deck_name.to_owned());
            }
        }

        let mut labels: Vec<&NetLabel> = schematic.net_labels.iter().collect();
        labels.sort_by_key(|label| label.id);
        for label in labels {
            let authored_name = label.name.trim();
            if authored_name.is_empty() {
                continue;
            }
            if let Err(error) = validate_net_name(authored_name, policy) {
                self.naming_error(
                    format!("Invalid net label '{authored_name}': {error}"),
                    ConnectivityAnchor::NetLabel(label.name.clone()),
                );
                continue;
            }
            let declaration = label.global_declaration();
            let promoted_name =
                (self.promote_label)(declaration.as_deref().unwrap_or(authored_name));
            let name = promoted_name.as_deref().unwrap_or(authored_name);
            let bound = self.point_to_net.get(&label.pos).copied();
            let Some(net_id) = bound else {
                if self.ambiguous_points.contains(&label.pos) {
                    continue;
                }
                self.report(
                    ConnectivityDiagnosticKind::OrphanNetLabel,
                    false,
                    format!(
                        "Net label '{authored_name}' at ({}, {}) is not on a wire or terminal",
                        label.pos.x, label.pos.y
                    ),
                    ConnectivityAnchor::NetLabel(label.name.clone()),
                );
                continue;
            };

            let typed_conflict = typed_bindings.iter().find_map(|binding| {
                (self.point_to_net.get(&binding.point) == Some(&net_id)
                    && !net_names_equal(&binding.member_name, name))
                .then(|| binding.member_name.clone())
            });
            if let Some(typed_name) = typed_conflict {
                let message =
                    format!("Net label '{name}' conflicts with typed bus member '{typed_name}'");
                self.report(
                    ConnectivityDiagnosticKind::BusRangeConflict,
                    true,
                    message,
                    ConnectivityAnchor::Net(typed_name),
                );
                continue;
            }

            let key = net_name_key(name);
            match name_to_net.get(&key) {
                // Same name on another net: connect them.
                Some(&primary) if primary != net_id => self.merge_nets(primary, net_id),
                _ => {
                    name_to_net.insert(key, net_id);
                    // A tap already named this net in the deck spelling, and a
                    // label that disagreed with the member errored above. This
                    // one agrees, so it must not rewrite the node's identity
                    // back into the authored delimiters.
                    if typed_bindings
                        .iter()
                        .any(|binding| self.point_to_net.get(&binding.point) == Some(&net_id))
                    {
                        continue;
                    }
                    let existing = self.net(net_id).and_then(|net| net.label.clone());
                    match existing {
                        Some(existing) if !net_names_equal(&existing, name) => {
                            let existing = display_net_name(schematic, &existing);
                            let message = format!(
                                "Net carries conflicting labels '{existing}' and '{name}'; \
                                 keeping '{existing}'"
                            );
                            self.report(
                                ConnectivityDiagnosticKind::NetNaming,
                                false,
                                message,
                                ConnectivityAnchor::Net(existing),
                            );
                        }
                        _ => {
                            if let Some(net) = self.nets.iter_mut().find(|net| net.id == net_id) {
                                net.label = Some(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Merge net `loser` into `winner`: repoint the lookup, which carries its
    /// points over, fold in its label, and drop it from the net list.
    fn merge_nets(&mut self, winner: usize, loser: usize) {
        if winner == loser {
            return;
        }
        let Some(index) = self.nets.iter().position(|net| net.id == loser) else {
            return;
        };
        let loser_net = self.nets.remove(index);
        for net_id in self.point_to_net.values_mut() {
            if *net_id == loser {
                *net_id = winner;
            }
        }
        if let Some(net) = self.nets.iter_mut().find(|net| net.id == winner) {
            net.merge(&loser_net);
        }
    }

    /// Bind every ground symbol's net, and every net named by a ground alias
    /// (`0`, `GND`, `GND!`, `GROUND`, any case), to node 0.
    ///
    /// Standard schematic semantics: separate ground symbols are the same
    /// electrical node even with no drawn wire between them, as the deck's
    /// one `0` makes them. They are merged into one net, the way same-named
    /// labels are, so the design has the node count the deck has.
    fn identify_ground(&mut self) {
        let schematic = self.schematic;
        for (index, component) in schematic.components.iter().enumerate() {
            if crate::interrupt::interrupted() {
                return;
            }
            if component.kind != ComponentType::Ground {
                continue;
            }
            if let Some((_, terminal_pos)) = self.terminals[index].first()
                && let Some(&net_id) = self.point_to_net.get(terminal_pos)
            {
                self.join_ground(net_id);
            }
        }
        // The same predicate decides the deck's node name, so the design has
        // exactly the ground nets the deck has: one.
        let labelled_ground: Vec<usize> = self
            .nets
            .iter()
            .filter(|net| net.label.as_deref().is_some_and(is_ground_reference))
            .map(|net| net.id)
            .collect();
        for net_id in labelled_ground {
            self.join_ground(net_id);
        }
    }

    fn join_ground(&mut self, net_id: usize) {
        let ground = *self.ground_net.get_or_insert(net_id);
        self.merge_nets(ground, net_id);
        if let Some(net) = self.nets.iter_mut().find(|net| net.id == ground) {
            net.label = Some("0".to_string());
        }
    }

    /// Bind every placed terminal to its net, in drawing order, and judge
    /// whether anything else meets it: another point of its net, another
    /// terminal on it, a name written onto its point, or a bus of its own
    /// declaration under a vector terminal.
    fn bind_terminals(&mut self) -> Vec<BoundTerminal> {
        let schematic = self.schematic;

        // An annotation is a name written onto a point: it holds a terminal
        // that meets no conductor into the drawing rather than leaving it open.
        let annotations: FastSet<Point> = schematic
            .net_labels
            .iter()
            .map(|label| label.pos)
            .chain(self.buses.scalar_taps.iter().map(|binding| binding.point))
            .collect();

        // A vector terminal joins the vector net of the bus beneath it, which
        // no scalar net records: that bus meets it as a wire meets a scalar
        // terminal.
        let on_buses: FastSet<Point> = self
            .vector_nets
            .nets
            .iter()
            .flat_map(|net| net.terminals.iter().copied())
            .collect();

        let mut bound: Vec<(u64, String, Point, usize)> = Vec::new();
        let mut terminal_counts: FastMap<usize, usize> = FastMap::default();
        let terminals = std::mem::take(&mut self.terminals);
        for (component, terminals) in schematic.components.iter().zip(terminals) {
            for (pin, point) in terminals {
                let Some(&net_id) = self.point_to_net.get(&point) else {
                    continue;
                };
                *terminal_counts.entry(net_id).or_default() += 1;
                bound.push((component.id, pin, point, net_id));
            }
        }

        // How many points each net spans: the points the lookup maps to it.
        let mut spans: FastMap<usize, usize> = self.nets.iter().map(|net| (net.id, 0)).collect();
        for net in self.point_to_net.values() {
            if let Some(span) = spans.get_mut(net) {
                *span += 1;
            }
        }
        bound
            .into_iter()
            .map(|(component_id, pin, point, net)| BoundTerminal {
                component_id,
                pin,
                point,
                net,
                attached: spans.get(&net).copied().unwrap_or_default() > 1
                    || terminal_counts.get(&net).copied().unwrap_or_default() > 1
                    || annotations.contains(&point)
                    || on_buses.contains(&point),
            })
            .collect()
    }

    fn finish(mut self) -> ExtractedConnectivity {
        let schematic = self.schematic;

        // A wire belongs to exactly one net; index it under that net so a
        // conductor-level finding can name the drawn object. The net is found
        // by a map, the first net carrying the id as before, rather than by a
        // search of every net for every wire.
        let mut net_positions: FastMap<usize, usize> = FastMap::default();
        net_positions.reserve(self.nets.len());
        for (position, net) in self.nets.iter().enumerate() {
            net_positions.entry(net.id).or_insert(position);
        }
        // A net's points are the points the lookup maps to it.
        for (&point, net_id) in &self.point_to_net {
            if let Some(&position) = net_positions.get(net_id) {
                self.nets[position].add_point(point);
            }
        }
        for wire in &schematic.wires {
            let Some(&net_id) = wire.points.first().and_then(|p| self.point_to_net.get(p)) else {
                continue;
            };
            if let Some(&position) = net_positions.get(&net_id) {
                self.nets[position].wires.push(wire.id);
            }
        }

        let tapped_nets: HashSet<usize> = self
            .buses
            .scalar_taps
            .iter()
            .filter_map(|binding| self.point_to_net.get(&binding.point).copied())
            .collect();

        let bound = self.bind_terminals();
        let names: FastMap<usize, String> = self
            .nets
            .iter()
            .map(|net| (net.id, net.spice_name()))
            .collect();
        let display_names: HashMap<String, String> = names
            .values()
            .filter_map(|name| {
                let shown = display_net_name(schematic, name);
                (shown != *name).then(|| (name.clone(), shown))
            })
            .collect();
        let terminals = bound
            .into_iter()
            .map(|terminal| ExtractedTerminal {
                component_id: terminal.component_id,
                pin: terminal.pin,
                point: terminal.point,
                net_name: names
                    .get(&terminal.net)
                    .cloned()
                    .unwrap_or_else(|| format!("net{}", terminal.net)),
                attached: terminal.attached,
            })
            .collect();

        ExtractedConnectivity {
            nets: self.nets,
            point_to_net: self.point_to_net.into_iter().collect(),
            terminals,
            vector_nets: self.vector_nets,
            diagnostics: self.diagnostics,
            ground_net: self.ground_net,
            tapped_nets,
            display_names,
        }
    }
}
