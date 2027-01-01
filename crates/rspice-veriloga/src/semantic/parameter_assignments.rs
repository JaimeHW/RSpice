//! Effective packed assignments and the numeric inputs fixed by elaboration.
use super::*;
use crate::canonical_ir::digital_lower::ParameterAssignment;

fn needs_digital_value(expr: &Expression, module: &Module, scalar: bool) -> bool {
    if scalar && module.numeric_storage_is_digital() {
        // Resolve the operation before scalar parameter slots can discard
        // its packed width, signedness or comparisons against X and Z.
        match expr {
            Expression::Digital(
                DigitalExpr::CaseEquality(_)
                | DigitalExpr::WildcardEquality(_)
                | DigitalExpr::Inside(_)
                | DigitalExpr::IntegralCast(_),
            ) => return true,
            // $clog2 reads its self-determined operand as unsigned. An
            // inferred wide integer can occupy a real-valued numeric slot,
            // so fold the call before that storage conversion.
            Expression::SystemFunction(call)
                if matches!(call.name.as_str(), "$signed" | "$unsigned" | "$clog2") =>
            {
                return true;
            }
            Expression::Binary(binary)
                if matches!(
                    binary.op,
                    BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge
                ) && [&*binary.left, &*binary.right]
                    .iter()
                    .any(|arg| matches!(arg, Expression::Digital(DigitalExpr::FourState(_)))) =>
            {
                return true;
            }
            _ => {}
        }
    }
    // Unsized local parameters such as {1'b1,{N-1{1'b0}}} still have
    // a packed width. Preserve the elaboration dependencies and fold the
    // concatenation before a scalar analog slot can discard that width.
    matches!(expr, Expression::ArrayLiteral(literal)
        if scalar && module.language == SourceLanguage::SystemVerilog && !literal.assignment_pattern)
        || matches!(expr, Expression::SystemFunction(call) if call.is_object_query())
        || matches!(expr, Expression::Digital(DigitalExpr::IntegralCast(c)) if c.type_name(module.sv_types.as_deref()).is_some())
}

pub(super) struct ParameterAssignments {
    values: HashMap<SmolStr, ParameterAssignment>,
    fixed_inputs: HashSet<SmolStr>,
    /// Defaults selecting bits of a parameter need the packed elaboration
    /// value. An analog scalar slot has neither a packed range nor X/Z bits.
    selected_defaults: HashMap<SmolStr, Expression>,
    fixed_given: HashSet<SmolStr>,
}

impl ParameterAssignments {
    pub(super) fn analyze(
        module: &Module,
        source: &DigitalConstants,
        function_names: &HashSet<SmolStr>,
    ) -> CompileResult<Self> {
        // A digital call accepts four-state arguments before the result is
        // converted to the parameter's type. Keep those arguments out of
        // the analog scalar normalizer, including in a nested expression.
        let digital_call = |expr: &Expression| {
            matches!(expr, Expression::Call(call)
            if module.numeric_storage_is_digital() && !call.resolved_builtin && function_names.contains(&call.name))
        };
        let order = parameter_defaults::declaration_order(module);
        let declarations: Vec<_> = order
            .iter()
            .map(|&(local, index)| {
                if local {
                    &module.localparams[index]
                } else {
                    &module.parameters[index]
                }
            })
            .collect();
        // Reuse the dependency index for selected defaults, building it
        // lazily to keep ordinary, explicitly typed models allocation-free.
        let build_index = || {
            declarations
                .iter()
                .map(|p| (p.name.clone(), *p))
                .collect::<HashMap<_, _>>()
        };
        let mut by_name = None;
        let mut selected_defaults = HashMap::new();
        for parameter in &declarations {
            if let Some(default) = &parameter.default {
                visit_expression(default, &mut |expr| {
                    if needs_digital_value(expr, module, parameter.dimensions.is_empty())
                        || (parameter.dimensions.is_empty() && digital_call(expr))
                        || Self::selected_parameter(expr).is_some_and(|name| {
                            by_name
                                .get_or_insert_with(build_index)
                                .get(name)
                                .is_some_and(|p| p.dimensions.is_empty())
                        })
                    {
                        selected_defaults
                            .entry(parameter.name.clone())
                            .or_insert_with(|| default.clone());
                    }
                });
            }
        }
        // Ordinary explicitly typed models need no inference or packed closure.
        if selected_defaults.is_empty()
            && declarations
                .iter()
                .all(|parameter| parameter.type_is_explicit)
        {
            return Ok(Self {
                values: HashMap::new(),
                selected_defaults,
                fixed_inputs: HashSet::new(),
                fixed_given: HashSet::new(),
            });
        }
        let given = &source.given;
        let assignments = crate::canonical_ir::digital_lower::parameter_assignments(
            &declarations,
            given,
            &source.functions,
            source.objects.clone(),
            source.parameter_array_types.clone(),
            module.time_scale,
            module.icarus_parameter_widths,
        )
        .map_err(|errors| {
            let diagnostic = &errors[0].diagnostic;
            let span = diagnostic.span.map_or(module.span, |span| Span {
                source: crate::source::SourceId::new(span.source_file_id),
                start: span.start,
                end: span.end,
            });
            SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(diagnostic.message.clone()),
                span,
            )
        })?;
        let values: HashMap<_, _> = declarations
            .iter()
            .zip(assignments)
            .map(|(declaration, value)| (declaration.name.clone(), value))
            .collect();
        let by_name = by_name.unwrap_or_else(build_index);
        let mut pending: Vec<_> = declarations
            .iter()
            .filter(|parameter| {
                (parameter.packed_range.is_some() || parameter.signedness.is_some())
                    && values.get(&parameter.name).is_some_and(|value| {
                        matches!(
                            value.value,
                            Some(Expression::Digital(DigitalExpr::FourState(_)))
                        )
                    })
            })
            .map(|value| value.name.clone())
            .collect();
        let mut fixed_inputs = HashSet::new();
        let mut fixed_given = HashSet::new();
        let mut read = |expression: &Expression, pending: &mut Vec<SmolStr>| -> CompileResult<()> {
            let (folded, dependencies) = given.fold(expression).map_err(|message| {
                SemanticError::new(
                    SemanticErrorKind::InvalidExpression(message),
                    expression.span(),
                )
            })?;
            fixed_given.extend(dependencies);
            let mut calls = false;
            flow_probes::visit_expression(&folded, &mut |expression| {
                calls |= digital_call(expression);
                let name = match expression {
                    Expression::Identifier(value) => Some(&value.name),
                    Expression::ArrayAccess(value) => Some(&value.array),
                    Expression::Digital(value) => value.base_name(),
                    _ => None,
                };
                if let Some(name) = name.filter(|name| by_name.contains_key(*name)) {
                    pending.push(name.clone());
                }
            });
            if calls {
                let mut names = std::collections::BTreeSet::new();
                crate::canonical_ir::digital_lower::constant_function_reads(
                    &folded,
                    &source.functions,
                    &mut names,
                );
                pending.extend(
                    names
                        .into_iter()
                        .filter_map(|name| by_name.get(name.as_str()).map(|p| p.name.clone())),
                );
            }
            Ok(())
        };
        // Only the selected operand and its indices require elaboration.
        // Keep the enclosing expression symbolic, including its assignment
        // boundary, so independent numeric inputs and the result stay mutable.
        if !selected_defaults.is_empty() {
            let scalar_select = |value: &Expression| {
                needs_digital_value(value, module, true)
                    || digital_call(value)
                    || Self::selected_parameter(value)
                        .and_then(|name| by_name.get(name))
                        .is_some_and(|p| p.dimensions.is_empty())
            };
            for parameter in declarations {
                let Some(default) = selected_defaults.get_mut(&parameter.name) else {
                    continue;
                };
                // A bare select was already evaluated at the correct width.
                if scalar_select(default)
                    && let Some(literal) =
                        values.get(&parameter.name).and_then(|v| v.value.as_ref())
                {
                    read(default, &mut pending)?;
                    *default = literal.clone();
                    continue;
                }
                let mut operand = parameter.clone();
                operand.param_type = ParamType::Real;
                operand.type_is_explicit = false;
                operand.sv_integral = None;
                operand.signedness = None;
                operand.packed_range = None;
                operand.dimensions.clear();
                let mut exact = false;
                let mut stack = vec![&mut *default];
                while let Some(value) = stack.pop() {
                    if scalar_select(value) {
                        read(value, &mut pending)?;
                        operand.span = value.span();
                        operand.default = Some(value.clone());
                        let literal =
                            match crate::canonical_ir::digital_lower::parameter_override_literal(
                                &operand,
                                source,
                                module.time_scale,
                            ) {
                                Ok(literal) => literal,
                                // A short-circuited call can be illegal on its own
                                // even though the whole assignment is constant.
                                // Preserve all dependencies when reusing that result.
                                Err(_)
                                    if digital_call(value)
                                        && values
                                            .get(&parameter.name)
                                            .is_some_and(|v| v.value.is_some()) =>
                                {
                                    exact = true;
                                    break;
                                }
                                Err(message) => {
                                    return Err(SemanticError::new(
                                        SemanticErrorKind::InvalidExpression(message),
                                        operand.span,
                                    )
                                    .into());
                                }
                            };
                        *value = if module.numeric_storage_is_digital() {
                            SemanticAnalyzer::numeric_parameter_literal(literal, operand.span)
                        } else {
                            literal
                        };
                        if module.numeric_storage_is_digital()
                            && (matches!(value, Expression::Digital(DigitalExpr::FourState(_)))
                                || wide_integer_value(value))
                        {
                            exact = true;
                            break;
                        }
                    } else {
                        flow_probes::for_child_mut(value, &mut |child| stack.push(child));
                    }
                }
                // Retain the full assignment and its remaining dependencies
                // for X/Z, wide integers and calls skipped by constant folding.
                if exact
                    && let Some(literal) =
                        values.get(&parameter.name).and_then(|v| v.value.as_ref())
                {
                    read(default, &mut pending)?;
                    *default = literal.clone();
                }
            }
        }
        while let Some(name) = pending.pop() {
            if !fixed_inputs.insert(name.clone()) {
                continue;
            }
            let Some(parameter) = by_name.get(&name) else {
                continue;
            };
            if let Some(default) = &parameter.default {
                read(default, &mut pending)?;
            }
            if let Some(range) = &parameter.packed_range {
                read(&range.msb, &mut pending)?;
                read(&range.lsb, &mut pending)?;
            }
        }
        Ok(Self {
            values,
            selected_defaults,
            fixed_inputs,
            fixed_given,
        })
    }

    pub(super) fn fixed_given(&self, parameter: &ParameterDecl) -> Option<bool> {
        self.fixed_given
            .contains(&parameter.name)
            .then_some(parameter.is_given)
    }

    pub(super) fn prepare(&self, parameter: &mut ParameterDecl) {
        let Some(value) = self.values.get(&parameter.name) else {
            return;
        };
        parameter.param_type = value.numeric_type;
        // Keep the resolved packed spelling through the ordinary parameter
        // normalizer. It admits exact values to the analog numeric ABI and
        // retains X/Z or unrepresentable values for digital consumers only.
        if let Some(default) = self.selected_defaults.get(&parameter.name) {
            parameter.default = Some(default.clone());
        }
        if let Some(bounds) = value.bounds {
            let span = parameter
                .packed_range
                .as_ref()
                .map_or(parameter.span, |range| range.span);
            parameter.packed_range = Some(VectorRange {
                msb: exact_integer_expression(bounds.msb, span),
                lsb: exact_integer_expression(bounds.lsb, span),
                span,
            });
        }
    }

    fn selected_parameter(expression: &Expression) -> Option<&SmolStr> {
        match expression {
            Expression::ArrayAccess(access) => Some(&access.array),
            Expression::Digital(DigitalExpr::PartSelect(select)) => Some(&select.name),
            Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => Some(&select.name),
            _ => None,
        }
    }

    pub(super) fn packed_default(&self, parameter: &ParameterDecl) -> Option<Expression> {
        if parameter.packed_range.is_none() && parameter.signedness.is_none() {
            return None;
        }
        self.packed_literal(parameter)
    }

    /// Exact packed assignment, including inferred-width local parameters.
    pub(super) fn packed_literal(&self, parameter: &ParameterDecl) -> Option<Expression> {
        self.values
            .get(&parameter.name)
            .and_then(|value| value.value.as_ref())
            .filter(|value| matches!(value, Expression::Digital(DigitalExpr::FourState(_))))
            .cloned()
    }

    pub(super) fn fixed_value(&self, parameter: &ParameterDecl) -> CompileResult<Option<f64>> {
        if !self.fixed_inputs.contains(&parameter.name) || self.packed_default(parameter).is_some()
        {
            return Ok(None);
        }
        let value = self
            .values
            .get(&parameter.name)
            .and_then(|value| value.value.as_ref())
            .and_then(|expression| match expression {
                Expression::Number(value) => Some(value.value),
                Expression::Digital(DigitalExpr::FourState(value)) => {
                    crate::numeric_literal::parse_numeric_literal(&value.value.raw)
                        .ok()
                        .and_then(|value| value.as_exact_f64("elaboration dependency").ok())
                }
                _ => None,
            });
        value.map(Some).ok_or_else(|| {
            SemanticError::new(
                SemanticErrorKind::UnsupportedFeature(format!(
                    "Parameter '{}' must be a number fixed when the design is elaborated.",
                    parameter.name
                )),
                parameter.span,
            )
            .into()
        })
    }

    pub(super) fn bounds(&self, name: &str) -> Option<VectorBounds> {
        self.values.get(name).and_then(|value| value.bounds)
    }
}
