//! Selection-bound keyboard focus geometry on the active sheet.

use std::collections::{HashMap, HashSet};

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
    let shapes = object_shapes(view, symbol_context, &HashSet::from([id]), probe_status);
    match shapes.into_values().next()? {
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

/// The shapes of those of `ids` that are on the page in front, whichever kind
/// of object each is.
pub fn object_shapes(
    view: &DesignView<'_>,
    symbol_context: &SchematicSymbolContext,
    ids: &HashSet<u64>,
    probe_status: &dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
) -> HashMap<u64, ObjectShape> {
    let mut shapes = HashMap::with_capacity(ids.len());
    if ids.is_empty() {
        return shapes;
    }
    let document = view.document;
    let visible = view.visibility_test();
    let wanted = |id: u64| ids.contains(&id) && visible(id);
    let bounds = |(min, max)| ObjectShape::Box(min, max);
    let mut keep = |id: u64, shape: &dyn Fn() -> ObjectShape| {
        if wanted(id) {
            shapes.insert(id, shape());
        }
    };
    for part in &document.components {
        keep(part.id, &|| bounds(symbol_context.component_bounds(part)));
    }
    for wire in &document.wires {
        keep(wire.id, &|| ObjectShape::Line(wire.points.clone()));
    }
    for bus in &document.buses {
        keep(bus.id, &|| ObjectShape::Line(bus.points.clone()));
    }
    for tap in &document.bus_taps {
        let way = || crate::bus_geometry::bus_tap_route_points(tap).to_vec();
        keep(tap.id, &|| ObjectShape::Line(way()));
    }
    for label in &document.net_labels {
        keep(label.id, &|| bounds(net_label_world_bounds(label)));
    }
    for probe in &document.probes {
        let drawn = || probe_drawn_bounds(probe, probe_status(probe));
        keep(probe.id, &|| bounds(drawn()));
    }
    for note in view.visible_design_notes().iter() {
        keep(note.id, &|| bounds(design_note_world_bounds(note)));
    }
    for shape in &document.documentation_shapes {
        keep(shape.id, &|| bounds(documentation_shape_bounds(shape)));
    }
    shapes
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
