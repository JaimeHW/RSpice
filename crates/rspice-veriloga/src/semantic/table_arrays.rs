//! Initial contents of array columns whose first call is statically known.
//! Look only at the writes that precede this call. Declarations and an
//! unfiltered initial_step run before the ordinary analog evaluation.

use super::*;

impl SemanticAnalyzer {
    pub(super) fn initial_table_array(
        &self,
        arg: &Expression,
        sink: &[AnalyzedStatement],
    ) -> CompileResult<Option<Expression>> {
        let Expression::Identifier(id) = arg else {
            return Ok(None);
        };
        let name = self.resolve_substituted_name(&id.name);
        let Some(layout) = self.arrays.get(&name) else {
            return Ok(None);
        };
        if self.parameter_arrays.contains(&name) {
            return Ok(None);
        }
        let error = |reason: &str| {
            CompileError::Semantic(SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "$table_model array '{name}': {reason}"
                )),
                id.span,
            ))
        };
        if !self.guard_stack.is_empty() || self.runtime_loop_depth != 0 {
            return Err(error(
                "cannot determine the first invocation under runtime control flow",
            ));
        }
        let shape = crate::array_index::UnpackedArrayLayout::new(
            &layout.declared_dimensions,
            MAX_PARAMETER_ARRAY_ELEMENTS as usize,
        )
        .map_err(|_| error("invalid table array shape"))?;
        let mut values = vec![None; layout.len];
        collect_initial_values(sink, layout, &mut values, false);
        let literal = |elements| {
            Expression::ArrayLiteral(ArrayLiteralExpr {
                elements,
                assignment_pattern: true,
                span: id.span,
            })
        };
        let mut elements = Vec::with_capacity(layout.len);
        for ordinal in 0..layout.len {
            let offset = shape
                .declaration_slot(ordinal)
                .expect("validated array slot");
            let Some(expr) = values[offset] else {
                return Err(error(&format!(
                    "element {} has no statically known first-call assignment",
                    ordinal + 1
                )));
            };
            // Never substitute the value a variable holds at the call
            // for a value read earlier, at the array write.
            let Some((bound, value)) = constant_dependencies::bound_expression(self, expr)
                .and_then(|bound| self.parameter_only_value(&bound))
            else {
                return Err(error(&format!(
                    "element {} needs runtime data on the first call",
                    ordinal + 1
                )));
            };
            self.physical_selectors.borrow_mut().push(bound);
            elements.push(ArrayLiteralElement::Value(Self::number_expr(
                value,
                expr.span(),
            )));
        }
        let data = match layout.declared_dimensions.as_slice() {
            [_] => literal(elements),
            [_, (left, right)] => {
                let width = left.abs_diff(*right) as usize + 1;
                literal(
                    elements
                        .chunks_exact(width)
                        .map(|row| ArrayLiteralElement::Value(literal(row.to_vec())))
                        .collect(),
                )
            }
            _ => {
                return Err(error(
                    "expected one-dimensional columns or a two-dimensional row array",
                ));
            }
        };
        Ok(Some(data))
    }
}

fn collect_initial_values<'a>(
    statements: &'a [AnalyzedStatement],
    layout: &AnalyzedArray,
    values: &mut [Option<&'a Expression>],
    in_loop: bool,
) {
    for statement in statements {
        match statement {
            AnalyzedStatement::Initialization { body, .. } => {
                collect_initial_values(body, layout, values, in_loop)
            }
            AnalyzedStatement::Loop(loop_) => {
                collect_initial_values(&loop_.body, layout, values, true)
            }
            AnalyzedStatement::Assignment(write)
                if (layout.base..layout.base + layout.len).contains(&write.var_index) =>
            {
                if write.index.is_some() {
                    values.fill(None);
                    continue;
                }
                values[write.var_index - layout.base] = match (
                    &write.expression,
                    write.expression_guard,
                ) {
                    (_, _) if in_loop => None,
                    (expr, AnalogSiteGuard::None) => Some(expr),
                    (Expression::Conditional(select), AnalogSiteGuard::Select) if matches!(select.condition.as_ref(),Expression::Identifier(id) if write.unfiltered_initial_step_guard.as_ref()==Some(&id.name)) => {
                        Some(&select.then_expr)
                    }
                    _ => None,
                };
            }
            _ => {}
        }
    }
}
