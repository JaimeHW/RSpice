//! Source-level occurrence discovery for foreign declarations. Both domains
//! analyze the same target context; physical aliases are linked before HIR.
use super::elaboration::parameters::{ParameterDependencies, SourceParameters};

pub(super) mod context;
mod digital;
mod functions;
mod interfaces;
mod local;
mod physical;
mod top_level;
mod unnamed;
use super::*;
use std::borrow::Cow;
use std::sync::Arc;

type Sources = Arc<ReferenceSourceCatalog>;

fn error(message: impl Into<String>, span: Span) -> CompileError {
    SemanticError::new(SemanticErrorKind::UnsupportedFeature(message.into()), span).into()
}

/// A hierarchical reference the language itself rules out: a source error,
/// not a refusal.
fn invalid(message: impl Into<String>, span: Span) -> CompileError {
    SemanticError::new(SemanticErrorKind::InvalidExpression(message.into()), span).into()
}

fn has_references(module: &Module) -> bool {
    !module.hierarchical_names.is_empty()
        || !module.pending_hierarchical_references.is_empty()
        || !module.interface_ports.is_empty()
}

fn validate_parameter_references(source: &Module) -> CompileResult<()> {
    if source.pending_hierarchical_references.is_empty() {
        return Ok(());
    }
    let names = |expression: &Expression, symbol: &SmolStr| {
        let mut named = false;
        crate::ast::visit_expression(expression, &mut |value| {
            named |= matches!(value, Expression::Identifier(id) if id.name == *symbol)
                || matches!(value, Expression::ArrayAccess(access) if access.array == *symbol)
                || matches!(value, Expression::Digital(expr) if expr.base_name() == Some(symbol))
                || matches!(value, Expression::Call(call) if call.name == *symbol);
        });
        named
    };
    let mut constant_roots = Vec::new();
    for (symbol, reference) in &source.pending_hierarchical_references {
        let declarations = source.parameters.iter().chain(&source.localparams);
        for declaration in declarations {
            let mut forbidden = false;
            let mut expressions: Vec<_> = declaration.default.iter().collect();
            if let Some(range) = &declaration.packed_range {
                expressions.extend([&range.msb, &range.lsb]);
            }
            for dimension in &declaration.dimensions {
                expressions.extend([&dimension.start, &dimension.end]);
            }
            if let Some(range) = &declaration.range {
                for bound in &range.bounds {
                    expressions.extend(bound.lower.iter().chain(&bound.upper));
                }
                expressions.extend(&range.exclude);
            }
            expressions.extend(
                declaration
                    .attributes
                    .iter()
                    .filter_map(|attribute| attribute.value.as_ref()),
            );
            for expression in expressions {
                forbidden |= names(expression, symbol);
                constant_roots.push(expression);
            }
            if forbidden {
                // A parameter's value is a constant expression, which names
                // no hierarchical reference (IEEE 1364-2005 section 5.2).
                return Err(invalid(
                    "a parameter declaration cannot reference outside its module (IEEE \
                     1364-2005 section 5.2, VAMS-2023 6.7.1)",
                    reference.source.span,
                ));
            }
        }
    }
    // A function a parameter calls is a constant function, which names
    // nothing outside itself (IEEE 1364-2005 section 10.4.5).
    let functions = crate::canonical_ir::digital_lower::constant_function_expressions(
        &source.digital_routines,
        &constant_roots,
    );
    for (function, expressions) in functions {
        for (symbol, reference) in &source.pending_hierarchical_references {
            if expressions
                .iter()
                .any(|expression| names(expression, symbol))
            {
                return Err(invalid(
                    format!(
                        "constant function `{}` contains a hierarchical reference (IEEE \
                         1364-2005 section 10.4.5)",
                        function.name
                    ),
                    reference.source.span,
                ));
            }
        }
    }
    Ok(())
}

/// Refresh the source closure before body checks, including configuration replay.
/// Catalog templates have no back-reference, so sharing cannot form an Arc cycle.
pub(crate) fn prepare<'a>(
    source: &'a SourceFile,
    disciplines: &DisciplineDb,
    selected: Option<&str>,
    require_instances: bool,
) -> CompileResult<Cow<'a, SourceFile>> {
    let modules = source
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Module(module) | Item::ConnectModule(module) => Some(module),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !require_instances
        && !modules
            .iter()
            .any(|module| has_references(module) || module.missing_parameter_value().is_some())
    {
        return Ok(Cow::Borrowed(source));
    }
    let root = selected
        .and_then(|name| modules.iter().find(|module| module.name == name))
        .map(|module| {
            let mut root = module
                .reference_sources
                .as_ref()
                .and_then(|sources| {
                    sources
                        .design
                        .as_ref()
                        .filter(|design| Some(design.root.as_str()) == selected)
                        .map(|design| &design.root_source)
                        .or_else(|| sources.modules.get(&module.name))
                })
                .unwrap_or(module)
                .clone();
            root.reference_sources = None;
            root.reference_context = None;
            root
        });
    let mut catalog = HashMap::new();
    for module in modules {
        let mut raw = module
            .reference_sources
            .as_ref()
            .and_then(|sources| sources.modules.get(&module.name))
            .unwrap_or(module)
            .clone();
        raw.reference_sources = None;
        raw.reference_context = None;
        if let Some(defaults) = raw.unspecialized_parameters.take() {
            raw.parameters = defaults;
        }
        // Diagnose illegal declaration references before constant processing can
        // encounter their still-unbound private names.
        validate_parameter_references(&raw)?;
        if raw.missing_parameter_value().is_none() {
            crate::parser::expand_specialized_generates(&mut raw)?;
        }
        validate_parameter_references(&raw)?;
        if let Some(previous) = catalog.insert(raw.name.clone(), raw) {
            if previous.span == module.span && Some(module.name.as_str()) == selected {
                continue;
            }
            return Err(SemanticError::new(
                SemanticErrorKind::DuplicateSymbol {
                    name: module.name.clone(),
                    first_defined: previous.span,
                },
                module.span,
            )
            .into());
        }
    }
    let catalog = Arc::new(ReferenceSourceCatalog {
        modules: catalog,
        disciplines: disciplines.clone(),
        design: None,
    });
    if let Some(mut root) = root {
        super::digital_elaborate::require_parameter_values(&root, &root.name)?;
        crate::parser::expand_specialized_generates(&mut root)?;
        return context::prepare(source, catalog, root).map(Cow::Owned);
    }
    let mut prepared = source.clone();
    for item in &mut prepared.items {
        let (Item::Module(module) | Item::ConnectModule(module)) = item else {
            continue;
        };
        *module = catalog.modules[&module.name].clone();
        module.reference_sources = Some(catalog.clone());
        bind(module)?;
    }
    Ok(Cow::Owned(prepared))
}

pub(crate) fn bind(module: &mut Module) -> CompileResult<()> {
    if module.pending_hierarchical_references.is_empty() {
        return Ok(());
    }
    let Some(sources) = module.reference_sources.clone() else {
        return Ok(());
    };
    let (mut resolver, owner) = context::resolver(sources, module)?;
    let references = module
        .pending_hierarchical_references
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    for symbol in references {
        resolver.reference(owner, &symbol)?;
    }
    let sources = module.reference_sources.clone();
    *module = resolver.frames.swap_remove(owner).source;
    module.reference_sources = sources;
    Ok(())
}

struct Frame {
    source: Module,
    path: SmolStr,
    depth: usize,
    parent: Option<usize>,
    parent_scope: Vec<HierarchicalScopeKey>,
    instance_name: SmolStr,
    specialization: Vec<(usize, String)>,
    instances: HashMap<SmolStr, usize>,
    // Indexed lazily, only when a child consumes a whole array of interfaces.
    instance_arrays: std::cell::OnceCell<Arc<interfaces::ArrayRanges>>,
    root_members: HashSet<SmolStr>,
    /// Indexed once for all hierarchical imports from this occurrence.
    signed_ports: HashSet<SmolStr>,
    /// Concrete targets, in interface declaration order.
    interfaces: Vec<interfaces::Binding>,
    physical: Option<(Module, super::node_vectors::PhysicalNodes)>,
    /// The other top-level module this frame is under, when it is not part
    /// of the design being resolved.
    top_level: Option<SmolStr>,
}
impl Frame {
    fn new(source: Module, path: SmolStr, depth: usize) -> Self {
        let instances = source
            .instances
            .iter()
            .enumerate()
            .map(|(index, item)| (item.name.clone(), index))
            .collect();
        let root_members = source.declared_names();
        let signed_ports = source.signed_implicit_ports().cloned().collect();
        let instance_name = source.name.clone();
        Self {
            source,
            path,
            depth,
            parent: None,
            parent_scope: Vec::new(),
            instance_name,
            specialization: Vec::new(),
            instances,
            instance_arrays: Default::default(),
            root_members,
            signed_ports,
            interfaces: Vec::new(),
            physical: None,
            top_level: None,
        }
    }
    fn member(&self, scope: &[HierarchicalScopeKey], name: &str) -> Option<SmolStr> {
        if let Some(scope) = self.source.hierarchical_scopes.get(scope) {
            return scope.members.get(name).cloned();
        }
        if scope.is_empty() && self.root_members.contains(name) {
            Some(name.into())
        } else {
            None
        }
    }
    // Expansion leaves the authored array name in the scope's member table
    // and one concrete instance per index in the frame. An escaped scalar
    // name that happens to end in brackets is not an array element.
    fn instance_element(&self, base: &str, index: i64) -> Option<SmolStr> {
        let name: SmolStr = format!("{base}[{index}]").into();
        let slot = *self.instances.get(&name)?;
        matches!(
            self.source.instances[slot].array,
            Some(crate::ast::InstanceArray::Element { .. })
        )
        .then_some(name)
    }

    fn scope_member(
        &self,
        scope: &[HierarchicalScopeKey],
        key: &HierarchicalScopeKey,
    ) -> Option<SmolStr> {
        let member = self.member(scope, &key.name);
        if let Some(index) = key.index
            && let Some(base) = member
                .as_ref()
                .or_else(|| scope.is_empty().then_some(&key.name))
            && let Some(element) = self.instance_element(base, index)
        {
            return Some(element);
        }
        member
    }

    fn has_scope(&self, scope: &[HierarchicalScopeKey], first: &str) -> bool {
        self.source
            .hierarchical_scopes
            .get(scope)
            .is_some_and(|scope| scope.children.contains(first))
    }
}

struct Resolver {
    sources: Sources,
    selected: bool,
    building: HashSet<(usize, SmolStr)>,
    frames: Vec<Frame>,
    children: HashMap<(usize, SmolStr), usize>,
    active: HashSet<(usize, SmolStr)>,
    resolved: HashSet<(usize, SmolStr)>,
    imports: HashMap<(usize, usize, SmolStr), SmolStr>,
    active_imports: HashSet<(usize, usize, SmolStr)>,
    next_import: usize,
    builtins: crate::types::FunctionRegistry,
    /// The frame of each other top-level module a reference starts at.
    top_levels: HashMap<SmolStr, usize>,
}

impl Resolver {
    fn reference(&mut self, owner: usize, symbol: &SmolStr) -> CompileResult<()> {
        let key = (owner, symbol.clone());
        if self.resolved.contains(&key) {
            return Ok(());
        }
        let reference = self.frames[owner].source.pending_hierarchical_references[symbol].clone();
        self.check_modport_access(owner, symbol, &reference.source)?;
        if !self.active.insert(key.clone()) {
            return Err(error(
                "These parameter values read each other through hierarchical references in a \
                 loop; break the loop",
                reference.source.span,
            ));
        }
        if self.active.len() > 256 {
            return Err(error(
                "A parameter value follows more than 256 hierarchical references to other \
                 parameters; read the value more directly",
                reference.source.span,
            ));
        }
        if let Some(branch) = &reference.source.branch {
            let (target, scope, local) = self.target_scope(owner, &reference)?;
            if !scope.is_empty() || local.is_some() || self.frames[target].top_level.is_some() {
                return Err(error(
                    "branch() must name a branch inside a module instance, such as branch(inst.p)",
                    reference.source.span,
                ));
            }
            self.import_unnamed(owner, target, branch, symbol, reference.source.span)?;
        } else {
            let (target, scope, local) = self.target_scope(owner, &reference)?;
            if reference.source.usage == HierarchicalUse::CycleDrive
                && !matches!(local, Some(local::LocalScope::Clocking(_)))
            {
                return Err(invalid(
                    "a cycle-delayed drive requires a clocking output",
                    reference.source.span,
                ));
            }
            if self.frames[target].top_level.is_some() {
                self.import_top_level(owner, target, &scope, local.is_some(), &reference, symbol)?;
            } else if let Some(local) = local {
                self.import_local(owner, target, &scope, &local, &reference, symbol)?;
            } else {
                let terminal = reference.source.segments.last().expect("parsed terminal");
                let block = HierarchicalScopeKey {
                    name: terminal.name.clone(),
                    index: None,
                };
                // A scope named whole, as a scope argument names one
                // (`$dumpvars(1, top.b)`, IEEE 1364-2005 section 18.1.2): no
                // module instance, so the call that takes it decides what
                // it may be. It is recorded by its path.
                let generate = match &terminal.index {
                    None => Some(block.clone()),
                    Some(index) => {
                        self.constant_index(owner, index)
                            .map(|index| HierarchicalScopeKey {
                                name: terminal.name.clone(),
                                index: Some(index),
                            })
                    }
                };
                let name = match self.terminal(target, &scope, &reference) {
                    Ok(name) => name,
                    Err(_)
                        if terminal.index.is_none()
                            && matches!(
                                self.local_scope(target, &scope, &block),
                                Some(local::LocalScope::Block { .. })
                            ) =>
                    {
                        let path = self.scope_path(owner, target, &scope, &block);
                        self.named_scope(owner, symbol, path);
                        self.active.remove(&key);
                        self.resolved.insert(key);
                        return Ok(());
                    }
                    Err(_)
                        if generate.as_ref().is_some_and(|generate| {
                            self.frames[target].source.hierarchical_scopes.contains_key(
                                &[scope.as_slice(), std::slice::from_ref(generate)].concat(),
                            )
                        }) =>
                    {
                        // A generate block (section 12.4).
                        let generate = generate.expect("a generate block");
                        let path = self.scope_path(owner, target, &scope, &generate);
                        self.named_scope(owner, symbol, path);
                        self.active.remove(&key);
                        self.resolved.insert(key);
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                };
                if terminal.index.is_none()
                    && self.frames[target]
                        .source
                        .digital_routines
                        .iter()
                        .any(|routine| routine.name == name)
                {
                    // A task or function, which a call enables and a scope
                    // argument names; a generate block's is named with its
                    // scope already.
                    let routine = HierarchicalScopeKey {
                        name: name.clone(),
                        index: None,
                    };
                    let path = self.scope_path(owner, target, &[], &routine);
                    self.named_scope(owner, symbol, path);
                }
                if let Some(&ordinal) = self.frames[target].instances.get(&name)
                    && terminal.index.is_none()
                {
                    // A module instance named whole, as a scope argument
                    // takes one (`$dumpvars(0, top.u1)`, IEEE 1364-2005
                    // sections 17.4.2 and 18.1.2).
                    let child = self.child(target, ordinal, reference.source.span)?;
                    let path = self.reference_path(owner, child);
                    self.frames[owner]
                        .source
                        .foreign_scopes
                        .insert(symbol.clone(), path);
                    self.active.remove(&key);
                    self.resolved.insert(key);
                    return Ok(());
                }
                self.import_symbol(
                    owner,
                    target,
                    &name,
                    Some(symbol.clone()),
                    reference.source.span,
                )?;
            }
        }
        let dependencies = SourceParameters::new(&self.frames[owner].source)
            .dependencies(reference.index_dependencies.iter())?;
        self.retain_dependencies(owner, owner, dependencies);
        self.active.remove(&key);
        self.resolved.insert(key);
        Ok(())
    }

    /// The path of scope `last` below generate scope `scope` of `target`,
    /// as `owner`'s scope references are recorded.
    fn scope_path(
        &self,
        owner: usize,
        target: usize,
        scope: &[HierarchicalScopeKey],
        last: &HierarchicalScopeKey,
    ) -> SmolStr {
        let mut path = self.reference_path(owner, target).to_string();
        for key in scope.iter().chain([last]) {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(&key.name);
            if let Some(index) = key.index {
                path.push_str(&format!("[{index}]"));
            }
        }
        path.into()
    }

    /// Record that `owner`'s `symbol` names the scope at `path`.
    fn named_scope(&mut self, owner: usize, symbol: &SmolStr, path: SmolStr) {
        self.frames[owner]
            .source
            .foreign_scopes
            .insert(symbol.clone(), path);
    }

    /// A generate block's index as `owner` writes it, a constant expression
    /// there (IEEE 1364-2005 section 12.5).
    fn constant_index(&self, owner: usize, index: &Expression) -> Option<i64> {
        let source = &self.frames[owner].source;
        let constants = DigitalConstants::from_module(source);
        super::node_vectors::integer(index, &constants, source.time_scale).ok()
    }

    fn fresh_import(&mut self, owner: usize) -> SmolStr {
        loop {
            let name: SmolStr = format!("$rspice_import_{}", self.next_import).into();
            self.next_import += 1;
            let source = &self.frames[owner].source;
            if !source.reserved_identifiers.contains(&name)
                && !source.declared_names().contains(&name)
                && !source.pending_hierarchical_references.contains_key(&name)
                && !self.imports.values().any(|value| value == &name)
            {
                return name;
            }
        }
    }

    fn import_symbol(
        &mut self,
        owner: usize,
        target: usize,
        name: &SmolStr,
        preferred: Option<SmolStr>,
        span: Span,
    ) -> CompileResult<SmolStr> {
        let key = (owner, target, name.clone());
        if self.active_imports.contains(&key) {
            return Err(error(
                "An analog function calls itself through a hierarchical reference; \
                              analog functions cannot recurse",
                span,
            ));
        }
        if preferred.is_none()
            && let Some(symbol) = self.imports.get(&key)
        {
            return Ok(symbol.clone());
        }
        if self.active_imports.len() >= 256 {
            return Err(error(
                "An analog function reaches more than 256 others through hierarchical references; \
                 call fewer levels deep",
                span,
            ));
        }
        let symbol = preferred.unwrap_or_else(|| self.fresh_import(owner));
        self.active_imports.insert(key.clone());
        // Reserve before following callees so imported names cannot collide.
        self.imports.entry(key.clone()).or_insert(symbol.clone());
        let source = &self.frames[target].source;
        if let Some(declaration) = source
            .parameters
            .iter()
            .chain(&source.localparams)
            .find(|declaration| declaration.name == *name)
            .cloned()
        {
            self.import_parameter(owner, target, declaration, &symbol, span)?;
        } else if let Some(function) = source
            .functions
            .iter()
            .find(|function| function.name == *name)
            .cloned()
        {
            self.import_function(owner, target, function, &symbol)?;
        } else if !source
            .digital_routines
            .iter()
            .any(|routine| routine.name == *name)
        {
            self.import_physical(owner, target, name, &symbol, span)?;
        }
        // A task or function of the discrete domain keeps the target's own
        // storage, so nothing is borrowed: digital lowering binds the name to
        // the target instance's routine (IEEE 1364-2005 section 12.5).
        self.active_imports.remove(&key);
        Ok(symbol)
    }

    /// A borrowed enum keeps its nominal identity in addition to the
    /// integral bounds used for signal storage. A qualified reference to
    /// this occurrence must still compare equal to an unqualified one.
    fn import_enum(&mut self, owner: usize, target: usize, name: &SmolStr, symbol: &SmolStr) {
        let Some(types) = self.frames[target].source.sv_types.as_deref() else {
            return;
        };
        let Some(declaration) = types
            .object_enum(name)
            .or_else(|| types.enumerators.get(name).copied())
        else {
            return;
        };
        let foreign_instance =
            (owner != target && !types.imported_enums.contains_key(&declaration)).then_some(target);
        let rank = types.enum_ranks.get(name).copied();
        let path = self.reference_path(owner, target);
        let display = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}.{name}").into()
        };
        let types = Arc::make_mut(
            self.frames[owner]
                .source
                .sv_types
                .get_or_insert_with(Default::default),
        );
        types.foreign_enums.insert(
            symbol.clone(),
            (
                EnumOrigin {
                    declaration,
                    foreign_instance,
                },
                display,
            ),
        );
        if let Some(rank) = rank {
            types.enum_ranks.insert(symbol.clone(), rank);
        }
    }

    fn import_parameter(
        &mut self,
        owner: usize,
        target: usize,
        declaration: ParameterDecl,
        symbol: &SmolStr,
        span: Span,
    ) -> CompileResult<()> {
        let target_source = &self.frames[target].source;
        let query = Expression::Identifier(Identifier {
            name: declaration.name.clone(),
            span,
        });
        let mut typed = declaration.clone();
        // Aggregate overrides are already closed in their declaring occurrence.
        // Preserve the assignment pattern and close each leaf with its element
        // type; a scalar query would discard the array's shape.
        if declaration.dimensions.is_empty() {
            typed.default = Some(query.clone());
        }
        let constants = DigitalConstants::from_module(target_source);
        let value = crate::canonical_ir::digital_lower::parameter_override_literal(
            &typed,
            &constants,
            target_source.time_scale,
        )
        .map_err(|detail| error(detail, span))?;
        let mut dependencies = vec![&query];
        if let Some(range) = &declaration.packed_range {
            dependencies.extend([&range.msb, &range.lsb]);
        }
        for dimension in &declaration.dimensions {
            dependencies.extend([&dimension.start, &dimension.end]);
        }
        let target_dependencies =
            SourceParameters::new(target_source).dependencies(dependencies)?;
        let mut imported = declaration;
        let declaration_name = std::mem::replace(&mut imported.name, symbol.clone());
        imported.default = Some(value);
        imported.is_given = false;
        imported.range = None;
        imported.attributes.clear();
        imported.span = span;
        let bounds = imported
            .packed_range
            .iter_mut()
            .flat_map(|range| [&mut range.msb, &mut range.lsb])
            .chain(
                imported
                    .dimensions
                    .iter_mut()
                    .flat_map(|dimension| [&mut dimension.start, &mut dimension.end]),
            );
        for expression in bounds {
            let value = crate::canonical_ir::digital_lower::elaboration_constant(
                expression,
                &constants,
                target_source.time_scale,
            )
            .and_then(|value| match value {
                crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
                _ => None,
            })
            .ok_or_else(|| {
                error(
                    "The bounds of a parameter array must be constant integers",
                    expression.span(),
                )
            })?;
            *expression = Expression::Number(NumberLit {
                value: value as f64,
                raw: value.to_string().into(),
                span: expression.span(),
            });
        }
        self.retain_dependencies(owner, target, target_dependencies);
        self.import_enum(owner, target, &declaration_name, symbol);
        self.frames[owner].source.localparams.push(imported);
        Ok(())
    }

    fn retain_dependencies(
        &mut self,
        owner: usize,
        target: usize,
        dependencies: ParameterDependencies,
    ) {
        let relative = self.reference_path(owner, target);
        let qualify = |name: SmolStr| -> SmolStr {
            if relative.is_empty() {
                name
            } else {
                format!("{relative}.{name}").into()
            }
        };
        let values = dependencies
            .values
            .into_iter()
            .map(qualify)
            .collect::<Vec<_>>();
        let given = dependencies
            .given
            .into_iter()
            .map(qualify)
            .collect::<Vec<_>>();
        let source = &mut self.frames[owner].source;
        source.hierarchical_parameter_values.extend(values);
        source.hierarchical_parameter_given.extend(given);
    }

    fn target(
        &mut self,
        owner: usize,
        reference: &ScopedHierarchicalReference,
    ) -> CompileResult<(usize, SmolStr)> {
        let (frame, scope, local) = self.target_scope(owner, reference)?;
        if local.is_some() {
            return Err(error(
                "A hierarchical reference into a task, function or named block cannot reach a net \
                 or branch; name a net or branch of a module instance",
                reference.source.span,
            ));
        }
        Ok((frame, self.terminal(frame, &scope, reference)?))
    }

    /// The name, in `scope` of `frame`, of the declaration `reference` ends at.
    fn terminal(
        &self,
        frame: usize,
        scope: &[HierarchicalScopeKey],
        reference: &ScopedHierarchicalReference,
    ) -> CompileResult<SmolStr> {
        let span = reference.source.span;
        let terminal = &reference
            .source
            .segments
            .last()
            .expect("parsed terminal")
            .name;
        let routine = scope.is_empty()
            && self.frames[frame]
                .source
                .digital_routines
                .iter()
                .any(|routine| routine.name == *terminal);
        self.frames[frame]
            .member(scope, terminal)
            .or_else(|| routine.then(|| terminal.clone()))
            .ok_or_else(|| self.undeclared_terminal(frame, scope, terminal, span))
    }

    /// The occurrence and the generate scope in it that `reference`'s scopes
    /// lead to, and the task, function or named block they end inside, if
    /// any (IEEE 1364-2005 section 12.5).
    fn target_scope(
        &mut self,
        owner: usize,
        reference: &ScopedHierarchicalReference,
    ) -> CompileResult<(usize, Vec<HierarchicalScopeKey>, Option<local::LocalScope>)> {
        let span = reference.source.span;
        let (mut frame, mut scope, consumed) = self.start_scope(owner, reference)?;
        let mut local: Option<local::LocalScope> = None;
        for (position, key) in reference.scopes.iter().enumerate().skip(consumed) {
            if let Some(entered) = &mut local {
                // Only a named block nested in the block entered last
                // continues the path; a routine's own named blocks are not
                // followed.
                if self.enter_local(frame, entered, key) {
                    continue;
                }
                let last = position + 1 == reference.scopes.len();
                return Err(self.unentered_scope(frame, &scope, key, last, reference));
            }
            if let Some(member) = self.frames[frame].scope_member(&scope, key) {
                // The parser binds an unqualified clockvar in its own scope.
                // An unbound local spelling may be shadowed by a block item.
                if (position != 0 || frame != owner)
                    && key.index.is_none()
                    && scope.is_empty()
                    && let Some(slot) = self.frames[frame]
                        .source
                        .clocking
                        .iter()
                        .position(|b| b.name.name == member)
                {
                    local = Some(local::LocalScope::Clocking(slot));
                    continue;
                }
                if self.frames[frame]
                    .source
                    .digital_routines
                    .iter()
                    .any(|routine| routine.name == member)
                    && key.index.is_none()
                {
                    // A task or function a generate block declares, by the
                    // name expansion qualified it with.
                    local = Some(local::LocalScope::Routine(member));
                    continue;
                }
                let instance = self.frames[frame]
                    .instances
                    .get(&member)
                    .copied()
                    .ok_or_else(|| {
                        // A declared port names a value, not a scope. This
                        // remains a language error for a port list with
                        // omitted slots and inside an otherwise valid path.
                        if self.frames[frame]
                            .source
                            .ports
                            .iter()
                            .any(|p| p.name == member)
                        {
                            return invalid(
                                format!(
                                    "port '{}' cannot be used as a hierarchical scope",
                                    key.name
                                ),
                                span,
                            );
                        }
                        error(
                            format!(
                                "`{}` is not a module instance or a generate block, so a \
                                     hierarchical reference cannot pass through it",
                                key.name
                            ),
                            span,
                        )
                    })?;
                if key.index.is_some()
                    && !matches!(
                        self.frames[frame].source.instances[instance].array,
                        Some(crate::ast::InstanceArray::Element { .. })
                    )
                {
                    return Err(invalid(
                        format!("`{member}` is not an instance array"),
                        span,
                    ));
                }
                frame = self.child(frame, instance, span)?;
                scope.clear();
            } else {
                let full = [scope.as_slice(), std::slice::from_ref(key)].concat();
                if !self.frames[frame]
                    .source
                    .hierarchical_scopes
                    .contains_key(&full)
                    && let Some(entered) = self.local_scope(frame, &scope, key)
                {
                    local = Some(entered);
                    continue;
                }
                scope.push(key.clone());
                let allowed = self.frames[frame]
                    .source
                    .hierarchical_scopes
                    .get(&scope)
                    .is_some_and(|declared| {
                        declared.explicit
                            || (frame == owner && reference.origin.starts_with(&scope))
                    });
                if !allowed {
                    let last = position + 1 == reference.scopes.len();
                    let parent = &scope[..scope.len() - 1];
                    return Err(self.unentered_scope(frame, parent, key, last, reference));
                }
            }
        }
        Ok((frame, scope, local))
    }

    fn child(&mut self, parent: usize, ordinal: usize, span: Span) -> CompileResult<usize> {
        let instance = self.frames[parent].source.instances[ordinal].clone();
        let identity = (parent, instance.name.clone());
        if let Some(index) = self.children.get(&identity) {
            return Ok(*index);
        }
        if !self.building.insert(identity.clone()) {
            return Err(error(
                format!(
                    "The parameters of instance `{}` read each other through hierarchical \
                     references in a loop; break the loop",
                    instance.name
                ),
                span,
            ));
        }
        let child = self.build_child(parent, ordinal, span)?;
        self.building.remove(&identity);
        self.children.insert(identity, child);
        Ok(child)
    }

    fn build_child(&mut self, parent: usize, ordinal: usize, span: Span) -> CompileResult<usize> {
        let instance = self.frames[parent].source.instances[ordinal].clone();
        // Overrides can read another occurrence's parameter. Resolve those reads
        // first and detect cycles rather than depending on declaration order.
        let mut references = std::collections::BTreeSet::new();
        for parameter in &instance.parameters {
            crate::ast::visit_expression(&parameter.value, &mut |expression| {
                let name = match expression {
                    Expression::Identifier(id) => Some(&id.name),
                    Expression::ArrayAccess(value) => Some(&value.array),
                    Expression::Digital(value) => value.base_name(),
                    _ => None,
                };
                if let Some(name) = name.filter(|name| {
                    self.frames[parent]
                        .source
                        .pending_hierarchical_references
                        .contains_key(*name)
                }) {
                    references.insert(name.clone());
                }
            });
        }
        for reference in references {
            self.reference(parent, &reference)?;
        }
        let source = self.sources.modules.get(&instance.module).ok_or_else(|| {
            error(
                format!(
                    "RSpice lost the source of module `{}`; this is a fault in RSpice, please \
                         report it with this file",
                    instance.module
                ),
                span,
            )
        })?;
        let path: SmolStr = if self.frames[parent].path.is_empty() {
            instance.name.clone()
        } else {
            format!("{}.{}", self.frames[parent].path, instance.name).into()
        };
        super::digital_elaborate::check_hierarchy_capacity(
            self.frames[parent].depth + 1,
            self.frames.len(),
            &path,
            span,
        )?;
        let names = source
            .parameters
            .iter()
            .map(|parameter| parameter.name.clone())
            .collect::<Vec<_>>();
        let aliases = source
            .aliasparams
            .iter()
            .filter_map(|alias| {
                source
                    .parameters
                    .iter()
                    .position(|parameter| parameter.name == alias.target)
                    .map(|index| (alias.alias.clone(), index))
            })
            .collect();
        let mut overrides: Vec<_> =
            super::instance_parameters::bind_overrides(&instance, &names, &aliases, &path)?
                .into_iter()
                .collect();
        overrides.sort_by_key(|(index, _)| *index);
        let parent_source = &self.frames[parent].source;
        let constants = DigitalConstants::from_module(parent_source);
        let mut specialization = Vec::new();
        let types = crate::semantic::packages::type_parameters::close(
            &instance,
            Some(parent_source),
            &constants,
            source,
            &mut specialization,
        )?;
        let value_start = specialization.len();
        let mut child = crate::semantic::packages::type_parameters::instantiate(source, types)?;
        for (index, expression) in overrides {
            let value = super::instance_parameters::close_instance_override(
                &child,
                index,
                &[],
                expression,
                &constants,
                parent_source.time_scale,
            )
            .map_err(|detail| error(format!("instance `{path}`: {detail}"), span))?;
            specialization.push((
                index,
                super::instance_parameters::override_identity(&value)
                    .map_err(|detail| error(detail, span))?,
            ));
            child.parameters[index].default = Some(value);
            child.parameters[index].is_given = true;
        }
        child.reference_sources = None;
        super::digital_elaborate::require_parameter_values(&child, &path)?;
        super::instance_parameters::validate_array_replacements(
            source,
            &child,
            &specialization[value_start..]
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            &path,
        )?;
        crate::semantic::packages::type_parameters::expand(&mut child)?;
        validate_parameter_references(&child)?;
        context::extend_insertions(&self.sources, &mut child, &path);
        let interfaces = if child.interface_ports.is_empty() {
            Vec::new()
        } else {
            // Following sibling interfaces is recursive even at one lexical
            // depth. Bound that chain just like nested instance references.
            super::digital_elaborate::check_hierarchy_capacity(
                self.building.len(),
                self.frames.len(),
                &path,
                span,
            )?;
            self.connect_interfaces(parent, ordinal, &child)?
        };
        let index = self.frames.len();
        if self.selected {
            child.reference_context = Some(path.clone());
        }
        let mut frame = Frame::new(child, path, self.frames[parent].depth + 1);
        frame.interfaces = interfaces;
        frame.parent = Some(parent);
        frame.top_level = self.frames[parent].top_level.clone();
        frame.specialization = specialization;
        frame.instance_name = instance.name.clone();
        if let Some((scope, name)) = self.frames[parent]
            .source
            .hierarchical_scopes
            .iter()
            .find_map(|(scope, declarations)| {
                declarations
                    .members
                    .iter()
                    .find(|(_, concrete)| **concrete == instance.name)
                    .map(|(name, _)| (scope.clone(), name.clone()))
            })
        {
            frame.parent_scope = scope;
            frame.instance_name = name;
        }
        if self.selected {
            let mut ancestor = Some(parent);
            while let Some(i) = ancestor {
                let previous = &self.frames[i];
                if previous.source.name == frame.source.name
                    && previous.specialization == frame.specialization
                {
                    return Err(error(
                        format!(
                            "Instance `{}` instantiates its own ancestor `{}`, so the hierarchy \
                             never ends; break the loop",
                            frame.path, previous.path
                        ),
                        span,
                    ));
                }
                ancestor = previous.parent;
            }
        }
        self.frames.push(frame);
        Ok(index)
    }
}
