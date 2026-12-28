//! Read-only placement previews over the current design and editor session.

use super::{
    bus_interaction::resolve_bus_tap_candidate,
    coordinates::screen_to_schematic,
    design_notes::draw_design_note,
    design_view::DesignView,
    documentation_shapes::{draw_geometry, preview_anchor_color, preview_stroke},
    drawing::{draw_bus, draw_bus_tap},
    net_labels::draw_net_label,
    snap_resolution::{resolve_grid_pointer, resolve_target_pointer},
    symbol_context::{SchematicSymbolContext, SelectionWindow},
    viewport::Viewport,
};
use crate::session::{EditorSession, tool::Tool};
use egui::emath::GuiRounding as _;
use egui::{Painter, Rect, Response, Stroke};
use rspice_design::schematic::{
    bus::{Bus, BusTap},
    design_note::{DesignNote, DesignNoteRenderContext},
    documentation_shape::geometry_from_points,
    label_side::placed_label_text,
    net_label::NetLabel,
};
use rspice_design_model::{
    Point,
    design_management::{CrossSheetPortDirection, SheetTextVariables},
};
use rspice_ui_kit::tokens::Tokens;

mod component;
mod wire;
pub use component::{
    ShelfPreview, draw_component_preview, draw_shelf_drag_preview, pending_library_cell_component,
};
pub use wire::{draw_wire_preview, resolve_wire_preview_snap};

/// The full-screen crosshair cursor (D1 section 5): one horizontal and one
/// vertical hairline through `at` across the whole canvas and clipped to it,
/// one device pixel wide, in `text_faint` at 55 % alpha. The caller paints
/// it over the scene and under the interaction previews.
pub fn draw_full_crosshair(painter: &Painter, canvas: Rect, at: egui::Pos2) {
    let pixels_per_point = painter.pixels_per_point();
    let ink = rspice_ui_kit::tokens::Tokens::get(painter.ctx())
        .color
        .text_faint
        .gamma_multiply(0.55);
    let stroke = Stroke::new(1.0 / pixels_per_point, ink);
    let painter = painter.with_clip_rect(canvas);
    let x = at.x.round_to_pixel_center(pixels_per_point);
    let y = at.y.round_to_pixel_center(pixels_per_point);
    painter.hline(canvas.x_range(), y, stroke);
    painter.vline(x, canvas.y_range(), stroke);
}

/// Application permissions are evaluated by the caller for this frame.
#[derive(Clone, Copy)]
pub struct PreviewView<'a> {
    pub design: DesignView<'a>,
    pub editor: &'a EditorSession,
    pub can_edit: bool,
}

pub fn draw_documentation_shape_preview(
    painter: &Painter,
    response: &Response,
    view: &PreviewView<'_>,
    viewport: &Viewport,
) {
    if !view.can_edit || view.editor.tool != Tool::DocumentationShape {
        return;
    }
    let Some(pending) = view.editor.pending_documentation_shape.as_ref() else {
        return;
    };
    let drawing = &view.editor.documentation_shape_drawing;
    let hover_point = if drawing.keyboard_active {
        drawing.keyboard_cursor
    } else {
        response.hover_pos().map(|position| {
            resolve_grid_pointer(
                &view.editor.snap_engine,
                view.design.document.grid_size,
                viewport,
                position,
            )
            .snapped_position
        })
    };
    let Some(hover_point) = hover_point else {
        return;
    };
    let hover = viewport.schematic_to_screen(hover_point);
    let mut points = view.editor.documentation_shape_drawing.points.clone();
    if points.last() != Some(&hover_point) {
        points.push(hover_point);
    }
    let geometry = geometry_from_points(pending.kind, &points);
    let valid = geometry.is_ok();
    let palette = Tokens::get(painter.ctx()).color;
    if let Ok(geometry) = geometry {
        draw_geometry(painter, viewport, &geometry, preview_stroke(true, &palette));
    } else if points.len() >= 2 {
        let screen_points = points
            .iter()
            .map(|point| viewport.schematic_to_screen(*point))
            .collect::<Vec<_>>();
        painter.add(egui::Shape::line(
            screen_points,
            preview_stroke(false, &palette),
        ));
    }
    let color = preview_anchor_color(valid, &palette);
    for point in &points {
        painter.circle_stroke(
            viewport.schematic_to_screen(*point),
            3.0,
            Stroke::new(1.0, color),
        );
    }
    let label = format!(
        "{}, {} \u{b7} {} \u{b7} non-electrical",
        hover_point.x,
        hover_point.y,
        pending.kind.label()
    );
    let galley = painter.layout_no_wrap(
        label,
        rspice_ui_kit::theme::mono(
            rspice_ui_kit::tokens::FS_0,
            rspice_ui_kit::theme::FontWeight::Regular,
        ),
        color,
    );
    painter.galley(hover + egui::vec2(10.0, 10.0), galley, color);
}

pub fn draw_design_note_preview(
    painter: &Painter,
    response: &Response,
    view: &PreviewView<'_>,
    viewport: &Viewport,
    sheet_variables: impl FnOnce() -> SheetTextVariables,
) {
    if !view.can_edit || view.editor.tool != Tool::DesignNote {
        return;
    }
    let (Some(hover), Some(pending)) = (
        response.hover_pos(),
        view.editor.pending_design_note.as_ref(),
    ) else {
        return;
    };
    let position = resolve_grid_pointer(
        &view.editor.snap_engine,
        view.design.document.grid_size,
        viewport,
        hover,
    )
    .snapped_position;
    let Ok(note) = DesignNote::new(0, position, pending.kind, pending.text.clone()) else {
        return;
    };
    let note = note
        .with_text_size_percent(pending.text_size_percent)
        .with_alignment(pending.align);
    draw_design_note(
        painter,
        viewport,
        &note,
        &DesignNoteRenderContext::for_document(view.design.document, &sheet_variables()),
        false,
        false,
        &Tokens::get(painter.ctx()).color,
    );
}

pub fn draw_net_label_preview(
    painter: &Painter,
    response: &Response,
    view: &PreviewView<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    if !view.can_edit || !matches!(view.editor.tool, Tool::Label | Tool::OffSheetConnector) {
        return;
    }
    let Some(hover) = response.hover_pos() else {
        return;
    };
    let position = resolve_target_pointer(
        &view.design,
        &view.editor.snap_engine,
        symbol_context,
        viewport,
        hover,
    )
    .snapped_position;
    // The ghost carries the armed tool's kind, so a connector's direction tab
    // appears before the click rather than only after the transaction commits.
    // A sequence armed by the entry shows the name the click will place, with
    // the direction the entry chose.
    let sequence = view.editor.pending_net_label_sequence.as_ref();
    // A label names a wire, a bus or a pin: off them a click places nothing,
    // so no ghost offers one. A supply rail stands anywhere.
    let supply = sequence.is_some_and(|sequence| sequence.kind.supply_glyph().is_some());
    if !supply && !view.design.names_a_signal_at(symbol_context, position) {
        return;
    }
    let name = sequence
        .and_then(|sequence| sequence.next_name())
        .unwrap_or_else(|| "click to name".to_owned());
    let mut ghost = match sequence.map(|sequence| sequence.kind) {
        Some(kind) => NetLabel {
            kind,
            ..NetLabel::new(0, position, name)
        },
        None if view.editor.tool == Tool::OffSheetConnector => {
            NetLabel::off_sheet(0, position, name, CrossSheetPortDirection::default())
        }
        None => NetLabel::new(0, position, name),
    };
    // The ghost reads the way the label will: away from the pin or wire end
    // under the pointer, and clear of what this sheet draws there.
    let visible = view.design.visibility_test();
    (ghost.side, ghost.text_offset) = placed_label_text(
        view.design.document,
        &ghost,
        |id| !visible(id),
        |part| symbol_context.resolved_symbol(part),
    );
    draw_net_label(
        painter,
        viewport,
        &ghost,
        false,
        false,
        true,
        &Tokens::get(painter.ctx()).color,
    );
}

pub fn draw_junction_preview(
    painter: &Painter,
    response: &Response,
    view: &PreviewView<'_>,
    viewport: &Viewport,
) {
    if !view.can_edit || view.editor.tool != Tool::Junction {
        return;
    }
    let Some(hover_pos) = response.hover_pos() else {
        return;
    };

    let requested = resolve_grid_pointer(
        &view.editor.snap_engine,
        view.design.document.grid_size,
        viewport,
        hover_pos,
    )
    .snapped_position;
    let candidate = view
        .design
        .nearest_junction_candidate(requested, view.design.document.grid_size);
    let preview = candidate.unwrap_or(requested);
    let pos = viewport.schematic_to_screen(preview);
    let palette = Tokens::get(painter.ctx()).color;
    let on_bus = |point: Point| {
        view.design
            .document
            .buses
            .iter()
            .any(|bus| view.design.object_is_visible(bus.id) && bus.contains_point(point))
    };
    let mixed_bus = candidate.is_some_and(on_bus);
    // Off every crossing a click places nothing. Over a wire or a bus, where
    // a dot might be expected, the ring says so in red; over the bare sheet
    // the pointer is only on its way, and the ring keeps the quiet ink.
    let on_conductor = view.design.active_wire_at(requested).is_some() || on_bus(requested);
    let color = match candidate {
        Some(_) if mixed_bus => palette.err,
        Some(point) if view.design.active_junction_at(point).is_some() => palette.warn,
        Some(_) => palette.accent,
        None if on_conductor => palette.err,
        None => palette.text_faint,
    };
    let radius = (4.0 * viewport.zoom).max(3.0);
    painter.circle_stroke(pos, radius, Stroke::new(1.0, color));
    if !mixed_bus && candidate.is_some_and(|point| view.design.active_junction_at(point).is_none())
    {
        painter.circle_filled(pos, (1.75 * viewport.zoom).max(1.5), color);
    }
}

pub fn draw_bus_preview(
    painter: &Painter,
    view: &PreviewView<'_>,
    viewport: &Viewport,
    symbols: &SchematicSymbolContext,
) {
    if !view.can_edit || view.editor.tool != Tool::Bus || !view.editor.bus_drawing.active {
        return;
    }
    let mut points = view.editor.bus_drawing.points.clone();
    let preview = view.editor.bus_drawing.preview_path();
    points.extend(preview.into_iter().skip(1));
    let palette = Tokens::get(painter.ctx()).color;
    if points.len() < 2 {
        if let Some(start) = points.first() {
            painter.circle_stroke(
                viewport.schematic_to_screen(*start),
                (5.0 * viewport.zoom).max(3.0),
                Stroke::new(1.0, palette.accent),
            );
        }
        return;
    }
    let bus = Bus {
        id: 0,
        points,
        declaration: view.editor.bus_drawing.declaration.clone(),
    };
    let ends = super::drawing::bus_pin_ends(view.design, symbols, &[]);
    draw_bus(painter, viewport, &bus, true, &palette, &ends);
}

pub fn draw_bus_tap_preview(
    painter: &Painter,
    response: &Response,
    view: &PreviewView<'_>,
    viewport: &Viewport,
) {
    if !view.can_edit || view.editor.tool != Tool::BusTap {
        return;
    }
    let Some(hover) = response.hover_pos() else {
        return;
    };
    let requested = screen_to_schematic(viewport, hover);
    let hit_radius = (6.0 / viewport.zoom.max(0.1)).ceil() as i32;
    let palette = Tokens::get(painter.ctx()).color;
    match resolve_bus_tap_candidate(
        &view.design,
        view.editor
            .pending_bus_tap
            .as_ref()
            .map(|placement| &placement.configuration),
        requested,
        hit_radius,
    ) {
        Ok(candidate) => {
            let Some(pending) = view.editor.pending_bus_tap.as_ref() else {
                return;
            };
            let tap = BusTap {
                id: 0,
                bus_id: candidate.bus_id,
                bus_point: candidate.bus_point,
                connection_point: candidate.connection_point,
                slice: pending.configuration.slice.clone(),
                orientation: candidate.orientation,
            };
            draw_bus_tap(painter, viewport, &tap, true, &palette);
        }
        Err(_) => {
            painter.circle_stroke(
                viewport.schematic_to_screen(requested),
                (4.0 * viewport.zoom).max(3.0),
                Stroke::new(1.0, palette.err),
            );
        }
    }
}

/// The rubber band. A window band (enclosed only) is a solid 1-dpx edge; a
/// crossing band (anything it touches) is dashed, 4 pt on and 3 pt off, with
/// the dash anchored at the press corner so it does not crawl as the band
/// grows. The style follows the mode the release will select in, not the
/// drag direction, so a policy of always-window or always-crossing draws its
/// own style both ways.
pub fn draw_selection_rect(painter: &Painter, view: &PreviewView<'_>, tool_viewport: &Viewport) {
    let band = &view.editor.selection_rect;
    if !band.is_active() {
        return;
    }
    let window =
        SelectionWindow::from_band(band.start, band.current, view.editor.selection_crossing);
    let ppp = painter.pixels_per_point();
    // Corners on device-pixel centres, so a 1-dpx edge is crisp.
    let crisp = |point: Point| {
        let screen = tool_viewport.schematic_to_screen(point);
        egui::pos2(
            ((screen.x * ppp).floor() + 0.5) / ppp,
            ((screen.y * ppp).floor() + 0.5) / ppp,
        )
    };
    let anchor = crisp(band.start);
    let corner = crisp(band.current);
    if anchor.distance(corner) < BAND_APPEARS_AFTER {
        return;
    }
    let palette = Tokens::get(painter.ctx()).color;
    let stroke = Stroke::new(1.0 / ppp, palette.canvas_select);
    let rect = Rect::from_two_pos(anchor, corner);
    if window.enclosed_only() {
        painter.rect_filled(rect, 0.0, palette.canvas_select.gamma_multiply(0.10));
        painter.rect_stroke(rect, 0.0, stroke, egui::StrokeKind::Middle);
    } else {
        painter.rect_filled(rect, 0.0, palette.canvas_select.gamma_multiply(0.05));
        // Each edge runs away from the press corner, so the dash phase is
        // fixed there while the far corner moves.
        let far_x = egui::pos2(corner.x, anchor.y);
        let far_y = egui::pos2(anchor.x, corner.y);
        for (from, to) in [
            (anchor, far_x),
            (anchor, far_y),
            (far_x, corner),
            (far_y, corner),
        ] {
            painter.extend(egui::Shape::dashed_line(
                &[from, to],
                stroke,
                BAND_DASH,
                BAND_GAP,
            ));
        }
    }
}

/// Travel, in points, before a rubber band is drawn.
const BAND_APPEARS_AFTER: f32 = 4.0;
const BAND_DASH: f32 = 4.0;
const BAND_GAP: f32 = 3.0;

mod transform;
pub use transform::{
    TransformCandidateDiff, TransformPreviewStyle, draw_array_candidate, draw_move_diff,
    draw_stretch_diff, draw_transform_feedback,
};

pub fn draw_placement_badge(
    painter: &Painter,
    hover: egui::Pos2,
    label: String,
    color: egui::Color32,
) {
    let galley = painter.layout_no_wrap(
        label,
        rspice_ui_kit::theme::mono(
            rspice_ui_kit::tokens::FS_0,
            rspice_ui_kit::theme::FontWeight::Regular,
        ),
        color,
    );
    painter.galley(hover + egui::vec2(12.0, 12.0), galley, color);
}
