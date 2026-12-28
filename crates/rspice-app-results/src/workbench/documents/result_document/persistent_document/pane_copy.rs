//! The panes of a result document shown one after another on a copy of the
//! workspace, so a page of each is taken from the sheet that draws it and the
//! workspace on screen is left as it is.

use std::sync::LazyLock;

use rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState;
use rspice_results::visualization_document::PaneId;
use rspice_results_ui::chrome::persistent::printed_statements;

use super::*;
use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::framework::ports::{DisplayedDatasetView, PaneSheets, ResultsPort};
use crate::workbench::slots::results::ResultsState;
use crate::workbench::state::WorkbenchSession;

/// A page takes no keys, so the copy answers to no command.
static NO_COMMANDS: LazyLock<Registry> = LazyLock::new(|| Registry::new(&[], Vec::new()));

pub(crate) struct PaneCopy {
    model: Model,
    workbench: WorkbenchSession,
    results: ResultsState,
    /// The sheet the reader has open on the pane they work in, which may be
    /// another than its document names.
    working_in: Option<(ResultDocumentId, PaneId, ResultViewer)>,
    shown: Option<PaneProjection>,
}

impl PaneCopy {
    pub(crate) fn new(results: &ResultsState, model: &Model, workbench: &WorkbenchSession) -> Self {
        let session = &results.results.session;
        let working_in = session.persistent_pane_context.and_then(|context| {
            let pane = session.persistent_document_pane(context.document_id)?;
            Some((context.document_id, pane, session.viewer))
        });
        Self {
            model: model.clone(),
            workbench: workbench.clone(),
            results: results.clone(),
            working_in,
            shown: None,
        }
    }
}

impl PaneSheets for PaneCopy {
    fn show(
        &mut self,
        document: ResultDocumentId,
        pane: PaneId,
    ) -> Result<DisplayedDatasetView, String> {
        self.shown = None;
        let working_viewer = self
            .working_in
            .filter(|(held, working, _)| *held == document && *working == pane)
            .map(|(_, _, viewer)| viewer);
        let (platform, mut preflight) = (PlatformState::default(), PreflightDialogState::default());
        let mut state = self.results.parts(
            &mut self.model,
            &mut self.workbench,
            &platform,
            &mut preflight,
            &NO_COMMANDS,
        );
        let mut panes = projection(state.results_reads(), document)
            .into_iter()
            .flat_map(|document| document.pages)
            .flat_map(|page| page.panes);
        let pane = panes
            .find(|held| held.pane.id == pane)
            .ok_or_else(|| "The pane is no longer in its document.".to_owned())?;
        let session = &mut state.results.session;
        session.document_presentation = state
            .model
            .workspace
            .content
            .visualization_document(document)
            .map(VisualizationDocument::presentation);
        session.select_persistent_document_page(document, pane.pane.page_id);
        session.select_persistent_document_pane(document, pane.pane.id);
        select_pane_binding(&mut state, &pane)?;
        let viewer = working_viewer
            .filter(|viewer| super::super::viewer_is_available(state.results_reads(), *viewer))
            .or_else(|| ResultViewer::from_viewer_document_id(&pane.viewer_id));
        let (viewer, family) = place_pane(&mut state, &pane, viewer)?;
        super::super::put_on_sheet(&mut state, viewer, family);
        if viewer == ResultViewer::Table {
            super::super::table::prepare_print(&mut state);
        }
        let analysis = state.model.simulation.view.active_analysis_idx;
        let run_index = state
            .model
            .simulation
            .active_run_index()
            .ok_or_else(|| "The pane's run is no longer in the run history.".to_owned())?;
        self.shown = Some(pane);
        Ok(DisplayedDatasetView {
            run_index,
            viewer,
            primary_analysis_index: analysis,
        })
    }

    fn model(&self) -> &Model {
        &self.model
    }

    fn workbench(&self) -> &WorkbenchSession {
        &self.workbench
    }

    fn results(&self) -> &dyn ResultsPort {
        &self.results
    }

    fn statements(&self) -> Vec<String> {
        let Some(pane) = &self.shown else {
            return Vec::new();
        };
        let reads = self.results.reads(&self.model, &self.workbench);
        let digits = self
            .model
            .workspace
            .content
            .visualization_document(pane.document_id)
            .map(VisualizationDocument::presentation)
            .unwrap_or_default()
            .significant_digits;
        printed_statements(
            &missing_signals(pane),
            &read_measurements(reads, pane),
            usize::from(digits),
        )
    }
}
