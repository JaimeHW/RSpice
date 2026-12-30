//! The canvas's gesture commits, for tests outside the canvas that drive an
//! edit the way the pointer does.
//!
//! Each function is the call the canvas makes once a gesture lands: a click
//! with a placement or junction tool armed, Enter on an armed Move or
//! Stretch, the frames of a drag on a selected part. Each takes the canvas
//! frame a pass draws over, and each step its own parts, as the canvas does.
//! A test that calls these runs the edit the user's gesture runs, without
//! painting a canvas.

use super::{
    CanvasFrame, interaction, move_interaction, schematic_symbol_context, selection_drag,
    stretch_interaction,
};
use crate::state::{ComponentType, Point};
use rspice_schematic_editor::view::pointer_target::PointerTarget;
use rspice_schematic_editor::view::selection_drag::SelectionDragAction;

/// A click with the placement tool for `component_type` armed, landing at
/// `at` on the grid.
pub fn place_component(frame: &mut CanvasFrame<'_>, component_type: ComponentType, at: Point) {
    interaction::place_component(&mut frame.parts(), component_type, at);
}

/// A click with the junction tool at `at`: it adds a dot where two
/// conductors meet, or takes away the one already there.
pub fn click_junction(frame: &mut CanvasFrame<'_>, at: Point) {
    interaction::handle_junction_click(&mut frame.parts(), at);
}

/// A plain click with the probe tool at `at`: the signal there joins the
/// plot, and when the last run does not hold it an editable view saves it
/// and keeps a probe flag for it.
pub fn click_probe(frame: &mut CanvasFrame<'_>, at: Point) {
    let symbols = schematic_symbol_context(&*frame.model);
    interaction::handle_probe_click(
        &mut frame.parts(),
        at,
        &symbols,
        super::requests::ProbePlot::Show,
    );
}

/// A drag with the probe tool from `plus` to `minus`: the voltage between
/// the two nets goes on the plot.
pub fn drag_probe(frame: &mut CanvasFrame<'_>, plus: Point, minus: Point) {
    let symbols = schematic_symbol_context(&*frame.model);
    interaction::probe_difference(&mut frame.parts(), plus, minus, &symbols);
}

/// Enter on an armed Move whose preview stands at its current delta.
pub fn commit_move(frame: &mut CanvasFrame<'_>) {
    let symbols = schematic_symbol_context(&*frame.model);
    move_interaction::commit_armed_move_selection(&mut frame.parts(), &symbols);
}

/// Enter on an armed Stretch whose preview stands at its current delta.
pub fn commit_stretch(frame: &mut CanvasFrame<'_>) {
    let symbols = schematic_symbol_context(&*frame.model);
    stretch_interaction::commit_armed_stretch_selection(&mut frame.parts(), &symbols);
}

/// Press on `target` at `from`, drag through each of `steps` (offsets from
/// `from`, one frame each) and release: one whole drag of the selection.
pub fn drag_selection(
    frame: &mut CanvasFrame<'_>,
    ctx: &egui::Context,
    target: PointerTarget,
    from: Point,
    steps: &[Point],
) {
    let symbols = schematic_symbol_context(&*frame.model);
    let begin = SelectionDragAction::BeginSelection {
        target,
        position: from,
        add: false,
    };
    selection_drag::dispatch(&mut frame.parts(), ctx, &symbols, begin);
    let Some(operation_id) = frame.model.schematic.pending_operation_id() else {
        return;
    };
    let mut last = from;
    for step in steps {
        let position = Point::new(from.x + step.x, from.y + step.y);
        let movement = SelectionDragAction::MoveSelection {
            operation_id,
            from: last,
            delta: Point::new(position.x - last.x, position.y - last.y),
            position,
        };
        selection_drag::dispatch(&mut frame.parts(), ctx, &symbols, movement);
        last = position;
    }
    let finish = SelectionDragAction::Finish { operation_id };
    selection_drag::dispatch(&mut frame.parts(), ctx, &symbols, finish);
}
