//! New Library, Rename Library, and Delete Library.
//!
//! Each form is bound to the library-catalog revision it opened against, so a
//! catalog that moved underneath the modal invalidates the transaction rather
//! than applying it to a different library. The semantics live in
//! `Model::create_library` / `rename_library` / `delete_library`; deletion
//! additionally states, before it is confirmed, every reason the transaction
//! would refuse it.

use egui::Context;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{CommandForm, Dialog, DialogChoice, DialogSize, input_row};
use crate::workbench::app::dialogs::library::{LIBRARY_CATALOG_STALE_MESSAGE, validate_lcv_name};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::model::{LibraryRemoval, WorkspacePruned};
use crate::workbench::framework::feature::Cx;
use crate::workbench::project::ProjectFeature;
use crate::workbench::project::commands::{ProjectRequest, ReservedLibraryRevision};
use crate::workbench::slots::ProjectState;

impl ProjectState {
    /// Open New Library with an empty name.
    pub fn open_new_library_dialog(&mut self, model: &Model) {
        self.new_library_name.clear();
        self.new_library_error = None;
        self.new_library_library_revision = model.library_manager.revision();
        self.new_library_dialog = true;
    }

    /// Open Rename Library pre-filled with the current name.
    pub fn open_rename_library_dialog(
        &mut self,
        model: &Model,
        library: &str,
    ) -> Result<(), String> {
        let target = model
            .library_manager
            .get_library(library)
            .ok_or_else(|| format!("Library '{library}' no longer exists."))?;
        if target.read_only {
            return Err(format!(
                "Library '{library}' is read-only; it cannot be renamed."
            ));
        }

        self.rename_library_current = library.to_owned();
        self.rename_library_name = library.to_owned();
        self.rename_library_error = None;
        self.rename_library_library_revision = model.library_manager.revision();
        self.rename_library_dialog = true;
        Ok(())
    }

    /// Open the Delete Library review for one existing library.
    pub fn open_delete_library_review(
        &mut self,
        model: &Model,
        library: &str,
    ) -> Result<(), String> {
        if model.library_manager.get_library(library).is_none() {
            return Err(format!("Library '{library}' no longer exists."));
        }

        self.delete_library_target = library.to_owned();
        self.delete_library_error = None;
        self.delete_library_library_revision = model.library_manager.revision();
        self.delete_library_bound = model.configurations_binding(library, None, None);
        self.delete_library_dialog = true;
        Ok(())
    }
}

/// Create the library the dialog names, and its name.
fn commit_new_library_dialog(cx: &mut Cx<'_, ProjectFeature>) -> Result<String, String> {
    if cx.model.library_manager.revision() != cx.state.new_library_library_revision {
        return Err(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
    }
    let name = cx.state.new_library_name.trim().to_owned();
    if let Some(error) = validate_lcv_name(&name, "Library name") {
        return Err(error);
    }
    cx.model.create_library(&name).map(|()| name)
}

/// Rename the library the dialog names: how many instance references now
/// name it, and what the rename left outside the model, or `None` when the
/// name did not change.
pub fn commit_rename_library_dialog(
    cx: &mut Cx<'_, ProjectFeature>,
) -> Result<Option<(usize, WorkspacePruned)>, String> {
    if cx.model.library_manager.revision() != cx.state.rename_library_library_revision {
        return Err(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
    }
    let name = cx.state.rename_library_name.trim().to_owned();
    let current = cx.state.rename_library_current.clone();
    if name == current {
        return Ok(None);
    }
    if let Some(error) = validate_lcv_name(&name, "Library name") {
        return Err(error);
    }
    cx.model.rename_library(&current, &name).map(Some)
}

/// Take the library the review names out of the catalog, its revision not
/// yet published, after a "Before library deletion" checkpoint of the
/// project as it is.
pub fn commit_delete_library_review(
    cx: &mut Cx<'_, ProjectFeature>,
) -> Result<LibraryRemoval, String> {
    if cx.model.library_manager.revision() != cx.state.delete_library_library_revision {
        return Err(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
    }
    let library = cx.state.delete_library_target.clone();
    // A refused deletion changes nothing, so it is refused before a
    // checkpoint is written for it.
    if let Some(blocker) = cx.model.library_deletion_blocker(&library) {
        return Err(blocker);
    }
    checkpoint_before_library_deletion(cx).map_err(|error| {
        format!(
            "The library was not deleted: no checkpoint of the project could be kept first. {error}"
        )
    })?;
    cx.model.delete_library(&library)
}

/// Keep the project as it is before a library is deleted. In the browser the
/// project is read here and written after; a write that fails is said then.
fn checkpoint_before_library_deletion(cx: &mut Cx<'_, ProjectFeature>) -> Result<(), String> {
    use crate::workbench::lifecycle::project_checkpoint::{self, ProjectCheckpointReason};
    #[cfg(not(target_arch = "wasm32"))]
    project_checkpoint::create(
        &mut crate::workbench::project::lifecycle_parts(cx.model, cx.platform, cx.wb, &cx.peers),
        ProjectCheckpointReason::LibraryDeletion,
    )?;
    #[cfg(target_arch = "wasm32")]
    project_checkpoint::start_create(
        &crate::workbench::project::lifecycle_view(cx.model, cx.platform, cx.wb, &cx.peers),
        ProjectCheckpointReason::LibraryDeletion,
        crate::workbench::app::dialogs::project::checkpoint_written_later(
            cx.model.workspace.content.project.id().to_string(),
        ),
    )?;
    Ok(())
}

/// Everything the reader loses with the library, counted before the review is
/// confirmed.
pub struct LibraryDeletionImpact {
    cells: usize,
    pub views: usize,
    pub open_views: usize,
    pub dirty_open_views: usize,
    pub instance_references: usize,
    /// The library's source views by language, as the review names them:
    /// "12 Verilog-A, 1 Verilog-AMS", or "none".
    source_views: String,
    configuration_roots: usize,
}

fn library_deletion_impact(model: &Model, library: &str) -> LibraryDeletionImpact {
    let owned = model.library_manager.get_library(library);
    let open_views = model.workspace.content.open_views.iter();
    let open_views = open_views.filter(|open| open.reference.library == library);
    LibraryDeletionImpact {
        cells: owned.map_or(0, crate::state::Library::cell_count),
        views: owned.map_or(0, crate::state::Library::total_view_count),
        open_views: open_views.clone().count(),
        dirty_open_views: open_views.filter(|open| open.dirty).count(),
        instance_references: model.external_instance_references_to_library(library),
        source_views: source_views(owned),
        configuration_roots: model
            .workspace
            .content
            .configuration_sets
            .configurations()
            .iter()
            .filter(|configuration| configuration.root().library == library)
            .count(),
    }
}

/// The source views of `library` by language, in the order the languages
/// are listed: "12 Verilog-A, 1 Verilog-AMS", or "none".
fn source_views(library: Option<&crate::state::Library>) -> String {
    let views = library
        .into_iter()
        .flat_map(|library| library.cells.values())
        .flat_map(|cell| cell.views.values())
        .map(|view| view.view_type)
        .filter(crate::state::ViewType::is_hdl_source)
        .collect::<Vec<_>>();
    let counted = crate::state::ViewType::ALL
        .into_iter()
        .filter(crate::state::ViewType::is_hdl_source)
        .filter_map(|language| {
            let count = views.iter().filter(|view| **view == language).count();
            (count > 0).then(|| format!("{count} {}", language.caption()))
        })
        .collect::<Vec<_>>();
    if counted.is_empty() {
        "none".to_owned()
    } else {
        counted.join(", ")
    }
}

fn error_label(ui: &mut egui::Ui, error: &str) {
    let t = Tokens::get(ui.ctx());
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(error)
            .font(theme::sans(tokens::FS_0, FontWeight::Regular))
            .color(t.color.err),
    );
}

impl ProjectFeature {
    pub(in crate::workbench) fn process_new_library_dialog(cx: &mut Cx<'_, Self>, ctx: &Context) {
        if !cx.state.new_library_dialog {
            return;
        }

        let mut should_close = false;
        let mut should_create = false;

        let catalog_current =
            cx.model.library_manager.revision() == cx.state.new_library_library_revision;
        if !catalog_current {
            cx.state.new_library_error = Some(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
        }
        let dialogs = &mut *cx.state;
        let choice = Dialog::new("New library", "Create")
            .description(
                "Create an empty writable library in this project. Cells and views are added to it afterwards.",
            )
            .size(DialogSize::Transaction)
            .ghost("Cancel")
            .hint("Creates an empty writable library")
            .primary_enabled(catalog_current && !dialogs.new_library_name.trim().is_empty())
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                input_row(ui, "Name", &mut dialogs.new_library_name);
                if let Some(error) = dialogs.new_library_error.clone() {
                    error_label(ui, &error);
                }
            });

        match choice {
            DialogChoice::Primary => should_create = true,
            DialogChoice::Ghost | DialogChoice::Cancelled => should_close = true,
            DialogChoice::Secondary | DialogChoice::None => {}
        }

        if should_create {
            match commit_new_library_dialog(cx) {
                Ok(name) => {
                    cx.model.record(
                        LogSeverity::Info,
                        LogSource::Studio,
                        format!("Created library '{name}'."),
                    );
                    cx.state.new_library_error = None;
                    should_close = true;
                }
                Err(error) => cx.state.new_library_error = Some(error),
            }
        }

        if should_close {
            let dialogs = &mut *cx.state;
            dialogs.new_library_dialog = false;
            dialogs.new_library_name.clear();
            dialogs.new_library_error = None;
        }
    }

    /// Draw Rename Library. What a rename leaves outside the model goes to
    /// the shell with the rename's own line in the log.
    pub(in crate::workbench) fn process_rename_library_dialog(
        cx: &mut Cx<'_, Self>,
        ctx: &Context,
    ) {
        if !cx.state.rename_library_dialog {
            return;
        }

        let mut should_close = false;
        let mut should_rename = false;

        let catalog_current =
            cx.model.library_manager.revision() == cx.state.rename_library_library_revision;
        if !catalog_current {
            cx.state.rename_library_error = Some(LIBRARY_CATALOG_STALE_MESSAGE.to_owned());
        }
        let dialogs = &mut *cx.state;
        let current = dialogs.rename_library_current.clone();
        let error = dialogs.rename_library_error.clone();
        let name_id = egui::Id::new("library.rename-library.name");
        let choice = CommandForm::new("Rename library", "Rename")
            .describe(
                "Open tabs, every placed instance, the library's source files and the project's top cell follow the new name.",
            )
            .primary_enabled(catalog_current && !dialogs.rename_library_name.trim().is_empty())
            .status(error.as_deref().map_or(Ok(None), Err))
            .show(ctx, |rows| {
                rows.value("Library", &current);
                rows.text_sans("New name", name_id, &mut dialogs.rename_library_name, "");
                Some(name_id)
            });

        match choice {
            DialogChoice::Primary => should_rename = true,
            DialogChoice::Ghost | DialogChoice::Cancelled => should_close = true,
            DialogChoice::Secondary | DialogChoice::None => {}
        }

        if should_rename {
            let current = cx.state.rename_library_current.clone();
            let name = cx.state.rename_library_name.trim().to_owned();
            match commit_rename_library_dialog(cx) {
                Ok(Some((remapped, pruned))) => {
                    cx.wb.outbox.push(ProjectRequest::CatalogChanged {
                        pruned,
                        mutation: None,
                        notice: format!(
                            "Renamed library '{current}' to '{name}'; {remapped} instance \
                             references now name it."
                        ),
                    });
                    cx.state.rename_library_error = None;
                    should_close = true;
                }
                Ok(None) => should_close = true,
                Err(error) => cx.state.rename_library_error = Some(error),
            }
        }

        if should_close {
            let dialogs = &mut *cx.state;
            dialogs.rename_library_dialog = false;
            dialogs.rename_library_name.clear();
            dialogs.rename_library_error = None;
        }
    }

    /// Draw the Delete Library review. What a deletion leaves outside the
    /// model, the revision it reserved and its own line in the log go to the
    /// shell, which carries them out in that order.
    pub(in crate::workbench) fn process_delete_library_dialog(
        cx: &mut Cx<'_, Self>,
        ctx: &Context,
    ) {
        if !cx.state.delete_library_dialog {
            return;
        }

        let library = cx.state.delete_library_target.clone();
        let impact = library_deletion_impact(cx.model, &library);
        let catalog_current =
            cx.model.library_manager.revision() == cx.state.delete_library_library_revision;
        let blocker = cx.model.library_deletion_blocker(&library);
        let displayed_error = if catalog_current {
            blocker
                .clone()
                .or_else(|| cx.state.delete_library_error.clone())
        } else {
            Some(
                "The library catalog changed after this review opened. Cancel and review the deletion again."
                    .to_owned(),
            )
        };
        let cells = impact.cells.to_string();
        let views = impact.views.to_string();
        let open_views = super::open_views_shown(impact.open_views, impact.dirty_open_views);
        let bound = super::configurations_shown(&cx.state.delete_library_bound);
        let references = impact.instance_references.to_string();
        let roots = impact.configuration_roots.to_string();

        let labels = [
            "Library",
            "Cells removed",
            "Views removed",
            "Open views",
            "Placements outside this library",
            "Source views",
            "Configurations starting here",
            super::CONFIGURATIONS_BINDING,
        ];
        let refusal = super::refused("library");
        let choice = CommandForm::new("Delete library", "Delete")
            .describe(
                "Remove this library with every cell and view in it, the sources its views own, and close their tabs.",
            )
            .fit_labels(ctx, &labels)
            .primary_enabled(catalog_current && blocker.is_none())
            .status(if displayed_error.is_some() {
                Err(&refusal)
            } else {
                Ok(Some(super::UNDOABLE))
            })
            .show(ctx, |rows| {
                rows.value("Library", &library);
                rows.value("Cells removed", &cells);
                rows.value("Views removed", &views);
                rows.value("Open views", &open_views);
                rows.value("Placements outside this library", &references);
                rows.value("Source views", &impact.source_views);
                rows.value("Configurations starting here", &roots);
                rows.value(super::CONFIGURATIONS_BINDING, &bound);
                if let Some(error) = displayed_error.as_deref() {
                    rows.derived(error);
                }
                None
            });

        let mut should_close = false;
        match choice {
            DialogChoice::Primary => match commit_delete_library_review(cx) {
                Ok(LibraryRemoval {
                    cells,
                    pruned,
                    mutation,
                }) => {
                    cx.wb.outbox.push(ProjectRequest::CatalogChanged {
                        pruned,
                        mutation: Some(ReservedLibraryRevision::new(mutation)),
                        notice: format!(
                            "Deleted library '{library}' and its {cells} cell{}.",
                            if cells == 1 { "" } else { "s" }
                        ),
                    });
                    cx.state.delete_library_error = None;
                    should_close = true;
                }
                Err(error) => cx.state.delete_library_error = Some(error),
            },
            DialogChoice::Ghost | DialogChoice::Cancelled => should_close = true,
            DialogChoice::Secondary | DialogChoice::None => {}
        }

        if should_close {
            let dialogs = &mut *cx.state;
            dialogs.delete_library_dialog = false;
            dialogs.delete_library_target.clear();
            dialogs.delete_library_error = None;
        }
    }
}

#[cfg(test)]
mod tests;
