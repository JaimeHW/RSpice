//! Parameters declared inside an analog block (LRM 2.4 section 5.3.2:
//! `analog_block_item_declaration` admits a `parameter_declaration`, and
//! `localparam` reads the same). Nothing outside the block can override one,
//! so each is a constant of the block: its uses read its value expression,
//! converted to its declared type, through the block's substitution frame.

use super::*;

impl SemanticAnalyzer {
    pub(super) fn bind_block_parameters<'a>(
        &mut self,
        parameters: &'a [ParameterDecl],
        declared: &mut HashMap<&'a SmolStr, Span>,
    ) -> CompileResult<()> {
        let refuse = |message: String, span: Span| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::InvalidExpression(message),
                span,
            ))
        };
        for parameter in parameters {
            if self.limexp == crate::LimexpMode::Strict {
                self.check_parameter_limexp(parameter)?;
            }
            if let Some(first_defined) = declared.insert(&parameter.name, parameter.span) {
                return Err(CompileError::Semantic(SemanticError::new(
                    SemanticErrorKind::DuplicateSymbol {
                        name: parameter.name.clone(),
                        first_defined,
                    },
                    parameter.span,
                )));
            }
            if !parameter.dimensions.is_empty() {
                return Err(refuse(
                    format!(
                        "Parameter '{}' is an array declared inside a block. Declare a \
                         parameter array at module level.",
                        parameter.name
                    ),
                    parameter.span,
                ));
            }
            if let Some(range) = &parameter.range {
                return Err(refuse(
                    format!(
                        "Parameter '{}' is declared inside a block, where no instance can \
                         give it a value, so its range would check nothing. Remove the range, \
                         or declare the parameter at module level.",
                        parameter.name
                    ),
                    range.span,
                ));
            }
            let Some(default) = &parameter.default else {
                return Err(refuse(
                    format!("Parameter '{}' needs a value.", parameter.name),
                    parameter.span,
                ));
            };
            let mut value = default.clone();
            self.substitute_block_constants(&mut value);
            if !self.expression_is_simulation_invariant(&value) {
                return Err(refuse(
                    format!(
                        "The value of parameter '{}' changes during the run. A parameter's \
                         value may read only literals and other parameters; use a variable \
                         for a value that changes.",
                        parameter.name
                    ),
                    default.span(),
                ));
            }
            let value_type = self.infer_type(&value)?;
            let converted = match (parameter.param_type, value_type) {
                (ParamType::Real, ValueType::Integer) => Expression::Unary(UnaryExpr {
                    op: UnaryOp::ToReal,
                    operand: Box::new(value),
                    span: default.span(),
                }),
                (ParamType::Integer, ValueType::Real) if parameter.type_is_explicit => {
                    Expression::Unary(UnaryExpr {
                        op: UnaryOp::ToInteger,
                        operand: Box::new(value),
                        span: default.span(),
                    })
                }
                (ParamType::String, value_type) if value_type != ValueType::String => {
                    return Err(CompileError::Semantic(SemanticError::new(
                        SemanticErrorKind::TypeMismatch {
                            context: format!("value of parameter '{}'", parameter.name),
                            expected: "string".into(),
                            found: value_type.to_string(),
                        },
                        default.span(),
                    )));
                }
                _ => value,
            };
            self.subst_stack
                .last_mut()
                .expect("a block pushes its substitution frame first")
                .insert(parameter.name.clone(), converted);
        }
        Ok(())
    }

    /// Replace each name the innermost substitution frames bind, so a block
    /// parameter may read one declared before it.
    fn substitute_block_constants(&self, expression: &mut Expression) {
        if let Expression::Identifier(identifier) = expression
            && let Some(value) = self.lookup_substitution(&identifier.name)
        {
            *expression = value;
            return;
        }
        flow_probes::for_child_mut(expression, &mut |child| {
            self.substitute_block_constants(child)
        });
    }
}
