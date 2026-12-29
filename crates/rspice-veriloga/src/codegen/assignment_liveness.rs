//! Variable dependencies shared by native planning and small-signal replay.

use super::{AssignmentStep, BytecodeProgram, CompiledModel, Instruction};
use crate::ir::IrAssignmentItem;
use crate::metrics::{PipelineControl, code_generation_checkpoint};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssignmentEffects {
    IncludeTasks,
    SkipTasks,
}

/// A noise shadow can add a handful of writes to a very large ordinary
/// pass. Match scalar right-hand sides in the same arena before consuming
/// the IR. The ordinary slots below are only borrowed during compilation.
pub(super) fn replay_candidates(
    ordinary: &[IrAssignmentItem],
    noise: &[IrAssignmentItem],
) -> Vec<Option<usize>> {
    if noise.is_empty() {
        return Vec::new();
    }
    let key = |item: &IrAssignmentItem| match item {
        IrAssignmentItem::Assign(a) if a.index.is_none() && a.occurrence_source.is_none() => {
            Some((a.var_index, a.expr))
        }
        _ => None,
    };
    let indices: rustc_hash::FxHashMap<_, _> = ordinary
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((key(item)?, index)))
        .collect();
    noise
        .iter()
        .map(|item| indices.get(&key(item)?).copied())
        .collect()
}

/// A stateful program must still be emitted in order, even when its
/// result is dead. Slot pairing counts those emissions in each pass.
pub(super) fn defer_shared_writes(
    ordinary: &[AssignmentStep],
    noise: &mut Vec<IrAssignmentItem>,
    candidates: &mut [Option<usize>],
) {
    let mut plan = candidates.iter_mut();
    noise.retain(|_| {
        let entry = plan.next().expect("one candidate per noise assignment");
        if let Some(index) = *entry
            && let AssignmentStep::Assign(write) = &ordinary[index]
            && !super::state_slots::carries_state(&write.program)
        {
            return false;
        }
        *entry = None;
        true
    });
}

/// The compiled injection gains are the roots of the replay. Compute
/// liveness across both streams, then interleave only the shared writes
/// that can reach a gain. Explicit steps (including loops, tasks, indexed
/// writes and all state records) keep their original order and identity.
pub(super) fn finish_noise_replay(
    model: &mut CompiledModel,
    plan: Vec<Option<usize>>,
    control: &dyn PipelineControl,
) -> super::CompileResult<()> {
    if plan.len() == model.noise_assignment_steps.len() {
        return Ok(());
    }
    let mut live = vec![false; model.num_variables];
    for source in &model.noise_sources {
        for injection in &source.injections {
            mark_program_variable_reads(&injection.gain_program, &mut live);
        }
    }
    let ordinary = &model.assignment_steps;
    let explicit = std::mem::take(&mut model.noise_assignment_steps);
    loop {
        let mut changed = false;
        code_generation_checkpoint(control)?;
        let mut writes = explicit.iter().rev();
        let steps = plan.iter().rev().map(|slot| match *slot {
            Some(index) => &ordinary[index],
            None => writes
                .next()
                .expect("one emission per explicit replay step"),
        });
        propagate_assignment_liveness(steps, &mut live, &mut changed, AssignmentEffects::SkipTasks);
        if !changed {
            break;
        }
    }
    let mut writes = explicit.into_iter();
    model.noise_assignment_steps = plan
        .into_iter()
        .filter_map(|slot| match slot {
            Some(index) => {
                let step = &ordinary[index];
                assignment_step_is_live(step, &live, AssignmentEffects::SkipTasks)
                    .then(|| step.clone())
            }
            None => writes.next(),
        })
        .collect();
    Ok(())
}

/// Close the root set over assignment, dynamic-index, and loop dependencies.
/// This conservative fixed point retains all reaching definitions and loop
/// iterations without copying the assignment programs.
pub(crate) fn propagate_live_assignment_slots(
    steps: &[AssignmentStep],
    live: &mut [bool],
    effects: AssignmentEffects,
) {
    loop {
        let mut changed = false;
        propagate_assignment_liveness(steps.iter().rev(), live, &mut changed, effects);
        if !changed {
            break;
        }
    }
}

fn propagate_assignment_liveness<'a>(
    steps: impl Iterator<Item = &'a AssignmentStep>,
    live: &mut [bool],
    changed: &mut bool,
    effects: AssignmentEffects,
) {
    for step in steps {
        match step {
            AssignmentStep::Initialization { .. } => {}
            AssignmentStep::Task(task) => {
                if effects == AssignmentEffects::IncludeTasks {
                    for program in task.expressions() {
                        mark_program_variable_reads_changed(program, live, changed);
                    }
                }
            }
            AssignmentStep::Assign(assignment) => {
                if live.get(assignment.var_index) == Some(&true) {
                    mark_program_variable_reads_changed(&assignment.program, live, changed);
                }
            }
            AssignmentStep::AssignIndexed {
                base,
                len,
                index,
                value,
                ..
            } => {
                if assignment_range_live(*base, *len, live) {
                    mark_program_variable_reads_changed(index, live, changed);
                    mark_program_variable_reads_changed(value, live, changed);
                }
            }
            AssignmentStep::Loop { condition, body } => {
                propagate_assignment_liveness(body.iter().rev(), live, changed, effects);
                if body
                    .iter()
                    .any(|step| assignment_step_is_live(step, live, effects))
                {
                    mark_program_variable_reads_changed(condition, live, changed);
                }
            }
        }
    }
}

pub(crate) fn assignment_step_is_live(
    step: &AssignmentStep,
    live: &[bool],
    effects: AssignmentEffects,
) -> bool {
    match step {
        AssignmentStep::Initialization { .. } => false,
        AssignmentStep::Task(_) => effects == AssignmentEffects::IncludeTasks,
        AssignmentStep::Assign(assignment) => live.get(assignment.var_index) == Some(&true),
        AssignmentStep::AssignIndexed { base, len, .. } => assignment_range_live(*base, *len, live),
        AssignmentStep::Loop { body, .. } => body
            .iter()
            .any(|step| assignment_step_is_live(step, live, effects)),
    }
}

pub(crate) fn assignment_range_live(base: usize, len: usize, live: &[bool]) -> bool {
    base.checked_add(len)
        .and_then(|end| live.get(base..end))
        .is_some_and(|range| range.iter().any(|slot| *slot))
}

pub(crate) fn mark_program_variable_reads(program: &BytecodeProgram, live: &mut [bool]) {
    let mut changed = false;
    mark_program_variable_reads_changed(program, live, &mut changed);
}

fn mark_program_variable_reads_changed(
    program: &BytecodeProgram,
    live: &mut [bool],
    changed: &mut bool,
) {
    for instruction in &program.instructions {
        match *instruction {
            Instruction::PushVariable(index) => mark_variable_live(index, live, changed),
            Instruction::PushDiscreteVariableDyn {
                base,
                validity_base,
                len,
                ..
            }
            | Instruction::PushPackedVariableDyn {
                base,
                validity_base,
                len,
                ..
            } => {
                for base in [base, validity_base] {
                    if let Some(end) = base.checked_add(len) {
                        for index in base..end.min(live.len()) {
                            mark_variable_live(index, live, changed);
                        }
                    }
                }
            }
            Instruction::PushVariableDyn { base, len, .. } => {
                if let Some(end) = base.checked_add(len) {
                    for index in base..end.min(live.len()) {
                        mark_variable_live(index, live, changed);
                    }
                }
            }
            _ => {}
        }
    }
}

fn mark_variable_live(index: usize, live: &mut [bool], changed: &mut bool) {
    if let Some(slot) = live.get_mut(index)
        && !*slot
    {
        *slot = true;
        *changed = true;
    }
}
