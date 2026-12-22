//! A noise function whose argument calls an operator with history.
//!
//! An ordinary evaluation gives a noise function the value zero and never
//! evaluates its arguments, so a `transition` written in one would take no
//! step of a transient, and the noise measured there would find no output to
//! read. The analyzer writes such an argument as the assignment that computes
//! it, which every evaluation runs:
//!
//! ```text
//! power = 4*k*T*transition(g, 0, tr, tf);
//! white_noise(power, "thermal")
//! ```

use super::*;

impl SemanticAnalyzer {
    /// Whether `call` is a noise function with an argument that calls an
    /// operator with history.
    pub(super) fn is_noise_with_history(&self, call: &CallExpr) -> bool {
        matches!(
            call.name.as_str(),
            "white_noise" | "flicker_noise" | "noise_table" | "noise_table_log"
        ) && self.user_function_for_call(call).is_none()
            && call.args.iter().any(|arg| self.calls_history_operator(arg))
    }

    /// `ddt`, `idt` and `idtmod` are not among these: noise reads each of them
    /// by rules of its own.
    fn calls_history_operator(&self, expression: &Expression) -> bool {
        let mut found = false;
        visit_expression(expression, &mut |value| {
            if let Expression::Call(call) = value {
                found |= matches!(
                    call.name.as_str(),
                    "transition"
                        | "slew"
                        | "absdelay"
                        | "last_crossing"
                        | "laplace_nd"
                        | "laplace_np"
                        | "laplace_zd"
                        | "laplace_zp"
                        | "zi_nd"
                        | "zi_np"
                        | "zi_zd"
                        | "zi_zp"
                ) && self.user_function_for_call(call).is_none();
            }
        });
        found
    }

    /// Assign each such argument of `call` in `sink`, a table's one entry at a
    /// time, and return the call that reads the assigned values.
    pub(super) fn materialize_noise_with_history(
        &mut self,
        call: &CallExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Expression> {
        let mut call = call.clone();
        for arg in &mut call.args {
            if let Expression::ArrayLiteral(table) = arg {
                for element in &mut table.elements {
                    if let ArrayLiteralElement::Value(value) = element {
                        self.assign_noise_operand(value, module, sink)?;
                    }
                }
            } else {
                self.assign_noise_operand(arg, module, sink)?;
            }
        }
        Ok(Expression::Call(call))
    }

    fn assign_noise_operand(
        &mut self,
        operand: &mut Expression,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        if !self.calls_history_operator(operand) {
            *operand = self.materialize_output_function_calls(operand, module, sink)?;
            return Ok(());
        }
        let span = operand.span();
        self.local_counter += 1;
        let name: SmolStr = format!("$rspice$noise${}", self.local_counter).into();
        self.register_function_temp(module, name.clone(), VarType::Real, span)?;
        let read = Expression::Identifier(Identifier {
            name: name.clone(),
            span,
        });
        let assignment = AnalogStatement::Assignment(AssignmentStmt {
            target: LValue::Variable { name, span },
            value: std::mem::replace(operand, read),
            span,
        });
        self.analyze_statement(&assignment, module, sink)
    }
}
