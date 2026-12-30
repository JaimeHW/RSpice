//! Ordered pointer targeting over the visible schematic design.

use super::design_notes::design_note_at;
use super::documentation_shapes::documentation_shape_at;
use super::drawing::{
    bus_tap_at, conductor_width_pt, nearest_bus_hit, nearest_wire_screen_hit, probe_at_screen,
};
use super::instance_text::instance_texts_at;
use super::lod;
use super::net_labels::net_label_at;
use super::snap_resolution::TARGET_ACQUISITION_RADIUS_POINTS;
use super::{design_view::DesignView, symbol_context::SchematicSymbolContext, viewport::Viewport};
use crate::session::selection::SchematicSelectionFilter;
use rspice_design::schematic::{
    component::Component, design_note::DesignNoteRenderContext, wire::Wire,
};
use rspice_design_model::Point;
use rspice_design_model::design_management::SheetTextVariables;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerTarget {
    Component(u64),
    DesignNote(u64),
    DocumentationShape(u64),
    Probe(u64),
    NetLabel(u64),
    BusTap(u64),
    Junction(Point),
    Bus(u64),
    Wire(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerHit {
    pub grid: Point,
    pub schematic: Point,
}

impl PointerHit {
    pub const fn new(grid: Point, schematic: Point) -> Self {
        Self { grid, schematic }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PointerQuery {
    pub hit: PointerHit,
    pub radius: i32,
    pub position: egui::Pos2,
}

/// What a click at `query` takes: the first of [`pointer_targets_all`].
pub fn pointer_target(
    view: &DesignView<'_>,
    query: PointerQuery,
    filter: SchematicSelectionFilter,
    symbol_context: &SchematicSymbolContext,
    ctx: &egui::Context,
    viewport: &Viewport,
    sheet_variables: impl FnOnce() -> SheetTextVariables,
) -> Option<PointerTarget> {
    let picks = PickInputs {
        view,
        query,
        filter,
        symbol_context,
        ctx,
        viewport,
    };
    collect_targets(&picks, sheet_variables, false)
        .into_iter()
        .next()
}

/// Every object a click at `query` hits, in pick order: the kinds in the
/// order a plain click tries them, and within a kind topmost (or nearest)
/// first. The first is what [`pointer_target`] takes; the rest are what a
/// click again on the same spot cycles to and what the chooser lists. Each
/// kind reruns the click's own predicate without its earlier hits, so the
/// candidates are exactly what the click tests hit.
pub fn pointer_targets_all(
    view: &DesignView<'_>,
    query: PointerQuery,
    filter: SchematicSelectionFilter,
    symbol_context: &SchematicSymbolContext,
    ctx: &egui::Context,
    viewport: &Viewport,
    sheet_variables: impl FnOnce() -> SheetTextVariables,
) -> Vec<PointerTarget> {
    let picks = PickInputs {
        view,
        query,
        filter,
        symbol_context,
        ctx,
        viewport,
    };
    collect_targets(&picks, sheet_variables, true)
}

struct PickInputs<'a, 'v> {
    view: &'a DesignView<'v>,
    query: PointerQuery,
    filter: SchematicSelectionFilter,
    symbol_context: &'a SchematicSymbolContext,
    ctx: &'a egui::Context,
    viewport: &'a Viewport,
}

/// The ids `first` finds in `items`: its first hit, then, when `all`, each
/// next hit with the earlier ones removed.
fn hits<T: Clone>(
    items: &[T],
    all: bool,
    id: impl Fn(&T) -> u64,
    mut first: impl FnMut(&[T]) -> Option<u64>,
) -> Vec<u64> {
    let Some(hit) = first(items) else {
        return Vec::new();
    };
    let mut found = vec![hit];
    if all {
        let mut rest: Vec<T> = items
            .iter()
            .filter(|item| id(item) != hit)
            .cloned()
            .collect();
        while let Some(hit) = first(&rest) {
            found.push(hit);
            rest.retain(|item| id(item) != hit);
        }
    }
    found
}

fn collect_targets(
    picks: &PickInputs<'_, '_>,
    sheet_variables: impl FnOnce() -> SheetTextVariables,
    all: bool,
) -> Vec<PointerTarget> {
    let PickInputs {
        view,
        query,
        filter,
        symbol_context,
        ctx,
        viewport,
    } = *picks;
    let PointerQuery {
        hit,
        radius: hit_radius,
        position: pointer_pos,
    } = query;
    let mut targets = Vec::new();
    let settled = |targets: &Vec<PointerTarget>| !all && !targets.is_empty();
    if filter.annotations {
        let probes = view.objects_on_active_sheet(&view.document.probes, |item| item.id);
        targets.extend(
            hits(
                probes.as_ref(),
                all,
                |item| item.id,
                |rest| probe_at_screen(viewport, rest, pointer_pos),
            )
            .into_iter()
            .map(PointerTarget::Probe),
        );
        if settled(&targets) {
            return targets;
        }
        let notes = view.visible_design_notes();
        let variables = sheet_variables();
        let context = DesignNoteRenderContext::for_document(view.document, &variables);
        targets.extend(
            hits(
                notes.as_ref(),
                all,
                |item| item.id,
                |rest| design_note_at(ctx, viewport, rest, &context, pointer_pos),
            )
            .into_iter()
            .map(PointerTarget::DesignNote),
        );
        if settled(&targets) {
            return targets;
        }
    }
    if filter.labels {
        let labels = view.objects_on_active_sheet(&view.document.net_labels, |item| item.id);
        targets.extend(
            hits(
                labels.as_ref(),
                all,
                |item| item.id,
                |rest| net_label_at(ctx, viewport, rest, pointer_pos),
            )
            .into_iter()
            .map(PointerTarget::NetLabel),
        );
        if settled(&targets) {
            return targets;
        }
    }
    if filter.instances {
        // Borrowed: a hover frame picks over every instance on the sheet,
        // and copying them was a third of the pick's cost.
        let components = view.visible_objects(&view.document.components, |item| item.id);
        // The part drawn under the pointer takes the click, and beside it a
        // part's pin end or outline within a few points, where no wire is
        // nearer: the pointer rounded to the grid stands on a pin all along
        // a wire one grid step long. A part's name
        // and value are the part's own and take it where no part is drawn,
        // so a neighbour's long value lettered across a part never takes a
        // click meant for that part.
        let wire_distance = filter
            .wires
            .then(|| nearest_wire_distance(view, viewport, pointer_pos, part_reach(ctx)))
            .flatten();
        let mut parts: Vec<u64> = hits(
            &components,
            all,
            |item| item.id,
            |rest| part_at_screen(picks, rest, wire_distance),
        );
        if parts.is_empty() || all {
            for text in instance_texts_at(
                view,
                &components,
                symbol_context,
                viewport,
                ctx.pixels_per_point(),
                pointer_pos,
                all,
            ) {
                if !parts.contains(&text.component) {
                    parts.push(text.component);
                }
            }
        }
        targets.extend(parts.into_iter().map(PointerTarget::Component));
        if settled(&targets) {
            return targets;
        }
    }
    if filter.wires {
        let taps = view.objects_on_active_sheet(&view.document.bus_taps, |item| item.id);
        targets.extend(
            hits(
                taps.as_ref(),
                all,
                |item| item.id,
                |rest| bus_tap_at(rest, hit.schematic, hit_radius),
            )
            .into_iter()
            .map(PointerTarget::BusTap),
        );
        if settled(&targets) {
            return targets;
        }
        let slop = pick_slop(ctx);
        let junctions = junctions_at_screen(view, viewport, pointer_pos, slop);
        let junctions = if all {
            &junctions[..]
        } else {
            &junctions[..junctions.len().min(1)]
        };
        targets.extend(junctions.iter().copied().map(PointerTarget::Junction));
        if settled(&targets) {
            return targets;
        }
        let buses = view.objects_on_active_sheet(&view.document.buses, |item| item.id);
        targets.extend(
            hits(
                buses.as_ref(),
                all,
                |item| item.id,
                |rest| nearest_bus_hit(rest, hit.schematic, hit_radius).map(|hit| hit.bus_id),
            )
            .into_iter()
            .map(PointerTarget::Bus),
        );
        if settled(&targets) {
            return targets;
        }
        targets.extend(
            wires_at_screen(view, viewport, pointer_pos, slop, all)
                .into_iter()
                .map(PointerTarget::Wire),
        );
        if settled(&targets) {
            return targets;
        }
    }
    if filter.annotations {
        let shapes =
            view.objects_on_active_sheet(&view.document.documentation_shapes, |item| item.id);
        targets.extend(
            hits(
                shapes.as_ref(),
                all,
                |item| item.id,
                |rest| documentation_shape_at(viewport, rest, pointer_pos),
            )
            .into_iter()
            .map(PointerTarget::DocumentationShape),
        );
    }
    targets
}

/// How far outside a wire or a junction dot a click still takes it, in
/// points: a mouse is precise, a finger is not.
pub const MOUSE_PICK_SLOP: f32 = 2.5;
pub const TOUCH_PICK_SLOP: f32 = 12.0;

/// Whether the canvas is being driven by touch: the shell is laid out for a
/// finger, or the last pointer input was a touch. The latch holds until a
/// mouse moves with no touch and no button down.
pub fn canvas_touch_mode(ctx: &egui::Context) -> bool {
    let id = egui::Id::new("rspice.schematic.canvas_touch_latch");
    let (touched, hovered_by_mouse) = ctx.input(|input| {
        let touched = input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::Touch { .. }));
        let moved = input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::PointerMoved(_)));
        (touched, moved && !touched && !input.pointer.any_down())
    });
    let latched = ctx.data_mut(|data| {
        let latch = data.get_temp_mut_or_default::<bool>(id);
        if touched {
            *latch = true;
        } else if hovered_by_mouse {
            *latch = false;
        }
        *latch
    });
    latched || rspice_ui_kit::tokens::Tokens::get(ctx).touch
}

/// The pick slop for the current input, in points.
pub fn pick_slop(ctx: &egui::Context) -> f32 {
    if canvas_touch_mode(ctx) {
        TOUCH_PICK_SLOP
    } else {
        MOUSE_PICK_SLOP
    }
}

/// How far from a part's pin end a click still takes the part, in points.
fn part_reach(ctx: &egui::Context) -> f32 {
    TARGET_ACQUISITION_RADIUS_POINTS.max(pick_slop(ctx))
}

/// The topmost of `parts` drawn under the pointer, else the one whose pin
/// end or outline is nearest within reach. A wire nearer than that, at
/// `wire_distance` points, is what the pointer is on.
fn part_at_screen(
    picks: &PickInputs<'_, '_>,
    parts: &[&Component],
    wire_distance: Option<f32>,
) -> Option<u64> {
    let PickInputs {
        query,
        symbol_context,
        ctx,
        viewport,
        ..
    } = *picks;
    let at = query.hit.schematic;
    let topmost = || parts.iter().rev();
    if let Some(part) = topmost().find(|part| symbol_context.component_stands_at(part, at)) {
        return Some(part.id);
    }
    let from = |point: Point| viewport.schematic_to_screen(point).distance(query.position);
    let (reach, slop) = (part_reach(ctx), pick_slop(ctx));
    let mut nearest: Option<(f32, u64)> = None;
    for part in topmost() {
        let pins = symbol_context.terminal_points(part).into_iter().map(from);
        let pin = pins.filter(|distance| *distance <= reach).reduce(f32::min);
        let (min, max) = symbol_context.component_bounds(part);
        let edge = Point::new(at.x.clamp(min.x, max.x), at.y.clamp(min.y, max.y));
        let outline = (from(edge) <= slop && symbol_context.component_stands_at(part, edge))
            .then(|| from(edge));
        let Some(distance) = pin.into_iter().chain(outline).reduce(f32::min) else {
            continue;
        };
        if nearest.is_none_or(|(held, _)| distance < held) {
            nearest = Some((distance, part.id));
        }
    }
    nearest
        .filter(|(distance, _)| wire_distance.is_none_or(|wire| *distance <= wire))
        .map(|(_, id)| id)
}

/// How far the nearest visible wire's line is from the pointer, in points,
/// where one lies within `reach`.
fn nearest_wire_distance(
    view: &DesignView<'_>,
    viewport: &Viewport,
    pointer: egui::Pos2,
    reach: f32,
) -> Option<f32> {
    let candidates = wires_near(view, viewport, pointer, reach);
    nearest_wire_screen_hit(viewport, &candidates, pointer, reach, None)
        .map(|hit| hit.distance_sq.sqrt())
}

/// The visible junctions whose dots, grown by `slop` points, hold the
/// pointer, nearest first.
fn junctions_at_screen(
    view: &DesignView<'_>,
    viewport: &Viewport,
    pointer: egui::Pos2,
    slop: f32,
) -> Vec<Point> {
    let wire = conductor_width_pt(viewport.zoom, 1.0, lod::Emphasis::Plain);
    let reach = lod::junction_radius_pt(viewport.zoom, wire) + slop;
    let mut hits: Vec<(f32, Point)> = view
        .document
        .junctions
        .iter()
        .filter(|junction| view.object_is_visible(junction.id))
        .map(|junction| {
            let distance = viewport.schematic_to_screen(junction.pos).distance(pointer);
            (distance, junction.pos)
        })
        .filter(|(distance, _)| *distance <= reach)
        .collect();
    hits.sort_by(|left, right| left.0.total_cmp(&right.0));
    hits.into_iter().map(|(_, position)| position).collect()
}

/// The visible wires whose drawn strokes, grown by `slop` points, hold the
/// pointer, nearest first; only the nearest unless `all`.
fn wires_at_screen(
    view: &DesignView<'_>,
    viewport: &Viewport,
    pointer: egui::Pos2,
    slop: f32,
    all: bool,
) -> Vec<u64> {
    let reach = conductor_width_pt(viewport.zoom, 1.0, lod::Emphasis::Plain) * 0.5 + slop;
    let candidates = wires_near(view, viewport, pointer, reach);
    hits(
        &candidates,
        all,
        |wire| wire.id,
        |rest| nearest_wire_screen_hit(viewport, rest, pointer, reach, None).map(|hit| hit.wire_id),
    )
}

/// The visible wires that may pass within `reach` points of the pointer,
/// from the canvas cache's spatial bins when it is fresh.
fn wires_near(
    view: &DesignView<'_>,
    viewport: &Viewport,
    pointer: egui::Pos2,
    reach: f32,
) -> Vec<Wire> {
    let world = super::coordinates::screen_to_schematic(viewport, pointer);
    let margin = reach / viewport.zoom.max(f32::EPSILON) + 1.0;
    match view.canvas_cache {
        Some(cache) => cache
            .wire_indices_in_world_rect(
                world.x as f32 - margin,
                world.y as f32 - margin,
                world.x as f32 + margin,
                world.y as f32 + margin,
            )
            .into_iter()
            .filter_map(|index| view.document.wires.get(index))
            .filter(|wire| view.object_is_visible(wire.id))
            .cloned()
            .collect(),
        None => view
            .objects_on_active_sheet(&view.document.wires, |wire| wire.id)
            .into_owned(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerSelectionEffect {
    None,
    HighlightWire(u64),
}

/// Apply local selection; return any net-highlighting request to the app.
///
/// A click selects and leaves the net highlight alone, so the lit net can be
/// acted on (shown in the netlist, its properties opened) without going out;
/// Escape clears it, and an Alt+click on a wire lights that wire's net
/// instead. KiCad's highlighted net likewise stays until it is cleared.
pub fn select_pointer_target(
    session: &mut crate::session::EditorSession,
    target: Option<PointerTarget>,
    additive: bool,
    alt_held: bool,
) -> PointerSelectionEffect {
    match target {
        Some(PointerTarget::Component(id)) => {
            if additive {
                session.selection.toggle_component(id);
            } else {
                session.selection.clear();
                session.selection.select_component(id);
            }
        }
        Some(PointerTarget::DesignNote(id)) => {
            if additive {
                session.selection.toggle_design_note(id);
            } else {
                session.selection.select_only_design_note(id);
            }
        }
        Some(PointerTarget::DocumentationShape(id)) => {
            if additive {
                session.selection.toggle_documentation_shape(id);
            } else {
                session.selection.select_only_documentation_shape(id);
            }
        }
        Some(PointerTarget::Probe(id)) => {
            if additive {
                session.selection.toggle_probe(id);
            } else {
                session.selection.select_only_probe(id);
            }
        }
        Some(PointerTarget::NetLabel(id)) => {
            if additive {
                session.selection.toggle_net_label(id);
            } else {
                session.selection.select_only_net_label(id);
            }
        }
        Some(PointerTarget::BusTap(id)) => {
            if additive {
                session.selection.toggle_bus_tap(id);
            } else {
                session.selection.select_only_bus_tap(id);
            }
        }
        Some(PointerTarget::Junction(pos)) => {
            if additive {
                if session.selection.has_junction(pos) {
                    session.selection.deselect_junction(pos);
                } else {
                    session.selection.select_junction(pos);
                }
            } else {
                session.selection.select_only_junction(pos);
            }
        }
        Some(PointerTarget::Bus(id)) => {
            if additive {
                session.selection.toggle_bus(id);
            } else {
                session.selection.select_only_bus(id);
            }
        }
        Some(PointerTarget::Wire(id)) => {
            if alt_held {
                session.selection.clear();
                return PointerSelectionEffect::HighlightWire(id);
            } else if additive {
                session.selection.toggle_wire(id);
            } else {
                session.selection.clear();
                session.selection.select_wire(id);
            }
        }
        None if !additive => {
            session.selection.clear();
        }
        None => {}
    }
    PointerSelectionEffect::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::{
        component_type::ComponentType, document::SchematicDocument, net_label::Junction,
    };

    fn view(document: &SchematicDocument) -> DesignView<'_> {
        DesignView {
            document,
            canvas_cache: None,
            sheet_catalog: None,
            parameter_labels: Default::default(),
        }
    }

    fn viewport(zoom: f32) -> Viewport {
        Viewport {
            offset: egui::Pos2::new(100.0, 100.0),
            zoom,
            bounds: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(800.0)),
        }
    }

    /// What a click resolves to, with the grid point the selection query
    /// would hand in: snapped to the 10-wu grid, or the raw point.
    fn click(
        document: &SchematicDocument,
        viewport: &Viewport,
        pointer: egui::Pos2,
        snapped: bool,
    ) -> Option<PointerTarget> {
        let raw = super::super::coordinates::screen_to_schematic(viewport, pointer);
        let grid = if snapped {
            Point::new(
                (raw.x as f32 / 10.0).round() as i32 * 10,
                (raw.y as f32 / 10.0).round() as i32 * 10,
            )
        } else {
            raw
        };
        pointer_target(
            &view(document),
            PointerQuery {
                hit: PointerHit::new(grid, raw),
                radius: (6.0 / viewport.zoom).ceil() as i32,
                position: pointer,
            },
            SchematicSelectionFilter::default(),
            &SchematicSymbolContext::default(),
            &egui::Context::default(),
            viewport,
            SheetTextVariables::default,
        )
    }

    fn wire_document() -> SchematicDocument {
        SchematicDocument {
            wires: vec![Wire::segment(7, Point::new(0, 0), Point::new(200, 0))],
            ..SchematicDocument::default()
        }
    }

    /// A wire is taken within a few points of its stroke at every zoom, and
    /// not from half a grid away: at 800% half a grid is 40 px, and with
    /// snapping off it was half a world unit.
    #[test]
    fn a_wire_is_picked_within_a_screen_radius_at_every_zoom() {
        let document = wire_document();
        let zoomed_in = viewport(8.0);
        let on = zoomed_in.schematic_to_screen(Point::new(100, 0));
        assert_eq!(
            click(&document, &zoomed_in, on + egui::vec2(0.0, 3.0), true),
            Some(PointerTarget::Wire(7))
        );
        assert_eq!(
            click(&document, &zoomed_in, on + egui::vec2(0.0, 30.0), true),
            None,
            "30 px below a wire at 800% is not on it"
        );

        let unsnapped = viewport(1.0);
        let on = unsnapped.schematic_to_screen(Point::new(100, 0));
        assert_eq!(
            click(&document, &unsnapped, on + egui::vec2(0.0, 2.0), false),
            Some(PointerTarget::Wire(7)),
            "2 px off a wire with snapping off is on it"
        );
        let fit = viewport(0.25);
        let on = fit.schematic_to_screen(Point::new(100, 0));
        assert_eq!(
            click(&document, &fit, on + egui::vec2(0.0, 2.5), false),
            Some(PointerTarget::Wire(7))
        );
    }

    /// A junction dot is taken within the pick slop of its drawn edge,
    /// whether or not the pointer rounds to its grid point.
    #[test]
    fn a_junction_is_picked_within_a_screen_radius() {
        let mut document = wire_document();
        document
            .wires
            .push(Wire::segment(8, Point::new(100, 0), Point::new(100, 60)));
        document
            .junctions
            .push(Junction::new(9, Point::new(100, 0)));
        let zoom = viewport(1.0);
        let dot = zoom.schematic_to_screen(Point::new(100, 0));
        assert_eq!(
            click(&document, &zoom, dot + egui::vec2(3.0, 2.0), false),
            Some(PointerTarget::Junction(Point::new(100, 0)))
        );
        let zoomed_in = viewport(8.0);
        let dot = zoomed_in.schematic_to_screen(Point::new(100, 0));
        assert_eq!(
            click(&document, &zoomed_in, dot + egui::vec2(20.0, 30.0), true),
            None,
            "36 px from a junction at 800% does not take it"
        );
    }

    /// Instances paint in document order, so the later of two overlapping
    /// instances is drawn on top, and a click takes it.
    #[test]
    fn overlapping_instances_pick_the_topmost() {
        let document = SchematicDocument {
            components: vec![
                Component::new(1, ComponentType::Resistor, Point::new(0, 0)),
                Component::new(2, ComponentType::Resistor, Point::new(0, 0)),
            ],
            ..Default::default()
        };
        let zoom = viewport(1.0);
        assert_eq!(
            click(
                &document,
                &zoom,
                zoom.schematic_to_screen(Point::new(0, 0)),
                true
            ),
            Some(PointerTarget::Component(2))
        );
    }

    /// A wire one grid step long between two pins is taken on its line, and
    /// so is the last bit of a longer one beside the pin it ends on; a pin's
    /// end and a part's body take the click from there. The pointer's grid
    /// point is a pin's all along such a wire.
    #[test]
    fn a_short_wire_between_two_pins_is_picked() {
        let mut left = Component::new(1, ComponentType::Resistor, Point::new(0, 0));
        let ends = |part: &Component| {
            let mut ends: Vec<Point> = part.terminal_positions().iter().map(|pin| pin.1).collect();
            ends.sort_by_key(|end| (end.x, end.y));
            ends
        };
        if ends(&left)[0].y != ends(&left)[1].y {
            left.rotation = rspice_design::schematic::rotation::Rotation::R90;
        }
        let mut right = left.clone();
        right.id = 2;
        let gap = 10;
        right.pos.x += ends(&left)[1].x - ends(&left)[0].x + gap;
        let (from, to) = (ends(&left)[1], ends(&right)[0]);
        assert_eq!((from.y, to.x - from.x), (to.y, gap));
        let document = SchematicDocument {
            components: vec![left, right],
            wires: vec![Wire::segment(7, from, to)],
            ..SchematicDocument::default()
        };
        for zoom in [1.0, 4.0, 8.0] {
            let viewport = viewport(zoom);
            let along = |units: f32, above: f32| {
                let from = viewport.schematic_to_screen(from);
                from + egui::vec2(units * zoom, -above)
            };
            for units in [3.0, 5.0, 7.0] {
                assert_eq!(
                    click(&document, &viewport, along(units, 0.0), true),
                    Some(PointerTarget::Wire(7)),
                    "{units} units along at {zoom}"
                );
            }
            for (units, part) in [(0.0, 1), (10.0, 2), (-15.0, 1), (25.0, 2)] {
                assert_eq!(
                    click(&document, &viewport, along(units, 0.0), true),
                    Some(PointerTarget::Component(part)),
                    "{units} units along at {zoom}"
                );
            }
        }
        // Beside the outline a part is taken within a few points only.
        let viewport = viewport(8.0);
        let (_, min_y, _, _) = document.components[0].bounding_box();
        let above = |points: f32| {
            let edge = viewport.schematic_to_screen(Point::new(0, min_y));
            click(&document, &viewport, edge - egui::vec2(0.0, points), true)
        };
        assert_eq!(above(2.0), Some(PointerTarget::Component(1)));
        assert_eq!(above(20.0), None);
    }

    /// Every object under a click, in pick order: the stacked instances
    /// topmost first, then the wire beneath them. The first is what the
    /// click takes.
    #[test]
    fn every_hit_lists_in_pick_order_topmost_first() {
        let mut document = SchematicDocument {
            wires: vec![Wire::segment(7, Point::new(-100, 0), Point::new(100, 0))],
            ..SchematicDocument::default()
        };
        document.components = vec![
            Component::new(1, ComponentType::Resistor, Point::new(0, 0)),
            Component::new(2, ComponentType::Resistor, Point::new(0, 0)),
        ];
        let zoom = viewport(1.0);
        let pointer = zoom.schematic_to_screen(Point::new(0, 0));
        let all = pointer_targets_all(
            &view(&document),
            PointerQuery {
                hit: PointerHit::new(Point::new(0, 0), Point::new(0, 0)),
                radius: 6,
                position: pointer,
            },
            SchematicSelectionFilter::default(),
            &SchematicSymbolContext::default(),
            &egui::Context::default(),
            &zoom,
            SheetTextVariables::default,
        );
        assert_eq!(
            all,
            vec![
                PointerTarget::Component(2),
                PointerTarget::Component(1),
                PointerTarget::Wire(7),
            ]
        );
        assert_eq!(click(&document, &zoom, pointer, true), all.first().copied());
    }

    /// On a drawing of two sheets, the instances on the sheet in view are
    /// picked topmost first, and one on the other sheet never is, even
    /// where it lies on top of them.
    #[test]
    fn an_instance_on_another_sheet_is_never_picked() {
        use rspice_design_model::design_management::{SheetCatalog, SheetDefinition};

        let document = SchematicDocument {
            components: (1..=3)
                .map(|id| Component::new(id, ComponentType::Resistor, Point::new(0, 0)))
                .collect(),
            ..Default::default()
        };
        let mut catalog = SheetCatalog::default();
        let mut sheets = Vec::new();
        for page in [1, 2] {
            sheets.push(
                catalog
                    .create_sheet(
                        SheetDefinition {
                            name: format!("Sheet {page}"),
                        },
                        sheets.last().copied(),
                    )
                    .expect("the sheet is created"),
            );
        }
        catalog
            .assign_objects(catalog.revision(), sheets[1], [3])
            .expect("the instance moves to the second sheet");
        catalog
            .set_active(sheets[0])
            .expect("the first sheet opens");
        let view = DesignView {
            sheet_catalog: Some(&catalog),
            ..view(&document)
        };
        let zoom = viewport(1.0);
        let query = PointerQuery {
            hit: PointerHit::new(Point::new(0, 0), Point::new(0, 0)),
            radius: 6,
            position: zoom.schematic_to_screen(Point::new(0, 0)),
        };
        let pick = |all: bool| {
            let ctx = egui::Context::default();
            let symbols = SchematicSymbolContext::default();
            if all {
                pointer_targets_all(
                    &view,
                    query,
                    SchematicSelectionFilter::default(),
                    &symbols,
                    &ctx,
                    &zoom,
                    SheetTextVariables::default,
                )
            } else {
                pointer_target(
                    &view,
                    query,
                    SchematicSelectionFilter::default(),
                    &symbols,
                    &ctx,
                    &zoom,
                    SheetTextVariables::default,
                )
                .into_iter()
                .collect()
            }
        };

        assert_eq!(pick(false), vec![PointerTarget::Component(2)]);
        assert_eq!(
            pick(true),
            vec![PointerTarget::Component(2), PointerTarget::Component(1)]
        );
    }
}
