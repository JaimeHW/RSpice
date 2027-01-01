//! Preflight over a saved analysis plan.
//!
//! Checks that a stored plan still describes something the current design
//! can run — that its saved outputs still exist, and that its analyses are
//! still available — before a run is allowed to start on it.

use super::*;

use crate::simulation::execution::PreparedTask;
use crate::simulation::plan::FrozenSimulationPlan;

impl SimulationController {
    /// Compile a candidate saved output through the same frozen-plan and
    /// prepared-task path used by run preflight. This intentionally does not
    /// consult mutable draft rows after the task specs have been prepared.
    pub fn saved_output_preflight(
        &self,
        model: &Model,
        output: &crate::state::SavedOutput,
    ) -> rspice_simulation::output_contract::SavedOutputPreflightReport {
        self.saved_outputs_preflight(model, std::slice::from_ref(output))
            .pop()
            .expect("single-output preflight always returns one report")
    }

    /// Compile an output table against one frozen plan/task projection. Model
    /// source sealing and spec construction happen once, independent of the
    /// number of rows rendered by Simulation Studio.
    pub fn saved_outputs_preflight(
        &self,
        model: &Model,
        outputs: &[crate::state::SavedOutput],
    ) -> Vec<rspice_simulation::output_contract::SavedOutputPreflightReport> {
        if outputs.is_empty() {
            return Vec::new();
        }
        let settings = model.settings_in_force();
        let tasks = Self::build_analysis_plan(&settings)
            .and_then(|plan| Self::build_queue_from_plan(model, &plan));
        let tasks = match tasks {
            Ok(tasks) => tasks,
            Err(errors) => {
                let errors = settings.explained(errors);
                return invalid_saved_output_reports(outputs.len(), errors.join("; "));
            }
        };
        outputs
            .iter()
            .map(|output| {
                rspice_simulation::output_contract::preflight_saved_output(
                    output,
                    tasks
                        .iter()
                        .map(|task| (task.instance_id(), &task.queued_analysis().spec)),
                )
            })
            .collect()
    }

    /// The most the open test's run writes: every value it keeps at full
    /// width, over every point it keeps, the Save panel's "up to" figure.
    /// Run weighs it against the room on the results drive before the run
    /// starts. `None` when the test or the design does not resolve.
    #[must_use]
    pub fn run_size_bound(model: &Model) -> Option<u64> {
        use rspice_simulation::output_contract::save_census::{SaveCensus, kept_bytes};
        let plan_id = model.sim_setup.stable_analysis_plan().ok()?.id();
        let payload = model.workspace.content.plan_data(plan_id)?;
        let occurrences = model.simulation_occurrence_nets().ok()?;
        let (points, _) = Self::points_kept(model)?;
        let policy = &model.sim_setup.save_policy;
        let outputs = payload
            .saved_outputs
            .iter()
            .filter(|output| output.save)
            .count() as u64;
        let signals = SaveCensus::new(&occurrences)
            .kept_signals(policy, &payload.save_blocks, &occurrences)
            .saturating_add(outputs);
        Some(kept_bytes(signals, policy.precision.value_bytes(), points))
    }

    /// What each analysis the plan runs keeps, for the Save panel's size:
    /// its own points (a transient's at the plan's fixed interval, when it
    /// keeps points at one) times the Run Set points it runs at, in the
    /// plan's order, and the workload the capture ledger prices the outputs
    /// over. `None` when the plan does not prepare.
    pub fn save_points(
        &self,
        model: &Model,
    ) -> Option<(Vec<u64>, rspice_simulation::capture_ledger::CaptureWorkload)> {
        Self::points_kept(model)
    }

    /// [`Self::save_points`], which reads only the model.
    fn points_kept(
        model: &Model,
    ) -> Option<(Vec<u64>, rspice_simulation::capture_ledger::CaptureWorkload)> {
        let plan = Self::build_analysis_plan(&model.settings_in_force()).ok()?;
        let tasks = Self::build_queue_from_plan(model, &plan).ok()?;
        let workload = rspice_simulation::capture_ledger::plan_capture_workload(
            &model.sim_setup.run_set,
            &model.nominal().point,
            tasks.iter().map(|task| (task.instance_id(), task.run_at())),
        );
        let policy = &model.sim_setup.save_policy;
        let interval = (policy.kept_points
            == rspice_simulation_contract::output_policy::KeptPoints::FixedInterval)
            .then_some(policy.interval)
            .flatten();
        let of_one_point = |task: &PreparedTask| {
            rspice_simulation::output_contract::analysis_point_count(
                &task.queued_analysis().spec,
                interval,
            )
            .unwrap_or(1)
        };
        let mut most = tasks.iter().map(of_one_point).collect::<Vec<_>>();
        for moved in Self::queues_at_the_ends(model) {
            for (at, task) in moved.iter().enumerate() {
                if let Some(most) = most.get_mut(at) {
                    *most = (*most).max(of_one_point(task));
                }
            }
        }
        let points = tasks
            .iter()
            .zip(most)
            .map(|(task, most)| most.saturating_mul(workload.points_for(task.instance_id())))
            .collect();
        Some((points, workload))
    }

    /// The open test's queue at the ends of the rows that move a field of
    /// its analyses, where the points of a run differ most: none where no
    /// row does. A point that does not prepare keeps nothing, and is left
    /// out.
    fn queues_at_the_ends(model: &Model) -> Vec<Vec<PreparedTask>> {
        let setup = &model.sim_setup;
        let Ok(authored) = setup.stable_analysis_plan() else {
            return Vec::new();
        };
        if model.settings_in_force().worked_out_stamp().is_none() {
            return Vec::new();
        }
        let (variables, cards) = (model.test_variables(), model.deck_param_cards());
        let Some(values) = rspice_simulation::point_values::PointValues::of(
            authored,
            &setup.run_set,
            &variables,
            &cards,
            setup.reference_pvt.temperature_celsius,
        ) else {
            return Vec::new();
        };
        let mut moved = setup.setup.clone();
        values
            .ends(&setup.run_set)
            .iter()
            .filter_map(|given| {
                moved.analysis_plan = Some(values.plan_at(given).plan);
                let plan = Self::build_analysis_plan(&moved).ok()?;
                Self::queue_under(model, &moved, &plan).ok()
            })
            .collect()
    }

    pub(super) fn build_analysis_plan(
        state: &SimulationSetup,
    ) -> Result<FrozenSimulationPlan, Vec<String>> {
        crate::simulation::execution::preparation::build_analysis_plan(state)
    }

    pub(super) fn build_queue_from_plan(
        model: &Model,
        plan: &FrozenSimulationPlan,
    ) -> Result<Vec<PreparedTask>, Vec<String>> {
        Self::queue_under(model, &model.settings_in_force(), plan)
    }

    fn queue_under(
        model: &Model,
        setup: &SimulationSetup,
        plan: &FrozenSimulationPlan,
    ) -> Result<Vec<PreparedTask>, Vec<String>> {
        crate::simulation::execution::prepare_plan_tasks(
            analysis_inputs_under(model, setup),
            plan,
            &model.simulation.retained.imported_transient_checkpoints,
            model.design_file(),
            None,
        )
    }
}

fn invalid_saved_output_reports(
    count: usize,
    reason: impl Into<String>,
) -> Vec<rspice_simulation::output_contract::SavedOutputPreflightReport> {
    let report = rspice_simulation::output_contract::SavedOutputPreflightReport::invalid(reason);
    vec![report; count]
}

#[cfg(test)]
mod tests;
