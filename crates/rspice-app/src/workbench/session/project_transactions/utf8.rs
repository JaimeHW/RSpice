//! The question whether to keep a file as UTF-8, which a save, an export or
//! a run asks when the file holds a character its encoding cannot.

use super::file_review::deck_question;
#[cfg(not(target_arch = "wasm32"))]
use super::*;
use crate::workbench::RSpiceApp;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_code::workbench::documents::deck_files::discard::DeckAnswer;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_code::workbench::documents::deck_files::utf8_question::unfit_sources;
use rspice_app_code::workbench::documents::deck_files::utf8_question::{AfterUtf8, keep_as_utf8};
use rspice_app_workbench::ui::widgets::{Dialog, DialogChoice, DialogSize};
use rspice_app_workbench::workbench::localization::MessageId;

#[cfg(not(target_arch = "wasm32"))]
impl AppState {
    /// Hold a save of the whole project while an edited file has a character
    /// its encoding cannot hold, and ask.
    pub(super) fn hold_save_for_utf8(&mut self) -> Option<SaveRequestOutcome> {
        let transaction = TransactionId::new();
        let mut files = self.code.unfit_unsaved(None);
        files.extend(unfit_sources(&self.model));
        self.code
            .ask_for_utf8(files, AfterUtf8::ProjectSave(transaction))
            .then_some(SaveRequestOutcome::CanonicalPending(transaction))
    }

    /// Go on with the held save once the question is answered, or say that
    /// it was stopped.
    pub(super) fn poll_utf8_save(&mut self) -> Option<SaveContinuationEvent> {
        let question = self.code.utf8_question.take_if(|question| {
            matches!(question.then, AfterUtf8::ProjectSave(_)) && question.answer.is_some()
        })?;
        let AfterUtf8::ProjectSave(transaction) = question.then else {
            return None;
        };
        if question.answer == Some(false) {
            return Some(SaveContinuationEvent::Cancelled(transaction));
        }
        let outcome = self.save_project_scope(SaveScope::AllDocuments);
        self.went_on_as(transaction, outcome)
    }
}

impl RSpiceApp {
    /// Draw the question while it waits for its answer. Returns whether it
    /// is asked.
    pub(super) fn ask_to_keep_as_utf8(&mut self, ctx: &egui::Context) -> bool {
        let Some(question) = self
            .state
            .code
            .utf8_question
            .as_deref()
            .filter(|question| question.answer.is_none())
        else {
            return false;
        };
        let messages = self.state.workbench.messages();
        let (sentence, files) = question.words(messages);
        let choice = Dialog::new(
            messages.text(MessageId::NetlistUtf8Title),
            messages.text(MessageId::NetlistUtf8Save),
        )
        .description(sentence.clone())
        .size(DialogSize::Confirmation)
        .ghost(messages.text(MessageId::CommonCancel))
        .show(ctx, |ui| deck_question(ui, &sentence, &files));
        match choice {
            DialogChoice::Primary => self.answer_utf8(true),
            DialogChoice::Ghost | DialogChoice::Cancelled => self.answer_utf8(false),
            DialogChoice::Secondary | DialogChoice::None => {}
        }
        true
    }

    /// Carry out the answer: with `keep` the files are UTF-8 from now on and
    /// what asked goes on; else it does not.
    pub(crate) fn answer_utf8(&mut self, mut keep: bool) {
        let Some(mut question) = self.state.code.utf8_question.take() else {
            return;
        };
        if keep
            && let Err(why) = keep_as_utf8(
                &mut self.state.model,
                &mut self.state.code.netlist,
                &question.files,
            )
        {
            keep = false;
            let messages = self.state.workbench.messages();
            let title = messages.text(MessageId::NetlistFileNotSavedTitle);
            self.state.report_failure(title, why);
        }
        match question.then {
            AfterUtf8::ProjectSave(_) => {
                question.answer = Some(keep);
                self.state.code.utf8_question = Some(question);
            }
            _ if !keep => {}
            AfterUtf8::Command(key) => self.execute_command_key(key),
            #[cfg(not(target_arch = "wasm32"))]
            AfterUtf8::DeckChoice => self.state.answer_deck_choice(DeckAnswer::Save),
            #[cfg(not(target_arch = "wasm32"))]
            AfterUtf8::SaveAsForm => {
                self.state.submit_deck_form();
            }
            #[cfg(target_arch = "wasm32")]
            AfterUtf8::DeckChoice | AfterUtf8::SaveAsForm => {}
        }
    }
}
