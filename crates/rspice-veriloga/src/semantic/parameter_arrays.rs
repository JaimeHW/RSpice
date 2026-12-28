//! Numeric parameter-array storage and cold declaration initialization.
use super::*;

/// Numeric defaults run before declaration assignments. Keep the typed
/// expressions for the parameter arrays that later defaults, ranges or overrides
/// actually read. Binding in declaration order closes transitive dependencies.
#[derive(Debug)]
pub(super) struct ArrayDefault {
    shape: crate::array_index::UnpackedArrayLayout,
    elements: Vec<Expression>,
}

pub(super) fn default_array_reads(module: &Module) -> HashSet<SmolStr> {
    let mut names = HashSet::new();
    let defaults = module
        .parameters
        .iter()
        .chain(&module.localparams)
        .filter_map(|parameter| parameter.default.as_ref());
    let constraints = module
        .parameters
        .iter()
        .filter_map(|parameter| parameter.range.as_ref())
        .flat_map(|range| {
            range
                .bounds
                .iter()
                .flat_map(|bound| [bound.lower.as_ref(), bound.upper.as_ref()])
                .flatten()
                .chain(&range.exclude)
        });
    let overrides = module
        .instances
        .iter()
        .flat_map(|child| &child.parameters)
        .map(|parameter| &parameter.value);
    for value in defaults.chain(constraints).chain(overrides) {
        flow_probes::visit_expression(value, &mut |value| match value {
            Expression::ArrayAccess(read) => {
                names.insert(read.array.clone());
            }
            Expression::Digital(DigitalExpr::ArraySelect(read)) => {
                names.insert(read.name.clone());
            }
            // An array passed whole to a function.
            Expression::Call(call) => {
                names.extend(call.args.iter().filter_map(|argument| match argument {
                    Expression::Identifier(argument) => Some(argument.name.clone()),
                    _ => None,
                }));
            }
            _ => {}
        });
    }
    for alias in &module.aliasparams {
        if names.contains(&alias.alias) {
            names.insert(alias.target.clone());
        }
    }
    names
}

impl SemanticAnalyzer {
    pub(super) fn capture_array_default(
        &self,
        parameter: &ParameterDecl,
        initializer: &Expression,
        defaults: &mut parameter_defaults::LocalDefaults,
    ) -> CompileResult<()> {
        use crate::array_index::UnpackedArrayLayout;
        let bound = |value: &Expression| {
            self.eval_const_value(value)
                .and_then(|value| value.as_exact_i64())
                .ok_or_else(|| {
                    array_error(&parameter.name, "requires integer bounds", value.span())
                })
        };
        let bounds = parameter
            .dimensions
            .iter()
            .map(|dimension| {
                Ok::<_, CompileError>((bound(&dimension.start)?, bound(&dimension.end)?))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let shape = UnpackedArrayLayout::new(&bounds, max_array_elements())
            .map_err(|_| array_error(&parameter.name, "has an invalid shape", parameter.span))?;
        // The declaration validator has already materialized replications.
        let values = crate::array_values::initializer_elements(initializer, &shape, |_| None)
            .map_err(|reason| array_error(&parameter.name, &reason, initializer.span()))?;
        let elements = (0..shape.len())
            .map(|slot| {
                // Reversing each descending axis is its own inverse.
                let ordinal = shape.declaration_slot(slot).expect("checked array slot");
                let value = values[ordinal].clone();
                if parameter.param_type == ParamType::Real {
                    self.coerce_substitution(value, ValueType::Real)
                } else {
                    Ok(value)
                }
            })
            .collect::<CompileResult<_>>()?;
        defaults.arrays.insert(
            parameter.name.clone(),
            std::sync::Arc::new(ArrayDefault { shape, elements }),
        );
        Ok(())
    }
}

impl parameter_defaults::LocalDefaults {
    pub(super) fn expand_array_reads(&self, expression: &mut Expression) -> CompileResult<()> {
        if self.arrays.is_empty() {
            return Ok(());
        }
        let mut budget = parameter_defaults::MAX_EXPANDED_DEFAULT_NODES;
        let mut pending = vec![expression];
        while let Some(value) = pending.pop() {
            let span = value.span();
            let (name, indices, array) = match &*value {
                Expression::ArrayAccess(read) if self.arrays.contains_key(&read.array) => (
                    &read.array,
                    vec![read.index.as_ref()],
                    &self.arrays[&read.array],
                ),
                Expression::Digital(DigitalExpr::ArraySelect(read))
                    if self.arrays.contains_key(&read.name) =>
                {
                    let array = &self.arrays[&read.name];
                    let Some((indices, None)) = read.split(array.shape.axes().len()) else {
                        return Err(array_error(
                            &read.name,
                            "requires one subscript per dimension",
                            span,
                        ));
                    };
                    (&read.name, indices, array)
                }
                _ => {
                    self.expand_call_arrays(value, &mut budget)?;
                    flow_probes::for_child_mut(value, &mut |child| pending.push(child));
                    continue;
                }
            };
            *value = array.read(name, &indices, span, &mut budget)?;
            pending.push(value);
        }
        Ok(())
    }

    /// List the elements of every parameter array `expression` passes whole
    /// to a function.
    pub(super) fn expand_array_arguments(&self, expression: &mut Expression) -> CompileResult<()> {
        if self.arrays.is_empty() {
            return Ok(());
        }
        let mut budget = parameter_defaults::MAX_EXPANDED_DEFAULT_NODES;
        let mut pending = vec![expression];
        while let Some(value) = pending.pop() {
            self.expand_call_arrays(value, &mut budget)?;
            flow_probes::for_child_mut(value, &mut |child| pending.push(child));
        }
        Ok(())
    }

    fn expand_call_arrays(&self, value: &mut Expression, budget: &mut usize) -> CompileResult<()> {
        let Expression::Call(call) = value else {
            return Ok(());
        };
        for argument in &mut call.args {
            if let Expression::Identifier(identifier) = argument
                && let Some(array) = self.arrays.get(&identifier.name)
            {
                *argument = array.list(&identifier.name, identifier.span, budget)?;
            }
        }
        Ok(())
    }
}

fn array_error(name: &str, detail: &str, span: Span) -> CompileError {
    SemanticError::new(
        SemanticErrorKind::InvalidExpression(format!("parameter array '{name}' {detail}")),
        span,
    )
    .into()
}

impl ArrayDefault {
    /// The whole array as an assignment pattern, one level per dimension.
    fn list(&self, name: &str, span: Span, budget: &mut usize) -> CompileResult<Expression> {
        let mut nodes = 0usize;
        let mut level: Vec<_> = (0..self.shape.len())
            .map(|ordinal| {
                let slot = self
                    .shape
                    .declaration_slot(ordinal)
                    .expect("checked array ordinal");
                flow_probes::visit_expression(&self.elements[slot], &mut |_| nodes += 1);
                self.elements[slot].clone()
            })
            .collect();
        *budget = budget
            .checked_sub(nodes)
            .ok_or_else(|| array_error(name, "exceeds the parameter expansion limit", span))?;
        for axis in self.shape.axes().iter().rev() {
            level = level
                .chunks(axis.len())
                .map(|elements| {
                    Expression::ArrayLiteral(ArrayLiteralExpr {
                        elements: elements
                            .iter()
                            .cloned()
                            .map(ArrayLiteralElement::Value)
                            .collect(),
                        keys: None,
                        assignment_pattern: true,
                        span,
                    })
                })
                .collect();
        }
        Ok(level.pop().expect("an array has an element"))
    }

    fn read(
        &self,
        name: &str,
        indices: &[&Expression],
        span: Span,
        budget: &mut usize,
    ) -> CompileResult<Expression> {
        use crate::array_index::{checked_integer_array_slot, checked_rounded_i64};
        let shape = &self.shape;
        if indices.len() != shape.axes().len() {
            return Err(array_error(
                name,
                "requires one subscript per dimension",
                span,
            ));
        }
        let mut offset = 0;
        let mut terms = Vec::new();
        for (axis, &index) in shape.axes().iter().zip(indices) {
            let lower = axis.left.min(axis.right);
            if let Some(value) = SemanticAnalyzer::eval_const_value_with(index, &HashMap::new()) {
                let slot = match value {
                    ConstantValue::Integer(value) => Ok(value),
                    ConstantValue::Real(value) => checked_rounded_i64(value),
                }
                .and_then(|value| checked_integer_array_slot(value, 0, axis.len(), lower))
                .map_err(|_| array_error(name, "index is out of bounds", index.span()))?;
                offset += axis.stride() * slot;
            } else {
                let checked = Expression::Unary(UnaryExpr {
                    op: UnaryOp::ArrayIndex {
                        lower,
                        len: axis.len() as u32,
                    },
                    operand: Box::new(index.clone()),
                    span,
                });
                terms.push(SemanticAnalyzer::binary_expr(
                    BinaryOp::Mul,
                    checked,
                    SemanticAnalyzer::number_expr(axis.stride() as f64, span),
                ));
            }
        }
        let mut charge = |expr: &Expression, copies: usize| -> CompileResult<()> {
            let mut nodes = 0usize;
            flow_probes::visit_expression(expr, &mut |_| nodes += 1);
            *budget = budget
                .checked_sub(nodes.saturating_mul(copies))
                .ok_or_else(|| array_error(name, "exceeds the parameter expansion limit", span))?;
            Ok(())
        };
        if terms.is_empty() {
            charge(&self.elements[offset], 1)?;
            return Ok(self.elements[offset].clone());
        }
        // A scalar index can itself be overridden. A balanced selection
        // keeps expression depth logarithmic and checks source bounds first.
        let index = terms.into_iter().fold(
            SemanticAnalyzer::number_expr(offset as f64, span),
            |lhs, rhs| SemanticAnalyzer::binary_expr(BinaryOp::Add, lhs, rhs),
        );
        charge(&index, self.elements.len())?;
        for element in &self.elements {
            charge(element, 1)?;
        }
        Ok(select(&index, 0, &self.elements))
    }
}

fn select(index: &Expression, start: usize, values: &[Expression]) -> Expression {
    let mid = values.len().div_ceil(2);
    let span = index.span();
    let half = |from, slice: &[Expression]| match slice {
        [] => SemanticAnalyzer::number_expr(0., span),
        [one] => one.clone(),
        _ => select(index, from, slice),
    };
    Expression::Conditional(ConditionalExpr {
        condition: Box::new(SemanticAnalyzer::binary_expr(
            BinaryOp::Lt,
            index.clone(),
            SemanticAnalyzer::number_expr((start + mid) as f64, span),
        )),
        then_expr: Box::new(half(start, &values[..mid])),
        else_expr: Box::new(half(start + mid, &values[mid..])),
        span,
    })
}

impl SemanticAnalyzer {
    pub(super) fn prepare_localparam_array(
        &mut self,
        declaration: &ParameterDecl,
        locals: &parameter_defaults::LocalDefaults,
        declarations: &[ParameterDecl],
        indices: &HashMap<SmolStr, usize>,
        names: &HashSet<SmolStr>,
        computed: &mut Vec<AnalyzedParameter>,
    ) -> CompileResult<(VariableItem, VarType)> {
        let mut parameter = declaration.clone();
        parameter.default = parameter
            .default
            .as_ref()
            .map(|value| locals.expand(value))
            .transpose()?;
        for dimension in &mut parameter.dimensions {
            dimension.start = locals.expand(&dimension.start)?;
            dimension.end = locals.expand(&dimension.end)?;
        }
        if let Some(range) = &mut parameter.range {
            locals.expand_range(range)?;
            self.normalize_range_operands(range)?;
        }
        let default = parameter
            .default
            .as_ref()
            .map(|default| {
                let materialized = self.materialize_replication_expression(
                    default,
                    crate::semantic::max_array_elements(),
                    crate::semantic::max_replication_work(),
                    &format!("default of localparam array '{}'", parameter.name),
                    false,
                )?;
                self.normalize_parameter_array_default(materialized, parameter.param_type)
            })
            .transpose()?;
        let errors = self.errors.len();
        self.validate_parameter_array_declaration(
            &parameter,
            default.as_ref(),
            indices[&parameter.name],
            declarations,
            indices,
        );
        if self.errors.len() > errors {
            return Err(self.errors.remove(errors).into());
        }
        let (var_type, value_type) = match parameter.param_type {
            ParamType::Real => (VarType::Real, ValueType::Real),
            ParamType::Integer => (VarType::Integer, ValueType::Integer),
            ParamType::String => unreachable!("numeric parameter array validation"),
        };
        let default = if parameter.param_type == ParamType::Integer {
            default
                .map(|value| self.coerce_integer_parameter_array_default(value))
                .transpose()?
        } else {
            default
        };
        self.check_parameter_array_values(&parameter, default.as_ref(), names, computed)?;
        self.define_symbol(Symbol {
            name: parameter.name.clone(),
            kind: SymbolKind::Parameter,
            value_type,
            span: parameter.span,
            attrs: Default::default(),
        })?;
        Ok((
            VariableItem {
                name: parameter.name,
                dimensions: parameter.dimensions,
                init: default,
                span: parameter.span,
            },
            var_type,
        ))
    }

    pub(super) fn parameter_array_items(
        module: &AnalyzedModule,
        source: &Module,
    ) -> Vec<(VariableItem, VarType)> {
        module
            .parameters
            .iter()
            .zip(&source.parameters)
            .filter(|(parameter, _)| !parameter.dimensions.is_empty())
            .map(|(parameter, declared)| {
                (
                    VariableItem {
                        name: parameter.name.clone(),
                        // Storage is sized from the bounds as declared, the way
                        // a variable array's is. The analyzed bounds carry an
                        // earlier localparam already normalized for analog
                        // evaluation (`count` becomes `IntAdd(base, 1)`), which
                        // the elaboration evaluator that sizes storage and
                        // protects its parameter dependencies cannot read; it
                        // resolves the localparam name itself.
                        dimensions: declared.dimensions.clone(),
                        init: parameter.default_expr.clone(),
                        span: parameter.dimensions[0].span,
                    },
                    match parameter.param_type {
                        ParamType::Real => VarType::Real,
                        ParamType::Integer => VarType::Integer,
                        ParamType::String => VarType::String,
                    },
                )
            })
            .collect()
    }

    /// Preserve each leaf's packed width before integer normalization
    /// converts arithmetic to the signed 32-bit execution operators. The
    /// normalized values also feed range checks and later defaults.
    pub(super) fn normalize_parameter_array_default(
        &self,
        mut initializer: Expression,
        kind: ParamType,
    ) -> CompileResult<Expression> {
        let target = match kind {
            ParamType::Integer => ValueType::Integer,
            ParamType::Real => ValueType::Real,
            ParamType::String => ValueType::String,
        };
        let mut pending = vec![&mut initializer];
        while let Some(value) = pending.pop() {
            if let Expression::ArrayLiteral(array) = value {
                for element in array.elements.iter_mut().rev() {
                    if let ArrayLiteralElement::Value(child) = element {
                        pending.push(child);
                    }
                }
            } else {
                let sized = self.size_analog_operands(value, target);
                *value = self.normalize_integer_expression(sized.as_ref().unwrap_or(value))?;
            }
        }
        Ok(initializer)
    }

    pub(super) fn initialize_array_storage(
        &mut self,
        item: &VariableItem,
        module: &mut AnalyzedModule,
        statements: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<()> {
        if item.init.is_none() {
            // Invalid parameter declarations are reported by the declaration
            // validator; never turn a missing default into an analyzer panic.
            return Ok(());
        }
        let Some(layout) = self.arrays.get(&item.name).cloned() else {
            // A bound/layout diagnostic has already been recorded.
            return Ok(());
        };
        for (offset, element) in self.array_initializer_values(item, module)? {
            let var_index = layout.base + offset;
            let target = module.variables[var_index].value_type;
            let expression = self.lower_typed_expression(element, target, module, statements)?;
            let (expression, expr_type) = self.coerce_storage_assignment(expression, target)?;
            let site = self.next_analog_site();
            let assignment = AnalyzedAssignment {
                occurrence_source: None,
                target: module.variables[var_index].name.clone(),
                var_index,
                index: None,
                expression,
                site,
                expression_guard: AnalogSiteGuard::None,
                expr_type,
                span: item.span,
                unfiltered_initial_step_guard: None,
            };
            self.record_region(AnalyzedRegion::Assignment(assignment.clone()));
            statements.push(AnalyzedStatement::Assignment(assignment));
        }
        Ok(())
    }
}
