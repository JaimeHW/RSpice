//! The library's verbs: New, Duplicate, Delete, Rename and field edits.
//!
//! Every one of them acts on the project's stimuli and the instrument's open
//! drafts, and nothing else; none of them takes the application.
//!
//! Editing is through [`DefinitionDraft`]: the working record changes, the
//! history gets one entry, and the library document is untouched until Apply
//! writes it. That is what makes Ctrl+Z on this workspace mean "step my edit
//! back" rather than "undo whatever the application did last". Every source
//! that follows a stimulus reads it, so an applied edit reaches them at once.

use super::selected;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::properties::PropertyEditorSchema;
use crate::state::stimulus_library::definition::{
    StimulusDefinitionError, StimulusFamily, StimulusKind, StoredDataFile,
};
use crate::ui::accessibility::counted;
use crate::workbench::app_state::Model;
use crate::workbench::state::write_field;
use crate::workbench::state::{DefinitionDraft, StimulusEditorState, WorkbenchSession};

/// The type a new stimulus opens on.
///
/// A pulse, because it is the shape with the most authored fields and the one
/// whose defaults produce a visible waveform immediately; the identity band
/// retargets type and quantity in one click.
const NEW_DEFINITION_FAMILY: crate::state::ComponentType =
    crate::state::ComponentType::VoltageSourcePulse;

/// Create a stimulus, select it, and leave the reader in its name field.
pub(crate) fn new_definition(
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    match model.workspace.content.stimulus_library.new_definition(
        NEW_DEFINITION_FAMILY,
        crate::state::stimulus_library::now_unix_ms,
    ) {
        Ok(definition) => {
            let name = definition.name().to_owned();
            *selection = Some(name.clone());
            editor.focus_name();
            wb.prompt(format!("Stimulus '{name}' created."));
        }
        Err(error) => wb.prompt(error.to_string()),
    }
}

/// Copy the selected stimulus into a new one of its own.
///
/// The copy is a new stimulus with its own id: nothing that follows the
/// original follows the copy.
pub(crate) fn duplicate_definition(
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection.as_deref(), model) else {
        return;
    };
    let Some(id) = super::stimulus_named(model, &name) else {
        return;
    };
    match model
        .workspace
        .content
        .stimulus_library
        .duplicate(id, crate::state::stimulus_library::now_unix_ms)
    {
        Ok(copy) => {
            let copy = copy.name().to_owned();
            *selection = Some(copy.clone());
            wb.prompt(format!("Stimulus '{name}' duplicated as '{copy}'."));
        }
        Err(error) => wb.prompt(error.to_string()),
    }
}

/// Remove the selected stimulus, when nothing in the project follows it.
///
/// A source following a stimulus holds none of the values it drives, so
/// deleting a stimulus in use would leave its users driving nothing. It is
/// refused instead, naming them, until each is given its own copy or another
/// stimulus.
pub(crate) fn delete_definition(
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection.as_deref(), model) else {
        return;
    };
    let Some(id) = super::stimulus_named(model, &name) else {
        return;
    };
    if let Some(refusal) = delete_refusal(model, &name) {
        wb.prompt(refusal);
        return;
    }
    if model
        .workspace
        .content
        .stimulus_library
        .delete(id)
        .is_none()
    {
        return;
    }
    editor.close(&name);
    *selection = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .first()
        .map(|definition| definition.name().to_owned());
    model.record(
        LogSeverity::Info,
        LogSource::Studio,
        format!("Stimulus '{name}' deleted."),
    );
}

/// Why the stimulus `name` cannot be deleted: the sources that follow it,
/// across every cell view of the project.
fn delete_refusal(model: &Model, name: &str) -> Option<String> {
    let id = super::stimulus_named(model, name)?;
    let users = model.stimulus_users(id);
    if users.is_empty() {
        return None;
    }
    let references = users
        .iter()
        .map(|user| format!("{} in {}", user.reference, user.cell_view.display_path()))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "'{name}' cannot be deleted while {} it ({references}). Make each a local copy or use \
         another stimulus on it first.",
        counted(users.len(), "source follows", "sources follow")
    ))
}

/// Whether deleting the selection needs to be confirmed first, and what the
/// question says: unapplied work is discarded by a delete.
#[must_use]
pub(crate) fn delete_needs_confirmation(
    selection: Option<&str>,
    editor: &StimulusEditorState,
    model: &Model,
) -> Option<String> {
    let name = selection?;
    if delete_refusal(model, name).is_some() {
        // The delete itself is refused, and says why; there is nothing to
        // confirm.
        return None;
    }
    editor.is_dirty(name).then(|| {
        format!(
            "'{name}' has edits that have not been applied. Deleting the stimulus discards them."
        )
    })
}

/// Write the draft to the library.
///
/// A rename is written here too, as a rename of the library's own record; the
/// sources that follow the stimulus follow its id, so they follow it under its
/// new name. A quantity change is refused while anything follows the
/// stimulus: a voltage source cannot be driven by a current.
pub fn apply_draft(
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = selected(selection.as_deref(), model) else {
        return;
    };
    let Some(saved) = model
        .workspace
        .content
        .stimulus_library
        .by_name(&name)
        .cloned()
    else {
        return;
    };
    let draft = editor.draft_for(&saved);
    if !draft.is_dirty() {
        return;
    }
    let applied = draft.to_apply(crate::state::stimulus_library::now_unix_ms);
    let users = model.stimulus_users(saved.id()).len();
    if applied.kind() != saved.kind() && users > 0 {
        wb.prompt(
            StimulusDefinitionError::QuantityInUse {
                name: saved.name().to_owned(),
                followers: users,
            }
            .to_string(),
        );
        return;
    }
    if let Err(error) = model
        .workspace
        .content
        .stimulus_library
        .replace(applied.clone())
    {
        wb.prompt(error.to_string());
        return;
    }
    if applied.component_type() != saved.component_type() {
        model.retype_followers(saved.id());
    }
    let renamed = applied.name().to_owned();
    if !renamed.eq_ignore_ascii_case(&name) {
        editor.rename_key(&name, &renamed);
    }
    editor.draft_for(&applied).applied(applied);
    *selection = Some(renamed.clone());
    model.record(
        LogSeverity::Info,
        LogSource::Studio,
        if users == 0 {
            format!("Stimulus '{renamed}' saved.")
        } else {
            format!(
                "Stimulus '{renamed}' saved; {} it.",
                counted(users, "source follows", "sources follow")
            )
        },
    );
}

/// Throw the draft away, as one undoable step.
pub(crate) fn revert_draft(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
) {
    with_draft(selection, editor, model, DefinitionDraft::revert);
}

/// Step the selected stimulus's draft back, if it has one.
pub fn undo_draft(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
) -> bool {
    let mut stepped = false;
    with_draft(selection, editor, model, |draft| stepped = draft.undo());
    stepped
}

/// Step the selected stimulus's draft forward, if it has one.
pub(crate) fn redo_draft(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
) -> bool {
    let mut stepped = false;
    with_draft(selection, editor, model, |draft| stepped = draft.redo());
    stepped
}

/// Rename the working record.
pub fn edit_name(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
    name: &str,
) {
    with_draft(selection, editor, model, |draft| {
        draft.edit(|working| {
            let _ = working.rename(name.trim());
        });
    });
}

/// Switch the waveform type. The level, the small-signal drive and every
/// field the two types share are kept; undo restores the rest.
pub fn edit_family(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
    family: StimulusFamily,
) {
    with_draft(selection, editor, model, |draft| {
        draft.edit(|working| *working = working.with_family(family));
    });
}

/// Switch the driven quantity, keeping the shape.
pub(crate) fn edit_kind(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
    kind: StimulusKind,
) {
    with_draft(selection, editor, model, |draft| {
        draft.edit(|working| *working = working.with_kind(kind));
    });
}

/// Write one waveform field, in the instance's own spelling.
pub fn edit_field(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
    field: &str,
    value: &str,
) {
    with_draft(selection, editor, model, |draft| {
        draft.edit(|working| write_field(working, field, value));
    });
}

/// Import a data file and store its bytes in the stimulus.
///
/// The line names the file and the project keeps a copy of it, which is what
/// lets a project that has been zipped and mailed still describe the same run.
pub(crate) fn import_data_file(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
) {
    let data_root = model
        .workspace
        .content
        .project
        .data_root()
        .map(std::path::Path::to_path_buf);
    let picked = crate::properties::tabbed_dialog::attach_data_file(data_root.as_deref());
    let reference = match picked {
        Ok(Some(reference)) => reference,
        Ok(None) => return,
        Err(error) => {
            model.record(
                LogSeverity::Error,
                LogSource::Studio,
                format!("Data file import failed: {error}"),
            );
            return;
        }
    };
    let absolute = match data_root.as_deref() {
        Some(root) if !std::path::Path::new(&reference).is_absolute() => root.join(&reference),
        _ => std::path::PathBuf::from(&reference),
    };
    let bytes = match std::fs::read(&absolute) {
        Ok(bytes) => bytes,
        Err(error) => {
            model.record(
                LogSeverity::Error,
                LogSource::Studio,
                format!(
                    "Data file import failed: cannot read '{}': {error}",
                    absolute.display()
                ),
            );
            return;
        }
    };
    let name = absolute
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| reference.clone());
    // Asked of the engine's own loader, before anything is stored: a
    // stimulus that kept bytes the engine refuses would preview as nothing
    // and block every run that follows it.
    if let Some(refusal) =
        crate::simulation::table_route::engine_refusal(&absolute.to_string_lossy())
    {
        model.record(
            LogSeverity::Error,
            LogSource::Studio,
            format!("Data file import failed: '{name}' is not a table the engine reads: {refusal}"),
        );
        return;
    }
    let stored = match stored_data_file(&reference, bytes) {
        Ok(stored) => stored,
        Err(refusal) => {
            model.record(
                LogSeverity::Error,
                LogSource::Studio,
                format!("Data file import failed: {refusal}"),
            );
            return;
        }
    };
    let stored_bytes = stored.bytes().len();
    with_draft(selection, editor, model, |draft| {
        draft.edit(|working| {
            write_field(working, "file", &reference);
            working.data_file = Some(stored.clone());
        });
    });
    model.record(
        LogSeverity::Info,
        LogSource::Studio,
        format!("Stored '{name}' ({stored_bytes} B) in the stimulus."),
    );
}

/// One picked file as a stimulus's stored table, under the reference its
/// line names, or why it is not one.
///
/// The picker offers CSV and WAV, because the engine's `PWL FILE` loader reads
/// both — but a PWL file stimulus stores the *text* of a table, and a WAV is
/// samples in a binary container. Reading one as text surfaces as an
/// operating-system decoding error naming a byte offset, which tells the
/// reader nothing about what they picked, so the refusal is stated here in the
/// product's own terms and the draft is left exactly as it was.
pub(crate) fn stored_data_file(reference: &str, bytes: Vec<u8>) -> Result<StoredDataFile, String> {
    let file_name = reference.rsplit(['/', '\\']).next().unwrap_or(reference);
    if std::str::from_utf8(&bytes).is_err() {
        return Err(format!(
            "'{file_name}' is not a text PWL table; a PWL FILE stimulus stores time/value text"
        ));
    }
    Ok(StoredDataFile::new(reference, bytes))
}

/// Audit every stimulus in the library and report the totals.
pub(crate) fn validate_library(
    editor: &StimulusEditorState,
    registry: &PropertyEditorSchema,
    model: &mut Model,
) {
    let definitions = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .to_vec();
    let mut errors = 0_usize;
    let mut advisories = 0_usize;
    for definition in &definitions {
        let record = editor
            .draft(definition.name())
            .map_or_else(|| definition.clone(), |draft| draft.working().clone());
        if crate::simulation::stimulus_realize::definition_card_text(&record, ["p", "n"]).is_err() {
            errors += 1;
        }
        for finding in super::contract_findings(registry, &record) {
            if finding.strength == crate::state::ContractStrength::Refusal {
                errors += 1;
            } else {
                advisories += 1;
            }
        }
    }
    model.record(
        LogSeverity::Info,
        LogSource::Studio,
        format!(
            "Stimulus library checked: {}, {}, {}.",
            counted(definitions.len(), "stimulus", "stimuli"),
            counted(errors, "error", "errors"),
            counted(advisories, "advisory", "advisories")
        ),
    );
}

/// Whether the selected stimulus has an unapplied draft.
#[must_use]
pub(crate) fn selected_draft_is_dirty(
    selection: Option<&str>,
    editor: &StimulusEditorState,
) -> bool {
    selection.is_some_and(|name| editor.is_dirty(name))
}

/// Run one edit against the selected stimulus's draft.
fn with_draft(
    selection: Option<&str>,
    editor: &mut StimulusEditorState,
    model: &Model,
    edit: impl FnOnce(&mut DefinitionDraft),
) {
    let Some(name) = selected(selection, model) else {
        return;
    };
    let Some(saved) = model
        .workspace
        .content
        .stimulus_library
        .by_name(&name)
        .cloned()
    else {
        return;
    };
    edit(editor.draft_for(&saved));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shared picker offers WAV as well as CSV, so a binary pick is a
    /// thing a reader can do. It is refused by what it is rather than by the
    /// byte offset a decoder happened to stop at.
    #[test]
    fn a_binary_pick_is_refused_as_not_a_text_table() {
        let refusal = stored_data_file("captures/bridge_capture.wav", vec![0x52, 0x49, 0xff, 0xfe])
            .expect_err("a WAV is not a PWL table");
        assert_eq!(
            refusal,
            "'bridge_capture.wav' is not a text PWL table; a PWL FILE stimulus stores time/value \
             text"
        );
    }

    #[test]
    fn a_text_table_is_stored_with_its_own_bytes_under_its_reference() {
        let stored = stored_data_file("data/step.csv", b"0 0\n1e-9 1\n".to_vec()).expect("stored");
        assert_eq!(stored.reference(), "data/step.csv");
        assert_eq!(stored.bytes(), b"0 0\n1e-9 1\n");
        assert!(stored.is_for("data/step.csv"));
        assert!(!stored.is_for("data/other.csv"));
    }
}
