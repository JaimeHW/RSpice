//! Transient viewer data.
//!
//! Prepares and caches what the transient viewers draw, so switching between
//! viewers after a run does not re-derive the same traces. The spectrum's
//! input and the folded eye are prepared on Results jobs beside the window.

use super::*;
use crate::simulation::ViewerHost;
use crate::state::{
    ActiveViewer, AnalysisType, RunEvent, SharedWaveformValues, SpecializedViewerCacheProvenance,
};
use crate::time_compat::Instant;
use rspice_app_services::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::calculator::retained::operand_unit;
use rspice_results::eye_fold::{ClockColumns, clock_of, fold_eye};
use rspice_results::fft::source::named_signal;
use rspice_results_ui::eye_diagram::{EyeData, EyeFold, EyeTimebase, EyeTimebaseProvenance};
use rspice_results_ui::fft::{FftInputError, FftInputOptions, PreparedFftInput};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerivedViewerLoadState {
    Ready,
    Loading,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerivedViewKind {
    EyeDiagram,
    Fft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerivedViewAvailability {
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadedDerivedView {
    pub analysis: SpecializedViewerCacheProvenance,
    pub availability: DerivedViewAvailability,
}

/// A derived view being prepared for the analysis it was asked for.
#[derive(Debug)]
pub struct PendingDerivedViewTask {
    pub analysis: SpecializedViewerCacheProvenance,
    /// The preparation. A job that fails is a preparation that stopped unexpectedly.
    pub job: ResultsJob<DerivedViewTaskResult>,
}

#[derive(Debug, Clone)]
struct DerivedWaveformSource {
    analysis: SpecializedViewerCacheProvenance,
    source_name: String,
    source_unit: String,
    time: SharedWaveformValues,
    values: SharedWaveformValues,
    fft_options: FftInputOptions,
    eye_fold: EyeFold,
    /// The time and value columns of the clock signal the eye is triggered
    /// from, when it is; `Err` names a clock the result does not hold.
    eye_clock: Option<ClockColumns>,
}

/// A folded eye and the period it was folded at — including the case where
/// nothing could be folded, which the sheet still has to explain.
#[derive(Debug)]
pub struct EyeBuild {
    data: Option<EyeData>,
    provenance: EyeTimebaseProvenance,
}

#[derive(Debug)]
pub enum DerivedViewResultPayload {
    Eye(EyeBuild),
    Fft(Result<PreparedFftInput, FftInputError>),
}

#[derive(Debug)]
pub struct DerivedViewTaskResult {
    pub analysis: SpecializedViewerCacheProvenance,
    pub payload: DerivedViewResultPayload,
}

#[derive(Debug, Default)]
pub struct TransientPostCoordinator {
    eye_task: Option<PendingDerivedViewTask>,
    pub fft_task: Option<PendingDerivedViewTask>,
    pub(super) eye_loaded: Option<LoadedDerivedView>,
    pub fft_loaded: Option<LoadedDerivedView>,
    /// The signal and the settings the spectrum being prepared, or refused,
    /// was asked for with.
    fft_asked: Option<(String, FftInputOptions)>,
    /// What the eye being folded, or on screen, was asked to be folded by.
    eye_fold: Option<EyeFold>,
    /// A sheet asked for the eye since the last frame was polled.
    eye_shown: bool,
    /// The first frame polled since no sheet asks for the eye.
    eye_unshown_since: Option<Instant>,
}

/// How long an eye no sheet shows is kept, for a reader who looks at another
/// sheet and comes back.
const UNSHOWN_EYE_KEPT: Duration = Duration::from_secs(5);

impl SimulationController {
    pub fn ensure_transient_viewer_data(
        &mut self,
        state: &mut impl ViewerHost,
        viewer: ActiveViewer,
    ) -> DerivedViewerLoadState {
        self.sync_transient_post_views(state);
        match viewer {
            ActiveViewer::EyeDiagram => {
                self.transient_post.eye_shown = true;
                self.ensure_eye_diagram_data(state)
            }
            ActiveViewer::Fft => self.ensure_fft_data(state),
            _ => DerivedViewerLoadState::Ready,
        }
    }

    pub fn mark_transient_view_ready(&mut self, state: &mut impl ViewerHost, viewer: ActiveViewer) {
        let Some(analysis) = Self::active_transient_analysis_key(state.model()) else {
            return;
        };

        match viewer {
            ActiveViewer::EyeDiagram if state.viewer_reading().eye_has_traces => {
                state.apply_run_event(RunEvent::ViewerCacheConfirmed {
                    viewer,
                    owner: analysis,
                });
                self.transient_post.eye_loaded = Some(LoadedDerivedView {
                    analysis,
                    availability: DerivedViewAvailability::Ready,
                });
            }
            ActiveViewer::Fft if state.viewer_reading().fft_has_data => {
                state.apply_run_event(RunEvent::ViewerCacheConfirmed {
                    viewer,
                    owner: analysis,
                });
                self.transient_post.fft_loaded = Some(LoadedDerivedView {
                    analysis,
                    availability: DerivedViewAvailability::Ready,
                });
            }
            _ => {}
        }
    }

    pub fn sync_transient_post_views(&mut self, state: &mut impl ViewerHost) {
        let active_analysis = Self::active_transient_analysis_key(state.model());
        self.cancel_stale_transient_task(DerivedViewKind::EyeDiagram, active_analysis);
        self.cancel_stale_transient_task(DerivedViewKind::Fft, active_analysis);

        if self
            .transient_post
            .eye_loaded
            .map(|loaded| Some(loaded.analysis) != active_analysis)
            .unwrap_or(false)
        {
            state.apply_run_event(RunEvent::EyeOutdated);
            self.transient_post.eye_loaded = None;
        }

        if self
            .transient_post
            .fft_loaded
            .map(|loaded| Some(loaded.analysis) != active_analysis)
            .unwrap_or(false)
        {
            state.apply_run_event(RunEvent::FftOutdated);
            self.transient_post.fft_loaded = None;
        }

        self.drop_spectrum_asked_otherwise(state);
        self.poll_transient_task(state, DerivedViewKind::EyeDiagram, active_analysis);
        self.poll_transient_task(state, DerivedViewKind::Fft, active_analysis);
    }

    /// Let go of an eye that no sheet has shown for a while: its bits take
    /// far more memory than the record they were cut from, and it is folded
    /// again when a sheet asks for it. Called once for each frame, before the
    /// sheets of that frame ask.
    pub fn release_unshown_eye(&mut self, state: &mut impl ViewerHost, now: Instant) {
        let post = &mut self.transient_post;
        if std::mem::take(&mut post.eye_shown) || !state.viewer_reading().eye_has_traces {
            post.eye_unshown_since = None;
            return;
        }
        let since = *post.eye_unshown_since.get_or_insert(now);
        if now.saturating_duration_since(since) < UNSHOWN_EYE_KEPT {
            return;
        }
        post.eye_unshown_since = None;
        post.eye_loaded = None;
        post.eye_fold = None;
        state.apply_run_event(RunEvent::EyeOutdated);
    }

    /// Let go of a spectrum still being prepared, or refused, once its sheet
    /// asks for another signal or another record: what comes of it answers a
    /// question the reader no longer asks. A spectrum that was shown follows
    /// its settings by itself.
    fn drop_spectrum_asked_otherwise(&mut self, state: &impl ViewerHost) {
        let Some((source, options)) = &self.transient_post.fft_asked else {
            return;
        };
        let shown = self
            .transient_post
            .fft_loaded
            .is_some_and(|loaded| loaded.availability == DerivedViewAvailability::Ready);
        if shown || state.viewer_reading().fft_has_data {
            return;
        }
        let same = Self::current_transient_waveform_source(state, DerivedViewKind::Fft)
            .is_some_and(|now| now.source_name == *source && now.fft_options == *options);
        if !same {
            self.cancel_task_slot(DerivedViewKind::Fft);
            self.transient_post.fft_loaded = None;
            self.transient_post.fft_asked = None;
        }
    }

    /// Retire the spectrum and the eye a finished transient replaces. Neither is
    /// prepared here: each is prepared when its sheet is opened, as a job reading
    /// windows of the record, so a run's completion reads none of its columns.
    pub fn invalidate_transient_post_views(&mut self, state: &mut impl ViewerHost) {
        self.cancel_task_slot(DerivedViewKind::EyeDiagram);
        self.cancel_task_slot(DerivedViewKind::Fft);
        self.transient_post.eye_loaded = None;
        self.transient_post.fft_loaded = None;
        self.transient_post.fft_asked = None;
        self.transient_post.eye_fold = None;
        state.apply_run_event(RunEvent::TransientResultReplaced);
    }

    fn ensure_eye_diagram_data(&mut self, state: &mut impl ViewerHost) -> DerivedViewerLoadState {
        // The reader's bit period is checked before anything else, including
        // whether an eye is already loaded: an eye folded at the old period
        // is not this eye at a different zoom, it is a different measurement.
        // Editing the rate has to rebuild, not be swallowed by the
        // already-have-data shortcut below.
        // The same holds for the signal and the clock it is folded by.
        if let Some(analysis) = Self::active_transient_analysis_key(state.model()) {
            let requested = Self::eye_fold_asked_for(state, analysis);
            if !eye_answers_fold(
                state.viewer_reading().eye_timebase.as_ref(),
                self.transient_post.eye_fold.as_ref(),
                &requested,
            ) {
                self.cancel_task_slot(DerivedViewKind::EyeDiagram);
                self.transient_post.eye_loaded = None;
                self.transient_post.eye_fold = None;
                state.apply_run_event(RunEvent::EyeTimebaseChanged);
            }
        }

        if state.viewer_reading().eye_has_traces {
            self.mark_transient_view_ready(state, ActiveViewer::EyeDiagram);
            return DerivedViewerLoadState::Ready;
        }

        let Some(active_analysis) = Self::active_transient_analysis_key(state.model()) else {
            return DerivedViewerLoadState::Unavailable;
        };
        if let Some(loaded) = self.transient_post.eye_loaded
            && loaded.analysis == active_analysis
        {
            return match loaded.availability {
                DerivedViewAvailability::Ready => DerivedViewerLoadState::Ready,
                DerivedViewAvailability::Unavailable => DerivedViewerLoadState::Unavailable,
            };
        }
        if self
            .transient_post
            .eye_task
            .as_ref()
            .map(|task| task.analysis == active_analysis)
            .unwrap_or(false)
        {
            return DerivedViewerLoadState::Loading;
        }

        let Some(source) =
            Self::current_transient_waveform_source(state, DerivedViewKind::EyeDiagram)
        else {
            self.transient_post.eye_loaded = Some(LoadedDerivedView {
                analysis: active_analysis,
                availability: DerivedViewAvailability::Unavailable,
            });
            return DerivedViewerLoadState::Unavailable;
        };
        self.transient_post.eye_fold = Some(source.eye_fold.clone());
        self.spawn_derived_view_task(DerivedViewKind::EyeDiagram, source);
        DerivedViewerLoadState::Loading
    }

    fn ensure_fft_data(&mut self, state: &mut impl ViewerHost) -> DerivedViewerLoadState {
        if state.viewer_reading().fft_has_data {
            self.mark_transient_view_ready(state, ActiveViewer::Fft);
            return DerivedViewerLoadState::Ready;
        }

        let Some(active_analysis) = Self::active_transient_analysis_key(state.model()) else {
            return DerivedViewerLoadState::Unavailable;
        };
        if let Some(loaded) = self.transient_post.fft_loaded
            && loaded.analysis == active_analysis
        {
            match loaded.availability {
                DerivedViewAvailability::Ready => {
                    // `has_data` was false above, so this marker became stale
                    // after an in-place viewer recompute or explicit clear.
                    state.apply_run_event(RunEvent::FftEmptied);
                    if state.viewer_reading().fft_failed {
                        self.transient_post.fft_loaded = Some(LoadedDerivedView {
                            analysis: active_analysis,
                            availability: DerivedViewAvailability::Unavailable,
                        });
                        return DerivedViewerLoadState::Unavailable;
                    }
                    self.transient_post.fft_loaded = None;
                }
                DerivedViewAvailability::Unavailable => {
                    return DerivedViewerLoadState::Unavailable;
                }
            }
        }
        if self
            .transient_post
            .fft_task
            .as_ref()
            .map(|task| task.analysis == active_analysis)
            .unwrap_or(false)
        {
            return DerivedViewerLoadState::Loading;
        }

        let Some(source) = Self::current_transient_waveform_source(state, DerivedViewKind::Fft)
        else {
            self.transient_post.fft_loaded = Some(LoadedDerivedView {
                analysis: active_analysis,
                availability: DerivedViewAvailability::Unavailable,
            });
            return DerivedViewerLoadState::Unavailable;
        };
        state.apply_run_event(RunEvent::FftSourceChosen {
            source: source.source_name.clone(),
        });
        self.transient_post.fft_asked = Some((source.source_name.clone(), source.fft_options));
        self.spawn_derived_view_task(DerivedViewKind::Fft, source);
        DerivedViewerLoadState::Loading
    }

    /// Prepares what `view` draws of the shown analysis and hands it to
    /// `state` before it returns, for a reader that has no next frame to take
    /// it in.
    pub fn prepare_transient_view_here(state: &mut impl ViewerHost, view: DerivedViewKind) {
        let Some(source) = Self::current_transient_waveform_source(state, view) else {
            return;
        };
        if view == DerivedViewKind::Fft {
            state.apply_run_event(RunEvent::FftSourceChosen {
                source: source.source_name.clone(),
            });
        }
        let owner = Some(source.analysis);
        state.apply_run_event(match derive(view, &source) {
            DerivedViewResultPayload::Eye(build) => RunEvent::EyeFolded {
                owner,
                eye: build.data,
                timebase: build.provenance,
            },
            DerivedViewResultPayload::Fft(input) => RunEvent::FftInputPrepared { owner, input },
        });
    }

    pub fn poll_transient_task(
        &mut self,
        state: &mut impl ViewerHost,
        view: DerivedViewKind,
        active_analysis: Option<SpecializedViewerCacheProvenance>,
    ) {
        let task_slot = self.task_slot_mut(view);
        let Some(task) = task_slot.as_mut() else {
            return;
        };
        if !task.job.is_finished() {
            return;
        }

        let message = match task.job.take_outcome() {
            Some(JobOutcome::Done(message)) => message,
            Some(JobOutcome::Cancelled) | None => {
                *task_slot = None;
                return;
            }
            Some(JobOutcome::Failed(_)) => {
                let disconnected_analysis = task.analysis;
                *task_slot = None;
                // Cancellation removes the task slot before it cancels the
                // job, so a job that failed while still installed is an
                // unexpected stop of the preparation, not cancellation.
                // Attribute it only to the still-active FFT provenance.
                if view == DerivedViewKind::Fft && Some(disconnected_analysis) == active_analysis {
                    state.apply_run_event(RunEvent::FftWorkerLost);
                    self.transient_post.fft_loaded = Some(LoadedDerivedView {
                        analysis: disconnected_analysis,
                        availability: DerivedViewAvailability::Unavailable,
                    });
                }
                return;
            }
        };
        *task_slot = None;

        if Some(message.analysis) != active_analysis {
            return;
        }

        match (view, message.payload) {
            (DerivedViewKind::EyeDiagram, DerivedViewResultPayload::Eye(build)) => {
                let available = build.data.is_some();
                state.apply_run_event(RunEvent::EyeFolded {
                    owner: Some(message.analysis),
                    eye: build.data,
                    timebase: build.provenance,
                });
                self.transient_post.eye_loaded = Some(LoadedDerivedView {
                    analysis: message.analysis,
                    availability: if available {
                        DerivedViewAvailability::Ready
                    } else {
                        DerivedViewAvailability::Unavailable
                    },
                });
            }
            (DerivedViewKind::Fft, DerivedViewResultPayload::Fft(input)) => {
                state.apply_run_event(RunEvent::FftInputPrepared {
                    owner: Some(message.analysis),
                    input,
                });
                // The viewer holds a spectrum exactly when it accepted the input.
                let available = state.viewer_reading().fft_has_data;
                self.transient_post.fft_loaded = Some(LoadedDerivedView {
                    analysis: message.analysis,
                    availability: if available {
                        DerivedViewAvailability::Ready
                    } else {
                        DerivedViewAvailability::Unavailable
                    },
                });
            }
            _ => {}
        }
    }

    fn spawn_derived_view_task(&mut self, view: DerivedViewKind, source: DerivedWaveformSource) {
        self.cancel_task_slot(view);

        let analysis = source.analysis;
        let (name, step) = match view {
            DerivedViewKind::EyeDiagram => ("eye-fold", "Folding the eye"),
            DerivedViewKind::Fft => ("fft-preparation", "Preparing the spectrum"),
        };
        let job = ResultsJob::start(name, move |job| {
            job.step(step, 0);
            // A preparation that panics ends as a failed job, which the
            // poll reports as a preparation that stopped unexpectedly.
            let payload =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| derive(view, &source)))
                    .map_err(|_| JobStop::Failed(format!("{step} stopped unexpectedly")))?;
            job.check()?;
            Ok(DerivedViewTaskResult {
                analysis: source.analysis,
                payload,
            })
        });

        *self.task_slot_mut(view) = Some(PendingDerivedViewTask { analysis, job });
    }

    fn cancel_stale_transient_task(
        &mut self,
        view: DerivedViewKind,
        active_analysis: Option<SpecializedViewerCacheProvenance>,
    ) {
        let should_cancel = self
            .task_slot(view)
            .map(|task| Some(task.analysis) != active_analysis)
            .unwrap_or(false);
        if should_cancel {
            self.cancel_task_slot(view);
        }
    }

    pub fn cancel_task_slot(&mut self, view: DerivedViewKind) {
        if let Some(task) = self.task_slot_mut(view).take() {
            task.job.cancel();
        }
    }

    fn task_slot(&self, view: DerivedViewKind) -> Option<&PendingDerivedViewTask> {
        match view {
            DerivedViewKind::EyeDiagram => self.transient_post.eye_task.as_ref(),
            DerivedViewKind::Fft => self.transient_post.fft_task.as_ref(),
        }
    }

    fn task_slot_mut(&mut self, view: DerivedViewKind) -> &mut Option<PendingDerivedViewTask> {
        match view {
            DerivedViewKind::EyeDiagram => &mut self.transient_post.eye_task,
            DerivedViewKind::Fft => &mut self.transient_post.fft_task,
        }
    }

    fn active_transient_analysis_key(model: &Model) -> Option<SpecializedViewerCacheProvenance> {
        let analysis = model.simulation.active_analysis()?;
        Self::analysis_supports_transient_derivation(analysis.analysis_type)
            .then(|| model.active_specialized_viewer_cache_provenance())
            .flatten()
    }

    /// What folds the eye of the active result, with the signal it folds by
    /// the name the run saved it under: the one its sheet names, or the
    /// spectrum's. Another signal plotted first is another eye.
    fn eye_fold_asked_for(
        state: &impl ViewerHost,
        owner: SpecializedViewerCacheProvenance,
    ) -> EyeFold {
        let mut fold = state.eye_fold_for(owner);
        if let Some(analysis) = state.model().simulation.active_analysis() {
            let named = fold.source.or_else(|| state.viewer_reading().fft_source);
            fold.source = named_signal(&analysis.waveforms, named.as_deref())
                .map(|waveform| waveform.name.clone());
        }
        fold
    }

    /// The record `view` is made of: the spectrum's own signal, or the one
    /// the eye folds.
    fn current_transient_waveform_source(
        state: &impl ViewerHost,
        view: DerivedViewKind,
    ) -> Option<DerivedWaveformSource> {
        let analysis = state.model().simulation.active_analysis()?;
        let analysis_key = Self::active_transient_analysis_key(state.model())?;
        let eye_fold = Self::eye_fold_asked_for(state, analysis_key);
        let named = match view {
            DerivedViewKind::EyeDiagram => eye_fold.source.clone(),
            DerivedViewKind::Fft => state.viewer_reading().fft_source,
        };
        let waveform = named_signal(&analysis.waveforms, named.as_deref())?;
        let eye_clock = clock_of(&analysis.waveforms, &eye_fold);

        Some(DerivedWaveformSource {
            analysis: analysis_key,
            source_name: waveform.name.clone(),
            source_unit: operand_unit(&waveform.name, Some(waveform.as_ref())).unwrap_or_default(),
            time: waveform.x.clone(),
            values: waveform.y.clone(),
            fft_options: state.fft_input_options(),
            eye_fold,
            eye_clock,
        })
    }

    pub fn analysis_supports_transient_derivation(analysis_type: AnalysisType) -> bool {
        analysis_type.is_time_domain()
    }
}

/// Does the eye currently on screen answer the bit period being asked for?
///
/// The loaded data's own provenance is the source of truth rather than any
/// bookkeeping beside it, because it is what the sheet is quoting to the
/// reader. An eye with no recorded provenance makes no claim and is left
/// alone.
///
/// Only what was *asked for* is compared — the variant and the unit interval.
/// What the fold then discovered about the data (that its crossings do not
/// agree at the stated rate) is an answer, not a request: keying on it would
/// make every incoherent eye disagree with the rate that produced it and
/// rebuild itself on every frame, forever.
pub fn eye_matches_timebase(
    loaded: Option<&EyeTimebaseProvenance>,
    requested: EyeTimebase,
) -> bool {
    let Some(provenance) = loaded else {
        return true;
    };
    match (provenance, requested) {
        (
            EyeTimebaseProvenance::Auto { .. } | EyeTimebaseProvenance::AutoRejected(_),
            EyeTimebase::Auto,
        ) => true,
        (
            EyeTimebaseProvenance::Explicit {
                unit_interval: had, ..
            },
            EyeTimebase::Explicit {
                unit_interval: want,
            },
        ) => had.to_bits() == want.to_bits(),
        // A record that could not be read is not read again for another rate.
        (EyeTimebaseProvenance::Unreadable(_), _) => true,
        _ => false,
    }
}

/// Does the eye on screen, or the one being folded, answer the fold being
/// asked for: the same signal, clock and offset it was asked to be folded
/// by, and the period [`eye_matches_timebase`] reads off its provenance? An
/// eye triggered from a clock signal takes its period from the clock, so
/// only the clock is compared.
pub fn eye_answers_fold(
    loaded: Option<&EyeTimebaseProvenance>,
    folded_by: Option<&EyeFold>,
    requested: &EyeFold,
) -> bool {
    if let Some(folded_by) = folded_by {
        if !folded_by.same_trigger(requested) {
            return false;
        }
        if requested.clock.is_some() {
            return true;
        }
    }
    eye_matches_timebase(loaded, requested.timebase)
}

fn derive(view: DerivedViewKind, source: &DerivedWaveformSource) -> DerivedViewResultPayload {
    match view {
        DerivedViewKind::EyeDiagram => {
            DerivedViewResultPayload::Eye(build_eye_diagram_data(source))
        }
        DerivedViewKind::Fft => DerivedViewResultPayload::Fft(build_fft_prepared_input(source)),
    }
}

fn build_eye_diagram_data(source: &DerivedWaveformSource) -> EyeBuild {
    let (data, provenance) = fold_eye(
        &source.time,
        &source.values,
        source.eye_clock.as_ref(),
        &source.eye_fold,
    );
    EyeBuild { data, provenance }
}

/// The spectrum's input: the record validated a block at a time as it is read, and only the rows
/// of its time window held, so a record kept in a results store is prepared whatever its length.
fn build_fft_prepared_input(
    source: &DerivedWaveformSource,
) -> Result<PreparedFftInput, FftInputError> {
    rspice_results_ui::fft::pipeline::prepare_fft_input_from_columns(
        (&source.source_name, &source.source_unit),
        &source.time,
        &source.values,
        source.fft_options,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::controller::test_execution::clock;
    use crate::simulation::controller::test_host::RunTestHost;
    use rspice_results::eye_fold::build_eye_from_waveform;

    /// A rate that gives no spectrum is refused once and stays refused, until
    /// the reader sets another. A setting changed while a spectrum is being
    /// prepared drops that one and prepares the one asked for now.
    #[test]
    fn new_settings_ask_for_a_spectrum_again() {
        let mut host = RunTestHost::default();
        let mut run = crate::state::SimulationRun::new(1);
        run.add_analysis(
            crate::state::AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(
                vec![crate::state::RetainedTrace::new(
                    "V(out)",
                    (0..=128).map(f64::from).collect::<Vec<_>>(),
                    (0..=128)
                        .map(|t| (f64::from(t) * std::f64::consts::TAU / 16.0).sin())
                        .collect::<Vec<_>>(),
                    "#fff",
                )],
            ),
        );
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        let mut controller = SimulationController::new();
        let as_opened = host.fft_options;

        host.fft_options = as_opened.with_target_rate(Some(1.0e9));
        assert_eq!(
            controller.ensure_transient_viewer_data(&mut host, ActiveViewer::Fft),
            DerivedViewerLoadState::Loading
        );
        let refused = controller.transient_post.fft_task.as_ref().expect("a task");
        assert!(refused.job.wait(std::time::Duration::from_secs(10)));
        for _ in 0..2 {
            assert_eq!(
                controller.ensure_transient_viewer_data(&mut host, ActiveViewer::Fft),
                DerivedViewerLoadState::Unavailable
            );
        }

        host.fft_options = as_opened;
        assert_eq!(
            controller.ensure_transient_viewer_data(&mut host, ActiveViewer::Fft),
            DerivedViewerLoadState::Loading
        );
        let first = controller.transient_post.fft_task.as_ref().expect("a task");
        let first = first.job.clone();
        host.fft_options = as_opened.with_target_samples(Some(64));
        assert_eq!(
            controller.ensure_transient_viewer_data(&mut host, ActiveViewer::Fft),
            DerivedViewerLoadState::Loading
        );
        assert!(first.is_cancelled());
        assert!(controller.transient_post.fft_task.is_some());
    }

    /// A stated rate is the rate. The builder must fold at it rather than at
    /// whatever it would have recovered, or the control is decorative.
    #[test]
    fn an_explicit_rate_overrides_what_the_waveform_would_have_said() {
        let (time, signal) = clock(200, 0.137e-9);

        let (auto, auto_provenance) = build_eye_from_waveform(&time, &signal, EyeTimebase::Auto);
        let auto = auto.expect("a clock folds");
        assert!((auto.bit_period - 1e-9).abs() <= 1e-12);
        assert!(matches!(
            auto_provenance,
            EyeTimebaseProvenance::Auto { .. }
        ));

        let (stated, stated_provenance) = build_eye_from_waveform(
            &time,
            &signal,
            EyeTimebase::Explicit {
                unit_interval: 2e-9,
            },
        );
        let stated = stated.expect("an explicit rate folds");
        assert!((stated.bit_period - 2e-9).abs() <= 1e-18);
        // Twice the true rate is the two-bit fold this estimator exists to
        // avoid: the 1010 clock's crossings land at two opposite phases of
        // the doubled window and agree on neither. The reader gets the rate
        // they asked for, marked.
        assert_eq!(
            stated_provenance,
            EyeTimebaseProvenance::Explicit {
                unit_interval: 2e-9,
                incoherent: true,
            }
        );
    }

    /// A stated rate the waveform does not run at still folds — the reader
    /// asked for it — but the disagreement is the reader's to see. The fit
    /// that produces the fold anchor already measures it; discarding it left
    /// an eye whose every figure was a property of the fold, presented
    /// exactly like one measured at the signal's own rate.
    #[test]
    fn a_stated_rate_the_crossings_reject_folds_and_carries_the_disagreement() {
        let (time, signal) = clock(200, 0.137e-9);

        // 1.37 ns against a 1 ns clock: 37 % off, and the crossings walk the
        // whole period rather than sitting at one phase within it.
        let (data, provenance) = build_eye_from_waveform(
            &time,
            &signal,
            EyeTimebase::Explicit {
                unit_interval: 1.37e-9,
            },
        );
        assert!(data.is_some(), "the rate the reader stated still folds");
        assert_eq!(
            provenance,
            EyeTimebaseProvenance::Explicit {
                unit_interval: 1.37e-9,
                incoherent: true,
            }
        );

        // The rate the clock actually runs at carries no such mark.
        let (data, provenance) = build_eye_from_waveform(
            &time,
            &signal,
            EyeTimebase::Explicit {
                unit_interval: 1e-9,
            },
        );
        assert!(data.is_some());
        assert_eq!(
            provenance,
            EyeTimebaseProvenance::Explicit {
                unit_interval: 1e-9,
                incoherent: false,
            }
        );
    }

    /// A waveform with no recoverable bit period folds nothing, and says so
    /// rather than leaving the sheet to guess why it is empty.
    #[test]
    fn an_unrecoverable_bit_period_is_reported_rather_than_guessed() {
        let time: Vec<f64> = (0..2000).map(|i| i as f64 * 10e-12).collect();
        let signal = vec![0.5; time.len()];

        let (data, provenance) = build_eye_from_waveform(&time, &signal, EyeTimebase::Auto);
        assert!(data.is_none());
        assert!(matches!(provenance, EyeTimebaseProvenance::AutoRejected(_)));
        assert!(
            provenance
                .rejection_hint("V(out)")
                .is_some_and(|hint| hint.contains("V(out)"))
        );
    }
}
