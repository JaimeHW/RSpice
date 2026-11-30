//! What a running run of several tasks states about itself: the tasks it
//! planned when it started, and where it stands among them.

use std::time::Duration;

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

/// How far through a task the share it reports done must be before it says
/// how long the task will take: below it, setting up the solve outweighs it.
const PACE_FROM: f64 = 0.03;

/// The task the engine is solving, for [`TaskProgress::estimated_left`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunningTask {
    /// The analysis it solves, as the test authored it.
    pub analysis: AnalysisInstanceId,
    /// How long it has run.
    pub elapsed: Duration,
    /// The share of it the engine reports done, while it reports one.
    pub done: Option<f64>,
}

/// Where a run of several tasks stands: the task running and how many there
/// are, the analysis it solves and the point it solves at, and how long the
/// rest will take, as [`TaskProgress::estimated_left`] measures it. Nothing
/// is forecast: until there is a pace to measure by, there is none to state.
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
    /// How long the rest will take, once there is a pace to measure it by.
    pub left: Option<Duration>,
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

    /// How long the rest of a run will take, from what the run has measured:
    /// the running task's own remaining time, from the share it reports done
    /// once that is past a few percent; and each waiting task at the mean time
    /// the finished tasks of its analysis took, failing that at the running
    /// task's projected time when it solves the same analysis, and failing
    /// that at the mean time of every finished task. `finished` holds each
    /// finished task's analysis and the time it took. Nothing while any of
    /// the rest has nothing to be measured by, and nothing once none is left.
    #[must_use]
    pub fn estimated_left(
        finished: &[(AnalysisInstanceId, Duration)],
        running: Option<RunningTask>,
        waiting: impl IntoIterator<Item = AnalysisInstanceId>,
    ) -> Option<Duration> {
        // The time each analysis's finished tasks took, and how many there
        // are: a run solves a handful of analyses over many points.
        let mut paces: Vec<(AnalysisInstanceId, f64, u32)> = Vec::new();
        for (analysis, took) in finished {
            match paces.iter_mut().find(|(known, ..)| known == analysis) {
                Some((_, total, count)) => {
                    *total += took.as_secs_f64();
                    *count += 1;
                }
                None => paces.push((*analysis, took.as_secs_f64(), 1)),
            }
        }
        let every = (!finished.is_empty()).then(|| {
            finished
                .iter()
                .map(|(_, took)| took.as_secs_f64())
                .sum::<f64>()
                / finished.len() as f64
        });
        let projected = running.and_then(|task| {
            let done = task.done.filter(|done| *done >= PACE_FROM)?;
            Some((task.analysis, task.elapsed.as_secs_f64() / done))
        });
        let cost = |analysis: AnalysisInstanceId| {
            paces
                .iter()
                .find(|(known, ..)| *known == analysis)
                .map(|(_, total, count)| total / f64::from(*count))
                .or_else(|| {
                    projected
                        .filter(|(known, _)| *known == analysis)
                        .map(|(_, total)| total)
                })
                .or(every)
        };
        let mut left = 0.0;
        let mut any = false;
        if let Some(task) = running {
            let total = match projected {
                Some((_, total)) => total,
                None => cost(task.analysis)?,
            };
            left += (total - task.elapsed.as_secs_f64()).max(0.0);
            any = true;
        }
        for analysis in waiting {
            left += cost(analysis)?;
            any = true;
        }
        any.then(|| Duration::from_secs_f64(left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    fn progress(left: Option<Duration>) -> TaskProgress {
        TaskProgress {
            task: 43,
            tasks: 48,
            analysis: "Long transient".to_owned(),
            point: None,
            left,
        }
    }

    /// Six AC tasks took 0.6 s each, and a long transient is 4% through after
    /// 56 s with five more of it waiting. It will take 56 / 0.04 = 1400 s, so
    /// it has 1344 s left, and each of the five waiting is costed at its
    /// 1400 s: 8344 s. The mean pace of the finished tasks said a few seconds.
    #[test]
    fn task_progress_costs_a_long_task_by_its_own_progress_not_the_quick_ones_before_it() {
        let ac = AnalysisInstanceId::new();
        let long = AnalysisInstanceId::new();
        let finished = vec![(ac, seconds(0.6)); 6];
        let running = RunningTask {
            analysis: long,
            elapsed: seconds(56.0),
            done: Some(0.04),
        };
        let left = TaskProgress::estimated_left(&finished, Some(running), [long; 5])
            .expect("the transient's own progress measures it");
        assert_eq!(left.as_secs_f64().round(), 8344.0);
        assert_eq!(
            progress(Some(left)).time_left().as_deref(),
            Some("2 h 19 min left")
        );
    }

    /// A waiting task is costed at the mean time its own analysis's finished
    /// tasks took; failing that, at the running task's projected time when it
    /// solves the same analysis; failing that, at the mean of every finished
    /// task.
    #[test]
    fn task_progress_costs_each_waiting_task_by_its_own_analysis_first() {
        let ac = AnalysisInstanceId::new();
        let tran = AnalysisInstanceId::new();
        let noise = AnalysisInstanceId::new();
        let op = AnalysisInstanceId::new();
        let finished = [
            (ac, seconds(0.5)),
            (ac, seconds(0.7)),
            (tran, seconds(10.8)),
        ];
        // Noise is half through after 3 s: 3 s left, and 6 s for another.
        let running = RunningTask {
            analysis: noise,
            elapsed: seconds(3.0),
            done: Some(0.5),
        };
        let left = TaskProgress::estimated_left(&finished, Some(running), [ac, tran, noise, op])
            .expect("every task has a pace");
        // 3 + 0.6 (AC's mean) + 10.8 (the transient's) + 6 (noise's
        // projection) + 4 (the mean of all three finished, for the
        // operating point).
        assert!((left.as_secs_f64() - 24.4).abs() < 1e-9, "{left:?}");
    }

    /// Below a few percent the share a task reports says little: it is
    /// costed at its analysis's pace, less the time it has run.
    #[test]
    fn task_progress_costs_a_task_barely_started_by_its_analysis_pace() {
        let tran = AnalysisInstanceId::new();
        let finished = [(tran, seconds(10.0))];
        let barely = RunningTask {
            analysis: tran,
            elapsed: seconds(4.0),
            done: Some(0.01),
        };
        let left = TaskProgress::estimated_left(&finished, Some(barely), []);
        assert_eq!(left, Some(seconds(6.0)));
        let overdue = RunningTask {
            elapsed: seconds(12.0),
            ..barely
        };
        assert_eq!(
            TaskProgress::estimated_left(&finished, Some(overdue), [tran]),
            Some(seconds(10.0)),
            "a task past its pace has no time left of its own"
        );
    }

    /// Until there is something to measure by, nothing is forecast, and a
    /// run with nothing left states no time.
    #[test]
    fn task_progress_forecasts_nothing_without_a_pace() {
        let tran = AnalysisInstanceId::new();
        let ac = AnalysisInstanceId::new();
        let unmeasured = RunningTask {
            analysis: tran,
            elapsed: seconds(5.0),
            done: None,
        };
        assert_eq!(
            TaskProgress::estimated_left(&[], Some(unmeasured), [tran]),
            None
        );
        let half = RunningTask {
            done: Some(0.5),
            ..unmeasured
        };
        assert_eq!(
            TaskProgress::estimated_left(&[], Some(half), [tran]),
            Some(seconds(15.0)),
            "its own progress measures the transients"
        );
        assert_eq!(
            TaskProgress::estimated_left(&[], Some(half), [tran, ac]),
            None,
            "nothing measures the AC task"
        );
        assert_eq!(
            TaskProgress::estimated_left(&[(ac, seconds(1.0))], None, []),
            None
        );
        assert_eq!(progress(None).time_left(), None);
    }
}
