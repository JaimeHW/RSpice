//! App-owned preview orchestration and canonical transform candidates.

use super::super::symbols::SymbolLibrary;
use super::{
    DesignState, Model, model_design_view,
    parts::{CanvasFacts, CanvasParts},
};
use super::{
    SchematicShelfDragPayload, SchematicSymbolContext, array_interaction::array_placement,
    snap_resolution::resolve_grid_pointer, viewport::Viewport,
};
use crate::state::transform_preview_memo::{TransformPreviewKey, TransformPreviewOutcome};
use crate::state::{Point, SchematicArrayKind, SchematicArrayPlacement, SymbolResolver, Tool};
use egui::{Painter, Response};
use rspice_app_state::time_compat::Instant;
use rspice_design::schematic::movement::MoveSelectionError;
use rspice_schematic_editor::view::preview::{self, PreviewView, TransformPreviewStyle};
use rspice_schematic_editor::view::transform_input::{distance_label, typed_distance_readout};
use std::sync::Arc;

pub(super) fn preview_view(model: &Model) -> PreviewView<'_> {
    PreviewView {
        design: model_design_view(model),
        editor: &model.schematic.session.editor,
        can_edit: !model.schematic_edit_read_only(),
    }
}

pub(super) fn transform_preview_style<'a>(
    design: &DesignState,
    symbol_context: &'a SchematicSymbolContext,
    symbol_library: Option<&'a SymbolLibrary>,
) -> TransformPreviewStyle<'a> {
    TransformPreviewStyle {
        symbol_library,
        symbol_context,
        parameter_labels: design.schematic_visibility.parameter_labels,
        hover_wire_vertex: design.interaction.hover_wire_vertex,
    }
}

pub(super) fn draw_interaction_previews(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    symbol_library: Option<&SymbolLibrary>,
) {
    draw_move_selection_preview(
        painter,
        response,
        state,
        viewport,
        symbol_context,
        symbol_library,
    );
    super::floating_paste::draw_floating_paste_preview(
        painter,
        response,
        state,
        viewport,
        symbol_context,
        symbol_library,
    );
    draw_stretch_selection_preview(painter, response, state, viewport, symbol_context);
    draw_segment_drag_preview(painter, response, state, viewport, symbol_context);
    draw_array_selection_preview(
        painter,
        response,
        state,
        viewport,
        symbol_context,
        symbol_library,
    );
    draw_bus_preview(painter, response, state, viewport);
    draw_wire_preview(painter, response, state, viewport, symbol_context);
    let view = preview_view(state.model);
    preview::draw_bus_tap_preview(painter, response, &view, viewport);
    preview::draw_junction_preview(painter, response, &view, viewport);
    preview::draw_net_label_preview(painter, response, &view, viewport, symbol_context);
    preview::draw_design_note_preview(painter, response, &view, viewport, || {
        state.model.sheet_text_variables()
    });
    preview::draw_documentation_shape_preview(painter, response, &view, viewport);
    preview::draw_component_preview(
        painter,
        response,
        &view,
        viewport,
        symbol_context,
        symbol_library,
    );
    preview::draw_selection_rect(painter, &view, viewport);
    super::zoom_box::paint_zoom_box(painter, state.model, viewport);
    super::difference_probe::paint(painter, response, state, viewport, symbol_context);
    super::interaction::paint_probe_tag(painter, response, state, viewport, symbol_context);
    draw_placement_badge(painter, response, &state.facts());
    super::say_pointer_refusal(painter, &mut state.design.pointer_refusal);
}

/// Show the next sequenced placement and the model's current refusal, if any.
fn draw_placement_badge(painter: &Painter, response: &Response, state: &CanvasFacts<'_>) {
    let Some(sequence) = state
        .model
        .schematic
        .session
        .editor
        .pending_port_sequence
        .as_ref()
    else {
        return;
    };
    let (Some(hover), Some(name)) = (response.hover_pos(), sequence.next_name()) else {
        return;
    };
    let palette = crate::ui::tokens::Tokens::get(painter.ctx()).color;
    let refusal = sequence
        .next_placement(
            state.model.schematic.topology_version(),
            state.model.schematic.next_interface_order(),
        )
        .and_then(|pending| state.model.schematic.validate_pending_port(&pending).err());
    let (label, color) = match refusal {
        None => (
            format!("{name}  {}/{}", sequence.position(), sequence.total),
            palette.accent,
        ),
        Some(error) => (format!("{name}: {error}"), palette.err),
    };
    preview::draw_placement_badge(painter, hover, label, color);
}

fn draw_move_selection_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    symbol_library: Option<&SymbolLibrary>,
) {
    if state.schematic_edit_read_only()
        || state.model.schematic.session.editor.tool != Tool::MoveSelection
        || !state.design.move_selection.armed
    {
        return;
    }
    let delta = state.design.move_selection.canvas.preview_delta;
    let inches = sheet_shows_inches(state.model);
    let typed = typed_readout(&state.design.move_selection.canvas.typed, inches, "moves");
    if delta == Point::origin() && state.design.move_selection.turns.is_empty() {
        if let Some((valid, detail)) = typed {
            preview::draw_transform_feedback(painter, response, valid, detail);
        }
        return;
    }
    let mode = state.design.move_selection.mode;
    let now = painter.ctx().input(|input| input.time);
    let pace = &mut state.model.schematic.session.transform_preview.pace;
    // Where working the Move out takes longer than a frame, what it carries
    // follows the pointer by itself. Turned parts are drawn turned.
    let waits = pace.waits(delta, now);
    let waits = waits.filter(|_| state.design.move_selection.turns.is_empty());
    let (by, outcome) = if let Some(left) = waits {
        painter.ctx().request_repaint_after(left);
        let schematic = &state.model.schematic;
        let selection = &schematic.session.editor.selection;
        let alone = preview::TransformCandidateDiff::of_selection(schematic.document(), selection);
        (delta, Ok(Some(Arc::new(alone))))
    } else {
        let outcome = move_preview_diff(state, symbol_context, delta, mode);
        (Point::origin(), outcome)
    };
    let valid = match &outcome {
        Ok(Some(_)) => {
            state.design.move_selection.canvas.preview_error = None;
            true
        }
        Ok(None) => return,
        Err(error) => {
            state.design.move_selection.canvas.preview_error = Some(error.clone());
            false
        }
    };

    if let Ok(Some(diff)) = &outcome {
        preview::draw_move_diff(
            painter,
            &viewport.carried(by),
            &preview_view(state.model),
            diff,
            &transform_preview_style(state.design, symbol_context, symbol_library),
            || state.model.sheet_text_variables(),
        );
    }

    let (valid, detail) = typed.unwrap_or_else(|| {
        let detail = state
            .design
            .move_selection
            .canvas
            .preview_error
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "\u{0394} {} \u{b7} {}",
                    distance_label(delta, inches),
                    mode.label()
                )
            });
        (valid, detail)
    });
    preview::draw_transform_feedback(painter, response, valid, detail);
}

/// Whether the open sheet reads lengths in inches, so a distance gives its
/// inches beside the millimetres the grid is named in.
pub(super) fn sheet_shows_inches(model: &Model) -> bool {
    model.active_sheet_display_unit() == crate::state::DrawingSheetDisplayUnit::Inches
}

/// The readout while a distance is typed for the armed transform; it stands
/// in for the preview's own until Enter lands it or Esc clears it.
fn typed_readout(typed: &str, inches: bool, lands: &str) -> Option<(bool, String)> {
    (!typed.is_empty()).then(|| typed_distance_readout(typed, inches, lands))
}

fn draw_stretch_selection_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    if state.schematic_edit_read_only()
        || state.model.schematic.session.editor.tool != Tool::StretchSelection
        || !state.design.stretch_selection.armed
    {
        return;
    }
    let delta = state.design.stretch_selection.canvas.gesture.preview_delta;
    let Some(target) = state.design.stretch_selection.canvas.target else {
        return;
    };
    let inches = sheet_shows_inches(state.model);
    let typed = typed_readout(
        &state.design.stretch_selection.canvas.gesture.typed,
        inches,
        "stretches",
    );
    if let Some((valid, detail)) = typed.clone()
        && delta == Point::origin()
    {
        preview::draw_transform_feedback(painter, response, valid, detail);
        return;
    }
    if delta == Point::origin() {
        if let Some(detail) = state
            .design
            .stretch_selection
            .canvas
            .gesture
            .preview_error
            .clone()
        {
            preview::draw_transform_feedback(painter, response, false, detail);
        }
        return;
    }
    let policy = state.design.stretch_selection.policy;
    let diff = match stretch_preview_diff(state, symbol_context, delta, target, policy) {
        Ok(Some(diff)) => {
            state.design.stretch_selection.canvas.gesture.preview_error = None;
            diff
        }
        Ok(None) => return,
        Err(error) => {
            state.design.stretch_selection.canvas.gesture.preview_error = Some(error.clone());
            let (valid, detail) = typed.unwrap_or((false, error));
            preview::draw_transform_feedback(painter, response, valid, detail);
            return;
        }
    };

    preview::draw_stretch_diff(painter, viewport, &diff);

    let (valid, detail) = typed.unwrap_or_else(|| {
        let detail = state
            .design
            .stretch_selection
            .canvas
            .gesture
            .preview_error
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| {
                format!(
                    "\u{0394} {} \u{b7} {}",
                    distance_label(delta, inches),
                    policy.label()
                )
            });
        (true, detail)
    });
    preview::draw_transform_feedback(painter, response, valid, detail);
}

/// Where a dragged wire segment would land, and its neighbours with it; a
/// drop the drawing cannot take says why beside the pointer instead.
fn draw_segment_drag_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    let Some(drag) = state.schematic_drag_snapshot(painter.ctx()) else {
        return;
    };
    let crate::workbench::app_state::DragType::ConductorSegment(target) = drag.kind else {
        return;
    };
    let Some((delta, target, policy)) = super::selection_drag::segment_drag(state, target)
        .filter(|(delta, ..)| *delta != Point::origin())
    else {
        return;
    };
    match stretch_preview_diff(state, symbol_context, delta, target, policy) {
        Ok(Some(diff)) => preview::draw_stretch_diff(painter, viewport, &diff),
        Ok(None) => {}
        Err(error) => preview::draw_transform_feedback(painter, response, false, error),
    }
}

/// The preview held for `key`, or the one `compute` finds, held from now on.
fn held_transform_preview(
    state: &mut CanvasParts<'_>,
    key: TransformPreviewKey,
    compute: impl FnOnce(&CanvasFacts<'_>) -> TransformPreviewOutcome,
) -> TransformPreviewOutcome {
    if let Some(outcome) = state
        .model
        .schematic
        .session
        .transform_preview
        .current(&key)
    {
        return outcome;
    }
    let begun = Instant::now();
    let outcome = compute(&state.facts());
    let memo = &mut state.model.schematic.session.transform_preview;
    memo.store(key, outcome.clone());
    memo.pace.note(begun.elapsed());
    outcome
}

/// What the armed Move would change, computed once per delta, mode,
/// selection and drawing rather than once per frame.
pub(super) fn move_preview_diff(
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
    delta: Point,
    mode: crate::state::MoveSelectionMode,
) -> TransformPreviewOutcome {
    let key = TransformPreviewKey::Move {
        delta,
        mode,
        turns: state.design.move_selection.turns.clone(),
        selection: Box::new(state.model.schematic.session.editor.selection.clone()),
        drawing: state.model.drawing_inputs(symbol_context),
    };
    held_transform_preview(state, key, |state| {
        let (candidate, result) = move_preview_candidate(state, symbol_context, delta, mode);
        match result {
            // A Move that would change what is connected to what still floats:
            // the pointer is on its way, and the drop says what is wrong.
            Ok(true) | Err(MoveSelectionError::NetsChanged(_)) => {
                Ok(Some(Arc::new(preview::TransformCandidateDiff::between(
                    state.model.schematic.document(),
                    candidate.document(),
                ))))
            }
            Ok(false) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    })
}

/// What the armed Stretch would change, computed once per delta, target,
/// policy and drawing rather than once per frame.
pub(super) fn stretch_preview_diff(
    state: &mut CanvasParts<'_>,
    symbol_context: &SchematicSymbolContext,
    delta: Point,
    target: crate::state::StretchTarget,
    policy: crate::state::StretchOrthogonalPolicy,
) -> TransformPreviewOutcome {
    let key = TransformPreviewKey::Stretch {
        delta,
        target,
        policy,
        drawing: state.model.drawing_inputs(symbol_context),
    };
    held_transform_preview(state, key, |state| {
        match stretch_preview_candidate(state, symbol_context, delta, target, policy) {
            Ok(Some(candidate)) => Ok(Some(Arc::new(preview::TransformCandidateDiff::between(
                state.model.schematic.document(),
                &candidate,
            )))),
            Ok(None) => Ok(None),
            Err(error) => Err(error.describe(state.model.schematic.document())),
        }
    })
}

/// The document the armed Move would leave, and whether it would move.
pub(super) fn move_preview_candidate(
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
    delta: Point,
    mode: crate::state::MoveSelectionMode,
) -> (
    crate::state::SchematicState,
    Result<bool, MoveSelectionError>,
) {
    let mut candidate = state.model.schematic.clone();
    let turns = &state.design.move_selection.turns;
    let result = super::sheet_visibility::with_active_wire_topology_in(
        &state.model.workspace,
        &mut candidate,
        |candidate, scope| {
            super::move_interaction::carry_selection(
                candidate,
                scope,
                symbol_context,
                delta,
                mode,
                turns,
            )
        },
    );
    // The labels float reading the way the commit will land them.
    if matches!(result, Ok(true)) {
        candidate.follow_net_labels_from(
            state.model.schematic.document(),
            super::sheet_visibility::off_active_sheet(&state.model.workspace),
            |part| symbol_context.resolved_symbol(part),
        );
    }
    (candidate, result)
}

/// The document the armed Stretch would leave.
pub(super) fn stretch_preview_candidate(
    state: &CanvasFacts<'_>,
    symbol_context: &SchematicSymbolContext,
    delta: Point,
    target: crate::state::StretchTarget,
    policy: crate::state::StretchOrthogonalPolicy,
) -> Result<
    Option<rspice_design::schematic::document::SchematicDocument>,
    rspice_design::schematic::stretch::StretchSelectionError,
> {
    let hidden = super::sheet_visibility::off_active_sheet(&state.model.workspace);
    let mut candidate = state.model.schematic.preview_stretch_target_resolved(
        delta,
        target,
        policy,
        |component| symbol_context.terminal_points(component),
        |component| symbol_context.component_bounds_tuple(component),
        &hidden,
    )?;
    // The labels read the way the commit will land them.
    if let Some(candidate) = candidate.as_mut() {
        rspice_design::schematic::label_side::follow_label_sides(
            candidate,
            rspice_design::schematic::label_side::LabelGround::of(
                state.model.schematic.document(),
                &hidden,
            ),
            |part| symbol_context.resolved_symbol(part),
        );
    }
    Ok(candidate)
}

fn draw_array_selection_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
    symbol_library: Option<&SymbolLibrary>,
) {
    if state.schematic_edit_read_only()
        || state.model.schematic.session.editor.tool != Tool::ArraySelection
        || !state.design.array_selection.armed
    {
        return;
    }
    let draft = &state.design.array_selection;
    let inches = sheet_shows_inches(state.model);
    let typed = typed_readout(&draft.canvas.typed, inches, "places the copies");
    if draft.kind != SchematicArrayKind::RadialDocumentation
        && draft.canvas.preview_delta == Point::origin()
    {
        if let Some((valid, detail)) = typed {
            preview::draw_transform_feedback(painter, response, valid, detail);
        } else if let Some(detail) = draft.canvas.preview_error.clone() {
            preview::draw_transform_feedback(painter, response, false, detail);
        }
        return;
    }
    let placement = match array_placement(&state.design.array_selection) {
        Ok(placement) => placement,
        Err(message) => {
            state.design.array_selection.canvas.preview_error = Some(message.to_owned());
            preview::draw_transform_feedback(painter, response, false, message.to_owned());
            return;
        }
    };
    let plan = match crate::workbench::app::armed_array_selection_plan(
        &state.design.array_selection,
        state.model,
        placement,
    ) {
        Ok(plan) => plan,
        Err(message) => {
            state.design.array_selection.canvas.preview_error = Some(message.clone());
            preview::draw_transform_feedback(painter, response, false, message);
            return;
        }
    };
    let library_revision = state.model.library_manager.revision();
    let symbol_revision = symbol_context.revision();
    let identity_cursor = state.model.schematic.identity_cursor();
    let mut cache = state.design.array_selection.preview_cache.take();
    let cache_matches = cache.as_ref().is_some_and(|cached| {
        cached.plan == plan
            && cached.library_revision == library_revision
            && cached.symbol_revision == symbol_revision
            && cached.identity_cursor == identity_cursor
    });
    if !cache_matches {
        let preview = state
            .model
            .schematic
            .preview_array_selection_resolved(
                &plan,
                &|id| super::sheet_visibility::object_is_on_active_sheet(state, id),
                |component| symbol_context.named_terminal_points(component),
                |component| symbol_context.component_bounds_tuple(component),
            )
            .map_err(|error| error.describe(state.model.schematic.document()));
        cache = Some(crate::workbench::app::ArraySelectionPreviewCache {
            plan,
            library_revision,
            symbol_revision,
            identity_cursor,
            preview,
        });
    }
    let cache = cache.expect("array preview cache was populated");
    let preview = match &cache.preview {
        Ok(preview) => {
            state.design.array_selection.canvas.preview_error = None;
            preview
        }
        Err(detail) => {
            let detail = detail.clone();
            state.design.array_selection.canvas.preview_error = Some(detail.clone());
            state.design.array_selection.preview_cache = Some(cache);
            preview::draw_transform_feedback(painter, response, false, detail);
            return;
        }
    };

    preview::draw_array_candidate(
        painter,
        viewport,
        &preview_view(state.model),
        preview,
        &transform_preview_style(state.design, symbol_context, symbol_library),
        || state.model.sheet_text_variables(),
    );

    let impact = preview.impact();
    let detail = match placement {
        SchematicArrayPlacement::Pitch(delta) => format!(
            "{} replicas \u{00b7} pitch \u{0394} {}",
            impact.replicas,
            distance_label(delta, inches)
        ),
        SchematicArrayPlacement::Center(center) => format!(
            "{} radial replicas \u{00b7} center {}",
            impact.replicas,
            state
                .model
                .active_drawing_sheet()
                .cursor_status(f64::from(center.x), f64::from(center.y))
        ),
    };
    let (valid, detail) = typed.unwrap_or((true, detail));
    state.design.array_selection.preview_cache = Some(cache);
    preview::draw_transform_feedback(painter, response, valid, detail);
}

fn draw_bus_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
) {
    if state.schematic_edit_read_only()
        || state.model.schematic.session.editor.tool != Tool::Bus
        || !state.model.schematic.session.editor.bus_drawing.active
    {
        return;
    }
    if let Some(hover) = response.hover_pos() {
        let position = resolve_grid_pointer(state.model, viewport, hover).snapped_position;
        state
            .model
            .schematic
            .session
            .editor
            .bus_drawing
            .update_preview(position);
    }

    preview::draw_bus_preview(painter, &preview_view(state.model), viewport);
}

fn draw_wire_preview(
    painter: &Painter,
    response: &Response,
    state: &mut CanvasParts<'_>,
    viewport: &Viewport,
    symbol_context: &SchematicSymbolContext,
) {
    if state.schematic_edit_read_only() {
        return;
    }
    let wire_active = state.model.schematic.session.editor.wire_drawing.active;

    let snap_feedback = if wire_active {
        response.hover_pos().and_then(|hover_pos| {
            let result = preview::resolve_wire_preview_snap(
                &preview_view(state.model),
                symbol_context,
                viewport,
                hover_pos,
            );
            if let Some(result) = result.as_ref() {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .wire_drawing
                    .update_preview(result.snapped_position);
            } else {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .wire_drawing
                    .preview_pos = None;
            }
            result
        })
    } else {
        None
    };

    preview::draw_wire_preview(
        painter,
        &preview_view(state.model),
        viewport,
        snap_feedback.as_ref(),
    );
}

/// Resolve a shelf payload lazily against current libraries and document buffers.
pub(super) fn draw_shelf_drag_preview(
    painter: &Painter,
    state: &CanvasFacts<'_>,
    viewport: &Viewport,
    payload: &SchematicShelfDragPayload,
    pointer_pos: egui::Pos2,
    symbol_library: Option<&SymbolLibrary>,
    symbols: &SchematicSymbolContext,
) {
    let Some(component_type) = payload.component_type() else {
        return;
    };
    preview::draw_shelf_drag_preview(
        painter,
        &preview_view(state.model),
        viewport,
        preview::ShelfPreview {
            component_type,
            binding: payload.binding(),
            symbols,
        },
        pointer_pos,
        symbol_library,
        |binding| {
            SymbolResolver::new(
                &state.model.library_manager,
                &state.model.workspace.content.schematic_buffers,
            )
            .resolve_binding(binding)
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::view::schematic_symbol_context;
    use crate::state::ComponentType;
    use crate::workbench::design::test_host::{DesignTestHost, canvas_facts, canvas_parts};

    /// Two resistors, the first selected, on the first of two sheets, with a
    /// wire off its terminal that a stretch can take.
    fn movable_state() -> DesignTestHost {
        let mut state = super::super::sheet_visibility::two_sheet_host(&[1, 2, 3], &[4]);
        let document = state.model.schematic.document_mut_for_test();
        document.components.push(crate::state::Component::new(
            1,
            ComponentType::Resistor,
            Point::new(0, 0),
        ));
        document.components.push(crate::state::Component::new(
            2,
            ComponentType::Resistor,
            Point::new(200, 0),
        ));
        document.wires.push(crate::state::Wire::new(
            3,
            vec![
                Point::new(0, 100),
                Point::new(0, 140),
                Point::new(60, 140),
                Point::new(60, 100),
            ],
        ));
        state.model.schematic.bump_topology_version();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);
        state
    }

    fn held_diff(outcome: TransformPreviewOutcome) -> Arc<preview::TransformCandidateDiff> {
        outcome
            .expect("the preview is valid")
            .expect("the preview changes something")
    }

    /// The move preview is computed once while its inputs stand still, and
    /// afresh when any one of them changes.
    #[test]
    fn the_move_preview_is_held_until_an_input_changes() {
        let mut state = movable_state();
        let symbols = schematic_symbol_context(&state);
        let mode = state.design.move_selection.mode;
        let delta = Point::new(40, 0);
        let first = held_diff(move_preview_diff(
            &mut canvas_parts(&mut state),
            &symbols,
            delta,
            mode,
        ));
        assert!(Arc::ptr_eq(
            &first,
            &held_diff(move_preview_diff(
                &mut canvas_parts(&mut state),
                &symbols,
                delta,
                mode
            ))
        ));

        let fresh = |state: &mut DesignTestHost, delta: Point, mode| {
            let symbols = schematic_symbol_context(state);
            let before = held_diff(move_preview_diff(
                &mut canvas_parts(state),
                &symbols,
                Point::new(40, 0),
                mode,
            ));
            let after = held_diff(move_preview_diff(
                &mut canvas_parts(state),
                &symbols,
                delta,
                mode,
            ));
            !Arc::ptr_eq(&before, &after)
        };
        assert!(fresh(&mut state, Point::new(60, 0), mode), "delta");
        let other_mode = if mode == crate::state::MoveSelectionMode::Connected {
            crate::state::MoveSelectionMode::BreakConnections
        } else {
            crate::state::MoveSelectionMode::Connected
        };
        let before = held_diff(move_preview_diff(
            &mut canvas_parts(&mut state),
            &symbols,
            delta,
            mode,
        ));
        let after = held_diff(move_preview_diff(
            &mut canvas_parts(&mut state),
            &symbols,
            delta,
            other_mode,
        ));
        assert!(!Arc::ptr_eq(&before, &after), "mode");

        type Change = (&'static str, fn(&mut DesignTestHost));
        let changes: [Change; 5] = [
            ("selection", |state| {
                state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .select_component(2);
            }),
            ("an edit under way", |state| {
                state.model.schematic.document_mut_for_test().components[1].value = "9k".to_owned();
            }),
            ("committed content", |state| {
                state.model.schematic.init_undo_history();
                state.model.schematic.begin_operation("rename");
                state.model.schematic.document_mut_for_test().components[1].name = "R9".to_owned();
                assert!(state.model.schematic.end_operation());
            }),
            ("symbols", |state| {
                state
                    .model
                    .library_manager
                    .add_library(crate::state::Library::new("other"));
            }),
            ("sheet assignment", |state| {
                let key = state
                    .model
                    .workspace
                    .content
                    .active_schematic_reference()
                    .key();
                let catalog = state
                    .model
                    .workspace
                    .content
                    .design_management
                    .sheet_catalog_mut(&key)
                    .expect("two sheets");
                let second = catalog.sheets()[1].id();
                catalog
                    .assign_objects(catalog.revision(), second, [2])
                    .expect("R2 moves to Sheet 2");
            }),
        ];
        for (input, change) in changes {
            let mut state = movable_state();
            let symbols = schematic_symbol_context(&state);
            let before = held_diff(move_preview_diff(
                &mut canvas_parts(&mut state),
                &symbols,
                delta,
                mode,
            ));
            change(&mut state);
            let symbols = schematic_symbol_context(&state);
            let after = held_diff(move_preview_diff(
                &mut canvas_parts(&mut state),
                &symbols,
                delta,
                mode,
            ));
            assert!(!Arc::ptr_eq(&before, &after), "{input}");
        }
    }

    /// Where working a Move out takes longer than a frame, the parts go with
    /// the pointer at every step, and what the Move would leave is worked out
    /// where the pointer rests.
    #[test]
    fn a_move_slow_to_work_out_is_worked_out_where_the_pointer_rests() {
        use rspice_ui_kit::raster::HeadlessContext as _;
        use std::time::Duration;

        let mut state = movable_state();
        state.model.schematic.document_mut_for_test().components[0].name = "R1".to_owned();
        state.model.schematic.session.editor.tool = Tool::MoveSelection;
        state.design.move_selection.armed = true;
        let ctx = egui::Context::default();
        rspice_ui_kit::theme::Theme::default().apply(&ctx);
        for _ in 0..2 {
            let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        }
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        let frame = |state: &mut DesignTestHost, across: i32, time: f64| {
            state.design.move_selection.canvas.preview_delta = Point::new(across, 0);
            let symbols = schematic_symbol_context(state);
            let input = egui::RawInput {
                screen_rect: Some(bounds),
                time: Some(time),
                ..egui::RawInput::default()
            };
            let output = ctx.run_headless(input, |ui| {
                let response = ui.allocate_response(ui.available_size(), egui::Sense::hover());
                let viewport = Viewport {
                    offset: egui::pos2(100.0, 100.0),
                    zoom: 1.0,
                    bounds,
                };
                let parts = &mut canvas_parts(state);
                draw_move_selection_preview(
                    ui.painter(),
                    &response,
                    parts,
                    &viewport,
                    &symbols,
                    None,
                );
            });
            let name = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "R1" => Some(text.pos),
                _ => None,
            });
            name.expect("the part is lettered")
        };
        let is_worked_out = |state: &mut DesignTestHost, across: i32| {
            let symbols = schematic_symbol_context(state);
            let key = TransformPreviewKey::Move {
                delta: Point::new(across, 0),
                mode: state.design.move_selection.mode,
                turns: Vec::new(),
                selection: Box::new(state.model.schematic.session.editor.selection.clone()),
                drawing: state.model.drawing_inputs(&symbols),
            };
            let memo = &state.model.schematic.session.transform_preview;
            memo.current(&key).is_some()
        };

        let _ = frame(&mut state, 20, 0.9);
        let first = frame(&mut state, 20, 1.0);
        assert!(is_worked_out(&mut state, 20));
        let memo = &mut state.model.schematic.session.transform_preview;
        memo.pace.note(Duration::from_secs(1));
        for (across, time) in [(40, 1.02), (60, 1.04), (60, 1.1)] {
            let name = frame(&mut state, across, time);
            assert_eq!(name, first + egui::vec2(across as f32 - 20.0, 0.0));
            assert!(!is_worked_out(&mut state, across), "it is on its way");
        }
        let name = frame(&mut state, 60, 1.15);
        assert_eq!(name, first + egui::vec2(40.0, 0.0));
        assert!(is_worked_out(&mut state, 60));
    }

    /// The held stretch preview follows its delta and drawing too, and what it
    /// holds is the stretch's own change.
    #[test]
    fn the_stretch_preview_is_held_until_an_input_changes() {
        let mut state = movable_state();
        state.model.schematic.session.editor.selection.clear();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_wire_segment(3, 1);
        let target = state
            .model
            .schematic
            .default_stretch_target()
            .expect("a segment to stretch");
        let policy = crate::state::StretchOrthogonalPolicy::default();
        let symbols = schematic_symbol_context(&state);
        let diff = |state: &mut DesignTestHost, delta: Point| {
            held_diff(stretch_preview_diff(
                &mut canvas_parts(state),
                &symbols,
                delta,
                target,
                policy,
            ))
        };
        let first = diff(&mut state, Point::new(0, 20));
        assert!(Arc::ptr_eq(&first, &diff(&mut state, Point::new(0, 20))));
        assert_eq!(
            *first,
            preview::TransformCandidateDiff::between(
                state.model.schematic.document(),
                &stretch_preview_candidate(
                    &canvas_facts(&state),
                    &symbols,
                    Point::new(0, 20),
                    target,
                    policy
                )
                .expect("valid stretch")
                .expect("it changes the wire"),
            )
        );
        assert!(!Arc::ptr_eq(&first, &diff(&mut state, Point::new(0, 40))));
        let held = diff(&mut state, Point::new(0, 40));
        let label = crate::state::NetLabel::new(90, Point::new(900, 900), "FAR");
        let document = state.model.schematic.document_mut_for_test();
        document.net_labels.push(label);
        assert!(!Arc::ptr_eq(&held, &diff(&mut state, Point::new(0, 40))));
    }

    #[test]
    fn wire_preview_snap_resolution_uses_resolved_cell_terminals() {
        let mut state = DesignTestHost::default();
        let mut binding = crate::state::LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&[crate::state::PortSpec {
            name: "IN".to_string(),
            direction: crate::state::PortDirection::In,
        }]);
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(
                crate::state::Component::new(
                    1,
                    ComponentType::CellInstance,
                    crate::state::Point::new(40, 40),
                )
                .with_library_cell(binding),
            );
        let symbol_context = crate::schematic::view::schematic_symbol_context(&state);
        let component = &state.model.schematic.document().components[0];
        let terminal =
            component.terminal_positions_resolved(symbol_context.resolved_symbol(component))[0].1;
        let near_terminal = crate::state::Point::new(terminal.x + 1, terminal.y);
        let viewport = Viewport {
            offset: egui::Pos2::ZERO,
            zoom: 1.0,
            bounds: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(400.0)),
        };

        assert_eq!(
            preview::resolve_wire_preview_snap(
                &preview_view(&state.model),
                &symbol_context,
                &viewport,
                egui::pos2(near_terminal.x as f32, near_terminal.y as f32),
            )
            .expect("resolved terminal acquisition")
            .snapped_position,
            terminal
        );
    }

    #[test]
    fn pending_library_cell_preview_uses_selected_authored_symbol() {
        let mut state = DesignTestHost::default();
        let mut library = crate::state::Library::new("work");
        let mut cell = crate::state::Cell::new("amp");
        cell.add_view(crate::state::View::new(
            "schematic",
            crate::state::ViewType::Schematic,
        ));
        let mut symbol_view = crate::state::View::new("symbol", crate::state::ViewType::Symbol);
        crate::state::SymbolDocument {
            pins: vec![crate::state::SymbolPin::new(
                "OUT",
                crate::state::PortDirection::Out,
                Some(Point::new(40, 0)),
            )],
            ..crate::state::SymbolDocument::default()
        }
        .store_in_view(&mut symbol_view)
        .expect("symbol stores");
        cell.add_view(symbol_view);
        library.add_cell(cell);
        state.model.library_manager.add_library(library);

        let mut binding = crate::state::LibraryCellInstance::new("work", "amp", "schematic");
        binding.bind_interface(&[crate::state::PortSpec {
            name: "OUT".to_owned(),
            direction: crate::state::PortDirection::Out,
        }]);
        state.model.schematic.session.editor.pending_library_cell = Some(
            rspice_schematic_editor::session::placement::PendingLibraryCellPlacement::new(
                binding,
                crate::workbench::app::schematic_editor_request_source(&state),
            ),
        );
        state.model.schematic.session.editor.preview_rotation = crate::state::Rotation::R90;
        state.model.schematic.session.editor.preview_mirror_h = true;
        let context = schematic_symbol_context(&state);

        let component = preview::pending_library_cell_component(
            &state.model.schematic.session.editor,
            Point::new(100, 50),
        )
        .expect("pending component");
        let symbol = context
            .pending_library_symbol()
            .expect("pending authored symbol");

        assert_eq!(component.kind, ComponentType::CellInstance);
        assert_eq!(component.pos, Point::new(100, 50));
        assert_eq!(component.rotation, crate::state::Rotation::R90);
        assert!(component.mirror_h);
        assert_eq!(
            component
                .library_cell
                .as_ref()
                .map(|binding| (binding.library.as_str(), binding.cell.as_str())),
            Some(("work", "amp"))
        );
        assert_eq!(symbol.connectable_pins().count(), 1);
    }
}
