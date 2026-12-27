//! Desktop saves use the same revision and conflict protocol as Run.
//! One explicit save at a time per editor. A deck's include files are
//! written before the deck, so a failed include cannot publish a changed
//! root. A deck that cannot be written holds back no other deck.

use super::jobs::{Cancel, Job, JobError};
use super::*;
use crate::product::TransactionId;
use std::collections::{HashMap, HashSet};

/// Which files of the open decks a save writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveScope {
    /// The file in front, as it is.
    Front,
    /// Those of the files of the deck named, by include (none for the deck
    /// itself), that hold unsaved work: what a question about them names.
    Files(DeckId, Vec<Option<String>>),
    /// Every file of every open deck that holds unsaved work.
    Unsaved,
}

#[derive(Debug, Clone)]
pub struct FileSave {
    pub transaction: Option<TransactionId>,
    requested: Vec<EditedFile>,
    /// Why each deck a save of every deck leaves out is not written.
    held: Vec<String>,
    result: Job<SavedBeforeRun>,
    messages: MessageCatalog,
}

impl FileSave {
    fn start(
        netlist: &mut NetlistDocumentState,
        scope: SaveScope,
        transaction: Option<TransactionId>,
        messages: MessageCatalog,
    ) -> Result<Self, String> {
        let shown = netlist.front.include().map(str::to_owned);
        let not_a_file = || messages.text(MessageId::NetlistSaveNotADeckFile);
        let decks: Vec<DeckId> = match &scope {
            SaveScope::Front => vec![netlist.front_deck().ok_or_else(not_a_file)?],
            SaveScope::Files(deck, _) => vec![netlist.decks.get(*deck).ok_or_else(not_a_file)?],
            SaveScope::Unsaved => netlist.decks.iter().collect(),
        }
        .into_iter()
        .filter(|deck| !deck.is_stored())
        .map(|deck| deck.id)
        .collect();
        if decks.is_empty() {
            return Err(not_a_file());
        }
        let open = &netlist.decks;
        let mut held = Vec::new();
        let mut edits: Vec<(DeckId, Vec<EditedFile>)> = Vec::new();
        for deck in &decks {
            let files: Vec<_> = match &scope {
                SaveScope::Front => {
                    let file = open
                        .file(*deck, shown.as_deref())
                        .ok_or_else(|| not_open(messages, shown.as_deref()))?;
                    vec![(shown.clone(), file)]
                }
                SaveScope::Files(_, named) => unsaved_files_of(open, *deck, &|key| {
                    named.iter().any(|name| name.as_deref() == key)
                }),
                SaveScope::Unsaved => unsaved_files_of(open, *deck, &|_| true),
            };
            match files.iter().find_map(|(_, file)| held_back(file, messages)) {
                Some(why) if scope == SaveScope::Unsaved => held.push(why),
                Some(why) => return Err(why),
                None => edits.push((
                    *deck,
                    files
                        .into_iter()
                        .map(|(key, file)| EditedFile::capture(key, file, ask_to_save(&file.path)))
                        .collect(),
                )),
            }
        }
        if edits.is_empty() {
            return Err(held.join(" "));
        }
        let requested: Vec<_> = edits
            .iter()
            .flat_map(|(_, files)| files.iter().cloned())
            .collect();
        let snapshot = decks
            .iter()
            .filter_map(|deck| open.snapshot(*deck))
            .collect::<Vec<_>>();
        let result = Job::start(move |cancel| Ok(save_decks(&snapshot, edits, messages, &cancel)))
            .map_err(|error| error.text(messages))?;
        for edit in &requested {
            if let Some(file) = netlist
                .decks
                .file_at_mut(edit.include.as_deref(), &edit.path)
            {
                file.pending_save = Some(edit.save);
            }
        }
        Ok(Self {
            transaction,
            requested,
            held,
            result,
            messages,
        })
    }

    pub fn cancel(&self) {
        self.result.cancel();
    }
}

/// The files of the open deck `deck` that `named` names and that hold
/// unsaved work, by include (none for the deck itself): the include files
/// that show with it first, since they are written before the deck that
/// reads them.
fn unsaved_files_of<'a>(
    open: &'a crate::workbench::documents::open_decks::OpenDecks,
    deck: DeckId,
    named: &dyn Fn(Option<&str>) -> bool,
) -> Vec<(Option<String>, &'a OpenFile)> {
    open.includes_of(deck)
        .map(|file| (Some(file.key()), file))
        .chain(open.get(deck).map(|deck| (None, &deck.root)))
        .filter(|(key, file)| named(key.as_deref()) && file.holds_unsaved_work())
        .collect()
}

/// Why the unsaved `file` cannot be written now, or `None` when it can.
fn held_back(file: &OpenFile, messages: MessageCatalog) -> Option<String> {
    let why = if file.pending_save.is_some() {
        MessageId::NetlistFileStillSaving
    } else if file.disk_change.is_some() {
        MessageId::NetlistSaveChangedOnDisk
    } else {
        return None;
    };
    Some(messages.format(why, &[("name", &file.name())]))
}

/// Write each deck's files in `edits`, one deck after the other. A deck
/// that is not written, or a file of it open twice with two texts, leaves
/// the other decks to be written.
fn save_decks(
    snapshot: &[DeckFiles],
    edits: Vec<(DeckId, Vec<EditedFile>)>,
    messages: MessageCatalog,
    cancel: &Cancel,
) -> SavedBeforeRun {
    let mut seen = HashMap::new();
    let mut twice = HashSet::new();
    for file in snapshot.iter().flat_map(files_shown_with) {
        let identity = file_identity(&file.path);
        if let Some(other) = seen.insert(identity.clone(), &file.text)
            && other != &file.text
        {
            twice.insert(identity);
        }
    }
    let mut all = SavedBeforeRun::default();
    let mut refusals = Vec::new();
    for (deck, files) in edits {
        let clash = snapshot
            .iter()
            .filter(|open| open.deck.id == deck && !twice.is_empty())
            .flat_map(files_shown_with)
            .find(|file| twice.contains(&file_identity(&file.path)));
        let saved = match clash {
            Some(file) => {
                refusals.push(
                    messages.format(MessageId::NetlistFileOpenTwice, &[("name", &file.name())]),
                );
                SavedBeforeRun::canceled(files)
            }
            None => save(files, messages, cancel),
        };
        all.files.extend(saved.files);
        refusals.extend(saved.refusal);
    }
    all.refusal = (!refusals.is_empty()).then(|| refusals.join(" "));
    all
}

/// The deck's own file, then the include files that show with it.
fn files_shown_with(deck: &DeckFiles) -> impl Iterator<Item = &OpenFile> {
    std::iter::once(&deck.root).chain(&deck.includes)
}

fn save(edits: Vec<EditedFile>, messages: MessageCatalog, cancel: &Cancel) -> SavedBeforeRun {
    let _guard = hold_deck_files();
    let mut saved = SavedBeforeRun::default();
    let mut written = HashMap::new();
    let mut stopped_at = None;
    for mut file in edits {
        let key = file_identity(&file.path);
        let result = if saved.refusal.is_some() {
            None
        } else if let Some(already) = written.get(&key).cloned() {
            Some(already)
        } else {
            let result = cancel.check().and_then(|()| {
                if save_order(&file.path, |_| {}).operation != file.save {
                    return Err(messages
                        .format(
                            MessageId::NetlistSaveSuperseded,
                            &[("name", &file_name(&file.path))],
                        )
                        .into());
                }
                write_edited_file(&mut file, messages, cancel)
            });
            match result {
                Ok(wrote) => {
                    written.insert(key, wrote.clone());
                    Some(wrote)
                }
                Err(why) => {
                    // Every other reason names the file; a cancel does not.
                    saved.refusal = Some(match why {
                        JobError::Cancelled => {
                            not_saved(messages, &file_name(&file.path), &why.text(messages))
                        }
                        why => why.text(messages),
                    });
                    stopped_at = Some((saved.files.len(), key));
                    None
                }
            }
        };
        if let Some((stamp, _)) = &result {
            mark_committed(&file.path, file.save, stamp);
        }
        saved.files.push((file, result));
    }
    // The files the stop left unsaved, each named once: a file written
    // under another path was saved.
    if let (Some((at, stopped)), Some(refusal)) = (stopped_at, saved.refusal.as_mut()) {
        let mut named = HashSet::from([stopped]);
        let unsaved: Vec<_> = saved.files[at + 1..]
            .iter()
            .filter(|(file, _)| {
                let key = file_identity(&file.path);
                !written.contains_key(&key) && named.insert(key)
            })
            .map(|(file, _)| file_name(&file.path))
            .collect();
        let either = match unsaved.as_slice() {
            [] => None,
            [name] => {
                Some(messages.format(MessageId::NetlistFileNotSavedEither, &[("name", name)]))
            }
            names => Some(messages.format(
                MessageId::NetlistFilesNotSavedEither,
                &[("names", &names.join(", "))],
            )),
        };
        if let Some(either) = either {
            refusal.push(' ');
            refusal.push_str(&either);
        }
    }
    saved
}

impl crate::workbench::slots::code::SourceState {
    /// Write the files of the open deck `scope` names away from the frame;
    /// `transaction` is the project save waiting on them, if one is.
    pub fn start_file_save(
        &mut self,
        scope: SaveScope,
        transaction: Option<TransactionId>,
        messages: MessageCatalog,
    ) -> Result<(), String> {
        if self.file_save.is_some() || self.save_as_task.is_some() {
            return Err(messages.text(MessageId::NetlistSaveInProgress));
        }
        self.file_save = Some(Box::new(FileSave::start(
            &mut self.netlist,
            scope,
            transaction,
            messages,
        )?));
        Ok(())
    }

    /// Apply a completion only to the same document and requested revision.
    /// A newer edit keeps its dirty flag and gets the new baseline. A file
    /// whose tab closed during the save is left out: the files still open
    /// take in what the save wrote, and the save fails only where a file did
    /// not write.
    pub fn poll_file_save(&mut self) -> Option<Result<Vec<String>, String>> {
        let result = self.file_save.as_ref()?.result.poll()?;
        let request = *self.file_save.take()?;
        let saved = result.unwrap_or_else(|error| {
            let mut failed = SavedBeforeRun::canceled(request.requested);
            failed.refusal = Some(error.text(request.messages));
            failed
        });
        let paths = saved
            .written_paths()
            .map(save_as::path_text)
            .collect::<Vec<_>>();
        let names = saved
            .written_paths()
            .map(file_name)
            .collect::<Vec<_>>()
            .join(", ");
        let error = land_saved_before_run(&mut self.netlist, saved)
            .into_iter()
            .chain(request.held)
            .reduce(|all, why| format!("{all} {why}"));
        Some(match error {
            None => Ok(paths),
            Some(error) if paths.is_empty() => Err(error),
            Some(error) => Err(request.messages.format(
                MessageId::NetlistSavedSomeFiles,
                &[("names", &names), ("error", &error)],
            )),
        })
    }

    pub fn save_front_file(&mut self, messages: MessageCatalog) -> Result<(), String> {
        if !self.netlist.front.shows_deck() {
            return Err(messages.text(MessageId::NetlistSaveNotADeckFile));
        }
        self.start_file_save(SaveScope::Front, None, messages)?;
        if let Some(result) = self.poll_file_save() {
            result?;
        }
        Ok(())
    }
}
