//! Function calls in a parameter's value: an analog function's
//! (`constant_analog_function_call`, LRM 2.4 Annex A.8.4) and a digital
//! constant function's (`constant_function_call`, IEEE 1364-2005 section
//! 10.4.5).
//!
//! An analog function call is inlined, as it is in analog code, so the
//! value stays an expression of the parameters it reads and an instance's
//! override flows through it. A digital function call is evaluated where
//! the module is elaborated, as the digital elaboration evaluates it.

use super::SemanticAnalyzer;
use crate::ast::{CallExpr, Expression, NumberLit};
use crate::error::{CompileError, CompileResult, SemanticError, SemanticErrorKind};
use crate::numeric_literal::NumericLiteralValue;
use smol_str::SmolStr;

impl SemanticAnalyzer {
    /// `default` with its function calls inlined or evaluated, or `None`
    /// when it calls no function of the module.
    pub(super) fn default_with_function_calls(
        &mut self,
        default: &Expression,
    ) -> CompileResult<Option<Expression>> {
        if !self.calls_module_function(default) {
            return Ok(None);
        }
        if self.calls_function_with_outputs(default) {
            return Err(Self::output_in_parameter(default.span()));
        }
        let effects = self.function_side_effects.len();
        let declaration = std::mem::replace(&mut self.lowering_declaration_constant, true);
        let lowered = self.lower_expression(default);
        self.lowering_declaration_constant = declaration;
        let lowered = lowered?;
        if self.function_side_effects.len() > effects {
            self.function_side_effects.truncate(effects);
            return Err(Self::output_in_parameter(default.span()));
        }
        Ok(Some(lowered))
    }

    fn output_in_parameter(span: crate::source::Span) -> CompileError {
        CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::InvalidExpression(
                "A parameter's value can call an analog function only if the function sets no \
                 output or inout argument."
                    .into(),
            ),
            span,
        ))
    }

    fn calls_function_with_outputs(&self, expression: &Expression) -> bool {
        let mut calls = false;
        let mut stack = vec![expression];
        while let Some(expression) = stack.pop() {
            match expression {
                Expression::Call(call) => {
                    calls |= self.user_functions.get(&call.name).is_some_and(|function| {
                        function
                            .params
                            .iter()
                            .any(|param| param.direction != crate::ast::ParamDirection::Input)
                    });
                    stack.extend(&call.args);
                }
                Expression::SystemFunction(call) => stack.extend(&call.args),
                Expression::Binary(binary) => stack.extend([&*binary.left, &*binary.right]),
                Expression::Unary(unary) => stack.push(&unary.operand),
                Expression::Conditional(conditional) => stack.extend(conditional.operands()),
                _ => {}
            }
        }
        calls
    }

    fn calls_module_function(&self, expression: &Expression) -> bool {
        match expression {
            Expression::Call(call)
                if self.user_functions.contains_key(&call.name)
                    || self.digital_function_names.contains(&call.name) =>
            {
                true
            }
            Expression::Call(call) => call.args.iter().any(|a| self.calls_module_function(a)),
            Expression::SystemFunction(call) => {
                call.args.iter().any(|a| self.calls_module_function(a))
            }
            Expression::Binary(binary) => {
                self.calls_module_function(&binary.left)
                    || self.calls_module_function(&binary.right)
            }
            Expression::Unary(unary) => self.calls_module_function(&unary.operand),
            Expression::Conditional(conditional) => conditional
                .operands()
                .any(|operand| self.calls_module_function(operand)),
            _ => false,
        }
    }

    /// A digital function called in a constant expression, as the value the
    /// digital elaboration gives it.
    pub(super) fn digital_constant_call(&self, call: &CallExpr) -> Option<Expression> {
        let value = crate::canonical_ir::digital_lower::elaboration_constant(
            &Expression::Call(call.clone()),
            &self.digital_selector_constants,
            self.current_time_scale,
        )?;
        let (value, raw): (f64, SmolStr) = match value {
            NumericLiteralValue::Integer(value) => (value as f64, value.to_string().into()),
            NumericLiteralValue::Real(value) => (value, SmolStr::default()),
        };
        Some(Expression::Number(NumberLit {
            value,
            raw,
            span: call.span,
        }))
    }
}
