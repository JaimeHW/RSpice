//! Which Monte Carlo trials a kept run holds. The run chip asks on every
//! frame, and a run can keep tens of thousands of them, so a run's trials
//! are read once for each change of the kept runs.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::product::RunId;
use crate::state::{RunHistory, RunHistoryRevision, SimulationRun};

/// The trials of one run.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::workbench) struct RunTrials {
    /// How many gave a result.
    pub(in crate::workbench) ran: usize,
    /// The ones with a result that did not fail, in order.
    solved: Vec<u64>,
}

impl RunTrials {
    fn of(run: &SimulationRun) -> Self {
        let numbers = |solved: bool| {
            let mut numbers = run
                .analyses
                .iter()
                .filter(|analysis| !solved || analysis.error_message.is_none())
                .filter_map(|analysis| Some(analysis.trial()?.number))
                .collect::<Vec<_>>();
            numbers.sort_unstable();
            numbers.dedup();
            numbers
        };
        Self {
            ran: numbers(false).len(),
            solved: numbers(true),
        }
    }

    /// The first trial from `first` on that the run did not solve.
    pub(in crate::workbench) fn first_unsolved(&self, first: u64) -> u64 {
        let from = self.solved.partition_point(|trial| *trial < first);
        let held = &self.solved[from..];
        // The trials rise by one at least, so those without a gap before
        // them lead the rest.
        let (mut whole, mut end) = (0, held.len());
        while whole < end {
            let middle = whole + (end - whole) / 2;
            if held[middle] == first + middle as u64 {
                whole = middle + 1;
            } else {
                end = middle;
            }
        }
        first + whole as u64
    }
}

/// The trials read so far of the runs as they stand at one revision.
type Kept = (RunHistoryRevision, HashMap<RunId, Rc<RunTrials>>);

thread_local! {
    /// A revision is never another history's or a later one's while it is
    /// held, so what it answers for is exactly the runs it was read at.
    static KEPT: RefCell<Option<Kept>> = const { RefCell::new(None) };
}

/// The trials of `run`, one of `runs`.
pub(in crate::workbench) fn run_trials(runs: &RunHistory, run: &SimulationRun) -> Rc<RunTrials> {
    let revision = runs.revision();
    KEPT.with_borrow_mut(|kept| {
        if kept
            .as_ref()
            .is_some_and(|(read_at, _)| *read_at != revision)
        {
            *kept = None;
        }
        let (_, trials) = kept.get_or_insert_with(|| (revision, HashMap::new()));
        Rc::clone(
            trials
                .entry(run.run_id)
                .or_insert_with(|| Rc::new(RunTrials::of(run))),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
    use crate::state::{
        AnalysisResult, AnalysisResultProvenance, AnalysisResultPvtPoint, AnalysisType,
        SimulationState,
    };
    use rspice_results::provenance::AnalysisResultTrial;

    fn trial(number: u64, error: Option<&str>) -> AnalysisResult {
        let point = AnalysisResultPvtPoint::new("", None, 27.0, None, false)
            .expect("a point")
            .with_trial(Some(AnalysisResultTrial { number, seed: 1 }));
        let provenance = AnalysisResultProvenance::new(
            AnalysisInstanceId::new(),
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([1; 32]),
            Vec::new(),
        )
        .expect("a source")
        .with_pvt_point(Some(point));
        let mut analysis = AnalysisResult::new(number, AnalysisType::Transient, "Transient")
            .with_provenance(provenance);
        analysis.error_message = error.map(str::to_owned);
        analysis
    }

    /// A run's trials are counted once each, the first one not solved is
    /// found from any trial on, and both follow the run as it changes.
    #[test]
    fn a_runs_trials_are_read_again_once_it_changes() {
        let mut state = SimulationState::default();
        let run = state.start_imported_run().expect("a run");
        for (number, error) in [
            (1, None),
            (2, None),
            (2, None),
            (3, Some("no convergence")),
            (4, None),
            (5, None),
        ] {
            run.keep_analysis(trial(number, error));
        }
        let runs = &mut state.retained.runs;
        let read = run_trials(runs, &runs[0]);
        assert_eq!(read.ran, 5);
        for (first, unsolved) in [(0, 0), (1, 3), (2, 3), (3, 3), (4, 6), (6, 6), (9, 9)] {
            assert_eq!(read.first_unsolved(first), unsolved, "from {first}");
        }
        assert!(Rc::ptr_eq(&read, &run_trials(runs, &runs[0])));

        runs[0].keep_analysis(trial(3, None));
        let read = run_trials(runs, &runs[0]);
        assert_eq!((read.ran, read.first_unsolved(1)), (5, 6));
    }
}
