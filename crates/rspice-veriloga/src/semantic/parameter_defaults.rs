//! Ordered parameter defaults and bounded expansion of readonly local dependencies.
use super::*;

pub(super) fn declaration_order(module: &Module) -> Vec<(bool, usize)> {
    let mut order: Vec<_> = (0..module.parameters.len())
        .map(|index| (false, index))
        .chain((0..module.localparams.len()).map(|index| (true, index)))
        .collect();
    // The parser uses offsets in one preprocessed source. Stable sorting also
    // preserves authored order within each list for synthesized equal spans.
    order.sort_by_key(|&(local, index)| {
        let declaration = if local {
            &module.localparams[index]
        } else {
            &module.parameters[index]
        };
        (declaration.span.source.raw(), declaration.span.start)
    });
    order
}

impl SemanticAnalyzer {
    /// A function parameter is a constant of its declaration scope. It has
    /// no model slot and cannot capture an actual argument or caller local.
    pub(super) fn bind_function_parameters(&mut self, function: &FunctionDef) -> CompileResult<()> {
        if function.localparams.is_empty() {
            return Ok(());
        }
        let mut constants = LocalDefaults::default();
        for parameter in &function.localparams {
            let fail = |detail: &str| {
                SemanticError::new(
                    SemanticErrorKind::InvalidExpression(format!(
                        "analog function '{}' parameter '{}' {detail}",
                        function.name, parameter.name
                    )),
                    parameter.span,
                )
            };
            if parameter.param_type == ParamType::String
                || !parameter.dimensions.is_empty()
                || parameter.packed_range.is_some()
                || parameter.range.is_some()
                || parameter.signedness.is_some()
            {
                return Err(fail("requires an unconstrained numeric scalar declaration").into());
            }
            let value = parameter
                .default
                .as_ref()
                .ok_or_else(|| fail("requires a default"))?;
            let mut invalid = false;
            flow_probes::visit_expression(value, &mut |expr| {
                let name = match expr {
                    Expression::Identifier(id) => &id.name,
                    Expression::ArrayAccess(access) => &access.array,
                    Expression::BranchAccess(_)
                    | Expression::AnalogOperator(_)
                    | Expression::NoiseSource(_) => {
                        invalid = true;
                        return;
                    }
                    _ => return,
                };
                if !constants.values.contains_key(name) && name != "inf" {
                    invalid |= self.substitution(name).is_some()
                        || function.localparams.iter().any(|p| p.name == *name)
                        || !self
                            .symbols
                            .lookup(name)
                            .is_some_and(|s| s.kind == SymbolKind::Parameter);
                }
            });
            if invalid {
                return Err(fail("must depend only on previously declared parameters").into());
            }
            // Use the same expansion budget as module localparams before
            // substituting any repeated references into the function frame.
            let value = constants.expand(value)?;
            let mut value =
                self.lower_expression_without_side_effects(&value, "analog function parameter")?;
            if parameter.type_is_explicit {
                let target = match parameter.param_type {
                    ParamType::Integer => ValueType::Integer,
                    ParamType::Real => ValueType::Real,
                    ParamType::String => unreachable!(),
                };
                value = self.coerce_substitution(value, target)?;
            }
            constants.insert(parameter.name.clone(), value);
        }
        let frame = self.subst_stack.last_mut().expect("function frame");
        frame.extend(
            constants
                .values
                .into_iter()
                .map(|(name, local)| (name, local.expression)),
        );
        Ok(())
    }

    /// The value of a parameter the function being lowered declares, when no
    /// variable of an inner block hides it. It reads only module parameters.
    pub(super) fn function_parameter_value(&self, name: &SmolStr) -> Option<&Expression> {
        let (function, start) = self.inline_stack.last()?;
        if !self
            .user_functions
            .get(function)?
            .localparams
            .iter()
            .any(|parameter| parameter.name == *name)
        {
            return None;
        }
        let mut frames = self.subst_stack[*start..].iter();
        let value = frames.next()?.get(name)?;
        (!frames.any(|frame| frame.contains_key(name))).then_some(value)
    }

    pub(super) fn check_function_parameter_write(
        &self,
        name: &SmolStr,
        span: Span,
    ) -> CompileResult<()> {
        if let Some((function, start)) = self.inline_stack.last()
            && self.user_functions[function]
                .localparams
                .iter()
                .any(|p| &p.name == name)
            && !self.subst_stack[*start + 1..]
                .iter()
                .any(|frame| frame.contains_key(name))
        {
            return Err(SemanticError::new(
                SemanticErrorKind::InvalidExpression(format!(
                    "analog function '{function}' parameter '{name}' is read-only"
                )),
                span,
            )
            .into());
        }
        Ok(())
    }

    pub(super) fn prepare_localparam_default(
        &mut self,
        localparam: &ParameterDecl,
        module: &Module,
    ) -> CompileResult<Option<Expression>> {
        debug_assert!(localparam.dimensions.is_empty());
        let closed = localparam
            .default
            .as_ref()
            .is_some_and(|value| self.parameter_operand_is_closed(value));
        let default = localparam
            .default
            .as_ref()
            .map(|expression| {
                if (localparam.packed_range.is_some() || localparam.signedness.is_some())
                    && matches!(expression, Expression::Digital(DigitalExpr::FourState(_)))
                {
                    Ok(expression.clone())
                } else {
                    self.normalize_scalar_parameter_default(localparam, expression, module)
                }
            })
            .transpose()?;
        if closed && let Some(value) = &default {
            self.exact_parameter_constants
                .retain_local_literal(localparam, value);
        } else {
            self.exact_parameter_constants
                .retain(localparam, default.as_ref());
        }
        if let Some(default) = &default {
            if let Some(value) = self
                .eval_const_value(default)
                .and_then(|value| Self::constant_for_declared_type(value, localparam.param_type))
            {
                self.param_consts.insert(localparam.name.clone(), value);
            }
            if let Some(value) = self
                .eval_const_invariant_value(default)
                .and_then(|value| Self::constant_for_declared_type(value, localparam.param_type))
            {
                self.invariant_consts.insert(localparam.name.clone(), value);
            }
        }
        self.define_symbol(Symbol {
            name: localparam.name.clone(),
            kind: SymbolKind::Parameter,
            value_type: match localparam.param_type {
                ParamType::Real => ValueType::Real,
                ParamType::Integer => ValueType::Integer,
                ParamType::String => ValueType::String,
            },
            span: localparam.span,
            attrs: Default::default(),
        })?;
        Ok(default)
    }
}

pub(super) const MAX_EXPANDED_DEFAULT_NODES: usize = 1_048_576;
const MAX_LOCAL_DEPENDENCY_DEPTH: usize = 128;

#[derive(Debug)]
struct LocalDefault {
    expression: Expression,
    nodes: usize,
    depth: usize,
}

/// Keep local expressions shared until a public default needs them. Analog
/// localparams continue to use their existing prologue variables.
#[derive(Debug, Default)]
pub(crate) struct LocalDefaults {
    values: HashMap<SmolStr, LocalDefault>,
    strings: HashSet<SmolStr>,
    pub(super) arrays: HashMap<SmolStr, std::sync::Arc<super::parameter_arrays::ArrayDefault>>,
}

impl LocalDefaults {
    fn measure(&self, expression: &Expression) -> (usize, usize) {
        let mut nodes = 0usize;
        let mut depth = 0;
        let mut external_names = HashSet::new();
        flow_probes::visit_expression(expression, &mut |value| {
            if is_parameter_query(value)
                && let Expression::SystemFunction(function) = value
            {
                external_names.extend(function.args.iter().map(|value| value as *const Expression));
            }
            // Match expansion: an external-name query does not read a same-
            // spelled local value (its lookup is also case-insensitive).
            if external_names.contains(&(value as *const Expression)) {
                nodes = nodes.saturating_add(1);
                return;
            }
            if let Expression::Identifier(identifier) = value
                && let Some(local) = self.values.get(&identifier.name)
            {
                nodes = nodes.saturating_add(local.nodes);
                depth = depth.max(local.depth.saturating_add(1));
            } else {
                nodes = nodes.saturating_add(1);
            }
        });
        (nodes, depth)
    }

    pub(super) fn insert_string(&mut self, name: SmolStr) {
        self.strings.insert(name);
    }

    pub(super) fn insert(&mut self, name: SmolStr, expression: Expression) {
        let (nodes, depth) = self.measure(&expression);
        self.values.insert(
            name,
            LocalDefault {
                expression,
                nodes,
                depth,
            },
        );
    }

    pub(super) fn expand_range(&self, range: &mut ParameterRange) -> CompileResult<()> {
        for bound in &mut range.bounds {
            bound.lower = bound
                .lower
                .as_ref()
                .map(|value| self.expand(value))
                .transpose()?;
            bound.upper = bound
                .upper
                .as_ref()
                .map(|value| self.expand(value))
                .transpose()?;
        }
        for value in &mut range.exclude {
            *value = self.expand(value)?;
        }
        Ok(())
    }

    pub(super) fn expand(&self, expression: &Expression) -> CompileResult<Expression> {
        if self.values.is_empty() && self.strings.is_empty() && self.arrays.is_empty() {
            return Ok(expression.clone());
        }
        let (nodes, depth) = self.measure(expression);
        if nodes > MAX_EXPANDED_DEFAULT_NODES || depth > MAX_LOCAL_DEPENDENCY_DEPTH {
            return Err(SemanticError::new(SemanticErrorKind::UnsupportedFeature(format!(
                "The localparam dependency expansion of this value needs {nodes} expression nodes \
                 over {depth} levels, more than the {MAX_EXPANDED_DEFAULT_NODES} nodes and \
                 {MAX_LOCAL_DEPENDENCY_DEPTH} levels RSpice expands; let fewer localparams read \
                 other localparams"
            )), expression.span()).into());
        }
        let mut expanded = expression.clone();
        let mut pending = vec![&mut expanded];
        while let Some(value) = pending.pop() {
            loop {
                let name = match &*value {
                    Expression::Identifier(identifier) => Some(&identifier.name),
                    Expression::ArrayAccess(access) => Some(&access.array),
                    Expression::Digital(expression) => expression.base_name(),
                    _ => None,
                };
                if let Some(name) = name
                    && self.strings.contains(name)
                {
                    return Err(SemanticError::new(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "A default cannot depend on the string localparam '{name}' yet; give \
                             the default a literal value."
                        )),
                        value.span(),
                    )
                    .into());
                }
                let Expression::Identifier(identifier) = value else {
                    break;
                };
                let Some(local) = self.values.get(&identifier.name) else {
                    break;
                };
                *value = local.expression.clone();
            }
            if !is_parameter_query(value) {
                flow_probes::for_child_mut(value, &mut |child| pending.push(child));
            }
        }
        self.expand_array_reads(&mut expanded)?;
        Ok(expanded)
    }
}

pub(super) fn is_parameter_query(expression: &Expression) -> bool {
    matches!(expression, Expression::SystemFunction(function)
        if function.name.eq_ignore_ascii_case("$param_given")
            || function.name.eq_ignore_ascii_case("param_given"))
}
