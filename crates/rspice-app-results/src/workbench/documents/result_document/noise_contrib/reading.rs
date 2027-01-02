//! The noise of the shown analysis where the reader asked for it: over a band
//! of its sweep, and at one frequency.
//!
//! It is read from the densities the run kept, by a job, since a stored run is
//! read from disk for them and a large circuit keeps thousands. One reading is
//! kept until the band, the frequency or the densities change.

use std::sync::Arc;

use super::settings;
use crate::state::AnalysisResult;
use crate::workbench::documents::result_document::bode::{self, SelectedNoise};
use crate::workbench::documents::result_document::{ResultsParts, ResultsReads, result_of};
use crate::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::noise_reading::{NoiseReading, read_noise};
use rspice_results::result_presentation::{AnalysisPresentationKey, ResultIdentity};
use rspice_results::waveform::{HeldColumn, SharedWaveformValues};
use rspice_results_ui::bode::inspector::NoiseSpan;

/// The analysis whose noise is read, and where.
type Asked = (AnalysisPresentationKey, NoiseSpan);

/// The reader's last reading and the job behind the next one.
#[derive(Debug, Clone, Default)]
pub(crate) struct HeldNoise {
    /// What the reading, or the job, was asked for, and the samples it reads.
    asked: Option<(Asked, ResultIdentity)>,
    /// The last reading, shown until the same is read of other samples.
    read: Option<(Asked, Result<Arc<NoiseReading>, String>)>,
    job: Option<ResultsJob<NoiseReading>>,
}

#[cfg(test)]
impl HeldNoise {
    /// Wait for the job under way, for a test to draw what it read. A job that
    /// ended before the frame that started it did has been taken in already.
    pub fn wait(&self) {
        match &self.job {
            Some(job) => assert!(job.wait(std::time::Duration::from_secs(30))),
            None => assert!(self.read.is_some(), "the densities are being read"),
        }
    }
}

/// How far the reading the reader asked for is.
#[derive(Debug, Clone)]
pub(in super::super) enum Progress {
    /// The whole sweep, which the run itself summed up.
    NotAsked,
    UnderWay,
    Read(Arc<NoiseReading>),
    Refused(String),
}

/// The band and the frequency asked for, as far as the sweep of the analysis
/// shown reaches: a run of a shorter one is read where the two overlap.
pub(in super::super) fn asked(state: ResultsReads<'_>, selected: &SelectedNoise<'_>) -> NoiseSpan {
    let settings = settings(state);
    let (first, last) = selected.sweep();
    let band = settings.band.and_then(|[low, high]| {
        let (low, high) = (low.max(first), high.min(last));
        (low < high && (low, high) != (first, last)).then_some((low, high))
    });
    let spot = settings.spot.filter(|spot| (first..=last).contains(spot));
    NoiseSpan { band, spot }
}

/// Read `analysis` over `span`, its samples taken by `read`.
fn read<E>(
    analysis: &AnalysisResult,
    span: NoiseSpan,
    read: impl FnMut(&SharedWaveformValues) -> Result<HeldColumn, E>,
) -> Result<NoiseReading, E> {
    let ranked = analysis
        .noise_summary
        .as_ref()
        .map_or(&[][..], |summary| &summary.rows);
    read_noise(&analysis.waveforms, ranked, span.band, span.spot, read)
}

/// Keep the reading of what the reader asked for up with the analysis shown:
/// start it when it is not the one kept, and take it in when it is done.
pub(super) fn settle(state: &mut ResultsParts<'_>) {
    let reads = state.results_reads();
    let wanted = bode::selected_noise(reads).and_then(|selected| {
        let span = asked(reads, &selected);
        let result = result_of(reads, selected.analysis)?;
        let wanted = ((selected.key, span), result);
        (span != NoiseSpan::default()).then_some((wanted, selected.analysis))
    });
    let held = &state.results.noise_reading;
    let Some((wanted, analysis)) = wanted else {
        if held.asked.is_some() {
            state.results.noise_reading = HeldNoise::default();
        }
        return;
    };
    if held.asked != Some(wanted) {
        let analysis = analysis.clone();
        let span = wanted.0.1;
        let held = &mut state.results.noise_reading;
        if let Some(job) = held.job.take() {
            job.cancel();
        }
        held.asked = Some(wanted);
        held.job = Some(ResultsJob::start("noise-band", move |job| {
            read(&analysis, span, |column| {
                job.check()?;
                column.fetch_whole_waiting().map_err(JobStop::Failed)
            })
        }));
    }
    let held = &mut state.results.noise_reading;
    if let Some(done) = held.job.take_if(|job| job.is_finished()) {
        let read = match done.take_outcome() {
            Some(JobOutcome::Done(reading)) => Ok(Arc::new(reading)),
            Some(JobOutcome::Failed(reason)) => Err(reason),
            Some(JobOutcome::Cancelled) | None => return,
        };
        held.read = Some((wanted.0, read));
    }
}

/// The reading of the analysis `key` names over `span`, as far as it is.
pub(in super::super) fn progress(
    state: ResultsReads<'_>,
    key: AnalysisPresentationKey,
    span: NoiseSpan,
) -> Progress {
    if span == NoiseSpan::default() {
        return Progress::NotAsked;
    }
    match &state.results.noise_reading.read {
        Some((of, Ok(reading))) if *of == (key, span) => Progress::Read(Arc::clone(reading)),
        Some((of, Err(reason))) if *of == (key, span) => Progress::Refused(reason.clone()),
        _ => Progress::UnderWay,
    }
}

/// The same for a page that is printed, which waits for what is not read yet.
pub(super) fn printed(
    state: ResultsReads<'_>,
    selected: &SelectedNoise<'_>,
    span: NoiseSpan,
) -> Progress {
    match progress(state, selected.key, span) {
        Progress::UnderWay => {
            let read = read(selected.analysis, span, |column| {
                let samples = column.read_whole().map_err(|failure| failure.to_string())?;
                Ok(samples.into_owned().into())
            });
            read.map_or_else(Progress::Refused, |read| Progress::Read(Arc::new(read)))
        }
        known => known,
    }
}
