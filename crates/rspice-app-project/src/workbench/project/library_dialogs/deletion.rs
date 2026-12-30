//! Confirming a pending cell or view deletion.
//!
//! Deletion is staged rather than immediate so the dialog can report what
//! else references the object before it is removed. A master that is placed
//! somewhere is never deleted on the strength of the reader having asked for
//! it: they answer what becomes of the placements first, and that answer
//! travels with the staged deletion.

use std::collections::BTreeSet;

use egui::Context;

use super::UNDOABLE;
use crate::state::{CellViewRef, ProjectSourceId, ProjectSourceOwner};
use crate::ui::widgets::{CommandForm, DialogChoice};
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::Cx;
use crate::workbench::project::ProjectFeature;
use crate::workbench::project::commands::{ProjectRequest, ReservedLibraryRevision};
use crate::workbench::project::workspace_state::{
    DeletionInstanceResolution, LibraryDeletionTarget,
};
use crate::workbench::slots::ProjectState;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibraryDeletionImpact {
    pub views: usize,
    pub open_views: usize,
    pub dirty_open_views: usize,
    pub instance_references: usize,
    source_bundles: usize,
    configuration_roots: usize,
    project_root: bool,
}

impl LibraryDeletionImpact {
    /// Count `other`'s impact in with this one's, for a review of several.
    fn add(&mut self, other: Self) {
        self.views += other.views;
        self.open_views += other.open_views;
        self.dirty_open_views += other.dirty_open_views;
        self.instance_references += other.instance_references;
        self.source_bundles += other.source_bundles;
        self.configuration_roots += other.configuration_roots;
        self.project_root |= other.project_root;
    }
}

/// What a review of several deletes, by name under the library and cell they
/// share: "work: amp, bias, mirror".
fn deletion_list(targets: &[LibraryDeletionTarget]) -> String {
    let Some(first) = targets.first() else {
        return String::new();
    };
    let names = targets
        .iter()
        .map(|target| target.view().unwrap_or(target.cell()))
        .collect::<Vec<_>>()
        .join(", ");
    match first.view() {
        Some(_) => format!("{}/{}: {names}", first.library(), first.cell()),
        None => format!("{}: {names}", first.library()),
    }
}

impl ProjectState {
    /// Open the deletion review on the exact cell `library`/`cell`, against
    /// the library revision `model` holds now.
    pub fn open_library_cell_deletion_review(
        &mut self,
        model: &Model,
        library: &str,
        cell: &str,
    ) -> Result<(), String> {
        self.open_library_deletion_review(
            model,
            LibraryDeletionTarget::Cell {
                library: library.to_owned(),
                cell: cell.to_owned(),
            },
        )
    }

    /// Open the deletion review on the exact view `library`/`cell`/`view`,
    /// against the library revision `model` holds now.
    pub fn open_library_view_deletion_review(
        &mut self,
        model: &Model,
        library: &str,
        cell: &str,
        view: &str,
    ) -> Result<(), String> {
        self.open_library_deletion_review(
            model,
            LibraryDeletionTarget::View {
                library: library.to_owned(),
                cell: cell.to_owned(),
                view: view.to_owned(),
            },
        )
    }

    fn open_library_deletion_review(
        &mut self,
        model: &Model,
        target: LibraryDeletionTarget,
    ) -> Result<(), String> {
        self.open_library_deletions_review(model, vec![target])
    }

    /// Open one deletion review on every cell or view of `targets`, a
    /// multi-selection, against the library revision `model` holds now:
    /// one confirmation deletes them all, and one step of Undo restores them.
    pub fn open_library_deletions_review(
        &mut self,
        model: &Model,
        targets: Vec<LibraryDeletionTarget>,
    ) -> Result<(), String> {
        for target in &targets {
            validate_library_deletion_target(model, target)?;
        }
        if self.library_deletion_pending() {
            return Err("Another library deletion is already pending.".to_owned());
        }
        let mut bound = Vec::new();
        for target in &targets {
            for name in
                model.configurations_binding(target.library(), Some(target.cell()), target.view())
            {
                if !bound.contains(&name) {
                    bound.push(name);
                }
            }
        }
        self.library_deletion_review.bound_configurations = bound;
        let mut targets = targets.into_iter();
        let Some(target) = targets.next() else {
            return Err("Nothing is selected to delete.".to_owned());
        };
        self.library_deletion_review.target = Some(target);
        self.library_deletion_review.also = targets.collect();
        self.library_deletion_review.expected_library_revision = model.library_manager.revision();
        self.library_deletion_review.error = None;
        self.library_deletion_review.placement_choice = DeletionInstanceResolution::default();
        Ok(())
    }

    /// A confirmed deletion waits to be carried out.
    fn library_deletion_pending(&self) -> bool {
        self.pending_delete_cell.is_some()
            || self.pending_delete_view.is_some()
            || !self.pending_delete_batch.is_empty()
    }

    pub fn confirm_library_deletion_review(
        &mut self,
        model: &Model,
        resolution: DeletionInstanceResolution,
    ) -> Result<(), String> {
        let review = &self.library_deletion_review;
        let targets = review.targets();
        let Some(target) = targets.first().cloned() else {
            return Err("No library deletion is awaiting confirmation.".to_owned());
        };
        if model.library_manager.revision() != review.expected_library_revision {
            return Err(
                "The library catalog changed after this review opened. Review the deletion again."
                    .to_owned(),
            );
        }
        for target in &targets {
            let impact = library_deletion_impact(model, target);
            can_delete(model, target, &impact, Some(resolution))?;
        }
        if self.library_deletion_pending() {
            return Err("Another library deletion is already pending.".to_owned());
        }

        if targets.len() > 1 {
            self.pending_delete_batch = targets;
            self.library_deletion_review.close();
            self.library_deletion_review.resolution = Some(resolution);
            return Ok(());
        }
        match target {
            LibraryDeletionTarget::Cell { library, cell } => {
                self.pending_delete_cell = Some((library, cell));
            }
            LibraryDeletionTarget::View {
                library,
                cell,
                view,
            } => {
                self.pending_delete_view = Some((library, cell, view));
            }
        }
        self.library_deletion_review.close();
        self.library_deletion_review.resolution = Some(resolution);
        Ok(())
    }
}

impl ProjectFeature {
    /// Draw the deletion review. Confirming it stages the deletion with the
    /// reader's answer about the placements; nothing is deleted here.
    pub(in crate::workbench) fn process_library_deletion_review_dialog(
        cx: &mut Cx<'_, Self>,
        ctx: &Context,
    ) {
        let targets = cx.state.library_deletion_review.targets();
        let Some(target) = targets.first().cloned() else {
            return;
        };
        let several = targets.len() > 1;
        let mut impact = LibraryDeletionImpact::default();
        let mut gate = Ok(());
        for each in &targets {
            let each_impact = library_deletion_impact(cx.model, each);
            if gate.is_ok() {
                gate = can_delete(
                    cx.model,
                    each,
                    &each_impact,
                    Some(DeletionInstanceResolution::default()),
                );
            }
            impact.add(each_impact);
        }
        let revision_current = cx.model.library_manager.revision()
            == cx.state.library_deletion_review.expected_library_revision;
        let deletable = revision_current && gate.is_ok();
        let bound = impact.instance_references;
        let placements = placements_shown(cx.model, &targets);
        let target_path = if several {
            deletion_list(&targets)
        } else {
            target.display_path()
        };
        let object = if several {
            format!("{}s", target.kind_label().to_ascii_lowercase())
        } else {
            target.kind_label().to_ascii_lowercase()
        };
        let of_cell = matches!(target, LibraryDeletionTarget::Cell { .. });
        // Only what the deletion touches has a row.
        let facts = [
            super::touched("Views removed", if of_cell { impact.views } else { 0 }),
            super::open_views_row(impact.open_views, impact.dirty_open_views),
            super::touched("Source views", impact.source_bundles),
            super::touched("Configurations starting here", impact.configuration_roots),
            super::configurations_row(&cx.state.library_deletion_review.bound_configurations),
            super::touched("Placements in this project", placements),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let stale_error = (!revision_current).then(|| {
            "The library catalog changed after this review opened. Cancel and review the deletion again.".to_owned()
        });
        let retained_error = cx
            .state
            .library_deletion_review
            .error
            .as_deref()
            .map(str::to_owned);
        let displayed_error = stale_error.or_else(|| gate.err()).or(retained_error);
        let title = if several {
            format!("Delete {} {object}", targets.len())
        } else {
            format!("Delete {object}")
        };
        let description = match (&target, several) {
            (LibraryDeletionTarget::Cell { .. }, false) => {
                "Remove this cell with all of its views and the sources they own, and close their tabs."
            }
            (LibraryDeletionTarget::View { .. }, false) => {
                "Remove this view and the source it owns, and close its tab."
            }
            (LibraryDeletionTarget::Cell { .. }, true) => {
                "Remove these cells with all of their views and the sources they own, and close their tabs."
            }
            (LibraryDeletionTarget::View { .. }, true) => {
                "Remove these views and the sources they own, and close their tabs."
            }
        };
        // What becomes of the placements is answered in the form, beside the
        // facts it weighs, and Delete confirms the answer: one footer, as
        // every review has, rather than a button per answer.
        let mut placement_choice = match cx.state.library_deletion_review.placement_choice {
            DeletionInstanceResolution::KeepUnresolved => 0,
            DeletionInstanceResolution::RemoveInstances => 1,
        };
        let kind = if several {
            format!("{}s", target.kind_label())
        } else {
            target.kind_label().to_owned()
        };
        let labels = std::iter::once(kind.as_str())
            .chain(facts.iter().map(|(label, _)| *label))
            .collect::<Vec<_>>();
        let [keep, remove] = placement_answers(bound, &object);
        let refusal = super::refused(&object);
        let choice = CommandForm::new(&title, "Delete")
            .describe(description)
            .reading_column()
            .fit_labels(ctx, &labels)
            .primary_enabled(deletable)
            .destructive()
            .status(if displayed_error.is_some() {
                Err(&refusal)
            } else {
                Ok(Some(UNDOABLE))
            })
            .show(ctx, |rows| {
                rows.value(&kind, &target_path);
                for (label, value) in &facts {
                    rows.value(label, value);
                }
                if placements > bound {
                    rows.derived(
                        "Placed parts that draw this symbol are drawn with a generated one instead. Their wires follow its pins.",
                    );
                }
                if bound > 0 {
                    rows.explained_choice(
                        "",
                        &[(keep.0, &keep.1), (remove.0, &remove.1)],
                        &mut placement_choice,
                    );
                }
                if let Some(error) = displayed_error.as_deref() {
                    rows.derived(error);
                }
                None
            });
        let placement_choice = if placement_choice == 0 {
            DeletionInstanceResolution::KeepUnresolved
        } else {
            DeletionInstanceResolution::RemoveInstances
        };
        cx.state.library_deletion_review.placement_choice = placement_choice;

        let resolution = match choice {
            DialogChoice::Primary => Some(placement_choice),
            DialogChoice::Ghost | DialogChoice::Cancelled => {
                cx.state.library_deletion_review.close();
                None
            }
            DialogChoice::Secondary | DialogChoice::None => None,
        };
        if let Some(resolution) = resolution
            && let Err(error) = cx
                .state
                .confirm_library_deletion_review(cx.model, resolution)
        {
            cx.state.library_deletion_review.error = Some(error);
        }
    }

    /// Carry out the deletion the review staged, if one waits. What it
    /// leaves outside its catalog change goes to the shell, which carries it
    /// out as this step returns. A review neither opens nor confirms while a
    /// deletion waits, so at most one does.
    pub fn process_pending_library_deletions(cx: &mut Cx<'_, Self>) {
        let batch = std::mem::take(&mut cx.state.pending_delete_batch);
        if !batch.is_empty() {
            delete_staged_batch(cx, batch);
        } else if let Some((lib_name, cell_name)) = cx.state.pending_delete_cell.take() {
            delete_staged_cell(cx, lib_name, cell_name);
        } else if let Some((lib_name, cell_name, view_name)) = cx.state.pending_delete_view.take() {
            delete_staged_view(cx, lib_name, cell_name, view_name);
        }
    }
}

/// Delete the staged cell, unless the gate now refuses it, which the status
/// bar states.
fn delete_staged_cell(cx: &mut Cx<'_, ProjectFeature>, lib_name: String, cell_name: String) {
    let target = LibraryDeletionTarget::Cell {
        library: lib_name.clone(),
        cell: cell_name.clone(),
    };
    let Some(resolution) = staged_resolution(cx, &target) else {
        return;
    };
    let ownership_removal =
        match prepare_design_management_removal(cx.model, &lib_name, &cell_name, None) {
            Ok(removal) => removal,
            Err(error) => {
                cx.model.report_failure("Not deleted", error);
                return;
            }
        };
    let project_mutation = match cx.model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::DeleteCell {
            library: lib_name.clone(),
            cell: cell_name.clone(),
        },
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            cx.model.report_failure("Not deleted", error);
            return;
        }
    };
    let Some(mut lib) = cx.model.library_manager.edit_library(&lib_name) else {
        return;
    };
    if !lib.remove_cell(&cell_name) {
        return;
    }
    apply_design_management_removal(cx.model, ownership_removal);
    let removed_sources =
        remove_project_sources_for_deleted_scope(cx.model, &lib_name, &cell_name, None);
    let pruned = cx
        .model
        .prune_workspace_after_cell_deleted(&lib_name, &cell_name);
    cx.wb.outbox.push(ProjectRequest::CellOrViewDeleted {
        removed_sources,
        pruned: vec![pruned],
        mutation: ReservedLibraryRevision::new(project_mutation),
        remove_placements: if resolution == DeletionInstanceResolution::RemoveInstances {
            vec![target]
        } else {
            Vec::new()
        },
        deleted_symbols: Vec::new(),
        notice: format!("Deleted cell '{cell_name}' from library '{lib_name}'."),
    });
}

/// Delete the staged view, unless the gate now refuses it, which the status
/// bar states.
fn delete_staged_view(
    cx: &mut Cx<'_, ProjectFeature>,
    lib_name: String,
    cell_name: String,
    view_name: String,
) {
    let target = LibraryDeletionTarget::View {
        library: lib_name.clone(),
        cell: cell_name.clone(),
        view: view_name.clone(),
    };
    let Some(resolution) = staged_resolution(cx, &target) else {
        return;
    };
    let ownership_removal = match prepare_design_management_removal(
        cx.model,
        &lib_name,
        &cell_name,
        Some(&view_name),
    ) {
        Ok(removal) => removal,
        Err(error) => {
            cx.model.report_failure("Not deleted", error);
            return;
        }
    };
    let project_mutation = match cx.model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::DeleteView {
            library: lib_name.clone(),
            cell: cell_name.clone(),
            view: view_name.clone(),
        },
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            cx.model.report_failure("Not deleted", error);
            return;
        }
    };
    let deleted_symbol = cx
        .model
        .symbol_instances_draw(&CellViewRef::new(&lib_name, &cell_name, &view_name));
    let Some(mut lib) = cx.model.library_manager.edit_library(&lib_name) else {
        return;
    };
    if lib.remove_view(&cell_name, &view_name) != Some(true) {
        return;
    }
    apply_design_management_removal(cx.model, ownership_removal);
    let removed_sources =
        remove_project_sources_for_deleted_scope(cx.model, &lib_name, &cell_name, Some(&view_name));
    let pruned = cx
        .model
        .prune_workspace_after_view_deleted(&lib_name, &cell_name, &view_name);
    cx.wb.outbox.push(ProjectRequest::CellOrViewDeleted {
        removed_sources,
        pruned: vec![pruned],
        mutation: ReservedLibraryRevision::new(project_mutation),
        remove_placements: if resolution == DeletionInstanceResolution::RemoveInstances {
            vec![target]
        } else {
            Vec::new()
        },
        deleted_symbols: deleted_symbol.into_iter().collect(),
        notice: format!("Deleted view '{view_name}' from cell '{cell_name}'."),
    });
}

/// Delete the staged cells or views as one library change, which one step
/// of Undo reverses, unless the gate now refuses one of them: then the
/// notice says why and none is deleted.
fn delete_staged_batch(cx: &mut Cx<'_, ProjectFeature>, targets: Vec<LibraryDeletionTarget>) {
    let resolution = cx.state.library_deletion_review.resolution.take();
    let mut catalog = (*cx.model.workspace.content.design_management).clone();
    let mut catalog_changed = false;
    for target in &targets {
        let impact = library_deletion_impact(cx.model, target);
        let checked = can_delete(cx.model, target, &impact, resolution).and_then(|()| {
            remove_from_design_management(
                &mut catalog,
                target.library(),
                target.cell(),
                target.view(),
            )
        });
        match checked {
            Ok(changed) => catalog_changed |= changed,
            Err(error) => {
                cx.wb.prompt_warning(error);
                return;
            }
        }
    }
    let operations = targets
        .iter()
        .map(|target| match target.clone() {
            LibraryDeletionTarget::Cell { library, cell } => {
                crate::state::ProjectLibraryMutation::DeleteCell { library, cell }
            }
            LibraryDeletionTarget::View {
                library,
                cell,
                view,
            } => crate::state::ProjectLibraryMutation::DeleteView {
                library,
                cell,
                view,
            },
        })
        .collect();
    let project_mutation = match cx.model.preflight_project_library_mutation(
        crate::state::ProjectLibraryMutation::Batch { operations },
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            cx.model.report_failure("Not deleted", error);
            return;
        }
    };
    let deleted_symbols = targets
        .iter()
        .filter_map(|target| {
            let view = CellViewRef::new(target.library(), target.cell(), target.view()?);
            cx.model.symbol_instances_draw(&view)
        })
        .collect();
    let mut removed_sources = Vec::new();
    let mut pruned = Vec::new();
    for target in &targets {
        let (library, cell, view) = (target.library(), target.cell(), target.view());
        let removed = {
            let Some(mut lib) = cx.model.library_manager.edit_library(library) else {
                continue;
            };
            match view {
                Some(view) => lib.remove_view(cell, view) == Some(true),
                None => lib.remove_cell(cell),
            }
        };
        if !removed {
            continue;
        }
        removed_sources.extend(remove_project_sources_for_deleted_scope(
            cx.model, library, cell, view,
        ));
        pruned.push(match view {
            Some(view) => cx
                .model
                .prune_workspace_after_view_deleted(library, cell, view),
            None => cx.model.prune_workspace_after_cell_deleted(library, cell),
        });
    }
    if catalog_changed {
        *cx.model.workspace.content.design_management = catalog;
    }
    let first = &targets[0];
    let notice = match first.view() {
        Some(_) => format!(
            "Deleted {} views from cell '{}'.",
            targets.len(),
            first.cell()
        ),
        None => format!(
            "Deleted {} cells from library '{}'.",
            targets.len(),
            first.library()
        ),
    };
    cx.wb.outbox.push(ProjectRequest::CellOrViewDeleted {
        removed_sources,
        pruned,
        mutation: ReservedLibraryRevision::new(project_mutation),
        remove_placements: if resolution == Some(DeletionInstanceResolution::RemoveInstances) {
            targets
        } else {
            Vec::new()
        },
        deleted_symbols,
        notice,
    });
}

/// The one gate every deletion passes, whichever route staged it.
///
/// The dialog asks it to decide whether its actions are live, and the staged
/// mutation asks it again immediately before removing anything, so the two can
/// never disagree about whether this object may go. The last clause is the
/// reason it takes a resolution at all: a master that is placed somewhere is
/// not deleted on the strength of the request alone — the reader has to have
/// said what becomes of the placements.
fn can_delete(
    model: &Model,
    target: &LibraryDeletionTarget,
    impact: &LibraryDeletionImpact,
    resolution: Option<DeletionInstanceResolution>,
) -> Result<(), String> {
    validate_library_deletion_target(model, target)?;
    // The top cell is chosen, never guessed: it goes only once another cell
    // has been chosen in its place.
    if impact.project_root {
        let what = match target.view() {
            Some(_) => format!(
                "View '{}' is the schematic the project top runs from.",
                target.display_path()
            ),
            None => format!("Cell '{}' is the project top.", target.display_path()),
        };
        return Err(format!(
            "{what} Choose another cell with Set as project top before deleting it."
        ));
    }
    let roots = model.workspace.content.configuration_sets.roots_in_scope(
        target.library(),
        target.cell(),
        target.view(),
    );
    if !roots.is_empty() {
        let names = roots
            .iter()
            .map(|configuration| configuration.name())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "Configurations start at this {} ({names}). Give them another top cell on Configuration, or delete them, before deleting it.",
            target.kind_label().to_ascii_lowercase()
        ));
    }
    let placements = impact.instance_references;
    if placements > 0 && resolution.is_none() {
        return Err(format!(
            "{placements} {} of '{}' {} drawn in this project. Choose what happens to {} before deleting it.",
            if placements == 1 {
                "placement"
            } else {
                "placements"
            },
            target.display_path(),
            if placements == 1 { "is" } else { "are" },
            if placements == 1 { "it" } else { "them" }
        ));
    }
    Ok(())
}

/// Re-check a staged deletion and take the choice that was staged with it.
///
/// A deletion that reaches here without one was never reviewed, so it is
/// refused rather than resolved by a default the reader never saw.
/// The reader's answer about the placements the staged deletion carries,
/// if the gate still lets the object go; why it does not is stated on the
/// status bar.
fn staged_resolution(
    cx: &mut Cx<'_, ProjectFeature>,
    target: &LibraryDeletionTarget,
) -> Option<DeletionInstanceResolution> {
    let resolution = cx.state.library_deletion_review.resolution.take();
    let impact = library_deletion_impact(cx.model, target);
    match can_delete(cx.model, target, &impact, resolution) {
        Ok(()) => Some(resolution.unwrap_or_default()),
        Err(error) => {
            cx.wb.prompt_warning(error);
            None
        }
    }
}

fn validate_library_deletion_target(
    model: &Model,
    target: &LibraryDeletionTarget,
) -> Result<(), String> {
    if model.safe_mode.project_read_only() {
        return Err("The project is open read-only; library objects cannot be deleted.".to_owned());
    }
    let library = model
        .library_manager
        .get_library(target.library())
        .ok_or_else(|| format!("Library '{}' no longer exists.", target.library()))?;
    if library.read_only {
        return Err(format!(
            "Library '{}' is read-only; its objects cannot be deleted.",
            target.library()
        ));
    }
    let cell = library.get_cell(target.cell()).ok_or_else(|| {
        format!(
            "Cell '{}/{}' no longer exists.",
            target.library(),
            target.cell()
        )
    })?;
    if let Some(view) = target.view()
        && cell.get_view(view).is_none()
    {
        return Err(format!(
            "View '{}/{}/{}' no longer exists.",
            target.library(),
            target.cell(),
            view
        ));
    }
    Ok(())
}

/// What deleting `target` takes and leaves behind.
pub fn library_deletion_impact(
    model: &Model,
    target: &LibraryDeletionTarget,
) -> LibraryDeletionImpact {
    let matches = |reference: &crate::state::CellViewRef| {
        reference.library == target.library()
            && reference.cell == target.cell()
            && target.view().is_none_or(|view| reference.view == view)
    };
    let views = model
        .library_manager
        .get_library(target.library())
        .and_then(|library| library.get_cell(target.cell()))
        .map_or(0, |cell| {
            target.view().map_or_else(
                || cell.view_count(),
                |view| usize::from(cell.get_view(view).is_some()),
            )
        });
    let open_views = model
        .workspace
        .content
        .open_views
        .iter()
        .filter(|open| matches(&open.reference))
        .count();
    let dirty_open_views = model
        .workspace
        .content
        .open_views
        .iter()
        .filter(|open| matches(&open.reference) && open.dirty)
        .count();
    let source_bundles = model
        .workspace
        .content
        .project_sources
        .iter_bundles()
        .filter(|bundle| {
            matches!(
                bundle.owner(),
                ProjectSourceOwner::CellView { reference } if matches(reference)
            )
        })
        .count();
    let configuration_roots = model
        .workspace
        .content
        .configuration_sets
        .roots_in_scope(target.library(), target.cell(), target.view())
        .len();
    let project = &model.workspace.content.project;
    let project_root = project.root_library == target.library()
        && project.top_cell == target.cell()
        && target.view().is_none_or(|view| view == project.top_view);

    // The count Where used gives, by the one comparison placements are
    // matched by.
    let instance_references = model
        .cell_instances(target.library(), target.cell(), target.view())
        .len();

    LibraryDeletionImpact {
        views,
        open_views,
        dirty_open_views,
        instance_references,
        source_bundles,
        configuration_roots,
        project_root,
    }
}

/// The two answers to what becomes of the `placements` of the deleted
/// `object`, a "cell" or "views": each in a few words, and what it does.
fn placement_answers(placements: usize, object: &str) -> [(&'static str, String); 2] {
    if placements == 1 {
        [
            (
                "Keep it on its sheet",
                format!(
                    "It still names the deleted {object}, and it is unresolved until you replace it or delete it."
                ),
            ),
            (
                "Remove it from its sheet",
                "Its wires stay where they are.".to_owned(),
            ),
        ]
    } else {
        [
            (
                "Keep them on their sheets",
                format!(
                    "They still name the deleted {object}, and they are unresolved until you replace them or delete them."
                ),
            ),
            (
                "Remove them from their sheets",
                "Their wires stay where they are.".to_owned(),
            ),
        ]
    }
}

/// How many placed instances show one of `targets`: those bound to it, and
/// those that draw it as their cell's symbol.
pub fn placements_shown(model: &Model, targets: &[LibraryDeletionTarget]) -> usize {
    targets
        .iter()
        .flat_map(|target| match target.view() {
            Some(view) => {
                model.view_placements(&CellViewRef::new(target.library(), target.cell(), view))
            }
            None => model.cell_instances(target.library(), target.cell(), None),
        })
        .map(|usage| (usage.schematic.key(), usage.component_id))
        .collect::<BTreeSet<_>>()
        .len()
}

struct PendingDesignManagementRemoval {
    catalog: crate::state::DesignManagementCatalog,
}

fn prepare_design_management_removal(
    model: &Model,
    library: &str,
    cell: &str,
    view: Option<&str>,
) -> Result<Option<PendingDesignManagementRemoval>, String> {
    let mut catalog = (*model.workspace.content.design_management).clone();
    Ok(
        remove_from_design_management(&mut catalog, library, cell, view)?
            .then_some(PendingDesignManagementRemoval { catalog }),
    )
}

/// Take the deleted cell or view out of `catalog`; whether that changed it.
fn remove_from_design_management(
    catalog: &mut crate::state::DesignManagementCatalog,
    library: &str,
    cell: &str,
    view: Option<&str>,
) -> Result<bool, String> {
    let receipt = match view {
        Some(view) => catalog.remove_sheet_catalog_for_view(
            &crate::state::CellViewRef::new(library, cell, view).key(),
        ),
        None => catalog.remove_sheet_catalogs_for_cell(library, cell),
    }
    .map_err(|error| {
        let target = view.map_or_else(
            || format!("cell '{library}/{cell}'"),
            |view| format!("view '{library}/{cell}/{view}'"),
        );
        format!("Cannot delete {target}: Design Management still references it ({error}).")
    })?;
    Ok(receipt.affected_sheet_catalogs != 0)
}

fn apply_design_management_removal(
    model: &mut Model,
    removal: Option<PendingDesignManagementRemoval>,
) -> bool {
    let Some(removal) = removal else {
        return false;
    };
    *model.workspace.content.design_management = removal.catalog;
    true
}

/// Take the project sources the deleted scope owned out of the project, and
/// which they were. Compile evidence naming one of them no longer describes
/// its source.
fn remove_project_sources_for_deleted_scope(
    model: &mut Model,
    library: &str,
    cell: &str,
    view: Option<&str>,
) -> Vec<ProjectSourceId> {
    let removed = model
        .workspace
        .content
        .project_sources
        .remove_cell_view_bundles(library, cell, view);
    if !removed.is_empty() {
        model.workspace.content.project_sources_dirty = true;
    }
    removed
}
