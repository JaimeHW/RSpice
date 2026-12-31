//! Parameter provenance across flattened analog instance scopes.
use super::*;
use crate::ast::{DigitalExpr, GenerateConstruct};
use crate::semantic::parameter_given;

/// The child supplies the assignment type. Operands, functions and aliases
/// belong to its parent. Share that scope across siblings and leave every
/// numeric parameter symbolic, even when its current default is known.
pub(super) fn override_context(
    source: &Module,
    parent: &AnalyzedModule,
) -> Option<Box<SemanticAnalyzer>> {
    if !source.instances.iter().any(|i| !i.parameters.is_empty()) {
        return None;
    }
    let mut context = Box::new(SemanticAnalyzer::new());
    context.bind_declaration_scope(source);
    context.symbols = parent.symbol_table.clone();
    for (decl, param) in source.parameters.iter().zip(&parent.parameters) {
        context
            .exact_parameter_constants
            .retain(decl, param.default_expr.as_ref());
    }
    Some(context)
}

impl SemanticAnalyzer {
    pub(super) fn typed_override(
        &mut self,
        parent: &Module,
        target: &crate::ast::ParameterDecl,
        value_type: ValueType,
        expression: Expression,
    ) -> CompileResult<Expression> {
        let mut assignment = target.clone();
        assignment.default = Some(expression);
        let value = self.normalize_scalar_parameter_default(
            &assignment,
            assignment.default.as_ref().unwrap(),
            parent,
        )?;
        self.scalar_parameter_expression(value, value_type)
    }
}

pub(super) type SpecializationKey = (SmolStr, Vec<(usize, String)>);

pub(super) struct SpecializedModule {
    pub source: Module,
    pub analyzed: AnalyzedModule,
}

/// Reanalyze only subtrees that need final values for typing or structure.
/// Trees without elaboration-bound inputs keep their existing symbolic path.
pub(super) fn specialization_modules(
    sources: &HashMap<SmolStr, &Module>,
    analyzed: &AnalyzedFile,
) -> HashSet<SmolStr> {
    let mut parents: HashMap<SmolStr, Vec<SmolStr>> = HashMap::new();
    let mut pending = Vec::new();
    for source in sources.values() {
        if analyzed.modules.get(&source.name).is_some_and(|module| {
            module.parameters.iter().any(|parameter| {
                parameter.elaboration_value.is_some()
                    || parameter.elaboration_given.is_some()
                    || !parameter.dimensions.is_empty()
            })
        }) || source.generate_template.is_some()
            || source
                .parameters
                .iter()
                .chain(&source.localparams)
                .any(|parameter| {
                    // A string value reaches its reads only by specialization.
                    !parameter.type_is_explicit
                        || parameter.param_type == crate::ast::ParamType::String
                })
        {
            pending.push(source.name.clone());
        }
        for instance in &source.instances {
            parents
                .entry(instance.module.clone())
                .or_default()
                .push(source.name.clone());
        }
    }
    let mut result = HashSet::new();
    while let Some(name) = pending.pop() {
        if result.insert(name.clone())
            && let Some(ancestors) = parents.get(&name)
        {
            pending.extend(ancestors.iter().cloned());
        }
    }
    result
}

/// The specialization a root compiles as: its given parameters, closed.
pub(super) fn root_specialization_key(source: &Module) -> CompileResult<SpecializationKey> {
    let overrides = source
        .parameters
        .iter()
        .enumerate()
        .filter(|(_, parameter)| parameter.is_given)
        .filter_map(|(index, parameter)| parameter.default.as_ref().map(|value| (index, value)))
        .map(|(index, value)| {
            crate::semantic::instance_parameters::override_identity(value)
                .map(|identity| (index, identity))
                .map_err(internal_error)
        })
        .collect::<CompileResult<Vec<_>>>()?;
    Ok((source.name.clone(), overrides))
}

impl HierarchyElaborator<'_> {
    /// Close an instance's overrides in its parent and return the
    /// specialization they select, with the key that identifies it.
    ///
    /// A module outside [`specialization_modules`] keeps its symbolic path and
    /// the key of its name alone. Nothing below such a module is conditional,
    /// so if it repeats on one ancestor path the hierarchy cannot terminate,
    /// whatever its overrides are.
    pub(super) fn specialize_parameters(
        &mut self,
        instance: &crate::ast::ModuleInstance,
        source: &Module,
        child: &AnalyzedModule,
        parent: &Module,
        overrides: &HashMap<usize, Expression>,
        path: &str,
    ) -> CompileResult<(SpecializationKey, Option<std::sync::Arc<SpecializedModule>>)> {
        if instance.type_arguments.is_empty()
            && (overrides.is_empty() || !self.specialization_modules.contains(&source.name))
        {
            crate::semantic::packages::type_parameters::require_actuals(instance, source)?;
            return Ok(((source.name.clone(), Vec::new()), None));
        }
        let constants = crate::semantic::instance_parameters::constants(parent);
        let mut indices: Vec<_> = overrides.keys().copied().collect();
        indices.sort_unstable();
        let mut values = Vec::new();
        let mut key = Vec::new();
        let mut types = crate::semantic::packages::type_parameters::close(
            instance,
            Some(parent),
            &constants,
            source,
            &mut key,
        )?;
        let typed = crate::semantic::packages::type_parameters::pattern_target(
            source,
            &mut types,
            overrides.values(),
        )?;
        for index in indices {
            let declaration = &source.parameters[index];
            let expression = &overrides[&index];
            let value = crate::semantic::instance_parameters::close_instance_override(
                typed.as_ref().unwrap_or(source),
                index,
                &values,
                expression.clone(),
                &constants,
                parent.time_scale,
            )
            .map_err(|message| {
                crate::semantic::instance_parameters::override_operand_error(expression, parent)
                    .unwrap_or_else(|| {
                        semantic_error(
                            SemanticErrorKind::UnsupportedFeature(format!(
                                "parameter '{}' of instance '{path}': {message}",
                                declaration.name
                            )),
                            expression.span(),
                        )
                    })
            })?;
            let identity = super::super::instance_parameters::override_identity(&value)
                .map_err(internal_error)?;
            key.push((index, identity));
            values.push((index, value));
        }
        let key = (source.name.clone(), key);
        if let Some(specialized) = self.specializations.get(&key) {
            return Ok((key, Some(specialized.clone())));
        }
        let mut source = match typed {
            Some(typed) => typed,
            None => crate::semantic::packages::type_parameters::instantiate(source, types)?,
        };
        for (index, value) in values {
            source.parameters[index].default = Some(value);
            source.parameters[index].is_given = true;
        }
        crate::semantic::packages::type_parameters::expand(&mut source)?;
        let mut analyzer = self.analyzed.reanalysis();
        analyzer.disciplines = self.analyzed.disciplines.clone();
        analyzer.implicit_discrete_ports =
            crate::semantic::interconnect::implicitly_discrete_ports_of(
                &self.analyzed.source,
                &source,
                &self.analyzed.disciplines,
            );
        analyzer.current_default_transition = child.default_transition;
        let mut analyzed = analyzer.analyze_module(&source, child.default_transition)?;
        analyzed.default_discipline = child.default_discipline.clone();
        let specialized = std::sync::Arc::new(SpecializedModule { source, analyzed });
        self.specializations
            .insert(key.clone(), specialized.clone());
        Ok((key, Some(specialized)))
    }
}

#[derive(Default)]
pub(super) struct ParameterHierarchy {
    root_name: Option<SmolStr>,
    source_names: HashMap<SmolStr, SmolStr>,
    foreign_roots: HashSet<SmolStr>,
    foreign_given_roots: HashSet<SmolStr>,
    edges: HashMap<SmolStr, HashSet<SmolStr>>,
    values: HashMap<SmolStr, f64>,
    roots: HashSet<SmolStr>,
    given_edges: HashMap<SmolStr, HashSet<SmolStr>>,
    given_roots: HashSet<SmolStr>,
}

pub(super) fn is_packed(parameter: &AnalyzedParameter) -> bool {
    matches!(
        parameter.default_expr,
        Some(Expression::Digital(DigitalExpr::FourState(_)))
    )
}

impl ParameterHierarchy {
    pub(super) fn register(
        &mut self,
        source: &Module,
        analyzed: &AnalyzedModule,
        scope: &ScopeMap,
        parent: Option<(&Module, &ScopeMap, &HashMap<usize, Expression>)>,
    ) -> CompileResult<()> {
        if scope.instance_path.is_none() {
            self.root_name = Some(source.name.clone());
        }
        let root = self
            .root_name
            .as_deref()
            .expect("root registered before its children");
        let path = scope.instance_path.as_deref().map(|path| {
            path.strip_prefix(root)
                .and_then(|suffix| suffix.strip_prefix('.'))
                .expect("occurrence belongs to the selected root")
        });
        let qualify = |name: &SmolStr| -> SmolStr {
            path.map_or_else(|| name.clone(), |path| format!("{path}.{name}").into())
        };
        for (name, target) in &scope.parameters {
            let source_name = qualify(name);
            if let Some(previous) = self
                .source_names
                .insert(source_name.clone(), target.clone())
                && previous != *target
            {
                return Err(semantic_error(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "Parameter '{source_name}' names more than one parameter in the hierarchy; \
                         name it by its full path."
                    )),
                    source.span,
                ));
            }
        }
        let order = crate::semantic::parameter_defaults::declaration_order(source);
        let declarations: Vec<_> = order
            .iter()
            .map(|&(local, index)| {
                if local {
                    &source.localparams[index]
                } else {
                    &source.parameters[index]
                }
            })
            .collect();
        let assignments = crate::canonical_ir::digital_lower::parameter_assignments(
            &declarations,
            &parameter_given::GivenParameters::new(source),
            &crate::semantic::DigitalConstants::functions_of(source),
            crate::semantic::bits::ObjectTypes::of(source),
            source.parameter_array_types.clone(),
            source.time_scale,
            source.icarus_parameter_widths,
        )
        .map_err(|errors| {
            semantic_error(
                SemanticErrorKind::UnsupportedFeature(errors[0].diagnostic.message.clone()),
                source.span,
            )
        })?;
        for (declaration, assignment) in declarations.iter().zip(assignments) {
            let Some(name) = scope.parameters.get(&declaration.name) else {
                continue;
            };
            let value = assignment
                .value
                .as_ref()
                .and_then(|expression| match expression {
                    Expression::Number(number) => Some(number.value),
                    Expression::Digital(DigitalExpr::FourState(literal)) => {
                        crate::numeric_literal::parse_numeric_literal(&literal.value.raw)
                            .ok()
                            .and_then(|value| {
                                value.as_exact_f64("hierarchy elaboration dependency").ok()
                            })
                    }
                    _ => None,
                });
            if let Some(value) = value.filter(|value| value.is_finite()) {
                self.values.insert(name.clone(), value);
            }
        }
        let local_dependencies = SourceParameters::new(source);
        let parent_dependencies = parent.map(|(source, _, _)| SourceParameters::new(source));
        for (index, parameter) in analyzed.parameters.iter().enumerate() {
            // The private parameters after the declared ones, an instance
            // binding or an array element's range check, have no source
            // declaration and never participate in specialization.
            let Some(declaration) = source.parameters.get(index) else {
                continue;
            };
            let name = &scope.parameters[&parameter.name];
            let (dependencies, dependency_scope) = if let Some((_, parent_scope, overrides)) =
                parent
                && let Some(expression) = overrides.get(&index)
            {
                (
                    parent_dependencies
                        .as_ref()
                        .expect("parent scope")
                        .dependencies([expression])?,
                    parent_scope,
                )
            } else {
                let mut expressions: Vec<_> = declaration.default.iter().collect();
                if let Some(range) = &declaration.packed_range {
                    expressions.extend([&range.msb, &range.lsb]);
                }
                (local_dependencies.dependencies(expressions)?, scope)
            };
            self.edges.insert(
                name.clone(),
                dependencies
                    .values
                    .into_iter()
                    .filter_map(|name| dependency_scope.parameters.get(&name).cloned())
                    .collect(),
            );
            self.given_edges.insert(
                name.clone(),
                dependencies
                    .given
                    .into_iter()
                    .filter_map(|name| dependency_scope.parameters.get(&name).cloned())
                    .collect(),
            );
            if is_packed(parameter)
                || parameter.elaboration_value.is_some()
                || (!parameter.dimensions.is_empty()
                    && parent.is_some_and(|(_, _, overrides)| overrides.contains_key(&index)))
            {
                self.roots.insert(name.clone());
            }
        }
        // Exact locals have no numeric slot, but their public dependencies do.
        for local in &analyzed.digital.elaboration_parameters {
            let expression = Expression::Identifier(Identifier {
                name: local.name.clone(),
                span: source.span,
            });
            let dependencies = local_dependencies.dependencies([&expression])?;
            self.roots.extend(
                dependencies
                    .values
                    .into_iter()
                    .filter_map(|name| scope.parameters.get(&name).cloned()),
            );
            self.given_roots.extend(
                dependencies
                    .given
                    .into_iter()
                    .filter_map(|name| scope.parameters.get(&name).cloned()),
            );
        }
        // Foreign constant reads are immutable in this occurrence's body. Their
        // dependencies must propagate through the target's override edges too.
        self.foreign_roots
            .extend(source.hierarchical_parameter_values.iter().map(|name| {
                if source.reference_context.is_some() {
                    name.clone()
                } else {
                    qualify(name)
                }
            }));
        self.foreign_given_roots
            .extend(source.hierarchical_parameter_given.iter().map(|name| {
                if source.reference_context.is_some() {
                    name.clone()
                } else {
                    qualify(name)
                }
            }));
        // Re-expanded generate structure is also immutable in a compiled device.
        if let Some(template) = &source.generate_template {
            let dependencies =
                local_dependencies.dependencies(generate_controls(&template.module.generates))?;
            self.roots.extend(
                dependencies
                    .values
                    .into_iter()
                    .filter_map(|name| scope.parameters.get(&name).cloned()),
            );
            self.given_roots.extend(
                dependencies
                    .given
                    .into_iter()
                    .filter_map(|name| scope.parameters.get(&name).cloned()),
            );
        }
        Ok(())
    }

    pub(super) fn protect(&self, module: &mut AnalyzedModule, span: Span) -> CompileResult<()> {
        let mut pending: Vec<_> = self.roots.iter().cloned().collect();
        let mut required = HashSet::new();
        let mut given_required = self.given_roots.clone();
        let resolve = |name: &SmolStr| {
            self.source_names.get(name).cloned().ok_or_else(|| {
                semantic_error(
                    SemanticErrorKind::UnsupportedFeature(format!(
                        "The hierarchical parameter '{name}' that this value reads has no \
                         declaration; check its path."
                    )),
                    span,
                )
            })
        };
        for name in &self.foreign_roots {
            pending.push(resolve(name)?);
        }
        for name in &self.foreign_given_roots {
            given_required.insert(resolve(name)?);
        }
        while let Some(name) = pending.pop() {
            if !required.insert(name.clone()) {
                continue;
            }
            if let Some(reads) = self.edges.get(&name) {
                pending.extend(reads.iter().cloned());
            }
            if let Some(reads) = self.given_edges.get(&name) {
                given_required.extend(reads.iter().cloned());
            }
        }
        for parameter in &mut module.parameters {
            if parameter.is_public && given_required.contains(&parameter.name) {
                parameter.elaboration_given = Some(parameter.is_given);
            }
            if !required.contains(&parameter.name)
                || is_packed(parameter)
                || !parameter.dimensions.is_empty()
            {
                continue;
            }
            let value = self
                .values
                .get(&parameter.name)
                .copied()
                .or(parameter.elaboration_value)
                .ok_or_else(|| {
                    semantic_error(
                        SemanticErrorKind::UnsupportedFeature(format!(
                            "The hierarchical value '{}' must be a number fixed when the design is \
                     elaborated.",
                            parameter.name
                        )),
                        span,
                    )
                })?;
            parameter.elaboration_value = Some(value);
        }
        Ok(())
    }
}

/// Public inputs read by an expression, expanding local dependencies only.
/// Public-to-public edges remain separate so instance overrides replace them.
#[derive(Default)]
pub(crate) struct ParameterDependencies {
    pub(crate) values: HashSet<SmolStr>,
    pub(crate) given: HashSet<SmolStr>,
}

pub(crate) struct SourceParameters<'a> {
    given: parameter_given::GivenParameters,
    public: HashSet<&'a SmolStr>,
    locals: HashMap<&'a SmolStr, &'a crate::ast::ParameterDecl>,
}

impl<'a> SourceParameters<'a> {
    pub(crate) fn new(source: &'a Module) -> Self {
        Self {
            given: parameter_given::GivenParameters::new(source),
            public: source.parameters.iter().map(|value| &value.name).collect(),
            locals: source
                .localparams
                .iter()
                .map(|value| (&value.name, value))
                .collect(),
        }
    }

    pub(crate) fn dependencies<'b>(
        &'b self,
        expressions: impl IntoIterator<Item = &'b Expression>,
    ) -> CompileResult<ParameterDependencies> {
        let mut pending: Vec<_> = expressions.into_iter().collect();
        let mut visited = HashSet::new();
        let mut result = ParameterDependencies::default();
        while let Some(expression) = pending.pop() {
            let (folded, given) = self.given.fold(expression).map_err(|message| {
                SemanticError::new(
                    SemanticErrorKind::InvalidExpression(message),
                    expression.span(),
                )
            })?;
            result.given.extend(given);
            crate::semantic::flow_probes::visit_expression(&folded, &mut |expression| {
                let name = match expression {
                    Expression::Identifier(value) => Some(&value.name),
                    Expression::ArrayAccess(value) => Some(&value.array),
                    Expression::Digital(value) => value.base_name(),
                    _ => None,
                };
                let Some(name) = name else { return };
                if self.public.contains(name) {
                    result.values.insert(name.clone());
                } else if visited.insert(name.clone())
                    && let Some(local) = self.locals.get(name)
                {
                    pending.extend(local.default.iter());
                    if let Some(range) = &local.packed_range {
                        pending.extend([&range.msb, &range.lsb]);
                    }
                    for dimension in &local.dimensions {
                        pending.extend([&dimension.start, &dimension.end]);
                    }
                }
            });
        }
        Ok(result)
    }
}

fn generate_controls(constructs: &[GenerateConstruct]) -> Vec<&Expression> {
    let mut pending: Vec<_> = constructs.iter().collect();
    let mut result = Vec::new();
    while let Some(construct) = pending.pop() {
        let mut blocks = Vec::new();
        match construct {
            GenerateConstruct::Loop(value) => {
                result.extend([&value.init, &value.condition, &value.update]);
                blocks.push(&value.body);
            }
            GenerateConstruct::Conditional(value) => {
                result.push(&value.condition);
                blocks.push(&value.then_block);
                blocks.extend(value.else_block.iter());
            }
            GenerateConstruct::Case(value) => {
                result.push(&value.selector);
                for item in &value.items {
                    result.extend(&item.labels);
                    blocks.push(&item.block);
                }
                blocks.extend(value.default.iter());
            }
            GenerateConstruct::Block(value) => blocks.push(value),
        }
        for block in blocks {
            pending.extend(&block.nested);
            pending.extend(&block.items.generates);
        }
    }
    result
}
