//! The runs the project's tests compare others against.
//!
//! A test's reference run is kept for as long as the test names it: no limit
//! on kept runs drops it, clearing the history keeps it, and it cannot be
//! deleted. That is read from the tests and never written on the run, so a
//! run is let go the moment no test names it, by another choice or by Undo,
//! and a run the reader pinned stays pinned whatever the tests do.

use std::collections::HashSet;

use super::Model;
use crate::product::{DatasetId, RunId};
use crate::state::SimulationRun;

impl Model {
    /// The names of the tests whose reference run is `run`.
    #[must_use]
    pub fn tests_comparing_with(&self, run: RunId) -> Vec<String> {
        self.workspace
            .content
            .simulation_plan_payloads
            .iter()
            .filter(|record| record.payload.regression_baseline_run == Some(run))
            .filter_map(|record| self.sim_setup.plan_name(record.plan_id))
            .map(ToString::to_string)
            .collect()
    }

    /// Whether `run` is kept whatever the limit on kept runs: the reader
    /// pinned it, or a test compares others against it.
    #[must_use]
    pub fn run_is_kept(&self, run: &SimulationRun) -> bool {
        run.retention().is_pinned() || !self.tests_comparing_with(run.run_id).is_empty()
    }

    /// The datasets of the runs something in the project stands on: those
    /// the saved result documents read, and the tests' reference runs.
    #[must_use]
    pub fn datasets_in_use(&self) -> HashSet<DatasetId> {
        let mut used = self.document_read_datasets();
        used.extend(
            self.simulation
                .retained
                .runs
                .iter()
                .filter(|run| !self.tests_comparing_with(run.run_id).is_empty())
                .map(|run| run.dataset_id),
        );
        used
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::RunRetention;

    /// The limit on kept runs spares the run a test compares against for as
    /// long as the test names it, and a run the reader pinned in any case.
    #[test]
    fn a_reference_run_is_kept_only_while_a_test_names_it() {
        let mut model = Model::session_start();
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .expect("the default test")
            .id();
        let runs: Vec<_> = (1..=4).rev().map(SimulationRun::new).collect();
        let ids: Vec<_> = runs.iter().map(|run| run.run_id).collect();
        let (pinned, second, first) = (ids[1], ids[2], ids[3]);
        model.simulation.retained.runs = runs.into();
        model.simulation.retained.retained_dataset_limit = Some(1);
        model
            .simulation
            .set_run_retention(pinned, RunRetention::GoldenBaseline);
        let refer = |model: &mut Model, run| {
            model
                .workspace
                .content
                .ensure_active_plan_data(plan)
                .regression_baseline_run = run;
        };
        let kept = |model: &mut Model| {
            model.hold_datasets_in_use();
            model.simulation.prune_runs_outside_tests();
            let runs = &model.simulation.retained.runs;
            runs.iter().map(|run| run.run_id).collect::<Vec<_>>()
        };

        refer(&mut model, Some(first));
        assert!(!model.tests_comparing_with(first).is_empty());
        assert_eq!(kept(&mut model), [ids[0], pinned, first], "{second} went");

        refer(&mut model, Some(pinned));
        assert_eq!(kept(&mut model), [ids[0], pinned]);
        refer(&mut model, None);
        assert_eq!(kept(&mut model), [ids[0], pinned], "the reader pinned it");
    }
}
