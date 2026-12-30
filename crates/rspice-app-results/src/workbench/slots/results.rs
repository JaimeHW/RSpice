//! The results feature's dialogs, the dataset export format question, Run
//! details… and the waveform calculator, and the results workspace's
//! session; the result-document forms, the
//! external-result import and the request to open the specification editor.

use crate::workbench::app_state::{Model, PlatformState};
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads};
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::state::WorkbenchSession;

/// What the results feature keeps open between frames.
#[derive(Debug, Clone, Default)]
pub struct ResultsState {
    /// The form "Export dataset…" asks, while it is open. Boxed: the slot
    /// holds it only while the form is open.
    pub dataset_export: Option<Box<crate::workbench::menu_bar::waveform_export::DatasetExportForm>>,
    /// The export being written as it is read, while it is written.
    pub dataset_export_job: Option<crate::workbench::menu_bar::waveform_export::ResultExportJob>,
    /// Run details…: the provenance of one retained run. Boxed: the
    /// manifest it carries would otherwise outgrow the slot's stack budget.
    pub run_details: Option<Box<crate::workbench::docks::RunDetailsDialogState>>,

    /// Clear result history…, while it asks what to delete.
    pub clear_history: Option<crate::workbench::results::clear_history::ClearHistoryDialog>,

    /// `simulation.data_version` at the last time the Results view was shown;
    /// drives the "new results" badge on the Results tab.
    pub results_seen_version: u64,
    /// Results workspace state (viewer, cursors, plot caches). Boxed: its per-run caches would
    /// otherwise outgrow the slot's stack budget.
    pub results: Box<crate::workbench::documents::result_document::ResultsState>,

    /// Runtime-only draft for the project-owned result-document transaction.
    pub create_result_document: rspice_results_ui::create_document::CreateResultDocumentDialogState,
    /// Runtime-only draft of the form open over a project result document.
    pub result_document_dialog: Option<rspice_results_ui::document_dialogs::ResultDocumentDialog>,
    /// Runtime-only external-result draft. Retained history changes only when
    /// this transaction explicitly commits.
    pub result_import:
        crate::workbench::documents::result_document::import::ResultImportDialogState,
    /// Calculator panel state
    pub calculator_panel: crate::workbench::app_state::session::calculator::CalculatorPanel,
    /// Specialized analysis viewer state grouped by analysis workspace.
    /// Boxed: six viewers' state and their caches.
    pub analysis: Box<crate::workbench::app_state::viewer_capabilities::AnalysisWorkspaceState>,
}

impl ResultsState {
    /// What the results workspace's predicates read: this slot's viewer
    /// state, the model and the session.
    pub fn reads<'a>(
        &'a self,
        model: &'a Model,
        workbench: &'a WorkbenchSession,
    ) -> ResultsReads<'a> {
        ResultsReads {
            results: &self.results,
            analysis: &self.analysis,
            model,
            workbench,
        }
    }

    /// What the results workspace's commands write: this slot's viewer state
    /// and drafts, the model, the session, the platform state, and the run
    /// preflight, beside the application's command registry.
    pub fn parts<'a>(
        &'a mut self,
        model: &'a mut Model,
        workbench: &'a mut WorkbenchSession,
        platform: &'a PlatformState,
        preflight: &'a mut rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState,
        commands: &'static Registry,
    ) -> ResultsParts<'a> {
        self.parts_and_run_details(model, workbench, platform, preflight, commands)
            .0
    }

    /// The results workspace's parts, and beside them Run details…, which the
    /// data browser opens on a retained run.
    pub(crate) fn parts_and_run_details<'a>(
        &'a mut self,
        model: &'a mut Model,
        workbench: &'a mut WorkbenchSession,
        platform: &'a PlatformState,
        preflight: &'a mut rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState,
        commands: &'static Registry,
    ) -> (
        ResultsParts<'a>,
        &'a mut Option<Box<crate::workbench::docks::RunDetailsDialogState>>,
    ) {
        let parts = ResultsParts {
            results: &mut self.results,
            analysis: &mut self.analysis,
            result_document_dialog: &mut self.result_document_dialog,
            create_result_document: &mut self.create_result_document,
            result_import: &mut self.result_import,
            dataset_export: &mut self.dataset_export,
            dataset_export_job: &mut self.dataset_export_job,
            clear_history: &mut self.clear_history,
            calculator: &mut self.calculator_panel,
            model,
            workbench,
            platform,
            preflight,
            commands,
            run_plan: crate::workbench::framework::command_registry::CommandAvailability::Hidden,
        };
        (parts, &mut self.run_details)
    }

    /// The results frame hook. How AC traces are drawn has no control but
    /// Preferences, so the viewer takes it from there on every frame and never
    /// drifts from the page.
    pub fn follow_preferences(
        &mut self,
        preferences: &crate::workbench::preferences::UserPreferences,
    ) {
        self.results.session.ac_display = preferences.ac_display();
    }

    /// Start the session's waveform viewer from Results ▸ Waveform defaults:
    /// wrapped or unwrapped phase, and the minor grid. Its own toggles change
    /// both afterwards.
    pub fn start_waveform_viewer_session(
        &mut self,
        preferences: &crate::workbench::preferences::UserPreferences,
    ) {
        self.results.session.phase_continuous = preferences.unwrapped_phase();
        self.start_waveform_view_from_preferences(preferences);
    }

    /// Give a cleared waveform view the minor grid Results ▸ Waveform
    /// defaults asks for; clearing alone would always start it without.
    pub(crate) fn start_waveform_view_from_preferences(
        &mut self,
        preferences: &crate::workbench::preferences::UserPreferences,
    ) {
        self.results.session.show_minor_grid =
            preferences.toggle(crate::workbench::TogglePreference::WaveMinorGrid);
    }

    /// Open the operating point's viewer on `device`, as the schematic's hop
    /// to a device's operating point asks.
    pub fn show_operating_point(&mut self, device: String) {
        let session = &mut self.results.session;
        session.op_filter = device;
        session.viewer = crate::workbench::ResultViewer::Op;
    }

    /// Select `trace`, the trace a probe on the schematic picked.
    pub fn select_probed_trace(
        &mut self,
        trace: rspice_results_ui::selection::SelectedResultTrace,
    ) {
        self.results.session.selected_trace = Some(trace);
    }

    /// The results feature's part of replacing the design the session
    /// executes against: nothing seen, viewed or routed to under the previous
    /// design survives it.
    pub fn clear_design_scoped(
        &mut self,
        preferences: &crate::workbench::preferences::UserPreferences,
    ) {
        self.results_seen_version = 0;
        self.results.clear_design_scoped_state();
        self.start_waveform_view_from_preferences(preferences);
    }

    /// The results feature's part of replacing the project: its
    /// project-owned presentation goes as well.
    pub fn clear_project_scoped(
        &mut self,
        preferences: &crate::workbench::preferences::UserPreferences,
    ) {
        self.results.clear_project_scoped_state();
        self.start_waveform_view_from_preferences(preferences);
    }
}

/// Each report applies over the results workspace's parts, as the
/// application state's own sink applies it.
impl crate::workbench::framework::ports::RunEventPort for ResultsState {
    fn apply_run_event(
        &mut self,
        event: crate::state::RunEvent,
        model: &mut Model,
        workbench: &mut WorkbenchSession,
        platform: &PlatformState,
        preflight: &mut rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState,
        commands: &'static Registry,
    ) {
        use crate::state::RunEventSink;
        self.parts(model, workbench, platform, preflight, commands)
            .apply_run_event(event);
    }
}

impl crate::workbench::framework::ports::ResultsPort for ResultsState {
    fn result_viewer(&self) -> rspice_results::result_presentation::ResultViewer {
        self.results.session.viewer
    }

    fn analysis_evidence_is_valid(
        &self,
        model: &crate::workbench::app_state::Model,
        dataset_id: crate::product::DatasetId,
        analysis: &crate::state::AnalysisResult,
    ) -> bool {
        crate::workbench::documents::result_document::retained_evidence_is_valid_over(
            &self.results,
            model,
            rspice_results::result_presentation::AnalysisPresentationKey::new(dataset_id, analysis),
        )
    }

    fn histogram_selection(&self) -> Option<&str> {
        self.analysis.histogram_state.selected.as_deref()
    }

    fn persistent_document_pane(
        &self,
        document: rspice_vocabulary::product::ResultDocumentId,
    ) -> Option<rspice_results::visualization_document::PaneId> {
        self.results.session.persistent_document_pane(document)
    }

    fn persistent_document_page(
        &self,
        document: rspice_vocabulary::product::ResultDocumentId,
    ) -> Option<rspice_results::visualization_document::PageId> {
        self.results.session.persistent_document_page(document)
    }

    fn plot_view(
        &self,
        viewer: rspice_results::result_presentation::ResultViewer,
        index: usize,
    ) -> rspice_results_ui::presentation::PlotView {
        self.results.session.plot_view(viewer, index)
    }

    fn analysis_plot_view_pane(
        &self,
        viewer: rspice_results::result_presentation::ResultViewer,
        analysis: rspice_results::result_presentation::AnalysisPresentationKey,
        pane: usize,
    ) -> rspice_results_ui::presentation::PlotView {
        self.results
            .session
            .analysis_plot_view_pane(viewer, analysis, pane)
    }

    fn waveform_visibility(
        &self,
        key: &rspice_results::result_presentation::SourceWaveformPresentationKey,
        dataset_default: bool,
    ) -> bool {
        self.results
            .session
            .waveform_visibility(key, dataset_default)
    }

    fn drawn_signals<'a>(
        &'a self,
        dataset: crate::product::DatasetId,
        analysis: &'a crate::state::AnalysisResult,
    ) -> Box<dyn Iterator<Item = (usize, &'a crate::state::RetainedTrace)> + 'a> {
        use rspice_results::result_presentation::{AnalysisPresentationKey, ResultViewer};
        let session = &self.results.session;
        let signals = analysis.waveforms.iter().enumerate();
        match session.viewer {
            // The sheet draws every phase noise the analysis has.
            ResultViewer::PhaseNoise => Box::new(signals),
            ResultViewer::Polar => {
                let drawn = rspice_results_ui::polar::drawn_signals(analysis, &session.polar);
                Box::new(signals.filter(move |(at, _)| drawn.contains(at)))
            }
            _ => {
                let key = AnalysisPresentationKey::new(dataset, analysis);
                Box::new(signals.filter(move |(_, signal)| session.is_ticked(key, signal)))
            }
        }
    }

    fn drawn_strips(
        &self,
        model: &crate::workbench::app_state::Model,
        workbench: &crate::workbench::state::WorkbenchSession,
    ) -> Result<Vec<rspice_results::drawn_strip::DrawnStrip>, String> {
        crate::workbench::documents::result_document::drawn_strips(self.reads(model, workbench))
    }

    fn plots_an_expression(
        &self,
        analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    ) -> bool {
        self.results
            .session
            .analysis_exprs
            .get(&analysis)
            .is_some_and(|expressions| expressions.iter().any(|expression| expression.visible))
    }

    fn strip_markers(
        &self,
        analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    ) -> Vec<rspice_results_ui::session::MarkerView<'_>> {
        self.results.session.strip_markers(analysis).collect()
    }

    fn selected_trace(
        &self,
        model: &crate::workbench::app_state::Model,
    ) -> Option<&rspice_results_ui::selection::SelectedResultTrace> {
        self.results.valid_selected_trace(&model.simulation)
    }

    fn cursors(&self) -> rspice_ui_kit::plot::CursorPair {
        self.results.session.cursors
    }

    fn plotted_traces(&self) -> Vec<(String, egui::Color32)> {
        self.results.plotted_traces()
    }

    fn pointed_trace(&self) -> Option<&str> {
        let pointer = self.results.session.plot_pointer.as_ref()?;
        Some(pointer.trace.as_ref()?.trace.source_name.as_str())
    }

    fn fft_settings(&self) -> &rspice_results_ui::fft::FftState {
        &self.analysis.fft_state
    }

    fn sheet_print(
        &self,
        model: &crate::workbench::app_state::Model,
        workbench: &crate::workbench::state::WorkbenchSession,
    ) -> rspice_results_ui::table::SheetPrint {
        self.reads(model, workbench).sheet_print()
    }

    fn sheet_table_is_printable(&self, model: &crate::workbench::app_state::Model) -> bool {
        self.results.sheet_table_is_printable(&model.simulation)
    }

    fn smith_sheet(&self) -> Option<&rspice_results_ui::smith_chart::SmithSheetState> {
        Some(&self.results.session.smith)
    }

    fn histogram_settings(&self) -> &rspice_results_ui::histogram::HistogramState {
        &self.analysis.histogram_state
    }

    fn viewer_reading(
        &self,
        model: &crate::workbench::app_state::Model,
    ) -> crate::simulation::ViewerReading {
        self.analysis.viewer_reading(&self.results, model)
    }

    fn fft_input_options(&self) -> rspice_results_ui::fft::FftInputOptions {
        self.analysis.fft_input_options()
    }

    fn eye_timebase_for(
        &self,
        owner: crate::state::SpecializedViewerCacheProvenance,
    ) -> rspice_results_ui::eye_diagram::EyeTimebase {
        self.results.eye_timebase_for(owner)
    }

    fn eye_fold_for(
        &self,
        owner: crate::state::SpecializedViewerCacheProvenance,
    ) -> rspice_results_ui::eye_diagram::EyeFold {
        self.results.eye_fold_for(owner)
    }

    fn displayed_dataset_view(
        &self,
        model: &crate::workbench::app_state::Model,
        workbench: &crate::workbench::state::WorkbenchSession,
    ) -> Option<crate::workbench::framework::ports::DisplayedDatasetView> {
        use crate::workbench::documents::result_document::view_context::{
            ResultViewOwner, resolve_displayed_result_view,
        };
        let reads = crate::workbench::documents::result_document::ResultsReads {
            results: &self.results,
            analysis: &self.analysis,
            model,
            workbench,
        };
        let displayed = resolve_displayed_result_view(reads).ok()?;
        if displayed.owner != ResultViewOwner::Dataset {
            return None;
        }
        displayed.run(reads)?;
        Some(crate::workbench::framework::ports::DisplayedDatasetView {
            run_index: displayed.run_index,
            viewer: displayed.viewer,
            primary_analysis_index: displayed.primary_analysis_index,
        })
    }

    fn captured_viewport(
        &self,
        analysis: rspice_results::result_presentation::AnalysisPresentationKey,
    ) -> Option<crate::workbench::framework::ports::CapturedViewport> {
        crate::workbench::documents::result_document::captured_viewport(self, analysis)
    }

    fn saved_presentation(
        &self,
    ) -> &dyn rspice_app_services::workbench::lifecycle::project_lifecycle::KeptInResultsSource
    {
        &*self.results
    }

    fn open_sheets(&self, model: Model) -> Option<rspice_results_ui::sheet_view::OpenSheets> {
        use crate::workbench::documents::result_document::OffscreenResults;
        let session = self.results.session.clone();
        Some(Box::new(move || {
            Box::new(OffscreenResults::new(session.clone(), model.clone()))
        }))
    }

    fn pane_sheets(
        &self,
        model: &crate::workbench::app_state::Model,
        workbench: &crate::workbench::state::WorkbenchSession,
    ) -> Option<Box<dyn crate::workbench::framework::ports::PaneSheets>> {
        use crate::workbench::documents::result_document::persistent_document::pane_copy::PaneCopy;
        Some(Box::new(PaneCopy::new(self, model, workbench)))
    }

    fn frozen(&self) -> Box<dyn crate::workbench::framework::ports::ResultsPeer> {
        Box::new(self.clone())
    }
}
