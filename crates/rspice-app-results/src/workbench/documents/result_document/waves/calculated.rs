//! The calculated curves of a plot, for an export to write beside the signals.
//!
//! An export names them, counts them and checks where they stand on the frame, reading nothing;
//! it evaluates them where it reads its samples, over every sample of the analysis.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::state::{AnalysisResult, RetainedTrace};
use crate::workbench::documents::result_document::ResultsReads;
use rspice_results::waveform::WaveformValues;

/// The calculated curves on the plot of `analysis`, in the order its strip lists them.
pub(crate) fn plotted_expressions<'a>(
    state: ResultsReads<'a>,
    analysis: AnalysisPresentationKey,
) -> impl Iterator<Item = &'a ExprTrace> {
    let expressions = state.results.session.analysis_exprs.get(&analysis);
    expressions
        .into_iter()
        .flatten()
        .filter(|expression| expression.visible)
}

/// One calculated curve, held for an export's job to evaluate.
#[derive(Debug, Clone)]
pub(crate) struct CalculatedCurve {
    unit: Option<String>,
    axis: WaveformValues,
    work: Arc<ExpressionWork>,
}

impl CalculatedCurve {
    /// Hold what `expression`, plotted on `analysis` of the shown run, is evaluated from: the
    /// unit its reader declared or unit algebra states, the strip's cursors, markers and buses,
    /// and the runs it can name.
    pub(crate) fn of(
        state: ResultsReads<'_>,
        analysis: &AnalysisResult,
        expression: &ExprTrace,
    ) -> Result<Self, String> {
        let gone = || format!("{}: its analysis is no longer shown", expression.text);
        let run = state.model.simulation.active_run().ok_or_else(gone)?;
        let index = run
            .analyses
            .iter()
            .position(|shown| shown.id == analysis.id)
            .ok_or_else(gone)?;
        let key = AnalysisPresentationKey::new(run.dataset_id, analysis);
        let session = &state.results.session;
        let work = ExpressionWork::gather(
            &state.model.simulation,
            (index, pinned(state).0),
            &expression.text,
            (None, expression.complex_policy),
            session.event_lanes.get(&key),
            &Places::of(state, (key, index), None),
        )
        .map_err(|error| format!("{}: {error}", expression.text))?;
        Ok(Self {
            unit: unit_of(state, analysis, key, &expression.text),
            axis: axis_of(analysis),
            work: Arc::new(work),
        })
    }

    /// The curve's samples as a signal of its analysis, named by its text, or why it has none.
    /// A level, such as an average, stands at every point of the analysis' own axis.
    pub(crate) fn evaluate(&self, stop: &AtomicBool) -> Result<RetainedTrace, String> {
        let text = self.work.text();
        let evaluated = self
            .work
            .evaluate(stop)
            .map_err(|error| format!("{text}: {error}"))?;
        let [output] = <[_; 1]>::try_from(evaluated)
            .map_err(|_| format!("{text}: it makes more than one curve"))?;
        let mut curve = output.waveform;
        if let Some(level) = level_of(&curve) {
            let over = |value: f64| WaveformValues::from(vec![value; self.axis.len()]);
            curve.x = self.axis.clone();
            curve.y = over(level.0);
            if let (Some(complex), Some((real, imag))) = (curve.complex.as_mut(), level.1) {
                complex.real = over(real);
                complex.imag = over(imag);
            }
        }
        curve.name = text.to_owned();
        if let Some(complex) = curve.complex.as_mut() {
            complex.source_name = text.to_owned();
        }
        curve.unit = self.unit.clone();
        Ok(curve)
    }
}

/// What stands for `expression` before it is evaluated: its name, its unit and the axis of its
/// analysis, with that axis for its samples.
pub(crate) fn expression_outline(
    state: ResultsReads<'_>,
    dataset: crate::product::DatasetId,
    analysis: &AnalysisResult,
    expression: &ExprTrace,
) -> RetainedTrace {
    let axis = axis_of(analysis);
    let mut outline = crate::state::RetainedTrace::new(
        expression.text.as_str(),
        axis.clone(),
        axis,
        String::new(),
    );
    let key = AnalysisPresentationKey::new(dataset, analysis);
    outline.unit = unit_of(state, analysis, key, &expression.text);
    outline
}

fn axis_of(analysis: &AnalysisResult) -> WaveformValues {
    analysis
        .waveforms
        .first()
        .map(|waveform| waveform.x.clone())
        .unwrap_or_default()
}

/// The unit the curve's pane states: `1` for a plain number, `None` where none can be stated.
fn unit_of(
    state: ResultsReads<'_>,
    analysis: &AnalysisResult,
    key: AnalysisPresentationKey,
    text: &str,
) -> Option<String> {
    let declared = state
        .results
        .session
        .expression_units
        .get(&(key, text.to_owned()));
    let unit = match declared {
        Some(unit) => unit.clone(),
        None => expression_unit(
            text,
            analysis,
            analysis.waveform_coordinate_unit().unwrap_or_default(),
        )
        .ok()?,
    };
    Some(if unit.is_empty() {
        "1".to_owned()
    } else {
        unit
    })
}

/// The one value of a curve that is a level drawn from one end of its axis to the other, with
/// its real and imaginary parts where it has them.
fn level_of(curve: &RetainedTrace) -> Option<(f64, Option<(f64, f64)>)> {
    if curve.x.len() != 2 {
        return None;
    }
    let level = |values: &WaveformValues| {
        let (first, last) = values.ends()?;
        (values.len() == 2 && first == last).then_some(first)
    };
    let parts = match &curve.complex {
        Some(complex) => Some((level(&complex.real)?, level(&complex.imag)?)),
        None => None,
    };
    Some((level(&curve.y)?, parts))
}
