//! Edits the result viewer makes to the project result document it shows.
//!
//! A pane's menu and the docbar's pickers lead here, as do
//! the small forms of [`rspice_results_ui::document_dialogs`]. Every edit is
//! one transaction against the document at its current revision. A form keeps
//! only its draft: what it offers is resolved from the retained datasets on
//! the frame it draws, and its commit resolves them again, so a run pruned
//! under an open form refuses instead of binding.

use egui::Context;
use rspice_results_ui::chrome::persistent::PaneMenu;
use rspice_results_ui::document_dialogs::{
    ResultDocumentDialog,
    add_pane::{self, AddPaneChoices, AddPaneDraft},
};
use rspice_ui_kit::widgets::DialogChoice;

use crate::product::{DatasetBinding, ResultDocumentId};
use crate::results::viewer_catalog::{VIEWER_DOCUMENTS, ViewerReleaseClass, viewer_document};
use crate::results::visualization_document::{
    DocumentEdit, EntityRef, NewPane, PageLayout, PaneDataBinding, PaneId, PanePlacement,
    VisualizationDocument, VisualizationTransactionReceipt,
};
use crate::state::{AnalysisResult, SimulationRun};
use crate::workbench::state::{Workspace, WorkspaceDocumentId};

use super::{ResultViewer, ResultsParts, ResultsReads};

/// The view the reader is shown: in Results the saved document in front,
/// else the working view the quick view draws the shown run through. Under
/// a drawing, a netlist or a plan the dock's pages read the view its Plot
/// page draws, the shown run's working view, never a document open in
/// Results. What the reader keeps or undoes there is kept or undone in it.
pub(crate) fn shown_view(state: ResultsReads<'_>) -> Option<ResultDocumentId> {
    let in_front = state
        .workbench
        .documents
        .active(Workspace::Results)
        .filter(|_| !state.workbench.dock_reads_plotted_run());
    match in_front {
        Some(WorkspaceDocumentId::ResultDataset(dataset_id)) => {
            super::working_view::view_of_run(state, *dataset_id)
        }
        Some(WorkspaceDocumentId::VisualizationDocument(document_id)) => Some(*document_id),
        _ => {
            let run = state.model.simulation.active_run()?;
            super::working_view::view_of_run(state, run.dataset_id)
        }
    }
}

/// The project result document the Results workspace is showing, if any.
pub(super) fn active_document_id(state: ResultsReads<'_>) -> Option<ResultDocumentId> {
    match state.workbench.documents.active(Workspace::Results) {
        Some(WorkspaceDocumentId::VisualizationDocument(document_id)) => Some(*document_id),
        _ => None,
    }
}

fn project_document(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
) -> Result<&VisualizationDocument, String> {
    state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .ok_or_else(|| "The result document is no longer in the project.".to_owned())
}

/// Commit `edits` against the document's current revision.
pub fn transact(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    edits: Vec<DocumentEdit>,
) -> Result<VisualizationTransactionReceipt, String> {
    let revision = project_document(state.results_reads(), document_id)?.revision();
    super::view_edits::apply(state, document_id, revision, edits).map_err(|error| error.to_string())
}

/// The run and analysis the reader is looking at: the selected pane's
/// binding over a project result document, the active one over a quick view.
/// Drawing a page re-selects the active run once per pane, so a document's
/// pane is resolved from its binding, never from the active selection.
fn reading_analysis(state: ResultsReads<'_>) -> Result<(&SimulationRun, &AnalysisResult), String> {
    // The dock under a drawing, a netlist or a plan reads the run its Plot
    // page draws, as a quick view does: Results' document is not in front.
    let in_dock = state.workbench.dock_reads_plotted_run();
    if state.workbench.workspace != Workspace::Results && !in_dock {
        return Err("Open a result in Results.".to_owned());
    }
    let runs = &state.model.simulation.retained.runs;
    if !in_dock && let Some(document_id) = active_document_id(state) {
        let (_, pane_id) = super::persistent_document::reading_position(state, document_id)
            .ok_or_else(|| "The result document has no pane.".to_owned())?;
        let binding = project_document(state, document_id)?
            .panes()
            .iter()
            .find(|pane| pane.id == pane_id)
            .and_then(|pane| pane.binding)
            .ok_or_else(|| "The selected pane shows no dataset.".to_owned())?;
        let (run, analysis) = super::persistent_document::resolve_binding(state, binding)?;
        return Ok((&runs[run], &runs[run].analyses[analysis]));
    }
    let run = state
        .model
        .simulation
        .view
        .active_run_idx
        .and_then(|index| runs.get(index))
        .ok_or_else(|| "Select a result.".to_owned())?;
    let analysis = state
        .model
        .simulation
        .view
        .active_analysis_idx
        .and_then(|index| run.analyses.get(index))
        .or_else(|| run.analyses.first())
        .ok_or_else(|| "The selected result holds no analysis.".to_owned())?;
    Ok((run, analysis))
}

fn report(state: &mut ResultsParts<'_>, result: Result<(), String>) {
    if let Err(error) = result {
        state.prompt_warning(error);
    }
}

/// What the open form asks of its host that only the host can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogRequest {
    /// Write the comparison the form shows to a text file.
    SaveComparisonReport,
}

/// Draw the open form, if any, and commit what it asks for.
pub fn show(ctx: &Context, state: &mut ResultsParts<'_>) -> Option<DialogRequest> {
    // A comparison's answer lands in its form before the form draws.
    let comparing = compare::poll(state);
    if comparing.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
    let Some(dialog) = state.result_document_dialog.clone() else {
        trace_pick::arm(state, false);
        state.results.dialog_failure = None;
        return None;
    };
    let asked = dialog.clone();
    let (dialog, choice) = match dialog {
        ResultDocumentDialog::AddPane(mut draft) => {
            let choices = add_pane_choices(state.results_reads(), &mut draft);
            let choice = add_pane::show(ctx, &mut draft, &choices);
            (ResultDocumentDialog::AddPane(draft), choice)
        }
        ResultDocumentDialog::Compare(mut draft) => {
            let mut choices = compare::choices(state.results_reads(), &mut draft);
            choices.running = comparing;
            let choice =
                rspice_results_ui::document_dialogs::compare::show(ctx, &mut draft, &choices);
            (ResultDocumentDialog::Compare(draft), choice)
        }
        ResultDocumentDialog::Measurement(mut draft) => {
            let preview = measurement::preview(state.results_reads(), &draft);
            trace_pick::follow(state, &mut draft, &preview);
            let choice =
                rspice_results_ui::document_dialogs::measurement::show(ctx, &mut draft, &preview);
            (ResultDocumentDialog::Measurement(draft), choice)
        }
        ResultDocumentDialog::Family(mut draft) => {
            let choices = family::choices(state.results_reads(), &draft);
            let choice =
                rspice_results_ui::document_dialogs::family::show(ctx, &mut draft, &choices);
            (ResultDocumentDialog::Family(draft), choice)
        }
        ResultDocumentDialog::Properties(mut draft) => {
            let scope = properties::scope(state.results_reads());
            let choice = rspice_results_ui::document_dialogs::properties::show(
                ctx,
                &mut draft,
                &scope,
                state.results.dialog_failure.as_deref(),
            );
            (ResultDocumentDialog::Properties(draft), choice)
        }
        ResultDocumentDialog::Rename(mut draft) => {
            let choice = rspice_results_ui::document_dialogs::rename::show(
                ctx,
                &mut draft,
                state.results.dialog_failure.as_deref(),
            );
            (ResultDocumentDialog::Rename(draft), choice)
        }
        ResultDocumentDialog::Open(mut draft) => {
            let rows =
                crate::workbench::chrome::document_bar::results::open_rows(state.results_reads());
            let rows = rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>();
            let choice = rspice_results_ui::document_dialogs::open::show(ctx, &mut draft, &rows);
            (ResultDocumentDialog::Open(draft), choice)
        }
    };
    trace_pick::arm(
        state,
        matches!(&dialog, ResultDocumentDialog::Measurement(draft) if draft.picking.is_some()),
    );
    let comparison_shown =
        matches!(&dialog, ResultDocumentDialog::Compare(draft) if draft.outcome.is_some());
    // Why the form was last refused holds until the reader changes it.
    if dialog != asked {
        state.results.dialog_failure = None;
    }
    *state.result_document_dialog = Some(dialog);
    match choice {
        DialogChoice::Primary => commit_open_dialog(state),
        // Stop, or Escape, while a comparison runs stops it and keeps its
        // form.
        DialogChoice::Ghost | DialogChoice::Cancelled
            if compare::running(state.results_reads()) =>
        {
            compare::stop(state);
        }
        DialogChoice::Ghost if comparison_shown => {
            return Some(DialogRequest::SaveComparisonReport);
        }
        DialogChoice::Secondary if comparison_shown => match compare::plot_difference(state) {
            Ok(()) => *state.result_document_dialog = None,
            Err(refusal) => state.report_failure("Difference not plotted", refusal),
        },
        DialogChoice::Ghost | DialogChoice::Cancelled => {
            *state.result_document_dialog = None;
        }
        DialogChoice::None | DialogChoice::Secondary => {}
    }
    None
}

/// Commit the open form's draft. The form closes when its edit lands, or
/// moves on to what it shows next. A refused rename, a comparison that
/// cannot start or properties not kept leave the form open saying why;
/// any other form's refusal is said in a notice.
pub fn commit_open_dialog(state: &mut ResultsParts<'_>) {
    state.results.dialog_failure = None;
    let says_why = matches!(
        state.result_document_dialog,
        Some(
            ResultDocumentDialog::Rename(_)
                | ResultDocumentDialog::Properties(_)
                | ResultDocumentDialog::Compare(_)
        )
    );
    let result = match state.result_document_dialog.clone() {
        Some(ResultDocumentDialog::AddPane(draft)) => add_pane(state, &draft).map(|()| None),
        Some(ResultDocumentDialog::Compare(draft)) => compare::commit(state, draft),
        Some(ResultDocumentDialog::Measurement(draft)) => measurement::commit(state, &draft),
        Some(ResultDocumentDialog::Family(draft)) => family::commit(state, &draft),
        Some(ResultDocumentDialog::Properties(draft)) => properties::commit(state, draft),
        Some(ResultDocumentDialog::Rename(draft)) => {
            crate::workbench::chrome::document_bar::results::commit_rename(state, &draft)
        }
        Some(ResultDocumentDialog::Open(draft)) => {
            crate::workbench::chrome::document_bar::results::open_chosen(state, &draft)
        }
        None => return,
    };
    match result {
        Ok(next) => *state.result_document_dialog = next,
        Err(error) if says_why => state.results.dialog_failure = Some(error),
        Err(error) => state.prompt_warning(error),
    }
}

// ---------------------------------------------------------------------------
// Add and remove panes
// ---------------------------------------------------------------------------

/// Whether a pane can be added: a project result document is open and a
/// retained dataset exists to bind the pane to.
pub fn add_pane_available(state: ResultsReads<'_>) -> bool {
    active_document_id(state).is_some() && state.model.simulation.retained.has_results()
}

/// Open the Add pane form, seeded with the dataset, analysis and sheet the
/// selected pane shows.
pub fn open_add_pane(state: &mut ResultsParts<'_>) {
    if !add_pane_available(state.results_reads()) {
        return;
    }
    let draft = AddPaneDraft {
        dataset: state
            .model
            .simulation
            .active_run()
            .map(|run| run.dataset_id),
        analysis: state
            .model
            .simulation
            .active_analysis()
            .map(|analysis| analysis.id),
        viewer: Some(state.results.session.viewer),
    };
    *state.result_document_dialog = Some(ResultDocumentDialog::AddPane(draft));
}

/// The sheets a pane bound to `analysis` can draw: release viewers whose data
/// contract the analysis meets and whose native renderer presents it.
fn pane_viewers(analysis: &AnalysisResult) -> Vec<(ResultViewer, String)> {
    let mut viewers: Vec<(ResultViewer, String)> = Vec::new();
    for definition in VIEWER_DOCUMENTS.iter() {
        let Some(viewer) = ResultViewer::from_viewer_document_id(definition.id) else {
            continue;
        };
        if definition.release == ViewerReleaseClass::ReleaseTarget
            && super::create_document::analysis_matches_viewer(definition, analysis.analysis_type)
            && super::persistent_document::renderer_supports_analysis(definition.id, analysis)
            && !viewers.iter().any(|(candidate, _)| *candidate == viewer)
        {
            viewers.push((viewer, definition.title.to_owned()));
        }
    }
    viewers
}

/// Resolve the form's choices against the retained datasets, moving any
/// selection that no longer exists onto the first one that does.
pub fn add_pane_choices(state: ResultsReads<'_>, draft: &mut AddPaneDraft) -> AddPaneChoices {
    let runs = &state.model.simulation.retained.runs;
    let datasets = runs
        .iter()
        .map(|run| (run.dataset_id, format!("Run {} · {}", run.id, run.label)))
        .collect();
    let run = draft
        .dataset
        .and_then(|dataset| runs.iter().find(|run| run.dataset_id == dataset))
        .or_else(|| runs.iter().next());
    draft.dataset = run.map(|run| run.dataset_id);
    let analyses = run.map_or_else(Vec::new, |run| {
        run.analyses
            .iter()
            .map(|analysis| (analysis.id, analysis.label.clone()))
            .collect()
    });
    let analysis = run.and_then(|run| {
        draft
            .analysis
            .and_then(|id| run.analyses.iter().find(|analysis| analysis.id == id))
            .or_else(|| run.analyses.first())
    });
    draft.analysis = analysis.map(|analysis| analysis.id);
    let viewers = analysis.map_or_else(Vec::new, pane_viewers);
    if !draft
        .viewer
        .is_some_and(|viewer| viewers.iter().any(|(candidate, _)| *candidate == viewer))
    {
        draft.viewer = viewers.first().map(|(viewer, _)| *viewer);
    }
    let position = active_document_id(state).and_then(|document_id| {
        let (_, pane_id) = super::persistent_document::reading_position(state, document_id)?;
        let document = state
            .model
            .workspace
            .content
            .visualization_document(document_id)?;
        let pane = document.panes().iter().find(|pane| pane.id == pane_id)?;
        Some(format!("{} · after {}", document.title(), pane.title))
    });
    let refusal = if position.is_none() {
        Some("Open a result document to add a pane to it.".to_owned())
    } else if analysis.is_none() {
        Some("No retained analysis to show.".to_owned())
    } else if draft.viewer.is_none() {
        Some("No sheet can draw this analysis in a pane.".to_owned())
    } else {
        None
    };
    AddPaneChoices {
        anchor: position.unwrap_or_default(),
        datasets,
        analyses,
        viewers,
        refusal,
    }
}

/// Bind a new pane to the draft's dataset and analysis, after the selected
/// pane. A single-pane page becomes a page of rows, since it can only ever
/// hold one.
fn add_pane(state: &mut ResultsParts<'_>, draft: &AddPaneDraft) -> Result<(), String> {
    let document_id = active_document_id(state.results_reads())
        .ok_or_else(|| "No result document is open.".to_owned())?;
    let (page_id, anchor) =
        super::persistent_document::reading_position(state.results_reads(), document_id)
            .ok_or_else(|| "The result document has no pane to add after.".to_owned())?;
    let run = draft
        .dataset
        .and_then(|dataset| {
            state
                .model
                .simulation
                .retained
                .runs
                .iter()
                .find(|run| run.dataset_id == dataset)
        })
        .ok_or_else(|| "The selected dataset is no longer retained.".to_owned())?;
    let analysis = draft
        .analysis
        .and_then(|id| run.analyses.iter().find(|analysis| analysis.id == id))
        .ok_or_else(|| "The selected analysis is no longer retained.".to_owned())?;
    let viewer = draft
        .viewer
        .filter(|viewer| {
            pane_viewers(analysis)
                .iter()
                .any(|(candidate, _)| candidate == viewer)
        })
        .ok_or_else(|| "The selected sheet cannot draw this analysis.".to_owned())?;
    let viewer_id = viewer.viewer_document_id();
    let definition = viewer_document(viewer_id)
        .ok_or_else(|| "The selected sheet is not a registered viewer.".to_owned())?;
    let digest = super::retained_dataset_digest(state.results_reads(), run);
    let source = super::create_document::source_reference(run, analysis, digest)
        .map_err(|error| error.to_string())?;
    let binding = PaneDataBinding {
        analysis_id: super::create_document::source_analysis_identity(run, analysis),
        dataset: source.binding(),
    };
    let document = project_document(state.results_reads(), document_id)?;
    let page = document
        .pages()
        .iter()
        .find(|page| page.id == page_id)
        .ok_or_else(|| "The selected page no longer exists.".to_owned())?;
    let mut edits = Vec::new();
    if page.layout == PageLayout::SinglePane {
        edits.push(DocumentEdit::SetPageLayout {
            page_id,
            layout: PageLayout::Rows,
        });
    }
    let attached = document
        .datasets()
        .iter()
        .any(|dataset| dataset.binding().dataset_id == run.dataset_id);
    edits.push(if attached {
        DocumentEdit::MergeDatasetProjection(source)
    } else {
        DocumentEdit::AttachDataset(source)
    });
    edits.push(DocumentEdit::AddBoundPane(NewPane {
        page_id,
        title: definition.title.to_owned(),
        kind: super::create_document::pane_kind(definition.art),
        viewer_id: viewer_id.to_owned(),
        binding: Some(binding),
        placement: PanePlacement::Below {
            anchor_pane_id: anchor,
        },
        plotted: super::create_document::deck_plotted(analysis),
    }));
    let receipt = transact(state, document_id, edits)?;
    if let Some(pane_id) = receipt.created.iter().find_map(|entity| match entity {
        EntityRef::Pane(id) => Some(*id),
        _ => None,
    }) {
        state
            .results
            .session
            .select_persistent_document_pane(document_id, pane_id);
        state.results.session.viewer = viewer;
    }
    Ok(())
}

/// The edits one pane's menu, on its strips' rows, offers.
pub fn pane_menu(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
    pane_id: PaneId,
) -> PaneMenu {
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
    else {
        return PaneMenu::default();
    };
    let Some((position, page_panes)) = page_order(document, pane_id) else {
        return PaneMenu::default();
    };
    PaneMenu {
        earlier: position > 0,
        later: position + 1 < page_panes.len(),
        x_link: links::x_link_state(document, pane_id),
        removable: page_panes.len() > 1,
    }
}

/// Link or unlink one pane's X axis with the rest of its page.
pub(super) fn toggle_pane_x_link(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    pane_id: PaneId,
) {
    let result = links::toggle_x_link(state, document_id, pane_id);
    report(state, result);
}

/// Link or unlink A/B cursors. Over a project result document the document
/// keeps the links, so they hold across panes and through a save; over a
/// quick view the session's toggle links the viewer's own cursor rows.
pub fn toggle_linked_cursors(state: &mut ResultsParts<'_>) {
    let Some(document_id) = active_document_id(state.results_reads()) else {
        state.results.session.toggle_linked_cursors();
        return;
    };
    let result = project_document(state.results_reads(), document_id)
        .map(links::cursors_linked)
        .and_then(|linked| links::set_cursor_links(state, document_id, !linked));
    report(state, result);
}

/// Whether A/B cursors are linked where [`toggle_linked_cursors`] would
/// switch them: the document's links over a project result document, the
/// session's toggle over a quick view.
pub fn linked_cursors(state: ResultsReads<'_>) -> bool {
    match active_document_id(state) {
        None => state.results.session.linked_cursors,
        Some(document_id) => project_document(state, document_id).is_ok_and(links::cursors_linked),
    }
}

/// The pane's place in its page's reading order, with that order.
fn page_order(document: &VisualizationDocument, pane_id: PaneId) -> Option<(usize, Vec<PaneId>)> {
    let pane = document.panes().iter().find(|pane| pane.id == pane_id)?;
    let page = document
        .pages()
        .iter()
        .find(|page| page.id == pane.page_id)?;
    let order = super::persistent_document::ordered_page_panes(document.panes(), page)
        .into_iter()
        .map(|pane| pane.id)
        .collect::<Vec<_>>();
    let position = order.iter().position(|candidate| *candidate == pane_id)?;
    Some((position, order))
}

/// Which way a pane moves in its page's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneMove {
    Earlier,
    Later,
}

/// Change places with the pane's neighbour in its page's order. The page
/// keeps its layout; the panes fill its slots in the new order.
pub fn move_pane(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    pane_id: PaneId,
    direction: PaneMove,
) {
    let result = move_pane_edit(state.results_reads(), document_id, pane_id, direction)
        .and_then(|edit| transact(state, document_id, vec![edit]).map(|_| ()));
    report(state, result);
}

fn move_pane_edit(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
    pane_id: PaneId,
    direction: PaneMove,
) -> Result<DocumentEdit, String> {
    let document = project_document(state, document_id)?;
    let (position, mut order) = page_order(document, pane_id)
        .ok_or_else(|| "The pane is no longer in this document.".to_owned())?;
    let neighbour = match direction {
        PaneMove::Earlier => position.checked_sub(1),
        PaneMove::Later => Some(position + 1).filter(|next| *next < order.len()),
    }
    .ok_or_else(|| match direction {
        PaneMove::Earlier => "The pane is already first on its page.".to_owned(),
        PaneMove::Later => "The pane is already last on its page.".to_owned(),
    })?;
    order.swap(position, neighbour);
    let page_id = document
        .panes()
        .iter()
        .find(|pane| pane.id == pane_id)
        .map(|pane| pane.page_id)
        .ok_or_else(|| "The pane is no longer in this document.".to_owned())?;
    Ok(DocumentEdit::ReorderPagePanes {
        page_id,
        pane_ids: order,
    })
}

/// Take one pane out of the document, with its axes, traces, cursors,
/// markers, measurements and notes. Link groups lose the pane's members in
/// the same transaction, and a group left with one member goes too.
pub fn remove_pane(state: &mut ResultsParts<'_>, document_id: ResultDocumentId, pane_id: PaneId) {
    let result = remove_pane_edits(state.results_reads(), document_id, pane_id)
        .and_then(|edits| transact(state, document_id, edits).map(|_| ()));
    report(state, result);
}

fn remove_pane_edits(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
    pane_id: PaneId,
) -> Result<Vec<DocumentEdit>, String> {
    let document = project_document(state, document_id)?;
    if !document.panes().iter().any(|pane| pane.id == pane_id) {
        return Err("The pane is no longer in this document.".to_owned());
    }
    if !pane_menu(state, document_id, pane_id).removable {
        return Err("A page keeps at least one pane.".to_owned());
    }
    let owned = document
        .axes()
        .iter()
        .filter(|axis| axis.pane_id == pane_id)
        .map(|axis| EntityRef::Axis(axis.id))
        .chain(
            document
                .cursors()
                .iter()
                .filter(|cursor| cursor.pane_id == pane_id)
                .map(|cursor| EntityRef::Cursor(cursor.id)),
        )
        .collect::<Vec<_>>();
    let mut edits = Vec::new();
    for group in document.link_groups() {
        let members = group
            .members
            .iter()
            .copied()
            .filter(|member| !owned.contains(member))
            .collect::<Vec<_>>();
        if members.len() == group.members.len() {
            continue;
        }
        edits.push(if members.len() < 2 {
            DocumentEdit::Remove(EntityRef::LinkGroup(group.id))
        } else {
            DocumentEdit::SetLinkMembers {
                link_group_id: group.id,
                members,
            }
        });
    }
    edits.push(DocumentEdit::Remove(EntityRef::Pane(pane_id)));
    Ok(edits)
}

pub mod compare;
pub mod family;
pub mod links;
pub mod measurement;
pub mod measurement_reading;
pub(crate) mod measurement_table;
mod properties;
mod trace_pick;

pub use compare::{compare_availability, open_compare};
pub use family::{family_available, open_family, set_family_filter};
pub use measurement::open_measurement;
pub use properties::open_properties;
