//! File-backed work is owned by editors. A project snapshot only carries
//! references to these files and can never stand in for writing them.

use super::*;
use rspice_app_code::workbench::documents::deck_files;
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
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.code.save_as_form.is_some()
                || self.code.save_as_review.is_some()
                || self.code.deck_drafts.offering()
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
                self.report_failure("Deck not saved", error);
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
                let reviewed = self.code.save_as_form.take().is_some();
                self.code.source_editing.include_resolutions.clear();
                if reviewed {
                    self.prompt(format!("Saved {name}. Run now reads the reviewed paths."));
                } else {
                    self.prompt(
                        self.workbench
                            .messages()
                            .format(MessageId::NetlistSavedDeckAs, &[("name", &name)]),
                    );
                }
                return true;
            }
            Err(why) => {
                if let Some(form) = self.code.save_as_form.as_mut() {
                    form.error = Some(why);
                } else {
                    self.report_failure("Deck not saved", why);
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
        self.standalone_dirty() || deck_files::unsaved_before_run(&self.code.netlist) != 0
    }

    pub(crate) fn file_changes(&self) -> bool {
        self.external_work() || has_unsaved_changes_fresh(self)
    }

    /// Dispatch through the ordinary confirmation continuation. The
    /// project-only review cannot see a reference's open editor.
    pub(super) fn review_close(&mut self, destination: ProjectCloseDestination) {
        if self.external_work() {
            self.workbench
                .confirmation_dialog
                .show(ConfirmationAction::CloseProject(destination));
        } else {
            self.workbench
                .project_review_dialog
                .show_close_project(destination);
        }
    }

    /// Keep the project alive until pending file saves have landed. Editors
    /// remain interactive and any edits made in the meantime stay dirty.
    pub(crate) fn wait_for_deck_save(&mut self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if self.code.file_save.is_some()
            || self.code.save_as_task.is_some()
            || self.shell.project_save.is_some()
        {
            self.prompt("Wait for the file save to finish.");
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
            &mut self.runs,
            self.workbench.messages(),
        ) {
            self.workbench.activate(Workspace::Netlist);
        }
        self.report_failure("Files not saved", why);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn poll_external_save(&mut self) -> Option<SaveContinuationEvent> {
        if self.shell.project_save.is_some() {
            return self.poll_project_save();
        }
        let transaction = self.code.file_save.as_ref()?.transaction;
        let saved = match self.code.poll_file_save()? {
            Ok(paths) => paths,
            Err(why) => {
                let Some(transaction) = transaction else {
                    self.report_failure("File not saved", why);
                    return None;
                };
                self.files_failed(&why);
                return Some(SaveContinuationEvent::Failed(transaction, why));
            }
        };
        let transaction = transaction?;
        if self
            .code
            .netlist
            .open_deck
            .as_ref()
            .is_some_and(|deck| deck.unsaved().is_some())
        {
            self.log_saved_files(&saved);
            return Some(SaveContinuationEvent::SavedWithNewerChanges(transaction));
        }
        Some(
            match self.save_after_files(SaveScope::AllDocuments, saved) {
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
            },
        )
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn log_saved_files(&mut self, paths: &[String]) {
        for path in paths {
            self.model.record(
                LogSeverity::Info,
                LogSource::Netlist,
                format!("Saved {path}"),
            );
        }
    }
}

impl RSpiceApp {
    /// Leave ordinary save and close questions to the workbench.
    pub(crate) fn render_external_review(&mut self, _ctx: &egui::Context) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(plan) = &mut self.state.code.save_as_review {
            let files = plan
                .replacements()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let allowed = !files.is_empty()
                && matches!(
                    MessageDialog::new()
                        .set_level(MessageLevel::Warning)
                        .set_title("Save deck as")
                        .set_description(format!("Replace the following files?\n\n{files}"))
                        .set_buttons(MessageButtons::YesNo)
                        .show(),
                    MessageDialogResult::Yes
                );
            plan.replace = allowed;
            self.state.finish_deck_review(allowed);
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(form) = &mut self.state.code.save_as_form {
            match show_save_as(_ctx, form) {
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
            let files = self
                .state
                .code
                .deck_drafts
                .offered_paths()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let restore = match MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Recover unsaved deck edits?")
                .set_description(format!("Restore these edits in the editor?\nChoose No to discard the draft or Cancel to keep it for later.\n\n{files}"))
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
                state.workbench.messages(),
            ) {
                state.report_failure("Draft not restored", why);
            }
            return true;
        }
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn show_save_as(ctx: &egui::Context, form: &mut deck_files::save_as::SaveAsForm) -> DialogChoice {
    use rspice_ui_kit::panels::property_row_input_with_hint_labelled;
    use rspice_ui_kit::widgets::{Button, DialogHintTone, DialogInitialFocus};
    let mut dialog = Dialog::new("Save deck as", "Save")
        .description("Choose the destination and whether to copy included files.")
        .size(DialogSize::CommandFormColumns)
        .ghost("Cancel")
        .initial_focus(DialogInitialFocus::BodyControl)
        .primary_enabled(!form.name.trim().is_empty() && !form.folder.trim().is_empty());
    if let Some(why) = &form.error {
        dialog = dialog.hint(why).hint_tone(DialogHintTone::Error);
    } else if !form.copy {
        dialog = dialog.hint("Run saves edits to the original files.");
    }
    dialog.show_with_initial_body_focus(ctx, |ui| {
        let label_width = 62.0;
        let gap = 6.0;
        ui.spacing_mut().item_spacing.y = gap;
        let browse = Button::new("Browse…").compact();
        let width = browse.measured_width(ui);
        let folder = ui.scope(|ui| {
            ui.set_width((ui.available_width() - width - gap).max(100.0));
            property_row_input_with_hint_labelled(
                ui, "Folder", &mut form.folder, "Choose a folder", false, label_width,
            )
        }).inner;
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
                .set_title("Save deck in");
            if Path::new(&form.folder).is_dir() {
                picker = picker.set_directory(&form.folder);
            }
            if let Some(folder) = picker.pick_folder() {
                form.folder = folder.display().to_string();
                form.error = None;
            }
        }
        let name = property_row_input_with_hint_labelled(
            ui, "File name", &mut form.name, "circuit.cir", false, label_width,
        );
        if name.changed() {
            form.error = None;
        }
        // Replacing the proposed name should keep the deck extension.
        if !name.has_focus() {
            let stem = Path::new(&form.name).file_stem().and_then(|stem| stem.to_str()).unwrap_or_default();
            let mut editor = egui::TextEdit::load_state(ctx, name.id).unwrap_or_default();
            editor.cursor.set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(stem.chars().count()),
            )));
            egui::TextEdit::store_state(ctx, name.id, editor);
        }
        ui.horizontal(|ui| {
            ui.add_space((name.rect.left() - ui.next_widget_position().x).max(0.0));
            let copy = ui.checkbox(&mut form.copy, "Copy included files");
            if copy.changed() {
                form.error = None;
            }
            copy.on_hover_text("Save copies with your edits beside the new deck. Clear to keep links to the original files.");
        });
        Some(name.id)
    })
}
