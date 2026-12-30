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

use crate::fast_hash::{FastMap, FastSet};
use crate::hierarchy::{HierarchySource, is_global_by_spelling};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::schematic::bus::{BusNotation, VectorConnectivity, vector_connectivity};
use crate::schematic::component::{Component, LibraryCellInstance};
use crate::schematic::component_type::ComponentType;
use crate::schematic::document::SchematicDocument;
use crate::schematic::document_policy::NetNamingPolicy;
use crate::schematic::ground_names::is_ground_reference;
use crate::schematic::junction_edit::CrossingIndex;
use crate::schematic::net_label::NetLabel;
use crate::schematic::wire::WiresThrough;
use rspice_design_model::Point;

pub mod bus;
pub(crate) mod contact;
mod names;
mod net;
mod numbers;
pub mod shared_nodes;
pub mod summary;
#[cfg(test)]
mod tests;
mod vector_names;
use bus::{BusConnectivityAnalysis, BusDiagnosticKind, analyze_bus_connectivity};
use contact::Contacts;
use names::{NetNames, Right, Writer, WrittenName};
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

/// Connectivity of one drawing by itself: its parts as they are placed, and a
/// name global where its own spelling says so. A supply symbol's node is then
/// apart from a local net of the same name, as it is in the deck.
pub fn extract_drawing(schematic: &SchematicDocument) -> ExtractedConnectivity {
    let promote = |name: &str| is_global_by_spelling(name).then(|| name.to_owned());
    extract(schematic, |_| None, promote)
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
        return net_by_id(nets, id);
    }
    for wire in &schematic.wires {
        if wire.contains_point(point) {
            let first = wire.points.first()?;
            let id = *point_to_net.get(first)?;
            return net_by_id(nets, id);
        }
    }
    None
}

/// The net called `id`. The extraction numbers nets as it finds them and
/// keeps them in that order.
fn net_by_id(nets: &[Net], id: usize) -> Option<&Net> {
    let at = nets.binary_search_by_key(&id, |net| net.id).ok()?;
    nets.get(at)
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
    /// Two names are written on one net, which goes by one of them.
    JoinedNetNames,
    /// A net label, pin or bus-tap end on a crossing of two wire interiors
    /// with no junction: the drawing does not say which wire it means.
    AmbiguousCrossing,
    /// One wire runs through both pins of a two-terminal part, so the part
    /// is shorted out of the circuit.
    ShortedPart,
    /// An interface pin stands on the net of another pin, or on ground. One
    /// net of a cell is one node, so a placed copy could not connect it.
    TiedInterfacePin,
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
    /// Every name the drawing writes on a net, folded, to that net's
    /// identity: the names it does not carry as well as the one it does.
    net_of_name: HashMap<String, usize>,
    /// Each global written on a net that carries another name, with that net.
    renamed_globals: Vec<(String, usize)>,
    /// The net each number the drawing keeps leads to, in its table's order.
    numbered: Vec<Option<usize>>,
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
        net_by_id(&self.nets, id)
    }

    /// The net the drawing knows by `name`, in any letter case: the name the
    /// netlist gives it, or any other name written on it.
    pub fn net_named(&self, name: &str) -> Option<&Net> {
        let id = *self.net_of_name.get(&name_key(name))?;
        net_by_id(&self.nets, id)
    }

    /// Resolve each connected bus once in declaration order. Taps, labels
    /// and ties to ground may give individual bits a different deck name.
    pub(crate) fn vector_conductors<T>(&self, project: impl Fn(&Net) -> T) -> Vec<Vec<Option<T>>> {
        self.vector_nets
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
                    .map(|bit| {
                        self.net_named(&deck_bit_name(&bit.name, bit.index))
                            .map(&project)
                    })
                    .collect()
            })
            .collect()
    }

    /// The names that lead to each net besides the one it carries, by the
    /// net's id, in one letter case: those written on it, and the numbers it
    /// was called by.
    pub(crate) fn other_names(&self) -> HashMap<usize, Vec<String>> {
        let carried: HashMap<usize, String> = self
            .nets
            .iter()
            .map(|net| (net.id, name_key(&net.spice_name())))
            .collect();
        let mut others: HashMap<usize, Vec<String>> = HashMap::new();
        for (name, id) in &self.net_of_name {
            if carried.get(id).is_some_and(|own| own != name) {
                others.entry(*id).or_default().push(name.clone());
            }
        }
        for names in others.values_mut() {
            names.sort_unstable();
        }
        others
    }

    /// Each global the drawing writes on a net that carries another name: the
    /// global as written, and that net.
    pub fn renamed_globals(&self) -> impl Iterator<Item = (&str, &Net)> {
        self.renamed_globals.iter().filter_map(|(name, id)| {
            let net = net_by_id(&self.nets, *id)?;
            Some((name.as_str(), net))
        })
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
/// projected, then every written name collected, and the nets one name stands
/// on made one. Told to stop (see [`crate::interrupt`]), it runs no further
/// phase, and what it joined is unfinished.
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
    let phases: [fn(&mut Pass<'a, S, G>); 6] = [
        Pass::trace_conductors,
        Pass::project_vector_nets,
        Pass::apply_interface_ports,
        Pass::apply_net_labels,
        Pass::apply_pin_nets,
        Pass::identify_ground,
    ];
    for phase in phases {
        if crate::interrupt::interrupted() {
            break;
        }
        phase(&mut pass);
    }
    pass.join_named_nets();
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

/// [`net_name_key`] with every spelling of ground read as node 0.
pub(crate) fn name_key(name: &str) -> String {
    if is_ground_reference(name) {
        return "0".to_owned();
    }
    net_name_key(name)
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

struct NetAssignments {
    net_of_name: HashMap<String, usize>,
    renamed_globals: Vec<(String, usize)>,
    numbered: Vec<Option<usize>>,
}

/// The order of a name a pin writes by itself: after every name of its right
/// that the drawing shows.
const BY_ITSELF: u64 = u64::MAX;

/// The extraction in progress.
///
/// The phases trace the drawn conductors and collect the names written on
/// them. Which of a net's names it carries is decided once, when every name is
/// in: see [`names`].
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
    names: NetNames,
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
            names: NetNames::default(),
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
        // A label floating in empty space must not make a net: it warns
        // instead. A pin on its own is one, for it must get its own node.
        let marks = schematic
            .junctions
            .iter()
            .map(|junction| junction.pos)
            .chain(schematic.net_labels.iter().map(|label| label.pos))
            .chain(self.buses.scalar_taps.iter().map(|binding| binding.point));
        let pins = self.terminals.iter().flatten().map(|(_, point)| *point);
        let (point_to_net, count) =
            Contacts::trace(schematic.wires.iter(), pins, marks, &self.ambiguous_points)
                .into_nets();
        self.point_to_net = point_to_net;
        self.nets.extend((1..=count).map(Net::new));
        self.names.add_nets(self.nets.len());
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

        for vector in &connectivity.nets {
            for member in vector.declaration.members() {
                let name = deck_bit_name(&vector.declaration.name, member.index);
                // A label or a tap reaches the bit by the spelling the
                // drawing shows, which is not the one the netlist carries.
                self.names.declare_bit(&member.to_string(), &name);
                if self.names.net_of(&name).is_some() {
                    continue;
                }
                let id = self.nets.len() + 1;
                self.nets.push(Net::new(id));
                self.names.add_nets(id);
                self.names.write(id, &name, Writer::Bus, id as u64);
            }
        }
        self.vector_nets = connectivity;
    }

    /// Collect the names of the interface ports.
    ///
    /// A port names its net exactly like a label, so ports of one name connect
    /// their nets. An unnamed port is an error: the interface cannot contain
    /// an anonymous pin.
    fn apply_interface_ports(&mut self) {
        let schematic = self.schematic;
        let policy = schematic.document_policy.net_naming;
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
            // A vector port names no scalar node. Its conductors are the bits
            // of the bus it joins, which are the nodes the header declares.
            if let Some(declaration) = spec.vector() {
                for member in declaration.members() {
                    let name = deck_bit_name(&declaration.name, member.index);
                    if let Some(net) = self.names.net_of(&name) {
                        self.names.write(net, &name, Writer::Pin, index as u64);
                    }
                }
                continue;
            }
            let Some(&(_, terminal)) = self.terminals[index].first() else {
                continue;
            };
            let Some(&net) = self.point_to_net.get(&terminal) else {
                continue;
            };
            if let Err(error) = validate_net_name(&spec.name, policy) {
                self.naming_error(
                    format!("Invalid interface port name '{}': {error}", spec.name),
                    ConnectivityAnchor::Point(component.pos),
                );
                self.about_component(component.id);
                continue;
            }
            self.names.write(net, &spec.name, Writer::Pin, index as u64);
        }
    }

    /// Collect the names of the bus taps and the net labels.
    ///
    /// A tap writes the bit it takes onto the wire it ends on. A label names
    /// the net beneath it, and labels sharing a name connect their nets; one
    /// off any wire or terminal is reported as an orphan.
    fn apply_net_labels(&mut self) {
        let schematic = self.schematic;
        let policy = schematic.document_policy.net_naming;
        // The authored spelling is what a user could have written, so it is
        // what gets validated and reported; the netlist spelling is what the
        // net is actually named, because `<3>` does not survive a probe.
        for index in 0..self.buses.scalar_taps.len() {
            let binding = self.buses.scalar_taps[index].clone();
            let name = binding.member_name.as_str();
            if let Err(error) = validate_net_name(name, policy) {
                self.naming_error(
                    format!("Invalid typed bus member '{name}': {error}"),
                    ConnectivityAnchor::Point(binding.point),
                );
                continue;
            }
            let Some(&net) = self.point_to_net.get(&binding.point) else {
                if !self.ambiguous_points.contains(&binding.point) {
                    self.naming_error(
                        format!(
                            "Typed bus member '{name}' at ({}, {}) is not on a scalar net",
                            binding.point.x, binding.point.y
                        ),
                        ConnectivityAnchor::BusTap(binding.tap_id),
                    );
                }
                continue;
            };
            self.names.declare_bit(name, &binding.deck_name);
            self.names
                .write(net, &binding.deck_name, Writer::Tap, binding.tap_id);
        }

        for label in &schematic.net_labels {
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
            let Some(&net) = self.point_to_net.get(&label.pos) else {
                if !self.ambiguous_points.contains(&label.pos) {
                    self.report(
                        ConnectivityDiagnosticKind::OrphanNetLabel,
                        false,
                        format!(
                            "Net label '{authored_name}' at ({}, {}) is not on a wire or terminal",
                            label.pos.x, label.pos.y
                        ),
                        ConnectivityAnchor::NetLabel(label.name.clone()),
                    );
                }
                continue;
            };
            // Which names are global, and how, is the hierarchy's to say.
            let declaration = label.global_declaration();
            let global = (self.promote_label)(declaration.as_deref().unwrap_or(authored_name));
            let (name, writer) = match &global {
                Some(global) => (global.as_str(), Writer::Global),
                None => (authored_name, Writer::Label),
            };
            self.names.write(net, name, writer, label.id);
        }
    }

    /// Write the net each pin joins by itself, ground or a global, onto its own.
    /// What the drawing writes there comes before it.
    fn apply_pin_nets(&mut self) {
        for (component, terminals) in self.schematic.components.iter().zip(&self.terminals) {
            for (pin, point) in terminals {
                if let Some(name) = component.pin_net(pin)
                    && let Some(&net) = self.point_to_net.get(point)
                {
                    if is_ground_reference(name) {
                        self.names.write(net, "0", Writer::GroundSymbol, BY_ITSELF);
                    } else {
                        let global = (self.promote_label)(&format!("{name}!"));
                        let (name, writer) = match &global {
                            Some(global) => (global.as_str(), Writer::Global),
                            None => (name, Writer::Label),
                        };
                        self.names.write(net, name, writer, BY_ITSELF);
                    }
                }
            }
        }
    }

    /// The pin that puts `net` on the net of name `key` by itself, as its
    /// part and its name.
    fn pin_joining(&self, net: usize, key: &str) -> Option<(&'a Component, &str)> {
        let parts = self.schematic.components.iter().zip(&self.terminals);
        parts
            .flat_map(|(part, pins)| pins.iter().map(move |pin| (part, pin)))
            .find(|(part, (pin, point))| {
                let joins = part.pin_net(pin).is_some_and(|name| {
                    let own = if is_ground_reference(name) { "0" } else { name };
                    net_name_key(own) == key.trim_end_matches('!')
                });
                joins && self.point_to_net.get(point) == Some(&net)
            })
            .map(|(part, (pin, _))| (part, pin.as_str()))
    }

    /// Write node 0 onto the net of every ground symbol.
    ///
    /// Separate ground symbols are one electrical node even with no drawn wire
    /// between them, and so is every net named by a ground alias (`0`, `GND`,
    /// `GND!`, `GROUND`, any case), as the deck's one `0` makes them.
    fn identify_ground(&mut self) {
        let schematic = self.schematic;
        for (index, component) in schematic.components.iter().enumerate() {
            if crate::interrupt::interrupted() {
                return;
            }
            if component.kind == ComponentType::Ground
                && let Some((_, terminal)) = self.terminals[index].first()
                && let Some(&net) = self.point_to_net.get(terminal)
            {
                self.names
                    .write(net, "0", Writer::GroundSymbol, component.id);
            }
        }
    }

    /// Make every set of nets the names joined one net, under the lowest
    /// identity among them.
    fn join_named_nets(&mut self) {
        self.names.settle();
        for net in self.point_to_net.values_mut() {
            *net = self.names.net(*net);
        }
        let names = &mut self.names;
        self.nets.retain(|net| names.net(net.id) == net.id);
    }

    /// Give every net its name: the first of the names written on it by right,
    /// or a number no written name uses.
    fn name_nets(&mut self) -> NetAssignments {
        let (names, bits) = std::mem::take(&mut self.names).into_nets();
        let mut of_name: HashMap<String, usize> = names
            .iter()
            .map(|name| (name.key.clone(), name.net))
            .collect();
        for (authored, netlist) in bits {
            if let Some(&net) = of_name.get(&net_name_key(&netlist)) {
                of_name.entry(authored).or_insert(net);
            }
        }
        for on_net in names.chunk_by(|a, b| a.net == b.net) {
            if let Ok(position) = self.nets.binary_search_by_key(&on_net[0].net, |net| net.id) {
                self.nets[position].label = Some(on_net[0].spelling.clone());
                self.nets[position].global = on_net[0].right == Right::Global;
            }
            self.judge_names(on_net);
        }
        let renamed_globals = names
            .chunk_by(|a, b| a.net == b.net)
            .flat_map(|on_net| &on_net[1..])
            .filter(|name| name.right == Right::Global)
            .map(|name| (name.spelling.clone(), name.net))
            .collect();
        let numbered = numbers::nets_numbered(self.schematic, &self.terminals, &self.point_to_net);
        self.number_unnamed_nets(&mut of_name, &numbered);
        NetAssignments {
            net_of_name: of_name,
            renamed_globals,
            numbered,
        }
    }

    /// Give each net nobody named a number whose name the drawing does not
    /// write: the oldest the drawing keeps for it, of those `numbered` leads
    /// here, or one never given. The other numbers that lead to a net are
    /// names it answers to. A drawing that keeps none has its nets counted;
    /// there one name taken moves one net, which goes past every other.
    fn number_unnamed_nets(
        &mut self,
        of_name: &mut HashMap<String, usize>,
        numbered: &[Option<usize>],
    ) {
        let promote = self.promote_label;
        // An unconnected vector pin writes its bits on its net's name, so a
        // bus of that name would meet them.
        let buses: FastSet<String> = self
            .schematic
            .buses
            .iter()
            .filter_map(|bus| bus.declaration.as_ref())
            .map(|declaration| net_name_key(&declaration.name))
            .collect();
        let stored = &self.schematic.automatic_nets;
        let mut own: FastMap<usize, Vec<usize>> = FastMap::default();
        for (stored, net) in stored.nets().iter().zip(numbered) {
            if let Some(net) = net {
                own.entry(*net).or_default().push(stored.number);
            }
        }
        let mut next = if stored.is_empty() {
            self.nets.last().map_or(1, |net| net.id + 1)
        } else {
            stored.given() + 1
        };
        for net in &mut self.nets {
            let own = own.get(&net.id).map_or(&[][..], Vec::as_slice);
            let counted = [net.number];
            let candidates = if stored.is_empty() { &counted[..] } else { own };
            let taken = |number: usize| {
                let name = format!("net{number}");
                of_name.contains_key(&name) || buses.contains(&name) || promote(&name).is_some()
            };
            if net.label.is_none() {
                net.number = match candidates.iter().find(|&&number| !taken(number)) {
                    Some(&number) => number,
                    None => {
                        while taken(next) {
                            next += 1;
                        }
                        next += 1;
                        next - 1
                    }
                };
            }
            let answers_to: Vec<usize> = own
                .iter()
                .copied()
                .filter(|&number| !taken(number))
                .collect();
            if net.label.is_none() {
                of_name.insert(net.spice_name(), net.id);
            }
            for number in answers_to {
                of_name.entry(format!("net{number}")).or_insert(net.id);
            }
        }
    }

    /// Report what is wrong with the names one net carries, given in the order
    /// of their right.
    fn judge_names(&mut self, names: &[WrittenName]) {
        let schematic = self.schematic;
        let shown = |name: &WrittenName| display_net_name(schematic, &name.spelling);
        let member = names.iter().find(|name| name.by_tap);
        for (index, name) in names.iter().enumerate() {
            // A tap ties its wire to one conductor of its bus. Another name
            // there would change which conductor that is, so it is refused;
            // ground is not one, and may tie a bit down.
            if let Some(member) = member
                && name.key != member.key
                && name.right != Right::Ground
            {
                let member = shown(member);
                let name_shown = shown(name);
                self.report(
                    ConnectivityDiagnosticKind::BusRangeConflict,
                    true,
                    if name.by_tap || name.pin.is_some() {
                        format!(
                            "Typed bus member '{member}' conflicts with net name '{name_shown}'"
                        )
                    } else {
                        format!(
                            "Net label '{name_shown}' conflicts with typed bus member '{member}'"
                        )
                    },
                    ConnectivityAnchor::Net(member),
                );
                continue;
            }
            let kept = &names[0];
            if index > 0
                && let Some(pin) = name.pin
            {
                self.report_tied_pin(pin, kept.pin);
                continue;
            }
            // A supply and a label of its name are lettered alike.
            if index == 0
                || kept.right == Right::Global && kept.key.trim_end_matches('!') == name.key
            {
                continue;
            }
            let label = schematic
                .net_labels
                .iter()
                .find(|label| name.right != Right::Bit && label.id == name.order);
            let to_ground = kept.right == Right::Ground;
            // Nothing on the sheet says what a pin joins by itself.
            let by_itself = [kept, name].map(|name| {
                let pin = (name.order == BY_ITSELF)
                    .then(|| self.pin_joining(name.net, &name.key))
                    .flatten()?;
                Some(format!(
                    "Pin '{}' of {} joins '{}' by itself. ",
                    pin.1,
                    pin.0.name,
                    shown(name)
                ))
            });
            let by_itself = by_itself.into_iter().flatten().collect::<String>();
            let (kept, other) = (shown(kept), shown(name));
            let anchor = label.map_or_else(
                || ConnectivityAnchor::Net(other.clone()),
                |label| ConnectivityAnchor::NetLabel(label.name.clone()),
            );
            self.report_about(
                ConnectivityDiagnosticKind::JoinedNetNames,
                false,
                if to_ground {
                    format!("{by_itself}'{other}' is connected to ground, so the netlist calls it 0")
                } else {
                    format!(
                        "{by_itself}'{kept}' and '{other}' name one net; the netlist calls it '{kept}'"
                    )
                },
                anchor,
                vec![ConnectivityAnchor::Net(kept)],
            );
        }
    }

    /// Report the interface pin drawn at `pin` in the drawing's list, which
    /// stands on the net of the pin at `kept`, or on ground. A vector pin is
    /// reported once, however many of its bits are tied.
    fn report_tied_pin(&mut self, pin: usize, kept: Option<usize>) {
        let schematic = self.schematic;
        let named = |index: usize| {
            let component = &schematic.components[index];
            let name = component
                .port_spec()
                .map_or_else(|| component.name.clone(), |spec| spec.name);
            (component.id, name)
        };
        let (id, name) = named(pin);
        let (message, related) = match kept.map(named) {
            Some((id, kept)) => (
                format!(
                    "Pins '{kept}' and '{name}' are wired together. One net of a cell can be only \
                     one of its pins, so a placed copy could not connect '{name}'"
                ),
                vec![ConnectivityAnchor::Component { id, name: kept }],
            ),
            None => (
                format!(
                    "Pin '{name}' is wired to ground inside the cell, so a placed copy could not \
                     connect it"
                ),
                Vec::new(),
            ),
        };
        let kind = ConnectivityDiagnosticKind::TiedInterfacePin;
        if self
            .diagnostics
            .iter()
            .any(|known| known.kind == kind && known.message == message)
        {
            return;
        }
        self.report_about(
            kind,
            false,
            message,
            ConnectivityAnchor::Component { id, name },
            related,
        );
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
            .chain(schematic.components.iter().zip(&self.terminals).flat_map(
                |(component, terminals)| {
                    let joined = |(pin, _): &&(String, Point)| component.pin_net(pin).is_some();
                    terminals.iter().filter(joined).map(|(_, point)| *point)
                },
            ))
            .collect();

        // A vector terminal joins the vector net of the bus beneath it, which
        // no scalar net records: that bus meets it as a wire meets a scalar
        // terminal.
        let on_buses = &self.vector_nets.terminal_net;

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
                    || on_buses.contains_key(&(component_id, point)),
            })
            .collect()
    }

    fn finish(mut self) -> ExtractedConnectivity {
        let schematic = self.schematic;
        let ground_net = self.names.net_of("0");
        let NetAssignments {
            net_of_name,
            renamed_globals,
            numbered,
        } = self.name_nets();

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
                net_name: names[&terminal.net].clone(),
                attached: terminal.attached,
            })
            .collect();

        ExtractedConnectivity {
            nets: self.nets,
            point_to_net: self.point_to_net.into_iter().collect(),
            terminals,
            vector_nets: self.vector_nets,
            diagnostics: self.diagnostics,
            ground_net,
            tapped_nets,
            display_names,
            net_of_name,
            renamed_globals,
            numbered,
        }
    }
}
