//! Where a comparison runs. It reads every sample of the signals it compares,
//! so it runs as a Results job, on a thread of its own, while the form shows
//! how far it has got, and it keeps nothing once it answers: the samples it
//! read go with it. In a browser it runs in the store worker that holds the
//! project's kept samples, and is pending until the worker answers: the page
//! never reads the samples it compares.
//!
//! A [`Worker`] is the whole of the arrangement: the comparison goes in when
//! it starts, its progress and answer are the job's, and dropping it stops the
//! comparison.

use rspice_results::analysis_result::AnalysisResult;
use rspice_results::waveform::RetainedWaveform;
use rspice_results::waveform_comparison::{ComparisonAlignmentDraft, ComparisonOutcome};
#[cfg(not(target_arch = "wasm32"))]
use rspice_results::waveform_comparison::{
    ComparisonOptions, ComparisonProgress, ComparisonSide, ComparisonStep, execute_comparison,
};

use crate::product::DatasetBinding;
#[cfg(not(target_arch = "wasm32"))]
use crate::workbench::results_job::JobStop;
use crate::workbench::results_job::{JobOutcome, JobState, ResultsJob};

/// One run's side of a comparison: the waveforms it compares, sharing their
/// samples with the run.
pub(crate) struct Side {
    pub binding: DatasetBinding,
    pub analysis: AnalysisResult<RetainedWaveform>,
}

/// A comparison a worker runs, owned whole.
pub(crate) struct Job {
    pub candidate: Side,
    pub baseline: Side,
    pub signals: Vec<String>,
    pub alignment: ComparisonAlignmentDraft,
    pub alignment_signal: String,
    pub threshold: f64,
    pub maximum_lag_samples: u32,
    pub absolute_tolerance: f64,
    pub relative_tolerance: f64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Side {
    fn compared(&self) -> ComparisonSide<'_, RetainedWaveform> {
        ComparisonSide {
            binding: self.binding,
            analysis: &self.analysis,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Job {
    fn run(&self, progress: ComparisonProgress<'_>) -> Result<ComparisonOutcome, String> {
        execute_comparison(
            self.candidate.compared(),
            self.baseline.compared(),
            &self.signals,
            ComparisonOptions {
                alignment: self.alignment,
                alignment_signal: &self.alignment_signal,
                threshold: self.threshold,
                maximum_lag_samples: self.maximum_lag_samples,
                absolute_tolerance: self.absolute_tolerance,
                relative_tolerance: self.relative_tolerance,
            },
            progress,
        )
    }
}

/// What a comparison answers: its outcome, boxed so a job's value stays small,
/// or why it has none.
pub(crate) type Answer = Result<Box<ComparisonOutcome>, String>;

/// Where a running comparison has got.
pub(crate) enum Poll {
    /// How far it is, in a sentence.
    Running(String),
    Done(Answer),
}

/// What a comparison's job says it is doing while it looks for where the runs
/// line up; at any other time it reads signals.
const ALIGNING: &str = "Aligning the runs";
#[cfg(not(target_arch = "wasm32"))]
const COMPARING: &str = "Comparing signals";

/// A comparison running as a Results job, or answered and not yet collected.
/// Dropping it stops the comparison.
#[derive(Debug)]
pub(crate) struct Worker {
    job: ResultsJob<Box<ComparisonOutcome>>,
    /// The signals it compares: its work before it has stated any.
    signals: usize,
}

impl Worker {
    /// Start `job`, in the browser's store worker.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn start(job: Job) -> Self {
        let signals = job.signals.len();
        let work = crate::state::run_store::browser::compare(
            crate::state::run_store::browser::StoreComparison {
                candidate: (job.candidate.binding, &job.candidate.analysis),
                baseline: (job.baseline.binding, &job.baseline.analysis),
                signals: job.signals.clone(),
                alignment: job.alignment,
                alignment_signal: job.alignment_signal.clone(),
                threshold: job.threshold,
                maximum_lag_samples: job.maximum_lag_samples,
                absolute_tolerance: job.absolute_tolerance,
                relative_tolerance: job.relative_tolerance,
            },
        );
        let job = ResultsJob::awaiting(async move { work.await.map(Box::new) });
        Self { job, signals }
    }

    /// Start `job`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn start(job: Job) -> Self {
        let signals = job.signals.len();
        let total = signals as u64;
        let job = ResultsJob::start("results-comparison", move |context| {
            context.step(COMPARING, total);
            let mut stated = (ComparisonStep::Comparing, total);
            let mut progress = |step: ComparisonStep, done: usize, total: usize| {
                let now = (step, total as u64);
                if now != stated {
                    stated = now;
                    let doing = match step {
                        ComparisonStep::Aligning => ALIGNING,
                        ComparisonStep::Comparing => COMPARING,
                    };
                    context.step(doing, stated.1);
                }
                context.done(done as u64);
                !context.cancelled()
            };
            job.run(&mut progress)
                .map(Box::new)
                .map_err(JobStop::Failed)
        });
        Self { job, signals }
    }

    /// Where the comparison has got, or its answer once it has one.
    pub(crate) fn poll(&self) -> Poll {
        match self.job.state() {
            JobState::Running { step, done, total } if step == ALIGNING => Poll::Running(format!(
                "Aligning the runs: tried {done} of {total} lags\u{2026}"
            )),
            JobState::Running { done, total, .. } => {
                let of = if total == 0 {
                    self.signals as u64
                } else {
                    total
                };
                Poll::Running(format!("Compared {done} of {of} signals\u{2026}"))
            }
            JobState::Finished | JobState::Taken => Poll::Done(self.answer()),
        }
    }

    /// The answer of a comparison that ended.
    fn answer(&self) -> Answer {
        match self.job.take_outcome() {
            Some(JobOutcome::Done(outcome)) => Ok(outcome),
            Some(JobOutcome::Failed(reason)) => Err(reason),
            Some(JobOutcome::Cancelled) => Err("The comparison was stopped.".to_owned()),
            None => Err("The comparison ended without an answer.".to_owned()),
        }
    }

    /// Wait for the answer.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn wait(&self) -> Answer {
        while !self.job.wait(std::time::Duration::from_secs(60)) {}
        self.answer()
    }

    /// Let a comparison held by `hold_jobs_for_tests` work.
    #[cfg(test)]
    pub(crate) fn release(&self) {
        self.job.release();
    }

    /// Ask the comparison to stop after the lag it is trying or the signal it
    /// is comparing.
    pub(crate) fn stop(&self) {
        self.job.cancel();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
