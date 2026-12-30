//! Saving the model being edited where it is kept.
//!
//! A model written here, or a copy of a file's part, is written on its first
//! save into a model library of its own in the project, which a run reads
//! before the project's model files: a model card as the project's own card,
//! a subcircuit as its text. A model the project already owns gets a new
//! revision in its library.
//!
//! A part of a model file is saved into the file: the copy the project keeps
//! of it, or, for a file the project links, the file itself on disk, which is
//! not written when it changed after the project read it. Only the part's
//! own lines change; every other byte of the file stays as it was.
//!
//! A large model file takes a while to read again with the part in it, so that
//! is done on a thread of its own: nothing is written until it is read, and
//! then only where the project still has the file as the save began from it.
//!
//! Every save is one step of the project's history. Undo takes back what the
//! project keeps; a file on disk keeps what was written into it.
//!
//! The points read off the part's datasheet are saved with it, in the
//! project's record of the part's library: never in a file. What was typed
//! for a point and is none is saved nowhere, and the save says so.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rspice_app_services::io::read_model_file_ahead;
use rspice_model_library::{
    DatasheetCurve, PartTextEdit, ProjectModelCommit, model_bin_family, splice_part_text_at,
};
use sha2::{Digest as _, Sha256};

use crate::product::{ContentDigest, ProjectId, TransactionId};
use crate::state::model_library::{
    DeviceModel, ModelLibrary, ModelLibraryManager, ModelSourceAuthority, ProjectModelDefinition,
    ProjectModelRevisionDefinition,
};
use crate::workbench::app_state::design_history::publish_model_library;
use crate::workbench::app_state::{Model, PlatformState, SizeBinEdit};

use super::ModelsWorkspace;
use super::catalog::size_bins;
use super::editor::{ModelEdit, copied_from};

/// A model file with no more text than this is read again as it is saved, as
/// that takes no longer than drawing a frame.
const READ_AT_ONCE: usize = 64 * 1024;

/// What a save came to when it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditSave {
    /// It is done, and the status line says this of it.
    Saved(String),
    /// Its model file is being read again. [`follow_edit_save`] saves the
    /// model once that is done.
    Reading,
}

/// Save the model being edited. A save under way goes on as it is.
pub fn save_edit(
    workspace: &mut ModelsWorkspace,
    model: &mut Model,
    platform: &PlatformState,
) -> Result<EditSave, String> {
    if workspace.saving.is_some() {
        return Ok(EditSave::Reading);
    }
    if !platform.project_lifecycle.is_open() {
        return Err("Open a project before saving a model.".to_owned());
    }
    if model.safe_mode.project_read_only() {
        return Err("The project is open read-only, so the model cannot be saved.".to_owned());
    }
    if platform.project_lifecycle.operation_in_progress() {
        return Err("Wait for the project operation to finish, then save the model.".to_owned());
    }
    let edit = workspace
        .editing
        .as_mut()
        .ok_or_else(|| "No model is being edited.".to_owned())?;
    let left_out = left_out(edit);
    if edit.unsaved() && !edit.has_changes() {
        return saved_as(format!("{} has nothing else to save.{left_out}", edit.name));
    }
    if let (true, true, Some(library)) = (edit.read_only, edit.unsaved(), edit.library.clone()) {
        model.publish_datasheet(&library, &edit.name, edit.points.to_vec())?;
        edit.saved_points = Arc::clone(&edit.points);
        return saved_as(format!(
            "Saved the datasheet points of {} in the project. Undo takes the save back.{left_out}",
            edit.name
        ));
    }
    if edit.read_only {
        return Err(
            "The project does not own this model: edit a copy in this project to change it."
                .to_owned(),
        );
    }
    let save = Save::of(edit)?;
    opened_whole(edit, model, &save)?;
    let held = edit
        .library
        .as_deref()
        .filter(|_| !edit.new)
        .and_then(|name| model.model_library_manager.get_library(name))
        .cloned();
    let Some(held) = held else {
        refuse_a_second(model, edit, &save.part)?;
        let library = if edit.subcircuit {
            create_subcircuit(model, &save.part, &edit.text.to_string(), &edit.points)?
        } else {
            create(model, &save.part, save.definitions()?, &edit.points)?
        };
        let said = save.said(edit);
        let was = edit.key.clone();
        saved(edit, &library, save);
        super::draft::saved_as(
            workspace.draft.as_ref(),
            &mut workspace.selected,
            &mut workspace.scope,
            &was,
            edit,
            &library,
        );
        return saved_as(format!(
            "Saved {said} in the project's own models. Undo takes the save back.{left_out}"
        ));
    };
    let owned = held.source_authority.is_project_owned();
    if owned && !save.part.eq_ignore_ascii_case(&edit.name) {
        refuse_a_second(model, edit, &save.part)?;
    }
    // Only the points changed: the part keeps its text and its revision,
    // and the results drawn from it stay current.
    if save.cards.is_empty() {
        model.publish_datasheet(&held.name, &edit.name, edit.points.to_vec())?;
        edit.saved_points = Arc::clone(&edit.points);
        return saved_as(if owned {
            format!(
                "Saved {} in the project's own models. Undo takes the save back.{left_out}",
                edit.name
            )
        } else {
            format!(
                "Saved the datasheet points of {} in the project. Undo takes the save back.{left_out}",
                edit.name
            )
        });
    }
    if owned && !edit.subcircuit {
        revise(model, &held, &edit.name, &save, &edit.points)?;
        let said = save.said(edit);
        saved(edit, &held.name, save);
        return saved_as(format!(
            "Saved {said} in the project's own models. Undo takes the save back.{left_out}"
        ));
    }
    let saving = EditSaving::start(edit, model, held, save, left_out)?;
    if saving.after.get().is_some() {
        return saving.finish(edit, model).map(EditSave::Saved);
    }
    workspace.saving = Some(saving);
    Ok(EditSave::Reading)
}

const fn saved_as(said: String) -> Result<EditSave, String> {
    Ok(EditSave::Saved(said))
}

/// A save that was under way, as it ended.
#[derive(Debug)]
pub struct EditSaveEnd {
    /// What the status line says of it, or why the model was not saved; none
    /// where the model or its project was let go first.
    pub said: Option<Result<String, String>>,
    /// The save of the project that waits for it.
    pub waiting: Option<TransactionId>,
}

/// Save the model once its file has been read; none while it is being read,
/// and while the project cannot be changed.
pub fn follow_edit_save(
    workspace: &mut ModelsWorkspace,
    model: &mut Model,
    platform: &PlatformState,
) -> Option<EditSaveEnd> {
    let saving = workspace.saving.as_ref()?;
    let edit = workspace.editing.as_mut().filter(|edit| {
        edit.key == saving.key && model.workspace.content.project.id() == saving.project
    });
    let open = platform.project_lifecycle.is_open();
    let Some(edit) = edit.filter(|_| open) else {
        let waiting = workspace.saving.take()?.waiting;
        return Some(EditSaveEnd {
            said: None,
            waiting,
        });
    };
    if saving.after.get().is_none() || platform.project_lifecycle.operation_in_progress() {
        return None;
    }
    let saving = workspace.saving.take()?;
    let waiting = saving.waiting;
    let said = saving.finish(edit, model);
    if said.is_err() {
        // The model is kept with its changes, so nothing takes its place.
        workspace.switching = None;
    }
    Some(EditSaveEnd {
        said: Some(said),
        waiting,
    })
}

/// The library of the project's own model `name`, a subcircuit or a model
/// card as `subcircuit` says; none where the project has written none.
pub(super) fn own_model<'a>(
    manager: &'a ModelLibraryManager,
    name: &str,
    subcircuit: bool,
) -> Option<&'a ModelLibrary> {
    let holds = |library: &ModelLibrary| {
        if subcircuit {
            let mut blocks = library.subcircuits.values();
            blocks.any(|block| block.name.eq_ignore_ascii_case(name))
        } else {
            let mut cards = library.models.keys();
            cards.any(|card| {
                card.eq_ignore_ascii_case(name)
                    || model_bin_family(card).is_some_and(|part| part.eq_ignore_ascii_case(name))
            })
        }
    };
    manager
        .libraries_sorted()
        .into_iter()
        .filter(|library| library.source_authority.is_project_owned())
        .find(|library| holds(library))
}

/// Refuse to save `edit` as a second model `name` of the project's own: a
/// run reads the first of a name, so the second would change nothing.
fn refuse_a_second(model: &Model, edit: &ModelEdit, name: &str) -> Result<(), String> {
    match own_model(&model.model_library_manager, name, edit.subcircuit) {
        None => Ok(()),
        Some(_) => Err(format!(
            "The project already has a model of its own named {name}, and a run reads only the \
             first of a name. Give this one another name in its text, or open the one the \
             project has and change that."
        )),
    }
}

/// What a save writes: the model's name by its text, and each card of it
/// that changed.
#[derive(Debug, Clone)]
struct Save {
    part: String,
    cards: Vec<CardSave>,
}

/// One card a save writes.
#[derive(Debug, Clone)]
struct CardSave {
    /// Its place among the model's cards.
    at: usize,
    /// The card as it was last saved, and where.
    was: SizeBinEdit,
    /// The name and the text it is written with.
    name: String,
    text: String,
}

impl Save {
    /// The cards of `edit` a save writes: every one of a model never saved,
    /// else those whose text changed. A transistor written as size bins is
    /// one model: a bin whose text gives the transistor another name gives
    /// it to every bin.
    fn of(edit: &ModelEdit) -> Result<Self, String> {
        let cards = edit.cards();
        let mut writes = Vec::new();
        for (at, was) in cards.iter().enumerate() {
            if edit.new || was.text != was.saved {
                writes.push(CardSave {
                    at,
                    name: one_definition(&was.text, edit.subcircuit)?,
                    text: was.text.clone(),
                    was: was.clone(),
                });
            }
        }
        if edit.bins.is_empty() {
            let part = writes
                .first()
                .map_or_else(|| edit.name.clone(), |only| only.name.clone());
            return Ok(Self {
                part,
                cards: writes,
            });
        }
        let mut renamed: Option<String> = None;
        for write in &writes {
            let Some(name) = model_bin_family(&write.name) else {
                return Err(format!(
                    "{} is one size bin of {}, so its name must end in a point and a number. \
                     Its text names it {}.",
                    write.was.card, edit.name, write.name
                ));
            };
            if name.eq_ignore_ascii_case(&edit.name) {
                continue;
            }
            match &renamed {
                Some(other) if !other.eq_ignore_ascii_case(name) => {
                    return Err(format!(
                        "The size bins of {} share one name, and their texts give both {other} \
                         and {name}.",
                        edit.name
                    ));
                }
                Some(_) => {}
                None => renamed = Some(name.to_owned()),
            }
        }
        if let Some(part) = &renamed {
            for (at, was) in cards.iter().enumerate() {
                let written = writes.iter().position(|write| write.at == at);
                let (name, text) = written.map_or((&was.card, &was.text), |write| {
                    (&writes[write].name, &writes[write].text)
                });
                let Some(number) = name
                    .rsplit_once('.')
                    .filter(|_| {
                        !model_bin_family(name)
                            .is_some_and(|family| family.eq_ignore_ascii_case(part))
                    })
                    .map(|(_, number)| number)
                else {
                    continue;
                };
                let name = format!("{part}.{number}");
                let place = super::card::written_definition(text, false).name_span;
                let text = format!("{}{name}{}", &text[..place.start], &text[place.end..]);
                match written {
                    Some(write) => (writes[write].name, writes[write].text) = (name, text),
                    None => writes.push(CardSave {
                        at,
                        was: was.clone(),
                        name,
                        text,
                    }),
                }
            }
            writes.sort_by_key(|write| write.at);
        }
        let mut names = std::collections::HashSet::new();
        for (at, was) in cards.iter().enumerate() {
            let written = writes.iter().find(|write| write.at == at);
            let name = written.map_or(&was.card, |write| &write.name);
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(format!("Two size bins of {} are named {name}.", edit.name));
            }
        }
        Ok(Self {
            part: renamed.unwrap_or_else(|| edit.name.clone()),
            cards: writes,
        })
    }

    /// The cards as the project's own models keep them.
    fn definitions(&self) -> Result<Vec<ProjectModelDefinition>, String> {
        self.cards
            .iter()
            .map(|card| definition_of(&card.text))
            .collect()
    }

    /// What the save writes, as the status line names it: the model, or of
    /// a transistor's size bins the ones written.
    fn said(&self, edit: &ModelEdit) -> String {
        let part = &self.part;
        match self.cards.as_slice() {
            _ if edit.bins.is_empty() => part.clone(),
            [only] => only.name.clone(),
            all if all.len() == edit.bins.len() => {
                format!("{part} with its {} size bins", all.len())
            }
            [first, second] => format!("{} and {}", first.name, second.name),
            some => format!("{} size bins of {part}", some.len()),
        }
    }

    /// The model's cards after the save, `places` giving each written one
    /// the place it has now. One changed since the save began keeps its
    /// newer text, not saved.
    fn after(self, edit: &ModelEdit, mut places: impl FnMut(&mut SizeBinEdit)) -> Vec<SizeBinEdit> {
        let mut cards = edit.cards();
        for write in self.cards {
            let card = &mut cards[write.at];
            card.card = write.name;
            card.saved.clone_from(&write.text);
            if card.text == write.was.text {
                card.text = write.text;
            }
        }
        cards.iter_mut().for_each(&mut places);
        cards
    }
}

/// One file of a model file a save writes.
#[derive(Debug, Clone)]
struct FileSave {
    path: PathBuf,
    /// What the status line and a refusal call it.
    name: String,
    was: Vec<u8>,
    now: Vec<u8>,
}

/// A save into the files a model was read from, while they are read again
/// with the model in them.
#[derive(Debug, Clone)]
pub struct EditSaving {
    /// The model being edited, and its project.
    key: String,
    project: ProjectId,
    save: Save,
    points: Arc<[DatasheetCurve]>,
    left_out: String,
    /// The model file as the project had it, and what of it is written.
    held: Arc<ModelLibrary>,
    files: Arc<Vec<FileSave>>,
    /// The model file with the model in it, once it is read, or why it is not
    /// saved so.
    after: Arc<OnceLock<Result<ModelLibrary, String>>>,
    waiting: Option<TransactionId>,
}

impl EditSaving {
    /// Begin to write `save` into the files of `held` the model was read
    /// from, in place: the project's own text of a subcircuit, the project's
    /// copy of a model file, or a linked model file on disk.
    fn start(
        edit: &ModelEdit,
        model: &Model,
        held: ModelLibrary,
        save: Save,
        left_out: String,
    ) -> Result<Self, String> {
        in_place_still(edit, model, &held, &save)?;
        let files = Arc::new(files_of(edit, &held, &save)?);
        let saving = Self {
            key: edit.key.clone(),
            project: model.workspace.content.project.id(),
            save,
            points: Arc::clone(&edit.points),
            left_out,
            held: Arc::new(held),
            files,
            after: Arc::default(),
            waiting: None,
        };
        let cards = saving.save.cards.iter();
        let cards = cards.map(|card| card.name.clone()).collect::<Vec<_>>();
        let (held, files) = (Arc::clone(&saving.held), Arc::clone(&saving.files));
        let (after, subcircuit) = (Arc::clone(&saving.after), edit.subcircuit);
        let read = move |ahead: bool| {
            let read = std::panic::AssertUnwindSafe(|| {
                let read = read_again(&held, &files, &cards, subcircuit)?;
                if ahead {
                    // The project checks a file it keeps by reading it once
                    // more, which takes as long again.
                    read_model_file_ahead(&read);
                }
                Ok(read)
            });
            let stopped = || Err("The model file could not be read again.".to_owned());
            let _ = after.set(std::panic::catch_unwind(read).unwrap_or_else(|_| stopped()));
        };
        let kept = saving.held.source_contents.iter();
        let kept = kept.map(|content| content.bytes.len()).sum::<usize>();
        if kept <= READ_AT_ONCE || cfg!(target_arch = "wasm32") {
            read(false);
            return Ok(saving);
        }
        std::thread::Builder::new()
            .name("model-save".to_owned())
            .spawn(move || read(true))
            .map_err(|error| format!("The model file cannot be read again: {error}."))?;
        Ok(saving)
    }

    /// Write the model file as it was read, and give `edit` the place of its
    /// model in it. Returns what the status line says of it.
    fn finish(self, edit: &mut ModelEdit, model: &mut Model) -> Result<String, String> {
        let Self {
            save,
            points,
            left_out,
            held,
            files,
            after,
            ..
        } = self;
        // The reading is over, so the file it read is taken rather than
        // copied: a foundry's holds thousands of cards.
        let read =
            Arc::try_unwrap(after).map_or_else(|kept| kept.get().cloned(), OnceLock::into_inner);
        let mut after =
            read.ok_or_else(|| "The model file has not been read again yet.".to_owned())??;
        if model.model_library_manager.get_library(&held.name) != Some(&*held) {
            return Err(format!(
                "{} changed in the project while the model was being saved, so the model was not \
                 saved. Save it again.",
                held.name
            ));
        }
        let linked = held.source_authority == ModelSourceAuthority::External;
        let owned = held.source_authority.is_project_owned();
        // The part goes on under the name its text gives it, its points with it.
        let part = save.part.clone();
        if part != edit.name {
            after.set_datasheet(&edit.name, Vec::new());
        }
        after.set_datasheet(&part, points.to_vec());
        let pins = after.source_closure.clone();
        if linked {
            for (at, file) in files.iter().enumerate() {
                let read = digest_read(&held, &file.path, &file.name)?;
                let written = replace_linked_file(&file.path, &file.name, read, &file.now);
                if let Err(why) = written {
                    let why = match why {
                        NotReplaced::Changed => format!(
                            "{} changed on disk after the project read it. Read it again with \
                             Reload model file, then save the model.",
                            file.name
                        ),
                        NotReplaced::Failed(why) => why,
                    };
                    return Err(put_back(&files[..at], why));
                }
            }
        }
        let description = format!("save model {part}");
        let published = if owned {
            let mut candidate = model.model_library_manager.clone();
            candidate.add_library(after.clone());
            let commit = ProjectModelCommit {
                library_name: held.name.clone(),
                model_name: part.clone(),
                before: Some((*held).clone()),
                after,
                affects_execution: true,
            };
            model.publish_project_model_candidate(candidate, commit, description)
        } else {
            publish_model_library(model, after, description)
        };
        if let Err(refusal) = published {
            // The project keeps the file as it was read, so the file goes
            // back to that too.
            return Err(if linked {
                put_back(&files, refusal)
            } else {
                refusal
            });
        }
        let said = save.said(edit);
        edit.key = format!("{}\u{1f}{part}", held.name);
        edit.name = part;
        // A card above a card grown or cut by lines moves it as far.
        let moved = save
            .cards
            .iter()
            .filter_map(|write| {
                let site = write.was.site.as_ref()?;
                let lines = |text: &str| text.trim_end_matches(['\r', '\n']).lines().count();
                let by = lines(&write.text) as isize - lines(&write.was.saved) as isize;
                Some((site.member.path.clone(), site.first_line, by))
            })
            .collect::<Vec<_>>();
        let cards = save.after(edit, |card| {
            let Some(site) = &mut card.site else {
                return;
            };
            let above = moved
                .iter()
                .filter(|(path, line, _)| *path == site.member.path && *line < site.first_line)
                .map(|(_, _, by)| *by)
                .sum::<isize>();
            site.first_line = site.first_line.saturating_add_signed(above);
            if let Some(pin) = pins.iter().find(|pin| pin.path == site.member.path) {
                site.member = pin.clone();
            }
        });
        edit.set_cards(cards);
        edit.saved_points = points;
        let names = names_of(&files);
        Ok(if linked {
            format!("Saved {said} in {names}.{left_out}")
        } else if owned {
            format!("Saved {said} in the project's own models. Undo takes the save back.{left_out}")
        } else {
            format!(
                "Saved {said} in the project's copy of {names}. Undo takes the save back.{left_out}"
            )
        })
    }

    /// Have the save of the project `transaction` wait for this one; returns
    /// the one that waits, which is another where one did already.
    fn wait(&mut self, transaction: TransactionId) -> TransactionId {
        *self.waiting.get_or_insert(transaction)
    }
}

impl ModelsWorkspace {
    /// Whether the model being edited is being saved.
    #[must_use]
    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The save of the project that waits until the model being edited is
    /// saved; none where no save of it is under way.
    pub fn wait_for_edit_save(&mut self) -> Option<TransactionId> {
        let saving = self.saving.as_mut()?;
        Some(saving.wait(TransactionId::new()))
    }
}

/// `held` with `files` as a save writes them, read again; refused where it
/// would then not hold every definition it does now, or the cards `cards`.
fn read_again(
    held: &ModelLibrary,
    files: &[FileSave],
    cards: &[String],
    subcircuit: bool,
) -> Result<ModelLibrary, String> {
    let mut after = None::<ModelLibrary>;
    for file in files {
        let from = after.as_ref().unwrap_or(held);
        after = Some(from.with_member_bytes(&file.path, file.now.clone())?);
    }
    let after = after.ok_or_else(|| "The model has nothing to save.".to_owned())?;
    let names = names_of(files);
    for card in cards {
        keeps_every_definition(held, &after, subcircuit, card, &names)?;
    }
    Ok(after)
}

fn names_of(files: &[FileSave]) -> String {
    let names = files.iter().map(|file| file.name.as_str());
    names.collect::<Vec<_>>().join(" and ")
}

/// The files of `held` that `save` writes, each with what it then holds.
fn files_of(edit: &ModelEdit, held: &ModelLibrary, save: &Save) -> Result<Vec<FileSave>, String> {
    let owned = held.source_authority.is_project_owned();
    let mut files = Vec::<FileSave>::new();
    // From the last line of a file up, so that the places of the cards above
    // stay where they were read.
    let mut writes = save.cards.iter().collect::<Vec<_>>();
    writes.sort_by_key(|write| {
        std::cmp::Reverse(write.was.site.as_ref().map(|site| site.first_line))
    });
    for write in writes {
        let member = write
            .was
            .site
            .as_ref()
            .map(|site| &site.member.path)
            .or(edit.path.as_ref())
            .or(held.root_path.as_ref())
            .filter(|path| held.source_contents.iter().any(|kept| kept.path == **path))
            .ok_or_else(|| {
                format!(
                    "The project keeps no text of {}. Reload the model file, then save again.",
                    held.name
                )
            })?;
        let at = match files.iter().position(|file| file.path == *member) {
            Some(at) => at,
            None => {
                let kept = held
                    .source_contents
                    .iter()
                    .find(|content| content.path == *member)
                    .map(|content| content.bytes.to_vec())
                    .unwrap_or_default();
                files.push(FileSave {
                    path: member.clone(),
                    name: member
                        .file_name()
                        .filter(|_| !owned)
                        .map_or_else(|| held.name.clone(), |name| name.to_string_lossy().into()),
                    was: kept.clone(),
                    now: kept,
                });
                files.len() - 1
            }
        };
        let file = &mut files[at];
        // The file as the card before this one left it.
        let site = write.was.site.clone().map(|mut site| {
            if file.now != file.was {
                site.member.digest = digest_of(&file.now);
            }
            site
        });
        file.now = splice_part_text_at(
            &file.now,
            &file.name,
            PartTextEdit {
                card: &write.was.card,
                subcircuit: edit.subcircuit,
                was: &write.was.saved,
                text: &write.text,
            },
            site.as_ref(),
        )?;
    }
    Ok(files)
}

/// Put back the linked files `files` a save wrote, which then failed for
/// `refusal`; returns what to say of it.
fn put_back(files: &[FileSave], mut refusal: String) -> String {
    for file in files {
        match replace_linked_file(&file.path, &file.name, digest_of(&file.now), &file.was) {
            Ok(()) => {}
            Err(NotReplaced::Changed) => {
                refusal = format!(
                    "{refusal} {} changed during save. Its newer contents were kept.",
                    file.name
                );
            }
            Err(NotReplaced::Failed(why)) => refusal = format!("{refusal} {why}"),
        }
    }
    refusal
}

fn digest_of(bytes: &[u8]) -> ContentDigest {
    ContentDigest::from_bytes(Sha256::digest(bytes).into())
}

/// Refuse to write a card of `save` whose place in the files of `held` is no
/// longer the one the project lists it at.
fn in_place_still(
    edit: &ModelEdit,
    model: &Model,
    held: &ModelLibrary,
    save: &Save,
) -> Result<(), String> {
    let catalog = model.parts_index();
    let part = catalog.part_named(&held.name, &edit.name);
    let bins = part.map_or_else(Vec::new, |part| size_bins(held, part));
    for write in &save.cards {
        let Some(site) = &write.was.site else {
            continue;
        };
        let now = bins
            .iter()
            .find(|bin| bin.card == write.was.card)
            .map_or_else(
                || part.and_then(|part| part.site.as_ref()),
                |bin| bin.site.as_ref(),
            );
        // The text may hold comment lines above the card, which the list
        // leaves out of its place.
        let above = write
            .was
            .saved
            .lines()
            .take_while(|line| line.trim().is_empty() || line.trim_start().starts_with('*'))
            .count();
        if !now.is_some_and(|now| {
            now.member == site.member
                && now.section == site.section
                && Some(now.first_line) == site.first_line.checked_add(above)
        }) {
            return Err(format!(
                "The section or file for {} has changed. Open the model again before saving.",
                write.was.card
            ));
        }
    }
    Ok(())
}

/// Refuse a save after which `file`, read again as `after`, would not define
/// `card` or would have more definitions a run passes over than it has as
/// `held`.
fn keeps_every_definition(
    held: &ModelLibrary,
    after: &ModelLibrary,
    subcircuit: bool,
    card: &str,
    file: &str,
) -> Result<(), String> {
    let defines = if subcircuit {
        after
            .subcircuits
            .values()
            .any(|block| block.name.eq_ignore_ascii_case(card))
    } else {
        after
            .top_level_models
            .values()
            .chain(
                after
                    .section_models
                    .values()
                    .flat_map(|cards| cards.values()),
            )
            .any(|kept| kept.name.eq_ignore_ascii_case(card))
    };
    let passed_over = after
        .skipped_definitions
        .iter()
        .find(|skipped| {
            !held
                .skipped_definitions
                .iter()
                .any(|before| before.name == skipped.name && before.reason == skipped.reason)
        })
        .filter(|_| after.skipped_definitions.len() > held.skipped_definitions.len());
    match passed_over {
        Some(skipped) => Err(format!(
            "With this text a run would pass over {} in {file}. {}",
            skipped.name, skipped.reason
        )),
        None if !defines => Err(format!("With this text {file} would not define {card}.")),
        None => Ok(()),
    }
}

/// Refuse to save a card whose text, as it was opened, does not read as the
/// card it was opened from: what was typed since went into a part of it.
fn opened_whole(edit: &ModelEdit, model: &Model, save: &Save) -> Result<(), String> {
    let catalog = model.parts_index();
    let Some((part, library)) = catalog
        .part(copied_from(&edit.key))
        .filter(|_| !edit.subcircuit)
        .and_then(|part| Some((part, part.file(&model.model_library_manager)?)))
        .filter(|(_, library)| !library.source_authority.is_project_owned())
    else {
        return Ok(());
    };
    let cards = match &part.section {
        Some(section) => library.section_models.get(section),
        None => Some(&library.top_level_models),
    };
    let bins = size_bins(library, part);
    for write in &save.cards {
        let now = bins
            .iter()
            .find(|bin| bin.card == write.was.card)
            .map_or(part.text.as_deref(), |bin| Some(bin.text.as_str()));
        if now != Some(write.was.saved.as_str()) {
            continue;
        }
        let Some(card) = cards.and_then(|cards| cards.get(&write.was.card)) else {
            continue;
        };
        let read =
            rspice_core::library::LibParser::new(PathBuf::new()).parse_string(&write.was.saved);
        let same = read.top_level_models.first().is_some_and(|opened| {
            let opened = DeviceModel::from_parsed(opened, Path::new("model.lib"), None);
            opened.spice_type == card.spice_type
                && opened.spice_level == card.spice_level
                && opened.parameters == card.parameters
                && opened.string_parameters == card.string_parameters
        });
        if !same {
            return Err(format!(
                "The text opened for {} is not the whole of its model card in {}, so it cannot \
                 be saved.",
                write.was.card, part.source_name
            ));
        }
    }
    Ok(())
}

/// The digest of the linked file `member` of `held`, named `file`, as the
/// project read it.
fn digest_read(held: &ModelLibrary, member: &Path, file: &str) -> Result<ContentDigest, String> {
    held.source_closure
        .iter()
        .find(|read| read.path == member)
        .map(|read| read.digest)
        .ok_or_else(|| {
            format!(
                "The project keeps no record of {file}. Reload the model file, then save again."
            )
        })
}

/// Why a linked model file was not replaced.
enum NotReplaced {
    /// It holds other bytes than those to be replaced.
    Changed,
    Failed(String),
}

/// Put `bytes` in place of the linked file `path`, named `file`, whole or not
/// at all, provided it still holds the bytes of `read`: what changed there
/// would be written over. A link is followed to the file it names.
#[cfg(not(target_arch = "wasm32"))]
fn replace_linked_file(
    path: &Path,
    file: &str,
    read: ContentDigest,
    bytes: &[u8],
) -> Result<(), NotReplaced> {
    use rspice_app_services::io::durable_file::{
        CompareExchangeError, ExpectedContent, compare_exchange_bytes,
    };
    let access = std::fs::metadata(path)
        .map_err(|error| NotReplaced::Failed(format!("{file} cannot be read: {error}.")))?;
    if access.permissions().readonly() {
        return Err(NotReplaced::Failed(format!(
            "{file} is marked read-only, so the model was not saved into it."
        )));
    }
    compare_exchange_bytes(path, ExpectedContent::Digest(*read.as_bytes()), bytes).map_err(
        |error| match error {
            CompareExchangeError::Conflict { .. } => NotReplaced::Changed,
            error => NotReplaced::Failed(format!("{file} could not be written: {error}.")),
        },
    )
}

/// A browser has no file of this computer to write.
#[cfg(target_arch = "wasm32")]
fn replace_linked_file(_: &Path, _: &str, _: ContentDigest, _: &[u8]) -> Result<(), NotReplaced> {
    Err(NotReplaced::Failed(
        "A browser cannot write a model file of this computer.".to_owned(),
    ))
}

/// The name `text` defines, when it is a part's text as the project keeps
/// it: one `.model` card, or for a subcircuit one `.subckt` block to its
/// `.ends`, with comments and nothing else.
fn one_definition(text: &str, subcircuit: bool) -> Result<String, String> {
    let only = if subcircuit {
        "The text must be one subcircuit, from .subckt to .ends, and nothing else."
    } else {
        "The text must be one model card and nothing else."
    };
    // A file the text would read is something else, and is never read.
    let reads_a_file = text.lines().any(|line| {
        line.split_whitespace().next().is_some_and(|word| {
            [".inc", ".include", ".lib", ".endl"]
                .iter()
                .any(|directive| word.eq_ignore_ascii_case(directive))
        })
    });
    if reads_a_file {
        return Err(only.to_owned());
    }
    let parsed = rspice_core::library::LibParser::new(PathBuf::new()).parse_string(text);
    if let Some(error) = parsed.errors.first() {
        return Err(match error.line {
            Some(line) => format!("Line {line}: {}", error.message),
            None => error.message.clone(),
        });
    }
    if !parsed.sections.is_empty() || !parsed.encrypted.is_empty() {
        return Err(only.to_owned());
    }
    match (
        subcircuit,
        parsed.top_level_models.as_slice(),
        parsed.top_level_subcircuits.as_slice(),
    ) {
        (false, [card], []) => Ok(card.name.clone()),
        (true, [], [block]) => Ok(block.name.clone()),
        _ => Err(only.to_owned()),
    }
}

/// What of the datasheet points a save of `edit` leaves out, after what the
/// status line says it saved; nothing where every one is a point.
fn left_out(edit: &ModelEdit) -> String {
    match edit.unread_points() {
        [] => String::new(),
        [only] => format!(" {only}"),
        [first, more @ ..] => {
            let rows = if more.len() == 1 {
                "row is"
            } else {
                "rows are"
            };
            format!(" {first} {} more {rows} left out too.", more.len())
        }
    }
}

/// What `text`, one `.model` card, defines, as the project's own models
/// keep it: the card as it is typed, its names and numbers as written.
fn definition_of(text: &str) -> Result<ProjectModelDefinition, String> {
    let parsed = rspice_core::library::LibParser::new(std::path::PathBuf::new()).parse_string(text);
    if let Some(error) = parsed.errors.first() {
        return Err(match error.line {
            Some(line) => format!("Line {line}: {}", error.message),
            None => error.message.clone(),
        });
    }
    if !parsed.sections.is_empty() || !parsed.top_level_subcircuits.is_empty() {
        return Err("The text must be one model card and nothing else.".to_owned());
    }
    let [card] = parsed.top_level_models.as_slice() else {
        return Err("The text must be one model card and nothing else.".to_owned());
    };
    let device = DeviceModel::from_parsed(card, Path::new("model.lib"), None);
    let mut definition = ProjectModelDefinition::from_device_model(&device);
    let body = super::card::part_text(text, &card.name, false)
        .ok_or_else(|| "The text must be one model card.".to_owned())?;
    let span = body.first_line..body.first_line + body.text.lines().count();
    for (line, value) in text.lines().enumerate() {
        if !span.contains(&line) && !value.trim().is_empty() && !value.trim_start().starts_with('*')
        {
            return Err(format!(
                "Line {}: only comments are allowed outside the model card.",
                line + 1
            ));
        }
    }
    // The editor owns the leading comment block as well as trailing notes.
    if body.first_line != 0 {
        definition.description.clear();
    }
    definition.source_text = Some(text.to_owned());
    definition.validate()?;
    Ok(definition)
}

/// Write the model `name`, its one card or its size bins `cards`, in a
/// library of its own, which every test reads, with the datasheet `points`.
/// Returns the library.
fn create(
    model: &mut Model,
    name: &str,
    cards: Vec<ProjectModelDefinition>,
    points: &[DatasheetCurve],
) -> Result<String, String> {
    let definitions = cards
        .into_iter()
        .map(|base| {
            let metadata = base.reconcile_metadata(None)?;
            Ok(ProjectModelRevisionDefinition::new(base, metadata))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let library = library_name_for(&model.model_library_manager, name);
    let mut candidate = model.model_library_manager.clone();
    let mut commit = candidate.create_project_size_bins(&library, name, &definitions)?;
    keep_points(&mut candidate, &mut commit, name, points);
    model.publish_project_model_candidate(candidate, commit, format!("save model {name}"))?;
    if let Err(error) = read_by_the_test(model, &library) {
        model.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Studio,
            format!("The test does not read {library}: {error}"),
        );
    }
    Ok(library)
}

/// Write `text`, the subcircuit `name`, as it is typed into a library of its
/// own, which every test reads, with the datasheet `points`. Returns the
/// library.
fn create_subcircuit(
    model: &mut Model,
    name: &str,
    text: &str,
    points: &[DatasheetCurve],
) -> Result<String, String> {
    let library = library_name_for(&model.model_library_manager, name);
    let mut kept = ModelLibrary::project_text(&library, text)?;
    kept.set_datasheet(name, points.to_vec());
    let mut candidate = model.model_library_manager.clone();
    candidate.add_library(kept.clone());
    let commit = ProjectModelCommit {
        library_name: library.clone(),
        model_name: name.to_owned(),
        before: None,
        after: kept,
        affects_execution: true,
    };
    model.publish_project_model_candidate(candidate, commit, format!("save model {name}"))?;
    if let Err(error) = read_by_the_test(model, &library) {
        model.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Studio,
            format!("The test does not read {library}: {error}"),
        );
    }
    Ok(library)
}

/// Write the cards of `save`, with the datasheet `points`, as the next
/// revisions of theirs in the project's library `held`, which holds the
/// model `was`.
fn revise(
    model: &mut Model,
    held: &ModelLibrary,
    was: &str,
    save: &Save,
    points: &[DatasheetCurve],
) -> Result<(), String> {
    let mut candidate = model.model_library_manager.clone();
    let mut commit = None;
    for (card, base) in save.cards.iter().zip(save.definitions()?) {
        let library = candidate
            .get_library(&held.name)
            .ok_or_else(|| format!("The project no longer holds {}.", held.name))?;
        let target = Target::of(library, &card.was.card)?;
        let metadata = base.reconcile_metadata(Some(&target.previous.metadata))?;
        let definition = ProjectModelRevisionDefinition::new(base, metadata);
        commit = Some(candidate.replace_project_model_revision_in_library(
            &held.name,
            target.source_id,
            target.library_revision,
            target.model_revision,
            &card.was.card,
            target.model_digest,
            &definition,
        )?);
    }
    let Some(mut commit) = commit else {
        return Ok(());
    };
    commit.before = Some(held.clone());
    commit.model_name.clone_from(&save.part);
    keep_points(&mut candidate, &mut commit, was, points);
    let name = &save.part;
    model.publish_project_model_candidate(candidate, commit, format!("save model {name}"))?;
    Ok(())
}

/// Write `points` into `commit`, for the model it writes in place of the one
/// called `was`.
fn keep_points(
    candidate: &mut ModelLibraryManager,
    commit: &mut ProjectModelCommit,
    was: &str,
    points: &[DatasheetCurve],
) {
    commit.after.set_datasheet(was, Vec::new());
    commit
        .after
        .set_datasheet(&commit.model_name, points.to_vec());
    candidate.add_library(commit.after.clone());
}

/// The revision a save replaces: the one the library holds now.
struct Target {
    source_id: crate::product::ModelSourceId,
    library_revision: crate::product::ObjectRevision,
    model_revision: crate::product::ObjectRevision,
    model_digest: ContentDigest,
    previous: ProjectModelRevisionDefinition,
}

impl Target {
    fn of(library: &ModelLibrary, card: &str) -> Result<Self, String> {
        let ModelSourceAuthority::ProjectOwned {
            source_id,
            revision,
            ..
        } = library.source_authority
        else {
            return Err(format!("The project does not own {}.", library.name));
        };
        let model = library
            .models
            .get(card)
            .ok_or_else(|| format!("{} no longer holds {card}.", library.name))?;
        let metadata = library
            .model_definition_metadata
            .get(card)
            .cloned()
            .ok_or_else(|| format!("{} keeps no definition of {card}.", library.name))?;
        let previous = ProjectModelRevisionDefinition::new(
            ProjectModelDefinition::from_device_model(model),
            metadata,
        );
        let canonical = previous
            .canonical_source()
            .map_err(|error| error.to_string())?;
        let model_digest = ContentDigest::from_bytes(Sha256::digest(canonical.as_bytes()).into());
        let model_revision = previous
            .project_source_identity()
            .map_err(|error| error.to_string())?
            .map_or(revision, |identity| identity.revision);
        Ok(Self {
            source_id,
            library_revision: revision,
            model_revision,
            model_digest,
            previous,
        })
    }
}

/// The edit as `save` left it: the project's own now, under the library and
/// the name it was saved as. Its text stays as the engineer wrote it, and
/// the project keeps the card as written.
fn saved(edit: &mut ModelEdit, library: &str, save: Save) {
    edit.key = format!("{library}\u{1f}{}", save.part);
    edit.name.clone_from(&save.part);
    let cards = save.after(edit, |card| card.site = None);
    edit.set_cards(cards);
    edit.library = Some(library.to_owned());
    edit.source_name = library.to_owned();
    edit.path = None;
    edit.new = false;
    edit.read_only = false;
    edit.saved_points = std::sync::Arc::clone(&edit.points);
}

/// A library name for a model `name` the project does not hold yet: the
/// model's name and "project", numbered when that is taken.
pub(super) fn library_name_for(manager: &ModelLibraryManager, name: &str) -> String {
    let stem = name
        .chars()
        .filter(|character| !character.is_control() && !matches!(character, '/' | '\\'))
        .take(100)
        .collect::<String>();
    let stem = if stem.trim().is_empty() {
        "model".to_owned()
    } else {
        stem.trim().to_owned()
    };
    let taken = |candidate: &str| {
        manager
            .libraries_sorted()
            .iter()
            .any(|library| library.name.eq_ignore_ascii_case(candidate))
    };
    let mut candidate = format!("{stem} project");
    let mut sequence = 2;
    while taken(&candidate) {
        candidate = format!("{stem} project {sequence}");
        sequence += 1;
    }
    candidate
}

/// Tick `library` for the open test when the test leaves it out, as one
/// step of the setup's history: a model the project owns is one its runs
/// read. Every test reads a new library unless it says otherwise, so this
/// is a step only for a name the test unticked before.
fn read_by_the_test(model: &mut Model, library: &str) -> Result<(), String> {
    if crate::state::model_library::reads_model_file(&model.sim_setup.model_file_choices, library) {
        return Ok(());
    }
    let before =
        model.setup_snapshot(crate::workbench::app_state::design_history::SetupParts::MODEL_FILES);
    let mut candidate = model.sim_setup.clone();
    for choice in &mut candidate.model_file_choices {
        if choice.file.eq_ignore_ascii_case(library) {
            choice.enabled = true;
        }
    }
    let receipt = candidate
        .commit_active_plan_configuration_change(format!("The test reads {library}."))
        .map_err(|error| error.to_string())?;
    model.sim_setup = candidate;
    model.record_setup_change(crate::state::SimulationPage::Models.label(), before);
    model.record_plan_receipt(receipt.status_line());
    Ok(())
}
