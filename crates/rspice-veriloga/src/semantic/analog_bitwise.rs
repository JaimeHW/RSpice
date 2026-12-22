//! The discrete-only operators IEEE 1364-2005 gives integers, read in analog
//! code: bitwise XNOR (section 5.1.9), the reduction operators (5.1.10) and
//! the arithmetic right shift (5.1.12). Verilog-AMS integers are 32-bit and
//! signed (LRM 2.4 section 3.2), so each is written with the operators the
//! continuous domain already has: `~`, `^`, `>>`, comparisons and `&`.
//!
//! `^`, `~^` and `>>>` read an operand more than once that way. A statement
//! evaluates such an operand once, into a variable, so a draw or a call in
//! it happens once and nested operators do not multiply. A parameter's value
//! has no statement to do that in; it holds no draw and no call with
//! effects, and one that would grow past [`MAX_COPIES`] is refused.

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

/// The most operand copies one operator outside a statement may hold: five
/// nested `^` would hold 32 million.
const MAX_COPIES: usize = 1 << 20;

/// How many times the written form of `digital` reads its operand.
fn copies(digital: &DigitalExpr) -> usize {
    match digital {
        DigitalExpr::ArithmeticShiftRight(_) => 3,
        DigitalExpr::Reduction(reduction)
            if matches!(reduction.op, ReductionOp::Xor | ReductionOp::Xnor) =>
        {
            32
        }
        _ => 1,
    }
}

/// Whether the written form of `digital` reads an operand more than once.
pub(super) fn copies_operands(digital: &DigitalExpr) -> bool {
    copies(digital) > 1
}

fn is_single_read(operand: &Expression) -> bool {
    matches!(operand, Expression::Number(_) | Expression::Identifier(_))
}

/// Whether an operand of `digital` needs a variable of its own.
pub(super) fn binds_operands(digital: &DigitalExpr) -> bool {
    copies_operands(digital)
        && digital
            .children()
            .into_iter()
            .any(|operand| !is_single_read(operand))
}

impl SemanticAnalyzer {
    /// Evaluate each operand `expression` would copy once, into a variable.
    pub(super) fn bind_copied_operands(
        &mut self,
        expression: &mut Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let mut operands = Vec::new();
        flow_probes::for_child_mut(expression, &mut |operand| operands.push(operand));
        for operand in operands {
            // A real operand is refused where the operator is lowered; an
            // integer variable would round it silently.
            if is_single_read(operand) || !self.is_integral(operand)? {
                continue;
            }
            let span = operand.span();
            let name = self.evaluate_once(operand.clone(), VarType::Integer, span, module, sink)?;
            *operand = Expression::Identifier(Identifier { name, span });
        }
        Ok(())
    }

    fn is_integral(&self, operand: &Expression) -> CompileResult<bool> {
        let mut typed = operand.clone();
        self.read_substitutions(&mut typed);
        Ok(matches!(
            self.infer_type(&typed)?,
            ValueType::Integer | ValueType::Boolean
        ))
    }

    /// Replace each name an inlined function binds with the value bound to
    /// it, which has the type the function declares; the name itself has
    /// none outside the function, or that of a module variable it hides.
    fn read_substitutions(&self, expression: &mut Expression) {
        if let Expression::Identifier(identifier) = &*expression {
            if let Some(value) = self.lookup_substitution(&identifier.name) {
                *expression = value;
            }
            return;
        }
        flow_probes::for_child_mut(expression, &mut |child| self.read_substitutions(child));
    }

    /// Whether the written form of `expression` holds more than
    /// [`MAX_COPIES`] expressions, counting what a substituted name reads.
    fn copies_too_much(&self, expression: &Expression) -> bool {
        let mut total = 0usize;
        // A substituted value is in the caller's names, which the innermost
        // frame does not bind.
        let mut pending = vec![(expression.clone(), 1usize, true)];
        while let Some((mut expression, count, bound)) = pending.pop() {
            total = total.saturating_add(count);
            if total > MAX_COPIES {
                return true;
            }
            if bound
                && let Expression::Identifier(identifier) = &expression
                && let Some(value) = self.lookup_substitution(&identifier.name)
            {
                pending.push((value, count, false));
                continue;
            }
            let count = match &expression {
                Expression::Digital(digital) => count.saturating_mul(copies(digital)),
                _ => count,
            };
            flow_probes::for_child_mut(&mut expression, &mut |child| {
                let taken = std::mem::replace(child, integer(0, Span::dummy()));
                pending.push((taken, count, bound));
            });
        }
        false
    }

    /// `digital` written with continuous-domain integer operators, or `None`
    /// for a discrete form this does not cover.
    pub(super) fn analog_integer_operator(
        &self,
        digital: &DigitalExpr,
    ) -> CompileResult<Option<Expression>> {
        let integral = |operand: &Expression, construct: &str| -> CompileResult<()> {
            if self.is_integral(operand)? {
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
        if copies_operands(digital) && self.copies_too_much(&Expression::Digital(digital.clone())) {
            return Err(CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(
                    "This expression nests too many `^`, `~^` or `>>>` operators. Give the inner \
                     ones to a localparam or an integer variable first."
                        .into(),
                ),
                digital.span(),
            )));
        }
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
