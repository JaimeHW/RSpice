//! Desktop saves use the same revision and conflict protocol as Run.
//! One explicit save at a time per editor. Save All writes dependencies
//! first so a failed include cannot publish a changed root.

use super::jobs::{Cancel, Job, JobError};
use super::*;
use crate::product::TransactionId;
use std::collections::HashMap;

/// Which files of the open deck a save writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveScope {
    /// The file in front, as it is.
    Front,
    /// Those of the files named, by include (none for the deck itself),
    /// that hold unsaved work: what a question about them names.
    Files(Vec<Option<String>>),
    /// Every file of the deck that holds unsaved work.
    Unsaved,
}

#[derive(Debug, Clone)]
pub struct FileSave {
    pub transaction: Option<TransactionId>,
    deck: DeckId,
    requested: Vec<EditedFile>,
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
        let deck = netlist
            .open_deck
            .as_mut()
            .filter(|d| !d.is_stored())
            .ok_or_else(|| messages.text(MessageId::NetlistSaveNotADeckFile))?;
        // Includes are written before the deck that reads them.
        let unsaved = |named: &dyn Fn(Option<&str>) -> bool| -> Vec<_> {
            deck.includes
                .iter()
                .map(|file| (Some(file.key()), file))
                .chain(std::iter::once((None, &deck.root)))
                .filter(|(key, file)| named(key.as_deref()) && file.holds_unsaved_work())
                .collect()
        };
        let files: Vec<_> = match &scope {
            SaveScope::Front => {
                let file = deck
                    .file(shown.as_deref())
                    .ok_or_else(|| not_open(messages, shown.as_deref()))?;
                vec![(shown, file)]
            }
            SaveScope::Files(named) => {
                unsaved(&|key| named.iter().any(|name| name.as_deref() == key))
            }
            SaveScope::Unsaved => unsaved(&|_| true),
        };
        for (_, file) in &files {
            if file.pending_save.is_some() {
                return Err(
                    messages.format(MessageId::NetlistFileStillSaving, &[("name", &file.name())])
                );
            }
            if file.disk_change.is_some() {
                return Err(messages.format(
                    MessageId::NetlistSaveChangedOnDisk,
                    &[("name", &file.name())],
                ));
            }
        }
        let requested: Vec<_> = files
            .into_iter()
            .map(|(key, file)| EditedFile::capture(key, file, ask_to_save(&file.path)))
            .collect();
        let edits = requested.clone();
        let snapshot = deck.clone();
        let result = Job::start(move |cancel| save(snapshot, edits, messages, cancel))
            .map_err(|error| error.text(messages))?;
        for edit in &requested {
            if let Some(file) = deck.file_mut(edit.include.as_deref()) {
                file.pending_save = Some(edit.save);
            }
        }
        Ok(Self {
            transaction,
            deck: deck.id,
            requested,
            result,
            messages,
        })
    }

    pub fn cancel(&self) {
        self.result.cancel();
    }
}

fn save(
    snapshot: OpenDeck,
    edits: Vec<EditedFile>,
    messages: MessageCatalog,
    cancel: Cancel,
) -> Result<SavedBeforeRun, JobError> {
    let mut seen = HashMap::new();
    for file in std::iter::once(&snapshot.root).chain(&snapshot.includes) {
        if let Some(other) = seen.insert(file_identity(&file.path), &file.text)
            && other != &file.text
        {
            return Err(messages
                .format(MessageId::NetlistFileOpenTwice, &[("name", &file.name())])
                .into());
        }
    }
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
                write_edited_file(&mut file, messages, &cancel)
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
        let mut named = std::collections::HashSet::from([stopped]);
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
    Ok(saved)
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
    /// A newer edit keeps its dirty flag and gets the new baseline.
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
        let changed = self
            .netlist
            .open_deck
            .as_ref()
            .is_none_or(|d| d.id != request.deck);
        let error = if changed {
            Some(request.messages.text(MessageId::NetlistSaveDeckChanged))
        } else {
            land_saved_before_run(&mut self.netlist, saved)
        };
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
