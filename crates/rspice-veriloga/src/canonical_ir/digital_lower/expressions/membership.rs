//! IEEE 1800-2017 11.4.6, 11.4.13 and 12.5.4. Share ordinary integral
//! comparison, real comparison and short-circuit lowering on every backend.
use super::*;

mod arrays;

const BIT: CfgValueType = CfgValueType::FourState { width: 1 };

pub(super) fn common(a: Shape, b: Shape) -> Shape {
    Shape {
        width: a.width.max(b.width),
        signed: a.signed && b.signed,
        short: a.common_short(b),
        real: a.real || b.real,
    }
}

pub(super) fn mode(shape: Shape) -> Mode {
    if shape.real {
        super::value_mode(shape)
    } else {
        Mode::Operand(Context {
            width: shape.width,
            signed: shape.signed,
        })
    }
}

/// Mask only positions where the pattern is X or Z. Ordinary equality then
/// produces zero on a known mismatch and X on a remaining unknown comparison.
pub(super) fn wildcard(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    context: Context,
    left: ValueId,
    right: ValueId,
    negate: bool,
) -> ValueId {
    let ty = CfgValueType::FourState {
        width: context.width,
    };
    let (care, pattern) =
        if let Some(CfgValueKind::FourStateConstant(value)) = lowerer.builder.kind_of(right) {
            if value.has_unknown() {
                // Most decoder patterns are constants. Build the mask once.
                let mut pattern = value.clone();
                pattern.coerce_two_state();
                let mut mask = FourStateValue::zero(context.width);
                for index in 0..context.width {
                    if matches!(value.bit(index), FourStateBit::Zero | FourStateBit::One) {
                        mask.set_bit(index, FourStateBit::One);
                    }
                }
                let mask = lowerer
                    .builder
                    .push_leaf(ty, CfgValueKind::FourStateConstant(mask));
                let pattern = lowerer
                    .builder
                    .push_leaf(ty, CfgValueKind::FourStateConstant(pattern));
                (Some(mask), pattern)
            } else {
                (None, right)
            }
        } else {
            // Known positions are the union of the RHS's known ones and zeros.
            // Reuse the single evaluation even for a function with side effects.
            let ones = lowerer.convert_two_state(block, right);
            let inverted =
                lowerer
                    .builder
                    .push(block, ty, CfgValueKind::DigitalBitwiseNot { input: right });
            let zeros = lowerer.convert_two_state(block, inverted);
            let mask = lowerer.builder.push(
                block,
                ty,
                CfgValueKind::DigitalBitwise {
                    op: BitwiseOp::Or,
                    left: ones,
                    right: zeros,
                },
            );
            (Some(mask), ones)
        };
    let left = if let Some(mask) = care {
        lowerer.builder.push(
            block,
            ty,
            CfgValueKind::DigitalBitwise {
                op: BitwiseOp::And,
                left,
                right: mask,
            },
        )
    } else {
        left
    };
    lowerer.builder.push(
        block,
        BIT,
        CfgValueKind::DigitalEquality {
            left,
            right: pattern,
            signed: context.signed,
            negate,
        },
    )
}

/// The first step consumes the selector. Later steps consume one partial
/// result and evaluate the next item only if there has been no known hit.
pub(super) fn schedule<'a>(
    lowerer: &mut ProcessLowerer<'_>,
    pending: &mut Vec<Work<'a>>,
    block: BlockId,
    shape: Shape,
    items: &'a [Expression],
    selector: Option<ValueId>,
    previous: ValueId,
) -> Option<ValueId> {
    let (label, rest) = items.split_first().expect("nonempty membership set");
    let needle = selector.unwrap_or(previous);
    if !rest.is_empty() {
        pending.push(Work::Membership(block, shape, rest, Some(needle)));
    }
    let block = if selector.is_some() {
        let frame = LogicalFrame::start(lowerer, block, LogicalOp::Or, previous);
        let rhs = frame.right_block;
        pending.push(Work::LogicalRight(frame));
        rhs
    } else {
        block
    };
    if let Some(value) = lowerer.array_membership(block, shape, needle, label) {
        return Some(value);
    }
    pending.push(Work::Member(block, shape, label, needle));
    let mode = mode(shape);
    if let Expression::Digital(DigitalExpr::ValueRange(range)) = label {
        for bound in range.upper.iter().chain(&range.lower) {
            pending.push(Work::Expression(block, bound, mode));
        }
    } else {
        pending.push(Work::Expression(block, label, mode));
    }
    None
}

pub(super) fn finish(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    shape: Shape,
    label: &Expression,
    selector: ValueId,
    values: &mut Vec<ValueId>,
) -> ValueId {
    let count = match label {
        Expression::Digital(DigitalExpr::ValueRange(range)) => {
            usize::from(range.lower.is_some()) + usize::from(range.upper.is_some())
        }
        _ => 1,
    };
    let start = values.len() - count;
    let mut operands = values[start..].iter().copied();
    let result = member(lowerer, block, shape, selector, label, |_, _| {
        operands.next().expect("member operand")
    });
    values.truncate(start);
    result
}

impl ProcessLowerer<'_> {
    pub(in crate::canonical_ir::digital_lower) fn inside_case_item(
        &mut self,
        block: BlockId,
        shape: Shape,
        selector: ValueId,
        label: &Expression,
    ) -> ValueId {
        let hit = self
            .array_membership(block, shape, selector, label)
            .unwrap_or_else(|| {
                member(self, block, shape, selector, label, |this, expr| {
                    lower(this, block, expr, mode(shape))
                })
            });
        // The case form accepts only a known 1. An X comparison is a miss
        // even in a uniqueness check spanning several items.
        self.convert_two_state(block, hit)
    }
}

fn member(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    shape: Shape,
    selector: ValueId,
    label: &Expression,
    mut operand: impl FnMut(&mut ProcessLowerer<'_>, &Expression) -> ValueId,
) -> ValueId {
    let Expression::Digital(DigitalExpr::ValueRange(range)) = label else {
        let right = operand(lowerer, label);
        if shape.real {
            return lowerer.builder.push(
                block,
                BIT,
                CfgValueKind::DigitalRealCompare {
                    op: RealCompareOp::Eq,
                    left: selector,
                    right,
                },
            );
        }
        let context = Context {
            width: shape.width,
            signed: shape.signed,
        };
        return wildcard(lowerer, block, context, selector, right, false);
    };
    let mut compare = |bound: &Expression, lower: bool| {
        let right = operand(lowerer, bound);
        let test = if shape.real {
            CfgValueKind::DigitalRealCompare {
                op: if lower {
                    RealCompareOp::Ge
                } else {
                    RealCompareOp::Le
                },
                left: selector,
                right,
            }
        } else {
            CfgValueKind::DigitalRelational {
                op: if lower {
                    RelationalOp::Ge
                } else {
                    RelationalOp::Le
                },
                left: selector,
                right,
                signed: shape.signed,
            }
        };
        lowerer.builder.push(block, BIT, test)
    };
    let low = range.lower.as_deref().map(|expr| compare(expr, true));
    let high = range.upper.as_deref().map(|expr| compare(expr, false));
    match (low, high) {
        (Some(left), Some(right)) => lowerer.builder.push(
            block,
            BIT,
            CfgValueKind::DigitalLogical {
                op: LogicalOp::And,
                left,
                right,
            },
        ),
        (Some(test), None) | (None, Some(test)) => test,
        (None, None) => unreachable!("parser rejects an entirely unbounded range"),
    }
}
