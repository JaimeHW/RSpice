//! Selection-bound keyboard focus geometry on the active sheet.

use super::super::{
    design_notes::conservative_world_bounds as design_note_world_bounds,
    design_view::DesignView,
    documentation_shapes::world_bounds as documentation_shape_bounds,
    drawing::{ProbeVisualStatus, probe_drawn_bounds},
    net_labels::world_bounds as net_label_world_bounds,
    symbol_context::SchematicSymbolContext,
    viewport::Viewport,
};
use crate::session::selection::SchematicKeyboardFocus;
use egui::{Painter, Rect, Stroke};
use rspice_design::schematic::probe::SchematicProbe;
use rspice_design::schematic::selection::Selection;
use rspice_design_model::Point;

pub fn draw_keyboard_focus(
    painter: &Painter,
    viewport: &Viewport,
    view: &DesignView<'_>,
    selection: &Selection,
    focus: Option<SchematicKeyboardFocus>,
    symbol_context: &SchematicSymbolContext,
    probe_status: &dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
) {
    let Some(focus) = focus else {
        return;
    };
    if !keyboard_focus_matches_selection(view, selection, focus) {
        return;
    }
    let Some((min, max)) = keyboard_focus_bounds(view, symbol_context, focus, probe_status) else {
        return;
    };
    let mut rect = Rect::from_two_pos(
        viewport.schematic_to_screen(min),
        viewport.schematic_to_screen(max),
    )
    .expand(4.0);
    rect = Rect::from_center_size(
        rect.center(),
        egui::vec2(rect.width().max(16.0), rect.height().max(16.0)),
    );
    let palette = rspice_ui_kit::tokens::Tokens::get(painter.ctx()).color;
    painter.rect_stroke(
        rect,
        3.0,
        Stroke::new(3.5, palette.canvas_bg),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.5, palette.accent),
        egui::StrokeKind::Outside,
    );
}

pub fn keyboard_focus_matches_selection(
    view: &DesignView<'_>,
    selection: &Selection,
    focus: SchematicKeyboardFocus,
) -> bool {
    match focus {
        SchematicKeyboardFocus::Component(id) => selection.single_component() == Some(id),
        SchematicKeyboardFocus::Wire(id) => {
            selection.single_wire() == Some(id)
                || selection
                    .single_wire_segment()
                    .is_some_and(|selected| selected.wire_id == id)
                || selection
                    .single_wire_vertex()
                    .is_some_and(|selected| selected.wire_id == id)
        }
        SchematicKeyboardFocus::Bus(id) => selection.single_bus() == Some(id),
        SchematicKeyboardFocus::BusTap(id) => selection.single_bus_tap() == Some(id),
        SchematicKeyboardFocus::Junction(id) => {
            selection.single_junction().is_some_and(|position| {
                view.document
                    .junctions
                    .iter()
                    .any(|junction| junction.id == id && junction.pos == position)
            })
        }
        SchematicKeyboardFocus::NetLabel(id) => selection.single_net_label() == Some(id),
        SchematicKeyboardFocus::Probe(id) => selection.single_probe() == Some(id),
        SchematicKeyboardFocus::DesignNote(id) => selection.single_design_note() == Some(id),
        SchematicKeyboardFocus::DocumentationShape(id) => {
            selection.single_documentation_shape() == Some(id)
        }
    }
}

fn keyboard_focus_bounds(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    focus: SchematicKeyboardFocus,
    probe_status: &dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
) -> Option<(Point, Point)> {
    let id = match focus {
        SchematicKeyboardFocus::Junction(id) => {
            return (view.document.junctions.iter())
                .find(|object| object.id == id && view.object_is_visible(id))
                .map(|object| (object.pos, object.pos));
        }
        SchematicKeyboardFocus::Component(id)
        | SchematicKeyboardFocus::Wire(id)
        | SchematicKeyboardFocus::Bus(id)
        | SchematicKeyboardFocus::BusTap(id)
        | SchematicKeyboardFocus::NetLabel(id)
        | SchematicKeyboardFocus::Probe(id)
        | SchematicKeyboardFocus::DesignNote(id)
        | SchematicKeyboardFocus::DocumentationShape(id) => id,
    };
    match object_shape(view, symbol_context, id, probe_status)? {
        ObjectShape::Box(min, max) => Some((min, max)),
        ObjectShape::Line(points) => points_bounds(&points),
    }
}

/// The room an object takes on the drawing.
#[derive(Clone, Debug, PartialEq)]
pub enum ObjectShape {
    /// The corners of the box around it.
    Box(Point, Point),
    /// The way a wire or a bus takes.
    Line(Vec<Point>),
}

/// The shape of the object `id` on the page in front, whichever kind of
/// object it is.
pub fn object_shape(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    id: u64,
    probe_status: &dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
) -> Option<ObjectShape> {
    if !view.object_is_visible(id) {
        return None;
    }
    let document = view.document;
    let line = |points: &[Point]| ObjectShape::Line(points.to_vec());
    let bounds = |(min, max)| ObjectShape::Box(min, max);
    let part = (document.components.iter()).find(|object| object.id == id);
    let wire = || (document.wires.iter()).find(|object| object.id == id);
    let bus = || (document.buses.iter()).find(|object| object.id == id);
    let tap = || (document.bus_taps.iter()).find(|object| object.id == id);
    let label = || (document.net_labels.iter()).find(|object| object.id == id);
    let probe = || (document.probes.iter()).find(|object| object.id == id);
    let note = || {
        let notes = view.visible_design_notes();
        let note = notes.iter().find(|object| object.id == id);
        note.map(|note| bounds(design_note_world_bounds(note)))
    };
    let shape = || (document.documentation_shapes.iter()).find(|object| object.id == id);
    part.map(|part| bounds(symbol_context.component_bounds(part)))
        .or_else(|| wire().map(|wire| line(&wire.points)))
        .or_else(|| bus().map(|bus| line(&bus.points)))
        .or_else(|| tap().map(|tap| line(&crate::bus_geometry::bus_tap_route_points(tap))))
        .or_else(|| label().map(|label| bounds(net_label_world_bounds(label))))
        .or_else(|| probe().map(|probe| bounds(probe_drawn_bounds(probe, probe_status(probe)))))
        .or_else(note)
        .or_else(|| shape().map(|shape| bounds(documentation_shape_bounds(shape))))
}

fn points_bounds(points: &[Point]) -> Option<(Point, Point)> {
    let first = *points.first()?;
    let (mut min, mut max) = (first, first);
    for point in &points[1..] {
        min.x = min.x.min(point.x);
        min.y = min.y.min(point.y);
        max.x = max.x.max(point.x);
        max.y = max.y.max(point.y);
    }
    Some((min, max))
}
