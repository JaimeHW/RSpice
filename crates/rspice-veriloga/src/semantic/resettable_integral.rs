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
//! total = idt(x, initial);
//! if (reset) start = total - initial;
//! value = reset ? initial : total - start;
//! ```
//!
//! `total` integrates `x` for the whole run with the ordinary companion, and
//! `start` is read before it is written, so it keeps its value from the last
//! accepted time point: at the first point after a release it holds the
//! integral up to the last point the assert held, and the output is `ic` plus
//! the integral of `x` from there. At an operating point `idt` gives its
//! initial condition, so `total` is `ic` and the output is `ic` whatever the
//! assert. The release is resolved to the time points the solver takes, as
//! an assert a `cross` or `timer` event sets is resolved to the event's.

use super::*;

/// Internal variable holding the integral through the last asserted point.
/// At an event that releases the reset, that point is the event's left limit.
const IDT_ORIGIN: &str = "$rspice$idt_start$";

pub(crate) fn is_integral_origin(name: &str) -> bool {
    let Some((prefix, slot)) = name.rsplit_once(IDT_ORIGIN) else {
        return false;
    };
    // Elaboration gives a child variable a unique prefix. An ordinary
    // user variable can contain the same dollars in the middle of its name.
    slot.parse::<usize>().is_ok()
        && (prefix.is_empty()
            || prefix
                .strip_prefix("__rspice_h")
                .and_then(|id| id.strip_suffix('_'))
                .is_some_and(|id| id.parse::<usize>().is_ok()))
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
        let initial = hidden("$rspice$idt_initial$")?;
        let reset = hidden("$rspice$idt_reset$")?;
        let total = hidden("$rspice$idt_total$")?;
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
        // The integral of the whole run; a tolerance rides along on it, behind
        // a zero assert, which leaves the plain integrator.
        let mut args = vec![call.args[0].clone(), read(&initial)];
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
