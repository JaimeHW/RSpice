//! Placement and document authority for a named pin sequence.

use super::{CanvasParts, Point};
use crate::state::PendingPortSequence;
use crate::workbench::app::schematic::stale_arm::PINS;

/// Place the next name of the armed sequence, and stay armed until the names
/// run out.
///
/// A refusal — a name taken since the form was filled, an order that moved —
/// keeps the sequence: the reader can undo whatever took the name, or click
/// again somewhere the model accepts. A *document* change ends it, because the
/// pins were named for a cell that is no longer the one on screen.
pub(super) fn place_pending_port(state: &mut CanvasParts<'_>, grid_pos: Point) {
    let Some(sequence) = state
        .model
        .schematic
        .session
        .editor
        .pending_port_sequence
        .clone()
    else {
        state.prompt("Pin placement ended: no names are armed.");
        state.model.schematic.cancel_tool();
        return;
    };
    // A sequence started on another drawing stops, and a notice says why.
    if state.schematic_edit_read_only() || !placement_authority_matches(state, &sequence) {
        let current = super::super::requests::editor_request_source(state);
        let armed = sequence
            .authority
            .as_ref()
            .map(|authority| authority.source());
        let notice = PINS.stopped_elsewhere(armed, &current, state.model);
        state.model.report_warning("Pin placement ended", notice);
        state.model.schematic.cancel_tool();
        return;
    }
    let Some(pending) = sequence.next_placement(
        state.model.schematic.topology_version(),
        state.model.schematic.next_interface_order(),
    ) else {
        state.model.schematic.cancel_tool();
        return;
    };
    let name = pending.name.clone();
    match state.model.schematic.place_pending_port(grid_pos, pending) {
        Ok(stable_id) => {
            state.model.schematic.session.editor.selection.clear();
            let more = state
                .model
                .schematic
                .session
                .editor
                .pending_port_sequence
                .as_mut()
                .is_some_and(PendingPortSequence::advance);
            if !more {
                state.model.schematic.cancel_tool();
            }
            state.sync_active_schematic_to_workspace();
            state.prompt(format!("Placed pin {name}."));
            log::info!("Placed interface port {name} as {stable_id} at {grid_pos:?}");
        }
        // A name taken since the sequence was armed: it stays armed.
        Err(error) => state.model.report_warning(
            format!("Pin {name} not placed"),
            super::notice_sentence(&error.to_string()),
        ),
    }
}

/// `true` when the armed sequence names the document the click landed in.
fn placement_authority_matches(state: &CanvasParts<'_>, sequence: &PendingPortSequence) -> bool {
    sequence.authority.as_ref().is_some_and(|authority| {
        authority.matches(&super::super::requests::editor_request_source(state))
    })
}
