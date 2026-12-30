//! File-backed work is owned by editors. A project snapshot only carries
//! references to these files and can never stand in for writing them.

use super::*;
use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::documents::deck_files;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_code::workbench::documents::deck_files::discard::DeckAnswer;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_code::workbench::documents::deck_files::utf8_question::AfterUtf8;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_models::workbench::surfaces::workspace::follow_edit_save;
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_services::io::native_window::{
    MessageButtons, MessageDialog, MessageDialogResult, MessageLevel,
};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::ui::widgets::{Dialog, DialogChoice, DialogSize};
#[cfg(not(target_arch = "wasm32"))]
use rspice_app_workbench::workbench::localization::MessageId;
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

impl AppState {
    pub(crate) fn deck_review_open(&self) -> bool {
        if self.code.utf8_question.is_some() {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.code.save_as_form.is_some()
                || self.code.save_as_review.is_some()
                || self.code.deck_drafts.offering()
                || self
                    .code
                    .deck_choice
                    .as_ref()
                    .is_some_and(|choice| choice.answer.is_none())
                || self.changed_source_asked().is_some()
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn submit_deck_form(&mut self) -> bool {
        let Some(form) = self.code.save_as_form.as_deref().cloned() else {
            return false;
        };
        let unfit = self.code.unfit_in_front(form.copy);
        if self.code.ask_for_utf8(unfit, AfterUtf8::SaveAsForm) {
            return false;
        }
        self.begin_save_as(deck_files::save_as::Request::Form(form))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_deck_review(&mut self, accepted: bool) -> bool {
        let Some(review) = self.code.save_as_review.take() else {
            return false;
        };
        accepted && self.begin_save_as(deck_files::save_as::Request::Approved(review))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn begin_save_as(&mut self, request: deck_files::save_as::Request) -> bool {
        if self.wait_for_deck_save() {
            return false;
        }
        match deck_files::save_as::Pending::start(
            &self.model,
            &self.code.netlist,
            request,
            self.workbench.messages(),
        ) {
            Ok(task) => {
                self.code.save_as_task = Some(Box::new(task));
                self.poll_deck_save_as()
            }
            Err(error) => {
                let title = self
                    .workbench
                    .messages()
                    .text(MessageId::NetlistDeckNotSavedTitle);
                self.report_failure(title, error);
                false
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_deck_save_as(&mut self) -> bool {
        use deck_files::save_as::Outcome;
        let Some(outcome) = self
            .code
            .save_as_task
            .as_ref()
            .and_then(|task| task.poll(&self.model, &self.code.netlist))
        else {
            return false;
        };
        self.code.save_as_task = None;
        match outcome {
            Ok(Outcome::Cancelled) => return false,
            Ok(Outcome::Picker) => return self.choose_save_as_path(),
            Ok(Outcome::Form(form)) => self.code.save_as_form = Some(Box::new(form)),
            Ok(Outcome::Review(plan)) => self.code.save_as_review = Some(plan),
            Ok(Outcome::Published(published)) => {
                let name = published.apply(
                    &mut self.model,
                    &mut self.code.netlist,
                    &mut self.code.netlist_open_documents,
                    &mut self.runs,
                );
                // The form was asked only of a deck that includes other
                // files: the sentence says where those are read from now.
                let saved = match self.code.save_as_form.take() {
                    Some(form) if form.copy => MessageId::NetlistSavedDeckAsWithCopies,
                    Some(_) => MessageId::NetlistSavedDeckAsWithOriginals,
                    None => MessageId::NetlistSavedDeckAs,
                };
                self.code.source_editing.include_resolutions.clear();
                self.prompt(self.workbench.messages().format(saved, &[("name", &name)]));
                return true;
            }
            Err(why) => {
                if let Some(form) = self.code.save_as_form.as_mut() {
                    form.error = Some(why);
                } else {
                    let title = self
                        .workbench
                        .messages()
                        .text(MessageId::NetlistDeckNotSavedTitle);
                    self.report_failure(title, why);
                }
            }
        }
        false
    }

    pub(crate) fn standalone_dirty(&self) -> bool {
        !self.platform.project_lifecycle.is_open()
            && self.model.schematic.session.is_dirty
            && (self.model.schematic.session.current_file.is_some()
                || self.platform.browser_schematic_save_name.is_some())
    }

    pub(crate) fn external_work(&self) -> bool {
        self.standalone_dirty() || deck_files::unsaved_files(&self.code.netlist) != 0
    }

    pub(crate) fn file_changes(&self) -> bool {
        self.external_work() || has_unsaved_changes_fresh(self)
    }

    /// Have the question just asked say which field holds text that no save
    /// takes, and why it was refused.
    pub(crate) fn name_refused_text(&mut self) {
        self.workbench.confirmation_dialog.review_hint = self.shell.left_out.clone();
    }

    /// Whether leaving the project loses work: unsaved changes, or text that
    /// a field refused and still holds, which is in no save.
    pub(crate) fn leaving_loses_work(&self) -> bool {
        self.file_changes() || self.shell.left_out.is_some()
    }

    /// Dispatch through the ordinary confirmation continuation. The
    /// project-only review cannot see a reference's open editor, nor the text
    /// a field refused.
    pub(super) fn review_close(&mut self, destination: ProjectCloseDestination) {
        if self.external_work() || self.shell.left_out.is_some() {
            self.workbench
                .confirmation_dialog
                .show(ConfirmationAction::CloseProject(destination));
            self.name_refused_text();
        } else {
            self.workbench
                .project_review_dialog
                .show_close_project(destination);
        }
    }

    /// Whether a save that the reader asked for is not over: it is being
    /// written, or a question about it is open.
    pub(crate) fn asked_save_goes_on(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        let asks = self.code.save_as_task.is_some()
            || self.code.held_source_save.is_some()
            || self.platform.project_lifecycle.save_conflict.is_some();
        #[cfg(target_arch = "wasm32")]
        let asks = false;
        asks || self.save_is_running()
            || self.models.workspace.is_saving()
            || self.platform.project_lifecycle.operation_in_progress()
    }

    /// Keep the project alive until pending file saves have landed. Editors
    /// remain interactive and any edits made in the meantime stay dirty.
    pub(crate) fn wait_for_deck_save(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.code.file_save.is_some()
            || self.code.save_as_task.is_some()
            || self.code.held_source_save.is_some()
            || self.code.utf8_question.is_some()
            || self.shell.project_save.is_some()
        {
            self.prompt_warning(
                self.workbench
                    .messages()
                    .text(MessageId::NetlistSaveInProgress),
            );
            return true;
        }
        false
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn files_failed(&mut self, why: &str) {
        if deck_files::show_conflict(
            &mut self.model,
            &mut self.code.netlist,
            &mut self.code.netlist_open_documents,
            self.workbench.messages(),
        ) {
            self.workbench.activate(Workspace::Netlist);
        }
        let title = if deck_files::unsaved_files(&self.code.netlist) == 1 {
            MessageId::NetlistFileNotSavedTitle
        } else {
            MessageId::NetlistFilesNotSavedTitle
        };
        let title = self.workbench.messages().text(title);
        self.report_failure(title, why);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_external_save(&mut self) -> Option<SaveContinuationEvent> {
        if self.shell.project_save.is_some() {
            return self.poll_project_save();
        }
        if let Some(event) = self.poll_utf8_save() {
            return Some(event);
        }
        if self.code.held_source_save.is_some() {
            return self.poll_held_source_save();
        }
        if self.code.file_save.is_none() && self.models.workspace.is_saving() {
            return self.poll_model_save();
        }
        let transaction = self.code.file_save.as_ref()?.transaction;
        let written = self.code.poll_file_save()?;
        let Some(transaction) = transaction else {
            match written {
                Ok(_) => self.continue_after_deck_save(),
                Err(why) => {
                    // A question asked before a tab closed waits no longer:
                    // the tab stays with its edits.
                    self.code
                        .deck_choice
                        .take_if(|choice| choice.answer == Some(DeckAnswer::Save));
                    let title = self
                        .workbench
                        .messages()
                        .text(MessageId::NetlistFileNotSavedTitle);
                    self.report_failure(title, why);
                }
            }
            return None;
        };
        let outcome = self.save_after_files(SaveScope::AllDocuments, written);
        match self.went_on_as(transaction, outcome) {
            // The reader typed in a deck while its file was written.
            Some(SaveContinuationEvent::Saved(_))
                if deck_files::unsaved_files(&self.code.netlist) != 0 =>
            {
                Some(SaveContinuationEvent::SavedWithNewerChanges(transaction))
            }
            went_on => went_on,
        }
    }

    /// Take the save of the model being edited once its file is read, say how
    /// it went, and go on with the save of the project that waited for it.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_model_save(&mut self) -> Option<SaveContinuationEvent> {
        let models = &mut self.models.workspace;
        let ended = follow_edit_save(models, &mut self.model, &self.platform)?;
        let left_out = match ended.said {
            // The save of the project says it saved everything.
            Some(Ok(_)) if ended.waiting.is_some() => None,
            Some(Ok(said)) => {
                self.workbench.prompt(said);
                None
            }
            Some(Err(refusal)) => {
                self.report_failure("Model not saved", refusal.clone());
                Some(refusal)
            }
            None => return ended.waiting.map(SaveContinuationEvent::Cancelled),
        };
        let transaction = ended.waiting?;
        let outcome = crate::workbench::workflows::file_actions::save_with_model(self, left_out);
        self.went_on_as(transaction, outcome)
    }

    /// The save `transaction` waited, and went on as `outcome` says: what
    /// waits for it waits for the transaction it went on as, or is told how
    /// it ended.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn went_on_as(
        &mut self,
        transaction: TransactionId,
        outcome: SaveRequestOutcome,
    ) -> Option<SaveContinuationEvent> {
        Some(match outcome {
            SaveRequestOutcome::CanonicalComplete => SaveContinuationEvent::Saved(transaction),
            SaveRequestOutcome::CanonicalPending(next) => {
                let dialog = &mut self.workbench.confirmation_dialog;
                if let Some(pending) = dialog.take_canonical_save(transaction) {
                    dialog.await_canonical_save(
                        next,
                        pending.action,
                        pending.path,
                        pending.recent_kind,
                        pending.example,
                    );
                }
                return None;
            }
            SaveRequestOutcome::Failed(why) => SaveContinuationEvent::Failed(transaction, why),
            _ => SaveContinuationEvent::Cancelled(transaction),
        })
    }

    /// Before the tab `tab` closes with unsaved work in the files behind
    /// it, ask Save, Don't save or Cancel; whether the tab stays for the
    /// answer. A tab answered with Don't save closes as answered.
    pub(crate) fn keeps_tab_to_ask(
        &mut self,
        tab: &rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId,
    ) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use deck_files::discard::DeckChoice;
            let Some(question) = DeckChoice::closing(&self.code.netlist, tab) else {
                return false;
            };
            match self.code.deck_choice.as_deref() {
                Some(choice)
                    if choice.closes(tab) && choice.answer == Some(DeckAnswer::DontSave) =>
                {
                    false
                }
                Some(_) => {
                    self.prompt_warning(
                        self.workbench
                            .messages()
                            .text(MessageId::NetlistSaveInProgress),
                    );
                    true
                }
                None => {
                    self.code.deck_choice = Some(Box::new(question));
                    true
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = tab;
            false
        }
    }

    /// Carry out the answer to the question about the open deck's unsaved
    /// files. Save writes exactly the files the question names, and what
    /// follows waits for them. Don't save lets the files' edits go once
    /// what follows is done.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn answer_deck_choice(&mut self, answer: DeckAnswer) {
        let Some(mut choice) = self.code.deck_choice.take() else {
            return;
        };
        match answer {
            DeckAnswer::Save => {
                let unfit = self
                    .code
                    .unfit_unsaved(Some((choice.deck, &choice.files[..])));
                if self.code.ask_for_utf8(unfit, AfterUtf8::DeckChoice) {
                    self.code.deck_choice = Some(choice);
                    return;
                }
                let messages = self.workbench.messages();
                let scope = deck_files::SaveScope::Files(choice.deck, choice.files.clone());
                match self.code.start_file_save(scope, None, messages) {
                    Ok(()) => {
                        choice.answer = Some(DeckAnswer::Save);
                        self.code.deck_choice = Some(choice);
                    }
                    Err(why) => {
                        self.report_failure(
                            messages.text(MessageId::NetlistFileNotSavedTitle),
                            why,
                        );
                    }
                }
            }
            DeckAnswer::DontSave => {
                choice.answer = Some(DeckAnswer::DontSave);
                let (deck, files) = (choice.deck, choice.files.clone());
                let then = choice.then.clone();
                self.code.deck_choice = Some(choice);
                let closed = self.follow_deck_choice(deck, &then)
                    && matches!(then, deck_files::discard::AfterDeckChoice::CloseTab(_));
                self.code.deck_choice = None;
                // A closed tab's edits go now; a revert lets them go
                // itself.
                if closed {
                    self.drop_deck_edits(deck, &files);
                }
            }
        }
    }

    /// Once the files a question named are saved, do what follows it,
    /// unless one of them was edited again meanwhile: then its tab stays.
    #[cfg(not(target_arch = "wasm32"))]
    fn continue_after_deck_save(&mut self) {
        let Some(choice) = self
            .code
            .deck_choice
            .take_if(|choice| choice.answer == Some(DeckAnswer::Save))
        else {
            return;
        };
        if !choice.still_unsaved(&self.code.netlist) {
            self.follow_deck_choice(choice.deck, &choice.then);
        }
    }

    /// Do what follows an answered question about the files of the open
    /// deck `deck`; whether it was done.
    #[cfg(not(target_arch = "wasm32"))]
    fn follow_deck_choice(
        &mut self,
        deck: rspice_app_state::state::DeckId,
        then: &deck_files::discard::AfterDeckChoice,
    ) -> bool {
        use deck_files::discard::AfterDeckChoice;
        match then {
            AfterDeckChoice::CloseTab(tab) => {
                use rspice_app_workbench::workbench::chrome::document_bar::{
                    close_document, visible_documents,
                };
                let documents = visible_documents(self);
                close_document(self, tab, &documents)
            }
            AfterDeckChoice::Revert(include) => self.revert_deck_file(deck, include.as_deref()),
            // Its tabs close first, letting go of edits not saved, so the
            // project can let it go.
            AfterDeckChoice::RemoveDeck(id) => {
                let messages = self.workbench.messages();
                let code = &mut self.code;
                deck_files::close_deck_tab(
                    &mut self.model,
                    &mut code.netlist,
                    &mut code.netlist_open_documents,
                    *id,
                );
                let removed = deck_files::remove_deck(
                    &mut self.model,
                    &mut code.netlist,
                    &mut code.netlist_open_documents,
                    &mut self.runs,
                    *id,
                    messages,
                );
                let _ = self.workbench.report(removed.map(|name| {
                    messages.format(MessageId::NetlistDeckRemoved, &[("name", &name)])
                }));
                true
            }
        }
    }

    /// Put what is on disk in place of the edits in the file `include`
    /// names (the deck itself for `None`) of the open deck `deck`, read
    /// away from the frame, as a step Undo takes back; whether the read
    /// began.
    #[cfg(not(target_arch = "wasm32"))]
    fn revert_deck_file(
        &mut self,
        deck: rspice_app_state::state::DeckId,
        include: Option<&str>,
    ) -> bool {
        let messages = self.workbench.messages();
        match deck_files::discard::Reread::start(&self.code.netlist, deck, include, true, messages)
        {
            Ok(reread) => {
                if let Some(earlier) = self.code.deck_reread.replace(Box::new(reread)) {
                    earlier.cancel();
                }
                self.poll_deck_reread();
                true
            }
            Err(why) => {
                self.report_failure(messages.text(MessageId::NetlistFileNotReadAgainTitle), why);
                false
            }
        }
    }

    /// Let the unsaved work in `files` of the open deck `deck` go: the deck
    /// itself is read again from disk away from the frame.
    #[cfg(not(target_arch = "wasm32"))]
    fn drop_deck_edits(&mut self, deck: rspice_app_state::state::DeckId, files: &[Option<String>]) {
        let messages = self.workbench.messages();
        match deck_files::discard::drop_edits(
            &mut self.model,
            &mut self.code.netlist,
            deck,
            files,
            messages,
        ) {
            Ok(Some(reread)) => {
                if let Some(earlier) = self.code.deck_reread.replace(Box::new(reread)) {
                    earlier.cancel();
                }
                self.poll_deck_reread();
            }
            Ok(None) => {}
            Err(why) => {
                self.report_failure(messages.text(MessageId::NetlistFileNotReadAgainTitle), why);
            }
        }
    }

    /// Take in a file of the open deck read again from disk, once it is.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_deck_reread(&mut self) {
        let Some(landed) = self
            .code
            .deck_reread
            .as_ref()
            .and_then(|reread| reread.land(&mut self.model, &mut self.code.netlist))
        else {
            return;
        };
        self.code.deck_reread = None;
        if let Err(why) = landed {
            let messages = self.workbench.messages();
            self.report_failure(messages.text(MessageId::NetlistFileNotReadAgainTitle), why);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn log_saved_files(&mut self, paths: &[String]) {
        let messages = self.workbench.messages();
        for path in paths {
            self.model.record(
                LogSeverity::Info,
                LogSource::Netlist,
                messages.format(MessageId::NetlistSavedFile, &[("path", path)]),
            );
        }
    }
}

impl RSpiceApp {
    /// Leave ordinary save and close questions to the workbench.
    pub(crate) fn render_external_review(&mut self, ctx: &egui::Context) -> bool {
        if self.ask_to_keep_as_utf8(ctx) {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(plan) = &mut self.state.code.save_as_review {
            let messages = self.state.workbench.messages();
            let files = plan
                .replacements()
                .map(deck_files::path_text)
                .collect::<Vec<_>>()
                .join("\n");
            let allowed = !files.is_empty()
                && matches!(
                    MessageDialog::new()
                        .set_level(MessageLevel::Warning)
                        .set_title(messages.text(MessageId::NetlistSaveDeckAsTitle))
                        .set_description(format!(
                            "{}\n\n{files}",
                            messages.text(MessageId::NetlistSaveAsReplaceQuestion)
                        ))
                        .set_buttons(MessageButtons::YesNo)
                        .show(),
                    MessageDialogResult::Yes
                );
            plan.replace = allowed;
            self.state.finish_deck_review(allowed);
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.state.ask_about_changed_source(ctx) {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(form) = &mut self.state.code.save_as_form {
            match show_save_as(ctx, form, self.state.workbench.messages()) {
                DialogChoice::Primary => {
                    self.state.submit_deck_form();
                }
                DialogChoice::Ghost | DialogChoice::Cancelled => {
                    if let Some(task) = &self.state.code.save_as_task {
                        task.cancel();
                    }
                    self.state.code.save_as_form = None;
                }
                _ => {}
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.state.code.deck_drafts.offering() {
            let messages = self.state.workbench.messages();
            let files = self
                .state
                .code
                .deck_drafts
                .offered_paths()
                .map(|path| {
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                })
                .collect::<Vec<_>>()
                .join("\n");
            let restore = match MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title(messages.text(MessageId::NetlistDraftOfferTitle))
                .set_description(format!(
                    "{}\n\n{files}\n\n{}",
                    messages.text(MessageId::NetlistDraftOfferFiles),
                    messages.text(MessageId::NetlistDraftOfferChoices)
                ))
                .set_buttons(MessageButtons::YesNoCancel)
                .show()
            {
                MessageDialogResult::Yes => Some(true),
                MessageDialogResult::No => Some(false),
                _ => None,
            };
            let state = &mut self.state;
            if let Err(why) = state.code.deck_drafts.answer(
                restore,
                &mut state.model,
                &mut state.code.netlist,
                &mut state.code.netlist_open_documents,
                &mut state.runs,
                state.workbench.messages(),
            ) {
                let title = messages.text(MessageId::NetlistEditsNotRestoredTitle);
                state.report_failure(title, why);
            }
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(choice) = self
            .state
            .code
            .deck_choice
            .as_deref()
            .filter(|choice| choice.answer.is_none())
        {
            let messages = self.state.workbench.messages();
            let (title, sentence, names) = choice.words(&self.state.code.netlist, messages);
            if choice.reverts() {
                let answer = Dialog::new(title, messages.text(MessageId::CommonRevert))
                    .description(sentence.clone())
                    .size(DialogSize::Confirmation)
                    .ghost(messages.text(MessageId::CommonCancel))
                    .show(ctx, |ui| deck_question(ui, &sentence, &names));
                match answer {
                    DialogChoice::Primary => {
                        if let Some(choice) = self.state.code.deck_choice.take() {
                            self.state.follow_deck_choice(choice.deck, &choice.then);
                        }
                    }
                    DialogChoice::Ghost | DialogChoice::Cancelled => {
                        self.state.code.deck_choice = None;
                    }
                    DialogChoice::Secondary | DialogChoice::None => {}
                }
                return true;
            }
            // The question every save prompt in the application asks, in
            // its words.
            let answer = Dialog::new(title, messages.text(MessageId::CommonSave))
                .description(sentence.clone())
                .size(DialogSize::Confirmation)
                .secondary(messages.text(MessageId::CommonDontSave))
                .secondary_leading()
                .ghost(messages.text(MessageId::CommonCancel))
                .show(ctx, |ui| deck_question(ui, &sentence, &names));
            match answer {
                DialogChoice::Primary => self.state.answer_deck_choice(DeckAnswer::Save),
                DialogChoice::Secondary => self.state.answer_deck_choice(DeckAnswer::DontSave),
                DialogChoice::Ghost | DialogChoice::Cancelled => self.state.code.deck_choice = None,
                DialogChoice::None => {}
            }
            return true;
        }
        false
    }
}

/// The question's sentence, and the files it names, one per line, when it
/// names more than one.
pub(super) fn deck_question(ui: &mut egui::Ui, sentence: &str, names: &[String]) {
    use rspice_app_workbench::ui::theme::{self, FontWeight};
    use rspice_app_workbench::ui::tokens::{self, Tokens};
    use rspice_ui_kit::panels::elide_path_front;
    let t = Tokens::get(ui.ctx());
    ui.add(
        egui::Label::new(
            egui::RichText::new(sentence)
                .font(theme::sans(tokens::FS_2, FontWeight::Regular))
                .color(t.color.text),
        )
        .wrap(),
    );
    let font = theme::sans(tokens::FS_1, FontWeight::Regular);
    for name in names {
        // A path is cut at its front: its end names the file.
        let shown = elide_path_front(ui, name, &font, ui.available_width());
        let cut = shown != *name;
        let label = ui.label(
            egui::RichText::new(shown)
                .font(font.clone())
                .color(t.color.text_dim),
        );
        if cut {
            label.on_hover_text(name);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn show_save_as(
    ctx: &egui::Context,
    form: &mut deck_files::save_as::SaveAsForm,
    messages: rspice_app_workbench::workbench::localization::MessageCatalog,
) -> DialogChoice {
    use rspice_ui_kit::panels::property_row_input_with_hint_labelled;
    use rspice_ui_kit::widgets::{Button, DialogHintTone, DialogInitialFocus};
    let mut dialog = Dialog::new(
        messages.text(MessageId::NetlistSaveDeckAsTitle),
        messages.text(MessageId::CommonSave),
    )
    .description(messages.text(MessageId::NetlistSaveAsFormDescription))
    .size(DialogSize::CommandFormColumns)
    .ghost(messages.text(MessageId::CommonCancel))
    .initial_focus(DialogInitialFocus::BodyControl)
    .primary_enabled(!form.name.trim().is_empty() && !form.folder.trim().is_empty());
    if let Some(why) = &form.error {
        dialog = dialog.hint(why).hint_tone(DialogHintTone::Error);
    } else if !form.copy {
        dialog = dialog.hint(messages.text(MessageId::NetlistSaveAsOriginalsHint));
    }
    let browse_label = messages.text(MessageId::NetlistSaveAsBrowse);
    let folder_label = messages.text(MessageId::NetlistSaveAsFolder);
    let folder_hint = messages.text(MessageId::NetlistSaveAsFolderHint);
    let name_label = messages.text(MessageId::NetlistSaveAsFileName);
    let copy_label = messages.text(MessageId::NetlistSaveAsCopyIncludes);
    dialog.show_with_initial_body_focus(ctx, |ui| {
        let label_width = 62.0;
        let gap = 6.0;
        ui.spacing_mut().item_spacing.y = gap;
        let browse = Button::new(&browse_label).compact();
        let width = browse.measured_width(ui);
        let folder = ui
            .scope(|ui| {
                ui.set_width((ui.available_width() - width - gap).max(100.0));
                property_row_input_with_hint_labelled(
                    ui,
                    &folder_label,
                    &mut form.folder,
                    &folder_hint,
                    false,
                    label_width,
                )
            })
            .inner;
        if folder.changed() {
            form.error = None;
        }
        // The field includes panel insets and an inter-row gap. Use the
        // actual editor bounds for its companion controls at every density.
        let bounds = egui::Rect::from_min_size(
            folder.rect.right_top() + egui::vec2(gap, 0.0),
            egui::vec2(width, folder.rect.height()),
        );
        folder.on_hover_text(&form.folder);
        let mut slot = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bounds)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        if browse.min_height(bounds.height()).show(&mut slot).clicked() {
            let mut picker = rspice_app_services::io::native_window::FileDialog::new()
                .set_title(messages.text(MessageId::NetlistSaveAsFolderPickerTitle));
            if Path::new(&form.folder).is_dir() {
                picker = picker.set_directory(&form.folder);
            }
            if let Some(folder) = picker.pick_folder() {
                form.folder = folder.display().to_string();
                form.error = None;
            }
        }
        let name = property_row_input_with_hint_labelled(
            ui,
            &name_label,
            &mut form.name,
            "circuit.cir",
            false,
            label_width,
        );
        if name.changed() {
            form.error = None;
        }
        // Replacing the proposed name should keep the deck extension.
        if !name.has_focus() {
            let stem = Path::new(&form.name)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            let mut editor = egui::TextEdit::load_state(ctx, name.id).unwrap_or_default();
            editor
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(stem.chars().count()),
                )));
            egui::TextEdit::store_state(ctx, name.id, editor);
        }
        ui.horizontal(|ui| {
            ui.add_space((name.rect.left() - ui.next_widget_position().x).max(0.0));
            let copy = ui.checkbox(&mut form.copy, copy_label.as_str());
            if copy.changed() {
                form.error = None;
            }
            copy.on_hover_text(messages.text(MessageId::NetlistSaveAsCopyIncludesHelp));
        });
        Some(name.id)
    })
}
