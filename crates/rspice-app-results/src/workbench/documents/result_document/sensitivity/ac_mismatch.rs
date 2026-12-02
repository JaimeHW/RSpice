//! Selected AC mismatch evidence, the frequency the sheet reads it at, and
//! the history-bound presentation cache.

use super::super::frame_work::{self, DatasetWalk};
use super::super::{AnalysisPresentationKey, ResultViewer, ResultsReads};
use crate::state::{AnalysisResultPayload, RunHistoryRevision};
use crate::workbench::documents::result_document::ResultsParts;
#[cfg(test)]
use crate::workbench::documents::result_document::test_host::ResultsTestHost;
use egui::Ui;
use rspice_results::ac_mismatch::AcMismatchEvidence;
use rspice_results_ui::sensitivity::ac_mismatch as viewer;
use rspice_vocabulary::quantity::QuantityPresentationPolicy;
use std::sync::Arc;
use viewer::{AcMismatchView, ActiveAcMismatch};

/// The selected result, held by the sheet for one frame: the evidence is
/// shared, so the sheet can draw it while it writes the reader's controls.
enum Selected {
    Ready {
        label: String,
        evidence: Arc<AcMismatchEvidence>,
        significant_digits: usize,
        quantity_policy: QuantityPresentationPolicy,
    },
    Missing,
    Invalid,
}

impl Selected {
    fn active(&self) -> ActiveAcMismatch<'_> {
        match self {
            Self::Ready {
                label,
                evidence,
                significant_digits,
                quantity_policy,
            } => ActiveAcMismatch::Ready(AcMismatchView {
                analysis_label: label,
                evidence,
                significant_digits: *significant_digits,
                quantity_policy: *quantity_policy,
            }),
            Self::Missing => ActiveAcMismatch::Missing,
            Self::Invalid => ActiveAcMismatch::Invalid,
        }
    }
}

fn selected(state: ResultsReads<'_>) -> Selected {
    let Some(analysis) = state.model.simulation.active_analysis() else {
        return Selected::Missing;
    };
    let Some(payload @ AnalysisResultPayload::AcMismatch { evidence }) =
        analysis.result_payload.as_ref()
    else {
        return Selected::Missing;
    };
    if !analysis.success || payload.validate_for(analysis.analysis_type).is_err() {
        return Selected::Invalid;
    }
    Selected::Ready {
        label: analysis.label.clone(),
        evidence: Arc::clone(evidence),
        significant_digits: super::significant_digits(state),
        quantity_policy: state.model.preferences.quantity_presentation_policy(),
    }
}

pub(super) fn serves_active_analysis(state: ResultsReads<'_>) -> bool {
    state
        .model
        .simulation
        .active_analysis()
        .is_some_and(|analysis| {
            matches!(
                analysis.result_payload.as_ref(),
                Some(AnalysisResultPayload::AcMismatch { .. })
            )
        })
}

pub(super) fn active_payload_is_valid(state: ResultsReads<'_>) -> bool {
    matches!(selected(state), Selected::Ready { .. })
}

#[derive(Debug, Clone, PartialEq)]
pub(in crate::workbench::documents::result_document) struct AcMismatchPlan {
    source: (RunHistoryRevision, u64),
    analysis: AnalysisPresentationKey,
    /// The filter the listed contributors were kept by.
    filter: String,
    display: viewer::AcMismatchPlan,
}

fn ac_mismatch_plan(state: &mut ResultsParts<'_>) -> Option<Arc<AcMismatchPlan>> {
    let source = (
        state.model.simulation.retained.runs.revision(),
        state.model.simulation.view.data_version,
    );
    let run = state.model.simulation.active_run()?;
    let analysis_key =
        AnalysisPresentationKey::new(run.dataset_id, state.model.simulation.active_analysis()?);
    let Selected::Ready { evidence, .. } = selected(state.results_reads()) else {
        return None;
    };
    let index = state
        .results
        .session
        .study
        .frequency_index
        .min(evidence.frequencies.len().saturating_sub(1));
    let filter = state.results.session.study.filter.as_str();
    if let Some(plan) = state.results.plans.ac_mismatch.as_ref()
        && plan.source == source
        && plan.analysis == analysis_key
        && plan.display.index() == index
        && plan.filter == filter
    {
        return Some(Arc::clone(plan));
    }
    frame_work::note(DatasetWalk::MismatchCumulative);
    let built = Arc::new(AcMismatchPlan {
        source,
        analysis: analysis_key,
        filter: filter.to_owned(),
        display: viewer::AcMismatchPlan::new(&evidence, index, filter),
    });
    state.results.plans.ac_mismatch = Some(Arc::clone(&built));
    Some(built)
}

pub(super) fn show(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let plan = ac_mismatch_plan(state);
    let selected = selected(state.results_reads());
    let view = state
        .results
        .session
        .plot_view(ResultViewer::Contribution, 0);
    let response = viewer::show(
        ui,
        selected.active(),
        plan.as_deref().map(|plan| &plan.display),
        view,
        &mut state.results.session.cache,
    );
    if response.fit {
        state
            .results
            .session
            .reset_plot_view(ResultViewer::Contribution, 0);
    }
    if let Some(picked) = response.picked {
        state.results.session.study.frequency_index = picked;
    }
    if let Some(plot) = response.plot {
        super::super::record_drawn_axes(state.results, ResultViewer::Contribution, &plot);
        if plot.view.any() {
            state
                .results
                .session
                .plot_view_mut(ResultViewer::Contribution, 0)
                .apply(&plot.view);
        }
    }
}

pub(super) fn right_panel(ui: &mut Ui, state: &mut ResultsParts<'_>) {
    let plan = ac_mismatch_plan(state);
    let selected = selected(state.results_reads());
    viewer::right_panel(
        ui,
        selected.active(),
        plan.as_deref().map(|plan| &plan.display),
    );
}

#[cfg(test)]
mod tests {
    use super::super::super::frame_work::WorkCounts;
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, SimulationRun};
    use viewer::evidence_fixture as evidence;

    fn state_with(evidence: AcMismatchEvidence) -> ResultsTestHost {
        host(
            AnalysisResult::new(1, AnalysisType::AcMismatch, "ACMATCH").with_result_payload(
                AnalysisResultPayload::AcMismatch {
                    evidence: Arc::new(evidence),
                },
            ),
        )
    }

    fn host(analysis: AnalysisResult) -> ResultsTestHost {
        let mut state = ResultsTestHost::default();
        let mut run = SimulationRun::new(1);
        run.add_analysis(analysis);
        state.model.simulation.retained.runs = vec![run].into();
        assert!(state.model.simulation.select_run(0));
        state
    }

    #[test]
    fn the_contribution_sheet_reads_an_ac_mismatch_study_at_the_bar_frequency() {
        let mut state = state_with(evidence());
        assert!(serves_active_analysis(state.results_reads()));
        assert!(super::super::active_payload_is_valid(state.results_reads()));

        let first = ac_mismatch_plan(&mut state.results_parts()).expect("a valid study plans");
        assert_eq!(first.display.index(), 0);
        assert!((first.display.cumulative()[0] - 0.64).abs() < 1.0e-12);

        // The bar's picker, or a click on the plot, moves the read point,
        // and R2, which leads there, heads the list.
        state.results.results.session.study.frequency_index = 1;
        let second = ac_mismatch_plan(&mut state.results_parts()).expect("and reads again");
        assert_eq!(second.display.index(), 1);
        assert_eq!(second.display.listed(), [1, 0]);
        assert!((second.display.cumulative()[1] - 0.64).abs() < 1.0e-12);
    }

    #[test]
    fn an_idle_frame_does_not_rebuild_the_ac_mismatch_plan() {
        let mut state = state_with(evidence());
        let baseline = WorkCounts::reset();
        ac_mismatch_plan(&mut state.results_parts()).expect("the first look builds the plan");
        assert_eq!(baseline.since().get(DatasetWalk::MismatchCumulative), 1);

        let baseline = WorkCounts::reset();
        ac_mismatch_plan(&mut state.results_parts()).expect("the memo answers the second look");
        ac_mismatch_plan(&mut state.results_parts()).expect("and the third");
        assert_eq!(baseline.since().get(DatasetWalk::MismatchCumulative), 0);
    }

    #[test]
    fn an_ac_mismatch_study_that_fails_validation_is_refused_by_the_sheet() {
        let mut broken = evidence();
        broken.sigma_deviation.pop();
        // Past the builder, which refuses it: a stored result read back.
        let mut analysis = AnalysisResult::new(1, AnalysisType::AcMismatch, "ACMATCH");
        analysis.result_payload = Some(AnalysisResultPayload::AcMismatch {
            evidence: Arc::new(broken),
        });
        let state = host(analysis);
        assert!(serves_active_analysis(state.results_reads()));
        assert!(!active_payload_is_valid(state.results_reads()));
        assert!(matches!(selected(state.results_reads()), Selected::Invalid));
    }
}
