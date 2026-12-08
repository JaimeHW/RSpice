//! The verbs that act on a placed source: Use, Make local copy, Save as
//! stimulus, Place and Show.
//!
//! Use and Make local copy are the model's own transactions
//! ([`Model::use_stimulus`], [`Model::make_local_copy`]): every surface that
//! offers them — the component's menu, Component Properties, the library —
//! comes through here, so one action is one undo step and one sentence
//! wherever it is asked for.

use super::{design_users, selected};
use crate::workbench::app_state::Model;
use crate::workbench::state::{StimulusEditorState, WorkbenchSession};

/// The one independent source selected on the drawing in front, when exactly
/// one is: what the source verbs of the palette and the menus act on.
#[must_use]
pub(crate) fn selected_source(model: &Model) -> Option<&crate::state::Component> {
    let id = model
        .schematic
        .session
        .editor
        .selection
        .single_component()?;
    model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.id == id)
        .filter(|component| {
            crate::simulation::stimulus_realize::is_independent_source(component.kind)
        })
}

/// The stimulus the selected source follows, when the library holds it.
#[must_use]
pub(crate) fn selected_source_stimulus(model: &Model) -> Option<String> {
    let source = selected_source(model)?;
    model
        .workspace
        .content
        .stimulus_library
        .drive_of(source)
        .stimulus()
        .map(|stimulus| stimulus.name().to_owned())
}

/// Why a source verb cannot act on the selection now, or `None` when it can.
#[must_use]
pub(crate) fn source_verb_refusal(model: &Model, needs_stimulus: bool) -> Option<&'static str> {
    if selected_source(model).is_none() {
        return Some("select one independent source");
    }
    if needs_stimulus {
        return selected_source_stimulus(model)
            .is_none()
            .then_some("the selected source follows no stimulus");
    }
    model
        .schematic_edit_read_only()
        .then_some("the active schematic is read-only")
}

/// Open the Use or Save half of the stimulus link dialog over the selected
/// source.
pub(crate) fn link_selected_source(
    link: &mut crate::workbench::app::dialogs::stimulus_link::StimulusLinkDialogState,
    model: &Model,
    wb: &mut WorkbenchSession,
    mode: crate::workbench::app::dialogs::stimulus_link::StimulusLinkMode,
) {
    let Some(component_id) = selected_source(model).map(|source| source.id) else {
        return;
    };
    if let Err(refusal) = crate::workbench::app::dialogs::stimulus_link::open_stimulus_link(
        link,
        model,
        component_id,
        mode,
    ) {
        wb.prompt(refusal);
    }
}

/// Give the selected follower its stimulus's values as its own.
pub(crate) fn make_selected_source_local(model: &mut Model, wb: &mut WorkbenchSession) {
    if let Some(component_id) = selected_source(model).map(|source| source.id) {
        make_local_copy(model, wb, component_id);
    }
}

/// Show the stimulus the selected source follows in the Stimulus Library.
pub(crate) fn open_selected_source_stimulus(
    selected_definition: &mut Option<String>,
    model: &Model,
    wb: &mut WorkbenchSession,
) {
    if let Some(name) = selected_source_stimulus(model) {
        crate::workbench::app::dialogs::stimulus_link::show_stimulus_definition(
            selected_definition,
            wb,
            &name,
        );
    }
}

/// Give one follower its stimulus's values as its own, and say what
/// happened where the reader is looking.
pub(crate) fn make_local_copy(model: &mut Model, wb: &mut WorkbenchSession, component_id: u64) {
    match model.make_local_copy(component_id) {
        Ok(line) | Err(line) => wb.prompt(line),
    }
}

/// Arm the next placement with the selected stimulus.
///
/// A stimulus with an unapplied draft is armed anyway, and the status bar
/// says the placed source follows what the library holds. Refusing would be
/// the wrong trade: the reader asked to place the stimulus, and a verb that
/// declines rather than stating what it did sends them looking for a setting.
pub fn place_selected_definition(
    selection: Option<&str>,
    editor: &StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection, model) else {
        return;
    };
    match crate::workbench::app::arm_placement_from_definition(model, wb, &name) {
        // Issued after arming, so it replaces the arming prompt rather than
        // being replaced by it: what the placed source will follow is the news.
        Ok(()) if editor.is_dirty(&name) => wb.prompt(format!(
            "The placed source follows '{name}' as the library holds it; apply your edits to \
             change what it drives."
        )),
        Ok(()) => {}
        Err(refusal) => wb.prompt(refusal),
    }
}

/// Show the first source the active plan reaches that follows the selected
/// stimulus, on the drawing.
pub(crate) fn show_user_on_schematic(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection, model) else {
        return;
    };
    let Some(first) = design_users(model, &name).first().cloned() else {
        return;
    };
    crate::workbench::app::actions::reveal::placed_instance_in(
        model,
        wb,
        first.source.occurrence.as_ref(),
        first.source.component_id,
    );
}
