//! An output its run kept as an expression only, computed on request.
//!
//! The samples are evaluated from the run's data by a job, since a stored run
//! is read from disk for them; the run takes the output in when the job ends.

use std::sync::Arc;

use super::ResultsParts;
use crate::product::RunId;
use crate::state::AnalysisResult;
use crate::workbench::results_job::{JobOutcome, JobStop, ResultsJob};
use rspice_results::saved_output::SavedOutputReceipt;

/// The output being computed: which one, of which analysis, and the outputs
/// of that analysis as they stood when it was asked for.
#[derive(Debug, Clone)]
pub(crate) struct OutputJob {
    run: RunId,
    analysis: u64,
    receipt: usize,
    receipts: Arc<Vec<SavedOutputReceipt>>,
    job: ResultsJob<AnalysisResult>,
}

impl OutputJob {
    /// Which output of analysis `analysis` of `run` is being computed.
    pub(crate) fn computing(&self, run: RunId, analysis: u64) -> Option<usize> {
        (self.run == run && self.analysis == analysis).then_some(self.receipt)
    }
}

/// Compute output `receipt` of `analysis`, one of `run`'s. One at a time: an
/// output computes against the analysis the one before it wrote.
pub(crate) fn compute(state: &mut ResultsParts<'_>, run: RunId, analysis: u64, receipt: usize) {
    if state.results.output_job.is_some() {
        return;
    }
    let source = state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|held| held.run_id == run)
        .and_then(|held| held.analyses.iter().find(|held| held.id == analysis));
    let Some(source) = source else {
        return;
    };
    let receipts = Arc::new(source.saved_output_receipts.clone());
    let source = source.clone();
    let job = ResultsJob::start("saved-output", move |job| {
        job.check()?;
        source
            .with_materialized_output(receipt)
            .map_err(JobStop::Failed)
    });
    state.results.output_job = Some(OutputJob {
        run,
        analysis,
        receipt,
        receipts,
        job,
    });
    settle(state);
}

/// Let the output being computed go. The run keeps it as an expression.
pub(crate) fn cancel(state: &mut ResultsParts<'_>) {
    if let Some(under_way) = state.results.output_job.take() {
        under_way.job.cancel();
    }
}

/// Take in an output whose job ended, or say why it was not computed.
pub(crate) fn settle(state: &mut ResultsParts<'_>) {
    let Some(under_way) = state
        .results
        .output_job
        .take_if(|under_way| under_way.job.is_finished())
    else {
        return;
    };
    let name = under_way
        .receipts
        .get(under_way.receipt)
        .map_or("the output", |receipt| receipt.name.as_str());
    let adopted = match under_way.job.take_outcome() {
        Some(JobOutcome::Done(computed)) => state.model.simulation.adopt_materialized_output(
            under_way.run,
            under_way.analysis,
            &under_way.receipts,
            computed,
        ),
        Some(JobOutcome::Failed(reason)) => Err(reason),
        Some(JobOutcome::Cancelled) | None => return,
    };
    match adopted {
        Ok(()) => {
            state
                .analysis
                .synchronize_specialized_viewer_cache_authority(state.model);
            state.record(
                crate::diagnostics::LogSeverity::Info,
                crate::diagnostics::LogSource::Studio,
                format!("Computed {name} from the run's data."),
            );
        }
        Err(error) => state.report_failure(format!("Could not compute {name}"), error),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ResultsTestHost, test_fixtures::stored_transient};
    use super::*;
    use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision, SavedOutputId};
    use crate::state::{
        ComplexExpressionPolicy, SavedOutputAxis, SavedOutputBoundSource, SavedOutputDisplayIntent,
        SavedOutputKind, SavedOutputMaterializationStatus, SavedOutputSourceBindings,
        SimulationRun, SimulationRunProvenance,
    };
    use crate::workbench::results_job::hold_jobs_for_tests;

    /// A run kept in a results store with two outputs it saved as expressions
    /// only: one over a signal it holds, and one that names no signal the run
    /// recorded, as a run of an earlier build keeps it.
    fn host_with_deferred_outputs() -> (ResultsTestHost, RunId) {
        let time: Vec<f64> = (0..1_000).map(f64::from).collect();
        let (mut analysis, _) = stored_transient(
            time.clone(),
            vec![("V(out)".to_owned(), time)],
            Some([0x2a; 32]),
        );
        for (name, digest) in [("output", 0x7a), ("missing", 0x7b)] {
            let signal = "V(out)";
            analysis.saved_output_receipts.push(SavedOutputReceipt {
                scalar_unit: None,
                source_bindings: (name == "output").then(|| SavedOutputSourceBindings {
                    axis: SavedOutputAxis::Waveform {
                        name: signal.to_owned(),
                    },
                    references: [(
                        signal.to_lowercase(),
                        SavedOutputBoundSource::Waveform {
                            name: signal.to_owned(),
                        },
                    )]
                    .into(),
                }),
                output_id: SavedOutputId::new(),
                output_revision: ObjectRevision::INITIAL,
                analysis_id: AnalysisInstanceId::new(),
                contract_digest: ContentDigest::from_bytes([digest; 32]),
                name: name.to_owned(),
                source_expression: signal.to_owned(),
                complex_policy: ComplexExpressionPolicy::Magnitude,
                output_kind: SavedOutputKind::RawVoltageOrCurrent,
                save: false,
                display_intent: SavedOutputDisplayIntent::Plot,
                status: SavedOutputMaterializationStatus::Deferred,
            });
        }
        let mut run = SimulationRun::new(1);
        let run_id = run.run_id;
        run.add_analysis(analysis);
        run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
            .expect("the run is sound");
        let mut host = ResultsTestHost::default();
        host.model.simulation.retained.runs = vec![run].into();
        assert!(host.model.simulation.select_run(0));
        (host, run_id)
    }

    fn status(host: &ResultsTestHost, receipt: usize) -> &SavedOutputMaterializationStatus {
        let analysis = &host.model.simulation.retained.runs[0].analyses[0];
        &analysis.saved_output_receipts[receipt].status
    }

    fn finish(host: &mut ResultsTestHost) {
        let job = host
            .results
            .results
            .output_job
            .as_ref()
            .expect("one is computed");
        let job = job.job.clone();
        job.release();
        assert!(job.wait(std::time::Duration::from_secs(60)));
        settle(&mut host.results_parts());
    }

    /// Computing a saved output leaves the frame at once and the run as it
    /// was until the job ends; letting it go leaves the output an expression,
    /// and one that cannot be computed says so and names itself.
    #[test]
    fn a_saved_output_is_computed_away_from_the_frame() {
        let (mut host, run) = host_with_deferred_outputs();
        let analysis = host.model.simulation.retained.runs[0].analyses[0].id;
        let deferred = SavedOutputMaterializationStatus::Deferred;

        hold_jobs_for_tests(true);
        compute(&mut host.results_parts(), run, analysis, 0);
        let computing = |host: &ResultsTestHost| {
            let job = host.results.results.output_job.as_ref();
            job.and_then(|job| job.computing(run, analysis))
        };
        assert_eq!(computing(&host), Some(0));
        assert_eq!(status(&host, 0), &deferred);
        cancel(&mut host.results_parts());
        assert_eq!(computing(&host), None);
        assert_eq!(status(&host, 0), &deferred);

        compute(&mut host.results_parts(), run, analysis, 0);
        finish(&mut host);
        assert!(matches!(
            status(&host, 0),
            SavedOutputMaterializationStatus::Materialized {
                sample_count: 1_000,
                ..
            }
        ));

        let said = host.model.notices.take();
        assert!(said.is_empty(), "nothing failed: {said:?}");

        compute(&mut host.results_parts(), run, analysis, 1);
        finish(&mut host);
        hold_jobs_for_tests(false);
        assert_eq!(status(&host, 1), &deferred);
        let said = host.model.notices.take();
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0].title, "Could not compute missing");
    }
}
