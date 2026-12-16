//! Prove local constancy before taking a potentially singular partial.
//! Keep inactive inputs out of the factor, without changing the primal.
use super::{
    CfgBinaryOp, CfgFunction, CfgTerminator, CfgUnaryOp, CfgValueKind, CfgValueType, ValueId,
};
use crate::derivative_rules::{Flat, Relation};
use std::cell::OnceCell;
use std::collections::HashMap;

type Diamond = (ValueId, ValueId, ValueId);
#[derive(Default)]
pub(super) struct Choices(OnceCell<HashMap<ValueId, Diamond>>);

/// A simple SSA diamond has one dominating condition, two disjoint arms
/// and a two-way join. Carry only the condition into the proof at the join.
/// Arm-local values do not dominate it. Leave loop headers and other joins
/// conservative. Build the index only when a singular input has a merge.
fn diamonds(source: &CfgFunction) -> HashMap<ValueId, Diamond> {
    let mut incoming = vec![0usize; source.blocks.len()];
    for block in &source.blocks {
        match &block.terminator {
            CfgTerminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                incoming[usize::from(*then_target)] += 1;
                incoming[usize::from(*else_target)] += 1;
            }
            CfgTerminator::Jump { target, .. } | CfgTerminator::Wait { resume: target, .. } => {
                incoming[usize::from(*target)] += 1
            }
            _ => {}
        }
    }
    let mut choices = HashMap::new();
    for block in &source.blocks {
        let CfgTerminator::Branch {
            condition,
            then_target,
            else_target,
            ..
        } = block.terminator
        else {
            continue;
        };
        if incoming[usize::from(then_target)] != 1 || incoming[usize::from(else_target)] != 1 {
            continue;
        }
        let CfgTerminator::Jump { target, args: a } = &source.block(then_target).terminator else {
            continue;
        };
        let CfgTerminator::Jump {
            target: other,
            args: b,
        } = &source.block(else_target).terminator
        else {
            continue;
        };
        if target != other || incoming[usize::from(*target)] != 2 {
            continue;
        }
        for ((&param, &x), &y) in source.block(*target).params.iter().zip(a).zip(b) {
            choices.insert(param, (condition, x, y));
        }
    }
    choices
}

impl Choices {
    pub(super) fn path(
        &self,
        source: &CfgFunction,
        input: ValueId,
        live: impl Fn(ValueId) -> bool,
    ) -> Flat<ValueId> {
        // SSA expressions can share operands. Bound the proof search for
        // this factor even when its dependency DAG is very deep or wide.
        let mut remaining = crate::derivative_rules::PROOF_BUDGET;
        self.visit(source, input, &live, &mut remaining)
    }

    fn visit(
        &self,
        source: &CfgFunction,
        id: ValueId,
        live: &impl Fn(ValueId) -> bool,
        budget: &mut usize,
    ) -> Flat<ValueId> {
        if !live(id) {
            return Flat::Always;
        }
        if *budget == 0 {
            return Flat::Never;
        }
        *budget -= 1;
        let (condition, a, b) = match source.value(id).kind {
            CfgValueKind::BlockParameter => {
                let Some(&choice) = self.0.get_or_init(|| diamonds(source)).get(&id) else {
                    return Flat::Never;
                };
                choice
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => (condition, then_value, else_value),
            CfgValueKind::Binary {
                op: op @ (CfgBinaryOp::Max | CfgBinaryOp::Min),
                left,
                right,
            } => {
                return Flat::choice(
                    if op == CfgBinaryOp::Max {
                        Relation::Greater
                    } else {
                        Relation::Less
                    },
                    left,
                    right,
                    !live(left),
                    !live(right),
                );
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::Add | CfgBinaryOp::Sub | CfgBinaryOp::Mul | CfgBinaryOp::Div,
                left,
                right,
            } => {
                let a = self.visit(source, left, live, budget);
                if matches!(a, Flat::Never) {
                    return Flat::Never;
                }
                return a.both(self.visit(source, right, live, budget));
            }
            CfgValueKind::Unary {
                op: CfgUnaryOp::Neg,
                input,
            } => return self.visit(source, input, live, budget),
            _ => return Flat::Never,
        };
        let CfgValueKind::Binary { op, left, right } = source.value(condition).kind else {
            return Flat::Never;
        };
        let cmp = match op {
            CfgBinaryOp::Lt | CfgBinaryOp::Le => Relation::Less,
            CfgBinaryOp::Gt | CfgBinaryOp::Ge => Relation::Greater,
            CfgBinaryOp::Ne => Relation::Unequal,
            CfgBinaryOp::Eq => Relation::Equal,
            _ => return Flat::Never,
        };
        Flat::choice(cmp, left, right, !live(a), !live(b))
    }
}

pub(super) fn regular_argument(op: CfgUnaryOp) -> Option<f64> {
    match op {
        CfgUnaryOp::Sqrt => Some(1.0),
        CfgUnaryOp::Acosh => Some(2.0),
        CfgUnaryOp::Asin | CfgUnaryOp::Acos => Some(0.0),
        _ => None,
    }
}

pub(super) fn protect(
    input: ValueId,
    safe: ValueId,
    flat: Flat<ValueId>,
    mut emit: impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> ValueId {
    fn predicate(
        flat: Flat<ValueId>,
        emit: &mut impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
    ) -> ValueId {
        let (op, left, right) = match flat {
            Flat::Less(a, b) => (CfgBinaryOp::Lt, a, b),
            Flat::Unequal(a, b) => (CfgBinaryOp::Ne, a, b),
            Flat::Both(a, b) => (CfgBinaryOp::And, predicate(*a, emit), predicate(*b, emit)),
            _ => unreachable!(),
        };
        emit(
            CfgValueType::Boolean,
            CfgValueKind::Binary { op, left, right },
        )
    }
    match flat {
        Flat::Never => input,
        Flat::Always => safe,
        _ => {
            let condition = predicate(flat, &mut emit);
            emit(
                CfgValueType::Real,
                CfgValueKind::Select {
                    condition,
                    then_value: safe,
                    else_value: input,
                },
            )
        }
    }
}
