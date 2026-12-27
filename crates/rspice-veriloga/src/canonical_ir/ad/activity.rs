//! Prove local constancy before taking a potentially singular partial.
//! Keep inactive inputs out of the factor, without changing the primal.
use super::{
    BlockId, CfgBinaryOp, CfgBlock, CfgFunction, CfgInstruction, CfgTerminator, CfgUnaryOp,
    CfgValue, CfgValueKind, CfgValueType, ValueId, reverse_postorder,
};
use crate::derivative_rules::{Condition, Flat, Guard, GuardExpr, Relation};
use std::cell::OnceCell;
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct Diamond {
    condition: ValueId,
    join: BlockId,
    arms: [(BlockId, ValueId); 2],
}

#[derive(Default)]
pub(super) struct Choices {
    diamonds: OnceCell<HashMap<ValueId, Diamond>>,
    // One Boolean per reached join and scalar axis (or packed row).
    gates: HashMap<(ValueId, usize), ValueId>,
}

/// A structured SSA diamond has one dominating condition and two disjoint
/// arms. Process inner diamonds first so an arm containing a ternary still
/// has one known exit. Loops and irregular joins remain conservative.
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
    let mut exits = vec![None; source.blocks.len()];
    let mut choices = HashMap::new();
    for id in reverse_postorder(source).into_iter().rev() {
        let block = source.block(id);
        let (condition, yes, no) = match block.terminator {
            CfgTerminator::Jump { .. } => {
                exits[usize::from(id)] = Some(id);
                continue;
            }
            CfgTerminator::Branch {
                condition,
                then_target,
                else_target,
                ..
            } => (condition, then_target, else_target),
            _ => continue,
        };
        if incoming[usize::from(yes)] != 1 || incoming[usize::from(no)] != 1 {
            continue;
        }
        let (Some(a), Some(b)) = (exits[usize::from(yes)], exits[usize::from(no)]) else {
            continue;
        };
        let CfgTerminator::Jump {
            target: join,
            args: left,
        } = &source.block(a).terminator
        else {
            continue;
        };
        let CfgTerminator::Jump {
            target: other,
            args: right,
        } = &source.block(b).terminator
        else {
            continue;
        };
        if a == b || join != other || incoming[usize::from(*join)] != 2 {
            continue;
        }
        exits[usize::from(id)] = exits[usize::from(*join)];
        for ((&param, &x), &y) in source.block(*join).params.iter().zip(left).zip(right) {
            choices.insert(
                param,
                Diamond {
                    condition,
                    join: *join,
                    arms: [(a, x), (b, y)],
                },
            );
        }
    }
    choices
}

/// The two AD builders have different derivative layouts. The scalar
/// predicates use only the original SSA values and the same block graph.
pub(super) struct Proof<'a> {
    pub choices: &'a mut Choices,
    pub source: &'a CfgFunction,
    pub values: &'a mut Vec<CfgValue>,
    pub blocks: &'a mut [CfgBlock],
    pub emitted: &'a mut Vec<CfgInstruction>,
    pub lane: usize,
}

fn relation(op: CfgBinaryOp) -> Option<Relation> {
    Some(match op {
        CfgBinaryOp::Lt | CfgBinaryOp::Le => Relation::Less,
        CfgBinaryOp::Gt | CfgBinaryOp::Ge => Relation::Greater,
        CfgBinaryOp::Ne => Relation::Unequal,
        CfgBinaryOp::Eq => Relation::Equal,
        _ => return None,
    })
}

impl Proof<'_> {
    pub(super) fn path(&mut self, input: ValueId, live: impl Fn(ValueId) -> bool) -> Flat<ValueId> {
        // SSA expressions can share operands. Bound the search even on
        // deep or very wide DAGs, including traversal across merges.
        let mut budget = crate::derivative_rules::PROOF_BUDGET;
        self.visit(input, Some(&live), &mut budget, None)
    }

    fn value(&mut self, kind: CfgValueKind) -> ValueId {
        let id = ValueId::from(self.values.len());
        self.values.push(CfgValue {
            id,
            value_type: CfgValueType::Boolean,
            kind,
        });
        id
    }

    fn emit(&mut self, at: Option<BlockId>, kind: CfgValueKind) -> ValueId {
        let result = self.value(kind);
        let instructions = match at {
            Some(block) => &mut self.blocks[usize::from(block)].instructions,
            None => self.emitted,
        };
        instructions.push(CfgInstruction { result });
        result
    }

    fn flag(&mut self, flat: Flat<ValueId>, at: Option<BlockId>) -> ValueId {
        match flat {
            Flat::Always => self.value(CfgValueKind::BooleanConstant(true)),
            Flat::Never => self.value(CfgValueKind::BooleanConstant(false)),
            _ => predicate(flat, &mut |_, kind| self.emit(at, kind)),
        }
    }

    fn guard_chain(&self, d: Diamond) -> Option<Flat<ValueId>> {
        let source = self.source;
        let inspect = |id| {
            Some(match source.value(id).kind {
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Not,
                    input,
                } => GuardExpr::Not(input),
                CfgValueKind::Binary { op, left, right } => GuardExpr::Compare(Guard {
                    relation: relation(op)?,
                    left,
                    right,
                }),
                CfgValueKind::RealConstant(v @ (0.0 | 1.0)) => GuardExpr::Literal(v == 1.0),
                CfgValueKind::BooleanConstant(v) => GuardExpr::Literal(v),
                CfgValueKind::BlockParameter => {
                    let d = self.choices.diamonds.get()?.get(&id)?;
                    GuardExpr::Branch(d.condition, d.arms[0].1, d.arms[1].1)
                }
                _ => return None,
            })
        };
        // Only terminals dominate both arms when the comparison was skipped.
        Guard::boolean(d.condition, inspect)?.chain(
            Condition::Test(d.arms[0].1),
            Condition::Test(d.arms[1].1),
            inspect,
            |id| {
                matches!(
                    source.value(id).kind,
                    CfgValueKind::RealConstant(_)
                        | CfgValueKind::NodePotential(_)
                        | CfgValueKind::Parameter(_)
                        | CfgValueKind::BranchUnknownFlow(_)
                )
            },
        )
    }

    /// A short-circuit condition is itself a diamond. Its Boolean tangent
    /// is zero even at a tie, so derivative liveness cannot prove stability.
    /// Use the reached comparisons or prove both arms agree.
    fn stable_condition(&mut self, id: ValueId, budget: &mut usize) -> Flat<ValueId> {
        if *budget == 0 {
            return Flat::Never;
        }
        *budget -= 1;
        match self.source.value(id).kind {
            CfgValueKind::RealConstant(_) | CfgValueKind::BooleanConstant(_) => Flat::Always,
            CfgValueKind::Unary {
                op: CfgUnaryOp::Not,
                input,
            } => self.stable_condition(input, budget),
            CfgValueKind::Binary { op, left, right } if relation(op).is_some() => {
                Flat::Unequal(left, right)
            }
            CfgValueKind::BlockParameter => {
                let Some(&d) = self
                    .choices
                    .diamonds
                    .get_or_init(|| diamonds(self.source))
                    .get(&id)
                else {
                    return Flat::Never;
                };
                if let Some(proof) = self.guard_chain(d) {
                    return proof;
                }
                let stable = self.stable_condition(d.condition, budget);
                let yes = self.stable_condition(d.arms[0].1, budget);
                let no = self.stable_condition(d.arms[1].1, budget);
                stable.both(self.join(d, yes, no))
            }
            _ => Flat::Never,
        }
    }

    fn join(&mut self, d: Diamond, yes: Flat<ValueId>, no: Flat<ValueId>) -> Flat<ValueId> {
        match (&yes, &no) {
            (Flat::Never, Flat::Never) => return Flat::Never,
            (Flat::Always, Flat::Always) => return Flat::Always,
            // The branch condition already dominates both arms and their
            // join. Reuse it when the proof just identifies the taken arm.
            (Flat::Always, Flat::Never)
                if self.source.value(d.condition).value_type == CfgValueType::Boolean =>
            {
                return Flat::Predicate(d.condition);
            }
            (Flat::Never, Flat::Always) => return Flat::Zero(d.condition),
            _ => {}
        }
        // Neither arm's values dominate the join. Emit each witness
        // where its operands are available and pass just its Boolean
        // along the edge. No arithmetic moves across a branch.
        let gate = self.value(CfgValueKind::BlockParameter);
        self.blocks[usize::from(d.join)].params.push(gate);
        for ((pred, _), proof) in d.arms.into_iter().zip([yes, no]) {
            let flag = self.flag(proof, Some(pred));
            let CfgTerminator::Jump { args, .. } = &mut self.blocks[usize::from(pred)].terminator
            else {
                unreachable!()
            };
            args.push(flag);
        }
        Flat::Predicate(gate)
    }

    fn visit(
        &mut self,
        id: ValueId,
        live: Option<&dyn Fn(ValueId) -> bool>,
        budget: &mut usize,
        at: Option<BlockId>,
    ) -> Flat<ValueId> {
        // For a zero factor require a proof across all axes, even in
        // scalar AD. A coordinate held fixed on this lane is insufficient.
        if live.map_or_else(
            || {
                matches!(
                    self.source.value(id).kind,
                    CfgValueKind::RealConstant(_)
                        | CfgValueKind::BooleanConstant(_)
                        | CfgValueKind::IntegerConstant(_)
                        | CfgValueKind::Parameter(_)
                        | CfgValueKind::Temperature
                )
            },
            |active| !active(id),
        ) {
            return Flat::Always;
        }
        if *budget == 0 {
            return Flat::Never;
        }
        *budget -= 1;
        let source = self.source;
        let (condition, a, b, diamond) = match source.value(id).kind {
            CfgValueKind::BlockParameter => {
                let Some(&d) = self
                    .choices
                    .diamonds
                    .get_or_init(|| diamonds(source))
                    .get(&id)
                else {
                    return Flat::Never;
                };
                (d.condition, d.arms[0].1, d.arms[1].1, Some(d))
            }
            CfgValueKind::Select {
                condition,
                then_value,
                else_value,
            } => (condition, then_value, else_value, None),
            CfgValueKind::Binary {
                op: op @ (CfgBinaryOp::Max | CfgBinaryOp::Min),
                left,
                right,
            } => {
                return Flat::extreme(
                    if op == CfgBinaryOp::Max {
                        Relation::Greater
                    } else {
                        Relation::Less
                    },
                    left,
                    right,
                    self.visit(left, live, budget, at),
                    self.visit(right, live, budget, at),
                );
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::Mul,
                left,
                right,
            } => {
                return Flat::product(left, right, live, |id, dir| self.visit(id, dir, budget, at));
            }
            CfgValueKind::Binary {
                op: CfgBinaryOp::Sub,
                left,
                right,
            } => {
                let sum = match source.value(left).kind {
                    CfgValueKind::Binary {
                        op: CfgBinaryOp::Add,
                        left,
                        right,
                    } => Some((left, right)),
                    _ => None,
                };
                let Ok(proof) = Flat::difference(
                    left,
                    right,
                    sum,
                    |a, b| a == b,
                    |v| Ok::<_, std::convert::Infallible>(self.visit(v, live, budget, at)),
                );
                return proof;
            }
            CfgValueKind::Binary {
                op:
                    CfgBinaryOp::Add
                    | CfgBinaryOp::Div
                    | CfgBinaryOp::Pow
                    | CfgBinaryOp::Mod
                    | CfgBinaryOp::Hypot
                    | CfgBinaryOp::Atan2,
                left,
                right,
            } => {
                let a = self.visit(left, live, budget, at);
                if matches!(a, Flat::Never) {
                    return Flat::Never;
                }
                return a.both(self.visit(right, live, budget, at));
            }
            // A pure scalar function of locally constant arguments is
            // locally constant too. Leave its primal and domain checks intact.
            CfgValueKind::Unary { op, input }
                if !matches!(op, CfgUnaryOp::LimExp | CfgUnaryOp::FreezeDerivative) =>
            {
                return self.visit(input, live, budget, at);
            }
            _ => return Flat::Never,
        };
        let CfgValueKind::Binary { op, left, right } = source.value(condition).kind else {
            let Some(d) = diamond else {
                return Flat::Never;
            };
            let stable = self.stable_condition(condition, budget);
            if matches!(stable, Flat::Never) {
                return Flat::Never;
            }
            let yes = self.visit(a, live, budget, Some(d.arms[0].0));
            let no = self.visit(b, live, budget, Some(d.arms[1].0));
            return stable.both(self.join(d, yes, no));
        };
        let Some(cmp) = relation(op) else {
            return Flat::Never;
        };
        // A literal index chooses a slot even on exact equality. Use the
        // runtime bounds/rounding operation, without suppressing a bad index.
        if diamond.is_none()
            && op == CfgBinaryOp::Eq
            && let CfgValueKind::ArrayIndex { input, lower, len } = source.value(left).kind
            && let CfgValueKind::RealConstant(index) = source.value(input).kind
            && let CfgValueKind::RealConstant(member) = source.value(right).kind
            && let Ok(offset) =
                crate::array_index::checked_array_slot(index, 0, len as usize, lower)
        {
            return self.visit(
                if offset as f64 == member { a } else { b },
                live,
                budget,
                at,
            );
        }
        if diamond.is_none()
            && op == CfgBinaryOp::Eq
            && let CfgValueKind::ArrayIndex { input, .. } = source.value(left).kind
        {
            // The index can come from a parameter or a branch. Even
            // for single-lane AD, establish stability on every axis.
            let stable = self.visit(input, None, budget, at);
            if matches!(stable, Flat::Never) {
                return Flat::Never;
            }
            let yes = self.visit(a, live, budget, at);
            let no = self.visit(b, live, budget, at);
            let taken = Flat::Predicate(condition).both(yes);
            if matches!(no, Flat::Never) {
                return stable.both(taken);
            }
            let skipped = self.emit(
                at,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Not,
                    input: condition,
                },
            );
            return stable.both(taken.either(Flat::Predicate(skipped).both(no)));
        }
        let stable = Flat::Unequal(left, right);
        let lane = if live.is_some() {
            self.lane
        } else {
            usize::MAX
        };
        if let Some(&gate) = self.choices.gates.get(&(id, lane)) {
            return stable.both(Flat::Predicate(gate));
        }
        let yes = self.visit(a, live, budget, diamond.map(|d| d.arms[0].0).or(at));
        let no = self.visit(b, live, budget, diamond.map(|d| d.arms[1].0).or(at));
        if matches!(yes, Flat::Always | Flat::Never) && matches!(no, Flat::Always | Flat::Never) {
            return Flat::choice(cmp, left, right, yes.unconditional(), no.unconditional());
        }
        if let Some(d) = diamond {
            let proof = self.join(d, yes, no);
            if let Flat::Predicate(gate) = proof {
                self.choices.gates.insert((id, lane), gate);
            }
            stable.both(proof)
        } else {
            // Select operands are already available here. The IR admits
            // numerical selects only, so compose strict Boolean predicates.
            let taken = Flat::choice(cmp, left, right, true, false).both(yes);
            let skipped = Flat::choice(cmp, left, right, false, true).both(no);
            taken.either(skipped)
        }
    }
}

fn predicate(
    flat: Flat<ValueId>,
    emit: &mut impl FnMut(CfgValueType, CfgValueKind) -> ValueId,
) -> ValueId {
    let (op, left, right) = match flat {
        Flat::Predicate(id) => return id,
        Flat::Zero(input) => {
            return emit(
                CfgValueType::Boolean,
                CfgValueKind::Unary {
                    op: CfgUnaryOp::Not,
                    input,
                },
            );
        }
        Flat::Less(a, b) => (CfgBinaryOp::Lt, a, b),
        Flat::Unequal(a, b) => (CfgBinaryOp::Ne, a, b),
        Flat::Both(a, b) => (CfgBinaryOp::And, predicate(*a, emit), predicate(*b, emit)),
        Flat::Either(a, b) => (CfgBinaryOp::Or, predicate(*a, emit), predicate(*b, emit)),
        _ => unreachable!(),
    };
    emit(
        CfgValueType::Boolean,
        CfgValueKind::Binary { op, left, right },
    )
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
