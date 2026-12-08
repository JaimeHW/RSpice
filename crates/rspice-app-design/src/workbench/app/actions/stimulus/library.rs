//! The library's verbs: New, Duplicate, Delete, Rename and field edits.
//!
//! Every one of them changes the project's stimuli at once, as one step of
//! the project's Undo ([`Model::publish_stimulus_library`]): there is no copy
//! of a stimulus to apply. A project opened read-only refuses each of them
//! with the notice's sentence, as every other workspace does. Every source
//! that follows a stimulus reads it, so an edit reaches them at once.

use super::selected;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::properties::PropertyEditorSchema;
use crate::state::StimulusLibrary;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusDefinitionError, StimulusFamily, StimulusId, StimulusKind,
    StoredDataFile,
};
use crate::ui::accessibility::counted;
use crate::workbench::app_state::Model;
use crate::workbench::state::{
    NAME_FIELD, StimulusEditorState, WorkbenchSession, point_slot, write_field,
};

/// The one answer that deletes a stimulus sources follow, saying what it
/// does to them.
pub const DELETE_IN_USE: &str = "Make them local copies and delete";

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
    let mut library = model.workspace.content.stimulus_library.clone();
    let name = match library.new_definition(
        NEW_DEFINITION_FAMILY,
        crate::state::stimulus_library::now_unix_ms,
    ) {
        Ok(definition) => definition.name().to_owned(),
        Err(error) => {
            wb.prompt(error.to_string());
            return;
        }
    };
    if publish(model, wb, library, format!("new stimulus {name}")) {
        *selection = Some(name);
        editor.focus_name();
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
    let mut library = model.workspace.content.stimulus_library.clone();
    let copy = match library.duplicate(id, crate::state::stimulus_library::now_unix_ms) {
        Ok(copy) => copy.name().to_owned(),
        Err(error) => {
            wb.prompt(error.to_string());
            return;
        }
    };
    if publish(model, wb, library, format!("duplicate stimulus {name}")) {
        *selection = Some(copy);
    }
}

/// Delete the selected stimulus, the one way every route deletes one: the
/// toolbar, the palette, the menu, the identity band and the Delete key.
///
/// A stimulus nothing follows goes at once. One that sources follow asks
/// first, naming them, because each of them is given the values it drives as
/// its own; the question is [`delete_question`], answered by
/// [`delete_definition`]. Either way it is one step Undo takes back.
pub(crate) fn request_delete(
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(id) =
        selected(selection.as_deref(), model).and_then(|name| super::stimulus_named(model, &name))
    else {
        return;
    };
    // Refused before anything is asked: a question whose answer is then
    // refused would have asked for nothing.
    if let Some(refusal) = model.stimuli_refusal() {
        wb.prompt(refusal);
        return;
    }
    if model.stimulus_users(id).is_empty() {
        delete_definition(id, selection, model, wb);
    } else {
        editor.ask_before_deleting(id);
    }
}

/// What deleting a stimulus in use asks: its name, and one line per source
/// that follows it, with the cell view it is drawn in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteQuestion {
    /// The stimulus's name.
    pub name: String,
    /// What deleting it does to its users.
    pub consequence: String,
    /// Each user, `V1 in lib/cell/schematic`.
    pub users: Vec<String>,
}

/// The question deleting `stimulus` asks, or `None` when nothing follows it
/// or the library no longer holds it.
#[must_use]
pub fn delete_question(model: &Model, stimulus: StimulusId) -> Option<DeleteQuestion> {
    let held = model.workspace.content.stimulus_library.get(stimulus)?;
    let users = model.stimulus_users(stimulus);
    if users.is_empty() {
        return None;
    }
    let in_test = match super::design_users(model, held.name()).len() {
        0 => "None of them is in this test.".to_owned(),
        1 => "1 of them is in this test.".to_owned(),
        count => format!("{count} of them are in this test."),
    };
    let consequence = format!(
        "{} it. Each keeps the waveform it drives now as its own values. {in_test}",
        counted(users.len(), "source follows", "sources follow")
    );
    Some(DeleteQuestion {
        name: held.name().to_owned(),
        consequence,
        users: users
            .iter()
            .map(|user| format!("{} in {}", user.reference, user.cell_view.display_path()))
            .collect(),
    })
}

/// Delete `stimulus`, giving every source that follows it its values as its
/// own in the same step, and select the first stimulus left.
pub(crate) fn delete_definition(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(name) = model
        .workspace
        .content
        .stimulus_library
        .get(stimulus)
        .map(|held| held.name().to_owned())
    else {
        return;
    };
    match model.delete_stimulus(stimulus) {
        Ok(_) => {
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
        Err(refusal) => wb.prompt(refusal),
    }
}

/// Rename the selected stimulus. The sources that follow it follow its id,
/// so they follow it under its new name.
pub fn edit_name(
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
) {
    let Some(id) =
        selected(selection.as_deref(), model).and_then(|held| super::stimulus_named(model, &held))
    else {
        return;
    };
    rename(id, selection, model, wb, name);
}

/// Rename `stimulus`, keeping the selection on it when it was the selected
/// one. A name the library refuses is said why, and nothing changes.
fn rename(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
) {
    let name = name.trim();
    let mut library = model.workspace.content.stimulus_library.clone();
    let Some(old) = library.get(stimulus).map(|held| held.name().to_owned()) else {
        return;
    };
    if old == name {
        return;
    }
    if let Err(error) = library.rename(stimulus, name) {
        wb.prompt(error.to_string());
        return;
    }
    let was_selected = selection
        .as_deref()
        .is_some_and(|current| current.eq_ignore_ascii_case(&old));
    if publish(model, wb, library, format!("rename stimulus {old}")) && was_selected {
        *selection = Some(name.to_owned());
    }
}

/// Switch the selected stimulus's waveform type. The level, the
/// small-signal drive and every field the two types share are kept; Undo
/// restores the rest. Every follower is drawn as the new type.
pub fn edit_family(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    family: StimulusFamily,
) {
    edit_selected(selection, model, wb, "change the type of", |held| {
        *held = held.with_family(family);
        Ok(())
    });
}

/// Switch the selected stimulus's driven quantity, keeping the shape.
/// Refused while anything follows it: a voltage source cannot be driven by a
/// current.
pub(crate) fn edit_kind(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    kind: StimulusKind,
) {
    let Some(id) = selected(selection, model).and_then(|name| super::stimulus_named(model, &name))
    else {
        return;
    };
    let followers = model.stimulus_users(id).len();
    edit_stimulus(model, wb, id, "change the quantity of", |held| {
        if followers > 0 && held.kind() != kind {
            return Err(StimulusDefinitionError::QuantityInUse {
                name: held.name().to_owned(),
                followers,
            }
            .to_string());
        }
        *held = held.with_kind(kind);
        Ok(())
    });
}

/// Write one field of the stimulus `stimulus`, in the instance's own
/// spelling, as one step.
pub fn edit_field(
    stimulus: StimulusId,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    field: &str,
    value: &str,
) {
    edit_stimulus(model, wb, stimulus, "edit", |held| {
        write_field(held, field, value);
        Ok(())
    });
}

/// Commit a field the reader has left, drawn for `stimulus`: `typed` is the
/// field's name and the text it shows.
///
/// The field's widget is one widget whichever stimulus is on screen, so it
/// can report leaving after the selection has moved on, showing the new
/// stimulus's value. What was typed into the stimulus before belongs to that
/// one, and is what is committed; the widget's text is the new stimulus's own
/// and commits nothing.
///
/// A cell of a PWL table commits only what is pending in it. With nothing
/// pending, a verb has committed it already, and Add or Delete may have
/// moved another point into its slot.
pub fn commit_field(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    typed: (&str, &str),
) {
    let (field, value) = typed;
    match editor.take_field() {
        Some(edit) if edit.field == field && edit.stimulus != stimulus => {
            write_typed(
                edit.stimulus,
                selection,
                model,
                wb,
                (&edit.field, &edit.text),
            );
        }
        Some(edit) if edit.field != field => {
            write_typed(
                edit.stimulus,
                selection,
                model,
                wb,
                (&edit.field, &edit.text),
            );
            write_typed(stimulus, selection, model, wb, typed);
        }
        None if point_slot(field).is_some() => {}
        _ => write_typed(stimulus, selection, model, wb, (field, value)),
    }
}

/// Commit the field being typed into, if any, to the stimulus it belongs to.
///
/// Every route away from a field comes here first: another stimulus
/// selected, a command, a workspace change, Save, Close and Exit. A field
/// that still says what the stimulus holds commits nothing.
pub fn commit_pending_field(
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    if let Some(edit) = editor.take_field() {
        write_typed(
            edit.stimulus,
            selection,
            model,
            wb,
            (&edit.field, &edit.text),
        );
    }
}

/// Write one typed field into `stimulus`: its name through the library's
/// rename, which keeps the selection on it, and any other field as an edit.
fn write_typed(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    (field, value): (&str, &str),
) {
    if field == NAME_FIELD {
        rename(stimulus, selection, model, wb, value);
    } else {
        edit_field(stimulus, model, wb, field, value);
    }
}

/// Import a data file and store its bytes in the selected stimulus.
///
/// The line names the file and the project keeps a copy of it, which is what
/// lets a project that has been zipped and mailed still describe the same run.
pub(crate) fn import_data_file(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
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
    let imported = edit_selected(selection, model, wb, "import a data file into", |held| {
        write_field(held, "file", &reference);
        held.data_file = Some(stored);
        Ok(())
    });
    if imported {
        model.record(
            LogSeverity::Info,
            LogSource::Studio,
            format!("Stored '{name}' ({stored_bytes} B) in the stimulus."),
        );
    }
}

/// One picked file as a stimulus's stored table, under the reference its
/// line names, or why it is not one.
///
/// The picker offers CSV and WAV, because the engine's `PWL FILE` loader reads
/// both — but a PWL file stimulus stores the *text* of a table, and a WAV is
/// samples in a binary container. Reading one as text surfaces as an
/// operating-system decoding error naming a byte offset, which tells the
/// reader nothing about what they picked, so the refusal is stated here in the
/// product's own terms and the stimulus is left exactly as it was.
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
pub(crate) fn validate_library(registry: &PropertyEditorSchema, model: &mut Model) {
    let definitions = model
        .workspace
        .content
        .stimulus_library
        .definitions()
        .to_vec();
    let mut errors = 0_usize;
    let mut advisories = 0_usize;
    for record in &definitions {
        if crate::simulation::stimulus_realize::definition_card_text(record, ["p", "n"]).is_err() {
            errors += 1;
        }
        for finding in super::contract_findings(registry, record) {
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

/// Change the selected stimulus, as one step described as `verb` it. Whether
/// anything changed.
fn edit_selected(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    verb: &str,
    edit: impl FnOnce(&mut StimulusDefinition) -> Result<(), String>,
) -> bool {
    let Some(id) = selected(selection, model).and_then(|name| super::stimulus_named(model, &name))
    else {
        return false;
    };
    edit_stimulus(model, wb, id, verb, edit)
}

/// Change the stimulus `stimulus`, as one step described as `verb` it,
/// saying why where the change is refused. Whether anything changed: an
/// edit that leaves the stimulus as it was is no step at all.
fn edit_stimulus(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    stimulus: StimulusId,
    verb: &str,
    edit: impl FnOnce(&mut StimulusDefinition) -> Result<(), String>,
) -> bool {
    let mut library = model.workspace.content.stimulus_library.clone();
    let Some(held) = library.get(stimulus).cloned() else {
        return false;
    };
    let mut candidate = held.clone();
    if let Err(refusal) = edit(&mut candidate) {
        wb.prompt(refusal);
        return false;
    }
    if candidate.normalized() == held.normalized() {
        return false;
    }
    candidate.touch(crate::state::stimulus_library::now_unix_ms);
    if let Err(error) = library.replace(candidate) {
        wb.prompt(error.to_string());
        return false;
    }
    publish(
        model,
        wb,
        library,
        format!("{verb} stimulus {}", held.name()),
    )
}

/// Make `library` the project's stimuli as one step of Undo, saying why where
/// it is refused. Whether anything changed.
fn publish(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    library: StimulusLibrary,
    description: String,
) -> bool {
    match model.publish_stimulus_library(library, Vec::new(), description) {
        Ok(changed) => changed,
        Err(refusal) => {
            wb.prompt(refusal);
            false
        }
    }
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
