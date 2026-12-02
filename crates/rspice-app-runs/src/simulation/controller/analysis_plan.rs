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
        let plan = match Self::build_analysis_plan(&model.sim_setup) {
            Ok(plan) => plan,
            Err(errors) => {
                return invalid_saved_output_reports(outputs.len(), errors.join("; "));
            }
        };
        let tasks = match Self::build_queue_from_plan(model, &plan) {
            Ok(tasks) => tasks,
            Err(errors) => {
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
        let plan = Self::build_analysis_plan(&model.sim_setup).ok()?;
        let tasks = Self::build_queue_from_plan(model, &plan).ok()?;
        let workload = rspice_simulation::capture_ledger::plan_capture_workload(
            &model.sim_setup.run_set,
            model.sim_setup.reference_pvt,
            tasks.iter().map(|task| (task.instance_id(), task.run_at())),
        );
        let policy = &model.sim_setup.save_policy;
        let interval = (policy.kept_points
            == rspice_simulation_contract::output_policy::KeptPoints::FixedInterval)
            .then_some(policy.interval)
            .flatten();
        let points = tasks
            .iter()
            .map(|task| {
                rspice_simulation::output_contract::analysis_point_count(
                    &task.queued_analysis().spec,
                    interval,
                )
                .unwrap_or(1)
                .saturating_mul(workload.points_for(task.instance_id()))
            })
            .collect();
        Some((points, workload))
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
        crate::simulation::execution::prepare_plan_tasks(
            analysis_inputs(model),
            plan,
            &model.simulation.retained.imported_transient_checkpoints,
            model.schematic.session.current_file.as_deref(),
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
