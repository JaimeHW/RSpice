//! IEEE 1800-2017 12.4.2 and 12.5.3. Check matches before running a body.
//! A priority chain stops at its first true condition. Unique chains evaluate
//! each predicate once, then dispatch on the saved results in source order.

use super::*;
use crate::ast::{CaseKind, DecisionQualifier, DigitalConditional, DigitalExpr};

const BIT: CfgValueType = CfgValueType::FourState { width: 1 };

/// A common exact decoder can retain normal short-circuit case dispatch.
/// Prove the labels disjoint only when every bit survives context sizing.
pub(super) fn disjoint_labels(case: &DigitalCase, width: u32) -> bool {
    if case.kind != CaseKind::Exact || width > 64 {
        return false;
    }
    let mut seen = HashSet::with_capacity(case.items.len());
    case.items
        .iter()
        .flat_map(|item| &item.labels)
        .all(|label| {
            let decoded;
            let literal = match label {
                Expression::Number(number) => {
                    let Ok(value) = crate::four_state::decode(&number.raw) else {
                        return false;
                    };
                    decoded = value;
                    &decoded
                }
                Expression::Digital(DigitalExpr::FourState(literal)) => &literal.value,
                _ => return false,
            };
            literal.declared_width == Some(width)
                && seen.insert(
                    literal
                        .bits
                        .iter()
                        .fold(0u128, |word, bit| (word << 2) | *bit as u128),
                )
        })
}

enum Predicate<'a> {
    Lazy(&'a Expression),
    Evaluated(ValueId),
}

struct Decision<'a> {
    qualifier: DecisionQualifier,
    conditional: bool,
    span: Span,
    arms: Vec<(Predicate<'a>, &'a DigitalStatement)>,
    fallback: Option<&'a DigitalStatement>,
}

impl ProcessLowerer<'_> {
    pub(super) fn qualified_if(
        &mut self,
        block: BlockId,
        mut branch: &DigitalConditional,
        qualifier: DecisionQualifier,
    ) -> BlockId {
        let span = branch.span;
        let mut arms = Vec::new();
        let fallback = loop {
            let test = if qualifier == DecisionQualifier::Priority {
                Predicate::Lazy(&branch.condition)
            } else {
                // Branch treats X and Z as false. Normalize them before
                // accumulating matches so X cannot mask two true arms.
                let input = self.condition(block, &branch.condition);
                Predicate::Evaluated(self.builder.push(
                    block,
                    BIT,
                    CfgValueKind::DigitalToTwoState { input },
                ))
            };
            arms.push((test, branch.then_branch.as_ref()));
            match branch.else_branch.as_deref() {
                Some(DigitalStatement::Conditional(next)) => branch = next,
                other => break other,
            }
        };
        self.dispatch_decision(
            block,
            Decision {
                qualifier,
                conditional: true,
                span,
                arms,
                fallback,
            },
        )
    }

    pub(super) fn unique_case(
        &mut self,
        block: BlockId,
        case: &DigitalCase,
        qualifier: DecisionQualifier,
        compare: impl Fn(&mut Self, BlockId, &Expression) -> ValueId,
    ) -> BlockId {
        let mut arms = Vec::with_capacity(case.items.len());
        for item in &case.items {
            let Some((first, rest)) = item.labels.split_first() else {
                continue;
            };
            // Two matching labels of a single case item are one match.
            let mut hit = compare(self, block, first);
            for label in rest {
                let next = compare(self, block, label);
                hit = self.decision_bit(block, BitwiseOp::Or, hit, next);
            }
            arms.push((Predicate::Evaluated(hit), item.statement.as_ref()));
        }
        self.dispatch_decision(
            block,
            Decision {
                qualifier,
                conditional: false,
                span: case.span,
                arms,
                fallback: case.default.as_deref(),
            },
        )
    }

    fn decision_bit(
        &mut self,
        block: BlockId,
        op: BitwiseOp,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.builder
            .push(block, BIT, CfgValueKind::DigitalBitwise { op, left, right })
    }

    fn dispatch_decision(&mut self, mut block: BlockId, decision: Decision<'_>) -> BlockId {
        let Decision {
            qualifier,
            conditional,
            span,
            arms,
            fallback,
        } = decision;
        if qualifier != DecisionQualifier::Priority && !self.constant_expression {
            let mut seen = None;
            let mut overlap = None;
            for (test, _) in &arms {
                let Predicate::Evaluated(hit) = *test else {
                    unreachable!()
                };
                if let Some(previous) = seen {
                    let collision = self.decision_bit(block, BitwiseOp::And, previous, hit);
                    overlap = Some(match overlap {
                        Some(other) => self.decision_bit(block, BitwiseOp::Or, other, collision),
                        None => collision,
                    });
                    seen = Some(self.decision_bit(block, BitwiseOp::Or, previous, hit));
                } else {
                    seen = Some(hit);
                }
            }
            if let Some(condition) = overlap {
                let report = self.builder.create_block();
                let dispatch = self.builder.create_block();
                self.builder.set_terminator(
                    block,
                    CfgTerminator::Branch {
                        condition,
                        then_target: report,
                        then_args: Vec::new(),
                        else_target: dispatch,
                        else_args: Vec::new(),
                    },
                );
                self.builder.seal_block(report);
                self.decision_violation(report, qualifier, conditional, true, span);
                self.builder.set_terminator(
                    report,
                    CfgTerminator::Jump {
                        target: dispatch,
                        args: Vec::new(),
                    },
                );
                self.builder.seal_block(dispatch);
                block = dispatch;
            }
        }
        let join = self.builder.create_block();
        for (test, statement) in arms {
            let condition = match test {
                Predicate::Lazy(expr) => self.condition(block, expr),
                Predicate::Evaluated(value) => value,
            };
            let arm = self.builder.create_block();
            let next = self.builder.create_block();
            self.builder.set_terminator(
                block,
                CfgTerminator::Branch {
                    condition,
                    then_target: arm,
                    then_args: Vec::new(),
                    else_target: next,
                    else_args: Vec::new(),
                },
            );
            self.builder.seal_block(arm);
            self.builder.seal_block(next);
            let exit = self.statement(arm, statement);
            self.builder.set_terminator(
                exit,
                CfgTerminator::Jump {
                    target: join,
                    args: Vec::new(),
                },
            );
            block = next;
        }
        if let Some(statement) = fallback {
            block = self.statement(block, statement);
        } else if qualifier != DecisionQualifier::Unique0 {
            self.decision_violation(block, qualifier, conditional, false, span);
        }
        self.builder.set_terminator(
            block,
            CfgTerminator::Jump {
                target: join,
                args: Vec::new(),
            },
        );
        self.builder.seal_block(join);
        join
    }
}
