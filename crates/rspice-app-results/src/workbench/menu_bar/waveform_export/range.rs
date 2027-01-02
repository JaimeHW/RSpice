//! The part of its coordinate an export writes of an analysis.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::ExportedSignals;
use crate::state::{AnalysisResult, AnalysisResultPayload, RetainedTrace};
use crate::workbench::documents::result_document::view_context::ResolvedResultView;
use crate::workbench::documents::result_document::{AnalysisPresentationKey, ResultsReads};
use rspice_results::result_presentation::ResultViewer;
use rspice_results::waveform::{RetainedWaveform, RowsWithin, WaveformValues};

/// The part of its coordinate an export writes of an analysis.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ExportedRange {
    #[default]
    All,
    /// What its plot shows.
    Visible,
    /// From one value to another, both included.
    Between(f64, f64),
}

impl ExportedRange {
    /// The range of the analysis `key`, `None` for all of it.
    pub(super) fn of(
        self,
        state: ResultsReads<'_>,
        key: AnalysisPresentationKey,
    ) -> Option<(f64, f64)> {
        match self {
            Self::All => None,
            Self::Visible => {
                rspice_results_ui::waves::stack::shared_x_view(&state.results.session, key)
            }
            Self::Between(start, stop) => Some((start, stop)),
        }
    }
}

/// The part of `analysis` its plot is zoomed in on, `None` while it shows the
/// whole of it.
pub(super) fn visible_range(
    state: ResultsReads<'_>,
    displayed: &ResolvedResultView,
    analysis: &AnalysisResult,
) -> Option<(f64, f64)> {
    let key = AnalysisPresentationKey::new(displayed.dataset_id, analysis);
    (displayed.viewer == ResultViewer::Waves)
        .then(|| ExportedRange::Visible.of(state, key))
        .flatten()
}

/// What an export writes of an analysis: which signals, and which part of
/// their coordinate.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Exported {
    pub signals: ExportedSignals,
    pub range: ExportedRange,
}

impl Exported {
    /// What is on the plot, over the whole coordinate.
    pub(super) const fn plotted() -> Self {
        Self {
            signals: ExportedSignals::Plotted,
            range: ExportedRange::All,
        }
    }
}

/// Keep what `analysis`, and the curves `calculated` from it, hold within
/// `range` of their coordinate: the samples there, both ends included, and
/// the events there with the state each node held into it. No stored sample
/// is read beyond the coordinate's own.
pub(super) fn keep_within(
    analysis: &mut AnalysisResult,
    calculated: &mut [RetainedTrace],
    range: (f64, f64),
) -> Result<(), String> {
    // Every signal of a run shares one coordinate, which is cut once. It is
    // held here, since its key names it only while it is.
    let mut cut: HashMap<_, (WaveformValues, RowsWithin, WaveformValues)> = HashMap::new();
    let mut written = 0;
    let traces = analysis.waveforms.iter_mut().chain(calculated);
    for waveform in traces.map(AsMut::<RetainedWaveform>::as_mut) {
        let (_, rows, within) = match cut.entry(waveform.x.sharing_key()) {
            Entry::Occupied(held) => held.into_mut(),
            Entry::Vacant(place) => {
                let rows = RowsWithin::of(&waveform.x, range)?;
                let within = rows.cut(&waveform.x)?;
                place.insert((waveform.x.clone(), rows, within))
            }
        };
        waveform.keep_rows(rows, within.clone())?;
        written = written.max(rows.len());
    }
    if written == 0 {
        return Err(format!(
            "'{}' has no sample in the range to export.",
            analysis.label
        ));
    }
    keep_events_within(analysis, range)
}

/// Keep the samples of `trace` within `range` of its coordinate.
pub(super) fn keep_trace_within(
    trace: &mut RetainedTrace,
    range: (f64, f64),
) -> Result<(), String> {
    let rows = RowsWithin::of(&trace.x, range)?;
    if rows.is_empty() {
        return Err(format!(
            "'{}' has no sample in the range to export.",
            trace.name
        ));
    }
    let x = rows.cut(&trace.x)?;
    trace.keep_rows(&rows, x)
}

/// How much of what it reads an export over a range writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Kept {
    pub written: usize,
    pub all: usize,
}

/// The samples within `range` of the longest signal of `waveforms`, and all
/// of its samples.
pub(super) fn samples_within<'a>(
    waveforms: impl Iterator<Item = &'a RetainedTrace>,
    range: Option<(f64, f64)>,
) -> Result<Kept, String> {
    let mut read = std::collections::HashSet::new();
    let mut kept = Kept { written: 0, all: 0 };
    for x in waveforms.map(|waveform| &waveform.x) {
        if !read.insert(x.sharing_key()) {
            continue;
        }
        let written = match range {
            Some(range) => RowsWithin::of(x, range)?.len(),
            None => x.len(),
        };
        kept.written = kept.written.max(written);
        kept.all = kept.all.max(x.len());
    }
    Ok(kept)
}

/// The events `analysis` holds.
pub(super) fn event_count(analysis: &AnalysisResult) -> usize {
    match &analysis.result_payload {
        Some(AnalysisResultPayload::TransientEvents {
            digital_traces,
            real_traces,
            ..
        }) => {
            let digital = digital_traces.iter().map(|trace| trace.points.len());
            let real = real_traces.iter().map(|trace| trace.points.len());
            digital.chain(real).sum()
        }
        _ => 0,
    }
}

/// Keep the events of `analysis` within `range`.
pub(super) fn keep_events_within(
    analysis: &mut AnalysisResult,
    (start, stop): (f64, f64),
) -> Result<(), String> {
    let Some(AnalysisResultPayload::TransientEvents {
        digital_traces,
        real_traces,
        ..
    }) = &mut analysis.result_payload
    else {
        return Ok(());
    };
    for trace in digital_traces {
        trace.points = trace
            .points
            .within(
                start,
                stop,
                |left, right| left.value_code == right.value_code,
                |mut point, time| {
                    point.time_s = time;
                    point
                },
            )
            .map_err(|failure| failure.to_string())?;
    }
    for trace in real_traces {
        trace.points = trace
            .points
            .within(
                start,
                stop,
                |left, right| left.value == right.value,
                |mut point, time| {
                    point.time_s = time;
                    point
                },
            )
            .map_err(|failure| failure.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AnalysisType;
    use rspice_results::events::{DigitalEventPointEvidence, DigitalEventTraceEvidence};

    /// A range of a transient holds its samples there, and its events there
    /// with the state each node held into it; a stored or shared time axis
    /// is still one.
    #[test]
    fn a_range_of_a_transient_opens_with_the_state_its_nodes_held_into_it() {
        let point = |time_s, value_code| DigitalEventPointEvidence { time_s, value_code };
        let times = WaveformValues::from((0..6).map(f64::from).collect::<Vec<_>>());
        let trace = |name: &str| {
            RetainedTrace::new(name, times.clone(), vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0], "")
        };
        let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![trace("V(a)"), trace("V(b)")]);
        analysis.result_payload = Some(AnalysisResultPayload::TransientEvents {
            current_impulses: None,
            voltage_impulses: None,
            digital_traces: vec![DigitalEventTraceEvidence {
                node_name: "q".to_owned(),
                points: vec![point(0.0, 0), point(1.0, 1), point(2.5, 0), point(5.0, 1)].into(),
            }],
            real_traces: Vec::new(),
            digital_buses: Vec::new(),
            hdl_sources: Vec::new(),
        });

        keep_within(&mut analysis, &mut [], (2.0, 4.0)).expect("it holds samples there");
        for waveform in &analysis.waveforms {
            assert_eq!(waveform.x.samples(..).collect::<Vec<_>>(), [2.0, 3.0, 4.0]);
            assert_eq!(waveform.y.samples(..).collect::<Vec<_>>(), [2.0, 3.0, 4.0]);
        }
        let [a, b] = &analysis.waveforms[..] else {
            unreachable!("two signals");
        };
        assert_eq!(a.x.sharing_key(), b.x.sharing_key());
        let Some(AnalysisResultPayload::TransientEvents { digital_traces, .. }) =
            &analysis.result_payload
        else {
            unreachable!("its events");
        };
        assert_eq!(
            digital_traces[0].points.to_vec(),
            [point(2.0, 1), point(2.5, 0)]
        );
        assert!(keep_within(&mut analysis, &mut [], (8.0, 9.0)).is_err());
    }
}
