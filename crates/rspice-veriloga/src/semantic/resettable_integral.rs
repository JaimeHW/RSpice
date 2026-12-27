//! `idt(x, ic, assert)` with an assert that changes while the instance runs.
//!
//! Verilog-AMS LRM 2.4, the time integral operator: while the assert is nonzero the output is `ic`, and
//! once it is released the integral restarts from the value `ic` had then.
//! The analyzer writes this with operators every route already compiles, so
//! nothing new reaches a backend:
//!
//! ```text
//! initial = ic;
//! reset = assert;
//! total = idt(x * (reset ? 0 : 1), initial);
//! if (reset) start = total - initial;
//! value = reset ? initial : total - start;
//! ```
//!
//! The ordinary companion stops accumulating while held. Its runtime
//! candidate is also rebased to the IC, with a zero `start`, before an
//! event can release the reset. Otherwise an old integral many orders
//! larger than the IC would erase both it and later small increments
//! through cancellation in `total - start`. At an operating point `idt` gives its
//! initial condition, so `total` is `ic` and the output is `ic` whatever the
//! assert. The release is resolved to the time points the solver takes, as
//! an assert a `cross` or `timer` event sets is resolved to the event's.

use super::*;

/// Compiler-owned variables of a resettable integral.
const IDT_INITIAL: &str = "$rspice$idt_initial$ ";
const IDT_RESET: &str = "$rspice$idt_reset$ ";
const IDT_TOTAL: &str = "$rspice$idt_total$ ";
const IDT_ORIGIN: &str = "$rspice$idt_start$ ";

fn temporary_id(name: &str, role: &str) -> Option<usize> {
    let (prefix, slot) = name.rsplit_once(role)?;
    // Elaboration gives a child variable a unique prefix. An ordinary
    // user variable can contain the same dollars in the middle of its name.
    if !prefix.is_empty() {
        prefix
            .strip_prefix("__rspice_h")?
            .strip_suffix('_')?
            .parse::<usize>()
            .ok()?;
    }
    slot.parse().ok()
}

pub(crate) fn is_integral_origin(name: &str) -> bool {
    temporary_id(name, IDT_ORIGIN).is_some()
}

#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn is_integral_rebase_input(name: &str) -> bool {
    temporary_id(name, IDT_INITIAL).is_some() || temporary_id(name, IDT_RESET).is_some()
}

/// These four declarations are consecutive before any operand is
/// lowered. Elaboration gives each its own hierarchy prefix. Verify
/// every role and suffix so two children can never share an integral.
pub(crate) fn integral_temporaries(names: &[SmolStr], origin: usize) -> Option<[usize; 3]> {
    let initial = origin.checked_sub(3)?;
    let first = temporary_id(names.get(origin)?, IDT_ORIGIN)?.checked_sub(3)?;
    for (i, role) in [IDT_INITIAL, IDT_RESET, IDT_TOTAL].into_iter().enumerate() {
        if temporary_id(&names[initial + i], role)? != first + i {
            return None;
        }
    }
    Some([initial, initial + 1, initial + 2])
}

impl SemanticAnalyzer {
    /// Whether `call` is the built-in `idt` with an initial condition and an
    /// assert that can change while the instance runs. An assert fixed for
    /// the instance keeps the simpler forms of
    /// [`Self::strip_integral_operator_options`].
    pub(super) fn is_resettable_integral(&self, call: &CallExpr) -> bool {
        call.name == "idt"
            && self.user_function_for_call(call).is_none()
            && call.args.len() >= 3
            && !matches!(call.args[1], Expression::NullArgument(_))
            && !matches!(call.args[2], Expression::NullArgument(_))
            && !self.expression_is_simulation_invariant(&call.args[2])
    }

    /// Write `idt(x, ic, assert[, tolerance])` as the statements the module
    /// docs show, into `sink`, and return the value expression.
    pub(super) fn materialize_resettable_integral(
        &mut self,
        call: &CallExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        self.validate_builtin_call_arity(call)?;
        self.validate_null_arguments(call)?;
        let span = call.span;
        let mut hidden = |prefix: &str| -> CompileResult<SmolStr> {
            self.local_counter += 1;
            let name: SmolStr = format!("{prefix}{}", self.local_counter).into();
            self.register_function_temp(module, name.clone(), VarType::Real, span)?;
            Ok(name)
        };
        let initial = hidden(IDT_INITIAL)?;
        let reset = hidden(IDT_RESET)?;
        let total = hidden(IDT_TOTAL)?;
        let start = hidden(IDT_ORIGIN)?;
        let read = |name: &SmolStr| {
            Expression::Identifier(Identifier {
                name: name.clone(),
                span,
            })
        };
        let assign = |name: &SmolStr, value: Expression| {
            AnalogStatement::Assignment(AssignmentStmt {
                target: LValue::Variable {
                    name: name.clone(),
                    span,
                },
                value,
                span,
            })
        };
        let difference = |left: &SmolStr, right: &SmolStr| {
            Expression::Binary(BinaryExpr {
                op: BinaryOp::Sub,
                left: Box::new(read(left)),
                right: Box::new(read(right)),
                span,
            })
        };
        // Keep evaluating any nested operators in x while the integral
        // is held. Only the multiplier is conditional.
        let rate = Expression::Binary(BinaryExpr {
            op: BinaryOp::Mul,
            left: Box::new(call.args[0].clone()),
            right: Box::new(Expression::Conditional(ConditionalExpr {
                condition: Box::new(read(&reset)),
                then_expr: Box::new(Self::number_expr(0.0, span)),
                else_expr: Box::new(Self::number_expr(1.0, span)),
                span,
            })),
            span,
        });
        let mut args = vec![rate, read(&initial)];
        if let Some(tolerance) = call.args.get(3) {
            args.push(Self::number_expr(0.0, span));
            args.push(tolerance.clone());
        }
        let integral = Expression::Call(CallExpr {
            resolved_builtin: call.resolved_builtin,
            name: call.name.clone(),
            args,
            span,
        });
        for statement in [
            assign(&initial, call.args[1].clone()),
            assign(&reset, call.args[2].clone()),
            assign(&total, integral),
            AnalogStatement::Conditional(ConditionalStmt {
                condition: read(&reset),
                then_branch: Box::new(assign(&start, difference(&total, &initial))),
                else_branch: None,
                span,
            }),
        ] {
            self.analyze_statement(&statement, module, sink)?;
        }
        Ok(Expression::Conditional(ConditionalExpr {
            condition: Box::new(read(&reset)),
            then_expr: Box::new(read(&initial)),
            else_expr: Box::new(difference(&total, &start)),
            span,
        }))
    }
}
