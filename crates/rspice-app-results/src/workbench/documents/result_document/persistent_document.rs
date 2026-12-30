//! Project-owned Results document projection.
//!
//! This module never invents a runtime document. It resolves each retained
//! page and pane directly from [`VisualizationDocument`], verifies the pane's
//! immutable dataset digest and analysis identity, and then delegates only to
//! an existing renderer with the same canonical viewer contract. A document
//! can only be created with a registered renderer; migrated or damaged
//! documents carrying an unknown viewer identity fail closed.

use egui::{Align, Layout, Ui, vec2};
use rspice_results_ui::chrome::persistent::{self, tracking_banner, unavailable_surface};
use rspice_results_ui::session::{DrawnPanes, XyStrip};

use crate::product::{AnalysisInstanceId, ResultDocumentId};
use crate::results::viewer_catalog::{ViewerReleaseClass, viewer_document};
use crate::results::visualization_document::{
    Annotation, Axis, AxisOrientation, AxisRange, AxisScale, Cursor, DocumentEdit, ExpressionTrace,
    Marker, Measurement, Page, PageId, PageLayout, Pane, PaneDataBinding, PaneId, PanePlacement,
    Trace, TypedValue, VisualizationDocument, XyPlot,
};
use crate::simulation::SimulationController;
use crate::state::{AnalysisResult, AnalysisType, SimulationRun};

pub use latest::{LatestBinding, refresh_latest_binding};

use super::{ResultViewer, ResultsParts, ResultsReads, SourceSampleSelection};

#[derive(Debug, Clone)]
pub struct DocumentProjection {
    pub pages: Vec<PageProjection>,
}

#[derive(Debug, Clone)]
pub struct PageProjection {
    page: Page,
    pub panes: Vec<PaneProjection>,
}

#[derive(Debug, Clone)]
pub struct PaneProjection {
    document_id: ResultDocumentId,
    pane: Pane,
    pub axes: Vec<Axis>,
    pub traces: Vec<Trace>,
    pub cursors: Vec<Cursor>,
    pub markers: Vec<Marker>,
    pub measurements: Vec<Measurement>,
    pub annotations: Vec<Annotation>,
}

impl std::ops::Deref for PaneProjection {
    type Target = Pane;

    fn deref(&self) -> &Self::Target {
        &self.pane
    }
}

pub fn show(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_controller: &mut SimulationController,
    document_id: ResultDocumentId,
) {
    // A document that shows an earlier run than its test's newest is drawn
    // all the same, under a banner that says so.
    match refresh_latest_binding(state, document_id) {
        LatestBinding::Current => {}
        LatestBinding::Behind(reason) => tracking_banner(ui, &reason),
        LatestBinding::Missing(reason) => {
            unavailable_surface(ui, "Result document unavailable", &reason);
            return;
        }
    }
    sources::show_banner(ui, state, document_id);
    let Some(document) = projection(state.results_reads(), document_id) else {
        unavailable_surface(
            ui,
            "Result document unavailable",
            "The selected project result document no longer exists.",
        );
        return;
    };
    // The document's digits and phase stand in for the reader's own while it
    // is shown; leaving it for a quick view drops them.
    state.results.session.document_presentation = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .map(VisualizationDocument::presentation);
    let Some(first_page) = document.pages.first() else {
        unavailable_surface(
            ui,
            "Result document unavailable",
            "The document contains no renderable page.",
        );
        return;
    };
    let selected_page_id = state
        .results
        .session
        .persistent_document_page(document_id)
        .filter(|selected| document.pages.iter().any(|page| page.page.id == *selected))
        .unwrap_or(first_page.page.id);

    state
        .results
        .session
        .select_persistent_document_page(document_id, selected_page_id);
    let Some(page) = document
        .pages
        .iter()
        .find(|page| page.page.id == selected_page_id)
    else {
        unavailable_surface(
            ui,
            "Result document unavailable",
            "The selected page no longer exists in this result document.",
        );
        return;
    };

    if page.panes.is_empty() {
        unavailable_surface(
            ui,
            &page.page.title,
            "The selected page contains no result panes.",
        );
        return;
    }

    // Which pane the reader is working in belongs to this document, not to
    // whichever document was last shown.
    let requested_active_pane = state
        .results
        .session
        .persistent_document_pane(document_id)
        .map(PaneId::get);
    let active_pane_id = resolved_active_pane_id(
        requested_active_pane,
        page.panes.iter().map(|pane| pane.id.get()),
    )
    .expect("a non-empty persistent page always resolves an active pane");
    let active_pane = page
        .panes
        .iter()
        .find(|pane| pane.id.get() == active_pane_id)
        .expect("the resolved active pane belongs to the selected page");
    state
        .results
        .session
        .select_persistent_document_pane(document_id, active_pane.id);
    if let Err(reason) = select_pane_binding(state, active_pane) {
        unavailable_surface(ui, &active_pane.title, &reason);
        return;
    }
    super::prepare_viewer_state(state);
    let shows_a_sheet = compatible_active_viewer(state.results_reads(), active_pane);
    if let Some(viewer) = shows_a_sheet {
        state.results.session.viewer = viewer;
    }
    let page_titles = document
        .pages
        .iter()
        .map(|page| page.page.title.clone())
        .collect::<Vec<_>>();
    let page_index = document
        .pages
        .iter()
        .position(|candidate| candidate.page.id == selected_page_id)
        .unwrap_or_default();
    let changed = super::document_changed(state.results_reads());
    let standing = super::chrome::bars::DocumentStanding {
        changed: changed.as_deref(),
    };
    // The docbar folds into the sheet bar only over a sheet that draws one.
    let (picked, folded) = super::show_persistent_docbar(
        ui,
        state,
        &page_titles,
        page_index,
        standing,
        shows_a_sheet.is_some(),
    );
    if let Some(picked) = picked
        && picked != page_index
    {
        select_page(state, document_id, picked);
        ui.ctx().request_repaint();
    }
    let active_viewer = compatible_active_viewer(state.results_reads(), active_pane);
    let revision_before_bar = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .map(VisualizationDocument::revision);
    if let Some(viewer) = active_viewer {
        state.results.session.viewer = viewer;
        if let Err(reason) = project_pane_presentation(state, active_pane, viewer) {
            unavailable_surface(ui, &active_pane.title, &reason);
            return;
        }
        let folded = folded.then_some(rspice_results_ui::chrome::bars::FoldedDocumentBar {
            document: Some(standing),
        });
        let actions = super::show_sheet_bar(ui, state, folded);
        super::apply_document_actions(state, &actions);
        // What the bar did to the active pane's view, a zoom or a fit, is the
        // document's at once: each pane projects the document's view over the
        // session's before it draws, which would undo it.
        capture_pane_presentation(state, active_pane, viewer);
        crate::ui::plot::set_interaction_mode(
            ui.ctx(),
            state.results.session.plot_tool.interaction_mode(),
        );
    }
    // What the bar did is the document's now, a log X as much as a zoom, so
    // the panes draw from the document as it stands after the bar: a pane
    // projected from what the document read before it would put its old
    // scale back.
    let refreshed = (state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .map(VisualizationDocument::revision)
        != revision_before_bar)
        .then(|| projection(state.results_reads(), document_id))
        .flatten();
    let page = refreshed
        .as_ref()
        .and_then(|document| {
            document
                .pages
                .iter()
                .find(|page| page.page.id == selected_page_id)
        })
        .unwrap_or(page);

    let panes: Vec<PaneId> = page.panes.iter().map(|pane| pane.id).collect();
    state
        .results
        .session
        .drop_drafts_off_page(document_id, &panes);

    // What the cursors and markers read stands on the plot and in the details
    // panel, as in quick Results; panes reserve no instrument chrome of their
    // own.
    let available = ui.available_rect_before_wrap();
    let well_height = available.height();
    let activated_pane_id = ui
        .allocate_ui(vec2(available.width(), well_height), |ui| {
            ui.set_min_height(well_height);
            render_page(
                ui,
                state,
                run_controller,
                page,
                active_pane_id,
                active_viewer,
            )
        })
        .inner;
    // Each pane drawn keeps the strip models built for it; those of panes no
    // longer drawn are let go.
    state.results.models.keep_views(|view| {
        page.panes.iter().any(|pane| {
            *view == rspice_results_ui::waves::cache::ModelsView::Pane(document_id, pane.id.get())
        })
    });

    // Painting inactive panes temporarily selects their immutable bindings and
    // retained renderers. Restore the actual active pane so the shared readout,
    // navigator, inspector, and commands all observe one exact context.
    let restored_pane_id = activated_pane_id.unwrap_or(active_pane_id);
    let restored_pane = page
        .panes
        .iter()
        .find(|pane| pane.id.get() == restored_pane_id)
        .expect("a pane activated from this page remains in this page");
    if select_pane_binding(state, restored_pane).is_ok() {
        state
            .results
            .session
            .select_persistent_document_pane(document_id, restored_pane.id);
        let restored_viewer = if activated_pane_id.is_some() {
            ResultViewer::from_viewer_document_id(&restored_pane.viewer_id)
        } else {
            active_viewer
        };
        if let Some(viewer) = restored_viewer {
            state.results.session.viewer = viewer;
        }
    }
    if let Some(fresh_pane) =
        projection(state.results_reads(), document_id).and_then(|projection| {
            projection
                .pages
                .into_iter()
                .flat_map(|page| page.panes)
                .find(|pane| pane.id.get() == restored_pane_id)
        })
        && let Some(viewer) = ResultViewer::from_viewer_document_id(&fresh_pane.viewer_id)
    {
        let viewer = bound_viewer_projection(state.results_reads(), viewer);
        let _ = project_pane_presentation(state, &fresh_pane, viewer);
    }
}

/// Show the document's page at `index`, in document order, from the next
/// frame. The pane the reader works in moves to that page's first pane.
pub fn select_page(state: &mut ResultsParts<'_>, document_id: ResultDocumentId, index: usize) {
    let Some(page_id) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .and_then(|document| document.pages().get(index).map(|page| page.id))
    else {
        return;
    };
    state
        .results
        .session
        .select_persistent_document_page(document_id, page_id);
}

/// The page and pane the reader is working in, resolved exactly as [`show`]
/// resolves them: the remembered selection while it still exists, otherwise
/// the first page and its first pane.
pub(super) fn reading_position(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
) -> Option<(PageId, PaneId)> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id)?;
    let page = state
        .results
        .session
        .persistent_document_page(document_id)
        .and_then(|selected| document.pages().iter().find(|page| page.id == selected))
        .or_else(|| document.pages().first())?;
    let panes = ordered_page_panes(document.panes(), page);
    let pane_id = resolved_active_pane_id(
        state
            .results
            .session
            .persistent_document_pane(document_id)
            .map(PaneId::get),
        panes.iter().map(|pane| pane.id.get()),
    )?;
    let pane = panes.into_iter().find(|pane| pane.id.get() == pane_id)?;
    Some((page.id, pane.id))
}

fn resolved_active_pane_id(
    requested: Option<u64>,
    pane_ids: impl IntoIterator<Item = u64>,
) -> Option<u64> {
    let mut first = None;
    for pane_id in pane_ids {
        first.get_or_insert(pane_id);
        if requested == Some(pane_id) {
            return Some(pane_id);
        }
    }
    first
}

fn compatible_active_viewer(state: ResultsReads<'_>, pane: &Pane) -> Option<ResultViewer> {
    let selected = state.results.session.viewer;
    if super::viewer_is_available(state, selected) {
        return Some(selected);
    }
    ResultViewer::from_viewer_document_id(&pane.viewer_id)
        .filter(|viewer| super::viewer_is_available(state, *viewer))
}

/// Open `document_id` onto its selected page and pane. A pane whose run is
/// gone or changed still opens: the document then names the problem and
/// offers a re-point, and the pane draws no run in its place.
pub(super) fn activate(state: &mut ResultsParts<'_>, document_id: ResultDocumentId) -> bool {
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
    else {
        return false;
    };
    let selected_page_id = state
        .results
        .session
        .persistent_document_page(document_id)
        .filter(|selected| document.pages().iter().any(|page| page.id == *selected))
        .or_else(|| document.pages().first().map(|page| page.id));
    let Some(page) = selected_page_id
        .and_then(|page_id| document.pages().iter().find(|page| page.id == page_id))
    else {
        return false;
    };
    let panes = ordered_page_panes(document.panes(), page);
    let active_pane_id = resolved_active_pane_id(
        state
            .results
            .session
            .persistent_document_pane(document_id)
            .map(PaneId::get),
        panes.iter().map(|pane| pane.id.get()),
    );
    let Some(pane) =
        active_pane_id.and_then(|pane_id| panes.into_iter().find(|pane| pane.id.get() == pane_id))
    else {
        return false;
    };
    let pane = pane.clone();
    // A pane that cannot select its run shows why when it is drawn.
    let _ = select_pane_binding(state, &pane);
    state
        .results
        .session
        .select_persistent_document_pane(document_id, pane.id);
    if let Some(viewer) = ResultViewer::from_viewer_document_id(&pane.viewer_id) {
        super::show_document_viewer(state, viewer);
    }
    true
}

pub fn projection(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
) -> Option<DocumentProjection> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id)?;
    let pages = document
        .pages()
        .iter()
        .cloned()
        .map(|page| PageProjection {
            panes: ordered_page_panes(document.panes(), &page)
                .into_iter()
                .map(|pane| PaneProjection {
                    document_id,
                    pane: pane.clone(),
                    axes: document
                        .axes()
                        .iter()
                        .filter(|axis| axis.pane_id == pane.id)
                        .cloned()
                        .collect(),
                    traces: document
                        .traces()
                        .iter()
                        .filter(|trace| trace.pane_id == pane.id)
                        .cloned()
                        .collect(),
                    cursors: document
                        .cursors()
                        .iter()
                        .filter(|cursor| cursor.pane_id == pane.id)
                        .cloned()
                        .collect(),
                    markers: document
                        .markers()
                        .iter()
                        .filter(|marker| marker.pane_id == pane.id)
                        .cloned()
                        .collect(),
                    measurements: document
                        .measurements()
                        .iter()
                        .filter(|measurement| measurement.pane_id == pane.id)
                        .cloned()
                        .collect(),
                    annotations: document
                        .annotations()
                        .iter()
                        .filter(|annotation| annotation.pane_id == pane.id)
                        .cloned()
                        .collect(),
                })
                .collect(),
            page,
        })
        .collect();
    Some(DocumentProjection { pages })
}

/// Where the pane the reader works in sits on its page, in the reader's
/// words, while a document with more than one pane on that page is shown.
pub fn active_pane_place(state: &ResultsParts<'_>) -> Option<String> {
    let session = &state.results.session;
    let context = session.persistent_pane_context?;
    let pane_id = session
        .persistent_document_pane(context.document_id)
        .unwrap_or(context.pane_id);
    let document = state
        .model
        .workspace
        .content
        .visualization_document(context.document_id)?;
    let pane = document.panes().iter().find(|pane| pane.id == pane_id)?;
    let page = document
        .pages()
        .iter()
        .find(|page| page.id == pane.page_id)?;
    let panes = ordered_page_panes(document.panes(), page);
    let index = panes.iter().position(|candidate| candidate.id == pane_id)?;
    persistent::pane_place(page.layout, index, panes.len())
}

pub fn ordered_page_panes<'a>(panes: &'a [Pane], page: &Page) -> Vec<&'a Pane> {
    let mut panes = panes
        .iter()
        .filter(|pane| pane.page_id == page.id)
        .collect::<Vec<_>>();
    panes.sort_by_key(|pane| (pane.order, placement_rank(pane.placement), pane.id.get()));
    panes
}

const fn placement_rank(placement: PanePlacement) -> u8 {
    match placement {
        PanePlacement::Primary => 0,
        PanePlacement::Below { .. } => 1,
        PanePlacement::RightOf { .. } => 2,
    }
}

fn render_page(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_controller: &mut SimulationController,
    page: &PageProjection,
    active_pane_id: u64,
    active_viewer: Option<ResultViewer>,
) -> Option<u64> {
    if page.page.layout == PageLayout::SinglePane && page.panes.len() != 1 {
        unavailable_surface(
            ui,
            &page.page.title,
            "A single-pane page must contain exactly one pane.",
        );
        return None;
    }

    // Which pane is worked in is marked only where there is a choice of
    // pane.
    let marks_active = page.panes.len() > 1;
    persistent::page(
        ui,
        page.page.layout,
        page.panes.iter().map(|pane| pane.id),
        |ui, index| {
            render_pane(
                ui,
                state,
                run_controller,
                &page.panes[index],
                active_pane_id,
                marks_active,
                active_viewer,
            )
        },
    )
}

fn render_pane(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_controller: &mut SimulationController,
    pane: &PaneProjection,
    active_pane_id: u64,
    marks_active: bool,
    active_viewer: Option<ResultViewer>,
) -> Option<u64> {
    let is_active = pane.id.get() == active_pane_id;
    let viewer = pane_viewer(is_active, active_viewer, &pane.viewer_id);
    persistent::pane_frame(ui, pane.id, marks_active.then_some(is_active), |ui| {
        // A press anywhere in a pane makes it the one worked in: its analysis
        // tag reads in full text, the others' dim, and the inspector's Active
        // pane names its place.
        let rect = ui.max_rect();
        let activated_pane_id = (!is_active
            && persistent::pressed_in(ui, rect)
            && select_pane_context(state, pane).is_ok())
        .then_some(pane.id.get());
        let digits = state
            .model
            .workspace
            .content
            .visualization_document(pane.document_id)
            .map(VisualizationDocument::presentation)
            .unwrap_or_default()
            .significant_digits;
        let missing_signals = missing_signals(pane);
        let readouts = measurement_readouts(ui, state.results_reads(), pane);
        persistent::evidence_bar(
            ui,
            pane.id,
            &missing_signals,
            &readouts,
            &pane.annotations,
            usize::from(digits),
        );
        let viewer_height = ui.available_height().max(1.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), viewer_height),
            Layout::top_down(Align::Min),
            |ui| render_pane_viewer(ui, state, run_controller, pane, viewer),
        );
        pane_menu(ui, state, pane, rect);
        activated_pane_id
    })
}

/// The plotted signals the pane's run does not have.
fn missing_signals(pane: &PaneProjection) -> Vec<&str> {
    let missing = pane.traces.iter().filter(|trace| trace.missing);
    missing.map(|trace| trace.label.as_str()).collect()
}

/// What the pane's kept measurements read on the run it shows, read again
/// only when the view, the data, the zoom or the cursors change.
fn measurement_readouts(
    ui: &Ui,
    state: ResultsReads<'_>,
    pane: &PaneProjection,
) -> Vec<persistent::MeasurementReadout> {
    use std::hash::{Hash, Hasher};
    if pane.measurements.is_empty() {
        return Vec::new();
    }
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id)
    else {
        return Vec::new();
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}", document.revision()).hash(&mut hasher);
    state.model.simulation.view.data_version.hash(&mut hasher);
    super::document_edit::measurement_reading::window_version(state).hash(&mut hasher);
    let version = hasher.finish();
    let id = egui::Id::new(("rspice.results.pane-measurements", pane.id.get()));
    if let Some((held, readouts)) =
        ui.data(|data| data.get_temp::<(u64, Vec<persistent::MeasurementReadout>)>(id))
        && held == version
    {
        return readouts;
    }
    let readouts = read_measurements(state, pane);
    ui.data_mut(|data| data.insert_temp(id, (version, readouts.clone())));
    readouts
}

/// What each of the pane's kept measurements reads on the run it shows.
fn read_measurements(
    state: ResultsReads<'_>,
    pane: &PaneProjection,
) -> Vec<persistent::MeasurementReadout> {
    let document = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id);
    let Some(document) = document.filter(|_| !pane.measurements.is_empty()) else {
        return Vec::new();
    };
    let run = pane
        .binding
        .ok_or_else(|| "The pane shows no dataset.".to_owned())
        .and_then(|binding| resolve_binding(state, binding))
        .map(|(run, _)| &state.model.simulation.retained.runs[run]);
    pane.measurements
        .iter()
        .map(|measurement| {
            let read = run.clone().and_then(|run| {
                super::document_edit::measurement_reading::read_kept(
                    state,
                    document,
                    measurement,
                    run,
                )
            });
            persistent::MeasurementReadout {
                name: measurement.label.clone(),
                family: read.as_ref().ok().and_then(|read| read.family.clone()),
                open: read.as_ref().ok().and_then(|read| read.open.clone()),
                reading: read.map(|read| (read.value, read.unit)),
            }
        })
        .collect()
}

fn pane_viewer(
    is_active: bool,
    active_viewer: Option<ResultViewer>,
    retained_viewer_id: &str,
) -> Option<ResultViewer> {
    if is_active {
        active_viewer
    } else {
        ResultViewer::from_viewer_document_id(retained_viewer_id)
    }
}

/// Carry out what the reader asked of the pane through the menu on the rows
/// of the strips it drew within `rect`, or through the head of the menu of
/// a waveform pane's bar.
fn pane_menu(ui: &Ui, state: &mut ResultsParts<'_>, pane: &PaneProjection, rect: egui::Rect) {
    let menu = super::document_edit::pane_menu(state.results_reads(), pane.document_id, pane.id);
    let chosen = persistent::pane_menu(ui, rect, menu);
    let Some(action) = chosen.or_else(|| state.results.session.pane_menu_choice.take()) else {
        return;
    };
    match action {
        persistent::PaneAction::MoveEarlier => {
            let direction = super::document_edit::PaneMove::Earlier;
            super::document_edit::move_pane(state, pane.document_id, pane.id, direction);
        }
        persistent::PaneAction::MoveLater => {
            let direction = super::document_edit::PaneMove::Later;
            super::document_edit::move_pane(state, pane.document_id, pane.id, direction);
        }
        persistent::PaneAction::ToggleLinkX => {
            super::document_edit::toggle_pane_x_link(state, pane.document_id, pane.id);
        }
        persistent::PaneAction::Remove => {
            super::document_edit::remove_pane(state, pane.document_id, pane.id);
        }
    }
}

fn render_pane_viewer(
    ui: &mut Ui,
    state: &mut ResultsParts<'_>,
    run_controller: &mut SimulationController,
    pane: &PaneProjection,
    viewer: Option<ResultViewer>,
) {
    match place_pane(state, pane, viewer) {
        Ok((viewer, family)) => {
            super::show_persistent_pane_viewer(ui, state, run_controller, viewer, family);
            capture_pane_presentation(state, pane, viewer);
        }
        Err(reason) => unavailable_surface(ui, &pane.title, &reason),
    }
}

/// Read what the pane is bound to and put its presentation in place, for the
/// sheet that draws it and the family slice it shows; or why it draws nothing.
fn place_pane(
    state: &mut ResultsParts<'_>,
    pane: &PaneProjection,
    viewer: Option<ResultViewer>,
) -> Result<(ResultViewer, Option<SourceSampleSelection>), String> {
    select_pane_binding(state, pane)?;
    let viewer = viewer.ok_or_else(|| {
        format!(
            "The pane uses an unknown viewer '{}'. The run's results are unchanged.",
            pane.viewer_id
        )
    })?;
    let definition = viewer_document(&pane.viewer_id)
        .ok_or_else(|| "The pane's viewer is not one of the Results viewers.".to_owned())?;
    if definition.release != ViewerReleaseClass::ReleaseTarget {
        return Err(definition.unavailable_reason().into_owned());
    }
    let viewer = bound_viewer_projection(state.results_reads(), viewer);
    if !super::viewer_is_available(state.results_reads(), viewer) {
        return Err(
            super::viewer_unavailability_reason(state.results_reads(), viewer)
                .unwrap_or("This sheet cannot show the selected analysis.")
                .to_owned(),
        );
    }
    let family = super::document_edit::family::pane_selection(state.results_reads(), pane, viewer)?;
    project_pane_presentation(state, pane, viewer)?;
    Ok((viewer, family))
}

pub fn project_pane_presentation(
    state: &mut ResultsParts<'_>,
    pane: &PaneProjection,
    viewer: ResultViewer,
) -> Result<(), String> {
    // The pane draws over the quick view's drawing state: what the reader
    // did in the quick view is kept in its view first.
    super::working_view::release(state);
    let run = state
        .model
        .simulation
        .active_run()
        .ok_or_else(|| "The pane's retained dataset is not active.".to_owned())?;
    let analysis = state
        .model
        .simulation
        .active_analysis()
        .ok_or_else(|| "The pane's retained analysis is not active.".to_owned())?;
    let analysis_key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    let lanes = lanes::EventNames::of(analysis, None);
    // The pane draws the signals it lists, as it lists them, and no other:
    // a signal the run shows by default but the pane does not list stays off.
    let mut visibility = analysis
        .waveforms
        .iter()
        .map(|waveform| {
            let listed = pane
                .traces
                .iter()
                .find(|trace| trace.signal() == waveform.name)
                .is_some_and(|trace| trace.visible);
            (waveform.name.clone(), waveform.visible, listed)
        })
        .collect::<Vec<_>>();
    // A net the run keeps only as history is plotted while the document
    // lists it, and off until the reader plots it. A pane that lists no lanes
    // yet keeps the reader's choice, so a view saved from the strip keeps the
    // nets on it.
    if let Some(names) = lanes.as_ref() {
        let listed = state
            .model
            .workspace
            .content
            .visualization_document(pane.document_id)
            .and_then(|document| lanes::plotted_history_nets(document, pane.id, names));
        for name in names.history_only() {
            let visible = listed.as_ref().map_or_else(
                || {
                    state.results.session.waveform_visibility(
                        &super::SourceWaveformPresentationKey::new(analysis_key, name),
                        false,
                    )
                },
                |listed| listed.contains(name),
            );
            visibility.push((name.clone(), false, visible));
        }
    }
    state
        .results
        .session
        .enter_persistent_pane(pane.document_id, pane.id, analysis_key);
    state
        .results
        .project_waveform_visibility(analysis_key, visibility);
    state.results.project_waveform_colors(
        analysis_key,
        pane.traces
            .iter()
            .filter_map(|trace| Some((trace.signal().to_owned(), trace.color?))),
    );
    state.results.project_waveform_looks(
        analysis_key,
        pane.traces.iter().map(super::trace_style::look_of),
    );
    // The strips the document arranged the pane's stack into.
    let strips = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id)
        .and_then(|document| document.panes().iter().find(|held| held.id == pane.id))
        .map(|held| held.strips.clone())
        .unwrap_or_default();
    let session = &mut state.results.session;
    if strips.is_empty() {
        session.strip_layouts.remove(&analysis_key);
    } else if session.strip_layouts.get(&analysis_key) != Some(&strips) {
        session.strip_layouts.insert(analysis_key, strips);
    }
    // The expressions this pane keeps are the ones its strip draws.
    if let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id)
        && let Some(analysis_index) = state.model.simulation.view.active_analysis_idx
    {
        let held: Vec<_> = document
            .expression_traces()
            .iter()
            .filter(|trace| trace.pane_id == pane.id)
            .collect();
        let traces = held
            .iter()
            .map(|trace| super::ExprTrace {
                text: trace.text.clone(),
                complex_policy: crate::state::ComplexExpressionPolicy::Rectangular,
                visible: trace.visible,
            })
            .collect();
        let units = held
            .iter()
            .filter_map(|trace| Some((trace.text.clone(), trace.unit.clone()?)))
            .collect();
        state.results.session.project_document_expressions(
            analysis_key,
            analysis_index,
            traces,
            units,
        );
    }
    if let Some(names) = lanes
        && let Some(document) = state
            .model
            .workspace
            .content
            .visualization_document(pane.document_id)
    {
        let session = &mut state.results.session;
        let layout = lanes::projected_layout(
            document,
            pane.id,
            &names,
            session.event_lanes.get(&analysis_key),
        );
        if session.event_lanes.get(&analysis_key) != Some(&layout) {
            session.event_lanes.insert(analysis_key, layout);
        }
    }

    let axis_range = |orientation| {
        pane.axes
            .iter()
            .find(|axis| axis.orientation == orientation)
            .and_then(|axis| axis.range)
            .map(|range| (range.minimum, range.maximum))
    };
    // The pane's X scale is the one its strip draws.
    if let Some(axis) = pane
        .axes
        .iter()
        .find(|axis| axis.orientation == AxisOrientation::Horizontal)
    {
        let scale = if axis.scale == AxisScale::Logarithmic {
            crate::ui::plot::XScale::Log10
        } else {
            crate::ui::plot::XScale::Linear
        };
        state
            .results
            .session
            .project_document_x_scale(analysis_key, scale);
    }
    // So are the strips that plot its axes against a signal.
    if let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id)
    {
        let plots = document
            .xy_plots()
            .iter()
            .filter(|plot| plot.pane_id == pane.id)
            .map(|plot| rspice_results_ui::session::DocumentXyPlot {
                unit: plot.unit.clone(),
                abscissa: plot.abscissa.clone(),
                sweep_range: plot.sweep_range.map(|range| (range.minimum, range.maximum)),
                follow_view: plot.follow_sweep_view,
                log_x: plot.log_abscissa,
            })
            .collect();
        state
            .results
            .session
            .project_document_xy_strips(analysis_key, plots);
    }
    state.results.session.project_persistent_plot_view(
        viewer,
        axis_range(AxisOrientation::Horizontal),
        axis_range(AxisOrientation::VerticalLeft),
    );

    let cursor_position = |label: &str| {
        pane.cursors
            .iter()
            .find(|cursor| cursor.label == label)
            .and_then(|cursor| match cursor.position {
                TypedValue::Real(position) => Some(position),
                _ => None,
            })
    };
    state.results.session.cursors.a = cursor_position("A");
    state.results.session.cursors.b = cursor_position("B");
    state.results.session.cursor_strip = state.model.simulation.view.active_analysis_idx;
    // Retained markers project into their own overlay. They are entities of
    // this document, not quick-view annotations of the dataset, so they carry
    // the document's full-width serial and never enter the project's
    // quick-marker list or its id allocator.
    let mut markers = Vec::with_capacity(pane.markers.len());
    for marker in &pane.markers {
        if let (Some(anchor), TypedValue::Real(x)) = (
            super::marker_curve::anchor(analysis_key, &marker.on),
            &marker.coordinate,
        ) {
            let simulation = &state.model.simulation;
            markers.push(super::DocumentMarker {
                document_id: pane.document_id,
                pane_id: pane.id,
                retained_id: marker.id,
                analysis: analysis_key,
                trace_name: super::marker_curve::name(simulation, analysis_key, &anchor),
                x: *x,
                kind: super::marker_kind_of_retained(marker.kind),
                note: super::marker_note(&marker.label, &anchor.trace.source_name),
                anchor,
            });
            continue;
        }
        // A marker whose trace is hidden or gone has nothing to sit on, and
        // is drawn again with it.
        let trace = pane
            .traces
            .iter()
            .find(|trace| marker.on.trace() == Some(trace.id) && trace.visible);
        let (Some(trace), TypedValue::Real(x)) = (trace, &marker.coordinate) else {
            continue;
        };
        let Some((analysis, anchor)) = super::waves::source_waveform_anchor(state, trace.signal())
        else {
            continue;
        };
        markers.push(super::DocumentMarker {
            document_id: pane.document_id,
            pane_id: pane.id,
            retained_id: marker.id,
            analysis,
            anchor,
            trace_name: trace.label.clone(),
            x: *x,
            kind: super::marker_kind_of_retained(marker.kind),
            note: super::marker_note(&marker.label, &trace.label),
        });
    }
    let drawn = DrawnPanes::One(pane.document_id, pane.id);
    state
        .results
        .session
        .project_document_markers(drawn, markers);
    let traces: Vec<_> = pane.traces.iter().collect();
    let notes = pane
        .annotations
        .iter()
        .filter_map(|annotation| {
            super::notes::document_note(
                (pane.document_id, pane.id, analysis_key),
                annotation,
                &traces,
                |trace| super::waves::source_waveform_anchor(state, trace.signal()),
            )
        })
        .collect();
    state.results.session.project_document_notes(drawn, notes);
    Ok(())
}

/// Retain what the reader changed about this pane's viewport and cursors.
///
/// Markers are deliberately absent: every marker interaction — placement,
/// removal, and the purpose dialog's Apply — transacts against the document at
/// the moment it happens. Diffing them here instead meant a frame that
/// projected one pane and captured another could delete the second pane's
/// markers, and it forced the document's full-width entity serials through a
/// quick-view `u32` to make the two lists comparable at all.
///
/// Only what the reader changed in this pane is written: the pane was
/// projected from the frame's snapshot, and a linked pane drawn earlier in
/// the frame may already have moved this pane's X range or cursors. Writing
/// the stale snapshot back would undo that link. An X range or cursor the
/// reader did change carries every axis or cursor linked with it along.
pub fn capture_pane_presentation(
    state: &mut ResultsParts<'_>,
    pane: &PaneProjection,
    viewer: ResultViewer,
) {
    let view = state.results.session.persistent_plot_view(viewer);
    let cursors = state.results.session.cursors;
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(pane.document_id)
    else {
        return;
    };
    let revision = document.revision();
    let mut edits = Vec::new();
    for (orientation, requested) in [
        (AxisOrientation::Horizontal, view.x),
        (AxisOrientation::VerticalLeft, view.y),
    ] {
        let Some(axis) = document
            .axes()
            .iter()
            .find(|axis| axis.pane_id == pane.id && axis.orientation == orientation)
        else {
            continue;
        };
        let requested =
            requested.and_then(|(minimum, maximum)| AxisRange::new(minimum, maximum).ok());
        let projected = pane
            .axes
            .iter()
            .find(|candidate| candidate.id == axis.id)
            .and_then(|candidate| candidate.range);
        if requested == projected {
            continue;
        }
        if orientation == AxisOrientation::Horizontal {
            edits.extend(super::document_edit::links::x_range_edits(
                document, axis.id, requested,
            ));
        } else if axis.range != requested {
            edits.push(DocumentEdit::SetAxisRange {
                axis_id: axis.id,
                range: requested,
            });
        }
    }
    let position = |cursors: &[Cursor], label: &str| {
        cursors
            .iter()
            .find(|cursor| cursor.pane_id == pane.id && cursor.label == label)
            .and_then(|cursor| match cursor.position {
                TypedValue::Real(position) => Some(position),
                _ => None,
            })
    };
    let desired = |label: &str, requested: Option<f64>| {
        if requested == position(&pane.cursors, label) {
            position(document.cursors(), label)
        } else {
            requested
        }
    };
    let desired = (desired("A", cursors.a), desired("B", cursors.b));
    // A pane without an X axis has nowhere to keep a cursor; its cursors stay
    // the session's, as they always have.
    if desired
        != (
            position(document.cursors(), "A"),
            position(document.cursors(), "B"),
        )
        && let Ok(cursor_edits) =
            super::document_edit::links::cursor_pair_edits(document, pane.id, desired)
    {
        edits.extend(cursor_edits);
    }
    // The lanes as drawn this frame, kept as the document's.
    edits.extend(pane_lane_edits(state, document, pane.id));
    // The strips as the reader arranged them, kept as the document's.
    if let Some(run) = state.model.simulation.active_run()
        && let Some(analysis) = state.model.simulation.active_analysis()
        && let Some(held) = document.panes().iter().find(|held| held.id == pane.id)
    {
        let analysis_key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
        let strips = state
            .results
            .session
            .strip_layouts
            .get(&analysis_key)
            .map_or(&[][..], Vec::as_slice);
        if strips != held.strips.as_slice() {
            edits.push(DocumentEdit::SetPaneStrips {
                pane_id: pane.id,
                strips: strips.to_vec(),
            });
        }
    }
    edits.extend(expression_edits(state, document, pane));
    edits.extend(x_scale_edit(state, document, pane));
    edits.extend(xy_plot_edit(state, document, pane));
    if edits.is_empty() {
        state.end_failure(PANE_VIEW_NOT_KEPT);
        return;
    }
    match super::view_edits::apply(state, pane.document_id, revision, edits) {
        Ok(_) => state.end_failure(PANE_VIEW_NOT_KEPT),
        // This runs every frame, and a refused write is refused again until
        // the reader's change is undone: it is said once while it lasts.
        Err(error) => state.report_lasting_failure(
            PANE_VIEW_NOT_KEPT,
            PANE_VIEW_NOT_KEPT,
            "The document could not keep this pane's view and cursors, so it keeps them as \
             they were."
                .to_owned(),
            error.to_string(),
        ),
    }
}

/// The title a pane's view and cursors that the document did not keep are
/// said under, and the site that meets it.
const PANE_VIEW_NOT_KEPT: &str = "Pane view not kept";

fn pane_lane_edits(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane: PaneId,
) -> Vec<DocumentEdit> {
    let simulation = &state.model.simulation;
    let (Some(run), Some(analysis)) = (simulation.active_run(), simulation.active_analysis())
    else {
        return Vec::new();
    };
    let key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    let session = &state.results.session;
    let Some(layout) = session.event_lanes.get(&key) else {
        return Vec::new();
    };
    let Some(names) = lanes::EventNames::of(analysis, None) else {
        return Vec::new();
    };
    let plotted: Vec<&str> = names
        .history_only()
        .iter()
        .filter(|name| {
            session.waveform_visibility(
                &super::SourceWaveformPresentationKey::new(key, name.as_str()),
                false,
            )
        })
        .map(String::as_str)
        .collect();
    lanes::lane_edits(document, pane, &names, layout, &plotted)
}

/// A browser gesture happens outside the pane's drawing pass. Keep its
/// history-only nets together before the next pass projects the saved order
/// over the session. Ordinary columns already have their own trace edits.
pub(super) fn keep_event_ticks(state: &mut ResultsParts<'_>, key: super::AnalysisPresentationKey) {
    let Some(context) = state
        .results
        .session
        .persistent_pane_context
        .filter(|context| context.analysis == key)
    else {
        return;
    };
    let Some(document) = state
        .model
        .workspace
        .content
        .visualization_document(context.document_id)
    else {
        return;
    };
    let revision = document.revision();
    let edits = pane_lane_edits(state, document, context.pane_id);
    if !edits.is_empty()
        && let Err(error) = super::view_edits::apply(state, context.document_id, revision, edits)
    {
        state.report_failure_with_cause(
            PANE_VIEW_NOT_KEPT,
            "The document could not keep the selected event lanes.",
            &error.to_string(),
        );
    }
}

/// The edit that makes the pane keep the X scale the reader chose for its
/// strip, when it differs from the one it keeps.
fn x_scale_edit(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane: &PaneProjection,
) -> Option<DocumentEdit> {
    let run = state.model.simulation.active_run()?;
    let analysis = state.model.simulation.active_analysis()?;
    let analysis_key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    x_scale_edit_for(state, document, pane.id, analysis_key)
}

/// The edit that makes `pane_id` keep the X scale the reader chose for the
/// strip of `analysis_key`.
pub(super) fn x_scale_edit_for(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane_id: PaneId,
    analysis_key: super::AnalysisPresentationKey,
) -> Option<DocumentEdit> {
    let chosen = state.results.session.x_scales.get(&analysis_key)?;
    let axis = document
        .axes()
        .iter()
        .find(|axis| axis.pane_id == pane_id && axis.orientation == AxisOrientation::Horizontal)?;
    let scale = if *chosen == crate::ui::plot::XScale::Log10 {
        AxisScale::Logarithmic
    } else {
        AxisScale::Linear
    };
    (axis.scale != scale).then_some(DocumentEdit::SetAxisScale {
        axis_id: axis.id,
        scale,
    })
}

/// The plots a document pane keeps for `strips`, in their order.
pub(super) fn xy_plots_of(pane_id: PaneId, strips: &[XyStrip]) -> Vec<XyPlot> {
    strips
        .iter()
        .map(|strip| XyPlot {
            pane_id,
            unit: strip.unit.clone(),
            abscissa: strip.abscissa.clone(),
            sweep_range: strip
                .sweep_range
                .and_then(|(minimum, maximum)| AxisRange::new(minimum, maximum).ok()),
            follow_sweep_view: strip.follow_view,
            log_abscissa: strip.log_x,
        })
        .collect()
}

/// The edit that makes the pane keep the strips its analysis has drawn
/// against a signal, with their spans and in their order, when they differ
/// from what it keeps.
fn xy_plot_edit(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane: &PaneProjection,
) -> Option<DocumentEdit> {
    let (Some(run), Some(analysis)) = (
        state.model.simulation.active_run(),
        state.model.simulation.active_analysis(),
    ) else {
        return None;
    };
    let analysis_key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    xy_plot_edit_for(state, document, pane.id, analysis_key)
}

/// The edit that makes `pane_id` keep the strips drawn against a signal of
/// the analysis `analysis_key`, in their order.
pub(super) fn xy_plot_edit_for(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane_id: PaneId,
    analysis_key: super::AnalysisPresentationKey,
) -> Option<DocumentEdit> {
    let strips: Vec<XyStrip> = state
        .results
        .session
        .xy_strips
        .iter()
        .filter(|strip| strip.analysis == analysis_key)
        .cloned()
        .collect();
    let plots = xy_plots_of(pane_id, &strips);
    let held: Vec<&XyPlot> = document
        .xy_plots()
        .iter()
        .filter(|plot| plot.pane_id == pane_id)
        .collect();
    (held.len() != plots.len() || held.iter().zip(&plots).any(|(held, plot)| *held != plot))
        .then_some(DocumentEdit::SetXyPlots { pane_id, plots })
}

/// The edits that make the pane keep the expressions its strip draws: each
/// as its text, the pane's dataset and the unit the reader declared for it.
fn expression_edits(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane: &PaneProjection,
) -> Vec<DocumentEdit> {
    let (Some(binding), Some(run), Some(analysis)) = (
        pane.binding,
        state.model.simulation.active_run(),
        state.model.simulation.active_analysis(),
    ) else {
        return Vec::new();
    };
    let analysis_key = super::AnalysisPresentationKey::new(run.dataset_id, analysis);
    expression_edits_for(state, document, pane.id, binding.dataset, run, analysis_key)
}

/// The edits that make `pane_id`, reading `dataset`, keep the expressions
/// the strip of `analysis_key` over `run` draws.
pub(super) fn expression_edits_for(
    state: &ResultsParts<'_>,
    document: &VisualizationDocument,
    pane_id: PaneId,
    dataset: crate::product::DatasetBinding,
    run: &SimulationRun,
    analysis_key: super::AnalysisPresentationKey,
) -> Vec<DocumentEdit> {
    let session = &state.results.session;
    let drawn = session
        .analysis_exprs
        .get(&analysis_key)
        .map_or(&[][..], Vec::as_slice);
    let held: Vec<_> = document
        .expression_traces()
        .iter()
        .filter(|trace| trace.pane_id == pane_id)
        .collect();
    let mut edits: Vec<DocumentEdit> = held
        .iter()
        .filter(|trace| !drawn.iter().any(|expr| expr.text == trace.text))
        .map(|trace| DocumentEdit::RemoveExpressionTrace {
            pane_id,
            text: trace.text.clone(),
        })
        .collect();
    for expr in drawn {
        let mut datasets = vec![dataset];
        for read in named_datasets(state.results_reads(), document, run, &expr.text) {
            if !datasets.contains(&read) {
                datasets.push(read);
            }
        }
        let wanted = ExpressionTrace {
            pane_id,
            text: expr.text.clone(),
            datasets,
            unit: session
                .expression_units
                .get(&(analysis_key, expr.text.clone()))
                .cloned(),
            visible: expr.visible,
        };
        if !held.iter().any(|trace| **trace == wanted) {
            edits.push(DocumentEdit::AddExpressionTrace(wanted));
        }
    }
    edits
}

/// The attached datasets `text` reads with `@` over `run`: the pinned
/// baseline and each run it names as `Run 3`, where the document holds
/// them. A run named and not attached is read while it is retained and not
/// kept with the document.
/// Keep `text`, an expression the calculator plotted, in the pane the reader
/// works in on `document_id`, beside the expressions it already keeps.
/// `false` when the pane already keeps it.
/// Why an expression cannot be plotted into `document_id`, known before
/// Plot is pressed: it has no pane to keep it, or the pane reads no run.
pub(super) fn expression_pane_refusal(
    state: ResultsReads<'_>,
    document_id: ResultDocumentId,
) -> Option<String> {
    let Some(projected) = projection(state, document_id) else {
        return Some("The result document is no longer in the project.".to_owned());
    };
    let working_in = state.results.session.persistent_document_pane(document_id);
    let panes = || projected.pages.iter().flat_map(|page| page.panes.iter());
    let Some(pane) = panes()
        .find(|pane| Some(pane.id) == working_in)
        .or_else(|| panes().next())
    else {
        return Some("The result document has no pane to keep the expression.".to_owned());
    };
    pane.binding.is_none().then(|| {
        format!(
            "'{}' reads no run to evaluate the expression on.",
            pane.title
        )
    })
}

pub(super) fn keep_plotted_expression(
    state: &mut ResultsParts<'_>,
    document_id: ResultDocumentId,
    text: &str,
) -> Result<bool, String> {
    let projected = projection(state.results_reads(), document_id)
        .ok_or_else(|| "The result document is no longer in the project.".to_owned())?;
    let working_in = state.results.session.persistent_document_pane(document_id);
    let panes = || projected.pages.iter().flat_map(|page| page.panes.iter());
    let pane = panes()
        .find(|pane| Some(pane.id) == working_in)
        .or_else(|| panes().next())
        .ok_or_else(|| "The result document has no pane to keep the expression.".to_owned())?;
    let binding = pane.binding.ok_or_else(|| {
        format!(
            "'{}' reads no run to evaluate the expression on.",
            pane.title
        )
    })?;
    let run = state
        .model
        .simulation
        .active_run()
        .cloned()
        .ok_or_else(|| {
            "Select a retained result dataset before plotting an expression.".to_owned()
        })?;
    let document = state
        .model
        .workspace
        .content
        .visualization_document(document_id)
        .ok_or_else(|| "The result document is no longer in the project.".to_owned())?;
    if document
        .expression_traces()
        .iter()
        .any(|trace| trace.pane_id == pane.id && trace.text == text)
    {
        return Ok(false);
    }
    let mut datasets = vec![binding.dataset];
    for read in named_datasets(state.results_reads(), document, &run, text) {
        if !datasets.contains(&read) {
            datasets.push(read);
        }
    }
    let edit = DocumentEdit::AddExpressionTrace(ExpressionTrace {
        pane_id: pane.id,
        text: text.to_owned(),
        datasets,
        unit: None,
        visible: true,
    });
    let revision = document.revision();
    super::view_edits::apply(state, document_id, revision, vec![edit])
        .map(|_| true)
        .map_err(|error| error.to_string())
}

fn named_datasets(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    run: &SimulationRun,
    text: &str,
) -> Vec<crate::product::DatasetBinding> {
    let Ok(expr) = crate::analysis::calculator::parser::try_parse(text) else {
        return Vec::new();
    };
    rspice_results::calculator::datasets::named_runs(&expr)
        .into_iter()
        .filter_map(|(_, named)| {
            let dataset_id =
                if named.eq_ignore_ascii_case(rspice_results::calculator::datasets::BASELINE) {
                    super::document_edit::compare::pinned_baseline(state, run.dataset_id)?.dataset
                } else {
                    state
                        .model
                        .simulation
                        .retained
                        .runs
                        .iter()
                        .find(|other| format!("Run {}", other.id).eq_ignore_ascii_case(&named))?
                        .dataset_id
                };
            document
                .datasets()
                .iter()
                .map(|dataset| dataset.binding())
                .find(|binding| binding.dataset_id == dataset_id)
        })
        .collect()
}

fn select_pane_context(state: &mut ResultsParts<'_>, pane: &PaneProjection) -> Result<(), String> {
    select_pane_binding(state, pane)?;
    state
        .results
        .session
        .select_persistent_document_pane(pane.document_id, pane.id);
    if let Some(viewer) = ResultViewer::from_viewer_document_id(&pane.viewer_id) {
        state.results.session.viewer = bound_viewer_projection(state.results_reads(), viewer);
    }
    Ok(())
}

pub(super) fn bound_viewer_projection(
    state: ResultsReads<'_>,
    viewer: ResultViewer,
) -> ResultViewer {
    state
        .model
        .simulation
        .active_analysis()
        .map_or(viewer, |analysis| {
            super::project_viewer_for_analysis(viewer, analysis)
        })
}

/// Bind the global simulation projection to one pane's immutable dataset.
///
/// The run the reader shows waits beneath the document meanwhile. Every pane
/// of every frame runs this path, several times: painting the inactive panes
/// reads their bindings in turn and then the active one's again, and reading
/// what is read already changes nothing.
pub fn select_pane_binding(state: &mut ResultsParts<'_>, pane: &Pane) -> Result<(), String> {
    let binding = pane
        .binding
        .ok_or_else(|| "This result pane is not bound to a run.".to_owned())?;
    let (run_index, analysis_index) = resolve_binding(state.results_reads(), binding)?;
    if !state
        .model
        .simulation
        .read_for_document(run_index, analysis_index)
    {
        return Err("The retained analysis could not be selected.".to_owned());
    }
    Ok(())
}

pub(crate) fn resolve_binding(
    state: ResultsReads<'_>,
    binding: PaneDataBinding,
) -> Result<(usize, usize), String> {
    let run_index = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .position(|run| run.dataset_id == binding.dataset.dataset_id)
        .ok_or_else(|| "The pane's run is no longer in the run history.".to_owned())?;
    let run = &state.model.simulation.retained.runs[run_index];
    if super::retained_dataset_digest(state, run) != binding.dataset.content_digest {
        return Err(
            "The run's results no longer match the ones this pane was bound to.".to_owned(),
        );
    }
    let analysis_index = run
        .analyses
        .iter()
        .position(|analysis| analysis_identity(run, analysis) == binding.analysis_id)
        .ok_or_else(|| "The pane's bound analysis is no longer retained.".to_owned())?;
    Ok((run_index, analysis_index))
}

fn analysis_identity(run: &SimulationRun, analysis: &AnalysisResult) -> AnalysisInstanceId {
    super::AnalysisPresentationKey::new(run.dataset_id, analysis).retained_instance_id()
}

/// Whether the registered persistent renderer can truthfully present this
/// exact retained analysis. Catalog compatibility is intentionally broader:
/// one catalog document can own several specialist modes, while the current
/// native renderer may implement only a subset. Creation must never bind a
/// broader catalog promise to a narrower renderer and silently substitute the
/// resulting presentation.
pub(super) fn renderer_supports_analysis(id: &str, analysis: &AnalysisResult) -> bool {
    if ResultViewer::from_viewer_document_id(id).is_none() {
        return false;
    }
    match id {
        "viewer-waveform" => {
            (analysis.analysis_type.is_time_domain()
                || matches!(
                    analysis.analysis_type,
                    AnalysisType::DcSweep | AnalysisType::Parametric | AnalysisType::Corner
                ))
                && !analysis.waveforms.is_empty()
        }
        // A point of a sweep: its siblings in the run make the table the
        // sheet draws.
        "viewer-sweep" => rspice_results::sweep_table::is_sweep_point(analysis),
        "viewer-bode" => {
            super::bode_analysis_is_renderable(analysis)
                || super::bode::ordinary_noise_spectrum_is_renderable(analysis)
        }
        "viewer-spectrum" => {
            (analysis.analysis_type.is_time_domain() && !analysis.waveforms.is_empty())
                || super::harmonic_balance_analysis_is_renderable(analysis)
        }
        "viewer-phase-noise" => super::phase_noise_analysis_is_renderable(analysis),
        "viewer-s-parameters" => {
            super::view_context::analysis_supports_viewer(ResultViewer::SParameters, analysis)
        }
        "viewer-smith" => super::smith::analysis_is_renderable(analysis),
        "viewer-polar" => {
            super::view_context::analysis_supports_viewer(ResultViewer::Polar, analysis)
        }
        "viewer-mixed-mode-network" => {
            super::view_context::analysis_supports_viewer(ResultViewer::NetworkMatrix, analysis)
        }
        "viewer-scatter" => {
            super::view_context::analysis_supports_viewer(ResultViewer::Scatter, analysis)
        }
        "viewer-box-violin" => {
            super::view_context::analysis_supports_viewer(ResultViewer::BoxViolin, analysis)
        }
        "viewer-table" => {
            !analysis.waveforms.is_empty()
                || super::view_context::analysis_supports_viewer(ResultViewer::Op, analysis)
        }
        "viewer-histogram" => analysis.analysis_type == AnalysisType::MonteCarlo,
        "eye-viewer" => analysis.analysis_type.is_time_domain() && !analysis.waveforms.is_empty(),
        "viewer-pz" => analysis.analysis_type == AnalysisType::PoleZero,
        "viewer-floquet" => super::floquet::analysis_is_renderable(analysis),
        "viewer-contribution" => matches!(
            analysis.analysis_type,
            AnalysisType::Sensitivity | AnalysisType::DcMismatch | AnalysisType::AcMismatch
        ),
        // The scalar payload a DC transfer function keeps; a swept one keeps
        // curves, which Bode draws.
        "viewer-transfer-function" => {
            super::view_context::analysis_supports_viewer(ResultViewer::TransferFunction, analysis)
        }
        "viewer-digital-events" => {
            super::view_context::analysis_supports_viewer(ResultViewer::Events, analysis)
        }
        "viewer-optimization" => {
            super::view_context::analysis_supports_viewer(ResultViewer::Optimization, analysis)
        }
        _ => false,
    }
}

pub(super) mod lanes;
pub(super) mod latest;
pub(crate) mod pane_copy;
pub(crate) mod sources;

#[cfg(test)]
pub(crate) mod tests;
