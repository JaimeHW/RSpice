//! Component placement, committed orientation edits, and terminal geometry.

use super::{
    attachment::{self, Anchor, Attachable, Conductor, MovingGeometry, Scene},
    clipboard::ClipboardData,
    component::{Component, LibraryCellInstance},
    component_type::ComponentType,
    document::SchematicDocument,
    documentation_shape::DocumentationShapeGeometry,
    identity::SchematicIdentity,
    moved_pins::{MovedPin, MovedPins},
    movement::{
        DragBaseline, DragBaselineRecords, DragRubberBand, MovementSelection, lay_stretched_wires,
        offset_point,
    },
    net_label::{NetLabel, NetLabelDrawing, NetLabelKind, NetLabelSide, SupplyDirection},
    rotation::Rotation,
    selection::Selection,
    wire::WireSegment,
};
use crate::properties::component::place_model;
use rspice_design_model::Point;

/// Placement geometry supplied by the caller's current tool or command.
#[derive(Debug, Clone, Copy)]
pub struct ComponentPlacement {
    pub position: Point,
    pub rotation: Rotation,
    pub mirror_h: bool,
}

/// Model card, its source where it names one, and optional symbol skin for a
/// matched native-device placement.
#[derive(Debug, Clone, Copy)]
pub struct ComponentModelOverride<'a> {
    pub model: &'a str,
    pub symbol_variant: Option<&'a str>,
    pub library: Option<&'a str>,
}

/// A turn or flip of the whole selection about one pivot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionTransform {
    RotateClockwise,
    RotateCounterClockwise,
    /// Flip left to right, about a vertical axis.
    MirrorHorizontal,
    /// Flip top to bottom, about a horizontal axis.
    MirrorVertical,
}

pub fn add_component(
    document: &mut SchematicDocument,
    identity: &mut SchematicIdentity,
    kind: ComponentType,
    placement: ComponentPlacement,
    model_override: Option<ComponentModelOverride<'_>>,
) -> u64 {
    let id = identity.allocate(document);
    let name = identity.generate_name(document, kind);
    let mut component = Component::new(id, kind, placement.position);
    component.name = name;
    component.rotation = placement.rotation;
    component.mirror_h = placement.mirror_h;

    // Set default values
    component.value = kind.default_value().to_string();

    // A port's value IS its interface name — every placement gets a
    // fresh one so two new ports never silently short their nets.
    if kind == ComponentType::Port {
        component.value = next_port_name(document);
    }

    if let Some(model) = model_override {
        component.symbol_variant = model.symbol_variant.map(str::to_owned);
        // A row of the shelf that places another drawing names no model.
        if model.model != kind.default_value() {
            place_model(&mut component, model.model);
            if let Some(library) = model.library {
                component.params = crate::parameters::set_parameter_value(
                    &component.params,
                    "model_library",
                    library,
                )
                .expect("the parameter's name is valid");
            }
        }
    }
    if component.value == kind.default_value() && component.params.is_empty() {
        kind.default_params().clone_into(&mut component.params);
    }

    document.components.push(component);
    id
}

/// First unused `p<N>` port name in this schematic.
fn next_port_name(document: &SchematicDocument) -> String {
    let taken: std::collections::HashSet<String> = document
        .components
        .iter()
        .filter(|c| c.kind == ComponentType::Port)
        .map(|c| c.value.trim().to_ascii_lowercase())
        .collect();
    (1..)
        .map(|n| format!("p{n}"))
        .find(|candidate| !taken.contains(candidate))
        .expect("unbounded name space")
}

pub fn add_library_cell_component(
    document: &mut SchematicDocument,
    identity: &mut SchematicIdentity,
    placement: ComponentPlacement,
    library_cell: LibraryCellInstance,
) -> u64 {
    let id = identity.allocate(document);
    let preferred_prefix = library_cell.effective_reference_prefix();
    let name = if let Some(prefix) = preferred_prefix {
        next_library_reference_name(&document.components, prefix)
    } else {
        identity.generate_name(document, ComponentType::CellInstance)
    };
    let mut component = Component::new(id, ComponentType::CellInstance, placement.position);
    component.name = name;
    component.rotation = placement.rotation;
    component.mirror_h = placement.mirror_h;
    component.value = super::functional_catalog::placement_value(&library_cell);
    let mut component = component.with_library_cell(library_cell);
    super::redrawn_pins::draw(&mut component);

    document.components.push(component);
    id
}

/// How a part stands: turned, after its own mirrors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Orientation {
    pub rotation: Rotation,
    pub mirror_h: bool,
    pub mirror_v: bool,
}

impl Orientation {
    /// How a new part of `kind` stands on the pointer: as its symbol is
    /// drawn, but a P-channel MOSFET upside down with its gate still to the
    /// left, so that its source is at the top, by the supply it goes to.
    #[must_use]
    pub fn of_a_new(kind: ComponentType) -> Self {
        match kind {
            ComponentType::Pmos | ComponentType::PmosSoi | ComponentType::PVdmos => Self {
                rotation: Rotation::R180,
                mirror_h: true,
                mirror_v: false,
            },
            _ => Self::default(),
        }
    }

    /// The same stand without the top-to-bottom mirror, as the part on the
    /// pointer keeps it: that mirror is a half turn with the other one.
    #[must_use]
    pub fn without_mirror_v(self) -> Self {
        if !self.mirror_v {
            return self;
        }
        Self {
            rotation: self.rotation.combine(Rotation::R180),
            mirror_h: !self.mirror_h,
            mirror_v: false,
        }
    }
}

impl SelectionTransform {
    /// The undo-history name of this edit.
    pub const fn description(self) -> &'static str {
        match self {
            Self::RotateClockwise => "rotate selection",
            Self::RotateCounterClockwise => "rotate selection counter-clockwise",
            Self::MirrorHorizontal => "mirror horizontally",
            Self::MirrorVertical => "mirror vertically",
        }
    }

    /// Where `point` goes when the drawing turns or flips about `pivot`.
    /// Screen y grows downward, so clockwise takes +x to +y, as a part's
    /// `R90` does.
    pub fn apply(self, point: Point, pivot: Point) -> Point {
        let (dx, dy) = (point.x - pivot.x, point.y - pivot.y);
        let (x, y) = match self {
            Self::RotateClockwise => (-dy, dx),
            Self::RotateCounterClockwise => (dy, -dx),
            Self::MirrorHorizontal => (-dx, dy),
            Self::MirrorVertical => (dx, -dy),
        };
        Point::new(pivot.x + x, pivot.y + y)
    }

    /// How a part that stands `from` stands once it is turned or flipped the
    /// same way in world terms, on the sheet and on the pointer alike. A
    /// part's orientation is a rotation applied after its local mirror, and
    /// a world flip reverses the sense of that rotation.
    #[must_use]
    pub fn turned(self, from: Orientation) -> Orientation {
        let negated = |rotation: Rotation| match rotation {
            Rotation::R90 => Rotation::R270,
            Rotation::R270 => Rotation::R90,
            other => other,
        };
        match self {
            Self::RotateClockwise => Orientation {
                rotation: from.rotation.rotate_cw(),
                ..from
            },
            Self::RotateCounterClockwise => Orientation {
                rotation: from.rotation.rotate_ccw(),
                ..from
            },
            Self::MirrorHorizontal => Orientation {
                rotation: negated(from.rotation),
                mirror_h: !from.mirror_h,
                ..from
            },
            Self::MirrorVertical => Orientation {
                rotation: negated(from.rotation),
                mirror_v: !from.mirror_v,
                ..from
            },
        }
    }

    /// Turn or flip a placed part, with what is lettered beside it.
    pub(super) fn orient(self, component: &mut Component) {
        let stands = self.turned(Orientation {
            rotation: component.rotation,
            mirror_h: component.mirror_h,
            mirror_v: component.mirror_v,
        });
        component.rotation = stands.rotation;
        component.mirror_h = stands.mirror_h;
        component.mirror_v = stands.mirror_v;
        // A name or value placed by hand turns with its part, about the
        // part's position, and stays beside the side of the body it was on.
        let turn = |offset: Point| self.apply(offset, Point::origin());
        component.name_label_pos = component.name_label_pos.turned(turn);
        component.value_label_pos = component.value_label_pos.turned(turn);
        for piece in &mut component.value_pieces {
            piece.position = piece.position.turned(turn);
        }
    }
}

/// The selected labels, probes and dots a turn leaves where they stand.
struct HeldInPlace {
    net_labels: std::collections::HashSet<u64>,
    probes: std::collections::HashSet<u64>,
    junctions: std::collections::HashSet<Point>,
}

/// The side `label`'s name stands on once the label is turned or flipped
/// about its own point, as KiCad turns a label about its anchor: a quarter
/// turn walks the name round the point, a flip takes it to the other side.
/// A name lettered as another tool's drawing letters it reads upward above
/// or below its point; RSpice's own name stays level there.
fn turned_side(label: &NetLabel, transform: SelectionTransform) -> NetLabelSide {
    use NetLabelSide::{
        Above, Below, BelowLeft, BelowRight, Left, Right, RisingAbove, RisingBelow, RisingBeside,
    };
    let upward = label.drawing != NetLabelDrawing::Native;
    let (up, down) = if upward {
        (RisingAbove, RisingBelow)
    } else {
        (Above, Below)
    };
    let side = label.side;
    match (transform, side) {
        (SelectionTransform::RotateClockwise, Right | BelowRight) => down,
        (SelectionTransform::RotateClockwise, Below | RisingBelow) => Left,
        (SelectionTransform::RotateClockwise, Left | BelowLeft | RisingBeside) => up,
        (SelectionTransform::RotateClockwise, Above | RisingAbove) => Right,
        (SelectionTransform::RotateCounterClockwise, Right | BelowRight) => up,
        (SelectionTransform::RotateCounterClockwise, Above | RisingAbove) => Left,
        (SelectionTransform::RotateCounterClockwise, Left | BelowLeft | RisingBeside) => down,
        (SelectionTransform::RotateCounterClockwise, Below | RisingBelow) => Right,
        (SelectionTransform::MirrorHorizontal, Right) => Left,
        (SelectionTransform::MirrorHorizontal, BelowRight) => BelowLeft,
        (SelectionTransform::MirrorHorizontal, BelowLeft) => BelowRight,
        (SelectionTransform::MirrorHorizontal, Left | RisingBeside) => Right,
        (SelectionTransform::MirrorVertical, Right) => BelowRight,
        (SelectionTransform::MirrorVertical, BelowRight) => Right,
        (SelectionTransform::MirrorVertical, Left) => BelowLeft,
        (SelectionTransform::MirrorVertical, BelowLeft) => Left,
        (SelectionTransform::MirrorVertical, Above) => Below,
        (SelectionTransform::MirrorVertical, Below) => Above,
        (SelectionTransform::MirrorVertical, RisingAbove) => RisingBelow,
        (SelectionTransform::MirrorVertical, RisingBelow) => RisingAbove,
        (SelectionTransform::MirrorHorizontal, Above | Below | RisingAbove | RisingBelow)
        | (SelectionTransform::MirrorVertical, RisingBeside) => side,
    }
}

/// `kind` turned or flipped with its label: a supply symbol turns as every
/// symbol does, a quarter turn turning it and a flip across its stem
/// turning it end for end; any other kind is unchanged.
fn turned_kind(kind: NetLabelKind, transform: SelectionTransform) -> NetLabelKind {
    let NetLabelKind::Supply { glyph, rotation } = kind else {
        return kind;
    };
    let vertical = SupplyDirection::of(glyph, rotation).is_vertical();
    let rotation = match transform {
        SelectionTransform::RotateClockwise => rotation.rotate_cw(),
        SelectionTransform::RotateCounterClockwise => rotation.rotate_ccw(),
        SelectionTransform::MirrorHorizontal if !vertical => rotation.combine(Rotation::R180),
        SelectionTransform::MirrorVertical if vertical => rotation.combine(Rotation::R180),
        SelectionTransform::MirrorHorizontal | SelectionTransform::MirrorVertical => rotation,
    };
    NetLabelKind::Supply { glyph, rotation }
}

/// A turn of a selection and the way it is moved in the same step.
#[derive(Debug, Clone, Copy)]
pub struct SelectionTurn<'a> {
    /// The turns and flips, in the order they are made.
    pub turns: &'a [SelectionTransform],
    /// What they are made about, where the selection stands now.
    pub pivot: Point,
    /// How far it then moves.
    pub travel: Point,
}

impl SelectionTurn<'_> {
    fn apply(&self, point: Point) -> Point {
        let turned = self
            .turns
            .iter()
            .fold(point, |point, turn| turn.apply(point, self.pivot));
        Point::new(
            turned.x.saturating_add(self.travel.x),
            turned.y.saturating_add(self.travel.y),
        )
    }
}

/// Turn or flip everything `selection` holds about a pivot as one rigid body:
/// parts (position and orientation), wires, buses, junctions, bus taps, net
/// labels, notes, shapes and probes. A wire left out of the selection that
/// ends on something that moved follows it, rerouted with square corners
/// where it was square; one that cannot be rerouted that way follows in a
/// straight line. A label, probe, tap end or dot left out of the selection
/// that sits on a turned pin, wire or bus turns with it; a selected label,
/// probe or dot on a pin or conductor the turn leaves in place stays on it,
/// a label's name turning about its point.
///
/// Where a turned part has a pin where another of its pins stood, as a
/// flipped diode has both, the two trade places: what was connected to the
/// one stays where it is and is connected to the other. Returns where the
/// pins went, or `None` when the selection holds nothing.
pub fn transform_selection(
    document: &mut SchematicDocument,
    selection: &Selection,
    turn: SelectionTurn<'_>,
    mut terminal_points_for: impl FnMut(&Component) -> Vec<Point>,
) -> Option<MovedPins> {
    if !selection_has_content(document, selection) {
        return None;
    }
    let before = DragBaselineRecords::of(document);
    let map = |point: Point| turn.apply(point);
    let (attached, hung, held) = {
        let mut points = std::collections::HashSet::new();
        let mut fixed_points = std::collections::HashSet::new();
        for component in &document.components {
            let pins = terminal_points_for(component);
            if selection.has_component(component.id) {
                points.extend(pins);
            } else {
                fixed_points.extend(pins);
            }
        }
        let mut conductors = std::collections::HashSet::new();
        for wire in document
            .wires
            .iter()
            .filter(|wire| selection.has_wire(wire.id))
        {
            points.extend(wire.points.iter().copied());
            conductors.insert(Conductor::Wire(wire.id));
        }
        conductors.extend(
            document
                .buses
                .iter()
                .filter(|bus| selection.has_bus(bus.id))
                .map(|bus| Conductor::Bus(bus.id)),
        );
        let scene = Scene::of(document);
        let moving = MovingGeometry {
            points: &points,
            conductors: &conductors,
            runs: &[],
            carries_vertices: true,
            fixed_points: &fixed_points,
        };
        // A selected label, probe or dot on a pin or conductor the turn
        // leaves in place stays on it: it names or marks what is there.
        let held = HeldInPlace {
            net_labels: document
                .net_labels
                .iter()
                .filter(|label| selection.has_net_label(label.id))
                .filter(|label| attachment::held_in_place(&scene, moving, label.pos))
                .map(|label| label.id)
                .collect(),
            probes: document
                .probes
                .iter()
                .filter(|probe| selection.has_probe(probe.id))
                .filter(|probe| attachment::held_in_place(&scene, moving, probe.position))
                .map(|probe| probe.id)
                .collect(),
            junctions: document
                .junctions
                .iter()
                .filter(|junction| selection.has_junction(junction.pos))
                .filter(|junction| attachment::held_in_place(&scene, moving, junction.pos))
                .map(|junction| junction.pos)
                .collect(),
        };
        let attached = attachment::attached(&scene, moving, |item| match item {
            Attachable::NetLabel(id) => selection.has_net_label(id),
            Attachable::Probe(id) => selection.has_probe(id),
            Attachable::BusTap(id) => selection.has_bus_tap(id),
            Attachable::Junction(pos) => selection.has_junction(pos),
        });
        let wires = document.wires.iter().collect::<Vec<_>>();
        let hung =
            attachment::hung_on_moving_wires(&wires, |id| selection.has_wire(id), &fixed_points);
        (attached, hung, held)
    };
    // Old position to new, for everything an unselected wire can end on: a
    // turned pin, a vertex of a turned wire, and a point along a turned run
    // that an unselected wire ends on.
    let mut carried = std::collections::HashMap::new();
    let mut trading_places = std::collections::HashSet::new();
    let mut moved_pins = MovedPins::default();
    let turned_ends = document
        .wires
        .iter()
        .filter(|wire| selection.has_wire(wire.id))
        .flat_map(|wire| wire.points.iter().copied())
        .collect::<std::collections::HashSet<_>>();
    for component in document
        .components
        .iter_mut()
        .filter(|component| selection.has_component(component.id))
    {
        let stood = terminal_points_for(component);
        for transform in turn.turns {
            transform.orient(component);
        }
        component.pos = map(component.pos);
        let after = terminal_points_for(component);
        // A wire turned with its pin goes where the pin goes.
        let trades = if stood.iter().any(|pin| turned_ends.contains(pin)) {
            std::collections::HashMap::new()
        } else {
            pins_trading_places(&stood, &after, turn.travel)
        };
        let mut pins = Vec::with_capacity(after.len());
        for (pin, (&from, &to)) in stood.iter().zip(&after).enumerate() {
            let to = match trades.get(&pin) {
                Some(&other) => {
                    trading_places.insert(from);
                    after[other]
                }
                None => to,
            };
            carried.entry(from).or_insert(to);
            pins.push(MovedPin {
                before: Some(from),
                after: Some(to),
            });
        }
        moved_pins.insert(component.id, pins);
    }
    for point in hung {
        carried.entry(point).or_insert_with(|| map(point));
    }
    for junction in document.junctions.iter_mut().filter(|junction| {
        selection.has_junction(junction.pos) && !held.junctions.contains(&junction.pos)
    }) {
        junction.pos = map(junction.pos);
    }
    for wire in document
        .wires
        .iter_mut()
        .filter(|wire| selection.has_wire(wire.id))
    {
        for point in &mut wire.points {
            carried.entry(*point).or_insert_with(|| map(*point));
            *point = map(*point);
        }
    }
    for bus in document
        .buses
        .iter_mut()
        .filter(|bus| selection.has_bus(bus.id))
    {
        for point in &mut bus.points {
            *point = map(*point);
        }
    }
    for tap in document
        .bus_taps
        .iter_mut()
        .filter(|tap| selection.has_bus_tap(tap.id))
    {
        tap.bus_point = map(tap.bus_point);
        tap.connection_point = map(tap.connection_point);
    }
    for label in document
        .net_labels
        .iter_mut()
        .filter(|label| selection.has_net_label(label.id))
    {
        let held = held.net_labels.contains(&label.id);
        for transform in turn.turns {
            if held {
                label.side = turned_side(label, *transform);
            }
            label.kind = turned_kind(label.kind, *transform);
        }
        if !held {
            label.pos = map(label.pos);
        }
    }
    for note in document
        .design_notes
        .iter_mut()
        .filter(|note| selection.has_design_note(note.id))
    {
        let to = map(note.pos);
        note.translate(to - note.pos);
    }
    for shape in document
        .documentation_shapes
        .iter_mut()
        .filter(|shape| selection.has_documentation_shape(shape.id))
    {
        map_shape_points(&mut shape.geometry, map);
    }
    for probe in document
        .probes
        .iter_mut()
        .filter(|probe| selection.has_probe(probe.id) && !held.probes.contains(&probe.id))
    {
        probe.position = map(probe.position);
    }

    // What sits on a pin that traded places stays with the place.
    attached.carry(document, |anchor, point| match anchor {
        Anchor::Point(from) => carried.get(&from).copied().unwrap_or_else(|| map(point)),
        Anchor::Conductor(_) => map(point),
    });
    // A supply symbol carried on a turned pin or wire turns with it.
    for label in &mut document.net_labels {
        let turns = match attached.net_labels.get(&label.id) {
            Some(Anchor::Point(from)) => !trading_places.contains(from),
            Some(Anchor::Conductor(_)) => true,
            None => false,
        };
        if turns {
            for transform in turn.turns {
                label.kind = turned_kind(label.kind, *transform);
            }
        }
    }

    carried.retain(|from, to| from != to);
    let relaid = follow_with_unselected_wires(
        document,
        before.baseline(),
        selection,
        &moved_pins,
        &carried,
        &mut terminal_points_for,
    );
    let relaid = relaid
        .iter()
        .map(|(id, points)| (*id, points.as_slice()))
        .collect::<Vec<_>>();
    attachment::settle_on_relaid_wires(document, &relaid, |item| match item {
        Attachable::NetLabel(id) => {
            selection.has_net_label(id) || attached.net_labels.contains_key(&id)
        }
        Attachable::Probe(id) => selection.has_probe(id) || attached.probes.contains_key(&id),
        Attachable::BusTap(_) | Attachable::Junction(_) => true,
    });
    Some(moved_pins)
}

/// The pins of a part turned from `stood` to `after` that took each other's
/// places, each with the one now where it was; `travel` is how far the part
/// was carried as well. Only pins that change places among themselves do:
/// one that took the place of a pin gone elsewhere keeps its own wires.
fn pins_trading_places(
    stood: &[Point],
    after: &[Point],
    travel: Point,
) -> std::collections::HashMap<usize, usize> {
    let mut takers = stood
        .iter()
        .enumerate()
        .filter_map(|(pin, from)| {
            let place = offset_point(*from, travel);
            let other = after.iter().position(|to| *to == place)?;
            Some((pin, other))
        })
        .collect::<std::collections::HashMap<_, _>>();
    loop {
        let all = takers.len();
        let pins = takers
            .keys()
            .copied()
            .collect::<std::collections::HashSet<_>>();
        takers.retain(|_, other| pins.contains(other));
        if takers.len() == all {
            break;
        }
    }
    takers.retain(|pin, other| pin != other);
    takers
}

/// Turn or flip a copy about its own origin as one rigid body, the way
/// [`transform_selection`] turns a selection whose every object is selected:
/// a copy floating under the pointer is turned before it lands, so nothing
/// on the drawing follows it.
pub fn transform_clipboard(clipboard: &mut ClipboardData, transform: SelectionTransform) {
    let pivot = clipboard.origin;
    let map = |point: Point| transform.apply(point, pivot);
    for component in &mut clipboard.components {
        transform.orient(component);
        component.pos = map(component.pos);
    }
    let conductor_points = clipboard
        .wires
        .iter_mut()
        .flat_map(|wire| wire.points.iter_mut())
        .chain(clipboard.junctions.iter_mut())
        .chain(
            clipboard
                .buses
                .iter_mut()
                .flat_map(|bus| bus.points.iter_mut()),
        );
    for point in conductor_points {
        *point = map(*point);
    }
    for tap in &mut clipboard.bus_taps {
        tap.bus_point = map(tap.bus_point);
        tap.connection_point = map(tap.connection_point);
    }
    for label in &mut clipboard.net_labels {
        label.pos = map(label.pos);
        label.kind = turned_kind(label.kind, transform);
    }
    for note in &mut clipboard.design_notes {
        let to = map(note.pos);
        note.translate(to - note.pos);
    }
    for shape in &mut clipboard.documentation_shapes {
        map_shape_points(&mut shape.geometry, map);
    }
    for probe in &mut clipboard.probes {
        probe.position = map(probe.position);
    }
}

fn selection_has_content(document: &SchematicDocument, selection: &Selection) -> bool {
    document
        .components
        .iter()
        .any(|component| selection.has_component(component.id))
        || document
            .wires
            .iter()
            .any(|wire| selection.has_wire(wire.id))
        || document
            .bus_taps
            .iter()
            .any(|tap| selection.has_bus_tap(tap.id))
        || document
            .net_labels
            .iter()
            .any(|label| selection.has_net_label(label.id))
        || document
            .design_notes
            .iter()
            .any(|note| selection.has_design_note(note.id))
        || document
            .documentation_shapes
            .iter()
            .any(|shape| selection.has_documentation_shape(shape.id))
        || document
            .probes
            .iter()
            .any(|probe| selection.has_probe(probe.id))
        || document.buses.iter().any(|bus| selection.has_bus(bus.id))
}

fn map_shape_points(geometry: &mut DocumentationShapeGeometry, map: impl Fn(Point) -> Point) {
    let points: Vec<&mut Point> = match geometry {
        DocumentationShapeGeometry::Rectangle { first, opposite } => vec![first, opposite],
        DocumentationShapeGeometry::Line { start, end } => vec![start, end],
        DocumentationShapeGeometry::Polygon { points } => points.iter_mut().collect(),
        DocumentationShapeGeometry::Arc {
            start,
            through,
            end,
        } => vec![start, through, end],
    };
    for point in points {
        *point = map(*point);
    }
}

/// Lay every wire left out of the selection with a vertex in `carried` again,
/// as Move lays it. A leg at the end of an unselected wire that a turned wire
/// lies along comes off ([`retract_legs_along`]). Returns each wire it laid
/// again with the vertices it had.
fn follow_with_unselected_wires(
    document: &mut SchematicDocument,
    baseline: DragBaseline<'_>,
    selection: &Selection,
    moved_pins: &MovedPins,
    carried: &std::collections::HashMap<Point, Point>,
    terminal_points_for: &mut impl FnMut(&Component) -> Vec<Point>,
) -> Vec<(u64, Vec<Point>)> {
    let mut laid = lay_stretched_wires(
        document,
        baseline,
        MovementSelection {
            components: &selection.components,
            wires: &selection.wires,
            buses: &selection.buses,
            bus_taps: &selection.bus_taps,
            net_labels: &selection.net_labels,
            design_notes: &selection.design_notes,
            documentation_shapes: &selection.documentation_shapes,
            probes: &selection.probes,
        },
        moved_pins,
        carried,
        DragRubberBand::Orthogonal,
        terminal_points_for,
    )
    .into_iter()
    .collect::<std::collections::HashMap<_, _>>();
    let turned_runs: Vec<WireSegment> = document
        .wires
        .iter()
        .filter(|wire| selection.has_wire(wire.id))
        .flat_map(|wire| wire.segments())
        .collect();
    let pins = document
        .components
        .iter()
        .flat_map(terminal_points_for)
        .collect::<std::collections::HashSet<_>>();
    let mut relaid = Vec::new();
    for index in 0..document.wires.len() {
        let wire = &document.wires[index];
        if selection.has_wire(wire.id) {
            continue;
        }
        let wire_id = wire.id;
        // A wire nothing moved is laid again only where a turned wire came
        // to lie along its end.
        let mut route = laid.remove(&wire_id).unwrap_or_else(|| wire.points.clone());
        let kept = retract_legs_along(&route, &turned_runs, |end| pins.contains(&end));
        route.truncate(kept.end);
        route.drain(..kept.start);
        if route == document.wires[index].points {
            continue;
        }
        relaid.push((wire_id, document.wires[index].points.clone()));
        document.wires[index].points = route;
    }
    relaid
}

/// The vertices of `route`, an unselected wire after a turn, left once each
/// leg at either end lying along one of `runs`, the turned wires' runs,
/// comes off, until a leg leaves them or one leg is left: a wire whose end
/// swung round onto a turned wire's far end would otherwise come back along
/// it to its own run, and a turned wire can come to lie along a wire that
/// ends on it; either way two wires would lie on each other. The end then
/// meets the turned wire where the wire leaves it. An end a pin holds
/// (`pinned`) stays.
fn retract_legs_along(
    route: &[Point],
    runs: &[WireSegment],
    pinned: impl Fn(Point) -> bool,
) -> std::ops::Range<usize> {
    let along = |from: Point, to: Point| {
        runs.iter()
            .any(|run| run.contains_point(from) && run.contains_point(to))
    };
    let mut end = route.len();
    while end > 2 && along(route[end - 1], route[end - 2]) && !pinned(route[end - 1]) {
        end -= 1;
    }
    let mut start = 0;
    while end - start > 2 && along(route[start], route[start + 1]) && !pinned(route[start]) {
        start += 1;
    }
    start..end
}

/// The names the deck writes every loop probe drawn on this sheet under, which
/// are the voltage sources `.STB` can name: a probe drawn `LOOP1` is `VLOOP1`.
///
/// This reads one drawing, not an elaborated circuit. A probe placed inside
/// a cell is absent from the drawings that place the cell: the deck knows it
/// by its flattened path, `x1.VLOOP1`, which a reader of a whole design
/// writes from the instance and the name here.
pub fn placed_loop_probe_names(document: &SchematicDocument) -> Vec<String> {
    let mut names: Vec<String> = document
        .components
        .iter()
        .filter(|component| {
            matches!(
                component.kind,
                ComponentType::LoopProbe | ComponentType::DiffLoopProbe
            )
        })
        .map(Component::written_element_name)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_by(|left, right| {
        left.to_ascii_uppercase()
            .cmp(&right.to_ascii_uppercase())
            .then_with(|| left.cmp(right))
    });
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    names
}

/// The placed differential loop probes' names, a subset of
/// [`placed_loop_probe_names`]: the probes a stability run measures as a
/// differential or a common-mode loop.
pub fn placed_differential_probe_names(document: &SchematicDocument) -> Vec<String> {
    let mut names: Vec<String> = document
        .components
        .iter()
        .filter(|component| component.kind == ComponentType::DiffLoopProbe)
        .map(Component::written_element_name)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_by_key(|name| name.to_ascii_uppercase());
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    names
}

/// The models the drawing's parts are bound to, by card name, each once:
/// what a DC sweep of a model parameter can step.
pub fn bound_model_names(document: &SchematicDocument) -> Vec<String> {
    let mut names: Vec<String> = document
        .components
        .iter()
        .filter_map(crate::schematic::component::explicit_component_model)
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_by_key(|name| name.to_ascii_uppercase());
    names.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    names
}

/// The placed loop probe, out of [`placed_loop_probe_names`], that a
/// stability plan's chosen reference names.
///
/// A plan saved while the picker offered drawn names holds `LOOP1` for the
/// probe the deck writes `VLOOP1`. A loop probe is written by the prefix rule
/// alone, so either spelling names one probe. `None` when no placed probe
/// answers to the reference.
pub fn placed_loop_probe<'a>(placed: &'a [String], reference: &str) -> Option<&'a str> {
    let reference = reference.trim();
    let written = rspice_vocabulary::hierarchy_path::written_instance_name(
        ComponentType::LoopProbe.spice_prefix(),
        reference,
    );
    placed
        .iter()
        .find(|name| name.eq_ignore_ascii_case(reference))
        .or_else(|| {
            placed
                .iter()
                .find(|name| name.eq_ignore_ascii_case(&written))
        })
        .map(String::as_str)
}

fn next_library_reference_name(components: &[Component], prefix: &str) -> String {
    let prefix = prefix.trim().to_ascii_uppercase();
    (1_u64..)
        .map(|ordinal| format!("{prefix}{ordinal}"))
        .find(|candidate| {
            components
                .iter()
                .all(|component| !component.name.eq_ignore_ascii_case(candidate))
        })
        .expect("library reference-designator namespace is unbounded")
}

/// Terminal coordinates without an externally resolved symbol.
pub fn legacy_terminal_points(component: &Component) -> Vec<Point> {
    component
        .terminal_positions()
        .into_iter()
        .map(|(_, pos)| pos)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PMOS stood with its drain at the top, so its source was wired away
    /// from the supply without a word.
    #[test]
    fn a_new_p_channel_mosfet_has_its_source_at_the_top() {
        for kind in ComponentType::ALL {
            let stands = Orientation::of_a_new(kind);
            let part = Component::new(1, kind, Point::origin())
                .with_rotation(stands.rotation)
                .with_mirror_h(stands.mirror_h);
            let pins = part.terminal_positions();
            let pin = |name: &str| (pins.iter()).find(|(pin, _)| *pin == name).map(|pin| pin.1);
            let p_channel = matches!(
                kind,
                ComponentType::Pmos | ComponentType::PmosSoi | ComponentType::PVdmos
            );
            if !p_channel {
                assert_eq!(stands, Orientation::default(), "{kind:?}");
                continue;
            }
            let (Some(drain), Some(gate), Some(source)) = (pin("D"), pin("G"), pin("S")) else {
                panic!("{kind:?} has a drain, a gate and a source: {pins:?}");
            };
            assert_eq!((source, drain), (Point::new(20, -40), Point::new(20, 40)));
            assert_eq!(gate, Point::new(-20, 0), "the gate stays to the left");
        }
    }

    /// Every pin of a part lands where the turn or flip takes that same pin,
    /// whatever orientation the part had, so a wire on a pin stays on it and
    /// a drain stays a drain.
    #[test]
    fn a_part_turns_and_flips_with_the_drawing() {
        let pivot = Point::new(30, -20);
        let transforms = [
            SelectionTransform::RotateClockwise,
            SelectionTransform::RotateCounterClockwise,
            SelectionTransform::MirrorHorizontal,
            SelectionTransform::MirrorVertical,
        ];
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for (mirror_h, mirror_v) in [(false, false), (true, false), (false, true)] {
                for transform in transforms {
                    let mut part = Component::new(1, ComponentType::Nmos, Point::new(100, 40));
                    part.rotation = rotation;
                    part.mirror_h = mirror_h;
                    part.mirror_v = mirror_v;
                    let expected: Vec<Point> = legacy_terminal_points(&part)
                        .into_iter()
                        .map(|pin| transform.apply(pin, pivot))
                        .collect();

                    transform.orient(&mut part);
                    part.pos = transform.apply(part.pos, pivot);

                    assert_eq!(
                        legacy_terminal_points(&part),
                        expected,
                        "{transform:?} of a part at {rotation:?}, mirrored {mirror_h}/{mirror_v}"
                    );
                }
            }
        }
    }

    /// A value moved off to the right of a resistor stays on the side of the
    /// body it was moved to as the part turns and flips: below it after a
    /// quarter turn, on the left after a flip, and back where it was after
    /// four quarter turns. The text stays upright throughout.
    #[test]
    fn a_placed_value_turns_and_flips_with_its_part() {
        use super::super::label_layout::{
            INSTANCE_VALUE_WORLD, LayoutRect, TextEdge, instance_text_placement, text_box,
        };
        use super::super::label_position::{InstanceText, LabelPosition};

        let at = Point::new(100, 40);
        let value_box = |part: &Component| -> LayoutRect {
            text_box(
                instance_text_placement(part, None, InstanceText::Value),
                &part.value,
                INSTANCE_VALUE_WORLD,
            )
        };
        let mut part = Component::new(1, ComponentType::Resistor, at).with_name_value("R1", "10k");
        part.value_label_pos = LabelPosition::Placed {
            offset: Point::new(40, 0),
            horizontal: TextEdge::Start,
            vertical: TextEdge::Center,
            upward: false,
            size_percent: 100,
        };
        let placed = part.value_label_pos;
        let right = value_box(&part);
        assert!(right.min.x >= 140.0, "starts right of the body: {right:?}");

        let turn = |part: &mut Component, transform: SelectionTransform| {
            transform.orient(part);
            part.pos = transform.apply(part.pos, at);
        };
        turn(&mut part, SelectionTransform::RotateClockwise);
        let below = value_box(&part);
        assert!(below.min.y >= 80.0, "below the turned body: {below:?}");
        assert!(
            (below.center().x - 100.0).abs() < 0.5,
            "centred under the part: {below:?}"
        );
        assert!(below.width() > below.height(), "still upright: {below:?}");

        for _ in 0..3 {
            turn(&mut part, SelectionTransform::RotateClockwise);
        }
        assert_eq!(
            part.value_label_pos, placed,
            "four quarter turns put it back"
        );

        turn(&mut part, SelectionTransform::MirrorHorizontal);
        let left = value_box(&part);
        assert!(left.max.x <= 60.0, "on the left after a flip: {left:?}");
        turn(&mut part, SelectionTransform::MirrorHorizontal);
        assert_eq!(part.value_label_pos, placed, "a second flip puts it back");
    }
}
