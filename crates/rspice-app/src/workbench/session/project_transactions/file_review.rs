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
        use deck_files::save_as::{Links, Review};
        let Some(form) = self.code.save_as_form.as_ref() else {
            return false;
        };
        let result = form.target().and_then(|path| {
            let deck = self
                .code
                .netlist
                .open_deck
                .as_ref()
                .filter(|deck| deck.root.path == form.source)
                .ok_or("The open deck changed. Close this dialog and try again.")?;
            let mut review = Review::plan(&self.model, deck, &path)?
                .ok_or("The included files changed. Reopen Save As.")?;
            review.choice = Some(if form.copy {
                Links::Copy
            } else {
                Links::Original
            });
            Ok(review)
        });
        match result {
            Ok(review) => {
                let replace = review.will_replace();
                self.code.save_as_review = Some(Box::new(review));
                !replace && self.finish_deck_review(true)
            }
            Err(why) => {
                if let Some(form) = self.code.save_as_form.as_mut() {
                    form.error = Some(why);
                }
                false
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_deck_review(&mut self, accepted: bool) -> bool {
        let Some(review) = self.code.save_as_review.take() else {
            return false;
        };
        if !accepted {
            return false;
        }
        match review.publish(
            &mut self.model,
            &mut self.code.netlist,
            &mut self.code.netlist_open_documents,
            &mut self.runs,
            self.workbench.messages(),
        ) {
            Ok(name) => {
                self.code.save_as_form = None;
                self.code.source_editing.include_resolutions.clear();
                self.prompt(format!("Saved {name}. Run now reads the reviewed paths."));
                true
            }
            Err(why) => {
                if let Some(form) = self.code.save_as_form.as_mut() {
                    form.error = Some(why);
                } else {
                    self.report_failure("Deck not saved", why);
                }
                false
            }
        }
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

    /// Keep completed writes even when a later one fails. Remaining tabs,
    /// their histories and the project stay open for the next attempt.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn save_external_files(&mut self) -> Result<Vec<String>, String> {
        let messages = self.workbench.messages();
        let Some(deck) = self
            .code
            .netlist
            .open_deck
            .as_mut()
            .filter(|d| !d.is_stored())
        else {
            return Ok(Vec::new());
        };
        let mut seen = std::collections::HashMap::new();
        for file in std::iter::once(&deck.root).chain(&deck.includes) {
            let key = deck_files::file_identity(&file.path);
            if let Some(other) = seen.insert(key, &file.text)
                && other != &file.text
            {
                return Err(format!(
                    "Two editors disagree about {}. Compare the files before saving.",
                    file.path.display()
                ));
            }
        }
        drop(seen);
        let mut saved = Vec::new();
        let mut written = std::collections::HashMap::new();
        for file in deck
            .includes
            .iter_mut()
            .chain(std::iter::once(&mut deck.root))
            .filter(|file| file.dirty)
        {
            let key = deck_files::file_identity(&file.path);
            if let Some(stamp) = written.get(&key).cloned() {
                file.disk = stamp;
                file.dirty = false;
                continue;
            }
            if let Err(error) = deck_files::save_file(file, messages) {
                let done = if saved.is_empty() {
                    String::new()
                } else {
                    format!("Saved {}. ", saved.join(", "))
                };
                return Err(format!("{done}Stopped at {}. {error}", file.path.display()));
            }
            saved.push(file.path.display().to_string());
            written.insert(key, file.disk.clone());
        }
        for path in &saved {
            self.model.record(
                LogSeverity::Info,
                LogSource::Netlist,
                format!("Saved {path}"),
            );
        }
        Ok(saved)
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
