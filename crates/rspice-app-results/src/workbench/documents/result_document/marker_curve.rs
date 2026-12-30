//! The curve a kept marker stands on when it is no trace of its pane: an
//! expression plotted there, or a curve of another run drawn over it.

use crate::results::visualization_document::{MarkerCurve, PaneId, VisualizationDocument};
use rspice_results::result_presentation::{
    AnalysisPresentationKey, TracePresentationKey, WaveformPresentationKey,
};

/// How pane `pane_id` of `document`, which draws `analysis`, keeps a marker
/// on the curve `anchor` names: `None` for a signal that is none of the
/// pane's traces.
pub(super) fn kept(
    document: &VisualizationDocument,
    pane_id: PaneId,
    analysis: AnalysisPresentationKey,
    (anchor, trace_name): (&WaveformPresentationKey, &str),
) -> Option<MarkerCurve> {
    let signal = anchor.trace.source_name.as_str();
    if anchor.trace.is_expression() {
        return Some(MarkerCurve::Expression {
            text: signal.to_owned(),
            member: anchor.trace.family_group,
        });
    }
    if anchor.analysis != analysis {
        return Some(MarkerCurve::OtherRun(anchor.clone()));
    }
    let trace = document.traces().iter().find(|trace| {
        trace.pane_id == pane_id
            && (trace.label == trace_name || trace.source_signal() == Some(signal))
    })?;
    Some(MarkerCurve::Trace(trace.id))
}

/// Where a marker kept `on` a curve that is no trace of its pane stands on
/// the strip of `analysis`. The strip draws the marker while it draws the
/// curve.
pub(super) fn anchor(
    analysis: AnalysisPresentationKey,
    on: &MarkerCurve,
) -> Option<WaveformPresentationKey> {
    match on {
        MarkerCurve::Trace(_) => None,
        MarkerCurve::Expression { text, member } => Some(WaveformPresentationKey {
            analysis,
            trace: TracePresentationKey::of_expression(text.clone(), *member),
        }),
        MarkerCurve::OtherRun(anchor) => Some(anchor.clone()),
    }
}

/// The name a marker's readers give the curve `anchor` names on the strip of
/// `analysis`: a signal of another run is named with its run.
pub(super) fn name(
    simulation: &crate::state::SimulationState,
    analysis: AnalysisPresentationKey,
    anchor: &WaveformPresentationKey,
) -> String {
    let signal = &anchor.trace.source_name;
    let other = (anchor.analysis != analysis).then(|| anchor.analysis.dataset_id());
    match other.and_then(|dataset| simulation.retained.run_by_dataset_id(dataset)) {
        Some(run) => format!("{signal} \u{b7} Run {}", run.id),
        None => signal.clone(),
    }
}
