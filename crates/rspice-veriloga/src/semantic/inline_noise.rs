//! Separate inline process sites from nonlinear transfers. A direct static
//! contribution still supplies the source-wise projection. For a nonlinear
//! term the grouped path differentiates the surrounding expression once per
//! process at zero noise, as it does for a user-assigned sample.

use super::*;

fn has_source(expression: &Expression) -> bool {
    let mut found = false;
    crate::ast::visit_expression(expression, &mut |expr| {
        found |= matches!(expr, Expression::NoiseSource(_));
    });
    found
}

/// Count sites as a linear scan enters each operand. An end marker
/// compares that count with the count on entry instead of walking the
/// operand again. A product needs both sides, a quotient only its divisor.
fn needs_grouped_transfer(term: &mut Expression) -> CompileResult<bool> {
    enum Work<'a> {
        Enter(&'a mut Expression),
        ProductRight(usize, &'a mut Expression),
        NonlinearEnd(usize),
        ConditionEnd(usize, Span),
    }
    use Work::*;
    let mut pending = vec![Enter(term)];
    let mut sources = 0;
    let mut grouped = false;
    while let Some(work) = pending.pop() {
        match work {
            Enter(Expression::NoiseSource(_)) => sources += 1,
            Enter(Expression::Binary(BinaryExpr {
                op: BinaryOp::Mul,
                left,
                right,
                ..
            })) => {
                pending.push(ProductRight(sources, right));
                pending.push(Enter(left));
            }
            ProductRight(before, right) => {
                if sources != before {
                    pending.push(NonlinearEnd(sources));
                }
                pending.push(Enter(right));
            }
            Enter(Expression::Binary(BinaryExpr {
                op: BinaryOp::Div,
                left,
                right,
                ..
            })) => {
                if matches!(**right, Expression::NoiseSource(_)) {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::InvalidAnalogOperator(
                            "a noise source used as a divisor is zero at the operating point"
                                .into(),
                        ),
                        right.span(),
                    )));
                }
                pending.push(Enter(left));
                pending.push(NonlinearEnd(sources));
                pending.push(Enter(right));
            }
            Enter(Expression::Conditional(arm)) => {
                pending.push(Enter(&mut arm.else_expr));
                pending.push(Enter(&mut arm.then_expr));
                pending.push(ConditionEnd(sources, arm.condition.span()));
                pending.push(Enter(&mut arm.condition));
            }
            Enter(expr) => {
                if matches!(
                    expr,
                    Expression::Binary(BinaryExpr {
                        op: BinaryOp::Pow,
                        ..
                    })
                ) || matches!(expr, Expression::SystemFunction(call) if call.name == "$table_model")
                {
                    pending.push(NonlinearEnd(sources));
                }
                flow_probes::for_child_mut(expr, &mut |child| pending.push(Enter(child)));
            }
            NonlinearEnd(before) => grouped |= sources != before,
            ConditionEnd(before, span) if sources != before => {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::InvalidAnalogOperator(
                        "a noise source cannot select a contribution condition".into(),
                    ),
                    span,
                )));
            }
            ConditionEnd(..) => {}
        }
    }
    Ok(grouped)
}

impl SemanticAnalyzer {
    /// Source IDs and operands have already been lowered. Move those values
    /// into guarded assignments without lowering operands or allocating IDs
    /// a second time. Never hoist a sample out of a conditional arm: bind
    /// the conditional result instead, preserving its original control flow.
    pub(super) fn materialize_inline_noise(
        &mut self,
        expression: &mut Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        let mut terms = vec![expression];
        let mut pending = Vec::new();
        while let Some(term) = terms.pop() {
            let term = match term {
                Expression::Binary(BinaryExpr {
                    op: BinaryOp::Add | BinaryOp::Sub,
                    left,
                    right,
                    ..
                }) => {
                    terms.push(&mut **right);
                    terms.push(&mut **left);
                    continue;
                }
                term => term,
            };
            if !needs_grouped_transfer(term)? {
                continue;
            }
            pending.push(term);
            while let Some(expr) = pending.pop() {
                let bind = match expr {
                    Expression::NoiseSource(_) => true,
                    // A conditional is visited as one unit. Its arms are
                    // never scanned again, including when no source occurs.
                    Expression::Conditional(_) if !has_source(expr) => continue,
                    Expression::Conditional(_) => true,
                    _ => false,
                };
                if !bind {
                    let base = pending.len();
                    flow_probes::for_child_mut(expr, &mut |child| pending.push(child));
                    pending[base..].reverse();
                    continue;
                }
                let span = expr.span();
                let name = loop {
                    self.local_counter += 1;
                    let name = SmolStr::from(format!("$rspice$noise$value${}", self.local_counter));
                    if !self.block_local_canonical_name_is_taken(module, &name) {
                        break name;
                    }
                };
                let index = module.variables.len();
                self.register_function_temp(module, name.clone(), VarType::Real, span)?;
                let read = Expression::Identifier(Identifier {
                    name: name.clone(),
                    span,
                });
                let value = std::mem::replace(expr, read);
                self.push_scalar_assignment(&name, index, value, ValueType::Real, span, sink);
            }
        }
        Ok(())
    }
}
