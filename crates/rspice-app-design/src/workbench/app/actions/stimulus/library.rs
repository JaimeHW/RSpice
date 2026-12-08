//! The library's verbs: New, Duplicate, Delete, Rename and field edits.
//!
//! Every one of them changes the project's stimuli at once, as one step of
//! the project's Undo ([`Model::publish_stimulus_library`]): there is no copy
//! of a stimulus to apply. A project opened read-only refuses each of them
//! with the notice's sentence, as every other workspace does. Every source
//! that follows a stimulus reads it, so an edit reaches them at once.

use super::selected;
use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::StimulusLibrary;
use crate::state::stimulus_library::definition::{
    StimulusDefinition, StimulusDefinitionError, StimulusFamily, StimulusId, StimulusKind,
    StoredDataFile, WAVE_CHANNEL,
};
use crate::ui::accessibility::counted;
use crate::workbench::MessageId;
use crate::workbench::app_state::Model;
use crate::workbench::docks::StimulusBrowserState;
use crate::workbench::localization::MessageCatalog;
use crate::workbench::state::{
    NAME_FIELD, StimulusEditorState, WorkbenchSession, point_slot, read_field, tone_slot,
    write_field,
};

/// The one answer that deletes a stimulus sources follow, saying what it
/// does to them.
pub const DELETE_IN_USE: &str = "Make them local copies and delete";

/// The one answer that deletes a stimulus no source follows but tests
/// choose. The question's lines already say what the delete does to each
/// test, so the answer is the act alone.
pub const DELETE_CHOSEN: &str = "Delete";

/// What the library's verbs move: the open stimulus, the field being typed
/// into it, and the list's selection.
pub(crate) struct LibraryParts<'a> {
    pub selection: &'a mut Option<String>,
    pub editor: &'a mut StimulusEditorState,
    pub browser: &'a mut StimulusBrowserState,
}

impl LibraryParts<'_> {
    /// Open `name` alone: the selection is it, and the list brings its row
    /// into view.
    fn open(&mut self, name: String, id: StimulusId) {
        *self.selection = Some(name);
        self.browser.select(vec![id]);
    }
}

/// The stimuli a library verb acts on: the list's selection, or the open
/// stimulus where the list has selected none the library holds.
#[must_use]
pub(crate) fn chosen_stimuli(
    selection: Option<&str>,
    browser: &StimulusBrowserState,
    model: &Model,
) -> Vec<StimulusId> {
    let library = &model.workspace.content.stimulus_library;
    let chosen: Vec<StimulusId> = browser
        .selection()
        .iter()
        .copied()
        .filter(|id| library.get(*id).is_some())
        .collect();
    if !chosen.is_empty() {
        return chosen;
    }
    selected(selection, model)
        .and_then(|name| super::stimulus_named(model, &name))
        .into_iter()
        .collect()
}

/// Make a stimulus of `family` driving `kind`, named after its type, open it
/// alone and put its name in its row ready to type.
pub(crate) fn new_definition(
    family: StimulusFamily,
    kind: StimulusKind,
    mut parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    commit_pending_field(parts.selection, parts.editor, model, wb);
    let mut library = model.workspace.content.stimulus_library.clone();
    let (name, id) =
        match library.new_definition(family, kind, crate::state::stimulus_library::now_unix_ms) {
            Ok(definition) => (definition.name().to_owned(), definition.id()),
            Err(error) => {
                wb.prompt(error.to_string());
                return;
            }
        };
    if publish(model, wb, library, format!("new stimulus {name}")) {
        parts.browser.start_rename(id, &name);
        parts.open(name, id);
    }
}

/// Copy the stimuli `ids` name into new ones of their own, as they stand on
/// screen: a field being typed is committed first. The copies are selected,
/// the first of them open.
///
/// A copy is a new stimulus with its own id: nothing that follows the
/// original follows the copy.
pub(crate) fn duplicate_definitions(
    ids: &[StimulusId],
    mut parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    commit_pending_field(parts.selection, parts.editor, model, wb);
    let mut library = model.workspace.content.stimulus_library.clone();
    let mut copies = Vec::new();
    for &id in ids {
        match library.duplicate(id, crate::state::stimulus_library::now_unix_ms) {
            Ok(copy) => copies.push((copy.name().to_owned(), copy.id())),
            Err(error) => {
                wb.prompt(error.to_string());
                return;
            }
        }
    }
    let description = match (ids, copies.as_slice()) {
        ([id], _) => format!(
            "duplicate stimulus {}",
            library.get(*id).map_or("", StimulusDefinition::name)
        ),
        (_, copied) => format!("duplicate {} stimuli", copied.len()),
    };
    if copies.is_empty() || !publish(model, wb, library, description) {
        return;
    }
    let (first, first_id) = copies[0].clone();
    parts.open(first, first_id);
    parts
        .browser
        .select(copies.into_iter().map(|(_, id)| id).collect());
}

/// Delete the stimuli `ids` name, the one way every route deletes: the
/// toolbar, the palette, the Edit menu, the row menu and the Delete key.
///
/// One stimulus nothing uses goes at once. Several, or any that sources
/// follow or tests choose, ask once first, naming every source and test,
/// because each source is given the values it drives as its own and each
/// test drives its sources as drawn; the question is [`delete_question`],
/// answered by [`delete_definitions`]. Either way it is one step Undo takes
/// back.
pub(crate) fn request_delete(
    ids: Vec<StimulusId>,
    parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    if ids.is_empty() {
        return;
    }
    // Refused before anything is asked: a question whose answer is then
    // refused would have asked for nothing.
    if let Some(refusal) = model.stimuli_refusal() {
        wb.prompt(refusal);
        return;
    }
    if delete_question(model, wb.messages(), &ids).is_none() {
        delete_definitions(&ids, parts, model, wb);
    } else {
        parts.editor.ask_before_deleting(ids);
    }
}

/// What deleting stimuli asks: its title, a line for each thing the delete
/// changes, and the answer that deletes. Sources that follow them come
/// first: what the delete does to them, then each by the cell view it is
/// drawn in. Tests that choose them come after: each test with the sources
/// it drives with them, then what the delete does to those tests. Several
/// stimuli nothing uses are named, each on its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteQuestion {
    /// `Delete “sine_1”?` or `Delete 3 stimuli?`.
    pub title: String,
    /// What the question says, a line each, in the order it is read:
    /// `2 sources follow it. …`, `V1 in lib/cell/schematic`,
    /// `Test 'Step' drives VIN with this stimulus.`,
    /// `After the delete, it drives VIN as drawn.`
    pub lines: Vec<String>,
    /// The one answer that deletes them.
    pub answer: String,
}

/// The question deleting `stimuli` asks, or `None` when it asks nothing: one
/// stimulus nothing uses, or none the library holds.
#[must_use]
pub fn delete_question(
    model: &Model,
    messages: MessageCatalog,
    stimuli: &[StimulusId],
) -> Option<DeleteQuestion> {
    let library = &model.workspace.content.stimulus_library;
    let held: Vec<&StimulusDefinition> = stimuli.iter().filter_map(|id| library.get(*id)).collect();
    let users: Vec<_> = held
        .iter()
        .flat_map(|stimulus| model.stimulus_users(stimulus.id()))
        .collect();
    let tests: Vec<_> = held
        .iter()
        .flat_map(|stimulus| {
            model
                .tests_choosing(stimulus.id())
                .into_iter()
                .map(move |choosing| (stimulus.name(), choosing))
        })
        .collect();
    let title = match held.as_slice() {
        [] => return None,
        [_] if users.is_empty() && tests.is_empty() => return None,
        [one] => format!("Delete \u{201c}{}\u{201d}?", one.name()),
        several => messages.format(
            MessageId::StimulusDeleteSeveralTitle,
            &[("count", &several.len().to_string())],
        ),
    };
    if users.is_empty() && tests.is_empty() {
        let mut lines = vec![messages.text(MessageId::StimulusDeleteUnfollowed)];
        lines.extend(held.iter().map(|stimulus| stimulus.name().to_owned()));
        return Some(DeleteQuestion {
            title,
            lines,
            answer: messages.text(MessageId::StimulusDeleteSeveral),
        });
    }
    let mut lines = Vec::new();
    if !users.is_empty() {
        let in_test = held
            .iter()
            .map(|stimulus| super::design_users(model, stimulus.name()).len())
            .sum::<usize>();
        let in_test = match in_test {
            0 => "None of them is in this test.".to_owned(),
            1 => "1 of them is in this test.".to_owned(),
            count => format!("{count} of them are in this test."),
        };
        let whom = if held.len() == 1 { "it" } else { "them" };
        lines.push(format!(
            "{} {whom}. Each keeps the waveform it drives now as its own values. {in_test}",
            counted(users.len(), "source follows", "sources follow")
        ));
        lines.extend(
            users
                .iter()
                .map(|user| format!("{} in {}", user.reference, user.cell_view.display_path())),
        );
    }
    let several = held.len() > 1;
    lines.extend(tests.iter().map(|(stimulus, choosing)| {
        if several {
            format!(
                "Test '{}' drives {} with stimulus '{stimulus}'.",
                choosing.name,
                in_words(&choosing.sources)
            )
        } else {
            choosing_sentence(choosing)
        }
    }));
    match tests.as_slice() {
        [] => {}
        [(_, only)] => lines.push(format!(
            "After the delete, it drives {} as drawn.",
            in_words(&only.sources)
        )),
        _ => lines.push("After the delete, each drives those sources as drawn.".to_owned()),
    }
    Some(DeleteQuestion {
        title,
        lines,
        answer: if users.is_empty() {
            DELETE_CHOSEN
        } else {
            DELETE_IN_USE
        }
        .to_owned(),
    })
}

/// What a test that drives sources with a stimulus by its own choice is
/// said to do with it.
pub(super) fn choosing_sentence(
    choosing: &crate::workbench::app_state::design_history::TestChoosing,
) -> String {
    format!(
        "Test '{}' drives {} with this stimulus.",
        choosing.name,
        in_words(&choosing.sources)
    )
}

/// `items` as a sentence lists them: "a", "a and b", "a, b and c".
fn in_words(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// Delete `stimuli` as one step, giving every source that follows one its
/// values as its own and taking every test's choice of one away in the same
/// step, and open the stimulus the list shows next to them.
pub(crate) fn delete_definitions(
    stimuli: &[StimulusId],
    mut parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let library = &model.workspace.content.stimulus_library;
    let names: Vec<String> = stimuli
        .iter()
        .filter_map(|id| library.get(*id).map(|held| held.name().to_owned()))
        .collect();
    let stimuli: Vec<StimulusId> = stimuli
        .iter()
        .copied()
        .filter(|id| library.get(*id).is_some())
        .collect();
    if stimuli.is_empty() {
        return;
    }
    let neighbour = parts.browser.neighbour(library, &stimuli);
    // A field typed into a stimulus about to go goes with it.
    if parts
        .editor
        .pending_field()
        .is_some_and(|edit| stimuli.contains(&edit.stimulus))
    {
        parts.editor.clear_field();
    }
    match model.delete_stimuli(&stimuli) {
        Ok(_) => {
            let library = &model.workspace.content.stimulus_library;
            let next = neighbour
                .and_then(|id| library.get(id))
                .or_else(|| library.definitions().first())
                .map(|held| (held.name().to_owned(), held.id()));
            match next {
                Some((name, id)) => parts.open(name, id),
                None => {
                    *parts.selection = None;
                    parts.browser.select(Vec::new());
                }
            }
            let said = match names.as_slice() {
                [one] => format!("Stimulus '{one}' deleted."),
                several => format!("{} stimuli deleted.", several.len()),
            };
            model.record(LogSeverity::Info, LogSource::Studio, said);
        }
        Err(refusal) => wb.prompt(refusal),
    }
}

/// Name `stimulus` what was typed into its row. A name the library refuses
/// changes nothing, and the reason is the answer.
pub(crate) fn rename_stimulus(
    stimulus: StimulusId,
    name: &str,
    parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    if let Err(error) = rename(stimulus, parts.selection, model, wb, name) {
        wb.prompt(error);
    }
}

/// Copy the stimuli `ids` name, as a stimulus file holds them, tables and
/// all: to the app's own clipboard, which Paste in another project reads,
/// and to the system's, which another program or another RSpice reads.
pub(crate) fn copy_stimuli(
    ids: &[StimulusId],
    clipboard: &mut Option<String>,
    model: &Model,
    wb: &mut WorkbenchSession,
) {
    match super::exchange::stimulus_file_text(model, ids) {
        Ok(Some(text)) => {
            *clipboard = Some(text.clone());
            wb.outbox
                .push(crate::workbench::framework::requests::ClipboardText(text));
        }
        Ok(None) => {}
        Err(refusal) => wb.prompt(refusal),
    }
}

/// What the clipboard is called where a paste of stimuli says where they
/// came from.
const CLIPBOARD: &str = "the clipboard";

/// Bring in the stimuli Copy took, as Import brings a file's: names already
/// in use are asked about first. What came in at once is opened.
pub(crate) fn paste_stimuli(
    clipboard: Option<&str>,
    exchange: &mut crate::workbench::app::dialogs::stimulus_exchange::StimulusExchangeState,
    mut parts: LibraryParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) {
    let Some(text) = clipboard else {
        return;
    };
    commit_pending_field(parts.selection, parts.editor, model, wb);
    let brought = super::exchange::stimuli_in_file(text).and_then(|incoming| {
        exchange.receive(
            model,
            crate::workbench::app::dialogs::stimulus_exchange::Source::File(CLIPBOARD.to_owned()),
            &incoming,
        )
    });
    match brought {
        Ok(Some(name)) => {
            if let Some(id) = super::stimulus_named(model, &name) {
                parts.open(name, id);
            }
        }
        Ok(None) => {}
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
    if let Err(error) = rename(id, selection, model, wb, name) {
        wb.prompt(error);
    }
}

/// Rename `stimulus`, keeping the selection on it when it was the selected
/// one. A name the library refuses changes nothing, and the reason is the
/// answer.
fn rename(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
) -> Result<(), String> {
    let name = name.trim();
    let mut library = model.workspace.content.stimulus_library.clone();
    let Some(old) = library.get(stimulus).map(|held| held.name().to_owned()) else {
        return Ok(());
    };
    if old == name {
        return Ok(());
    }
    library
        .rename(stimulus, name)
        .map_err(|error| error.to_string())?;
    let was_selected = selection
        .as_deref()
        .is_some_and(|current| current.eq_ignore_ascii_case(&old));
    if publish(model, wb, library, format!("rename stimulus {old}")) && was_selected {
        *selection = Some(name.to_owned());
    }
    Ok(())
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
            write_typed_or_say(
                edit.stimulus,
                selection,
                model,
                wb,
                (&edit.field, &edit.text),
            );
        }
        Some(edit) if edit.field != field => {
            write_typed_or_say(
                edit.stimulus,
                selection,
                model,
                wb,
                (&edit.field, &edit.text),
            );
            write_typed_or_keep(stimulus, selection, editor, model, wb, typed);
        }
        None if point_slot(field).is_some() || tone_slot(field).is_some() => {}
        _ => write_typed_or_keep(stimulus, selection, editor, model, wb, (field, value)),
    }
}

/// Write a field the reader has just left. Text the field cannot hold stays
/// in it, as typed, with the reason under it, until it is corrected or Escape
/// drops it: a name with a space in it, or `1nn` in a rise time, is a slip
/// to fix where it was made, not one to lose.
fn write_typed_or_keep(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    editor: &mut StimulusEditorState,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    (field, value): (&str, &str),
) {
    if write_typed(stimulus, selection, model, wb, (field, value)).is_err() {
        editor.set_field_text(stimulus, field, value.to_owned());
    }
}

/// Write a field the reader has gone away from. Text the field cannot hold
/// is not written, and the console says so: the reader is somewhere else now,
/// and the field it was typed into is no longer on screen to say it.
fn write_typed_or_say(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    typed: (&str, &str),
) {
    if let Err(reason) = write_typed(stimulus, selection, model, wb, typed) {
        wb.prompt(reason);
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
        write_typed_or_say(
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
/// Text the field cannot hold writes nothing, and the reason is the answer:
/// a name the library refuses, or text in a numeric field that is not a
/// number or lies outside the sheet's range
/// ([`crate::state::property_types::field_text_problem`]).
fn write_typed(
    stimulus: StimulusId,
    selection: &mut Option<String>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    (field, value): (&str, &str),
) -> Result<(), String> {
    if field == NAME_FIELD {
        return rename(stimulus, selection, model, wb, value);
    }
    let refused = model
        .workspace
        .content
        .stimulus_library
        .get(stimulus)
        .and_then(|held| crate::workbench::state::typed_text_problem(held, field, value));
    if let Some(reason) = refused {
        return Err(reason);
    }
    edit_field(stimulus, model, wb, field, value);
    Ok(())
}

/// Read a picked file into `stimulus`'s point table, replacing it: a time and
/// a level a line, read as a paste of the whole table is.
pub(crate) fn import_points(
    stimulus: StimulusId,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
    bytes: &[u8],
) {
    use rspice_design::properties::pwl_table::{PwlTable, pasted_points};
    let points = std::str::from_utf8(bytes)
        .map_err(|_| "it is not text; a point table is a time and a level a line".to_owned())
        .and_then(pasted_points);
    match points {
        Ok(points) => edit_field(
            stimulus,
            model,
            wb,
            crate::workbench::state::POINTS_FIELD,
            &PwlTable::of(points).text(),
        ),
        Err(reason) => {
            let refusal = format!("'{name}' was not imported: {reason}");
            model.record(LogSeverity::Warning, LogSource::Studio, refusal.clone());
            wb.prompt(refusal);
        }
    }
}

/// Import a picked file into the selected stimulus, keeping its bytes.
///
/// What the file holds decides what the stimulus becomes: a WAV recording
/// makes a wave file playing its first channel, and a text table a PWL FILE
/// stimulus. The line names the file, kept in the project's data folder
/// where the project has one, and the stimulus stores the bytes, which is
/// what lets a project that has been zipped and mailed still describe the
/// same run. A file the engine would not read is refused before anything is
/// stored: a stimulus that kept bytes the engine refuses would preview as
/// nothing and block every run that follows it.
pub(crate) fn import_data_file(
    selection: Option<&str>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    name: &str,
    bytes: Vec<u8>,
) {
    let refuse = |model: &mut Model, wb: &mut WorkbenchSession, reason: String| {
        let refusal = format!("'{name}' was not imported: {reason}");
        model.record(LogSeverity::Warning, LogSource::Studio, refusal.clone());
        wb.prompt(refusal);
    };
    let stored = match stored_data_file(name, bytes) {
        Ok(stored) => stored,
        Err(reason) => return refuse(model, wb, reason),
    };
    let recording = stored.is_recording();
    let mut channels = 0;
    let unread = if recording {
        match crate::simulation::table_route::recording(stored.bytes()) {
            Ok(held) => {
                channels = held.channels;
                None
            }
            Err(reason) => Some(reason),
        }
    } else {
        // The engine's own loader, reading the copy a run would read.
        crate::simulation::table_route::materialized(&stored)
            .ok()
            .and_then(|copy| {
                crate::simulation::table_route::engine_refusal(&copy.to_string_lossy(), None)
            })
    };
    if let Some(reason) = unread {
        return refuse(model, wb, reason);
    }
    let data_root = model
        .workspace
        .content
        .project
        .data_root()
        .map(std::path::Path::to_path_buf);
    let reference = match crate::properties::tabbed_dialog::keep_data_file(
        data_root.as_deref(),
        name,
        stored.bytes(),
    ) {
        Ok(reference) => reference,
        Err(reason) => return refuse(model, wb, reason),
    };
    let stored = StoredDataFile::new(&reference, stored.bytes().to_vec());
    edit_selected(selection, model, wb, "import a data file into", |held| {
        let family = if recording {
            StimulusFamily::WaveFile
        } else {
            StimulusFamily::PwlFile
        };
        *held = held.with_family(family);
        // A channel the new recording does not have falls back to its first.
        let channel = read_field(held, WAVE_CHANNEL);
        if recording
            && channel
                .trim()
                .parse::<u16>()
                .map_or(true, |channel| channel >= channels)
        {
            write_field(held, WAVE_CHANNEL, "0");
        }
        write_field(held, "file", &reference);
        held.data_file = Some(stored);
        Ok(())
    });
}

/// One picked file as a stimulus's stored data, under the reference its line
/// names, or why it is not one.
///
/// A stimulus stores a WAV recording or the text of a table. Anything else
/// read as text would surface as an operating-system decoding error naming a
/// byte offset, which tells the reader nothing about what they picked, so it
/// is refused here in the product's own terms and the stimulus is left as it
/// was.
pub(crate) fn stored_data_file(reference: &str, bytes: Vec<u8>) -> Result<StoredDataFile, String> {
    let recording = crate::state::stimulus_library::definition::is_recording(&bytes);
    if !recording && std::str::from_utf8(&bytes).is_err() {
        return Err(
            "it is neither a WAV recording nor a text table of times and values".to_owned(),
        );
    }
    Ok(StoredDataFile::new(reference, bytes))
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

    /// A pick that is neither a recording nor text is refused by what it is
    /// rather than by the byte offset a decoder happened to stop at; a WAV
    /// recording is stored as it is.
    #[test]
    fn a_binary_pick_is_refused_unless_it_is_a_recording() {
        let refusal = stored_data_file("captures/bridge_capture.bin", vec![0x52, 0x49, 0xff, 0xfe])
            .expect_err("neither a recording nor text");
        assert_eq!(
            refusal,
            "it is neither a WAV recording nor a text table of times and values"
        );
        let mut riff = b"RIFF\0\0\0\0WAVE".to_vec();
        riff.extend([0xff, 0xfe]);
        let stored = stored_data_file("captures/bridge_capture.wav", riff).expect("a recording");
        assert!(stored.is_recording());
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
