//! Selection movement, guarded translation and bounded wire shove.

use super::{
    attachment::{self, Anchor, Attachable, Attached, Conductor, MovingGeometry, Scene},
    bus::{Bus, BusTap, BusTargetKind},
    component::Component,
    document::SchematicDocument,
    documentation_shape::clamped_documentation_shape_translation,
    identity::SchematicIdentity,
    kept_nets::NetChange,
    moved_pins::MovedPins,
    net_label::{Junction, NetLabel},
    probe::SchematicProbe,
    wire::{Wire, WireConnection, WireSegment},
    wire_edit,
    wire_router::{Body, CarriedWire, LaidWire, Thing, lay_wires},
};
use rspice_design_model::Point;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

/// Connectivity policy applied while translating a schematic selection.
///
/// The mode is an explicit command input rather than persistent document
/// state: the same schematic can be edited under any mode without changing
/// its serialized meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveSelectionMode {
    /// Move attached conductor endpoints with the selected objects. This is
    /// the historical RSpice rubber-band behavior.
    #[default]
    Connected,
    /// Translate only selected objects. Attached unselected conductors remain
    /// fixed, intentionally breaking those electrical connections.
    BreakConnections,
    /// Preserve connections by finding a deterministic, overlap-free
    /// orthogonal route for every affected unselected wire.
    Shove,
}

impl MoveSelectionMode {
    pub const ALL: [Self; 3] = [Self::Connected, Self::BreakConnections, Self::Shove];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Connected => "Connected move",
            Self::BreakConnections => "Break connections",
            Self::Shove => "Move with shove",
        }
    }
}

/// A guarded move was rejected before any document mutation occurred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveSelectionError {
    CoordinateOverflow,
    InvalidTapAttachment {
        tap_id: u64,
    },
    NonOrthogonalWire {
        wire_id: u64,
    },
    UnsupportedInteriorConnection {
        wire_id: u64,
    },
    AttachedTapCannotBePreserved {
        tap_id: u64,
    },
    NoLegalShoveRoute {
        wire_id: u64,
    },
    GeometryOverlap {
        object_id: u64,
    },
    /// The move would change what is connected to what.
    NetsChanged(NetChange),
}

impl std::fmt::Display for MoveSelectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CoordinateOverflow => {
                formatter.write_str("The requested move exceeds the schematic coordinate range.")
            }
            Self::InvalidTapAttachment { tap_id } => write!(
                formatter,
                "Bus tap {tap_id} would no longer lie on its declared source bus."
            ),
            Self::NonOrthogonalWire { wire_id } => write!(
                formatter,
                "Wire {wire_id} is not orthogonal and cannot participate in a connectivity-preserving move."
            ),
            Self::UnsupportedInteriorConnection { wire_id } => write!(
                formatter,
                "Wire {wire_id} has a pin or a wire joined along its length; shove cannot reroute it without breaking that join."
            ),
            Self::AttachedTapCannotBePreserved { tap_id } => write!(
                formatter,
                "Bus tap {tap_id} cannot remain attached to the shoved conductor."
            ),
            Self::NoLegalShoveRoute { wire_id } => write!(
                formatter,
                "No bounded overlap-free orthogonal route is available for wire {wire_id}."
            ),
            Self::GeometryOverlap { object_id } => write!(
                formatter,
                "Moving object {object_id} would overlap existing routed geometry."
            ),
            Self::NetsChanged(change) => change.fmt(formatter),
        }
    }
}

impl std::error::Error for MoveSelectionError {}

/// Borrowed complete-object IDs for one movement request.
/// Editor selection handles, gestures and caches remain with the caller.
#[derive(Debug, Clone, Copy)]
pub struct MovementSelection<'a> {
    pub components: &'a HashSet<u64>,
    pub wires: &'a HashSet<u64>,
    pub buses: &'a HashSet<u64>,
    pub bus_taps: &'a HashSet<u64>,
    pub net_labels: &'a HashSet<u64>,
    pub design_notes: &'a HashSet<u64>,
    pub documentation_shapes: &'a HashSet<u64>,
    pub probes: &'a HashSet<u64>,
}

/// Notifications resulting from a document movement operation.
#[derive(Debug, Clone, Copy, Default)]
pub struct MovementImpact {
    pub changed: bool,
    pub topology_changed: bool,
}

struct MovementState<'document, 'selection> {
    document: &'document mut SchematicDocument,
    selection: MovementSelection<'selection>,
    impact: MovementImpact,
}

pub(super) const MAX_SHOVE_LANES: i32 = 8;

pub fn has_live_movable_selection(
    document: &SchematicDocument,
    selection: MovementSelection<'_>,
) -> bool {
    document
        .components
        .iter()
        .any(|item| selection.components.contains(&item.id))
        || document
            .wires
            .iter()
            .any(|item| selection.wires.contains(&item.id))
        || document
            .buses
            .iter()
            .any(|item| selection.buses.contains(&item.id))
        || document
            .bus_taps
            .iter()
            .any(|item| selection.bus_taps.contains(&item.id))
        || document
            .net_labels
            .iter()
            .any(|item| selection.net_labels.contains(&item.id))
        || document
            .design_notes
            .iter()
            .any(|item| selection.design_notes.contains(&item.id))
        || document
            .documentation_shapes
            .iter()
            .any(|item| selection.documentation_shapes.contains(&item.id))
        || document
            .probes
            .iter()
            .any(|item| selection.probes.contains(&item.id))
}

fn has_live_electrical_selection(
    document: &SchematicDocument,
    selection: MovementSelection<'_>,
) -> bool {
    document
        .components
        .iter()
        .any(|item| selection.components.contains(&item.id))
        || document
            .wires
            .iter()
            .any(|item| selection.wires.contains(&item.id))
        || document
            .buses
            .iter()
            .any(|item| selection.buses.contains(&item.id))
        || document
            .bus_taps
            .iter()
            .any(|item| selection.bus_taps.contains(&item.id))
        || document
            .net_labels
            .iter()
            .any(|item| selection.net_labels.contains(&item.id))
}

/// Count selected complete objects that are still present in the document.
pub fn live_movable_selection_count(
    document: &SchematicDocument,
    selection: MovementSelection<'_>,
) -> usize {
    document
        .components
        .iter()
        .filter(|item| selection.components.contains(&item.id))
        .count()
        + document
            .wires
            .iter()
            .filter(|item| selection.wires.contains(&item.id))
            .count()
        + document
            .buses
            .iter()
            .filter(|item| selection.buses.contains(&item.id))
            .count()
        + document
            .bus_taps
            .iter()
            .filter(|item| selection.bus_taps.contains(&item.id))
            .count()
        + document
            .net_labels
            .iter()
            .filter(|item| selection.net_labels.contains(&item.id))
            .count()
        + document
            .design_notes
            .iter()
            .filter(|item| selection.design_notes.contains(&item.id))
            .count()
        + document
            .documentation_shapes
            .iter()
            .filter(|item| selection.documentation_shapes.contains(&item.id))
            .count()
        + document
            .probes
            .iter()
            .filter(|item| selection.probes.contains(&item.id))
            .count()
}

/// Move each part in `moves` by its own step, as Align and Distribute lay
/// parts out, and keep everything on their pins with them.
///
/// The wires on the moved pins are laid again as a drag lays them: square
/// where they were square, a wire between two parts that moved alike
/// travelling whole. The labels, probes, taps and dots on the moved pins
/// and wires follow them. What `selection` holds is left to the caller,
/// which moves its own objects by their own steps.
pub fn move_components_with_wires_resolved(
    document: &mut SchematicDocument,
    selection: MovementSelection<'_>,
    moves: &[(u64, Point)],
    mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> MovementImpact {
    let steps = moves
        .iter()
        .filter(|(_, delta)| *delta != Point::origin())
        .copied()
        .collect::<std::collections::HashMap<_, _>>();
    if !document
        .components
        .iter()
        .any(|component| steps.contains_key(&component.id))
    {
        return MovementImpact::default();
    }
    let before = DragBaselineRecords::of(document);
    for component in &mut document.components {
        if let Some(delta) = steps.get(&component.id) {
            component.pos = offset_point(component.pos, *delta);
        }
    }
    let moved = steps.keys().copied().collect::<HashSet<u64>>();
    let empty = HashSet::new();
    let laid = MovementSelection {
        components: &moved,
        wires: &empty,
        buses: &empty,
        ..selection
    };
    follow_moved_parts(
        document,
        before.baseline(),
        laid,
        DragRubberBand::Orthogonal,
        Point::origin(),
        &mut terminal_points_for,
    );
    MovementImpact {
        changed: true,
        topology_changed: true,
    }
}

/// Move all points of a wire by a delta
pub fn move_wire(document: &mut SchematicDocument, wire_id: u64, delta: Point) -> MovementImpact {
    if delta == Point::origin() || document.wires.iter().all(|wire| wire.id != wire_id) {
        return MovementImpact::default();
    }
    let attached_taps: std::collections::HashSet<u64> = document
        .wires
        .iter()
        .find(|wire| wire.id == wire_id)
        .map(|wire| {
            document
                .bus_taps
                .iter()
                .filter(|tap| {
                    tap.target_kind() == BusTargetKind::Wire
                        && wire.contains_point(tap.connection_point)
                })
                .map(|tap| tap.id)
                .collect()
        })
        .unwrap_or_default();
    let old_endpoints: Vec<Point> = document
        .wires
        .iter()
        .find(|w| w.id == wire_id)
        .map(|w| {
            let mut eps = Vec::new();
            if let Some(first) = w.points.first() {
                eps.push(*first);
            }
            if let Some(last) = w.points.last() {
                eps.push(*last);
            }
            eps
        })
        .unwrap_or_default();

    if let Some(wire) = document.wires.iter_mut().find(|w| w.id == wire_id) {
        for point in &mut wire.points {
            *point = offset_point(*point, delta);
        }
    }

    for old_pt in old_endpoints {
        if let Some(junction) = document.junctions.iter_mut().find(|j| j.pos == old_pt) {
            junction.pos = offset_point(junction.pos, delta);
        }
    }

    for tap in &mut document.bus_taps {
        if attached_taps.contains(&tap.id) {
            tap.connection_point = offset_point(tap.connection_point, delta);
        }
    }

    MovementImpact {
        changed: true,
        topology_changed: true,
    }
}

/// Move all wire points at a junction to a new position
pub fn move_junction(
    document: &mut SchematicDocument,
    old_pos: Point,
    new_pos: Point,
) -> MovementImpact {
    if old_pos == new_pos {
        return MovementImpact::default();
    }
    for wire in &mut document.wires {
        for point in &mut wire.points {
            if *point == old_pos {
                *point = new_pos;
            }
        }
    }

    if let Some(junction) = document.junctions.iter_mut().find(|j| j.pos == old_pos) {
        junction.pos = new_pos;
    }

    for tap in &mut document.bus_taps {
        if tap.target_kind() == BusTargetKind::Wire && tap.connection_point == old_pos {
            tap.connection_point = new_pos;
        }
    }

    MovementImpact {
        changed: true,
        topology_changed: true,
    }
}

/// How a mouse drag lays the unselected wires it stretches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragRubberBand {
    /// Keep each stretched wire square with the route the Connected move
    /// builds. A wire drawn at an angle, or one whose square route would
    /// leave a bus tap off it, stretches straight instead.
    #[default]
    Orthogonal,
    /// Stretch straight from the moved pin, as 45° and free routing draw.
    Direct,
}

/// The document as a drag found it, for laying each frame from scratch.
#[derive(Debug, Clone, Copy)]
pub struct DragBaseline<'a> {
    pub components: &'a [Component],
    pub wires: &'a [Wire],
    pub connections: &'a [WireConnection],
    pub buses: &'a [Bus],
    pub bus_taps: &'a [BusTap],
    pub junctions: &'a [Junction],
    pub net_labels: &'a [NetLabel],
    pub probes: &'a [SchematicProbe],
}

/// The records of a [`DragBaseline`], taken from a document before it moves.
#[derive(Debug, Clone)]
pub(super) struct DragBaselineRecords {
    components: Vec<Component>,
    wires: Vec<Wire>,
    connections: Vec<WireConnection>,
    buses: Vec<Bus>,
    bus_taps: Vec<BusTap>,
    junctions: Vec<Junction>,
    net_labels: Vec<NetLabel>,
    probes: Vec<SchematicProbe>,
}

impl DragBaselineRecords {
    pub(super) fn of(document: &SchematicDocument) -> Self {
        Self {
            components: document.components.clone(),
            wires: document.wires.clone(),
            connections: document.connections.clone(),
            buses: document.buses.clone(),
            bus_taps: document.bus_taps.clone(),
            junctions: document.junctions.clone(),
            net_labels: document.net_labels.clone(),
            probes: document.probes.clone(),
        }
    }

    pub(super) fn baseline(&self) -> DragBaseline<'_> {
        DragBaseline {
            components: &self.components,
            wires: &self.wires,
            connections: &self.connections,
            buses: &self.buses,
            bus_taps: &self.bus_taps,
            junctions: &self.junctions,
            net_labels: &self.net_labels,
            probes: &self.probes,
        }
    }
}

/// One frame of a mouse drag.
///
/// The selection moves by this frame's `delta`. Every unselected wire is
/// then laid again from `baseline`, the document as the gesture found it,
/// for the whole distance travelled, and whatever sat on the moved pins and
/// wires there is put where they went: squaring each small step onto the
/// one before would leave a jog per frame, and a wire end or a label the
/// part merely passed over would be picked up and carried. With no
/// baseline, the document before this frame is the baseline.
pub fn drag_selection_with_rubber_band_resolved(
    document: &mut SchematicDocument,
    baseline: Option<DragBaseline<'_>>,
    selection: MovementSelection<'_>,
    delta: Point,
    rubber_band: DragRubberBand,
    mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> MovementImpact {
    let captured;
    let baseline = match baseline {
        Some(baseline) => baseline,
        None => {
            captured = DragBaselineRecords::of(document);
            captured.baseline()
        }
    };
    let mut state = MovementState {
        document,
        selection,
        impact: MovementImpact::default(),
    };
    state.move_selection_with_rubber_band_resolved(delta, &mut terminal_points_for);
    if state.impact.changed {
        let travelled = selection_travel(state.document, baseline, selection);
        follow_moved_parts(
            state.document,
            baseline,
            selection,
            rubber_band,
            travelled,
            &mut terminal_points_for,
        );
        keep_dragged_ends_on_runs(state.document, baseline, selection, travelled);
    }
    state.impact
}

/// [`keep_end_on_run`] for a drag: each selected wire whose end teed into a
/// run when the drag began is laid again from `baseline` for the whole
/// distance travelled, with its pin connections numbered as there, and then
/// kept on the run, so no frame leaves the last frame's run-on behind.
fn keep_dragged_ends_on_runs(
    document: &mut SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
    travelled: Point,
) {
    if selection.wires.is_empty() {
        return;
    }
    let live = document
        .wires
        .iter()
        .map(|wire| wire.id)
        .collect::<HashSet<_>>();
    let tees = run_tees(
        baseline.wires.iter().filter(|wire| live.contains(&wire.id)),
        |id| selection.wires.contains(&id),
    );
    if tees.is_empty() {
        return;
    }
    let teed = tees.iter().map(|tee| tee.wire).collect::<HashSet<_>>();
    for wire in document
        .wires
        .iter_mut()
        .filter(|wire| teed.contains(&wire.id))
    {
        if let Some(before) = baseline.wires.iter().find(|before| before.id == wire.id) {
            wire.points = before
                .points
                .iter()
                .map(|point| offset_point(*point, travelled))
                .collect();
        }
    }
    let mut numbered = std::collections::HashMap::<_, VecDeque<usize>>::new();
    for before in baseline
        .connections
        .iter()
        .filter(|connection| teed.contains(&connection.wire_id))
    {
        numbered
            .entry((
                before.wire_id,
                before.component_id,
                before.terminal_name.as_str(),
            ))
            .or_default()
            .push_back(before.point_index);
    }
    for connection in &mut document.connections {
        if let Some(before) = numbered
            .get_mut(&(
                connection.wire_id,
                connection.component_id,
                connection.terminal_name.as_str(),
            ))
            .and_then(VecDeque::pop_front)
        {
            connection.point_index = before;
        }
    }
    for tee in &tees {
        keep_end_on_run(document, tee);
    }
}

/// How far the selection has come since `baseline`, read off the first
/// selected part, wire or bus found in both.
fn selection_travel(
    document: &SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
) -> Point {
    let difference = |before: Point, after: Point| {
        Point::new(
            after.x.saturating_sub(before.x),
            after.y.saturating_sub(before.y),
        )
    };
    let part = baseline
        .components
        .iter()
        .filter(|component| selection.components.contains(&component.id))
        .find_map(|before| {
            document
                .components
                .iter()
                .find(|after| after.id == before.id)
                .map(|after| difference(before.pos, after.pos))
        });
    let first_point =
        |before: &[Point], after: &[Point]| Some(difference(*before.first()?, *after.first()?));
    let wire = || {
        baseline
            .wires
            .iter()
            .filter(|wire| selection.wires.contains(&wire.id))
            .find_map(|before| {
                let after = document.wires.iter().find(|after| after.id == before.id)?;
                first_point(&before.points, &after.points)
            })
    };
    let bus = || {
        baseline
            .buses
            .iter()
            .filter(|bus| selection.buses.contains(&bus.id))
            .find_map(|before| {
                let after = document.buses.iter().find(|after| after.id == before.id)?;
                first_point(&before.points, &after.points)
            })
    };
    part.or_else(wire)
        .or_else(bus)
        .unwrap_or_else(Point::origin)
}

/// Lay every unselected wire for the distance the selected parts have
/// travelled since `baseline`, and put what sat on the moved pins and wires
/// where they went.
///
/// A wire with both ends on pins that moved alike travels whole, one with
/// some vertices on moved pins stretches, and every other wire stays
/// exactly as it was drawn. A label, probe, tap end or dot on a moved pin
/// goes where the pin went; one on a wire or bus that travels whole goes
/// with it, the selected ones by `selected_travel`. Each part may have moved
/// its own way, as Align moves them. Only what `document` still holds is
/// laid: the baseline may hold another sheet's records, which stay out of
/// reach.
fn follow_moved_parts(
    document: &mut SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
    rubber_band: DragRubberBand,
    selected_travel: Point,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
) {
    let moved_components = document
        .components
        .iter()
        .filter(|component| selection.components.contains(&component.id))
        .map(|component| (component.id, component))
        .collect::<std::collections::HashMap<_, _>>();
    // Where each selected pin was when the drag began, and where it is now.
    let mut moved_pins = MovedPins::default();
    for before in baseline
        .components
        .iter()
        .filter(|component| selection.components.contains(&component.id))
    {
        let Some(after) = moved_components.get(&before.id) else {
            continue;
        };
        moved_pins.insert_same_pins(
            before.id,
            terminal_points_for(before),
            terminal_points_for(after),
        );
    }
    follow_moved_pins(
        document,
        baseline,
        selection,
        &moved_pins,
        rubber_band,
        selected_travel,
        terminal_points_for,
    );
}

/// [`follow_moved_parts`] for pins that moved as `moved_pins` says, whether
/// their parts moved or were redrawn where they stand. What was on a pin the
/// redraw took away stays where it was, a grid step aside where another of
/// the pins now stands there.
pub(super) fn follow_moved_pins(
    document: &mut SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
    moved_pins: &MovedPins,
    rubber_band: DragRubberBand,
    selected_travel: Point,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
) {
    let mut carried = std::collections::HashMap::new();
    for (_, pin) in moved_pins.iter() {
        if let (Some(from), Some(to)) = (pin.before, pin.after) {
            carried.entry(from).or_insert(to);
        }
    }
    let taken = moved_pins
        .iter()
        .filter_map(|(_, pin)| pin.after)
        .collect::<HashSet<_>>();
    for (_, pin) in moved_pins.iter() {
        if let (Some(from), None) = (pin.before, pin.after)
            && taken.contains(&from)
            && !carried.contains_key(&from)
        {
            carried.insert(from, beside_a_taken_place(document, baseline, from, &taken));
        }
    }
    // A pin that stays keeps what sits on it. The parts left out of the
    // selection have not moved, so their pins are read where they are.
    let fixed_points = if selection.wires.is_empty() && selection.buses.is_empty() {
        HashSet::new()
    } else {
        document
            .components
            .iter()
            .filter(|component| !selection.components.contains(&component.id))
            .flat_map(&mut *terminal_points_for)
            .collect()
    };
    // A wire left out that hangs on a selected wire follows that wire, as
    // one on a selected pin follows the pin.
    if !selection.wires.is_empty() {
        let live = document
            .wires
            .iter()
            .map(|wire| wire.id)
            .collect::<HashSet<_>>();
        let wires = baseline
            .wires
            .iter()
            .filter(|wire| live.contains(&wire.id))
            .collect::<Vec<_>>();
        let hung = attachment::hung_on_moving_wires(
            &wires,
            |id| selection.wires.contains(&id),
            &fixed_points,
        );
        for point in hung {
            carried
                .entry(point)
                .or_insert_with(|| offset_point(point, selected_travel));
        }
    }
    let attached = carry_from_baseline(
        document,
        baseline,
        selection,
        &carried,
        selected_travel,
        &fixed_points,
    );
    let mut point_maps = std::collections::HashMap::new();
    let laid = lay_stretched_wires(
        document,
        baseline,
        selection,
        moved_pins,
        &carried,
        rubber_band,
        terminal_points_for,
    );
    let baseline_wires = baseline
        .wires
        .iter()
        .map(|wire| (wire.id, wire))
        .collect::<std::collections::HashMap<_, _>>();
    let mut laid = laid.into_iter().peekable();
    for wire in &mut document.wires {
        if selection.wires.contains(&wire.id) {
            continue;
        }
        let Some(before) = baseline_wires.get(&wire.id) else {
            continue;
        };
        if let Some((_, way)) = laid.next_if(|(id, _)| *id == wire.id) {
            wire.points = way.points;
            point_maps.insert(wire.id, Some(way.indices));
        } else {
            if wire.points != before.points {
                wire.points.clone_from(&before.points);
            }
            point_maps.insert(wire.id, None);
        }
    }
    // The pin connections index the wires' vertices; re-read them from the
    // baseline through each wire's new vertex numbering. Each is paired with
    // the baseline's record of the same wire, part and pin, in order: the
    // baseline holds every sheet, and a caller with another sheet's records
    // out of reach still pairs the rest.
    let mut baseline_indices = std::collections::HashMap::<_, VecDeque<usize>>::new();
    for before in baseline.connections {
        baseline_indices
            .entry((
                before.wire_id,
                before.component_id,
                before.terminal_name.as_str(),
            ))
            .or_default()
            .push_back(before.point_index);
    }
    for connection in &mut document.connections {
        let Some(before) = baseline_indices
            .get_mut(&(
                connection.wire_id,
                connection.component_id,
                connection.terminal_name.as_str(),
            ))
            .and_then(VecDeque::pop_front)
        else {
            continue;
        };
        if let Some(point_map) = point_maps.get(&connection.wire_id) {
            connection.point_index = point_map
                .as_ref()
                .and_then(|map| map.get(before).copied())
                .unwrap_or(before);
        }
    }
    let relaid = baseline
        .wires
        .iter()
        .filter(|wire| matches!(point_maps.get(&wire.id), Some(Some(_))))
        .map(|wire| (wire.id, wire.points.as_slice()))
        .collect::<Vec<_>>();
    attachment::settle_on_relaid_wires(document, &relaid, |item| {
        movement_selects(selection, item)
            || match item {
                Attachable::NetLabel(id) => attached.net_labels.contains_key(&id),
                Attachable::Probe(id) => attached.probes.contains_key(&id),
                Attachable::BusTap(_) | Attachable::Junction(_) => true,
            }
    });
}

/// A grid step from `from`, along the wire that ended there where one did,
/// at a place where nothing stands.
fn beside_a_taken_place(
    document: &SchematicDocument,
    baseline: DragBaseline<'_>,
    from: Point,
    taken: &HashSet<Point>,
) -> Point {
    let grid = document.grid_size.max(1);
    let along = baseline
        .wires
        .iter()
        .filter_map(|wire| match wire.points.as_slice() {
            [first, next, ..] if *first == from => Some(*next),
            [.., next, last] if *last == from => Some(*next),
            _ => None,
        })
        .map(|next| {
            Point::new(
                (next.x - from.x).signum() * grid,
                (next.y - from.y).signum() * grid,
            )
        });
    let around = [(-grid, 0), (grid, 0), (0, -grid), (0, grid)];
    along
        .chain(around.map(|(x, y)| Point::new(x, y)))
        .map(|step| offset_point(from, step))
        .find(|place| {
            !taken.contains(place) && !document.net_labels.iter().any(|label| label.pos == *place)
        })
        .unwrap_or(from)
}

/// Put every unselected label, probe, tap and dot back where `baseline`
/// had it, then carry the ones that sat on a moved pin or a wire or bus
/// travelling whole to where that went, and say which those were.
/// `carried` maps each moved pin's baseline point to its point now.
fn carry_from_baseline(
    document: &mut SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
    carried: &std::collections::HashMap<Point, Point>,
    selected_travel: Point,
    fixed_points: &HashSet<Point>,
) -> Attached {
    let live = |ids: &mut dyn Iterator<Item = u64>| ids.collect::<HashSet<u64>>();
    let live_wires = live(&mut document.wires.iter().map(|item| item.id));
    let live_buses = live(&mut document.buses.iter().map(|item| item.id));
    let live_taps = live(&mut document.bus_taps.iter().map(|item| item.id));
    let live_junctions = live(&mut document.junctions.iter().map(|item| item.id));
    let live_labels = live(&mut document.net_labels.iter().map(|item| item.id));
    let live_probes = live(&mut document.probes.iter().map(|item| item.id));
    let scene = Scene {
        wires: baseline
            .wires
            .iter()
            .filter(|item| live_wires.contains(&item.id))
            .collect(),
        buses: baseline
            .buses
            .iter()
            .filter(|item| live_buses.contains(&item.id))
            .collect(),
        net_labels: baseline
            .net_labels
            .iter()
            .filter(|item| live_labels.contains(&item.id))
            .collect(),
        probes: baseline
            .probes
            .iter()
            .filter(|item| live_probes.contains(&item.id))
            .collect(),
        junctions: baseline
            .junctions
            .iter()
            .filter(|item| live_junctions.contains(&item.id))
            .collect(),
        bus_taps: baseline
            .bus_taps
            .iter()
            .filter(|item| live_taps.contains(&item.id))
            .collect(),
    };
    // A wire with both ends on pins that moved the same way travels whole.
    let travel_of = |from: Point| {
        carried
            .get(&from)
            .map(|to| Point::new(to.x.saturating_sub(from.x), to.y.saturating_sub(from.y)))
    };
    let mut wire_travel = std::collections::HashMap::new();
    for wire in &scene.wires {
        if selection.wires.contains(&wire.id) {
            wire_travel.insert(wire.id, selected_travel);
            continue;
        }
        let (Some(first), Some(last)) = (wire.points.first(), wire.points.last()) else {
            continue;
        };
        if let (Some(travel), Some(other)) = (travel_of(*first), travel_of(*last))
            && travel == other
        {
            wire_travel.insert(wire.id, travel);
        }
    }
    let points = carried.keys().copied().collect::<HashSet<_>>();
    let conductors = wire_travel
        .keys()
        .map(|id| Conductor::Wire(*id))
        .chain(selection.buses.iter().map(|id| Conductor::Bus(*id)))
        .collect::<HashSet<_>>();
    // A pin that stays keeps what sits on it. That decides anything only at
    // the end of a selected wire or bus resting on such a pin; where a moved
    // pin left one it touched, the label goes with the moved pin and the
    // wire bridging the two keeps them one net.
    let attached = attachment::attached(
        &scene,
        MovingGeometry {
            points: &points,
            conductors: &conductors,
            runs: &[],
            carries_vertices: true,
            fixed_points,
        },
        |item| movement_selects(selection, item),
    );
    restore_unselected_attachables(document, &scene, selection);
    attached.carry(document, |anchor, point| match anchor {
        Anchor::Point(from) => carried.get(&from).copied().unwrap_or(point),
        Anchor::Conductor(Conductor::Wire(id)) => offset_point(
            point,
            wire_travel.get(&id).copied().unwrap_or(selected_travel),
        ),
        Anchor::Conductor(Conductor::Bus(_)) => offset_point(point, selected_travel),
    });
    attached
}

/// Put every label, probe, dot and tap the selection does not hold back
/// where `scene` has it.
fn restore_unselected_attachables(
    document: &mut SchematicDocument,
    scene: &Scene<'_>,
    selection: MovementSelection<'_>,
) {
    let labels = scene
        .net_labels
        .iter()
        .map(|item| (item.id, item.pos))
        .collect::<std::collections::HashMap<_, _>>();
    for label in document
        .net_labels
        .iter_mut()
        .filter(|label| !selection.net_labels.contains(&label.id))
    {
        if let Some(pos) = labels.get(&label.id) {
            label.pos = *pos;
        }
    }
    let probes = scene
        .probes
        .iter()
        .map(|item| (item.id, item.position))
        .collect::<std::collections::HashMap<_, _>>();
    for probe in document
        .probes
        .iter_mut()
        .filter(|probe| !selection.probes.contains(&probe.id))
    {
        if let Some(position) = probes.get(&probe.id) {
            probe.position = *position;
        }
    }
    let junctions = scene
        .junctions
        .iter()
        .map(|item| (item.id, item.pos))
        .collect::<std::collections::HashMap<_, _>>();
    for junction in &mut document.junctions {
        if let Some(pos) = junctions.get(&junction.id) {
            junction.pos = *pos;
        }
    }
    let taps = scene
        .bus_taps
        .iter()
        .map(|item| (item.id, (item.bus_point, item.connection_point)))
        .collect::<std::collections::HashMap<_, _>>();
    for tap in document
        .bus_taps
        .iter_mut()
        .filter(|tap| !selection.bus_taps.contains(&tap.id))
    {
        if let Some((bus_point, connection_point)) = taps.get(&tap.id) {
            tap.bus_point = *bus_point;
            tap.connection_point = *connection_point;
        }
    }
}

/// Whether `selection` itself moves `item`.
fn movement_selects(selection: MovementSelection<'_>, item: Attachable) -> bool {
    match item {
        Attachable::NetLabel(id) => selection.net_labels.contains(&id),
        Attachable::Probe(id) => selection.probes.contains(&id),
        Attachable::BusTap(id) => selection.bus_taps.contains(&id),
        Attachable::Junction(_) => false,
    }
}

/// Lay every wire left out of the selection with a vertex in `carried`, the
/// moved points and where each went, together: see [`wire_router`]. Returns
/// each with its id, in the document's order.
///
/// [`wire_router`]: super::wire_router
pub(super) fn lay_stretched_wires(
    document: &SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: MovementSelection<'_>,
    moved_pins: &MovedPins,
    carried: &std::collections::HashMap<Point, Point>,
    rubber_band: DragRubberBand,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
) -> Vec<(u64, LaidWire)> {
    if carried.is_empty() {
        return Vec::new();
    }
    let wires_before = baseline
        .wires
        .iter()
        .map(|wire| (wire.id, wire))
        .collect::<std::collections::HashMap<_, _>>();
    // The box the moved points were in, which most wires stay out of.
    let within = |at: fn(&Point) -> i32| {
        let places = carried.keys().map(at);
        places.clone().min().unwrap_or(i32::MAX)..=places.max().unwrap_or(i32::MIN)
    };
    let (across, down) = (within(|point| point.x), within(|point| point.y));
    let mut stretched = Vec::<CarriedWire<'_>>::new();
    let mut things = Vec::new();
    for wire in &document.wires {
        let Some(drawn) = wires_before.get(&wire.id) else {
            continue;
        };
        let before = drawn.points.as_slice();
        if selection.wires.contains(&wire.id) {
            things.push(Thing::Wire {
                before,
                after: &wire.points,
            });
            continue;
        }
        let near = before
            .iter()
            .any(|point| across.contains(&point.x) && down.contains(&point.y));
        let moved = near.then(|| carried_vertices(before, carried)).flatten();
        let Some(moved) = moved else {
            things.push(Thing::Wire {
                before,
                after: before,
            });
            continue;
        };
        stretched.push(CarriedWire {
            id: wire.id,
            drawn: before,
            moved,
            named: Vec::new(),
            square: rubber_band == DragRubberBand::Orthogonal && drawn.is_orthogonal(),
        });
    }
    if stretched.is_empty() {
        return Vec::new();
    }
    let mut named = stretched
        .iter_mut()
        .map(|wire| (wire.id, &mut wire.named))
        .collect::<std::collections::HashMap<_, _>>();
    for connection in baseline.connections {
        if let Some(named) = named.get_mut(&connection.wire_id) {
            named.push(connection.point_index);
        }
    }
    let bodies = pins_and_bodies(document, moved_pins, terminal_points_for, &mut things);
    things.extend(marks_and_taps(baseline, document));
    let laid = lay_wires(document, &things, &bodies, &stretched);
    stretched
        .into_iter()
        .map(|wire| wire.id)
        .zip(laid)
        .collect()
}

/// Add every pin of `document` to `things`, and return its parts' bodies.
fn pins_and_bodies(
    document: &SchematicDocument,
    moved_pins: &MovedPins,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
    things: &mut Vec<Thing<'_>>,
) -> Vec<Body> {
    let mut bodies = Vec::with_capacity(document.components.len());
    for component in &document.components {
        let moved = moved_pins.of_part(component.id);
        let pins = match moved {
            Some(moved) => moved
                .iter()
                .filter_map(|pin| {
                    let after = pin.after?;
                    things.push(Thing::Pin {
                        before: pin.before,
                        after,
                    });
                    Some(after)
                })
                .collect(),
            None => {
                let pins = terminal_points_for(component);
                things.extend(pins.iter().map(|&pin| Thing::Pin {
                    before: Some(pin),
                    after: pin,
                }));
                pins
            }
        };
        bodies.push(Body {
            bounds: component.bounding_box(),
            pins,
            moved: moved.is_some(),
        });
    }
    bodies
}

/// `drawn` with each vertex in `carried` where it went, or `None` when none
/// is. A wire both of whose ends moved alike travels with them whole.
fn carried_vertices(
    drawn: &[Point],
    carried: &std::collections::HashMap<Point, Point>,
) -> Option<Vec<Point>> {
    if !drawn.iter().any(|point| carried.contains_key(point)) {
        return None;
    }
    let step = |point: &Point| {
        let to = carried.get(point)?;
        Some(Point::new(
            to.x.saturating_sub(point.x),
            to.y.saturating_sub(point.y),
        ))
    };
    if let Some(travelled) = drawn.first().and_then(step)
        && drawn.last().and_then(step) == Some(travelled)
    {
        return Some(
            drawn
                .iter()
                .map(|point| offset_point(*point, travelled))
                .collect(),
        );
    }
    Some(
        drawn
            .iter()
            .map(|point| carried.get(point).copied().unwrap_or(*point))
            .collect(),
    )
}

/// The buses, dots, labels and tap ends `document` holds, where `baseline`
/// had each and where it is.
fn marks_and_taps<'a>(
    baseline: DragBaseline<'a>,
    document: &'a SchematicDocument,
) -> Vec<Thing<'a>> {
    use std::collections::HashMap;
    let mut things = Vec::new();
    let buses = baseline
        .buses
        .iter()
        .map(|bus| (bus.id, bus.points.as_slice()))
        .collect::<HashMap<_, _>>();
    things.extend(document.buses.iter().filter_map(|bus| {
        Some(Thing::Bus {
            before: buses.get(&bus.id)?,
            after: &bus.points,
        })
    }));
    let taps = baseline
        .bus_taps
        .iter()
        .map(|tap| (tap.id, tap.connection_point))
        .collect::<HashMap<_, _>>();
    things.extend(
        document
            .bus_taps
            .iter()
            .filter(|tap| tap.target_kind() == BusTargetKind::Wire)
            .filter_map(|tap| {
                Some(Thing::Anchor {
                    before: *taps.get(&tap.id)?,
                    after: tap.connection_point,
                })
            }),
    );
    let labels = baseline
        .net_labels
        .iter()
        .map(|label| (label.id, label.pos))
        .collect::<HashMap<_, _>>();
    let dots = baseline
        .junctions
        .iter()
        .map(|junction| (junction.id, junction.pos))
        .collect::<HashMap<_, _>>();
    let labels_now = document
        .net_labels
        .iter()
        .map(|label| (label.pos, labels.get(&label.id)));
    let dots_now = document
        .junctions
        .iter()
        .map(|dot| (dot.pos, dots.get(&dot.id)));
    things.extend(labels_now.chain(dots_now).filter_map(|(after, before)| {
        Some(Thing::Mark {
            before: *before?,
            after,
        })
    }));
    things
}

/// Keep the pin-to-pin contacts a move broke, with a wire each.
///
/// Two pins on one point are one node with no wire between them. When a pin
/// in `moved_pins` leaves a pin of a part that stayed, or a pin of another
/// moved part that went another way, as Align moves parts, the two would part
/// silently; a wire from the one pin to the other keeps them one node, laid
/// as the wires that followed the pins are. `baseline` is the drawing before
/// the move. Only parts still in `document` count, so a caller that has
/// another sheet's parts out of reach wires nothing to them. A contact a wire
/// still covers, as when the moved pin's own wire is laid back through the
/// old point, needs no new wire. Returns whether any was laid.
pub fn bridge_broken_abutments(
    document: &mut SchematicDocument,
    identity: &mut SchematicIdentity,
    baseline: DragBaseline<'_>,
    moved_pins: &MovedPins,
    mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> bool {
    let staying = document
        .components
        .iter()
        .filter(|component| !moved_pins.has_part(component.id))
        .flat_map(&mut terminal_points_for)
        .collect::<HashSet<_>>();
    let moves = moved_pins
        .iter()
        .filter_map(|(part, pin)| Some((pin.before?, pin.after?, part)))
        .collect::<Vec<_>>();
    // (where both pins were, one pin, where its partner went)
    let mut bridges: Vec<(Point, Point, Point)> = Vec::new();
    for &(from, to, part) in &moves {
        let partners = if staying.contains(&from) {
            vec![from]
        } else {
            moves
                .iter()
                .filter(|(partner_from, _, partner)| *partner_from == from && *partner != part)
                .map(|(_, partner_to, _)| *partner_to)
                .collect()
        };
        for partner in partners {
            let joined = partner == to
                || document
                    .wires
                    .iter()
                    .any(|wire| wire.contains_point(partner) && wire.contains_point(to))
                || bridges.iter().any(|&(_, start, end)| {
                    (start, end) == (partner, to) || (start, end) == (to, partner)
                });
            if !joined {
                bridges.push((from, partner, to));
            }
        }
    }
    if bridges.is_empty() {
        return false;
    }
    let stood = baseline
        .wires
        .iter()
        .map(|wire| (wire.id, wire.points.as_slice()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut things = document
        .wires
        .iter()
        .filter_map(|wire| {
            Some(Thing::Wire {
                before: stood.get(&wire.id)?,
                after: &wire.points,
            })
        })
        .collect::<Vec<_>>();
    let bodies = pins_and_bodies(document, moved_pins, &mut terminal_points_for, &mut things);
    things.extend(marks_and_taps(baseline, document));
    // To the router each is a wire of no length that both pins stood on.
    let stood_at = bridges
        .iter()
        .map(|&(from, _, _)| [from, from])
        .collect::<Vec<_>>();
    let carried = bridges
        .iter()
        .zip(&stood_at)
        .map(|(&(_, start, end), drawn)| CarriedWire {
            id: identity.allocate(document),
            drawn,
            moved: vec![start, end],
            named: Vec::new(),
            square: true,
        })
        .collect::<Vec<_>>();
    let laid = lay_wires(document, &things, &bodies, &carried);
    let wires = carried
        .iter()
        .zip(laid)
        .map(|(bridge, way)| Wire::new(bridge.id, way.points))
        .collect::<Vec<_>>();
    document.wires.extend(wires);
    true
}

pub fn move_selection_with_mode_resolved(
    document: &mut SchematicDocument,
    selection: MovementSelection<'_>,
    delta: Point,
    mode: MoveSelectionMode,
    terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> Result<MovementImpact, MoveSelectionError> {
    let mut state = MovementState {
        document,
        selection,
        impact: MovementImpact::default(),
    };
    state.move_selection_with_mode_resolved(delta, mode, terminal_points_for)?;
    Ok(state.impact)
}

pub fn move_selection_resolved(
    document: &mut SchematicDocument,
    selection: MovementSelection<'_>,
    delta: Point,
    terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> MovementImpact {
    let mut state = MovementState {
        document,
        selection,
        impact: MovementImpact::default(),
    };
    state.move_selection_resolved(delta, terminal_points_for);
    state.impact
}

impl MovementState<'_, '_> {
    fn move_selection_with_rubber_band_resolved(
        &mut self,
        delta: Point,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) {
        if delta == Point::origin() || !has_live_movable_selection(self.document, self.selection) {
            return;
        }
        let documentation_shape_delta = clamped_documentation_shape_translation(
            self.document
                .documentation_shapes
                .iter()
                .filter(|shape| self.selection.documentation_shapes.contains(&shape.id)),
            delta,
        );
        let electrical_selection = has_live_electrical_selection(self.document, self.selection);

        // Terminal positions of every selected component, BEFORE moving.
        let mut terminals: std::collections::HashSet<Point> = std::collections::HashSet::new();
        for comp in self
            .document
            .components
            .iter()
            .filter(|c| self.selection.components.contains(&c.id))
        {
            terminals.extend(terminal_points_for(comp));
        }
        // Where an unselected wire hangs on a selected wire, it follows that
        // wire as it follows a selected pin.
        terminals.extend(hung_on_selected_wires(
            self.document,
            self.selection,
            &mut terminal_points_for,
        ));

        // Classify unselected wires in one pass, by index (stable here):
        // both ends on selected terminals → translate whole; otherwise
        // stretch every point that sits on a selected terminal.
        let mut wire_updates: Vec<(usize, usize, Point)> = Vec::new();
        let mut wires_to_move: Vec<usize> = Vec::new();

        for (wire_index, wire) in self.document.wires.iter().enumerate() {
            if self.selection.wires.contains(&wire.id) {
                continue; // moved wholesale below
            }
            let start_connected = wire.points.first().is_some_and(|p| terminals.contains(p));
            let end_connected = wire.points.last().is_some_and(|p| terminals.contains(p));

            if start_connected && end_connected {
                wires_to_move.push(wire_index);
            } else {
                for (point_idx, point) in wire.points.iter().enumerate() {
                    if terminals.contains(point) {
                        let new_pos = offset_point(*point, delta);
                        wire_updates.push((wire_index, point_idx, new_pos));
                    }
                }
            }
        }

        // What sits on the moved pins and on the wires and buses that
        // travel whole goes with them.
        let travelling = wires_to_move
            .iter()
            .map(|index| self.document.wires[*index].id)
            .chain(self.selection.wires.iter().copied())
            .map(Conductor::Wire)
            .chain(self.selection.buses.iter().copied().map(Conductor::Bus))
            .collect::<HashSet<_>>();
        let attached = attachment::attached(
            &Scene::of(self.document),
            MovingGeometry {
                points: &terminals,
                conductors: &travelling,
                runs: &[],
                carries_vertices: true,
                fixed_points: &HashSet::new(),
            },
            |item| movement_selects(self.selection, item),
        );

        // Move selected components.
        for comp in self
            .document
            .components
            .iter_mut()
            .filter(|c| self.selection.components.contains(&c.id))
        {
            comp.pos = offset_point(comp.pos, delta);
        }

        for label in self
            .document
            .net_labels
            .iter_mut()
            .filter(|label| self.selection.net_labels.contains(&label.id))
        {
            label.pos = offset_point(label.pos, delta);
        }

        for note in self
            .document
            .design_notes
            .iter_mut()
            .filter(|note| self.selection.design_notes.contains(&note.id))
        {
            note.translate(delta);
        }

        for shape in self
            .document
            .documentation_shapes
            .iter_mut()
            .filter(|shape| self.selection.documentation_shapes.contains(&shape.id))
        {
            shape.translate(documentation_shape_delta);
        }

        for probe in self
            .document
            .probes
            .iter_mut()
            .filter(|probe| self.selection.probes.contains(&probe.id))
        {
            probe.position = offset_point(probe.position, delta);
        }

        // Move selected wires wholesale.
        for wire in self
            .document
            .wires
            .iter_mut()
            .filter(|w| self.selection.wires.contains(&w.id))
        {
            for point in &mut wire.points {
                *point = offset_point(*point, delta);
            }
        }

        move_selected_bus_geometry(self, delta);

        // Move fully attached wires.
        for wire_index in wires_to_move {
            if let Some(wire) = self.document.wires.get_mut(wire_index) {
                for point in &mut wire.points {
                    *point = offset_point(*point, delta);
                }
            }
        }

        // Apply stretch updates for partially connected wires.
        for (wire_index, point_idx, new_pos) in wire_updates {
            if let Some(wire) = self.document.wires.get_mut(wire_index)
                && point_idx < wire.points.len()
            {
                wire.points[point_idx] = new_pos;
            }
        }
        attached.carry(self.document, |_, point| offset_point(point, delta));

        self.impact.changed = true;
        if electrical_selection {
            self.impact.topology_changed = true;
        }
    }

    fn move_selection_with_mode_resolved(
        &mut self,
        delta: Point,
        mode: MoveSelectionMode,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) -> Result<bool, MoveSelectionError> {
        if delta == Point::origin() || !has_live_movable_selection(self.document, self.selection) {
            return Ok(false);
        }
        let terminal_points_by_component = self
            .document
            .components
            .iter()
            .map(|component| (component.id, terminal_points_for(component)))
            .collect::<std::collections::HashMap<_, _>>();
        let selected_terminals = self
            .selection
            .components
            .iter()
            .filter_map(|id| terminal_points_by_component.get(id))
            .flatten()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let fixed_terminals = self
            .document
            .components
            .iter()
            .filter(|component| !self.selection.components.contains(&component.id))
            .filter_map(|component| terminal_points_by_component.get(&component.id))
            .flatten()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        let rigid = rigid_attachments(
            self,
            &selected_terminals,
            &fixed_terminals,
            mode != MoveSelectionMode::BreakConnections,
        );
        let tap_motion = tap_motion_for_rigid_selection(self, &rigid);
        let junctions_to_move = self
            .document
            .junctions
            .iter()
            .filter(|junction| rigid.junctions.contains_key(&junction.id))
            .map(|junction| junction.pos)
            .collect::<std::collections::HashSet<_>>();
        preflight_rigid_translation(self, delta, &tap_motion, &junctions_to_move, &rigid)?;
        if mode == MoveSelectionMode::Connected {
            let mut carried_points = selected_terminals.clone();
            carried_points.extend(hung_on_selected_wires(
                self.document,
                self.selection,
                &mut |component: &Component| {
                    terminal_points_by_component
                        .get(&component.id)
                        .cloned()
                        .unwrap_or_default()
                },
            ));
            preflight_connected_translation(self, delta, &carried_points)?;
            let electrical_selection = has_live_electrical_selection(self.document, self.selection);
            let mut candidate_document = self.document.clone();
            drag_selection_with_rubber_band_resolved(
                &mut candidate_document,
                None,
                self.selection,
                delta,
                DragRubberBand::Orthogonal,
                terminal_points_for,
            );
            keep_taps_on_stretched_wires(self, &candidate_document)?;
            commit_movement_candidate(self, candidate_document, electrical_selection);
            return Ok(true);
        }

        let electrical_selection = has_live_electrical_selection(self.document, self.selection);
        let mut candidate_document = self.document.clone();
        let mut candidate = MovementState {
            document: &mut candidate_document,
            selection: self.selection,
            impact: MovementImpact::default(),
        };
        apply_rigid_selection_translation(&mut candidate, delta, &tap_motion, &junctions_to_move);
        // Labels and probes on what moved go with it; taps and dots moved
        // above under their own checks.
        let labels_and_probes = Attached {
            net_labels: rigid.net_labels.clone(),
            probes: rigid.probes.clone(),
            ..Attached::default()
        };
        labels_and_probes.carry(candidate.document, |_, point| exact_offset(point, delta));

        if mode == MoveSelectionMode::Shove {
            let candidate_terminals =
                translated_terminal_points(self, delta, &terminal_points_by_component)?;
            shove_attached_wires(
                self,
                &mut candidate,
                delta,
                &selected_terminals,
                &terminal_points_by_component,
                &candidate_terminals,
            )?;
            reject_new_selected_conductor_overlaps(self, &candidate)?;
            reject_selected_wire_component_body_overlaps(&candidate, &candidate_terminals)?;
            let relaid = self
                .document
                .wires
                .iter()
                .map(|wire| (wire.id, wire.points.as_slice()))
                .collect::<Vec<_>>();
            attachment::settle_on_relaid_wires(candidate.document, &relaid, |item| {
                movement_selects(self.selection, item)
                    || match item {
                        Attachable::NetLabel(id) => rigid.net_labels.contains_key(&id),
                        Attachable::Probe(id) => rigid.probes.contains_key(&id),
                        Attachable::BusTap(_) | Attachable::Junction(_) => true,
                    }
            });
        } else {
            update_connections_after_rigid_move(&mut candidate);
        }
        validate_moved_tap_sources(&candidate, &tap_motion)?;
        if mode == MoveSelectionMode::Shove {
            validate_moved_tap_targets(&candidate, &tap_motion)?;
        }

        commit_movement_candidate(self, candidate_document, electrical_selection);
        Ok(true)
    }

    fn move_selection_resolved(
        &mut self,
        delta: Point,
        mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
    ) {
        if delta == Point::origin() || !has_live_movable_selection(self.document, self.selection) {
            return;
        }
        let documentation_shape_delta = clamped_documentation_shape_translation(
            self.document
                .documentation_shapes
                .iter()
                .filter(|shape| self.selection.documentation_shapes.contains(&shape.id)),
            delta,
        );
        let electrical_selection = has_live_electrical_selection(self.document, self.selection);
        // Union of selected components' terminals, BEFORE moving.
        let mut terminals: std::collections::HashSet<Point> = std::collections::HashSet::new();
        for comp in self
            .document
            .components
            .iter()
            .filter(|c| self.selection.components.contains(&c.id))
        {
            terminals.extend(terminal_points_for(comp));
        }
        let travelling = self
            .selection
            .wires
            .iter()
            .copied()
            .map(Conductor::Wire)
            .chain(self.selection.buses.iter().copied().map(Conductor::Bus))
            .collect::<HashSet<_>>();
        let attached = attachment::attached(
            &Scene::of(self.document),
            MovingGeometry {
                points: &terminals,
                conductors: &travelling,
                runs: &[],
                carries_vertices: true,
                fixed_points: &HashSet::new(),
            },
            |item| movement_selects(self.selection, item),
        );

        // Rubber-band stretch: any unselected wire point on a selected
        // terminal follows it.
        if !terminals.is_empty() {
            for wire in self
                .document
                .wires
                .iter_mut()
                .filter(|w| !self.selection.wires.contains(&w.id))
            {
                for point in &mut wire.points {
                    if terminals.contains(point) {
                        *point = offset_point(*point, delta);
                    }
                }
            }
        }

        // Move the selected components.
        for comp in self
            .document
            .components
            .iter_mut()
            .filter(|c| self.selection.components.contains(&c.id))
        {
            comp.pos = offset_point(comp.pos, delta);
        }

        for label in self
            .document
            .net_labels
            .iter_mut()
            .filter(|label| self.selection.net_labels.contains(&label.id))
        {
            label.pos = offset_point(label.pos, delta);
        }

        for note in self
            .document
            .design_notes
            .iter_mut()
            .filter(|note| self.selection.design_notes.contains(&note.id))
        {
            note.translate(delta);
        }

        for shape in self
            .document
            .documentation_shapes
            .iter_mut()
            .filter(|shape| self.selection.documentation_shapes.contains(&shape.id))
        {
            shape.translate(documentation_shape_delta);
        }

        for probe in self
            .document
            .probes
            .iter_mut()
            .filter(|probe| self.selection.probes.contains(&probe.id))
        {
            probe.position = offset_point(probe.position, delta);
        }

        // Move selected wires entirely.
        for wire in self
            .document
            .wires
            .iter_mut()
            .filter(|w| self.selection.wires.contains(&w.id))
        {
            for point in &mut wire.points {
                *point = offset_point(*point, delta);
            }
        }

        move_selected_bus_geometry(self, delta);
        attached.carry(self.document, |_, point| offset_point(point, delta));

        self.impact.changed = true;
        if electrical_selection {
            self.impact.topology_changed = true;
        }
    }
}

/// Translate the selected buses and the selected taps. A tap on a selected
/// bus that is not itself selected follows its bus as an attachment.
fn move_selected_bus_geometry(state: &mut MovementState<'_, '_>, delta: Point) {
    let selected_bus_ids = state.selection.buses;
    for bus in state
        .document
        .buses
        .iter_mut()
        .filter(|bus| selected_bus_ids.contains(&bus.id))
    {
        bus.translate(delta);
    }
    for tap in state
        .document
        .bus_taps
        .iter_mut()
        .filter(|tap| state.selection.bus_taps.contains(&tap.id))
    {
        if selected_bus_ids.contains(&tap.bus_id) {
            tap.bus_point = offset_point(tap.bus_point, delta);
        }
        tap.connection_point = offset_point(tap.connection_point, delta);
    }
}

pub(super) fn offset_point(point: Point, delta: Point) -> Point {
    Point::new(
        point.x.saturating_add(delta.x),
        point.y.saturating_add(delta.y),
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct TapMotion {
    source: bool,
    target: bool,
}

/// What sits on the selection a rigid Move carries: the selected pins and
/// whole selected wires and buses. `carries_vertices` says whether the
/// wires on the selected pins move with them, as Shove moves their ends and
/// Break connections does not; a pin left where it was keeps what is on it.
fn rigid_attachments(
    state: &MovementState<'_, '_>,
    selected_terminals: &std::collections::HashSet<Point>,
    fixed_terminals: &std::collections::HashSet<Point>,
    carries_vertices: bool,
) -> Attached {
    let travelling = state
        .selection
        .wires
        .iter()
        .copied()
        .map(Conductor::Wire)
        .chain(state.selection.buses.iter().copied().map(Conductor::Bus))
        .collect::<HashSet<_>>();
    attachment::attached(
        &Scene::of(state.document),
        MovingGeometry {
            points: selected_terminals,
            conductors: &travelling,
            runs: &[],
            carries_vertices,
            fixed_points: fixed_terminals,
        },
        |item| movement_selects(state.selection, item),
    )
}

fn tap_motion_for_rigid_selection(
    state: &MovementState<'_, '_>,
    attached: &Attached,
) -> std::collections::HashMap<u64, TapMotion> {
    state
        .document
        .bus_taps
        .iter()
        .map(|tap| {
            let selected = state.selection.bus_taps.contains(&tap.id);
            let source = selected || attached.tap_buses.contains_key(&tap.id);
            let target = selected || attached.tap_connections.contains_key(&tap.id);
            (tap.id, TapMotion { source, target })
        })
        .collect()
}

fn preflight_rigid_translation(
    state: &MovementState<'_, '_>,
    delta: Point,
    tap_motion: &std::collections::HashMap<u64, TapMotion>,
    junctions_to_move: &std::collections::HashSet<Point>,
    attached: &Attached,
) -> Result<(), MoveSelectionError> {
    let selected_points = state
        .document
        .components
        .iter()
        .filter(|item| state.selection.components.contains(&item.id))
        .map(|item| item.pos)
        .chain(
            state
                .document
                .wires
                .iter()
                .filter(|item| state.selection.wires.contains(&item.id))
                .flat_map(|item| item.points.iter().copied()),
        )
        .chain(
            state
                .document
                .buses
                .iter()
                .filter(|item| state.selection.buses.contains(&item.id))
                .flat_map(|item| item.points.iter().copied()),
        )
        .chain(
            state
                .document
                .net_labels
                .iter()
                .filter(|item| state.selection.net_labels.contains(&item.id))
                .map(|item| item.pos),
        )
        .chain(
            state
                .document
                .design_notes
                .iter()
                .filter(|item| state.selection.design_notes.contains(&item.id))
                .map(|item| item.pos),
        )
        .chain(
            state
                .document
                .documentation_shapes
                .iter()
                .filter(|item| state.selection.documentation_shapes.contains(&item.id))
                .flat_map(|item| item.geometry.points()),
        )
        .chain(
            state
                .document
                .probes
                .iter()
                .filter(|item| state.selection.probes.contains(&item.id))
                .map(|item| item.position),
        )
        .chain(junctions_to_move.iter().copied());
    for point in selected_points {
        checked_offset(point, delta)?;
    }
    for tap in &state.document.bus_taps {
        let motion = tap_motion.get(&tap.id).copied().unwrap_or_default();
        if motion.source {
            checked_offset(tap.bus_point, delta)?;
        }
        if motion.target {
            checked_offset(tap.connection_point, delta)?;
        }
    }
    let attached_points = state
        .document
        .net_labels
        .iter()
        .filter(|label| attached.net_labels.contains_key(&label.id))
        .map(|label| label.pos)
        .chain(
            state
                .document
                .probes
                .iter()
                .filter(|probe| attached.probes.contains_key(&probe.id))
                .map(|probe| probe.position),
        );
    for point in attached_points {
        checked_offset(point, delta)?;
    }
    Ok(())
}

/// A selected wire's end that sits on the run of a wire the selection
/// leaves out, between that wire's vertices: a T with no vertex on the run,
/// as a wire drawn before the T or dragged onto the run leaves it.
struct RunTee {
    /// The selected wire.
    wire: u64,
    /// Whether the wire's first point, rather than its last, sits there.
    first: bool,
    /// Where the end meets the run.
    at: Point,
    /// The wire whose run the end meets.
    run: u64,
    /// The vertices of that run either side of the T.
    span: (Point, Point),
}

/// Every end of a wire `selected` holds that tees into the run of a wire it
/// leaves out ([`RunTee`]). An end on a vertex of a wire left out is not one:
/// that wire follows the end as it follows a pin.
fn run_tees<'w>(
    wires: impl IntoIterator<Item = &'w Wire> + Clone,
    selected: impl Fn(u64) -> bool,
) -> Vec<RunTee> {
    let mut ends = wires
        .clone()
        .into_iter()
        .filter(|wire| selected(wire.id))
        .filter_map(|wire| Some((wire.id, *wire.points.first()?, *wire.points.last()?)))
        .flat_map(|(id, first, last)| [(id, true, first), (id, false, last)])
        .collect::<Vec<_>>();
    if ends.is_empty() {
        return Vec::new();
    }
    let left_out = || wires.clone().into_iter().filter(|wire| !selected(wire.id));
    let vertices = left_out()
        .flat_map(|wire| wire.points.iter().copied())
        .collect::<HashSet<_>>();
    ends.retain(|(_, _, at)| !vertices.contains(at));
    let mut tees = Vec::new();
    for wire in left_out() {
        for leg in wire.points.windows(2) {
            let segment = WireSegment::new(leg[0], leg[1]);
            ends.retain(|&(id, first, at)| {
                if !segment.contains_point(at) {
                    return true;
                }
                tees.push(RunTee {
                    wire: id,
                    first,
                    at,
                    run: wire.id,
                    span: (leg[0], leg[1]),
                });
                false
            });
            if ends.is_empty() {
                return tees;
            }
        }
    }
    tees
}

/// Lay the selected wire of `tee` back to the run its end met, when the move
/// took that end off the run: the wire runs on from its moved end to the
/// point on the run, square, leaving the run's side first, so the run keeps
/// its T and stays straight. A wire moved along the run's line past its end
/// runs on from that end of the run instead, and one moved back across the
/// run ends on it. The wire's pin connections follow its new numbering.
fn keep_end_on_run(document: &mut SchematicDocument, tee: &RunTee) {
    let Some(index) = document.wires.iter().position(|wire| wire.id == tee.wire) else {
        return;
    };
    let Some(run) = document.wires.iter().find(|wire| wire.id == tee.run) else {
        return;
    };
    let moved = &document.wires[index].points;
    let end = if tee.first {
        moved.first()
    } else {
        moved.last()
    };
    let Some(&end) = end else {
        return;
    };
    if polyline_contains_point(&run.points, end) {
        return;
    }
    let (from, to) = tee.span;
    let corner = if from.y == to.y {
        Point::new(tee.at.x, end.y)
    } else {
        Point::new(end.x, tee.at.y)
    };
    let mut bridge = if corner == tee.at {
        let reach = |point: Point| {
            (i64::from(point.x) - i64::from(end.x)).abs()
                + (i64::from(point.y) - i64::from(end.y)).abs()
        };
        vec![if reach(from) <= reach(to) { from } else { to }]
    } else if corner == end {
        vec![tee.at]
    } else {
        vec![tee.at, corner]
    };
    let (mut route, prepended) = if tee.first {
        let prepended = bridge.len();
        bridge.extend_from_slice(moved);
        (bridge, prepended)
    } else {
        bridge.reverse();
        let mut route = moved.clone();
        route.extend(bridge);
        (route, 0)
    };
    let mut point_indices = (0..moved.len())
        .map(|vertex| vertex + prepended)
        .collect::<Vec<_>>();
    wire_edit::retract_fold_backs(
        document,
        tee.wire,
        &mut route,
        &mut point_indices,
        wire_edit::FoldStretch::CarriedOrBare,
    );
    document.wires[index].points = route;
    for connection in document
        .connections
        .iter_mut()
        .filter(|connection| connection.wire_id == tee.wire)
    {
        if let Some(&moved_to) = point_indices.get(connection.point_index) {
            connection.point_index = moved_to;
        }
    }
}

/// The points where a wire `selection` leaves out hangs on a wire it
/// holds, which travel with the selection as its pins do. See
/// [`attachment::hung_on_moving_wires`].
fn hung_on_selected_wires(
    document: &SchematicDocument,
    selection: MovementSelection<'_>,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
) -> HashSet<Point> {
    if selection.wires.is_empty() {
        return HashSet::new();
    }
    let fixed_points = document
        .components
        .iter()
        .filter(|component| !selection.components.contains(&component.id))
        .flat_map(terminal_points_for)
        .collect::<HashSet<_>>();
    let wires = document.wires.iter().collect::<Vec<_>>();
    attachment::hung_on_moving_wires(&wires, |id| selection.wires.contains(&id), &fixed_points)
}

fn preflight_connected_translation(
    state: &MovementState<'_, '_>,
    delta: Point,
    selected_terminals: &std::collections::HashSet<Point>,
) -> Result<(), MoveSelectionError> {
    let mut moved_wire_ids = std::collections::HashSet::new();
    let mut moved_wire_points = std::collections::HashSet::new();
    for wire in &state.document.wires {
        if state.selection.wires.contains(&wire.id) {
            moved_wire_ids.insert(wire.id);
            moved_wire_points.extend(wire.points.iter().copied());
            continue;
        }
        let start_connected = wire
            .points
            .first()
            .is_some_and(|point| selected_terminals.contains(point));
        let end_connected = wire
            .points
            .last()
            .is_some_and(|point| selected_terminals.contains(point));
        if !wire.is_orthogonal()
            && wire
                .points
                .iter()
                .any(|point| selected_terminals.contains(point))
        {
            return Err(MoveSelectionError::NonOrthogonalWire { wire_id: wire.id });
        }
        if start_connected && end_connected {
            moved_wire_ids.insert(wire.id);
            for point in &wire.points {
                checked_offset(*point, delta)?;
                moved_wire_points.insert(*point);
            }
        } else {
            for point in wire
                .points
                .iter()
                .filter(|point| selected_terminals.contains(point))
            {
                checked_offset(*point, delta)?;
                moved_wire_points.insert(*point);
            }
        }
    }
    for tap in state
        .document
        .bus_taps
        .iter()
        .filter(|tap| tap.target_kind() == BusTargetKind::Wire)
    {
        let target_moves = moved_wire_points.contains(&tap.connection_point)
            || state.document.wires.iter().any(|wire| {
                moved_wire_ids.contains(&wire.id) && wire.contains_point(tap.connection_point)
            });
        if target_moves {
            checked_offset(tap.connection_point, delta)?;
        }
    }
    Ok(())
}

/// Refuse a move that would leave a bus tap off the wire it ends on.
fn keep_taps_on_stretched_wires(
    original: &MovementState<'_, '_>,
    candidate: &SchematicDocument,
) -> Result<(), MoveSelectionError> {
    for tap in original
        .document
        .bus_taps
        .iter()
        .filter(|tap| tap.target_kind() == BusTargetKind::Wire)
    {
        let Some(now) = candidate.bus_taps.iter().find(|moved| moved.id == tap.id) else {
            continue;
        };
        for wire in original.document.wires.iter().filter(|wire| {
            !original.selection.wires.contains(&wire.id)
                && wire.contains_point(tap.connection_point)
        }) {
            let kept = candidate
                .wires
                .iter()
                .find(|laid| laid.id == wire.id)
                .is_none_or(|laid| laid.contains_point(now.connection_point));
            if !kept {
                return Err(MoveSelectionError::AttachedTapCannotBePreserved { tap_id: tap.id });
            }
        }
    }
    Ok(())
}

/// Square the wire `wire_id` from `original` onto `moved`, the same vertices
/// after some of them moved, and say where each old vertex went.
///
/// Squaring can lay the wire out past a vertex and straight back, as when a
/// moved end comes level with the next corner and lands on the run beyond
/// it. Such a fold is taken out again when nothing in `document` but this
/// wire reaches the stretch it doubles over, or another wire runs all of it.
/// One that something else needs, as when the vertex is a moved pin, is
/// laid instead by turning runs' corners the other way round, one run at a
/// time, while that leaves fewer folds. A fold the wire was drawn with is
/// the operator's and stays.
pub fn orthogonal_route_for_corresponding_points(
    document: &SchematicDocument,
    wire_id: u64,
    original: &[Point],
    moved: &[Point],
) -> Result<(Vec<Point>, Vec<usize>), MoveSelectionError> {
    let mut flipped = vec![false; original.len().saturating_sub(1)];
    let lay = |flipped: &[bool]| {
        squared_route(wire_id, original, moved, flipped).map(|(mut route, mut point_indices)| {
            wire_edit::retract_fold_backs(
                document,
                wire_id,
                &mut route,
                &mut point_indices,
                wire_edit::FoldStretch::CarriedOrBare,
            );
            (route, point_indices)
        })
    };
    let drawn_folded = original
        .windows(3)
        .any(|corner| wire_edit::folds_back(corner[0], corner[1], corner[2]));
    if drawn_folded {
        return squared_route(wire_id, original, moved, &flipped);
    }
    let folds = |route: &[Point]| {
        route
            .windows(3)
            .filter(|corner| wire_edit::folds_back(corner[0], corner[1], corner[2]))
            .count()
    };
    let mut best = lay(&flipped)?;
    let mut improved = true;
    while improved && folds(&best.0) > 0 {
        improved = false;
        for run in 0..flipped.len() {
            flipped[run] = !flipped[run];
            match lay(&flipped) {
                Ok(candidate) if folds(&candidate.0) < folds(&best.0) => {
                    best = candidate;
                    improved = true;
                }
                _ => flipped[run] = !flipped[run],
            }
        }
    }
    Ok(best)
}

/// Square the wire with each run's corner turned the way the run was drawn,
/// or the other way round where `flipped` says so. A wire with one end moved
/// is laid as a rubber band from that end, and `flipped` does not apply.
fn squared_route(
    wire_id: u64,
    original: &[Point],
    moved: &[Point],
    flipped: &[bool],
) -> Result<(Vec<Point>, Vec<usize>), MoveSelectionError> {
    if original.len() != moved.len() || original.len() < 2 {
        return Err(MoveSelectionError::UnsupportedInteriorConnection { wire_id });
    }
    let changed = original
        .iter()
        .zip(moved)
        .enumerate()
        .filter_map(|(index, (before, after))| (before != after).then_some(index))
        .collect::<Vec<_>>();
    if changed == [0] {
        return endpoint_rubber_band_route(wire_id, original, moved);
    }
    if changed == [original.len() - 1] {
        let reversed_original = original.iter().rev().copied().collect::<Vec<_>>();
        let reversed_moved = moved.iter().rev().copied().collect::<Vec<_>>();
        let (mut route, reversed_indices) =
            endpoint_rubber_band_route(wire_id, &reversed_original, &reversed_moved)?;
        route.reverse();
        let route_last = route.len() - 1;
        let mut point_indices = vec![0; original.len()];
        for (reversed_index, route_index) in reversed_indices.into_iter().enumerate() {
            point_indices[original.len() - 1 - reversed_index] = route_last - route_index;
        }
        return Ok((route, point_indices));
    }
    let mut route = vec![moved[0]];
    let mut point_indices = vec![0; moved.len()];
    for index in 0..original.len() - 1 {
        let old_start = original[index];
        let old_end = original[index + 1];
        let new_start = moved[index];
        let new_end = moved[index + 1];
        let along = Point::new(new_end.x, new_start.y);
        let across = Point::new(new_start.x, new_end.y);
        let (drawn, other) = if old_start.y == old_end.y {
            (along, across)
        } else if old_start.x == old_end.x {
            (across, along)
        } else {
            return Err(MoveSelectionError::NonOrthogonalWire { wire_id });
        };
        let bend = if flipped.get(index).copied().unwrap_or(false) {
            other
        } else {
            drawn
        };
        push_distinct_point(&mut route, bend);
        push_distinct_point(&mut route, new_end);
        point_indices[index + 1] = route.len() - 1;
    }
    if route
        .windows(2)
        .any(|pair| pair[0] == pair[1] || (pair[0].x != pair[1].x && pair[0].y != pair[1].y))
    {
        return Err(MoveSelectionError::NonOrthogonalWire { wire_id });
    }
    Ok((route, point_indices))
}

pub(super) fn endpoint_rubber_band_route(
    wire_id: u64,
    original: &[Point],
    moved: &[Point],
) -> Result<(Vec<Point>, Vec<usize>), MoveSelectionError> {
    let old_endpoint = original[0];
    let old_neighbor = original[1];
    let new_endpoint = moved[0];
    // Along the old first segment: which way the end moved and which way
    // the segment runs. `under_new_end` is the point of that segment's line
    // level with the moved end; `bend` turns from the moved end onto the
    // old end.
    let (moved_along, runs_along, under_new_end, bend) = if old_endpoint.y == old_neighbor.y {
        (
            new_endpoint.x.cmp(&old_endpoint.x),
            old_neighbor.x.cmp(&old_endpoint.x),
            Point::new(new_endpoint.x, old_endpoint.y),
            Point::new(old_endpoint.x, new_endpoint.y),
        )
    } else if old_endpoint.x == old_neighbor.x {
        (
            new_endpoint.y.cmp(&old_endpoint.y),
            old_neighbor.y.cmp(&old_endpoint.y),
            Point::new(old_endpoint.x, new_endpoint.y),
            Point::new(new_endpoint.x, old_endpoint.y),
        )
    } else {
        return Err(MoveSelectionError::NonOrthogonalWire { wire_id });
    };
    let toward_neighbor = moved_along != std::cmp::Ordering::Equal && moved_along == runs_along;

    let mut route = vec![new_endpoint];
    if toward_neighbor || under_new_end == new_endpoint {
        // The end moved along the wire's old line, or out over it: the wire
        // runs on that line to the point level with the end and turns there
        // once. Reaching back to where the end was would double the wire
        // over itself in a hook, and a vertex left on a straight run marks
        // nothing.
        push_distinct_point(&mut route, under_new_end);
    } else {
        // The end moved off the line, level with where it was or behind it:
        // the wire leaves the end along the old line's direction and turns
        // at the old end, a corner the route needs.
        push_distinct_point(&mut route, bend);
        push_distinct_point(&mut route, old_endpoint);
    }

    let mut point_indices = vec![0; original.len()];
    for (index, point) in original.iter().copied().enumerate().skip(1) {
        push_distinct_point(&mut route, point);
        point_indices[index] = route.len() - 1;
    }
    if route
        .windows(2)
        .any(|pair| pair[0] == pair[1] || (pair[0].x != pair[1].x && pair[0].y != pair[1].y))
    {
        return Err(MoveSelectionError::NonOrthogonalWire { wire_id });
    }
    Ok((route, point_indices))
}

fn push_distinct_point(route: &mut Vec<Point>, point: Point) {
    if route.last() != Some(&point) {
        route.push(point);
    }
}

fn translated_terminal_points(
    original: &MovementState<'_, '_>,
    delta: Point,
    terminal_points_by_component: &std::collections::HashMap<u64, Vec<Point>>,
) -> Result<std::collections::HashMap<u64, Vec<Point>>, MoveSelectionError> {
    terminal_points_by_component
        .iter()
        .map(|(component_id, points)| {
            let moved = original.selection.components.contains(component_id);
            let points = points
                .iter()
                .map(|point| {
                    if moved {
                        checked_offset(*point, delta)
                    } else {
                        Ok(*point)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((*component_id, points))
        })
        .collect()
}

fn apply_rigid_selection_translation(
    state: &mut MovementState<'_, '_>,
    delta: Point,
    tap_motion: &std::collections::HashMap<u64, TapMotion>,
    junctions_to_move: &std::collections::HashSet<Point>,
) {
    for component in state
        .document
        .components
        .iter_mut()
        .filter(|item| state.selection.components.contains(&item.id))
    {
        component.pos = exact_offset(component.pos, delta);
    }
    for wire in state
        .document
        .wires
        .iter_mut()
        .filter(|item| state.selection.wires.contains(&item.id))
    {
        for point in &mut wire.points {
            *point = exact_offset(*point, delta);
        }
    }
    for bus in state
        .document
        .buses
        .iter_mut()
        .filter(|item| state.selection.buses.contains(&item.id))
    {
        for point in &mut bus.points {
            *point = exact_offset(*point, delta);
        }
    }
    for label in state
        .document
        .net_labels
        .iter_mut()
        .filter(|item| state.selection.net_labels.contains(&item.id))
    {
        label.pos = exact_offset(label.pos, delta);
    }
    for note in state
        .document
        .design_notes
        .iter_mut()
        .filter(|item| state.selection.design_notes.contains(&item.id))
    {
        note.translate(delta);
    }
    for shape in state
        .document
        .documentation_shapes
        .iter_mut()
        .filter(|item| state.selection.documentation_shapes.contains(&item.id))
    {
        shape.translate(delta);
    }
    for probe in state
        .document
        .probes
        .iter_mut()
        .filter(|item| state.selection.probes.contains(&item.id))
    {
        probe.position = exact_offset(probe.position, delta);
    }
    for junction in &mut state.document.junctions {
        if junctions_to_move.contains(&junction.pos) {
            junction.pos = exact_offset(junction.pos, delta);
        }
    }
    for tap in &mut state.document.bus_taps {
        let motion = tap_motion.get(&tap.id).copied().unwrap_or_default();
        if motion.source {
            tap.bus_point = exact_offset(tap.bus_point, delta);
        }
        if motion.target {
            tap.connection_point = exact_offset(tap.connection_point, delta);
        }
    }
}

fn update_connections_after_rigid_move(state: &mut MovementState<'_, '_>) {
    state.document.connections.retain(|connection| {
        state
            .selection
            .components
            .contains(&connection.component_id)
            == state.selection.wires.contains(&connection.wire_id)
    });
}

fn validate_moved_tap_sources(
    state: &MovementState<'_, '_>,
    tap_motion: &std::collections::HashMap<u64, TapMotion>,
) -> Result<(), MoveSelectionError> {
    for tap in &state.document.bus_taps {
        let motion = tap_motion.get(&tap.id).copied().unwrap_or_default();
        if !motion.source {
            continue;
        }
        let valid = state
            .document
            .buses
            .iter()
            .find(|bus| bus.id == tap.bus_id)
            .is_some_and(|bus| tap.validate_against_bus(bus).is_ok());
        if !valid {
            return Err(MoveSelectionError::InvalidTapAttachment { tap_id: tap.id });
        }
    }
    Ok(())
}

fn validate_moved_tap_targets(
    state: &MovementState<'_, '_>,
    tap_motion: &std::collections::HashMap<u64, TapMotion>,
) -> Result<(), MoveSelectionError> {
    for tap in &state.document.bus_taps {
        if !tap_motion.get(&tap.id).is_some_and(|motion| motion.target) {
            continue;
        }
        let attached = match tap.target_kind() {
            BusTargetKind::Wire => state
                .document
                .wires
                .iter()
                .any(|wire| wire.contains_point(tap.connection_point)),
            BusTargetKind::Bus => state
                .document
                .buses
                .iter()
                .filter(|bus| bus.id != tap.bus_id)
                .any(|bus| bus.contains_point(tap.connection_point)),
        };
        if !attached {
            return Err(MoveSelectionError::AttachedTapCannotBePreserved { tap_id: tap.id });
        }
    }
    Ok(())
}

fn shove_attached_wires(
    original: &MovementState<'_, '_>,
    candidate: &mut MovementState<'_, '_>,
    delta: Point,
    selected_terminals: &std::collections::HashSet<Point>,
    original_terminals: &std::collections::HashMap<u64, Vec<Point>>,
    candidate_terminals: &std::collections::HashMap<u64, Vec<Point>>,
) -> Result<(), MoveSelectionError> {
    let stationary_terminals = original
        .document
        .components
        .iter()
        .filter(|component| !original.selection.components.contains(&component.id))
        .filter_map(|component| candidate_terminals.get(&component.id))
        .flatten()
        .copied()
        .collect::<std::collections::HashSet<_>>();
    let mut affected = original
        .document
        .wires
        .iter()
        .filter(|wire| {
            (!original.selection.wires.contains(&wire.id)
                && wire
                    .points
                    .iter()
                    .any(|point| selected_terminals.contains(point)))
                || original.selection.wires.contains(&wire.id)
        })
        .map(|wire| wire.id)
        .collect::<Vec<_>>();
    affected.sort_unstable();

    for wire_id in affected {
        let old_wire = original
            .document
            .wires
            .iter()
            .find(|wire| wire.id == wire_id)
            .expect("affected wire came from the source document");
        if !old_wire.is_orthogonal() {
            return Err(MoveSelectionError::NonOrthogonalWire { wire_id });
        }
        let last_index = old_wire.points.len().saturating_sub(1);
        if old_wire.points.iter().enumerate().any(|(index, point)| {
            selected_terminals.contains(point) && index != 0 && index != last_index
        }) || original.document.connections.iter().any(|connection| {
            connection.wire_id == wire_id
                && connection.point_index != 0
                && connection.point_index != last_index
        }) {
            return Err(MoveSelectionError::UnsupportedInteriorConnection { wire_id });
        }

        let old_start = old_wire.points[0];
        let old_end = old_wire.points[last_index];
        let selected_wire = original.selection.wires.contains(&wire_id);
        let start_is_stationary = selected_wire
            && (stationary_terminals.contains(&old_start)
                || endpoint_has_stationary_component_connection(original, wire_id, 0));
        let end_is_stationary = selected_wire
            && (stationary_terminals.contains(&old_end)
                || endpoint_has_stationary_component_connection(original, wire_id, last_index));
        let new_start = if start_is_stationary {
            old_start
        } else if selected_wire || selected_terminals.contains(&old_start) {
            checked_offset(old_start, delta)?
        } else {
            old_start
        };
        let new_end = if end_is_stationary {
            old_end
        } else if selected_wire || selected_terminals.contains(&old_end) {
            checked_offset(old_end, delta)?
        } else {
            old_end
        };
        // Another wire teed into this one, or a dot on it, joins it there.
        // Every new route is laid clear of other wires, so it would lose
        // that join: refuse, as for a pin joined along the wire.
        let teed = original
            .document
            .wires
            .iter()
            .filter(|wire| wire.id != wire_id)
            .flat_map(|wire| wire.points.iter().copied())
            .chain(
                original
                    .document
                    .junctions
                    .iter()
                    .map(|junction| junction.pos),
            )
            .any(|point| point != old_start && point != old_end && old_wire.contains_point(point));
        if teed {
            return Err(MoveSelectionError::UnsupportedInteriorConnection { wire_id });
        }
        let route =
            orthogonal_route_candidates(new_start, new_end, candidate.document.grid_size.max(1))
                .into_iter()
                .find(|route| {
                    !route_collides(
                        original,
                        candidate,
                        old_wire,
                        route,
                        original_terminals,
                        candidate_terminals,
                    )
                })
                .ok_or(MoveSelectionError::NoLegalShoveRoute { wire_id })?;

        remap_taps_for_shoved_wire(original, candidate, old_wire, &route)?;
        let new_last_index = route.len() - 1;
        for connection in candidate
            .document
            .connections
            .iter_mut()
            .filter(|connection| connection.wire_id == wire_id)
        {
            if connection.point_index == last_index {
                connection.point_index = new_last_index;
            }
        }
        candidate
            .document
            .wires
            .iter_mut()
            .find(|wire| wire.id == wire_id)
            .expect("candidate preserves source wire identities")
            .points = route;

        if start_is_stationary {
            restore_shoved_endpoint_junction(
                candidate,
                checked_offset(old_start, delta)?,
                old_start,
            );
        }
        if end_is_stationary {
            restore_shoved_endpoint_junction(candidate, checked_offset(old_end, delta)?, old_end);
        }
    }
    Ok(())
}

fn endpoint_has_stationary_component_connection(
    state: &MovementState<'_, '_>,
    wire_id: u64,
    point_index: usize,
) -> bool {
    state.document.connections.iter().any(|connection| {
        connection.wire_id == wire_id
            && connection.point_index == point_index
            && !state
                .selection
                .components
                .contains(&connection.component_id)
    })
}

fn restore_shoved_endpoint_junction(
    state: &mut MovementState<'_, '_>,
    moved: Point,
    anchored: Point,
) {
    if let Some(junction) = state
        .document
        .junctions
        .iter_mut()
        .find(|junction| junction.pos == moved)
    {
        junction.pos = anchored;
    }
}

fn remap_taps_for_shoved_wire(
    original: &MovementState<'_, '_>,
    candidate: &mut MovementState<'_, '_>,
    old_wire: &Wire,
    route: &[Point],
) -> Result<(), MoveSelectionError> {
    let old_start = old_wire.points[0];
    let old_end = *old_wire.points.last().expect("wire has endpoints");
    let new_start = route[0];
    let new_end = *route.last().expect("route has endpoints");
    for old_tap in original.document.bus_taps.iter().filter(|tap| {
        tap.target_kind() == BusTargetKind::Wire && old_wire.contains_point(tap.connection_point)
    }) {
        if original.selection.bus_taps.contains(&old_tap.id) {
            continue;
        }
        let candidate_point = candidate
            .document
            .bus_taps
            .iter()
            .find(|tap| tap.id == old_tap.id)
            .map(|tap| tap.connection_point)
            .unwrap_or(old_tap.connection_point);
        let mapped = if old_tap.connection_point == old_start {
            Some(new_start)
        } else if old_tap.connection_point == old_end {
            Some(new_end)
        } else if polyline_contains_point(route, candidate_point) {
            Some(candidate_point)
        } else if polyline_contains_point(route, old_tap.connection_point) {
            Some(old_tap.connection_point)
        } else {
            None
        };
        let Some(mapped) = mapped else {
            return Err(MoveSelectionError::AttachedTapCannotBePreserved { tap_id: old_tap.id });
        };
        if let Some(tap) = candidate
            .document
            .bus_taps
            .iter_mut()
            .find(|tap| tap.id == old_tap.id)
        {
            tap.connection_point = mapped;
        }
    }
    Ok(())
}

pub(super) fn orthogonal_route_candidates(
    start: Point,
    end: Point,
    lane_step: i32,
) -> Vec<Vec<Point>> {
    let mut candidates = Vec::new();
    push_route_candidate(&mut candidates, vec![start, end]);
    push_route_candidate(
        &mut candidates,
        vec![start, Point::new(end.x, start.y), end],
    );
    push_route_candidate(
        &mut candidates,
        vec![start, Point::new(start.x, end.y), end],
    );
    for lane in 1..=MAX_SHOVE_LANES {
        let Some(offset) = lane_step.checked_mul(lane) else {
            break;
        };
        for y in [
            start.y.min(end.y).checked_sub(offset),
            start.y.max(end.y).checked_add(offset),
        ]
        .into_iter()
        .flatten()
        {
            push_route_candidate(
                &mut candidates,
                vec![start, Point::new(start.x, y), Point::new(end.x, y), end],
            );
        }
        for x in [
            start.x.min(end.x).checked_sub(offset),
            start.x.max(end.x).checked_add(offset),
        ]
        .into_iter()
        .flatten()
        {
            push_route_candidate(
                &mut candidates,
                vec![start, Point::new(x, start.y), Point::new(x, end.y), end],
            );
        }
    }
    candidates
}

fn push_route_candidate(candidates: &mut Vec<Vec<Point>>, points: Vec<Point>) {
    let route = simplify_orthogonal_route(points);
    if route.len() >= 2
        && route
            .windows(2)
            .all(|pair| pair[0] != pair[1] && (pair[0].x == pair[1].x || pair[0].y == pair[1].y))
        && !candidates.contains(&route)
    {
        candidates.push(route);
    }
}

pub(super) fn simplify_orthogonal_route(points: Vec<Point>) -> Vec<Point> {
    let mut deduplicated = Vec::with_capacity(points.len());
    for point in points {
        if deduplicated.last() != Some(&point) {
            deduplicated.push(point);
        }
    }
    if deduplicated.len() <= 2 {
        return deduplicated;
    }
    let mut simplified = vec![deduplicated[0]];
    for index in 1..deduplicated.len() - 1 {
        let previous = *simplified.last().expect("route starts with one point");
        let current = deduplicated[index];
        let next = deduplicated[index + 1];
        if !((previous.x == current.x && current.x == next.x)
            || (previous.y == current.y && current.y == next.y))
        {
            simplified.push(current);
        }
    }
    simplified.push(*deduplicated.last().expect("route is non-empty"));
    simplified
}

fn route_collides(
    original: &MovementState<'_, '_>,
    candidate: &MovementState<'_, '_>,
    old_wire: &Wire,
    route: &[Point],
    original_terminal_points_by_component: &std::collections::HashMap<u64, Vec<Point>>,
    terminal_points_by_component: &std::collections::HashMap<u64, Vec<Point>>,
) -> bool {
    let wire_id = old_wire.id;
    let old_start = old_wire.points[0];
    let old_end = *old_wire.points.last().expect("wire has endpoints");
    let route_start = route[0];
    let route_end = *route.last().expect("route has endpoints");
    let candidate_segments = route
        .windows(2)
        .map(|pair| WireSegment::new(pair[0], pair[1]))
        .collect::<Vec<_>>();
    for (left_index, left) in candidate_segments.iter().enumerate() {
        for right in candidate_segments.iter().skip(left_index + 2) {
            if segments_conflict(*left, *right, route_start, route_end, false, false) {
                return true;
            }
        }
    }
    for wire in candidate
        .document
        .wires
        .iter()
        .filter(|wire| wire.id != wire_id)
    {
        let source_wire = original
            .document
            .wires
            .iter()
            .find(|source| source.id == wire.id);
        let retained_start = source_wire.is_some_and(|source| source.contains_point(old_start))
            && wire.contains_point(route_start);
        let retained_end = source_wire.is_some_and(|source| source.contains_point(old_end))
            && wire.contains_point(route_end);
        for candidate_segment in &candidate_segments {
            for obstacle in wire.segments() {
                if segments_conflict(
                    *candidate_segment,
                    obstacle,
                    route_start,
                    route_end,
                    retained_start,
                    retained_end,
                ) {
                    return true;
                }
            }
        }
    }
    for bus in &candidate.document.buses {
        let source_bus = original
            .document
            .buses
            .iter()
            .find(|source| source.id == bus.id);
        let retained_start = source_bus.is_some_and(|source| source.contains_point(old_start))
            && bus.contains_point(route_start);
        let retained_end = source_bus.is_some_and(|source| source.contains_point(old_end))
            && bus.contains_point(route_end);
        for candidate_segment in &candidate_segments {
            for pair in bus.points.windows(2) {
                if segments_conflict(
                    *candidate_segment,
                    WireSegment::new(pair[0], pair[1]),
                    route_start,
                    route_end,
                    retained_start,
                    retained_end,
                ) {
                    return true;
                }
            }
        }
    }
    for component in &candidate.document.components {
        let terminals = terminal_points_by_component
            .get(&component.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let source_terminals = original_terminal_points_by_component
            .get(&component.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let retained_start =
            source_terminals.contains(&old_start) && terminals.contains(&route_start);
        let retained_end = source_terminals.contains(&old_end) && terminals.contains(&route_end);
        for terminal in terminals {
            if candidate_segments
                .iter()
                .any(|segment| segment.contains_point(*terminal))
                && !(*terminal == route_start && retained_start
                    || *terminal == route_end && retained_end)
            {
                return true;
            }
        }
        if candidate_segments
            .iter()
            .any(|segment| segment_enters_component_body(*segment, component, terminals))
        {
            return true;
        }
    }
    false
}

pub(super) fn segment_enters_component_body(
    segment: WireSegment,
    component: &Component,
    terminals: &[Point],
) -> bool {
    segment_enters_body(segment, component.bounding_box(), terminals)
}

/// [`segment_enters_component_body`] for a body already measured.
pub(super) fn segment_enters_body(
    segment: WireSegment,
    (mut min_x, mut min_y, mut max_x, mut max_y): (i32, i32, i32, i32),
    terminals: &[Point],
) -> bool {
    // Resolved authored symbols may place pins beyond the generic component
    // dimensions available to core state. Their terminal hull is therefore a
    // conservative extension of the no-route body, never a reason to shrink it.
    for terminal in terminals {
        min_x = min_x.min(terminal.x);
        min_y = min_y.min(terminal.y);
        max_x = max_x.max(terminal.x);
        max_y = max_y.max(terminal.y);
    }
    let overlaps_interior = if segment.is_horizontal() {
        segment.start.y > min_y
            && segment.start.y < max_y
            && segment.start.x.min(segment.end.x).max(min_x)
                < segment.start.x.max(segment.end.x).min(max_x)
    } else if segment.is_vertical() {
        segment.start.x > min_x
            && segment.start.x < max_x
            && segment.start.y.min(segment.end.y).max(min_y)
                < segment.start.y.max(segment.end.y).min(max_y)
    } else {
        true
    };
    if !overlaps_interior {
        return false;
    }

    let start_is_outward_terminal = terminals.contains(&segment.start)
        && terminal_access_is_outward(segment.start, segment.end, min_x, min_y, max_x, max_y);
    let end_is_outward_terminal = terminals.contains(&segment.end)
        && terminal_access_is_outward(segment.end, segment.start, min_x, min_y, max_x, max_y);

    !(start_is_outward_terminal || end_is_outward_terminal)
}

fn terminal_access_is_outward(
    terminal: Point,
    other: Point,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
) -> bool {
    if terminal.y == other.y {
        (terminal.x <= min_x && other.x <= terminal.x)
            || (terminal.x >= max_x && other.x >= terminal.x)
    } else if terminal.x == other.x {
        (terminal.y <= min_y && other.y <= terminal.y)
            || (terminal.y >= max_y && other.y >= terminal.y)
    } else {
        false
    }
}

fn segments_conflict(
    candidate: WireSegment,
    obstacle: WireSegment,
    route_start: Point,
    route_end: Point,
    allow_route_start: bool,
    allow_route_end: bool,
) -> bool {
    if positive_length_overlap(candidate, obstacle) {
        return true;
    }
    candidate.intersection(&obstacle).is_some_and(|point| {
        !(point == route_start && allow_route_start || point == route_end && allow_route_end)
    })
}

fn positive_length_overlap(left: WireSegment, right: WireSegment) -> bool {
    if left.is_horizontal() && right.is_horizontal() && left.start.y == right.start.y {
        let left_min = left.start.x.min(left.end.x);
        let left_max = left.start.x.max(left.end.x);
        let right_min = right.start.x.min(right.end.x);
        let right_max = right.start.x.max(right.end.x);
        return left_min.max(right_min) < left_max.min(right_max);
    }
    if left.is_vertical() && right.is_vertical() && left.start.x == right.start.x {
        let left_min = left.start.y.min(left.end.y);
        let left_max = left.start.y.max(left.end.y);
        let right_min = right.start.y.min(right.end.y);
        let right_max = right.start.y.max(right.end.y);
        return left_min.max(right_min) < left_max.min(right_max);
    }
    false
}

fn reject_new_selected_conductor_overlaps(
    original: &MovementState<'_, '_>,
    candidate: &MovementState<'_, '_>,
) -> Result<(), MoveSelectionError> {
    for moved in candidate
        .document
        .wires
        .iter()
        .filter(|wire| candidate.selection.wires.contains(&wire.id))
    {
        for other in candidate
            .document
            .wires
            .iter()
            .filter(|wire| wire.id != moved.id)
        {
            let overlaps = moved.segments().any(|left| {
                other
                    .segments()
                    .any(|right| positive_length_overlap(left, right))
            });
            let existed = original
                .document
                .wires
                .iter()
                .find(|wire| wire.id == moved.id)
                .zip(
                    original
                        .document
                        .wires
                        .iter()
                        .find(|wire| wire.id == other.id),
                )
                .is_some_and(|(left_wire, right_wire)| {
                    left_wire.segments().any(|left| {
                        right_wire
                            .segments()
                            .any(|right| positive_length_overlap(left, right))
                    })
                });
            if overlaps && !existed {
                return Err(MoveSelectionError::GeometryOverlap {
                    object_id: moved.id,
                });
            }
        }
        for bus in &candidate.document.buses {
            if moved.segments().any(|left| {
                bus.points
                    .windows(2)
                    .any(|pair| positive_length_overlap(left, WireSegment::new(pair[0], pair[1])))
            }) {
                return Err(MoveSelectionError::GeometryOverlap {
                    object_id: moved.id,
                });
            }
        }
    }
    Ok(())
}

fn reject_selected_wire_component_body_overlaps(
    candidate: &MovementState<'_, '_>,
    terminal_points_by_component: &std::collections::HashMap<u64, Vec<Point>>,
) -> Result<(), MoveSelectionError> {
    for wire in candidate
        .document
        .wires
        .iter()
        .filter(|wire| candidate.selection.wires.contains(&wire.id))
    {
        for component in &candidate.document.components {
            let terminals = terminal_points_by_component
                .get(&component.id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if wire
                .segments()
                .any(|segment| segment_enters_component_body(segment, component, terminals))
            {
                return Err(MoveSelectionError::GeometryOverlap { object_id: wire.id });
            }
        }
    }
    Ok(())
}

fn polyline_contains_point(points: &[Point], point: Point) -> bool {
    points
        .windows(2)
        .any(|pair| WireSegment::new(pair[0], pair[1]).contains_point(point))
}

fn commit_movement_candidate(
    state: &mut MovementState<'_, '_>,
    candidate: SchematicDocument,
    electrical_selection: bool,
) {
    state.document.components = candidate.components;
    state.document.wires = candidate.wires;
    state.document.buses = candidate.buses;
    state.document.bus_taps = candidate.bus_taps;
    state.document.net_labels = candidate.net_labels;
    state.document.junctions = candidate.junctions;
    state.document.design_notes = candidate.design_notes;
    state.document.documentation_shapes = candidate.documentation_shapes;
    state.document.probes = candidate.probes;
    state.document.connections = candidate.connections;
    state.impact.changed = true;
    if electrical_selection {
        state.impact.topology_changed = true;
    }
}

fn checked_offset(point: Point, delta: Point) -> Result<Point, MoveSelectionError> {
    Ok(Point::new(
        point
            .x
            .checked_add(delta.x)
            .ok_or(MoveSelectionError::CoordinateOverflow)?,
        point
            .y
            .checked_add(delta.y)
            .ok_or(MoveSelectionError::CoordinateOverflow)?,
    ))
}

fn exact_offset(point: Point, delta: Point) -> Point {
    Point::new(
        point
            .x
            .checked_add(delta.x)
            .expect("guarded move preflighted the x coordinate"),
        point
            .y
            .checked_add(delta.y)
            .expect("guarded move preflighted the y coordinate"),
    )
}

#[cfg(test)]
mod tests {
    use super::super::component_edit::legacy_terminal_points as component_terminal_points;
    use super::super::component_type::ComponentType;
    use super::*;

    #[test]
    fn shove_routes_around_component_bodies() {
        let mut document = SchematicDocument::default();
        document
            .components
            .push(Component::new(1, ComponentType::Resistor, Point::origin()));
        document.components.push(Component::new(
            2,
            ComponentType::Resistor,
            Point::new(50, 20),
        ));
        document
            .wires
            .push(Wire::segment(3, Point::new(20, 0), Point::new(100, 0)));
        let selected = HashSet::from([1]);
        let empty = HashSet::new();
        let selection = MovementSelection {
            components: &selected,
            wires: &empty,
            buses: &empty,
            bus_taps: &empty,
            net_labels: &empty,
            design_notes: &empty,
            documentation_shapes: &empty,
            probes: &empty,
        };

        assert_eq!(
            move_selection_with_mode_resolved(
                &mut document,
                selection,
                Point::new(0, 20),
                MoveSelectionMode::Shove,
                component_terminal_points,
            )
            .map(|impact| impact.changed),
            Ok(true)
        );

        let obstacle = &document.components[1];
        let obstacle_terminals = component_terminal_points(obstacle);
        assert!(document.wires[0].is_orthogonal());
        assert!(
            document.wires[0]
                .segments()
                .all(|segment| !segment_enters_component_body(
                    segment,
                    obstacle,
                    &obstacle_terminals,
                ))
        );
        assert_eq!(
            document.wires[0].points,
            vec![Point::new(20, 20), Point::new(20, 0), Point::new(100, 0)]
        );
    }

    #[test]
    fn component_body_collision_only_allows_outward_terminal_access() {
        let component = Component::new(1, ComponentType::Resistor, Point::origin());
        let terminals = component_terminal_points(&component);

        assert!(!segment_enters_component_body(
            WireSegment::new(Point::new(20, 0), Point::new(100, 0)),
            &component,
            &terminals,
        ));
        assert!(segment_enters_component_body(
            WireSegment::new(Point::new(-100, 0), Point::new(20, 0)),
            &component,
            &terminals,
        ));
    }

    #[test]
    fn shove_reroutes_a_selected_wire_around_a_component_body() {
        let mut document = SchematicDocument {
            grid_size: 10,
            ..SchematicDocument::default()
        };
        document.components.push(Component::new(
            1,
            ComponentType::Resistor,
            Point::new(50, 20),
        ));
        document
            .wires
            .push(Wire::segment(2, Point::new(0, 0), Point::new(100, 0)));
        let selected = HashSet::from([2]);
        let empty = HashSet::new();
        let selection = MovementSelection {
            components: &empty,
            wires: &selected,
            buses: &empty,
            bus_taps: &empty,
            net_labels: &empty,
            design_notes: &empty,
            documentation_shapes: &empty,
            probes: &empty,
        };

        assert_eq!(
            move_selection_with_mode_resolved(
                &mut document,
                selection,
                Point::new(0, 20),
                MoveSelectionMode::Shove,
                component_terminal_points,
            )
            .map(|impact| impact.changed),
            Ok(true)
        );

        let obstacle = &document.components[0];
        let terminals = component_terminal_points(obstacle);
        assert!(
            document.wires[0]
                .segments()
                .all(|segment| !segment_enters_component_body(segment, obstacle, &terminals))
        );
        assert_eq!(
            document.wires[0].points,
            vec![
                Point::new(0, 20),
                Point::new(0, 10),
                Point::new(100, 10),
                Point::new(100, 20),
            ]
        );
    }

    /// An end moved level with the next corner and onto the run beyond it
    /// stops there; it reaches back to the corner only while something else
    /// still needs the stretch it would give up, and a fold the wire was
    /// drawn with stays.
    #[test]
    fn a_squared_wire_folds_back_only_where_something_needs_the_fold() {
        let p = Point::new;
        let drawn = [p(140, 220), p(200, 220), p(200, 140), p(240, 140)];
        let mut moved = drawn;
        moved[0] = p(200, 200);
        let mut document = SchematicDocument::default();
        let route = |document: &SchematicDocument, original: &[Point], moved: &[Point]| {
            orthogonal_route_for_corresponding_points(document, 1, original, moved)
                .expect("a square route")
                .0
        };

        assert_eq!(
            route(&document, &drawn, &moved),
            vec![p(200, 200), p(200, 140), p(240, 140)]
        );

        document
            .wires
            .push(Wire::segment(2, p(200, 210), p(260, 210)));
        assert_eq!(
            route(&document, &drawn, &moved),
            vec![p(200, 200), p(200, 220), p(200, 140), p(240, 140)],
            "a wire ends on the stretch below the end"
        );

        document.wires[0] = Wire::segment(2, p(200, 100), p(200, 260));
        assert_eq!(
            route(&document, &drawn, &moved),
            vec![p(200, 200), p(200, 140), p(240, 140)],
            "another wire runs the whole stretch and carries what is on it"
        );

        let folded = [p(0, 0), p(40, 0), p(20, 0), p(20, 40)];
        let mut moved = folded;
        moved[3] = p(30, 40);
        assert_eq!(
            route(&SchematicDocument::default(), &folded, &moved)[..3],
            folded[..3],
            "a fold the wire was drawn with stays"
        );
    }

    /// A corner on a pin, carried past the run beyond it, would send the
    /// wire straight back from the pin, and the stretch to the pin cannot
    /// simply come out. The run that arrives there turns its corner the
    /// other way round instead and comes in from the far side.
    #[test]
    fn a_carried_corner_on_a_pin_is_laid_without_a_fold() {
        let p = Point::new;
        let drawn = [p(200, 140), p(120, 140), p(120, 180), p(40, 180)];
        let mut moved = drawn;
        moved[2] = p(140, 260);
        let mut document = SchematicDocument::default();
        document
            .components
            .push(Component::new(2, ComponentType::Resistor, p(160, 260)));
        let (route, point_indices) =
            orthogonal_route_for_corresponding_points(&document, 1, &drawn, &moved)
                .expect("a square route");
        assert_eq!(
            route,
            vec![
                p(200, 140),
                p(140, 140),
                p(140, 260),
                p(40, 260),
                p(40, 180)
            ]
        );
        assert_eq!(point_indices, vec![0, 1, 2, 4]);
    }
}
