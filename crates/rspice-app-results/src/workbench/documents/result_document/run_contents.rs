//! What the waveform caches were built from: the results of each run they
//! read, held so that a change of one of them is told from a change of any
//! other run of the history. While a run goes on, the history changes many
//! times a second and the runs that ended do not.

use std::collections::HashMap;

use crate::product::DatasetId;
use crate::state::{
    AnalysisResult, AnalysisResultFamilyMetadata, AnalysisResultPayload, AnalysisType,
    RetainedTrace, SimulationRun,
};
use rspice_results::waveform::WaveformValues;

/// The runs the waveform caches read, as they last read them.
#[derive(Debug, Clone, Default)]
pub(super) struct RunContents {
    runs: HashMap<DatasetId, HeldRun>,
    /// The number given last. An analysis takes the next one when it is read
    /// first and each time it changes, so no two contents share a number.
    given: u64,
}

#[derive(Debug, Clone)]
struct HeldRun {
    label: String,
    /// Whether its curves were drawn, rather than read by an expression
    /// that names the run.
    drawn: bool,
    analyses: Vec<HeldAnalysis>,
}

/// An analysis as the caches read it. Its columns are held too, so that no
/// other column is ever found at the place of one of them.
#[derive(Debug, Clone)]
struct HeldAnalysis {
    number: u64,
    id: u64,
    analysis_type: AnalysisType,
    label: String,
    timestamp: f64,
    success: bool,
    error_message: Option<String>,
    /// Whether its samples were waiting for the first check of the file that
    /// keeps them, and so could not be read yet.
    unchecked: bool,
    family_metadata: Option<AnalysisResultFamilyMetadata>,
    result_payload: Option<AnalysisResultPayload>,
    waveforms: Vec<RetainedTrace>,
}

/// What changed of the runs held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ContentChange {
    /// The results of a run whose curves were drawn.
    pub(super) results: bool,
    /// The name of one.
    pub(super) names: bool,
}

impl RunContents {
    /// Compare the runs held with `history`, which changed. One that changed
    /// is read again while `drawn` says its curves are drawn, and let go
    /// otherwise.
    pub(super) fn refresh(
        &mut self,
        history: &[SimulationRun],
        drawn: impl Fn(DatasetId) -> bool,
    ) -> ContentChange {
        let Self { runs, given } = self;
        let mut change = ContentChange::default();
        runs.retain(|dataset, held| {
            let run = history.iter().find(|run| run.dataset_id == *dataset);
            if let Some(run) = run.filter(|run| held.holds(run)) {
                if held.label != run.label {
                    held.label.clone_from(&run.label);
                    change.names |= held.drawn;
                }
                return true;
            }
            change.results |= held.drawn;
            let Some(run) = run.filter(|run| drawn(run.dataset_id)) else {
                return false;
            };
            *held = HeldRun::read(run, true, Some(held), given);
            true
        });
        change
    }

    /// Hold `run`, whose curves are drawn.
    pub(super) fn draw(&mut self, run: &SimulationRun) {
        self.hold(run).drawn = true;
    }

    /// The number of what `analysis` of `run` holds. It moves when that
    /// changes, and with nothing else.
    pub(super) fn analysis(&mut self, run: &SimulationRun, analysis: usize) -> Option<u64> {
        let held = self.hold(run).analyses.get(analysis)?;
        Some(held.number)
    }

    /// The numbers of everything `run` holds.
    pub(super) fn run(&mut self, run: &SimulationRun) -> Vec<u64> {
        let held = self.hold(run);
        held.analyses.iter().map(|held| held.number).collect()
    }

    fn hold(&mut self, run: &SimulationRun) -> &mut HeldRun {
        let given = &mut self.given;
        self.runs
            .entry(run.dataset_id)
            .or_insert_with(|| HeldRun::read(run, false, None, given))
    }
}

impl HeldRun {
    /// `run` as it stands. An analysis that is as `before` held it keeps its
    /// number.
    fn read(run: &SimulationRun, drawn: bool, before: Option<&Self>, given: &mut u64) -> Self {
        let before = before.map_or(&[][..], |before| before.analyses.as_slice());
        Self {
            label: run.label.clone(),
            drawn,
            analyses: run
                .analyses
                .iter()
                .enumerate()
                .map(|(index, analysis)| {
                    if let Some(held) = before.get(index).filter(|held| held.holds(analysis)) {
                        return held.clone();
                    }
                    *given += 1;
                    HeldAnalysis::read(analysis, *given)
                })
                .collect(),
        }
    }

    fn holds(&self, run: &SimulationRun) -> bool {
        self.analyses.len() == run.analyses.len()
            && self
                .analyses
                .iter()
                .zip(&run.analyses)
                .all(|(held, analysis)| held.holds(analysis))
    }
}

impl HeldAnalysis {
    fn read(analysis: &AnalysisResult, number: u64) -> Self {
        Self {
            number,
            id: analysis.id,
            analysis_type: analysis.analysis_type,
            label: analysis.label.clone(),
            timestamp: analysis.timestamp,
            success: analysis.success,
            error_message: analysis.error_message.clone(),
            unchecked: awaits_check(analysis),
            family_metadata: analysis.family_metadata.clone(),
            result_payload: analysis.result_payload.clone(),
            waveforms: analysis.waveforms.clone(),
        }
    }

    fn holds(&self, analysis: &AnalysisResult) -> bool {
        self.id == analysis.id
            && self.analysis_type == analysis.analysis_type
            && self.timestamp.to_bits() == analysis.timestamp.to_bits()
            && self.success == analysis.success
            && self.label == analysis.label
            && self.error_message == analysis.error_message
            && (!self.unchecked || awaits_check(analysis))
            && self.waveforms.len() == analysis.waveforms.len()
            && self
                .waveforms
                .iter()
                .zip(&analysis.waveforms)
                .all(|(held, waveform)| same_trace(held, waveform))
            && self.family_metadata == analysis.family_metadata
            && self.result_payload == analysis.result_payload
    }
}

/// Whether the samples of `analysis` wait for the first check of their file.
fn awaits_check(analysis: &AnalysisResult) -> bool {
    crate::state::run_store::checking_progress([&analysis.data]).is_some()
}

/// Whether both are one signal over the same columns, reading none of them.
fn same_trace(left: &RetainedTrace, right: &RetainedTrace) -> bool {
    let same = WaveformValues::ptr_eq;
    same(&left.x, &right.x)
        && same(&left.y, &right.y)
        && left.visible == right.visible
        && left.name == right.name
        && left.unit == right.unit
        && left.color == right.color
        && match (&left.complex, &right.complex) {
            (None, None) => true,
            (Some(left), Some(right)) => {
                same(&left.real, &right.real)
                    && same(&left.imag, &right.imag)
                    && left.source_name == right.source_name
            }
            _ => false,
        }
}
