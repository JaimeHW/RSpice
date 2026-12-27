//! The question a save asks about a source file changed on disk while an
//! edit of it is not saved yet: whose text to keep. The save goes on once
//! every such file is answered.

use super::file_review::deck_question;
use super::*;
use rspice_app_code::workbench::documents::netlist_document::{
    CompareSide, compare, source_file_name,
};
use rspice_app_code::workbench::documents::source_editing::disk_changes::{self, HeldSave};
use rspice_app_state::state::workspace::{ChangedSourceFile, source_files_changed_on_disk};
use rspice_app_workbench::ui::widgets::{Button, Dialog, DialogChoice, DialogSize};
use rspice_app_workbench::workbench::localization::MessageId;

/// What the reader answered the question about one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangedSourceAnswer {
    KeepMine,
    Reload,
    /// Look at both texts first. The save, and what waited for it, is let
    /// go: the file's page offers the same choice.
    Compare,
    Cancel,
}

impl AppState {
    /// Hold a save of the whole project while a source file it would write
    /// changed on disk since the edit began, and ask about each. Only the
    /// files with an unsaved edit are read.
    pub(super) fn hold_save_for_changed_sources(&mut self) -> Option<SaveRequestOutcome> {
        let files = source_files_changed_on_disk(&mut self.model.workspace.content.project_sources);
        if files.is_empty() {
            return None;
        }
        let transaction = TransactionId::new();
        self.code.held_source_save = Some(Box::new(HeldSave {
            transaction,
            files,
            stopped: false,
        }));
        Some(SaveRequestOutcome::CanonicalPending(transaction))
    }

    /// The file the held save asks about now.
    pub(crate) fn changed_source_asked(&self) -> Option<&ChangedSourceFile> {
        self.code
            .held_source_save
            .as_ref()
            .filter(|held| !held.stopped)?
            .files
            .first()
    }

    /// Go on with the held save once every file is answered, or say that it
    /// was stopped. The disk is looked at again as it goes on, so a file
    /// changed once more is asked about once more.
    pub(super) fn poll_held_source_save(&mut self) -> Option<SaveContinuationEvent> {
        let held = self
            .code
            .held_source_save
            .take_if(|held| held.stopped || held.files.is_empty())?;
        if held.stopped {
            return Some(SaveContinuationEvent::Cancelled(held.transaction));
        }
        let outcome = self.save_project_scope(SaveScope::AllDocuments);
        self.went_on_as(held.transaction, outcome)
    }

    /// Carry out the answer about the file asked about.
    pub(crate) fn answer_changed_source(&mut self, answer: ChangedSourceAnswer) {
        let messages = self.workbench.messages();
        let Some(file) = self.changed_source_asked().cloned() else {
            return;
        };
        let Some(mut held) = self.code.held_source_save.take() else {
            return;
        };
        match answer {
            ChangedSourceAnswer::KeepMine => {
                disk_changes::keep_mine(&mut self.model, &file.logical_path);
                held.files.remove(0);
            }
            ChangedSourceAnswer::Reload => match disk_changes::reload_from_disk(
                &mut self.model,
                &mut self.code.source_editing,
                file.source,
                &file.logical_path,
                messages,
            ) {
                Ok(()) => {
                    held.files.remove(0);
                }
                Err(why) => {
                    held.stopped = true;
                    self.report_failure(messages.text(MessageId::NetlistFilesNotSavedTitle), why);
                }
            },
            ChangedSourceAnswer::Compare => {
                let _ = self
                    .workbench
                    .confirmation_dialog
                    .take_canonical_save(held.transaction);
                self.compare_changed_source(file);
                return;
            }
            ChangedSourceAnswer::Cancel => held.stopped = true,
        }
        self.code.held_source_save = Some(held);
    }

    fn compare_changed_source(&mut self, file: ChangedSourceFile) {
        let messages = self.workbench.messages();
        let name = source_file_name(&file.logical_path);
        let (id, path) = (file.source, file.logical_path);
        match compare(
            &mut self.model,
            &mut self.code.netlist,
            &self.runs,
            CompareSide::SourceOnDisk {
                id,
                path: path.clone(),
            },
            CompareSide::Source { id, path },
            messages,
        ) {
            Ok(()) => {
                self.workbench.activate(Workspace::Netlist);
                self.prompt(
                    messages.format(MessageId::SourceComparedInsteadOfSaved, &[("name", &name)]),
                );
            }
            Err(why) => {
                self.report_failure(messages.text(MessageId::NetlistFilesNotSavedTitle), why);
            }
        }
    }

    /// Draw the question while a save waits for its answer. Returns whether
    /// it is asked.
    pub(super) fn ask_about_changed_source(&mut self, ctx: &egui::Context) -> bool {
        let Some(file) = self.changed_source_asked() else {
            return false;
        };
        let messages = self.workbench.messages();
        let sentence = messages.format(
            MessageId::SourceChangedOnDiskQuestion,
            &[("name", &source_file_name(&file.logical_path))],
        );
        let path = [file.path.display().to_string()];
        let mut comparing = false;
        let choice = Dialog::new(
            messages.text(MessageId::SourceChangedOnDiskTitle),
            messages.text(MessageId::NetlistDeckKeepMine),
        )
        .description(sentence.clone())
        .size(DialogSize::Confirmation)
        .primary_on_enter(false)
        .secondary(messages.text(MessageId::NetlistDeckReload))
        .ghost(messages.text(MessageId::CommonCancel))
        .show(ctx, |ui| {
            deck_question(ui, &sentence, &path);
            comparing = Button::new(&messages.text(MessageId::NetlistDeckCompare))
                .compact()
                .show(ui)
                .clicked();
        });
        let answer = match choice {
            _ if comparing => ChangedSourceAnswer::Compare,
            DialogChoice::Primary => ChangedSourceAnswer::KeepMine,
            DialogChoice::Secondary => ChangedSourceAnswer::Reload,
            DialogChoice::Ghost | DialogChoice::Cancelled => ChangedSourceAnswer::Cancel,
            DialogChoice::None => return true,
        };
        self.answer_changed_source(answer);
        true
    }
}
