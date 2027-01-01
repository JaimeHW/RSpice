//! The run mode, and what an Optimization run searches and aims for.
//!
//! A run sweeps the declared space (axes and named corners), draws Monte
//! Carlo trials, or optimizes: it tunes the test's variables ticked Tunable,
//! each within its Min and Max, toward goals set on the test's outputs. The
//! mode is chosen beside Run; it lives on the run set, so choosing it is one
//! step of Undo as every other edit of what a run runs is.

use rspice_vocabulary::product::SavedOutputId;
use serde::{Deserialize, Serialize};

/// What Run does with the test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunMode {
    /// Run every point the axes and named corners make.
    #[default]
    SweepsAndCorners,
    /// Run the test once per trial, each trial drawing the statistical
    /// parameters afresh.
    MonteCarlo,
    /// Tune the Tunable variables toward the goals.
    Optimization,
}

impl RunMode {
    /// Every mode, in the order the run mode menu lists them.
    pub const ALL: [Self; 3] = [Self::SweepsAndCorners, Self::MonteCarlo, Self::Optimization];

    /// The mode as the run mode control names it: by the Setup page that
    /// sets it up.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SweepsAndCorners => "Corners & sweeps",
            Self::MonteCarlo => "Monte Carlo",
            Self::Optimization => "Optimization",
        }
    }
}

/// How an Optimization run searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OptimizationMethod {
    /// Walk downhill from the variables' values: few simulations, the
    /// nearest optimum.
    #[default]
    Local,
    /// Explore the whole box the bounds make before settling: more
    /// simulations, less held by the start.
    Global,
}

impl OptimizationMethod {
    pub const ALL: [Self; 2] = [Self::Local, Self::Global];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Global => "Global",
        }
    }
}

/// What a goal asks of its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GoalKind {
    AtLeast,
    AtMost,
    Target,
    Minimize,
    Maximize,
}

impl GoalKind {
    /// Every kind, in the order the Goal cell offers them.
    pub const ALL: [Self; 5] = [
        Self::AtLeast,
        Self::AtMost,
        Self::Target,
        Self::Minimize,
        Self::Maximize,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::AtLeast => "At least",
            Self::AtMost => "At most",
            Self::Target => "Target",
            Self::Minimize => "Minimize",
            Self::Maximize => "Maximize",
        }
    }

    /// Whether the goal is stated against a number.
    #[must_use]
    pub const fn takes_target(self) -> bool {
        matches!(self, Self::AtLeast | Self::AtMost | Self::Target)
    }
}

/// One goal: an output, what it should do, and how much it counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizationGoal {
    /// Stable within the run set.
    pub id: String,
    /// The test's output the goal reads.
    pub output: SavedOutputId,
    pub kind: GoalKind,
    /// In the output's unit; `None` for Minimize and Maximize, and for a goal
    /// whose number has not been given yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<f64>,
    /// How much the goal counts against the others; positive.
    pub weight: f64,
}

impl OptimizationGoal {
    /// What stops this goal from being run, in words that say what to change.
    pub fn refusal(&self, output_name: &str) -> Option<String> {
        if self.kind.takes_target() {
            match self.target {
                None => return Some(format!("Give the goal on {output_name} a target.")),
                Some(target) if !target.is_finite() => {
                    return Some(format!("The target of {output_name} must be a number."));
                }
                Some(_) => {}
            }
        }
        if !self.weight.is_finite() || self.weight <= 0.0 {
            return Some(format!(
                "The weight of {output_name} must be a number above 0."
            ));
        }
        None
    }

    /// Whether `value` meets the goal: on the right side of its target, or
    /// at it within `tolerance` of the goal's [`scale`](Self::scale).
    /// Minimize and Maximize state no number, so they are never met and
    /// never fail.
    #[must_use]
    pub fn met_by(&self, value: f64, tolerance: f64, scale: f64) -> Option<bool> {
        let target = self.target.filter(|_| self.kind.takes_target())?;
        Some(match self.kind {
            GoalKind::AtLeast => value >= target,
            GoalKind::AtMost => value <= target,
            GoalKind::Target => (value - target).abs() <= tolerance * scale,
            GoalKind::Minimize | GoalKind::Maximize => return None,
        })
    }

    /// The size this goal's misses are measured against: its target's, or,
    /// where it states none or a target of 0, the output's value at the
    /// start; 1 where both are 0.
    #[must_use]
    pub fn scale(&self, start: f64) -> f64 {
        [
            self.target.filter(|_| self.kind.takes_target()),
            Some(start),
        ]
        .into_iter()
        .flatten()
        .map(f64::abs)
        .find(|size| size.is_finite() && *size > 0.0)
        .unwrap_or(1.0)
    }

    /// This goal's share of a candidate's cost at `value`, its misses
    /// measured against `scale`: nothing once an At least or At most is met
    /// and the square of the miss until then; the square of the miss from a
    /// Target; the value itself for Minimize and its negative for Maximize;
    /// times the goal's weight.
    #[must_use]
    pub fn cost(&self, value: f64, scale: f64) -> f64 {
        let target = self.target.unwrap_or(0.0);
        let share = match self.kind {
            GoalKind::AtLeast => ((target - value).max(0.0) / scale).powi(2),
            GoalKind::AtMost => ((value - target).max(0.0) / scale).powi(2),
            GoalKind::Target => ((value - target) / scale).powi(2),
            GoalKind::Minimize => value / scale,
            GoalKind::Maximize => -value / scale,
        };
        self.weight * share
    }

    /// How far `value` is from meeting the goal, signed toward the target:
    /// positive where it falls short of an At least or overshoots an At most.
    #[must_use]
    pub fn shortfall(&self, value: f64) -> Option<f64> {
        let target = self.target?;
        match self.kind {
            GoalKind::AtLeast => Some(target - value),
            GoalKind::AtMost => Some(value - target),
            GoalKind::Target => Some((value - target).abs()),
            GoalKind::Minimize | GoalKind::Maximize => None,
        }
    }
}

/// What an Optimization run searches and aims for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptimizationSetup {
    pub method: OptimizationMethod,
    /// The most search steps the run takes.
    pub steps: u32,
    /// The seed a Global search draws its walk from: the same seed tries the
    /// same candidates.
    pub seed: u64,
    /// End the run at the first point that meets every goal; a run with a
    /// goal that [no value meets](Self::endless_goal) never ends so.
    pub stop_when_met: bool,
    pub goals: Vec<OptimizationGoal>,
}

impl Default for OptimizationSetup {
    fn default() -> Self {
        Self {
            method: OptimizationMethod::Local,
            steps: 50,
            seed: 12345,
            stop_when_met: true,
            goals: Vec::new(),
        }
    }
}

impl OptimizationSetup {
    /// The goal `id` names.
    #[must_use]
    pub fn goal(&self, id: &str) -> Option<&OptimizationGoal> {
        self.goals.iter().find(|goal| goal.id == id)
    }

    /// Read the outputs `of` gives for those the goals read, as a copy of a
    /// test reads the copies of its outputs. A goal on an output `of` has none
    /// for keeps its own, and asks for another as it did.
    pub fn follow_outputs(&mut self, of: &std::collections::HashMap<SavedOutputId, SavedOutputId>) {
        for goal in &mut self.goals {
            if let Some(output) = of.get(&goal.output) {
                goal.output = *output;
            }
        }
    }

    /// How the Run control names this run: "Optimization, 50 steps".
    #[must_use]
    pub fn run_label(&self) -> String {
        match self.steps {
            1 => "Optimization, 1 step".to_owned(),
            steps => format!("Optimization, {steps} steps"),
        }
    }

    /// How close to its number a Target goal must come to be met: a
    /// thousandth of the number, or for a target of 0 of the output's value
    /// at the start.
    pub const TARGET_TOLERANCE: f64 = 1e-3;

    /// The first goal that no value meets, a Minimize or a Maximize: a lower
    /// or a higher value is always better.
    #[must_use]
    pub fn endless_goal(&self) -> Option<&OptimizationGoal> {
        self.goals.iter().find(|goal| !goal.kind.takes_target())
    }

    /// Whether `values`, one per goal in order with the
    /// [scale](OptimizationGoal::scale) of each in `scales`, meet every goal
    /// there is; `false` where a goal has no value, where one is
    /// [endless](Self::endless_goal), and where there is none.
    #[must_use]
    pub fn every_goal_met(&self, values: &[Option<f64>], scales: &[f64]) -> bool {
        self.endless_goal().is_none() && self.every_limit_met(values, scales)
    }

    /// Whether `values`, one per goal in order with the
    /// [scale](OptimizationGoal::scale) of each in `scales`, meet every goal
    /// that states a number; `false` where one of them has no value and
    /// where none states a number.
    #[must_use]
    pub fn every_limit_met(&self, values: &[Option<f64>], scales: &[f64]) -> bool {
        let mut stated = false;
        for ((goal, value), &scale) in self.goals.iter().zip(values).zip(scales) {
            if !goal.kind.takes_target() {
                continue;
            }
            stated = true;
            let met = value.and_then(|value| goal.met_by(value, Self::TARGET_TOLERANCE, scale));
            if met != Some(true) {
                return false;
            }
        }
        stated && [values.len(), scales.len()] == [self.goals.len(); 2]
    }

    /// Whether this setup is the one a new run set starts with.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// A change to the run mode or the optimization setup, as one step of Undo.
#[derive(Debug, Clone, PartialEq)]
pub enum OptimizationEdit {
    SetMethod(OptimizationMethod),
    SetSteps(u32),
    SetSeed(u64),
    SetStopWhenMet(bool),
    /// Add a goal on `output`; `target` starts it from the output's limit.
    AddGoal {
        output: SavedOutputId,
        kind: GoalKind,
        target: Option<f64>,
    },
    SetGoalOutput {
        id: String,
        output: SavedOutputId,
    },
    SetGoalKind {
        id: String,
        kind: GoalKind,
    },
    SetGoalTarget {
        id: String,
        target: Option<f64>,
    },
    SetGoalWeight {
        id: String,
        weight: f64,
    },
    RemoveGoal {
        id: String,
    },
}

impl OptimizationEdit {
    /// Stable command name recorded in the receipt.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::SetMethod(_) => "set-optimization-method",
            Self::SetSteps(_) => "set-optimization-steps",
            Self::SetSeed(_) => "set-optimization-seed",
            Self::SetStopWhenMet(_) => "set-optimization-stop",
            Self::AddGoal { .. } => "add-goal",
            Self::SetGoalOutput { .. } => "set-goal-output",
            Self::SetGoalKind { .. } => "set-goal-kind",
            Self::SetGoalTarget { .. } => "set-goal-target",
            Self::SetGoalWeight { .. } => "set-goal-weight",
            Self::RemoveGoal { .. } => "remove-goal",
        }
    }

    /// The goal the edit acts on, where it acts on one.
    #[must_use]
    pub fn goal_id(&self) -> Option<&str> {
        match self {
            Self::SetGoalOutput { id, .. }
            | Self::SetGoalKind { id, .. }
            | Self::SetGoalTarget { id, .. }
            | Self::SetGoalWeight { id, .. }
            | Self::RemoveGoal { id } => Some(id),
            _ => None,
        }
    }

    /// Apply the edit to `setup`, handing a new goal the identity `next_id`.
    /// Returns what refused it.
    pub(super) fn apply(
        &self,
        setup: &mut OptimizationSetup,
        next_id: impl FnOnce() -> String,
    ) -> Result<(), String> {
        fn goal<'s>(
            setup: &'s mut OptimizationSetup,
            id: &str,
        ) -> Result<&'s mut OptimizationGoal, String> {
            setup
                .goals
                .iter_mut()
                .find(|goal| goal.id == id)
                .ok_or_else(|| "The goal is no longer in the list.".to_owned())
        }
        match self {
            Self::SetMethod(method) => setup.method = *method,
            Self::SetSteps(0) => return Err("Steps must be at least 1.".to_owned()),
            Self::SetSteps(steps) => setup.steps = *steps,
            Self::SetSeed(seed) => setup.seed = *seed,
            Self::SetStopWhenMet(on) => setup.stop_when_met = *on,
            Self::AddGoal {
                output,
                kind,
                target,
            } => setup.goals.push(OptimizationGoal {
                id: next_id(),
                output: *output,
                kind: *kind,
                target: target.filter(|_| kind.takes_target()),
                weight: 1.0,
            }),
            Self::SetGoalOutput { id, output } => goal(setup, id)?.output = *output,
            Self::SetGoalKind { id, kind } => {
                let goal = goal(setup, id)?;
                goal.kind = *kind;
                if !kind.takes_target() {
                    goal.target = None;
                }
            }
            Self::SetGoalTarget { id, target } => {
                let goal = goal(setup, id)?;
                if target.is_some() && !goal.kind.takes_target() {
                    return Err(format!("{} takes no target.", goal.kind.label()));
                }
                if target.is_some_and(|value| !value.is_finite()) {
                    return Err("A target must be a number.".to_owned());
                }
                goal.target = *target;
            }
            Self::SetGoalWeight { id, weight } => {
                if !weight.is_finite() || *weight <= 0.0 {
                    return Err("A weight must be a number above 0.".to_owned());
                }
                goal(setup, id)?.weight = *weight;
            }
            Self::RemoveGoal { id } => {
                let before = setup.goals.len();
                setup.goals.retain(|goal| goal.id != *id);
                if setup.goals.len() == before {
                    return Err("The goal is no longer in the list.".to_owned());
                }
            }
        }
        Ok(())
    }

    /// The command as the session's log says it.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::SetMethod(method) => format!("Optimization searches {}", method.label()),
            Self::SetSteps(steps) => format!("Optimization takes at most {steps} steps"),
            Self::SetSeed(seed) => format!("Optimization seed {seed}"),
            Self::SetStopWhenMet(true) => "Optimization stops when every goal is met".to_owned(),
            Self::SetStopWhenMet(false) => "Optimization takes every step, met or not".to_owned(),
            Self::AddGoal { .. } => "Added a goal".to_owned(),
            Self::SetGoalOutput { .. } => "Changed a goal's output".to_owned(),
            Self::SetGoalKind { kind, .. } => format!("A goal reads {}", kind.label()),
            Self::SetGoalTarget { .. } => "Set a goal's target".to_owned(),
            Self::SetGoalWeight { .. } => "Set a goal's weight".to_owned(),
            Self::RemoveGoal { .. } => "Removed a goal".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{RunSetAction, RunSetState, dispatch};
    use super::*;

    fn edit(state: &mut RunSetState, edit: OptimizationEdit) -> Result<(), String> {
        let done = dispatch(state, RunSetAction::Optimization(edit));
        done.refusal.map_or(Ok(()), |refusal| Err(refusal.message))
    }

    #[test]
    fn a_goal_is_added_edited_and_refused_where_its_numbers_cannot_run() {
        let mut state = RunSetState::default();
        let output = SavedOutputId::new();
        edit(
            &mut state,
            OptimizationEdit::AddGoal {
                output,
                kind: GoalKind::AtLeast,
                target: Some(50e6),
            },
        )
        .expect("a goal on an output");
        let id = state.optimization.goals[0].id.clone();
        assert_eq!(state.optimization.goals[0].target, Some(50e6));
        assert_eq!(state.optimization.goals[0].weight, 1.0);

        let refused = edit(
            &mut state,
            OptimizationEdit::SetGoalWeight {
                id: id.clone(),
                weight: 0.0,
            },
        )
        .expect_err("a weight of 0 counts for nothing");
        assert!(refused.contains("above 0"), "{refused}");
        let refused = edit(&mut state, OptimizationEdit::SetSteps(0)).expect_err("no steps");
        assert!(refused.contains("at least 1"), "{refused}");

        edit(
            &mut state,
            OptimizationEdit::SetGoalKind {
                id: id.clone(),
                kind: GoalKind::Minimize,
            },
        )
        .expect("Minimize");
        assert_eq!(
            state.optimization.goals[0].target, None,
            "Minimize states no number"
        );
        let refused = edit(
            &mut state,
            OptimizationEdit::SetGoalTarget {
                id,
                target: Some(1.0),
            },
        )
        .expect_err("Minimize takes no target");
        assert!(refused.contains("takes no target"), "{refused}");
    }

    #[test]
    fn the_mode_and_setup_are_saved_and_are_one_step_of_undo() {
        let mut state = RunSetState::default();
        let before = state.snapshot();
        assert!(dispatch(&mut state, RunSetAction::SetMode(RunMode::Optimization)).was_adopted());
        edit(&mut state, OptimizationEdit::SetSteps(80)).expect("steps");
        edit(
            &mut state,
            OptimizationEdit::SetMethod(OptimizationMethod::Global),
        )
        .expect("Global");

        let json = serde_json::to_string(&state).expect("the run set saves");
        let read: RunSetState = serde_json::from_str(&json).expect("and reads back");
        assert_eq!(read.mode, RunMode::Optimization);
        assert_eq!(read.optimization.steps, 80);
        assert_eq!(read.optimization.method, OptimizationMethod::Global);
        assert_eq!(read.optimization.run_label(), "Optimization, 80 steps");

        state.restore_snapshot(before);
        assert_eq!(state.mode, RunMode::SweepsAndCorners);
        assert!(state.optimization.is_default());
    }

    #[test]
    fn a_goal_is_met_on_the_side_of_its_target_and_says_how_far_off_it_is() {
        let goal = |kind, target| OptimizationGoal {
            id: "goal-001".into(),
            output: SavedOutputId::new(),
            kind,
            target,
            weight: 1.0,
        };
        let at_least = goal(GoalKind::AtLeast, Some(50e6));
        let met = |goal: &OptimizationGoal, value: f64| goal.met_by(value, 1e-4, goal.scale(1.0));
        assert_eq!(met(&at_least, 48.73e6), Some(false));
        assert!((at_least.shortfall(48.73e6).unwrap() - 1.27e6).abs() < 1.0);
        assert_eq!(met(&at_least, 50e6), Some(true));
        assert_eq!(met(&goal(GoalKind::AtMost, Some(1.0)), 0.5), Some(true));
        let exact = goal(GoalKind::Target, Some(2.0));
        assert_eq!(met(&exact, 2.0001), Some(true));
        assert_eq!(met(&exact, 2.01), Some(false));
        assert_eq!(met(&goal(GoalKind::Minimize, None), 1.0), None);
        // Close to a target of 0 is close beside where the output started: an
        // offset of 5 mV brought to 1 nV is there, and one of 1 uV is not.
        let zero = goal(GoalKind::Target, Some(0.0));
        assert_eq!(zero.met_by(1e-9, 1e-4, zero.scale(5e-3)), Some(true));
        assert_eq!(zero.met_by(1e-6, 1e-4, zero.scale(5e-3)), Some(false));
        assert!(goal(GoalKind::Target, None).refusal("ratio").is_some());

        // A met At least costs nothing; a miss costs its square, measured
        // against the target; Minimize costs the value against the start's.
        let scale = at_least.scale(10e6);
        assert_eq!(scale, 50e6);
        assert_eq!(at_least.cost(60e6, scale), 0.0);
        assert!((at_least.cost(45e6, scale) - 0.01).abs() < 1e-12);
        let minimize = goal(GoalKind::Minimize, None);
        assert_eq!(minimize.scale(-2e-4), 2e-4);
        assert!((minimize.cost(1e-4, 2e-4) - 0.5).abs() < 1e-12);

        let mut setup = OptimizationSetup {
            goals: vec![at_least.clone(), minimize],
            ..OptimizationSetup::default()
        };
        assert!(setup.every_limit_met(&[Some(51e6), None], &[50e6, 1.0]));
        assert!(!setup.every_limit_met(&[Some(49e6), Some(1.0)], &[50e6, 1.0]));
        assert!(!setup.every_limit_met(&[None, Some(1.0)], &[50e6, 1.0]));

        // A value can always be lower still, so nothing meets every goal
        // while one of them is to minimize.
        assert_eq!(setup.endless_goal(), Some(&setup.goals[1]));
        assert!(!setup.every_goal_met(&[Some(51e6), Some(0.0)], &[50e6, 1.0]));
        setup.goals.pop();
        assert_eq!(setup.endless_goal(), None);
        assert!(setup.every_goal_met(&[Some(51e6)], &[50e6]));
        assert!(!setup.every_goal_met(&[Some(49e6)], &[50e6]));
    }
}
