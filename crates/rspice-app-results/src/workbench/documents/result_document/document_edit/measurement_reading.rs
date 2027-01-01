//! What a kept measurement reads.
//!
//! A measurement keeps its definition (an expression, the window it is read
//! over and, over a family, the statistic it reports), never a value. Each
//! time it is shown it is read again from the run shown, through its
//! window, as EZwave's measurement tool and ADE's outputs read theirs, so a
//! re-run, an overlaid run or a zoom changes what it reads and nothing goes
//! stale.

use rspice_results::visualization_document::{
    FamilyMeasurementSummary, FamilyStatistic, Measurement, MeasurementWindow,
};

use super::*;

/// What a kept measurement read on one run.
#[derive(Debug, Clone, PartialEq)]
pub struct KeptReading {
    /// The number it reports: its value, or over a family the statistic it
    /// names.
    pub value: f64,
    /// The unit the value reads in; `%` for a yield.
    pub unit: String,
    /// Over a family, what its members read.
    pub family: Option<FamilyMeasurementSummary>,
    /// Why the value is not decided: it reads past the end of a run that was
    /// cut short, so it is what the part that was solved gives.
    pub open: Option<String>,
}

impl KeptReading {
    /// `text`, the value as the page prints it, marked where it is not
    /// decided.
    pub fn marked(&self, text: String) -> String {
        match self.open {
            Some(_) => rspice_results::cut_short::undecided(&text),
            None => text,
        }
    }
}

/// What `measurement`, kept by `document`, reads on `run`: on the analysis
/// of `run` its pane reads, over its window. The error states why it reads
/// nothing there.
pub fn read_kept(
    state: ResultsReads<'_>,
    document: &VisualizationDocument,
    measurement: &Measurement,
    run: &SimulationRun,
) -> Result<KeptReading, String> {
    let expression = measurement
        .expression
        .as_deref()
        .ok_or_else(|| "This measurement names no expression.".to_owned())?;
    let analysis = pane_analysis(document, measurement.pane_id, run)
        .ok_or_else(|| "This run has no such analysis.".to_owned())?;
    let unit = || {
        super::super::waves::measurement_unit(
            expression,
            analysis,
            analysis.waveform_coordinate_unit().unwrap_or_default(),
        )
        .unwrap_or_default()
    };
    if let Some(family) = measurement.family {
        if measurement.window != MeasurementWindow::WholeRecord {
            return Err("A family measurement reads each member's whole record.".to_owned());
        }
        let summary = super::measurement::family_reading(run, analysis, expression, family)?;
        let value = summary
            .statistic_value()
            .ok_or_else(|| "The family has no value for that statistic.".to_owned())?;
        return Ok(KeptReading {
            value,
            unit: if family.statistic == FamilyStatistic::Yield {
                "%".to_owned()
            } else {
                unit()
            },
            family: Some(summary),
            open: why_open(analysis, expression, None),
        });
    }
    let window = window(state, measurement.window, run, analysis)?;
    Ok(KeptReading {
        value: if window.is_none() {
            super::measurement::whole_reading(state, run, analysis, expression)?
        } else {
            super::measurement::evaluate_over(analysis, expression, window)?
        },
        unit: unit(),
        family: None,
        open: why_open(analysis, expression, window),
    })
}

/// Why what `expression` reads on `analysis` over `window`, or over every
/// sample, is not decided: the run was cut short, and it reads on.
fn why_open(
    analysis: &AnalysisResult,
    expression: &str,
    window: Option<(f64, f64)>,
) -> Option<String> {
    let cut = analysis.checks.cut_short.as_ref()?;
    if window.is_some_and(|(_, to)| to <= cut.last_time) {
        return None;
    }
    let expression = crate::analysis::calculator::parser::try_parse(expression).ok()?;
    cut.leaves_open(&expression, true).then(|| cut.reason())
}

/// The part of the x-axis a measurement over `window` reads on `analysis`
/// of `run`; `None` for every sample.
fn window(
    state: ResultsReads<'_>,
    window: MeasurementWindow,
    run: &SimulationRun,
    analysis: &AnalysisResult,
) -> Result<Option<(f64, f64)>, String> {
    let session = &state.results.session;
    match window {
        MeasurementWindow::WholeRecord => Ok(None),
        // Unzoomed, the strip shows the whole record.
        MeasurementWindow::VisibleRange => Ok(rspice_results_ui::waves::stack::shared_x_view(
            session,
            super::super::AnalysisPresentationKey::new(run.dataset_id, analysis),
        )),
        MeasurementWindow::BetweenCursors => {
            let place = run
                .analyses
                .iter()
                .position(|candidate| std::ptr::eq(candidate, analysis));
            let on_strip = session
                .cursor_strip
                .is_none_or(|strip| Some(strip) == place);
            match (session.cursors.a, session.cursors.b) {
                (Some(a), Some(b)) if on_strip && a != b => Ok(Some((a.min(b), a.max(b)))),
                _ => Err("Place cursors A and B on this strip to read between them.".to_owned()),
            }
        }
    }
}

/// What a reading over the visible range or between the cursors depends on
/// beyond the data and the view: where the strips are zoomed and where the
/// cursors stand.
pub(crate) fn window_version(state: ResultsReads<'_>) -> u64 {
    use std::hash::{Hash, Hasher};
    let session = &state.results.session;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    session.cursor_strip.hash(&mut hasher);
    for cursor in [session.cursors.a, session.cursors.b] {
        cursor.map(f64::to_bits).hash(&mut hasher);
    }
    if let Some(run) = state.model.simulation.active_run() {
        for analysis in &run.analyses {
            let key = super::super::AnalysisPresentationKey::new(run.dataset_id, analysis);
            rspice_results_ui::waves::stack::shared_x_view(session, key)
                .map(|(from, to)| (from.to_bits(), to.to_bits()))
                .hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The analysis of `run` that `document`'s pane `pane_id` reads: the one
/// its binding names, which every run of a plan solves.
pub(super) fn pane_analysis<'a>(
    document: &VisualizationDocument,
    pane_id: PaneId,
    run: &'a SimulationRun,
) -> Option<&'a AnalysisResult> {
    let binding = document
        .panes()
        .iter()
        .find(|pane| pane.id == pane_id)?
        .binding?;
    run.analyses.iter().find(|analysis| {
        super::super::create_document::source_analysis_identity(run, analysis)
            == binding.analysis_id
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a run that was cut short, a reading of the whole record is not
    /// decided; one that ends within the part that was solved is, as is one
    /// of an event that was found there.
    #[test]
    fn a_kept_reading_past_the_end_of_a_cut_short_run_is_not_decided() {
        let mut analysis = AnalysisResult::new(1, crate::state::AnalysisType::Transient, "TRAN");
        assert_eq!(why_open(&analysis, "max(V(out))", None), None);
        analysis.checks.cut_short = Some(rspice_results::cut_short::CutShort {
            last_time: 1.2e-3,
            stop_time: 5e-3,
            measurements: Vec::new(),
            assertions: Vec::new(),
        });
        let why = "the transient stopped at 1.2 ms of 5 ms, because its results had no more room";
        for window in [None, Some((0.0, 2e-3))] {
            let open = why_open(&analysis, "max(V(out))", window);
            assert_eq!(open.as_deref(), Some(why), "{window:?}");
        }
        assert_eq!(why_open(&analysis, "max(V(out))", Some((0.0, 1e-3))), None);
        assert_eq!(why_open(&analysis, "cross(V(out), 0.5)", None), None);
    }
}
