//! The canvas half of a floating Paste or Duplicate: the copy follows the
//! pointer, the arrow keys nudge it, a click or Enter places it, and the
//! armed Move's preview draws what the placement would leave.

use super::super::symbols::SymbolLibrary;
use super::preview::{preview_view, transform_preview_style};
use super::sheet_visibility::{
    off_active_sheet, pasted_labels, settle_pasted_labels_on_active_sheet,
    with_active_wire_topology_in,
};
use super::snap_resolution::resolve_grid_pointer;
use super::{SchematicSymbolContext, parts::CanvasParts, viewport::Viewport};
use crate::state::Point;
use crate::workbench::app::dialogs::selection::commands::floating::FloatingPastePreview;
use crate::workbench::app::{cancel_floating_paste_in, floating_paste_scope, on_grid};
use egui::{Key, Modifiers, Painter, PointerButton, Response, Ui};
use rspice_app_state::time_compat::Instant;
use rspice_schematic_editor::view::preview;

/// Carry the floating copy with the pointer and place it on a click.
/// Returns whether a copy was floating, in which case it owned the frame's
/// canvas input.
pub(super) fn handle_floating_paste(
    ui: &Ui,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
) -> bool {
    if state.design.floating_paste.is_none() {
        return false;
    }
    if state.application_modal_open() {
        return true;
    }
    // The drawing changed under the floating copy, which stops; a notice
    // says why.
    if let Err(notice) = floating_paste_scope(&state.design.floating_paste, state.model) {
        let verb = state
            .design
            .floating_paste
            .as_ref()
            .map_or("Paste", |floating| floating.origin.verb());
        cancel_floating_paste_in(&mut state.design.floating_paste, state.workbench);
        state
            .model
            .report_warning(format!("{verb} cancelled"), notice);
        return true;
    }
    let grid = state.model.schematic.document().grid_size;
    let on_canvas = |position| {
        on_grid(
            resolve_grid_pointer(state.model, viewport, position).snapped_position,
            grid,
        )
    };
    let clicked = response
        .clicked_by(PointerButton::Primary)
        .then(|| response.interact_pointer_pos())
        .flatten()
        .map(on_canvas);
    let hovered = response.hover_pos().map(on_canvas);
    let keyboard = (response.has_focus() || response.contains_pointer())
        .then(|| ui.input_mut(|input| consume_keyboard(input, grid)));
    let Some(floating) = state.design.floating_paste.as_mut() else {
        return true;
    };
    if let Some(pointer) = clicked.or(hovered) {
        floating.follow(pointer);
    }
    let (step, enter) = keyboard.unwrap_or((Point::origin(), false));
    if step != Point::origin() {
        floating.nudge(step);
    }
    if clicked.is_some() || enter {
        response.request_focus();
        state.place_floating_paste();
    }
    true
}

/// The arrow keys' grid step and whether Enter was pressed.
fn consume_keyboard(input: &mut egui::InputState, grid: i32) -> (Point, bool) {
    let mut step = Point::origin();
    for (key, x, y) in [
        (Key::ArrowLeft, -grid, 0),
        (Key::ArrowRight, grid, 0),
        (Key::ArrowUp, 0, -grid),
        (Key::ArrowDown, 0, grid),
    ] {
        if input.consume_key(Modifiers::NONE, key) {
            step = step + Point::new(x, y);
        }
    }
    (step, input.consume_key(Modifiers::NONE, Key::Enter))
}

/// Draw the floating copy where the click would land it, joined to the
/// wiring under it, through the armed Move's candidate painter. On a drawing
/// where the join takes longer than a frame, the copy follows the pointer by
/// itself and is joined where the pointer rests.
pub(super) fn draw_floating_paste_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    symbol_library: Option<&SymbolLibrary>,
) {
    let content_version = state.model.schematic.content_version();
    let now = painter.ctx().input(|input| input.time);
    let Some(floating) = state.design.floating_paste.as_mut() else {
        return;
    };
    let at = floating.at();
    let waits = floating.pace.waits(at, now);
    let waits = waits.filter(|_| floating.preview_elsewhere(content_version).is_some());
    if let Some(left) = waits {
        painter.ctx().request_repaint_after(left);
    } else if floating.current_preview(content_version).is_none() {
        let begun = Instant::now();
        let mut candidate = state.model.schematic.clone();
        let labels_before = candidate.document().net_labels.len();
        let result = candidate.paste_at_checked(
            &floating.objects,
            at,
            off_active_sheet(&state.model.workspace),
        );
        // What was pasted is the selection now.
        let alone = preview::TransformCandidateDiff::of_selection(
            candidate.document(),
            &candidate.session.editor.selection,
        );
        if matches!(result, Ok(true)) {
            let laid = pasted_labels(&floating.objects, &candidate, labels_before);
            with_active_wire_topology_in(
                &state.model.workspace,
                &mut candidate,
                |candidate, scope| {
                    candidate.connect_pasted_selection(
                        |component| symbol_context.terminal_points(component),
                        scope,
                    );
                },
            );
            // The copy's labels float reading the way the click will land
            // them.
            candidate.follow_net_labels_from(
                state.model.schematic.document(),
                off_active_sheet(&state.model.workspace),
                |part| symbol_context.resolved_symbol(part),
            );
            settle_pasted_labels_on_active_sheet(
                &state.model.workspace,
                &mut candidate,
                &floating.copied,
                &laid,
                symbol_context,
            );
        }
        let diff = preview::TransformCandidateDiff::between(
            state.model.schematic.document(),
            candidate.document(),
        );
        floating.preview = Some(FloatingPastePreview {
            at,
            content_version,
            diff,
            result,
            alone,
        });
        floating.pace.note(begun.elapsed());
    }
    let Some(floating) = state.design.floating_paste.as_ref() else {
        return;
    };
    let joined = floating
        .current_preview(content_version)
        .map(|held| (held, &held.diff));
    let alone = || {
        let held = floating.preview_elsewhere(content_version)?;
        Some((held, &held.alone))
    };
    let Some((preview_state, shown)) = joined.or_else(alone) else {
        return;
    };
    let (valid, detail) = match &preview_state.result {
        Ok(true) => (
            true,
            match floating.objects.count() {
                1 => format!("{}, {} \u{b7} 1 object", at.x, at.y),
                count => format!("{}, {} \u{b7} {count} objects", at.x, at.y),
            },
        ),
        Ok(false) => return,
        Err(error) => (false, error.clone()),
    };
    if valid {
        preview::draw_move_diff(
            painter,
            &viewport.carried(at - preview_state.at),
            &preview_view(state.model),
            shown,
            &transform_preview_style(state.design, symbol_context, symbol_library),
            || state.model.sheet_text_variables(),
        );
    }
    preview::draw_transform_feedback(painter, response, valid, detail);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::view::schematic_symbol_context;
    use crate::state::{Component, ComponentType, Wire};
    use crate::workbench::app::dialogs::selection::commands::floating::{
        FloatingPaste, FloatingPasteOrigin,
    };
    use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};
    use rspice_design::schematic::clipboard::ClipboardData;
    use rspice_ui_kit::raster::HeadlessContext as _;
    use std::time::Duration;

    /// Where the drawing's join takes longer than a frame, the copy goes with
    /// the pointer at every step, under the name it will have, and is joined
    /// to the wire under it once the pointer rests.
    #[test]
    fn a_copy_slow_to_join_follows_the_pointer_and_is_joined_where_it_rests() {
        let mut host = DesignTestHost::default();
        let part = |id, at| {
            Component::new(id, ComponentType::Resistor, at).with_name_value(&format!("R{id}"), "1k")
        };
        let drawn = part(1, Point::new(100, 300));
        let copied = part(1, Point::origin());
        let pin = copied.terminal_positions()[0].1;
        let rests = Point::new(60, 100);
        let under = rests + pin;
        let document = host.model.schematic.document_mut_for_test();
        document.components.push(drawn);
        let along = Point::new(0, 40);
        document
            .wires
            .push(Wire::segment(2, under - along, under + along));
        let objects = ClipboardData {
            components: vec![copied],
            ..ClipboardData::default()
        };
        host.design.floating_paste = Some(FloatingPaste {
            copied: objects.clone(),
            objects,
            start: Point::new(0, 100),
            grab: None,
            delta: Point::origin(),
            view_path: String::new(),
            sheet: None,
            origin: FloatingPasteOrigin::Paste,
            preview: None,
            pace: Default::default(),
            bringing: Vec::new(),
        });

        let ctx = egui::Context::default();
        rspice_ui_kit::theme::Theme::default().apply(&ctx);
        for _ in 0..2 {
            let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        }
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        // Where the copy is lettered with it carried `across` at `time`, and
        // how soon another frame is asked for.
        let frame = |host: &mut DesignTestHost, across: i32, time: f64| {
            let floating = host.design.floating_paste.as_mut().expect("floating");
            floating.delta = Point::new(across, 0);
            let symbols = schematic_symbol_context(host);
            let input = egui::RawInput {
                screen_rect: Some(bounds),
                time: Some(time),
                ..egui::RawInput::default()
            };
            let output = ctx.run_headless(input, |ui| {
                let response = ui.allocate_response(ui.available_size(), egui::Sense::hover());
                let viewport = Viewport {
                    offset: egui::Pos2::ZERO,
                    zoom: 1.0,
                    bounds,
                };
                let parts = &mut canvas_parts(host);
                draw_floating_paste_preview(
                    ui.painter(),
                    &response,
                    parts,
                    &viewport,
                    &symbols,
                    None,
                );
            });
            let name = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "R2" => Some(text.pos),
                _ => None,
            });
            let soon = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            (name.expect("the copy is lettered R2"), soon)
        };
        let worked_out_at = |host: &DesignTestHost| {
            let floating = host.design.floating_paste.as_ref();
            floating
                .and_then(|held| held.preview.clone())
                .expect("a preview")
        };

        let _ = frame(&mut host, 0, 0.9);
        let (first, _) = frame(&mut host, 0, 1.0);
        let picked_up = host.design.floating_paste.as_ref().expect("floating").at();
        assert_eq!(
            worked_out_at(&host).at,
            picked_up,
            "the first is worked out at once"
        );
        let floating = host.design.floating_paste.as_mut().expect("floating");
        floating.pace.note(Duration::from_secs(1));
        for (across, time) in [(20, 1.02), (40, 1.04), (60, 1.06), (60, 1.1)] {
            let (name, soon) = frame(&mut host, across, time);
            assert_eq!(name, first + egui::vec2(across as f32, 0.0));
            assert_eq!(
                worked_out_at(&host).at,
                picked_up,
                "the pointer is on its way"
            );
            assert!(
                soon <= Duration::from_millis(100),
                "it is joined without a move"
            );
        }
        let _ = frame(&mut host, 60, 1.17);
        let joined = worked_out_at(&host);
        assert_eq!(joined.at, rests);
        assert_ne!(
            joined.diff, joined.alone,
            "the pin splits the wire under it"
        );
    }
}
