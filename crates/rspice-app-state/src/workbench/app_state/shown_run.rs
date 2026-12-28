//! Whether a run just made takes the place of the run shown.

use rspice_results::visualization_document::{ResultDocumentTrackingMode, WorkingViewSource};

use crate::state::SimulationRun;
use crate::workbench::app_state::model::Model;

impl Model {
    /// The run `sequence` started: show it on every page, so it is read as it
    /// is solved, and return whether it is shown.
    ///
    /// It takes the place of whatever was shown, but for two cases. A reader
    /// who picked an older run of the same test, or of the same deck, reads
    /// on in it. And the tests of one set run without showing over each
    /// other: a run of a set takes the place of an earlier run of its own
    /// test, or, from a run no test made, of the open test's.
    pub fn show_started_run(&mut self, sequence: u64) -> bool {
        self.show_made_run(sequence, |model, run, shown| {
            run.campaign_membership().is_none()
                || (matches!(
                    WorkingViewSource::of(shown),
                    WorkingViewSource::Imported { .. }
                ) && model.is_run_of_open_test(run))
        })
    }

    /// The run `sequence` ended: show it on every page where an earlier run of
    /// its test, or of its deck, is shown that the reader did not pick, and
    /// return whether it is shown. A run of another test the reader turned to
    /// meanwhile stays.
    pub fn show_ended_run(&mut self, sequence: u64) -> bool {
        self.show_made_run(sequence, |_, _, _| false)
    }

    /// Show the run `sequence`, one just made, unless the run shown holds its
    /// place; `over_another` says whether it takes the place of a run made by
    /// something else.
    fn show_made_run(
        &mut self,
        sequence: u64,
        over_another: impl FnOnce(&Self, &SimulationRun, &SimulationRun) -> bool,
    ) -> bool {
        let Some(run) = self.simulation.retained.run_by_sequence(sequence) else {
            return false;
        };
        let run_id = run.run_id;
        let takes = match self.simulation.reader_run() {
            None => true,
            Some(shown) if shown.run_id == run_id => return true,
            Some(shown) if WorkingViewSource::of(shown) == WorkingViewSource::of(run) => {
                !self.is_run_picked(shown)
            }
            Some(shown) => over_another(self, run, shown),
        };
        if takes {
            self.simulation.show_made_run(run_id);
        }
        takes
    }

    /// Whether the reader picked `run` over newer runs of its test or deck,
    /// which keeps the view of them on it.
    fn is_run_picked(&self, run: &SimulationRun) -> bool {
        let source = WorkingViewSource::of(run);
        self.workspace
            .content
            .visualization_documents
            .iter()
            .find(|document| document.working_view() == Some(source))
            .is_some_and(|view| {
                view.tracking().mode == ResultDocumentTrackingMode::Pinned
                    && view.panes().iter().any(|pane| {
                        pane.binding
                            .is_some_and(|bound| bound.dataset.dataset_id == run.dataset_id)
                    })
            })
    }

    fn is_run_of_open_test(&self, run: &SimulationRun) -> bool {
        let of_run = run
            .prepared_receipt()
            .and_then(|receipt| receipt.simulation_plan_id());
        of_run.is_some()
            && of_run
                == self
                    .sim_setup
                    .stable_analysis_plan()
                    .ok()
                    .map(|plan| plan.id())
    }
}
