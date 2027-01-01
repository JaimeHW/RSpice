//! Packages, imports and nettypes, bound once the whole unit is parsed (IEEE
//! 1800-2017 sections 3.12.1, 6.6.7 and 26.2-26.4).
//!
//! The HDL sources of a run are one compilation unit, so its packages are
//! collected before any name is bound: a module may import a package that a
//! later file declares. That is this compiler's rule for its one unit, not
//! something section 26 says about file order.
//!
//! What binding leaves behind:
//! - a user-defined net retains its declaration, value type and optional
//!   resolution function through aliases as [`DigitalNetKind::Nettype`];
//! - a package or compilation-unit parameter a module uses, plainly or as
//!   `p::name`, becomes one of the module's local parameters: under the name
//!   it is used by, with its expression rewritten into names that say which
//!   scope each part comes from (`p::other`), and those added too. A scoped
//!   name contains `::`, which no declaration can spell, so none can collide
//!   with the module's own.
//!
//! The visibility rules are section 26.3's, read at the positions the names
//! are written in a module: a local declaration hides a wildcard import from
//! where it stands, a reference that a wildcard import satisfies before the
//! local declaration binds the import (and the declaration then conflicts
//! with it), a name two wildcard imports provide is ambiguous only where it
//! is referenced, and an explicitly imported name may not also be declared
//! in the importing scope.

pub(crate) mod aggregates;
mod functions;
mod nettypes;
pub(crate) mod records;
pub(crate) mod type_parameters;
mod typedefs;

use crate::ast::*;
use crate::error::{SemanticError, SemanticErrorKind};
use crate::source::Span;

use smol_str::SmolStr;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Bind the packages, imports and nettypes of a parsed unit.
pub(crate) fn resolve(
    source: &mut SourceFile,
    selected: Option<&str>,
) -> crate::error::CompileResult<()> {
    let systemverilog = source.items.iter().any(|item| match item {
        Item::Package(_) | Item::UnitItem(_) => true,
        Item::Module(module) | Item::ConnectModule(module) => {
            module.language == SourceLanguage::SystemVerilog
        }
        _ => false,
    });
    if !systemverilog {
        return Ok(());
    }
    type_parameters::partition(source)?;
    let mut unit = Unit::collect(source)?;
    unit.bind_routine_types()?;
    unit.enum_values = std::sync::Arc::new(unit.check()?);
    for item in &mut source.items {
        let (Item::Module(module) | Item::ConnectModule(module)) = item else {
            continue;
        };
        if module.language != SourceLanguage::SystemVerilog {
            continue;
        }
        let root = selected.is_none_or(|target| target == module.name.as_str());
        let mut bound = unit.bind_module(module, root)?;
        let prototype_types = if module.type_parameters.is_empty() {
            None
        } else {
            bound.types.take()
        };
        bound.apply_nets(module)?;
        module.resolution_functions = bound.resolvers.clone();
        if let Some(template) = &mut module.generate_template {
            bound.apply_nets(&mut template.module)?;
            template.module.resolution_functions = bound.resolvers.clone();
        }
        let mut added = bound.parameters;
        // A module holds what it imports from where it starts, so the use
        // order check never sees a package that a later file declares as a
        // declaration below the use. Its expressions keep the package's
        // spans, which is where any error in them is written.
        // An imported function can precede the importing module. Its
        // qualified references already passed the package visibility check.
        let first = bound
            .functions
            .iter()
            .map(|f| f.span.start)
            .fold(module.span.start, u32::min);
        let start = Span::new(module.span.source, first, first);
        for parameter in &mut added {
            parameter.span = start;
        }
        let count = added.len();
        if let Some(template) = &mut module.generate_template {
            template
                .module
                .localparams
                .splice(0..0, added.iter().cloned());
            crate::parser::mark_imported_parameters(&mut template.module, count);
        }
        module.localparams.splice(0..0, added);
        crate::parser::mark_imported_parameters(module, count);
        // A package variable is storage, never a parameter in a range
        // or generate condition. Preserve its owner through specialization.
        module.package_variables = bound.package_variables;
        if let Some(template) = &mut module.generate_template {
            template.module.package_variables = module.package_variables.clone();
        }
        if !bound.variables.is_empty() {
            for item in bound.variables.iter_mut().flat_map(|decl| &mut decl.items) {
                if item.span.start > start.start {
                    item.span = start;
                }
            }
            if let Some(template) = &mut module.generate_template {
                template
                    .module
                    .digital_variables
                    .splice(0..0, bound.variables.iter().cloned());
            }
            module.digital_variables.splice(0..0, bound.variables);
        }
        // Bind before evaluating any widths that depend on a function call.
        crate::parser::bind_routine_calls(module, &source.named_arguments)?;
        if let Some(template) = &mut module.generate_template {
            crate::parser::bind_routine_calls(&mut template.module, &source.named_arguments)?;
        }
        let deferred = prototype_types.is_some()
            || crate::parser::patterns_need_types(module)
            || crate::parser::pending_expansion(module);
        if let Some(types) = prototype_types {
            module.type_template = Some(std::sync::Arc::new(module.clone()));
            type_parameters::apply(module, types)?;
        }
        // A generic declaration without a parameter value has no shape
        // yet. Its instance supplies the value before generate expansion.
        if module.missing_parameter_value().is_some() {
            continue;
        }
        if deferred && module.generate_template.is_some() {
            crate::parser::expand_generic_declaration(module)?;
            type_parameters::generated_objects(module)?;
        } else if module.has_packed_targets() {
            type_parameters::preserve_shape(module);
            crate::parser::flatten_typed_objects(module)?;
        }
        aggregates::specialize(module)?;
    }
    Ok(())
}

/// The scope a package-level or compilation-unit declaration lives in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Scope<'u> {
    Package(&'u str),
    /// The compilation-unit scope, `$unit` (section 3.12.1).
    Unit,
}

impl Scope<'_> {
    /// How a scoped name spells it.
    fn prefix(self) -> &'static str {
        match self {
            Self::Package(_) => "",
            Self::Unit => "$unit",
        }
    }

    fn qualify(self, name: &str) -> SmolStr {
        match self {
            Self::Package(package) => format!("{package}::{name}").into(),
            Self::Unit => format!("{}::{name}", self.prefix()).into(),
        }
    }

    fn describe(self) -> String {
        match self {
            Self::Package(package) => format!("package `{package}`"),
            Self::Unit => "the compilation-unit scope".into(),
        }
    }
}

/// A declaration another scope can name.
#[derive(Debug, Clone, Copy)]
enum Declared<'u> {
    Nettype(&'u NettypeDecl),
    Typedef(&'u SvTypedef),
    Parameter(&'u ParameterDecl),
    Variable(&'u DigitalVariableDecl, &'u DigitalDeclItem),
    /// A callable function or a nettype resolver (section 6.6.7).
    Routine(&'u DigitalRoutine),
}

impl Declared<'_> {
    // The unit prefix disambiguates a visible name. It cannot make a later
    // declaration visible earlier (IEEE 1800-2017 section 3.12.1).
    fn visible_at(self, scope: Scope<'_>, span: Span) -> bool {
        !matches!((scope, self), (Scope::Unit, Self::Variable(_, item))
            if item.span.source == span.source && item.span.start > span.start)
    }

    /// What the declaration is, for a message that found the wrong kind.
    fn describe(self) -> &'static str {
        match self {
            Self::Nettype(_) => "a nettype",
            Self::Typedef(_) => "a data type",
            Self::Parameter(_) => "a parameter",
            Self::Variable(decl, _) if decl.const_lifetime.is_some() => "a const variable",
            Self::Variable(..) => "a variable",
            Self::Routine(routine) if !routine.is_function() => "a task",
            Self::Routine(_) => "a function",
        }
    }
}

/// The declarations of one package, or of the compilation-unit scope.
#[derive(Debug, Default)]
struct Declarations {
    imports: Vec<ImportDecl>,
    nettypes: Vec<NettypeDecl>,
    typedefs: Vec<SvTypedef>,
    parameters: Vec<ParameterDecl>,
    variables: Vec<DigitalVariableDecl>,
    variable_items: std::cell::OnceCell<HashMap<SmolStr, (usize, usize)>>,
    functions: Vec<DigitalRoutine>,
    span: Option<Span>,
}

impl Declarations {
    fn own(&self, name: &str) -> Option<Declared<'_>> {
        self.nettypes
            .iter()
            .find(|nettype| nettype.name == name)
            .map(Declared::Nettype)
            .or_else(|| {
                self.typedefs
                    .iter()
                    .find(|ty| ty.name == name)
                    .map(Declared::Typedef)
            })
            .or_else(|| {
                self.parameters
                    .iter()
                    .find(|parameter| parameter.name == name)
                    .map(Declared::Parameter)
            })
            .or_else(|| {
                if self.variables.is_empty() {
                    return None;
                }
                let items = self.variable_items.get_or_init(|| {
                    let mut index = HashMap::with_capacity(self.variables.len());
                    for (i, decl) in self.variables.iter().enumerate() {
                        for (j, item) in decl.items.iter().enumerate() {
                            index.insert(item.name.clone(), (i, j));
                        }
                    }
                    index
                });
                let &(decl, item) = items.get(name)?;
                let decl = &self.variables[decl];
                Some(Declared::Variable(decl, &decl.items[item]))
            })
            .or_else(|| {
                self.functions
                    .iter()
                    .find(|function| function.name == name)
                    .map(Declared::Routine)
            })
    }
}

/// Every package of the unit and its compilation-unit declarations.
struct Unit {
    enum_values: std::sync::Arc<SvEnumValues>,
    packages: BTreeMap<SmolStr, Declarations>,
    unit: Declarations,
}

fn error(message: String, span: Span) -> SemanticError {
    SemanticError::new(SemanticErrorKind::SvPackage(message), span)
}

fn nettype_error(message: String, span: Span) -> SemanticError {
    SemanticError::new(SemanticErrorKind::SvNettype(message), span)
}

impl Unit {
    fn collect(source: &SourceFile) -> Result<Self, SemanticError> {
        let mut packages: BTreeMap<SmolStr, Declarations> = BTreeMap::new();
        let mut unit = Declarations::default();
        for item in &source.items {
            match item {
                Item::Package(package) => {
                    if let Some(first) = packages.get(&package.name) {
                        return Err(error(
                            format!(
                                "package `{}` is declared twice in one compilation unit; the first \
                                 declaration is at byte {} (IEEE 1800-2017 section 26.2)",
                                package.name,
                                first.span.map_or(0, |span| span.start)
                            ),
                            package.span,
                        ));
                    }
                    packages.insert(
                        package.name.clone(),
                        Declarations {
                            imports: package.imports.clone(),
                            nettypes: package.nettypes.clone(),
                            typedefs: package.typedefs.clone(),
                            parameters: package.parameters.clone(),
                            variables: package
                                .constants
                                .iter()
                                .chain(&package.variables)
                                .cloned()
                                .collect(),
                            variable_items: Default::default(),
                            functions: package.functions.clone(),
                            span: Some(package.span),
                        },
                    );
                }
                Item::UnitItem(UnitItem::Import(import)) => unit.imports.push(import.clone()),
                Item::UnitItem(UnitItem::Nettype(nettype)) => unit.nettypes.push(nettype.clone()),
                Item::UnitItem(UnitItem::Typedef(ty)) => unit.typedefs.push(ty.clone()),
                Item::UnitItem(UnitItem::Const(decl)) => unit.variables.push((**decl).clone()),
                Item::UnitItem(UnitItem::Parameter(parameter)) => {
                    unit.parameters.push((**parameter).clone());
                }
                _ => {}
            }
        }
        Ok(Self {
            enum_values: Default::default(),
            packages,
            unit,
        })
    }

    fn declarations(&self, scope: Scope<'_>) -> &Declarations {
        match scope {
            Scope::Package(package) => &self.packages[package],
            Scope::Unit => &self.unit,
        }
    }

    /// The package `name`, for an import or a scoped name at `span`.
    fn package<'u>(&'u self, name: &str, span: Span) -> Result<Scope<'u>, SemanticError> {
        self.packages
            .get_key_value(name)
            .map(|(name, _)| Scope::Package(name.as_str()))
            .ok_or_else(|| {
                error(
                    format!("there is no package `{name}` in the compilation unit"),
                    span,
                )
            })
    }

    /// What `package` declares as `name` for a scope importing it: its own
    /// declarations, and not the names it imports itself (section 26.3).
    fn exported<'u>(&'u self, package: Scope<'u>, name: &str) -> Option<Declared<'u>> {
        self.declarations(package).own(name)
    }

    /// `scope::name`, for a scoped name at `span`.
    fn scoped<'u>(
        &'u self,
        scope: &str,
        name: &str,
        span: Span,
    ) -> Result<(Scope<'u>, Declared<'u>), SemanticError> {
        let scope = if scope == "$unit" {
            Scope::Unit
        } else {
            self.package(scope, span)?
        };
        self.exported(scope, name)
            .filter(|declared| declared.visible_at(scope, span))
            .map(|declared| (scope, declared))
            .ok_or_else(|| error(format!("{} declares no `{name}`", scope.describe()), span))
    }

    /// `name` as a package's or the unit scope's own declarations see it:
    /// its own declarations, then its explicit imports, then the one
    /// package of its wildcard imports that declares it.
    fn lookup<'u>(
        &'u self,
        scope: Scope<'u>,
        name: &str,
        span: Span,
    ) -> Result<Option<(Scope<'u>, Declared<'u>)>, SemanticError> {
        let declarations = self.declarations(scope);
        if let Some(declared) = declarations.own(name) {
            return Ok(declared
                .visible_at(scope, span)
                .then_some((scope, declared)));
        }
        for import in &declarations.imports {
            if import.name.as_deref() == Some(name) {
                let package = self.package(&import.package, import.span)?;
                return Ok(self.exported(package, name).map(|found| (package, found)));
            }
        }
        let mut providers = BTreeMap::new();
        for import in declarations
            .imports
            .iter()
            .filter(|import| import.name.is_none())
        {
            let package = self.package(&import.package, import.span)?;
            if let Some(declared) = self.exported(package, name) {
                providers.insert(package, declared);
            }
        }
        if providers.len() > 1 {
            return Err(ambiguous(name, providers.keys().copied(), span));
        }
        Ok(providers.into_iter().next())
    }

    /// The imports, nettype aliases and parameters of every package and of
    /// the unit scope name what exists.
    fn check(&self) -> Result<SvEnumValues, SemanticError> {
        let mut labels = SvEnumValues::default();
        let scopes = self
            .packages
            .keys()
            .map(|package| Scope::Package(package.as_str()))
            .chain(std::iter::once(Scope::Unit));
        for scope in scopes {
            let declarations = self.declarations(scope);
            self.check_types(scope, declarations, &mut labels)?;
            if !declarations.variables.is_empty() {
                // Check names and cycles even in an unreferenced package.
                let mut bindings = Parameters::new(self);
                for decl in &declarations.variables {
                    for item in &decl.items {
                        bindings.import(
                            scope.qualify(&item.name),
                            scope,
                            Declared::Variable(decl, item),
                        )?;
                    }
                }
            }
            for import in &declarations.imports {
                let package = self.package(&import.package, import.span)?;
                if Scope::Package(&import.package) == scope {
                    return Err(error(
                        format!("package `{}` imports itself", import.package),
                        import.span,
                    ));
                }
                if let Some(name) = &import.name {
                    self.exported(package, name).ok_or_else(|| {
                        error(
                            format!(
                                "package `{}` declares no `{name}` to import",
                                import.package
                            ),
                            import.span,
                        )
                    })?;
                    if declarations.own(name).is_some() {
                        return Err(explicit_conflict(
                            &import.package,
                            name,
                            scope.describe(),
                            import.span,
                        ));
                    }
                }
            }
            for nettype in &declarations.nettypes {
                self.nettype_data(scope, nettype, 0)?;
            }
        }
        Ok(labels)
    }

    /// Bind and check the `with` clause of `nettype`, declared in `scope`
    /// (section 6.6.7).
    fn nettype_resolver(
        &self,
        scope: Scope<'_>,
        nettype: &NettypeDecl,
        data: Option<&SvPackedType>,
    ) -> Result<Option<NettypeResolver>, SemanticError> {
        let Some(target) = &nettype.resolution else {
            return Ok(None);
        };
        let (found_in, declared) = match &target.package {
            Some(package) => self.scoped(package, &target.name, target.span)?,
            None => self
                .lookup(scope, &target.name, target.span)?
                .ok_or_else(|| {
                    nettype_error(
                        format!(
                            "the resolution function `{}` of nettype `{}` is not declared in \
                             {}, and nothing it imports declares it. Expected \
                             `{}` (IEEE 1800-2017 sections 6.6.7 \
                             and 26.3)",
                            target.written(),
                            nettype.name,
                            scope.describe(),
                            resolver_signature(data)
                        ),
                        target.span,
                    )
                })?,
        };
        resolver_of(
            declared,
            target,
            &nettype.name,
            found_in.qualify(&target.name),
            data,
            None,
        )
        .map(Some)
    }

    /// Bind the imports and nettypes of a SystemVerilog module.
    fn bind_module(&self, module: &Module, root: bool) -> Result<BoundModule, SemanticError> {
        typedefs::check_module_types(module)?;
        let declared = local_declarations(module);
        let mut explicit: HashMap<&str, (Scope<'_>, Declared<'_>)> = HashMap::new();
        let mut wildcards = Vec::new();
        for import in &module.imports {
            let package = self.package(&import.package, import.span)?;
            let Some(name) = &import.name else {
                wildcards.push((package, import.span));
                continue;
            };
            let found = self.exported(package, name).ok_or_else(|| {
                error(
                    format!(
                        "package `{}` declares no `{name}` to import",
                        import.package
                    ),
                    import.span,
                )
            })?;
            if declared.contains_key(name.as_str()) {
                return Err(explicit_conflict(
                    &import.package,
                    name,
                    format!("module `{}`", module.name),
                    import.span,
                ));
            }
            if let Some((other, _)) = explicit.get(name.as_str())
                && *other != package
            {
                return Err(error(
                    format!(
                        "module `{}` imports `{name}` explicitly from both {} and {} (IEEE \
                         1800-2017 section 26.3)",
                        module.name,
                        other.describe(),
                        package.describe()
                    ),
                    import.span,
                ));
            }
            explicit.insert(name, (package, found));
        }

        let mut uses: BTreeMap<&str, Vec<Span>> = BTreeMap::new();
        for (name, span) in &module.identifier_uses {
            uses.entry(name.as_str()).or_default().push(*span);
        }
        let mut bound: BTreeMap<&str, (Scope<'_>, Declared<'_>)> = BTreeMap::new();
        let mut scoped = Vec::new();
        for (&name, spans) in &uses {
            if let Some((scope, member)) = name.split_once("::") {
                scoped.push((self.scoped(scope, member, spans[0])?, spans[0]));
                continue;
            }
            if let Some(&found) = explicit.get(name) {
                bound.insert(name, found);
                continue;
            }
            let local = declared.get(name).copied();
            let mut providers = BTreeMap::new();
            let mut first: Option<Span> = None;
            for &(package, import) in &wildcards {
                // The first reference this import can satisfy, unless the
                // local declaration already stands before it.
                let Some(&reference) = spans
                    .iter()
                    .find(|span| span.start > import.start)
                    .filter(|span| local.is_none_or(|local| span.start < local))
                else {
                    continue;
                };
                let Some(declared) = self.exported(package, name) else {
                    continue;
                };
                providers.insert(package, declared);
                if first.is_none_or(|first| reference.start < first.start) {
                    first = Some(reference);
                }
            }
            if let Some(reference) = first {
                if local.is_some() {
                    let package = providers.keys().next().copied().unwrap_or(Scope::Unit);
                    return Err(error(
                        format!(
                            "`{name}` is used in module `{}` before its declaration there, so \
                             the use names the `{name}` the wildcard import of {} provides, and \
                             the later declaration conflicts with it; declare `{name}` before \
                             using it (IEEE 1800-2017 section 26.3)",
                            module.name,
                            package.describe()
                        ),
                        reference,
                    ));
                }
                if providers.len() > 1 {
                    return Err(ambiguous(name, providers.keys().copied(), reference));
                }
                bound.extend(providers.into_iter().map(|found| (name, found)));
                continue;
            }
            if local.is_none()
                && let Some(found) = self.lookup(Scope::Unit, name, spans[0])?
            {
                bound.insert(name, found);
            }
        }

        let nettypes: HashMap<&str, &NettypeDecl> = module
            .nettypes
            .iter()
            .map(|nettype| (nettype.name.as_str(), nettype))
            .collect();
        let context = ModuleScope {
            unit: self,
            module,
            declared: &declared,
            nettypes: &nettypes,
            bound: &bound,
        };
        // Every nettype the module declares is checked, used or not; a
        // nettype's `with` clause is as much its declaration as its data is.
        let mut resolvers = Resolvers::default();
        let mut parameters = Parameters::new(self);
        let types = context.bind_types(&mut parameters, &scoped)?;
        let types_in_scope = types.as_deref();
        let mut net_resolutions = BTreeMap::new();
        for nettype in &module.nettypes {
            let def = context.definition(nettype, types_in_scope, 0)?;
            let bound = def.bind(&mut parameters, &mut resolvers)?;
            net_resolutions.insert(nettype.name.clone(), bound);
        }
        let mut wire_disciplines = std::collections::HashSet::new();
        for net in &module.digital_nets {
            let Some(target) = &net.nettype else { continue };
            let written: SmolStr = target.written().into();
            if types_in_scope.is_some_and(|types| types.aliases.contains_key(&written)) {
                continue;
            }
            // A plain name after a wire kind can also be an AMS discipline.
            // Keep the existing discipline lookup when no SV type bound it.
            if net.kind != DigitalNetKind::UNBOUND_NETTYPE
                && target.package.is_none()
                && module
                    .port_declarations
                    .iter()
                    .any(|port| port.nettype.as_ref() == Some(target))
                && !nettypes.contains_key(written.as_str())
                && !matches!(bound.get(written.as_str()), Some((_, Declared::Nettype(_))))
            {
                wire_disciplines.insert(target.span);
                continue;
            }
            if net.kind != DigitalNetKind::UNBOUND_NETTYPE {
                return Err(error(
                    format!("a built-in net requires a data type, found `{written}`"),
                    target.span,
                ));
            }
            context.check_order(target)?;
            if let std::collections::btree_map::Entry::Vacant(entry) =
                net_resolutions.entry(written)
            {
                let def = context.nettype(target, types_in_scope, 0)?;
                entry.insert(def.bind(&mut parameters, &mut resolvers)?);
            }
        }

        // The template can later select a different branch. Bind known
        // nettypes here, while imports and resolver slots are available.
        // Undefined names are checked only in the selected branch.
        let mut generated = HashMap::new();
        if let Some(template) = &module.generate_template
            && (!nettypes.is_empty()
                || bound
                    .values()
                    .any(|(_, decl)| matches!(decl, Declared::Nettype(_)))
                || scoped
                    .iter()
                    .any(|((_, decl), _)| matches!(decl, Declared::Nettype(_))))
        {
            for net in template
                .module
                .generates
                .iter()
                .flat_map(GenerateConstruct::written_blocks)
                .flat_map(|block| &block.items.digital_nets)
            {
                let Some(target) = &net.nettype else { continue };
                if net.kind != DigitalNetKind::UNBOUND_NETTYPE
                    || context.check_order(target).is_err()
                {
                    continue;
                }
                let key = target.written();
                if let Some(binding) = net_resolutions.get(key.as_str()) {
                    generated.insert(target.span, binding.clone());
                } else if let Ok(def) = context.nettype(target, types_in_scope, 0) {
                    let binding = def.bind(&mut parameters, &mut resolvers)?;
                    generated.insert(target.span, binding.clone());
                    net_resolutions.insert(key.into(), binding);
                }
            }
        }
        // A call that initializes an otherwise unused package variable can
        // update another object. Retain such calls once at the selected
        // root, even if no instance reads the destination.
        if root {
            for (name, package) in &self.packages {
                let scope = Scope::Package(name);
                for decl in &package.variables {
                    if decl.const_lifetime.is_some() {
                        continue;
                    }
                    for item in &decl.items {
                        let Some(init) = &item.init else {
                            continue;
                        };
                        let mut invokes = false;
                        crate::ast::visit_expression_while(init, &mut |expr| {
                            invokes |=
                                matches!(expr, Expression::Call(_) | Expression::SystemFunction(_));
                            !invokes
                        });
                        if invokes {
                            parameters.import(
                                scope.qualify(&item.name),
                                scope,
                                Declared::Variable(decl, item),
                            )?;
                        }
                    }
                }
            }
        }
        for (&name, &(scope, found)) in &bound {
            parameters.import(name.into(), scope, found)?;
        }
        for ((scope, found), _) in scoped {
            let name = match found {
                Declared::Parameter(p) => &p.name,
                Declared::Variable(_, item) => &item.name,
                Declared::Routine(f) => &f.name,
                _ => continue,
            };
            parameters.import(scope.qualify(name), scope, found)?;
        }
        let mut types = parameters.attach_types(types);
        if !generated.is_empty() {
            std::sync::Arc::make_mut(types.get_or_insert_with(Default::default))
                .generated_nettypes = Some(std::sync::Arc::new(generated));
        }
        // Nettype names are not data type aliases. Attach storage and
        // tracing information under a private key so variable conversion
        // cannot accidentally turn a resolved net into a variable.
        if net_resolutions
            .values()
            .any(|net| net.packed.as_ref().is_some_and(|ty| ty.record.is_some()))
        {
            let types = std::sync::Arc::make_mut(types.get_or_insert_with(Default::default));
            let mut attach = |target: &TypeRef, name: &SmolStr| {
                let Some(ty) = net_resolutions
                    .get(target.written().as_str())
                    .and_then(|n| n.packed.as_deref())
                else {
                    return;
                };
                types.attach_record(ty, name);
            };
            for decl in &module.digital_nets {
                if let Some(target) = &decl.nettype {
                    for item in &decl.items {
                        attach(target, &item.name);
                    }
                }
            }
            for port in &module.port_declarations {
                if let Some(target) = &port.nettype {
                    for name in &port.names {
                        attach(target, name);
                    }
                }
            }
        }
        Ok(BoundModule {
            types,
            wire_disciplines,
            functions: std::mem::take(&mut parameters.functions)
                .into_values()
                .collect(),
            package_variables: parameters.package_variables.take(),
            variables: std::mem::take(&mut parameters.variables),
            parameters: parameters.finish(),
            resolvers: resolvers.finish(),
            net_resolutions,
        })
    }
}

/// What binding one module left to apply to it.
struct BoundModule {
    package_variables: PackageVariables,
    types: Option<std::sync::Arc<SvTypes>>,
    wire_disciplines: std::collections::HashSet<Span>,
    functions: Vec<DigitalRoutine>,
    /// The local parameters its uses of package and unit parameters stand
    /// for.
    parameters: Vec<ParameterDecl>,
    variables: Vec<DigitalVariableDecl>,
    /// Its nettypes' resolution functions, in first-named order.
    resolvers: Vec<NettypeResolver>,
    /// Type, declaring identity and optional local resolution function slot.
    net_resolutions: BTreeMap<SmolStr, BoundNettype>,
}

impl BoundModule {
    /// Point each of `module`'s nettype nets at the resolution function its
    /// nettype names.
    fn apply_nets(&self, module: &mut Module) -> Result<(), SemanticError> {
        // A generic module keeps the original signatures in its prototype.
        if module.type_parameters.is_empty() {
            typedefs::bind_signatures(module, self.types.as_deref())?;
        }
        module
            .digital_routines
            .extend(self.functions.iter().cloned());
        if let Some(types) = &self.types {
            types.apply(module)?;
            module.sv_types = Some(types.clone());
        }
        for net in &mut module.digital_nets {
            if net
                .nettype
                .as_ref()
                .is_some_and(|target| self.wire_disciplines.contains(&target.span))
            {
                net.nettype = None;
                continue;
            }
            if let Some(target) = &net.nettype
                && let Some(bound) = self.net_resolutions.get(target.written().as_str())
            {
                if let Some(range) = &net.range {
                    return Err(error(
                        "a user-defined nettype cannot take packed dimensions".into(),
                        range.span,
                    ));
                }
                bound.apply(net, &mut module.packed_rows);
            }
        }
        for port in &mut module.port_declarations {
            if let Some(target) = &port.nettype
                && self.wire_disciplines.contains(&target.span)
            {
                port.discipline = Some(target.name.clone());
                port.nettype = None;
                continue;
            }
            if let Some(target) = &port.nettype
                && let Some(bound) = self.net_resolutions.get(target.written().as_str())
            {
                if !matches!(port.net_type, Some(PortNetType::Nettype)) {
                    return Err(error(
                        "a nettype cannot have an additional port kind".into(),
                        target.span,
                    ));
                }
                if port.direction == PortDirection::Output && !port.initializers.is_empty() {
                    return Err(error(
                        "a nettype output cannot have a variable initializer".into(),
                        port.span,
                    ));
                }
                let Some(data) = &bound.packed else { continue };
                port.net_type = Some(PortNetType::Wire(bound.kind));
                port.range = data.range.clone();
                port.signedness = data.signedness;
            }
        }
        Ok(())
    }
}

/// The resolution functions one module's nettypes name, each kept once.
///
/// Two nettypes may name one function, and so may a nettype and its
/// aliases; one entry serves them all, because the function is pure and
/// carries no state of the net it resolves.
#[derive(Default)]
struct Resolvers(Vec<NettypeResolver>);

impl Resolvers {
    /// Record `resolver`, if the nettype had one, and answer its index.
    fn add(&mut self, resolver: Option<NettypeResolver>) -> Option<u32> {
        let resolver = resolver?;
        let index = match self
            .0
            .iter()
            .position(|existing| existing.name == resolver.name)
        {
            Some(index) => index,
            None => {
                self.0.push(resolver);
                self.0.len() - 1
            }
        };
        Some(index as u32)
    }

    fn finish(self) -> Vec<NettypeResolver> {
        self.0
    }
}

/// Nettype aliases deeper than this are taken for a cycle.
const MAX_ALIAS_DEPTH: usize = 64;

/// What a module's names see while its nettypes are checked.
struct ModuleScope<'a, 'u> {
    unit: &'u Unit,
    module: &'a Module,
    declared: &'a HashMap<&'a str, u32>,
    nettypes: &'a HashMap<&'a str, &'a NettypeDecl>,
    bound: &'a BTreeMap<&'a str, (Scope<'u>, Declared<'u>)>,
}

impl ModuleScope<'_, '_> {
    /// Bind the `with` clause of a nettype the module declares itself. The
    /// function may be one of the module's own, or one a package it reads
    /// declares.
    fn module_resolver(
        &self,
        nettype: &NettypeDecl,
        data: Option<&SvPackedType>,
        types: Option<&SvTypes>,
    ) -> Result<Option<NettypeResolver>, SemanticError> {
        let Some(target) = &nettype.resolution else {
            return Ok(None);
        };
        if let Some(package) = &target.package {
            let (scope, declared) = self.unit.scoped(package, &target.name, target.span)?;
            return resolver_of(
                declared,
                target,
                &nettype.name,
                scope.qualify(&target.name),
                data,
                None,
            )
            .map(Some);
        }
        if let Some(function) = self
            .module
            .digital_routines
            .iter()
            .find(|routine| routine.name == target.name)
        {
            return resolver_of(
                Declared::Routine(function),
                target,
                &nettype.name,
                target.name.clone(),
                data,
                types,
            )
            .map(Some);
        }
        match self.bound.get(target.name.as_str()) {
            Some(&(scope, declared)) => resolver_of(
                declared,
                target,
                &nettype.name,
                scope.qualify(&target.name),
                data,
                None,
            )
            .map(Some),
            None => Err(nettype_error(
                format!(
                    "the resolution function `{}` of nettype `{}` is not declared in module \
                     `{}`, and nothing it imports declares it. Expected \
                     `{}` (IEEE 1800-2017 sections 6.6.7 and 26.3)",
                    target.written(),
                    nettype.name,
                    self.module.name,
                    resolver_signature(data)
                ),
                target.span,
            )),
        }
    }
}

/// The local parameters a module's uses of package and unit parameters
/// stand for, each rewritten into scoped names.
struct Parameters<'u> {
    unit: &'u Unit,
    parameter_types: BTreeMap<SmolStr, SvPackedType>,
    added: BTreeMap<SmolStr, ParameterDecl>,
    variables: Vec<DigitalVariableDecl>,
    package_variables: PackageVariables,
    pending_variables: BTreeSet<SmolStr>,
    bound_variables: BTreeSet<SmolStr>,
    functions: BTreeMap<SmolStr, DigitalRoutine>,
    binding_depth: usize,
    aggregate_budget: usize,
    /// The added names, each after the ones its expressions use, which is
    /// the order a parameter default may refer back in.
    order: Vec<SmolStr>,
}

impl<'u> Parameters<'u> {
    fn new(unit: &'u Unit) -> Self {
        Self {
            unit,
            parameter_types: BTreeMap::new(),
            added: BTreeMap::new(),
            variables: Vec::new(),
            package_variables: None,
            pending_variables: BTreeSet::new(),
            bound_variables: BTreeSet::new(),
            functions: BTreeMap::new(),
            binding_depth: 0,
            aggregate_budget: aggregates::MAX_FIELDS,
            order: Vec::new(),
        }
    }

    /// `parameter`, declared in `scope`, as a local parameter called `name`,
    /// with the parameters its expressions use added under their scoped
    /// names.
    fn add(
        &mut self,
        name: SmolStr,
        scope: Scope<'u>,
        parameter: &ParameterDecl,
    ) -> Result<(), SemanticError> {
        if self.added.contains_key(&name) {
            return Ok(());
        }
        let mut copy = parameter.clone();
        copy.name = name.clone();
        copy.is_given = true;
        // Reserve the name first, so a parameter that uses itself ends.
        self.added.insert(name.clone(), copy.clone());
        if let Some(target) = &mut copy.sv_type {
            self.bind_parameter_type(scope, target)?;
        }
        let mut failure = None;
        for_each_expression(&mut copy, &mut |expression| {
            if failure.is_none() {
                failure = self.bind_constant(scope, expression).err();
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        self.added.insert(name.clone(), copy);
        self.order.push(name);
        Ok(())
    }

    /// What the identifier in a parameter expression of `scope` names, as
    /// a scoped name, when it names a parameter.
    fn qualified(
        &self,
        scope: Scope<'u>,
        identifier: &Identifier,
    ) -> Result<Option<(SmolStr, Scope<'u>, &'u ParameterDecl)>, SemanticError> {
        let found = match identifier.name.split_once("::") {
            Some((package, name)) => Some(self.unit.scoped(package, name, identifier.span)?),
            None => self.unit.lookup(scope, &identifier.name, identifier.span)?,
        };
        Ok(match found {
            Some((scope, Declared::Parameter(parameter))) => {
                Some((scope.qualify(&parameter.name), scope, parameter))
            }
            _ => None,
        })
    }

    fn finish(mut self) -> Vec<ParameterDecl> {
        self.order
            .iter()
            .filter_map(|name| self.added.remove(name))
            .collect()
    }
}

/// Every expression a parameter declaration holds.
fn for_each_expression(parameter: &mut ParameterDecl, visit: &mut impl FnMut(&mut Expression)) {
    if let Some(default) = &mut parameter.default {
        visit(default);
    }
    if let Some(range) = &mut parameter.packed_range {
        visit(&mut range.msb);
        visit(&mut range.lsb);
    }
    for dimension in &mut parameter.dimensions {
        visit(&mut dimension.start);
        visit(&mut dimension.end);
    }
}

/// Apply `rename` to every identifier of a constant expression.
fn rewrite(expression: &mut Expression, rename: &mut impl FnMut(&mut Identifier)) {
    match expression {
        Expression::Identifier(identifier) => rename(identifier),
        Expression::Binary(binary) => {
            rewrite(&mut binary.left, rename);
            rewrite(&mut binary.right, rename);
        }
        Expression::Unary(unary) => rewrite(&mut unary.operand, rename),
        Expression::Conditional(conditional) => {
            rewrite(&mut conditional.condition, rename);
            rewrite(&mut conditional.then_expr, rename);
            rewrite(&mut conditional.else_expr, rename);
        }
        Expression::Call(call) => {
            for argument in &mut call.args {
                rewrite(argument, rename);
            }
        }
        Expression::SystemFunction(function) => {
            for argument in &mut function.args {
                rewrite(argument, rename);
            }
        }
        Expression::ArrayLiteral(literal) => {
            for element in &mut literal.elements {
                rewrite_element(element, rename);
            }
        }
        Expression::ArrayAccess(access) => {
            for child in access.children_mut() {
                rewrite(child, rename);
            }
        }
        _ => {}
    }
}

fn rewrite_element(element: &mut ArrayLiteralElement, rename: &mut impl FnMut(&mut Identifier)) {
    match element {
        ArrayLiteralElement::Value(value) => rewrite(value, rename),
        ArrayLiteralElement::Replication(replication) => {
            rewrite(&mut replication.count, rename);
            for element in &mut replication.elements {
                rewrite_element(element, rename);
            }
        }
    }
}

/// Each name a module declares, at the earliest byte any declaration of it
/// starts.
fn declaration_names(module: &Module) -> impl Iterator<Item = (&SmolStr, Span)> {
    module
        .ports
        .iter()
        .map(|port| (&port.name, port.span))
        .chain(module.port_declarations.iter().flat_map(|declaration| {
            declaration
                .names
                .iter()
                .map(move |name| (name, declaration.span))
        }))
        .chain(
            module
                .nets
                .iter()
                .flat_map(|net| net.names.iter().map(move |name| (name, net.span))),
        )
        .chain(
            module
                .digital_nets
                .iter()
                .flat_map(|net| net.items.iter().map(|item| (&item.name, item.span))),
        )
        .chain(
            module
                .digital_variables
                .iter()
                .flat_map(|variable| variable.items.iter().map(|item| (&item.name, item.span))),
        )
        .chain(
            module
                .variables
                .iter()
                .flat_map(|variable| variable.items.iter().map(|item| (&item.name, item.span))),
        )
        .chain(
            module
                .parameters
                .iter()
                .chain(&module.localparams)
                .map(|parameter| (&parameter.name, parameter.span)),
        )
        .chain(
            module
                .genvars
                .iter()
                .flat_map(|genvar| genvar.names.iter().map(move |name| (name, genvar.span))),
        )
        .chain(
            module
                .aliasparams
                .iter()
                .map(|alias| (&alias.alias, alias.span)),
        )
        .chain(
            module
                .functions
                .iter()
                .map(|function| (&function.name, function.span)),
        )
        .chain(
            module
                .digital_routines
                .iter()
                .map(|routine| (&routine.name, routine.span)),
        )
        .chain(
            module
                .instances
                .iter()
                .map(|instance| (&instance.name, instance.span)),
        )
        .chain(module.typedefs.iter().map(|ty| (&ty.name, ty.span)))
        .chain(
            module
                .nettypes
                .iter()
                .map(|nettype| (&nettype.name, nettype.span)),
        )
}

fn local_declarations(module: &Module) -> HashMap<&str, u32> {
    let mut declared: HashMap<&str, u32> = HashMap::new();
    for (name, span) in declaration_names(module) {
        let start = declared.entry(name.as_str()).or_insert(span.start);
        *start = (*start).min(span.start);
    }
    declared
}

fn ambiguous<'u>(
    name: &str,
    packages: impl Iterator<Item = Scope<'u>>,
    span: Span,
) -> SemanticError {
    let packages: Vec<String> = packages.map(Scope::describe).collect();
    error(
        format!(
            "`{name}` is ambiguous: the wildcard imports of {} each provide it; import it \
             explicitly from one of them (IEEE 1800-2017 section 26.3)",
            packages.join(" and ")
        ),
        span,
    )
}

fn explicit_conflict(package: &str, name: &str, scope: String, span: Span) -> SemanticError {
    error(
        format!(
            "`import {package}::{name};` and a declaration of `{name}` in {scope}: an \
             explicitly imported name may not also be declared in the importing scope (IEEE \
             1800-2017 section 26.3)"
        ),
        span,
    )
}

fn not_a_nettype(target: &TypeRef, declared: Declared<'_>) -> SemanticError {
    nettype_error(
        format!(
            "`{}` is {}, not a nettype, so it cannot type a net (IEEE 1800-2017 section 6.6.7)",
            target.written(),
            declared.describe()
        ),
        target.span,
    )
}

/// The signature section 6.6.7 gives a resolution function of a real
/// nettype, for a message about one that does not have it.
const RESOLVER_SIGNATURE: &str = "function real f(input real drivers[]);";

fn resolver_signature(data: Option<&SvPackedType>) -> &'static str {
    if data.is_some() {
        "function T f(input T drivers[]);"
    } else {
        RESOLVER_SIGNATURE
    }
}

/// IEEE 1800-2017 6.6.7. Resolve the result and element types at the
/// declaration, including functions that no instance will call.
fn resolver_of(
    declared: Declared<'_>,
    target: &TypeRef,
    nettype: &str,
    qualified: SmolStr,
    data: Option<&SvPackedType>,
    local_types: Option<&SvTypes>,
) -> Result<NettypeResolver, SemanticError> {
    let written = target.written();
    let refuse = |detail: String| {
        let signature = resolver_signature(data);
        Err(nettype_error(
            format!(
                "the resolution function `{written}` of nettype `{nettype}` {detail}. Expected \
                 `{signature}` (IEEE 1800-2017 section 6.6.7)"
            ),
            target.span,
        ))
    };
    let Declared::Routine(function) = declared else {
        return refuse(format!("is {}", declared.describe()));
    };
    let mut function = function.clone();
    typedefs::bind_signature(&mut function, local_types, &[])?;
    let result = match &function.kind {
        DigitalRoutineKind::Function(ty) => ty,
        DigitalRoutineKind::VoidFunction => return refuse("must return a value".into()),
        DigitalRoutineKind::Task => return refuse("is a task, not a function".into()),
    };
    if let Some(data) = data {
        if !crate::canonical_ir::digital_lower::matches_resolver_type(data, result) {
            return refuse("must return the net's integral type, including its state domain, signing and fixed bounds".into());
        }
    } else if result.kind != DigitalRoutineValueKind::Real || result.range.is_some() {
        return refuse("does not return a real".into());
    }
    let [argument] = function.arguments.as_slice() else {
        return refuse(format!(
            "takes {} arguments, not one",
            function.arguments.len()
        ));
    };
    if argument.direction != PortDirection::Input {
        return refuse(format!(
            "declares its argument `{}` an `{}`, not an `input`",
            argument.name,
            match argument.direction {
                PortDirection::Output => "output",
                _ => "inout",
            }
        ));
    }
    if !argument.dynamic_array {
        return refuse(format!(
            "declares its argument `{}` a single value, not the dynamic array `{}[]` of \
             the net's driver values",
            argument.name, argument.name
        ));
    }
    if let Some(data) = data {
        if !crate::canonical_ir::digital_lower::matches_resolver_type(data, &argument.ty) {
            return refuse(format!(
                "must take `{}[]` with the same element type as the net, including its state domain, signing and fixed bounds",
                argument.name
            ));
        }
    } else if argument.ty.kind != DigitalRoutineValueKind::Real || argument.ty.range.is_some() {
        return refuse(format!(
            "declares its argument `{}` an array of something other than `real`",
            argument.name
        ));
    }
    Ok(NettypeResolver {
        name: qualified,
        function,
        span: target.span,
    })
}

/// The refusal of a type name nothing declares: a Verilog-AMS discipline is
/// analog content, `wreal` is Verilog-AMS's own real net, and anything else
/// is a name to declare or import.
fn unknown_nettype(target: &TypeRef, module: Option<&str>) -> SemanticError {
    let name = target.name.as_str();
    if target.package.is_none() && (name == "ground" || is_discipline(name)) {
        return SemanticError::new(
            SemanticErrorKind::SvAnalog {
                module: module.unwrap_or_default().to_owned(),
            },
            target.span,
        );
    }
    if crate::ast::WrealResolution::from_keyword(name).is_some() {
        return nettype_error(
            format!(
                "`{name}` is a Verilog-AMS net type, which SystemVerilog does not have; declare \
                 a real nettype, `nettype real rnet;`, and nets of it, `rnet x;` (IEEE 1800-2017 \
                 section 6.6.7)"
            ),
            target.span,
        );
    }
    nettype_error(
        format!(
            "there is no nettype `{}` here: declare it, or import the package that does (IEEE \
             1800-2017 sections 6.6.7 and 26.3)",
            target.written()
        ),
        target.span,
    )
}

/// Whether `name` is one of the disciplines the standard discipline header
/// declares.
fn is_discipline(name: &str) -> bool {
    static DISCIPLINES: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    DISCIPLINES
        .get_or_init(|| {
            crate::stdlib::builtin_include_document("disciplines.vams")
                .map(|(_, text)| {
                    text.lines()
                        .filter_map(|line| line.trim().strip_prefix("discipline "))
                        .map(|rest| rest.trim_end_matches(';').trim().to_owned())
                        .collect()
                })
                .unwrap_or_default()
        })
        .contains(name)
}
