//! Arming the placement cursor with a stimulus.
//!
//! The ADS sources-palette idiom: a stimulus is a part, so picking one arms
//! the cursor and the next click on the canvas draws an instance that follows
//! it. Every door onto that — the Component shelf's Stimulus library section,
//! the Stimulus Library workspace, the schematic's own menu — comes through
//! here, so there is one refusal vocabulary and one console line for all of
//! them.

use crate::state::{ComponentType, PendingStimulusPlacement, Tool, ViewType};
use crate::workbench::app_state::Model;
use crate::workbench::state::{WorkbenchSession, Workspace};

/// Why no stimulus can be placed now, as the Design workspace's own Place
/// commands say it, or `None` when one can.
///
/// A source is placed on the schematic or testbench in front in Design. A
/// symbol, a Verilog-A view or a project read from a deck with nothing drawn
/// has no canvas a source can go on, so arming one there would hand the
/// reader a cursor that places nothing.
#[must_use]
pub fn placement_refusal(model: &Model) -> Option<&'static str> {
    let schematic_in_front = matches!(
        model.workspace.content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    ) && !model.is_netlist_first_without_schematic();
    if !schematic_in_front {
        return Some("open an editable schematic or testbench");
    }
    model
        .schematic_edit_read_only()
        .then_some("the active schematic is read-only")
}

/// Why the source armed for `kind` must not be placed at this click, or `None`
/// when it may be.
///
/// The stimulus is checked when the click lands, not only when it was armed:
/// between the two the reader can delete it in the library, and a source
/// born following a stimulus the project no longer holds would drive nothing.
#[must_use]
pub fn armed_stimulus_refusal(model: &Model, kind: ComponentType) -> Option<String> {
    let armed = model
        .schematic
        .session
        .editor
        .pending_stimulus
        .as_ref()
        .filter(|armed| armed.component_type == kind)?;
    model
        .workspace
        .content
        .stimulus_library
        .get(armed.stimulus)
        .is_none()
        .then(|| {
            format!(
                "Nothing was placed: this project no longer has the stimulus '{}'.",
                armed.definition()
            )
        })
}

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
    if let Some(refusal) = placement_refusal(model) {
        return Err(format!("'{name}' cannot be placed: {refusal}."));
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
