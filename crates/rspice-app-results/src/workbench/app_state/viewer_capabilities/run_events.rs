//! The Results workspace's side of what the run tier reads and reports.
//!
//! The run tier describes what happened to a result; this is the one place
//! that turns each report into viewer data and cache ownership. Every event
//! is applied before `apply_run_event` returns. What it reads of the viewers
//! is answered here too, from the same parts.

#[cfg(test)]
mod tests;

use rspice_results_ui::bode::BodeData;
use rspice_results_ui::eye_diagram::{EyeData, EyeTimebase};
use rspice_results_ui::fft::FftInputOptions;

use crate::simulation::{ViewerHost, ViewerReading};
use crate::state::{ActiveViewer, RunEvent, RunEventSink, SpecializedViewerCacheProvenance};
use crate::workbench::app_state::Model;
use crate::workbench::app_state::viewer_capabilities::AnalysisWorkspaceState;
use crate::workbench::documents::result_document::{
    AnalysisPresentationKey, ResultsParts, ResultsReads, ResultsState,
};
use rspice_results::fft::source::default_signal;

impl AnalysisWorkspaceState {
    /// What the transient viewers hold now. The spectrum's source is the one
    /// the reader chose, else the signal plotted now, else the one the last
    /// spectrum was of.
    pub(crate) fn viewer_reading(&self, results: &ResultsState, model: &Model) -> ViewerReading {
        let fft = &self.fft_state;
        let plotted = fft
            .source_choice
            .is_none()
            .then(|| default_spectrum_signal(results, model))
            .flatten();
        ViewerReading {
            eye_has_traces: self.eye_diagram_state.trace_count() > 0,
            eye_timebase: self.eye_diagram_state.timebase_provenance().cloned(),
            fft_has_data: fft.has_data(),
            fft_failed: fft.last_error.is_some(),
            fft_source: plotted.or_else(|| {
                fft.source()
                    .or(fft.selected_source.as_deref())
                    .map(str::to_owned)
            }),
        }
    }

    /// How the FFT prepares the input it is given, as the reader
    /// set it.
    pub(crate) fn fft_input_options(&self) -> FftInputOptions {
        self.fft_state.input_options_for_waveform()
    }
}

/// What the spectrum transforms when the reader chose no source: the first
/// voltage the reader plots from the active analysis, or what
/// [`default_signal`] says stands in for one.
fn default_spectrum_signal(results: &ResultsState, model: &Model) -> Option<String> {
    let run = model.simulation.active_run()?;
    let analysis = model.simulation.active_analysis()?;
    let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
    default_signal(&analysis.waveforms, |waveform| {
        results.session.is_ticked(key, waveform)
    })
    .map(|waveform| waveform.name.clone())
}

impl ResultsReads<'_> {
    /// What the transient viewers hold now.
    pub fn viewer_reading(self) -> ViewerReading {
        self.analysis.viewer_reading(self.results, self.model)
    }

    /// What the spectrum transforms when the reader chose no source.
    pub(crate) fn default_spectrum_signal(self) -> Option<String> {
        default_spectrum_signal(self.results, self.model)
    }

    /// How the FFT prepares the input it is given, as the reader
    /// set it.
    pub fn fft_input_options(self) -> FftInputOptions {
        self.analysis.fft_input_options()
    }

    /// The bit period the reader chose for this result's eye.
    pub fn eye_timebase_for(self, owner: SpecializedViewerCacheProvenance) -> EyeTimebase {
        self.results.eye_timebase_for(owner)
    }

    /// What folds this result's eye.
    pub fn eye_fold_for(
        self,
        owner: SpecializedViewerCacheProvenance,
    ) -> rspice_results_ui::eye_diagram::EyeFold {
        self.results.eye_fold_for(owner)
    }
}

impl ViewerHost for ResultsParts<'_> {
    fn model(&self) -> &Model {
        self.model
    }

    fn viewer_reading(&self) -> ViewerReading {
        self.results_reads().viewer_reading()
    }

    fn fft_input_options(&self) -> FftInputOptions {
        self.results_reads().fft_input_options()
    }

    fn eye_timebase_for(&self, owner: SpecializedViewerCacheProvenance) -> EyeTimebase {
        self.results_reads().eye_timebase_for(owner)
    }

    fn eye_fold_for(
        &self,
        owner: SpecializedViewerCacheProvenance,
    ) -> rspice_results_ui::eye_diagram::EyeFold {
        self.results_reads().eye_fold_for(owner)
    }
}

impl RunEventSink for ResultsParts<'_> {
    fn apply_run_event(&mut self, event: RunEvent) {
        match event {
            RunEvent::TransientResultReplaced => {
                self.analysis.clear_transient_specialized_viewer_data()
            }
            RunEvent::FftSourceChosen { source } => {
                self.analysis.fft_state.set_selected_source(Some(source));
            }
            RunEvent::EyeFolded {
                owner,
                eye,
                timebase,
            } => {
                let folded = eye.is_some();
                // The provenance is recorded either way: when nothing could be
                // folded it is the only thing the sheet can tell the reader
                // about why.
                self.analysis
                    .eye_diagram_state
                    .load_data_with_timebase(eye.unwrap_or_default(), Some(timebase));
                if folded && let Some(owner) = owner {
                    self.analysis
                        .bind_specialized_viewer_cache(ActiveViewer::EyeDiagram, owner);
                }
            }
            RunEvent::EyeTimebaseChanged => {
                self.analysis
                    .eye_diagram_state
                    .load_data_with_timebase(EyeData::default(), None);
                self.analysis
                    .clear_specialized_viewer_cache_authority(ActiveViewer::EyeDiagram);
            }
            RunEvent::EyeOutdated => {
                self.analysis
                    .eye_diagram_state
                    .load_data(EyeData::default());
            }
            RunEvent::FftInputPrepared { owner, input } => match input {
                Ok(prepared) => {
                    if self
                        .analysis
                        .fft_state
                        .load_prepared_input(prepared)
                        .is_ok()
                    {
                        if let Some(owner) = owner {
                            self.analysis
                                .bind_specialized_viewer_cache(ActiveViewer::Fft, owner);
                        }
                    } else {
                        self.analysis
                            .clear_specialized_viewer_cache_authority(ActiveViewer::Fft);
                    }
                }
                Err(error) => {
                    self.analysis.fft_state.record_input_error(error);
                    self.analysis
                        .clear_specialized_viewer_cache_authority(ActiveViewer::Fft);
                }
            },
            RunEvent::FftWorkerLost => {
                self.analysis.fft_state.record_worker_disconnect();
                self.analysis
                    .clear_specialized_viewer_cache_authority(ActiveViewer::Fft);
            }
            RunEvent::FftOutdated => self.analysis.fft_state.clear(),
            RunEvent::FftEmptied => {
                self.analysis
                    .clear_specialized_viewer_cache_authority(ActiveViewer::Fft);
            }
            RunEvent::ViewerCacheConfirmed { viewer, owner } => {
                self.analysis.bind_specialized_viewer_cache(viewer, owner);
            }
            RunEvent::FrequencyResponseReplaced { owner, bode } => {
                self.analysis
                    .clear_specialized_viewer_cache_authority(ActiveViewer::BodePlot);
                self.analysis
                    .clear_specialized_viewer_cache_authority(ActiveViewer::SmithChart);
                self.analysis.smith_chart_state.clear_traces();
                let has_bode = bode.response_count() > 0;
                if has_bode {
                    self.analysis.bode_plot_state.load_data(bode);
                } else {
                    self.analysis.bode_plot_state.load_data(BodeData::new());
                }
                if let Some(owner) = owner
                    && has_bode
                {
                    self.analysis
                        .bind_specialized_viewer_cache(ActiveViewer::BodePlot, owner);
                }
            }
            RunEvent::CompletionsCollected => self
                .analysis
                .synchronize_specialized_viewer_cache_authority(self.model),
            RunEvent::AnalysisLookedOver {
                analysis,
                index,
                verdict,
                digest,
            } => self.results.adopt_looked_over(
                &self.model.simulation,
                analysis,
                index,
                (verdict, digest),
            ),
        }
    }
}
