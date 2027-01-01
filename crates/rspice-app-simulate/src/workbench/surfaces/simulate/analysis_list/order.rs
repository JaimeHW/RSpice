//! Moving an analysis in the list. The plan runs its analyses in this order,
//! and one can use only what stands above it, so a row moves among the rows
//! that hang from the same analysis, with what hangs from it, and never
//! away from what it uses.

use super::*;
use crate::simulation::plan::SimulationPlan;

/// Where a row of the list is asked to go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    Up,
    Down,
    /// To the place of the row that stands there, as a dragged row is let go
    /// over one.
    Onto(AnalysisInstanceId),
}

/// A plan with one analysis moved, and the sentence part that says where to.
pub(super) struct Moved {
    pub(super) plan: SimulationPlan,
    pub(super) to: String,
}

/// Why a row stays where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Stays {
    /// No row is left to pass.
    AtTheEnd(String),
    /// What it uses, or what uses it, keeps it.
    Held(String),
}

impl Stays {
    pub(super) fn reason(self) -> String {
        match self {
            Self::AtTheEnd(reason) | Self::Held(reason) => reason,
        }
    }
}

/// `plan` with its analysis `id` taken the step `step`.
pub(super) fn moved(
    plan: &SimulationPlan,
    id: AnalysisInstanceId,
    step: Step,
) -> Result<Moved, Stays> {
    let name = |id| {
        plan.instance(id)
            .map_or("The analysis", |instance| instance.display_name())
    };
    let rows = display_order(plan)
        .into_iter()
        .map(|(index, depth, _)| (plan.instances()[index].id(), depth))
        .collect::<Vec<_>>();
    // The row each one hangs from: the nearest above that hangs less far.
    let hangs_from = |row: usize| (0..row).rev().find(|&above| rows[above].1 < rows[row].1);
    let row_of = |id| rows.iter().position(|(row, _)| *row == id);
    let Some(row) = row_of(id) else {
        return Err(Stays::Held("The analysis is not in the test.".to_owned()));
    };
    let used = hangs_from(row);
    let beside = (0..rows.len())
        .filter(|&other| rows[other].1 == rows[row].1 && hangs_from(other) == used)
        .collect::<Vec<_>>();
    let place = beside.iter().position(|&other| other == row).unwrap_or(0);
    let to = match step {
        Step::Up => place.checked_sub(1),
        Step::Down => Some(place + 1).filter(|&next| next < beside.len()),
        // A row that hangs under another stands for that other one.
        Step::Onto(other) => std::iter::successors(row_of(other), |&over| hangs_from(over))
            .find_map(|over| beside.iter().position(|&other| other == over)),
    };
    let Some(to) = to else {
        return Err(match used {
            Some(used) => Stays::Held(format!(
                "{} uses {} and stays under it.",
                name(id),
                name(rows[used].0)
            )),
            None => Stays::AtTheEnd(format!(
                "{} is the {} in the list already.",
                name(id),
                if step == Step::Up { "first" } else { "last" }
            )),
        });
    };
    let mut arranged = plan.clone();
    // A row goes down by what it passes going above it, which leaves what
    // hangs from it below it.
    let passes = if to > place {
        beside[place + 1..=to]
            .iter()
            .map(|&other| (rows[other].0, id))
            .collect::<Vec<_>>()
    } else if to < place {
        vec![(id, rows[beside[to]].0)]
    } else {
        Vec::new()
    };
    for (moving, above) in passes {
        let position = arranged
            .instances()
            .iter()
            .position(|instance| instance.id() == above)
            .unwrap_or_default();
        arranged
            .reorder(moving, position)
            .map_err(|error| Stays::Held(error_sentence(&arranged, &error)))?;
    }
    Ok(Moved {
        plan: arranged,
        to: format!(
            "moved {} {}",
            if to > place { "below" } else { "above" },
            name(rows[beside[to]].0)
        ),
    })
}

/// Take the analysis `id` the step `step`, as one step of the setup's Undo.
/// A row that has nowhere left to go stays without a word.
pub(super) fn move_analysis(cx: &mut Cx<'_, SimulateFeature>, id: AnalysisInstanceId, step: Step) {
    let asked = match cx.model.sim_setup.stable_analysis_plan() {
        Ok(plan) => match moved(plan, id, step) {
            Ok(moved) if moved.plan.revision() == plan.revision() => return,
            Ok(moved) => Ok(moved),
            Err(Stays::AtTheEnd(_)) => return,
            Err(Stays::Held(reason)) => Err(reason),
        },
        Err(error) => Err(error),
    };
    let moved = match asked {
        Ok(moved) => moved,
        Err(reason) => {
            record_failure(cx, &reason);
            return;
        }
    };
    let name = moved
        .plan
        .instance(id)
        .map(|instance| instance.display_name().to_owned())
        .unwrap_or_default();
    let before = cx.model.setup_snapshot(SetupParts::ANALYSES);
    if let Ok(plan) = cx.model.sim_setup.stable_analysis_plan_mut() {
        *plan = moved.plan;
    }
    cx.model
        .record_setup_change(SimulationPage::Analyses.label(), before);
    invalidate_after_analysis_edit(cx);
    cx.state.analysis_list.moved = true;
    cx.model
        .record_plan_receipt(format!("{name}: {}", moved.to));
}
