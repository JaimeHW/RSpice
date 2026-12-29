//! The status bar's engine segment: what the engine is doing, and how far
//! preflight has got while it prepares a run.

use crate::simulation::status::EngineAvailability;
use rspice_results::number_format::grouped_count;

pub fn simulation_progress_percent(progress: f64) -> u8 {
    (progress.clamp(0.0, 1.0) * 100.0).round() as u8
}

/// The engine segment, or nothing while the engine sits ready and idle.
pub fn simulation_engine_status(
    simulation: &crate::state::SimulationState,
    availability: &EngineAvailability,
) -> Option<String> {
    if availability.failure_reason().is_some() {
        return Some("Engine unavailable".to_owned());
    }
    if *availability == EngineAvailability::Starting && !simulation.cancellation_is_pending() {
        return Some("Engine starting".to_owned());
    }
    if !simulation.execution.has_active_execution() {
        return (*availability == EngineAvailability::Restartable)
            .then(|| "Engine stopped".to_owned());
    }
    let phase = match simulation.active_execution_lifecycle() {
        Some(crate::state::SimulationRunLifecycle::Preparing) => "preparing",
        Some(crate::state::SimulationRunLifecycle::Cancelling) => "stopping",
        Some(crate::state::SimulationRunLifecycle::Running)
        | Some(
            crate::state::SimulationRunLifecycle::Imported
            | crate::state::SimulationRunLifecycle::Completed
            | crate::state::SimulationRunLifecycle::Failed
            | crate::state::SimulationRunLifecycle::Aborted
            | crate::state::SimulationRunLifecycle::Interrupted,
        )
        | None => "running",
    };
    let phase = if simulation.cancellation_is_pending() {
        "stopping"
    } else {
        phase
    };
    // A run of several tasks says its place in the run, and how long the rest will take once a
    // task has finished to measure by.
    if phase == "running"
        && let Some(progress) = &simulation.execution.task_progress
    {
        let mut words = progress.line();
        if let Some(left) = progress.time_left() {
            words.push_str(" \u{b7} ");
            words.push_str(&left);
        }
        return Some(words);
    }
    // A running task says the stage the engine has reached, in its own words, which carry its
    // progress where the stage has one.
    if phase == "running"
        && let Some(words) = &simulation.execution.phase
    {
        return Some(words.clone());
    }
    // A run the engine has reported no progress of has no figure to give.
    if phase != "preparing" && simulation.execution.reported_progress.is_none() {
        return Some(format!("Engine {phase}"));
    }
    Some(format!(
        "Engine {phase} · {}%",
        simulation_progress_percent(simulation.execution.progress)
    ))
}

/// The engine segment while preflight checks the design, prepares the run
/// and then has the engine build its decks: the stage, and how far it has
/// got once it has counted what it works through. A run of one point is not
/// counted.
pub fn preflight_status(stage: crate::simulation::controller::PreflightStage) -> String {
    use crate::simulation::controller::PreflightStage;
    match stage {
        PreflightStage::Checking => "Checking the design".to_owned(),
        PreflightStage::Preparing(progress) if progress.total > 1 => format!(
            "Preparing · {} of {} points",
            grouped_count(progress.prepared),
            grouped_count(progress.total)
        ),
        PreflightStage::Preparing(_) => "Preparing".to_owned(),
        PreflightStage::EngineChecking(progress) if progress.total > 0 => format!(
            "Engine checking · {} of {} deck{}",
            progress.built,
            progress.total,
            if progress.total == 1 { "" } else { "s" }
        ),
        PreflightStage::EngineChecking(_) => "Engine checking".to_owned(),
    }
}
