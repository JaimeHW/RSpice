//! What a running run of several tasks states about itself: the tasks it
//! planned when it started, and where it stands among them.

use crate::product::AnalysisInstanceId;
use rspice_results::provenance::AnalysisResultPvtPoint;

/// The corner a task solves at, as a row names it: the named corner the point
/// was made for, else the point's values (`SS, 0.9 V, 125 °C`).
#[must_use]
pub fn point_corner(point: &AnalysisResultPvtPoint) -> String {
    point.corner().map_or_else(|| point.words(), str::to_owned)
}

/// One task of the running run, as the run planned it when it started: the
/// prepared task its result will answer for, and the corner it solves at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    /// The prepared task, as its result's provenance will name it.
    pub instance: AnalysisInstanceId,
    /// The corner it solves at, as [`point_corner`] names it; empty for a
    /// task with no point.
    pub corner: String,
}

impl PlannedTask {
    /// A task the run will solve at `point`, or at no point.
    #[must_use]
    pub fn new(instance: AnalysisInstanceId, point: Option<&AnalysisResultPvtPoint>) -> Self {
        Self {
            instance,
            corner: point.map_or_else(String::new, point_corner),
        }
    }
}

/// Where a run of several tasks stands: the task running and how many there
/// are, the analysis it solves and the point it solves at, and how long the
/// rest will take at the pace of the tasks this run has finished. Nothing is
/// forecast: until a task finishes there is no pace to state.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskProgress {
    /// The running task, counted from 1.
    pub task: usize,
    /// The tasks the run holds.
    pub tasks: usize,
    /// The analysis the task solves, by its name in the test.
    pub analysis: String,
    /// The point it solves at, as the run set spells it: `SS, 0.9 V, 125 °C`.
    pub point: Option<String>,
    /// How long the rest will take, once a task has finished to measure by.
    pub left: Option<std::time::Duration>,
}

impl TaskProgress {
    /// The run's place: `17/90 · tran1 · SS, 0.9 V, 125 °C`.
    #[must_use]
    pub fn line(&self) -> String {
        let mut line = format!("{}/{} \u{b7} {}", self.task, self.tasks, self.analysis);
        if let Some(point) = &self.point {
            line.push_str(" \u{b7} ");
            line.push_str(point);
        }
        line
    }

    /// How long the rest will take: `3 min left`, once it is measured.
    #[must_use]
    pub fn time_left(&self) -> Option<String> {
        let seconds = self.left?.as_secs();
        Some(match seconds {
            0..60 => format!("{} s left", seconds.max(1)),
            60..3600 => format!("{} min left", seconds.div_ceil(60)),
            _ => format!("{} h {} min left", seconds / 3600, seconds % 3600 / 60),
        })
    }

    /// How long the rest of a run of `tasks` takes when its first `finished`
    /// took `elapsed`: their mean pace, over every task not yet finished.
    #[must_use]
    pub fn measured_left(
        elapsed: std::time::Duration,
        finished: usize,
        tasks: usize,
    ) -> Option<std::time::Duration> {
        (finished > 0)
            .then(|| elapsed.mul_f64(tasks.saturating_sub(finished) as f64 / finished as f64))
    }
}
