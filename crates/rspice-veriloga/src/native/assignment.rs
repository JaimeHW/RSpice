//! Architecture-neutral assignment-pass plan.
//!
//! Lowering resolves direct and indexed targets before machine codegen. Both
//! native backends consume this exact recursive plan, preserving source order
//! and the bounded runtime-loop contract.

#![cfg_attr(not(feature = "native"), allow(dead_code))]

use super::expr::{NativeOp, NativeProgram};
use std::collections::{BTreeSet, HashSet};
pub(crate) const MAX_ASSIGNMENT_CHUNK_OPERATIONS: usize = 12 * 1024;

#[derive(Debug)]
pub(crate) enum NativeAssignment {
    Direct {
        var_index: usize,
        program: NativeProgram,
    },
    Indexed {
        base: usize,
        len: usize,
        lower: i64,
        index: NativeProgram,
        value: NativeProgram,
    },
    Loop {
        condition: NativeProgram,
        body: Vec<NativeAssignment>,
    },
    Task(crate::analog_tasks::AnalogTaskCall<NativeProgram, crate::canonical_ir::SourceSpanRef>),
}

/// The postfix assignment stream flattens procedural branches to reads of
/// synthetic guard snapshots. Prove each reaching write in the final phase,
/// including both arms of selects. A name alone can never certify a value.
/// Only overlapping writes invalidate a proof. A task journals effects
/// without writing variable slots. A loop can run zero or more times, so
/// we forget its possible targets without learning any facts in the loop.
pub(super) fn mark_fixed_guards(
    assignments: &mut [NativeAssignment],
    names: &[smol_str::SmolStr],
    event_state: &[usize],
) {
    let mut fixed = BTreeSet::new();
    for assignment in assignments {
        if !fixed.is_empty() {
            forget_written_guards(assignment, &mut fixed);
            match assignment {
                NativeAssignment::Direct { program, .. } => program.mark_fixed_guard_reads(&fixed),
                NativeAssignment::Indexed { index, value, .. } => {
                    index.mark_fixed_guard_reads(&fixed);
                    value.mark_fixed_guard_reads(&fixed);
                }
                _ => {}
            }
        }
        let NativeAssignment::Direct { var_index, program } = assignment else {
            continue;
        };
        if names
            .get(*var_index)
            .is_some_and(|name| crate::derivative_rules::guard_snapshot(name))
            && event_state.binary_search(var_index).is_err()
            && program.ops().iter().all(|&op| match op {
                NativeOp::LoadVariable(input) => fixed.contains(&input),
                _ => op.fixed_guard_op(),
            })
        {
            fixed.insert(*var_index);
        }
    }
}

/// Walk each loop body once, independent of the trip count. Look up only
/// proven slots in an indexed write's range, even for a large model array.
fn forget_written_guards(assignment: &NativeAssignment, fixed: &mut BTreeSet<usize>) {
    let mut nested = Vec::new();
    let mut writes = std::slice::from_ref(assignment);
    loop {
        for write in writes {
            if fixed.is_empty() {
                return;
            }
            match write {
                NativeAssignment::Direct { var_index, .. } => {
                    fixed.remove(var_index);
                }
                NativeAssignment::Indexed { base, len, .. } => {
                    let range = *base..base.saturating_add(*len);
                    while let Some(slot) = fixed.range(range.clone()).next().copied() {
                        fixed.remove(&slot);
                    }
                }
                NativeAssignment::Loop { body, .. } => nested.push(body.as_slice()),
                NativeAssignment::Task(_) => {}
            }
        }
        let Some(body) = nested.pop() else {
            return;
        };
        writes = body;
    }
}

pub(crate) fn operation_count(assignment: &NativeAssignment) -> usize {
    match assignment {
        NativeAssignment::Task(task) => task
            .expressions()
            .map(|program| program.ops().len())
            .fold(1_usize, usize::saturating_add),
        NativeAssignment::Direct { program, .. } => program.ops().len(),
        NativeAssignment::Indexed { index, value, .. } => {
            index.ops().len().saturating_add(value.ops().len())
        }
        NativeAssignment::Loop { condition, body } => condition.ops().len().saturating_add(
            body.iter()
                .map(operation_count)
                .fold(0_usize, usize::saturating_add),
        ),
    }
}

pub(crate) fn chunk_ranges(assignments: &[NativeAssignment]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0_usize;
    let mut operations = 0_usize;
    for (index, assignment) in assignments.iter().enumerate() {
        let cost = operation_count(assignment);
        if index > start && operations.saturating_add(cost) > MAX_ASSIGNMENT_CHUNK_OPERATIONS {
            ranges.push(start..index);
            start = index;
            operations = 0;
        }
        operations = operations.saturating_add(cost);
    }
    if start < assignments.len() {
        ranges.push(start..assignments.len());
    }
    ranges
}

/// Partition one already-bounded assignment slice into maximal batches that
/// can share pure SSA values without observing a stale variable load.
/// Indexed assignments and loops remain singleton barriers. A later direct
/// assignment starts a new batch whenever it reads or rewrites a variable
/// published earlier in the current batch.
pub(crate) fn shareable_batch_ranges(
    assignments: &[NativeAssignment],
) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0_usize;
    while start < assignments.len() {
        let NativeAssignment::Direct {
            var_index: first_target,
            program,
        } = &assignments[start]
        else {
            ranges.push(start..start + 1);
            start += 1;
            continue;
        };
        if program.needs_guarded_conditionals() {
            ranges.push(start..start + 1);
            start += 1;
            continue;
        }
        let mut published = HashSet::new();
        published.insert(*first_target);
        let mut end = start + 1;
        while end < assignments.len() {
            let NativeAssignment::Direct { var_index, program } = &assignments[end] else {
                break;
            };
            if program.needs_guarded_conditionals()
                || published.contains(var_index)
                || program_reads_any_variable(program, &published)
            {
                break;
            }
            published.insert(*var_index);
            end += 1;
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

fn program_reads_any_variable(program: &NativeProgram, variables: &HashSet<usize>) -> bool {
    program.ops().iter().any(|op| match *op {
        NativeOp::LoadVariable(index) | NativeOp::LoadFixedGuard(index) => {
            variables.contains(&index)
        }
        NativeOp::LoadDiscreteVariableDyn {
            base,
            validity_base,
            len,
            ..
        }
        | NativeOp::LoadPackedVariableDyn {
            base,
            validity_base,
            len,
            ..
        } => [base, validity_base].into_iter().any(|base| {
            let end = base.checked_add(len);
            variables
                .iter()
                .any(|index| *index >= base && end.is_none_or(|end| *index < end))
        }),
        NativeOp::LoadVariableDyn { base, len, .. } => {
            let end = base.checked_add(len);
            variables
                .iter()
                .any(|index| *index >= base && end.map_or(true, |exclusive| *index < exclusive))
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_ASSIGNMENT_CHUNK_OPERATIONS, NativeAssignment, chunk_ranges, operation_count,
        shareable_batch_ranges,
    };
    use crate::jit::expr::{NativeOp, NativeProgram};

    fn constant_assignment(var_index: usize) -> NativeAssignment {
        NativeAssignment::Direct {
            var_index,
            program: NativeProgram::from_ops_for_test(
                vec![NativeOp::Const(var_index as f64)],
                1,
                Vec::new(),
                Vec::new(),
            ),
        }
    }

    #[test]
    fn fixed_guard_reads_require_a_reaching_fixed_snapshot_in_this_phase() {
        use NativeOp::*;

        let direct = |var_index, ops| NativeAssignment::Direct {
            var_index,
            program: NativeProgram::from_ops_for_test(ops, 3, vec![], vec![]),
        };
        for (name, op, retained, fixed) in [
            ("__guard 1", LoadParam(0), false, true),
            ("__guard 1", LoadVariable(1), false, false),
            ("__guard 1", Analysis(5), false, false),
            ("__guard 1", LoadParam(0), true, false),
            ("__guard1", LoadParam(0), false, false),
        ] {
            let mut phase = [
                direct(0, vec![LoadParam(0)]),
                direct(0, vec![op, Const(1.), Const(0.), IfElse]),
                direct(
                    2,
                    vec![
                        LoadVariable(0),
                        LoadVariable(1),
                        DdtState(0),
                        Const(0.),
                        IfElse,
                    ],
                ),
            ];
            super::mark_fixed_guards(
                &mut phase,
                &[name.into(), "x".into(), "y".into()],
                if retained { &[0] } else { &[] },
            );
            let NativeAssignment::Direct { program, .. } = &phase[2] else {
                unreachable!()
            };
            assert_eq!(
                program.ops()[0],
                if fixed {
                    LoadFixedGuard(0)
                } else {
                    LoadVariable(0)
                }
            );
            assert_eq!(program.ops()[1], LoadVariable(1));
        }
    }

    #[test]
    fn possible_loop_writes_remove_only_overlapping_guard_proofs() {
        let constant =
            || NativeProgram::from_ops_for_test(vec![NativeOp::Const(0.)], 1, vec![], vec![]);
        let assignment = NativeAssignment::Loop {
            condition: constant(),
            body: vec![
                constant_assignment(1),
                NativeAssignment::Indexed {
                    base: 3,
                    len: 2,
                    lower: 0,
                    index: constant(),
                    value: constant(),
                },
                NativeAssignment::Loop {
                    condition: constant(),
                    body: vec![constant_assignment(7)],
                },
            ],
        };
        let mut fixed = std::collections::BTreeSet::from([0, 1, 2, 3, 4, 5, 7]);
        super::forget_written_guards(&assignment, &mut fixed);
        assert_eq!(fixed, std::collections::BTreeSet::from([0, 2, 5]));
    }

    #[test]
    fn chunks_bound_operation_count_without_reordering() {
        let assignments = (0..=MAX_ASSIGNMENT_CHUNK_OPERATIONS)
            .map(constant_assignment)
            .collect::<Vec<_>>();
        assert_eq!(
            chunk_ranges(&assignments),
            vec![
                0..MAX_ASSIGNMENT_CHUNK_OPERATIONS,
                MAX_ASSIGNMENT_CHUNK_OPERATIONS..MAX_ASSIGNMENT_CHUNK_OPERATIONS + 1,
            ]
        );
    }

    #[test]
    fn recursive_loop_cost_includes_condition_and_body() {
        let assignment = NativeAssignment::Loop {
            condition: NativeProgram::from_ops_for_test(
                vec![NativeOp::Const(1.0)],
                1,
                Vec::new(),
                Vec::new(),
            ),
            body: vec![constant_assignment(0), constant_assignment(1)],
        };
        assert_eq!(operation_count(&assignment), 3);
    }

    #[test]
    fn shareable_batches_stop_at_variable_dependencies_and_control_flow() {
        let assignments = vec![
            constant_assignment(0),
            constant_assignment(1),
            NativeAssignment::Direct {
                var_index: 2,
                program: NativeProgram::from_ops_for_test(
                    vec![NativeOp::LoadVariable(0)],
                    1,
                    Vec::new(),
                    Vec::new(),
                ),
            },
            constant_assignment(3),
            NativeAssignment::Loop {
                condition: NativeProgram::from_ops_for_test(
                    vec![NativeOp::Const(0.0)],
                    1,
                    Vec::new(),
                    Vec::new(),
                ),
                body: Vec::new(),
            },
            constant_assignment(4),
        ];
        assert_eq!(
            shareable_batch_ranges(&assignments),
            vec![0..2, 2..4, 4..5, 5..6]
        );
    }

    #[test]
    fn dynamic_variable_reads_conservatively_split_overlapping_batches() {
        let assignments = vec![
            constant_assignment(5),
            NativeAssignment::Direct {
                var_index: 9,
                program: NativeProgram::from_ops_for_test(
                    vec![NativeOp::LoadVariableDyn {
                        base: 4,
                        len: 3,
                        lower: 0,
                    }],
                    1,
                    Vec::new(),
                    Vec::new(),
                ),
            },
        ];
        assert_eq!(shareable_batch_ranges(&assignments), vec![0..1, 1..2]);
    }

    #[test]
    fn conditional_errors_are_assignment_batch_barriers() {
        let guarded = NativeAssignment::Direct {
            var_index: 1,
            program: NativeProgram::from_ops_for_test(
                vec![
                    NativeOp::Const(0.0),
                    NativeOp::Const(3e9),
                    NativeOp::IntegerCast,
                    NativeOp::Const(2.0),
                    NativeOp::IfElse,
                ],
                3,
                Vec::new(),
                Vec::new(),
            ),
        };
        assert_eq!(
            shareable_batch_ranges(&[
                constant_assignment(0),
                guarded,
                constant_assignment(2),
                constant_assignment(3)
            ]),
            vec![0..1, 1..2, 2..4]
        );
    }
}
