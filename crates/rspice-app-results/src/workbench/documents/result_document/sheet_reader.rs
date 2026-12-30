//! Reads a sheet as its window draws it, for a feature that writes results
//! out. It works on its own copy of the project and the results workspace,
//! so what the reader has open stays as it is, and it can run off the UI
//! thread.

use rspice_app_runs::workbench::app_state::run_preflight::PreflightDialogState;
use rspice_app_services::workbench::slots::platform::PlatformState;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_results::waveform::HeldColumn;
use rspice_results_ui::session::ResultViewerState;
use rspice_results_ui::sheet_view::{SheetContent, SheetReader, SheetRequest, SheetView};
use std::sync::LazyLock;

use super::{ResultViewer, ResultsParts, SheetContext, persistent_document};
use crate::simulation::SimulationController;
use crate::simulation::controller::transient_post::DerivedViewKind;
use crate::ui::tokens::Tokens;
use crate::workbench::framework::command_registry::Registry;
use crate::workbench::slots::ResultsState;
use crate::workbench::state::WorkbenchSession;

static NO_COMMANDS: LazyLock<Registry> = LazyLock::new(|| Registry::new(&[], Vec::new()));

/// The results workspace of one project, without a window.
pub(crate) struct OffscreenResults {
    model: Model,
    results: Box<ResultsState>,
    workbench: Box<WorkbenchSession>,
    platform: PlatformState,
    preflight: PreflightDialogState,
}

impl OffscreenResults {
    /// The results of `model` as `session` has them set up.
    #[must_use]
    pub fn new(session: ResultViewerState, mut model: Model) -> Self {
        let mut results = Box::<ResultsState>::default();
        results.results.session = session;
        results.results.evaluates_in_place = true;
        // A sheet laid over others is read alone: each run is its own.
        model.simulation.view.overlay_dataset_ids.clear();
        model.simulation.view.overlaid_signals = Default::default();
        model.simulation.view.overlay_previous = 0;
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
        let _held = self.hold_columns(viewer)?;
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
            .find(|projected| projected.id == pane)
            .ok_or("The document no longer has this pane.")?;
        persistent_document::select_pane_binding(&mut parts, &pane)?;
        let viewer = ResultViewer::from_viewer_document_id(&pane.viewer_id)
            .ok_or("The pane's viewer is not one of the result viewers.")?;
        let viewer = persistent_document::bound_viewer_projection(parts.results_reads(), viewer);
        let family =
            super::document_edit::family::pane_selection(parts.results_reads(), &pane, viewer)?;
        persistent_document::project_pane_presentation(&mut parts, &pane, viewer)?;
        parts.results.set_sample_selection(family);
        let _held = self.hold_columns(viewer)?;
        super::prepare_viewer_state(&mut self.parts());
        Ok(viewer)
    }

    /// Reads into memory the columns of a sheet that works on whole ones, and
    /// keeps them there while the guards live. The window waits for them over
    /// some frames; there is no next frame here.
    fn hold_columns(&self, viewer: ResultViewer) -> Result<Vec<HeldColumn>, String> {
        let whole = matches!(
            viewer,
            ResultViewer::HarmonicBalance
                | ResultViewer::PhaseNoise
                | ResultViewer::Nyquist
                | ResultViewer::Smith
                | ResultViewer::Polar
                | ResultViewer::Sweep
                | ResultViewer::NetworkMatrix
        );
        let analyses = self
            .model
            .simulation
            .active_run()
            .filter(|_| whole)
            .map(|run| run.analyses.as_slice())
            .unwrap_or_default();
        // A family's table reads its members, and phase noise the other
        // analyses of its kind.
        let shown = self.model.simulation.view.active_analysis_idx;
        let wide = matches!(viewer, ResultViewer::Sweep | ResultViewer::PhaseNoise);
        analyses
            .iter()
            .enumerate()
            .filter(|(index, _)| wide || Some(*index) == shown)
            .flat_map(|(_, analysis)| &analysis.waveforms)
            .flat_map(|waveform| {
                let complex = waveform.complex.iter();
                [&waveform.x, &waveform.y]
                    .into_iter()
                    .chain(complex.flat_map(|complex| [&complex.real, &complex.imag]))
            })
            .map(|column| column.fetch_whole_waiting())
            .collect()
    }

    /// The model `viewer`'s window draws.
    fn content(&mut self, viewer: ResultViewer, analysis: usize) -> Result<SheetContent, String> {
        // The page stores the colours of the dark theme.
        let tokens = Tokens::default();
        let _held = self.hold_columns(viewer)?;
        let mut parts = self.parts();
        let empty = || "The sheet has nothing to draw.".to_owned();
        Ok(match viewer {
            ResultViewer::Fft => {
                super::fft::adopt_kept_settings(&mut parts);
                super::fft::follow_plotted(&mut parts);
                parts.analysis.fft_state.clear();
                SimulationController::prepare_transient_view_here(&mut parts, DerivedViewKind::Fft);
                let state = parts.analysis.fft_state.clone();
                if state.data.is_none() {
                    return Err(state
                        .last_error
                        .map_or_else(empty, |error| error.to_string()));
                }
                SheetContent::Spectrum(Box::new(state))
            }
            ResultViewer::Eye => {
                super::eye::adopt_settings(&mut parts);
                SimulationController::prepare_transient_view_here(
                    &mut parts,
                    DerivedViewKind::EyeDiagram,
                );
                super::eye::adopt_settings(&mut parts);
                if parts.analysis.eye_diagram_state.trace_count() == 0 {
                    return Err(
                        super::eye::unavailable_hint(parts.results_reads()).unwrap_or_else(empty)
                    );
                }
                let reads = parts.results_reads();
                let fold = (reads.model)
                    .active_specialized_viewer_cache_provenance()
                    .map(|owner| reads.results.eye_fold_for(owner));
                SheetContent::Eye(
                    Box::new(reads.analysis.eye_diagram_state.clone()),
                    super::eye::folded_signal(reads),
                    fold.and_then(|fold| fold.clock).map(|clock| clock.signal),
                )
            }
            ResultViewer::HarmonicBalance => {
                let reads = parts.results_reads();
                let model =
                    super::harmonic_balance::build_model(reads, &tokens).ok_or_else(empty)?;
                let (_, settings) = super::harmonic_balance::kept_settings(reads);
                SheetContent::Coefficients(Box::new(model), settings)
            }
            ResultViewer::PhaseNoise => {
                let (curves, settings) =
                    super::phase_noise::curves(parts.results_reads()).ok_or_else(empty)?;
                SheetContent::PhaseNoise(curves, settings)
            }
            ResultViewer::Hist => {
                SheetContent::Histogram(Box::new(super::hist::drawn(&mut parts)?))
            }
            ResultViewer::Scatter | ResultViewer::BoxViolin => {
                let plan = super::population::plan(&mut SheetContext::of(&mut parts));
                let plan = plan.ok_or_else(empty)?;
                SheetContent::Population(std::sync::Arc::new((**plan).clone()))
            }
            ResultViewer::Nyquist => {
                let (drawn, stability) = super::nyquist::drawn(&mut parts)?;
                SheetContent::Nyquist(drawn, stability)
            }
            ResultViewer::Smith => SheetContent::Loci(super::smith::drawn(&mut parts)),
            ResultViewer::Polar => {
                SheetContent::Loci(super::polar::drawn(&mut SheetContext::of(&mut parts)))
            }
            ResultViewer::PoleZero => SheetContent::PoleZero(
                super::pz::active_data(parts.results_reads()).ok_or_else(empty)?,
            ),
            ResultViewer::Floquet => SheetContent::Floquet(
                super::floquet::data(parts.results_reads()).ok_or_else(empty)?,
            ),
            ResultViewer::Sweep => {
                let (table, values) =
                    super::sweep::drawn(&mut SheetContext::of(&mut parts)).ok_or_else(empty)?;
                SheetContent::Sweep(Box::new(table), values)
            }
            // The table lists the samples of the strips.
            ResultViewer::Table | ResultViewer::SParameters => {
                strips(&mut parts, analysis, &tokens)
            }
            viewer if rspice_results::result_presentation::viewer_uses_wave_stack(viewer) => {
                strips(&mut parts, analysis, &tokens)
            }
            ResultViewer::NetworkMatrix => {
                super::network_matrix::settle(&mut SheetContext::of(&mut parts));
                SheetContent::Listed
            }
            _ => SheetContent::Listed,
        })
    }
}

fn strips(parts: &mut ResultsParts<'_>, analysis: usize, tokens: &Tokens) -> SheetContent {
    if parts.results.session.viewer == ResultViewer::SParameters {
        super::s_parameters::untick_noise_columns(parts);
    }
    let (models, expressions) = super::waves::read_strips(parts, analysis, tokens);
    SheetContent::Strips {
        models,
        expressions,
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
        let _waited = self.results.results.verdicts_waited_for();
        let parts = self.parts();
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
        let content = self.content(viewer, analysis)?;
        // A table of samples would be written out whole; the page takes the
        // samples themselves.
        let words = match viewer {
            ResultViewer::Table => rspice_results_ui::table::SheetPrint::default(),
            _ => self.parts().results_reads().sheet_print(),
        };
        let parts = self.parts();
        Ok(SheetView {
            viewer,
            dataset,
            analysis,
            session: Box::new(parts.results.session.clone()),
            content,
            figures: words.figures,
            measured: words.measured,
            tables: words.tables,
        })
    }
}
