//! Arming the placement cursor with a stimulus.
//!
//! The ADS sources-palette idiom: a stimulus is a part, so picking one arms
//! the cursor and the next click on the canvas draws an instance that follows
//! it. Every door onto that — the Component shelf's Stimulus library section,
//! the Stimulus Library workspace, the schematic's own menu — comes through
//! here, so there is one refusal vocabulary and one console line for all of
//! them.

use crate::state::{PendingStimulusPlacement, Tool};
use crate::workbench::app_state::Model;
use crate::workbench::state::{WorkbenchSession, Workspace};

/// Arm the next placement with one stimulus.
///
/// Returns the refusal sentence when there is nothing to arm: the caller shows
/// it where the reader asked, rather than this pushing a console line for a
/// failure the reader is standing in front of.
pub fn arm_placement_from_definition(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
) -> Result<(), String> {
    if model.schematic_edit_read_only() {
        return Err(format!(
            "The active schematic view is read-only, so '{name}' cannot be placed on it. Reopen \
             the view in an editable context first."
        ));
    }
    let Some(definition) = model.workspace.content.stimulus_library.by_name(name) else {
        return Err(format!(
            "This project defines no '{name}', so there is no stimulus to place."
        ));
    };
    let placement = PendingStimulusPlacement::of(definition);
    let reference = definition.kind().letter().to_owned();
    let armed = placement.definition().to_owned();

    model
        .schematic
        .arm_tool(Tool::Place(placement.component_type));
    model.schematic.session.editor.pending_stimulus = Some(placement);
    wb.activate(Workspace::Design);
    wb.prompt(format!(
        "{reference}\u{2026} from {armed} follows the pointer; click to place, Esc cancels."
    ));
    Ok(())
}
