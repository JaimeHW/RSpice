//! Reads a sheet as its window draws it, for a feature that writes results
//! out. It works on its own copy of the project and the results workspace,
//! so what the reader has open stays as it is, and it can run off the UI
//! thread.

use rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState;
use rspice_app_services::workbench::slots::platform::PlatformState;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_results_ui::sheet_view::{SheetReader, SheetRequest, SheetView};
use std::sync::{Arc, LazyLock};

use super::{ResultsParts, persistent_document};
use crate::state::ResultViewer;
use crate::ui::tokens::Tokens;
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::slots::ResultsState;
use crate::workbench::state::WorkbenchSession;

static NO_COMMANDS: LazyLock<Registry> = LazyLock::new(|| Registry::new(&[], Vec::new()));

/// The results workspace of one project, without a window.
pub struct OffscreenResults {
    model: Model,
    results: Box<ResultsState>,
    workbench: Box<WorkbenchSession>,
    platform: PlatformState,
    preflight: PreflightDialogState,
}

impl OffscreenResults {
    /// The results of `model` as `shown` has them set up.
    #[must_use]
    pub fn new(shown: &ResultsState, model: Model) -> Self {
        let mut results = Box::<ResultsState>::default();
        results.results.session = shown.results.session.clone();
        results.results.evaluates_in_place = true;
        Self {
            model,
            results,
            workbench: Box::default(),
            platform: PlatformState::default(),
            preflight: PreflightDialogState::default(),
        }
    }

    fn parts(&mut self) -> ResultsParts<'_> {
        self.results.parts(
            &mut self.model,
            &mut self.workbench,
            &self.platform,
            &mut self.preflight,
            &NO_COMMANDS,
        )
    }

    /// Draws the working view of the run over the session, as a frame of the
    /// quick view does.
    fn show_sheet(
        &mut self,
        dataset: crate::product::DatasetId,
        analysis: usize,
        viewer: ResultViewer,
    ) -> Result<ResultViewer, String> {
        let run = self
            .model
            .simulation
            .retained
            .runs
            .iter()
            .position(|run| run.dataset_id == dataset)
            .ok_or("The run is no longer kept.")?;
        if !self.model.simulation.select_run_analysis(run, analysis) {
            return Err("The run no longer holds this analysis.".to_owned());
        }
        let mut parts = self.parts();
        parts.results.session.leave_persistent_document();
        super::prepare_viewer_state(&mut parts);
        super::working_view::sync(&mut parts);
        super::working_view::settle(&mut parts);
        Ok(viewer)
    }

    /// Draws a saved pane over the session, as a frame of its document does.
    fn show_pane(
        &mut self,
        document: crate::product::ResultDocumentId,
        pane: crate::results::visualization_document::PaneId,
    ) -> Result<ResultViewer, String> {
        let mut parts = self.parts();
        let pane = persistent_document::projection(parts.results_reads(), document)
            .into_iter()
            .flat_map(|document| document.pages)
            .flat_map(|page| page.panes)
            .find(|projected| projected.pane.id == pane)
            .ok_or("The document no longer has this pane.")?;
        persistent_document::select_pane_binding(&mut parts, &pane)?;
        let viewer = ResultViewer::from_viewer_document_id(&pane.viewer_id)
            .ok_or("The pane's viewer is not one of the result viewers.")?;
        let viewer = persistent_document::bound_viewer_projection(parts.results_reads(), viewer);
        let family =
            super::document_edit::family::pane_selection(parts.results_reads(), &pane, viewer)?;
        persistent_document::project_pane_presentation(&mut parts, &pane, viewer)?;
        parts.results.set_sample_selection(family);
        super::prepare_viewer_state(&mut parts);
        Ok(viewer)
    }
}

impl SheetReader for OffscreenResults {
    fn read(&mut self, request: SheetRequest) -> Result<SheetView, String> {
        let viewer = match request {
            SheetRequest::Sheet {
                dataset,
                analysis,
                viewer,
            } => self.show_sheet(dataset, analysis, viewer)?,
            SheetRequest::Pane { document, pane } => self.show_pane(document, pane)?,
        };
        let mut parts = self.parts();
        let simulation = &parts.model.simulation;
        let dataset = simulation
            .active_run()
            .map(|run| run.dataset_id)
            .ok_or("No run is shown.")?;
        let shown = simulation
            .active_analysis()
            .ok_or("The run holds no analysis to show.")?;
        let viewer = super::project_viewer_for_analysis(viewer, shown);
        let analysis = simulation.view.active_analysis_idx.unwrap_or(0);
        parts.results.session.viewer = viewer;
        if !super::viewer_is_available(parts.results_reads(), viewer) {
            return Err(
                super::viewer_unavailability_reason(parts.results_reads(), viewer)
                    .unwrap_or("This sheet cannot show the analysis.")
                    .to_owned(),
            );
        }
        // The page stores the colours of the dark theme.
        let tokens = Tokens::default();
        let mut models = Arc::default();
        let mut expressions = Vec::new();
        if rspice_results::result_presentation::viewer_uses_wave_stack(viewer) {
            (models, expressions) = super::waves::read_strips(&mut parts, analysis, &tokens);
        }
        Ok(SheetView {
            viewer,
            dataset,
            analysis,
            session: Box::new(parts.results.session.clone()),
            models,
            expressions,
        })
    }
}
