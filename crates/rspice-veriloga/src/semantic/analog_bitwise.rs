//! The discrete-only operators IEEE 1364-2005 gives integers, read in analog
//! code: bitwise XNOR (section 5.1.9), the reduction operators (5.1.10) and
//! the arithmetic right shift (5.1.12). Verilog-AMS integers are 32-bit and
//! signed (LRM 2.4 section 3.2), so each is written with the operators the
//! continuous domain already has: `~`, `^`, `>>`, comparisons and `&`.

use super::*;

fn integer(value: i64, span: Span) -> Expression {
    Expression::Number(NumberLit {
        value: value as f64,
        raw: value.to_string().into(),
        span,
    })
}

fn binary(op: BinaryOp, left: Expression, right: Expression, span: Span) -> Expression {
    Expression::Binary(BinaryExpr {
        op,
        left: Box::new(left),
        right: Box::new(right),
        span,
    })
}

fn bit_not(operand: Expression, span: Span) -> Expression {
    Expression::Unary(UnaryExpr {
        op: UnaryOp::BitNot,
        operand: Box::new(operand),
        span,
    })
}

/// `a`'s 32 bits folded to their parity, 1 when an odd number are set.
fn parity(operand: &Expression, span: Span) -> Expression {
    let mut folded = operand.clone();
    for shift in [16, 8, 4, 2, 1] {
        let shifted = binary(BinaryOp::Shr, folded.clone(), integer(shift, span), span);
        folded = binary(BinaryOp::BitXor, folded, shifted, span);
    }
    binary(BinaryOp::BitAnd, folded, integer(1, span), span)
}

impl SemanticAnalyzer {
    /// `digital` written with continuous-domain integer operators, or `None`
    /// for a discrete form this does not cover.
    pub(super) fn analog_integer_operator(
        &self,
        digital: &DigitalExpr,
    ) -> CompileResult<Option<Expression>> {
        let integral = |operand: &Expression, construct: &str| -> CompileResult<()> {
            if self.infer_type(operand)? == ValueType::Integer {
                return Ok(());
            }
            Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "The {construct} works on integers; this operand is a real value. Convert \
                     it with an integer variable or $rtoi first."
                )),
                operand.span(),
            )))
        };
        Ok(Some(match digital {
            DigitalExpr::Xnor(xnor) => {
                integral(&xnor.left, "bitwise XNOR operator")?;
                integral(&xnor.right, "bitwise XNOR operator")?;
                let span = xnor.span;
                bit_not(
                    binary(
                        BinaryOp::BitXor,
                        (*xnor.left).clone(),
                        (*xnor.right).clone(),
                        span,
                    ),
                    span,
                )
            }
            DigitalExpr::ArithmeticShiftRight(shift) => {
                integral(&shift.left, "arithmetic shift operator")?;
                integral(&shift.right, "arithmetic shift operator")?;
                let span = shift.span;
                let value = (*shift.left).clone();
                let count = (*shift.right).clone();
                // `>>` fills with zeros; a negative value shifts its
                // complement, which is non-negative, and complements back.
                ConditionalExpr::from_arms(
                    [(
                        binary(BinaryOp::Lt, value.clone(), integer(0, span), span),
                        bit_not(
                            binary(
                                BinaryOp::Shr,
                                bit_not(value.clone(), span),
                                count.clone(),
                                span,
                            ),
                            span,
                        ),
                        span,
                    )]
                    .into_iter(),
                    binary(BinaryOp::Shr, value, count, span),
                )
            }
            DigitalExpr::Reduction(reduction) => {
                integral(&reduction.operand, "reduction operator")?;
                let span = reduction.span;
                let operand = &*reduction.operand;
                let compare = |op, bound| binary(op, operand.clone(), integer(bound, span), span);
                match reduction.op {
                    ReductionOp::Or => compare(BinaryOp::Ne, 0),
                    ReductionOp::Nor => compare(BinaryOp::Eq, 0),
                    ReductionOp::And => compare(BinaryOp::Eq, -1),
                    ReductionOp::Nand => compare(BinaryOp::Ne, -1),
                    ReductionOp::Xor => parity(operand, span),
                    ReductionOp::Xnor => binary(
                        BinaryOp::BitXor,
                        parity(operand, span),
                        integer(1, span),
                        span,
                    ),
                }
            }
            _ => return Ok(None),
        }))
    }
}
