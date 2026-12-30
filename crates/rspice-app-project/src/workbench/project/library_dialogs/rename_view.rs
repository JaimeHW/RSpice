//! Rename View.
//!
//! A view name is half of a Library/Cell/View identity, so the rename is a
//! project transaction rather than a label edit: the form is bound to the
//! library-catalog revision it opened against, and the semantics live in
//! `Model::rename_view`.

use egui::Context;

use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app::dialogs::library::{LIBRARY_CATALOG_STALE_MESSAGE, validate_lcv_name};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::model::WorkspacePruned;
use crate::workbench::framework::feature::Cx;
use crate::workbench::project::ProjectFeature;
use crate::workbench::project::commands::ProjectRequest;
use crate::workbench::slots::ProjectState;

impl ProjectState {
    /// Open Rename View pre-filled with the current name.
    pub fn open_rename_view_dialog(
        &mut self,
        model: &Model,
        library: &str,
        cell: &str,
        view: &str,
    ) -> Result<(), String> {
        let target = model
            .library_manager
            .get_library(library)
            .ok_or_else(|| format!("Library '{library}' no longer exists."))?;
        if target.read_only {
            return Err(format!(
                "Library '{library}' is read-only; its views cannot be renamed."
            ));
        }
        if target
            .get_cell(cell)
            .and_then(|cell| cell.get_view(view))
            .is_none()
        {
            return Err(format!("View '{library}/{cell}/{view}' no longer exists."));
        }

        self.rename_view_library = library.to_owned();
        self.rename_view_cell = cell.to_owned();
        self.rename_view_current = view.to_owned();
        self.rename_view_name = view.to_owned();
        self.rename_view_error = None;
        self.rename_view_library_revision = model.library_manager.revision();
        self.rename_view_kept_by = model.configurations_keeping_view_name(library, cell, view);
        self.rename_view_dialog = true;
        Ok(())
    }
}

/// Rename the view the dialog names: how many instance references now name
/// it, and what the rename left outside the model, or `None` when the name
/// did not change.
pub fn commit_rename_view_dialog(
    cx: &mut Cx<'_, ProjectFeature>,
) -> Result<Option<(usize, WorkspacePruned)>, String> {
    if cx.model.library_manager.revision() != cx.state.rename_view_library_revision {
        return Err(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
    }
    let name = cx.state.rename_view_name.trim().to_owned();
    let library = cx.state.rename_view_library.clone();
    let cell = cx.state.rename_view_cell.clone();
    let current = cx.state.rename_view_current.clone();
    if name == current {
        return Ok(None);
    }
    if let Some(error) = validate_lcv_name(&name, "View name") {
        return Err(error);
    }
    cx.model
        .rename_view(&library, &cell, &current, &name)
        .map(Some)
}

impl ProjectFeature {
    /// Draw Rename View. What a rename leaves outside the model goes to the
    /// shell with the rename's own line in the log.
    pub(in crate::workbench) fn process_rename_view_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        if !cx.state.rename_view_dialog {
            return;
        }

        let mut should_close = false;
        let mut should_rename = false;

        let catalog_current =
            cx.model.library_manager.revision() == cx.state.rename_view_library_revision;
        if !catalog_current {
            cx.state.rename_view_error = Some(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
        }
        let dialogs = &mut *cx.state;
        let source = format!(
            "{}/{}/{}",
            dialogs.rename_view_library, dialogs.rename_view_cell, dialogs.rename_view_current
        );
        let error = dialogs.rename_view_error.clone();
        let follows = what_follows(&dialogs.rename_view_current, &dialogs.rename_view_kept_by);
        let name_id = egui::Id::new("library.rename-view.name");
        // The form Rename cell and Rename library are.
        let choice = CommandForm::new("Rename view", "Rename")
            .describe(
                "Rename this view. Its open tabs, its source, every placement bound to it and every configuration that runs it for this cell follow the new name.",
            )
            .primary_enabled(catalog_current && !dialogs.rename_view_name.trim().is_empty())
            .status(error.as_deref().map_or(Ok(Some(&follows)), Err))
            .show(ctx, |rows| {
                rows.value("View", &source);
                rows.text_sans("New name", name_id, &mut dialogs.rename_view_name, "");
                Some(name_id)
            });

        match choice {
            DialogChoice::Primary => should_rename = true,
            DialogChoice::Ghost | DialogChoice::Cancelled => should_close = true,
            DialogChoice::Secondary | DialogChoice::None => {}
        }

        if should_rename {
            let current = cx.state.rename_view_current.clone();
            let name = cx.state.rename_view_name.trim().to_owned();
            match commit_rename_view_dialog(cx) {
                Ok(Some((remapped, pruned))) => {
                    cx.wb.outbox.push(ProjectRequest::CatalogChanged {
                        pruned,
                        mutation: None,
                        notice: format!(
                            "Renamed view '{current}' to '{name}'; {remapped} instance \
                             references now name it."
                        ),
                    });
                    cx.state.rename_view_error = None;
                    should_close = true;
                }
                Ok(None) => should_close = true,
                Err(error) => cx.state.rename_view_error = Some(error),
            }
        }

        if should_close {
            let dialogs = &mut *cx.state;
            dialogs.rename_view_dialog = false;
            dialogs.rename_view_name.clear();
            dialogs.rename_view_error = None;
        }
    }
}

/// What the form says of a rename of `view`: what follows the new name, and
/// the `configurations` that look for the old one in every cell, so go on
/// naming it.
fn what_follows(view: &str, configurations: &[String]) -> String {
    let follows = "The open tabs and the placements of this view follow the new name.";
    match configurations {
        [] => follows.to_owned(),
        [one] => format!(
            "{follows} The configuration {one} goes on using {view}, because it looks for that name in other cells too."
        ),
        several => format!(
            "{follows} The configurations {} go on using {view}, because they look for that name in other cells too.",
            several.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests;
