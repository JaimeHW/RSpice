//! Bind SystemVerilog type slots in the same order as value parameters.
//! Type arguments remain lexical types until the parent instance is known.
use super::*;
use crate::semantic::DigitalConstants;
use std::sync::Arc;

fn invalid(message: String, span: Span) -> SemanticError {
    SemanticError::new(SemanticErrorKind::InvalidExpression(message), span)
}

struct Formals {
    types: Vec<SvTypeParameter>,
    slots: Vec<SmolStr>,
}

impl Formals {
    fn new(module: &Module) -> Self {
        let mut slots = Vec::with_capacity(module.type_parameters.len() + module.parameters.len());
        let mut types = module.type_parameters.iter().peekable();
        let mut values = module.parameters.iter();
        for index in 0..module.parameters.len() + module.type_parameters.len() {
            if types.peek().is_some_and(|ty| ty.slot == index) {
                slots.push(types.next().unwrap().name.clone());
            } else if let Some(p) = values.next() {
                slots.push(p.name.clone());
            }
        }
        Self {
            types: module.type_parameters.clone(),
            slots,
        }
    }

    fn bind(&self, instance: &mut ModuleInstance) -> Result<(), SemanticError> {
        let mut supplied = BTreeSet::new();
        for (index, mut arg) in std::mem::take(&mut instance.parameters)
            .into_iter()
            .enumerate()
        {
            let name = arg
                .name
                .take()
                .or_else(|| self.slots.get(index).cloned())
                .ok_or_else(|| {
                    invalid(
                        format!("too many parameter arguments for `{}`", instance.module),
                        arg.span,
                    )
                })?;
            if !supplied.insert(name.clone()) {
                return Err(invalid(
                    format!("duplicate override of parameter `{name}`"),
                    arg.span,
                ));
            }
            if !self.types.iter().any(|p| p.name == name) {
                reject_type(&arg)?;
                arg.name = Some(name);
                instance.parameters.push(arg);
                continue;
            }
            let named = |path: SmolStr, span| {
                let (package, name) = path
                    .split_once("::")
                    .map_or((None, path.clone()), |(p, n)| (Some(p.into()), n.into()));
                TypeRef {
                    package,
                    name,
                    span,
                }
            };
            let ty = match (arg.data_type, arg.value) {
                (Some(actual), _) => *actual,
                (_, Expression::NullArgument(_)) => continue,
                (_, Expression::Identifier(id)) => SvTypeSpec::Alias(named(id.name, id.span)),
                // Only a type formal makes T[N:0] a packed type instead of
                // a part-select on a value argument.
                (_, Expression::Digital(DigitalExpr::PartSelect(s))) => SvTypeSpec::PackedAlias(
                    named(s.name, s.span),
                    vec![VectorRange {
                        msb: *s.msb,
                        lsb: *s.lsb,
                        span: s.span,
                    }],
                ),
                _ => {
                    return Err(invalid(
                        format!("parameter `{name}` requires a data type"),
                        arg.span,
                    ));
                }
            };
            instance.type_arguments.push((name, ty));
        }
        // Named arguments in a different order select the same specialization.
        instance
            .type_arguments
            .sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(())
    }
}

fn reject_type(arg: &ParameterOverride) -> Result<(), SemanticError> {
    if arg.data_type.is_some() {
        return Err(invalid(
            "a value parameter cannot accept a data type".into(),
            arg.span,
        ));
    }
    Ok(())
}

type Index = HashMap<SmolStr, Formals>;

pub(super) fn partition(source: &mut SourceFile) -> Result<(), SemanticError> {
    let mut index = Index::new();
    for item in &source.items {
        if let Item::Module(m) = item
            && !m.type_parameters.is_empty()
        {
            index.insert(m.name.clone(), Formals::new(m));
        }
    }
    for item in &mut source.items {
        if let Item::Module(module) | Item::ConnectModule(module) = item {
            partition_module(module, &index)?;
        }
    }
    Ok(())
}

fn partition_module(module: &mut Module, index: &Index) -> Result<(), SemanticError> {
    for instance in &mut module.instances {
        if let Some(formals) = index.get(&instance.module) {
            formals.bind(instance)?;
        } else {
            for param in &instance.parameters {
                reject_type(param)?;
            }
        }
    }
    if let Some(template) = &mut module.generate_template {
        partition_module(&mut template.module, index)?;
    }
    partition_generates(&mut module.generates, index)
}

fn partition_generates(
    constructs: &mut [GenerateConstruct],
    index: &Index,
) -> Result<(), SemanticError> {
    let block = |block: &mut GenerateBlock| {
        partition_module(&mut block.items, index)?;
        partition_generates(&mut block.nested, index)
    };
    for construct in constructs {
        match construct {
            GenerateConstruct::Loop(g) => block(&mut g.body)?,
            GenerateConstruct::Conditional(g) => {
                block(&mut g.then_block)?;
                if let Some(other) = &mut g.else_block {
                    block(other)?;
                }
            }
            GenerateConstruct::Case(g) => {
                for arm in &mut g.items {
                    block(&mut arm.block)?;
                }
                if let Some(default) = &mut g.default {
                    block(default)?;
                }
            }
            GenerateConstruct::Block(b) => block(b)?,
        }
    }
    Ok(())
}

pub(crate) fn require_root_defaults(
    source: &SourceFile,
    selected: Option<&str>,
) -> Result<(), SemanticError> {
    let mut modules = source.items.iter().filter_map(|item| match item {
        Item::Module(module) if !module.is_interface || selected.is_some() => Some(module),
        _ => None,
    });
    let root = match selected {
        Some(name) => modules.find(|module| module.name == name),
        None => {
            let first = modules.next();
            if modules.next().is_some() {
                return Ok(());
            }
            first
        }
    };
    if let Some(module) = root
        && module.is_interface
    {
        return Err(invalid(
            format!("interface `{}` requires a containing module", module.name),
            module.span,
        ));
    }
    if let Some(module) = root
        && let Some(ty) = module.type_parameters.iter().find(|p| p.required)
    {
        return Err(invalid(
            format!(
                "selected module `{}` needs a type for parameter `{}`",
                module.name, ty.name
            ),
            ty.span,
        ));
    }
    Ok(())
}

pub(super) fn apply(module: &mut Module, types: Arc<SvTypes>) -> Result<(), SemanticError> {
    super::typedefs::bind_signatures(module, Some(&types))?;
    types.apply(module)?;
    if let Some(template) = &mut module.generate_template {
        super::typedefs::bind_signatures(&mut template.module, Some(&types))?;
        types.apply(&mut template.module)?;
        template.module.sv_types = Some(types.clone());
    }
    module.sv_types = Some(types);
    preserve_shape(module);
    Ok(())
}

pub(super) fn preserve_shape(module: &mut Module) {
    // A named type can introduce packed axes after parsing. Preserve the
    // authored shape for indexing and queries, as for an explicit packed
    // declaration. No new process IDs are needed without generate items.
    if module.generate_template.is_none()
        && module.has_packed_targets()
        && (!module.parameters.is_empty()
            || !module.type_parameters.is_empty()
            || module.packed_rows.values().any(|inner| !inner.is_empty()))
    {
        module.generate_template = Some(Box::new(GenerateTemplate {
            defparams: Vec::new(),
            module: module.clone(),
            next_process_id: 0,
        }));
    }
}

/// A closed type has no expressions that can bind to the callee's names.
/// All ranges and nested member types refer to the caller's specialization.
pub(crate) struct Bindings {
    types: BTreeMap<SmolStr, SvPackedType>,
    labels: SvEnumValues,
}

struct Closing<'a> {
    parent: &'a Module,
    constants: &'a DigitalConstants,
    local_labels: Option<SvEnumValues>,
    remaining: usize,
}

impl Closing<'_> {
    fn bound(&self, expr: &Expression) -> Result<i64, SemanticError> {
        match crate::canonical_ir::digital_lower::elaboration_constant(
            expr,
            self.constants,
            self.parent.time_scale,
        ) {
            Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) => Ok(value),
            _ => Err(invalid(
                "type argument requires constant integer bounds in the caller".into(),
                expr.span(),
            )),
        }
    }

    fn close(
        &mut self,
        spec: &SvTypeSpec,
        key: &mut String,
        labels: &mut SvEnumValues,
        depth: usize,
        span: Span,
    ) -> Result<SvPackedType, SemanticError> {
        use std::fmt::Write;
        if depth >= 32 || self.remaining == 0 {
            return Err(invalid(
                "type argument exceeds the packed aggregate limit".into(),
                span,
            ));
        }
        self.remaining -= 1;
        let mut ty = spec.resolve(self.parent.sv_types.as_deref(), |target| {
            invalid(
                format!("unknown type argument `{}`", target.written()),
                target.span,
            )
        })?;
        // Include the signed selection depth as well as both endpoints of
        // every dimension. Equal widths can have different query and read results.
        if let Some(depth) = ty.signed_element {
            write!(key, "signed[{depth}]").unwrap();
        }
        write!(key, "{:?}/{:?}", ty.integral, ty.signedness).unwrap();
        // An unpacked record's range describes only its private storage.
        // Its declaration fixes member types, offsets and state conversions.
        if let Some(record) = &ty.record {
            write!(key, "{:?}", record.kind).unwrap();
        }
        if let Some(data) = &mut ty.aggregate {
            let group = Arc::make_mut(data);
            key.push(if group.union { 'u' } else { 's' });
            key.push('{');
            let mut bits = true;
            for field in &mut group.fields {
                write!(key, "{}:{}", field.name.len(), field.name).unwrap();
                for range in &mut field.packed {
                    let left = self.bound(&range.msb)?;
                    let right = self.bound(&range.lsb)?;
                    write!(key, "[{left}:{right}]").unwrap();
                    range.msb = super::aggregates::number(left, range.msb.span());
                    range.lsb = super::aggregates::number(right, range.lsb.span());
                }
                let closed = self.close(&field.ty, key, labels, depth + 1, field.span)?;
                bits &= closed.integral.is_two_state();
                field.ty = SvTypeSpec::Integral(Box::new(closed));
            }
            ty.integral = if bits {
                SvIntegralType::Bit
            } else {
                SvIntegralType::Logic
            };
            ty.range = None;
            key.push('}');
        } else {
            // Include every bound in specialization identity, even for
            // different shapes with the same total bit count.
            let mut width = 1_u64;
            for range in ty.range.iter_mut().chain(&mut ty.inner) {
                let left = self.bound(&range.msb)?;
                let right = self.bound(&range.lsb)?;
                width = width.saturating_mul(left.abs_diff(right).saturating_add(1));
                if width > u64::from(crate::semantic::MAX_DIGITAL_VECTOR_WIDTH) {
                    return Err(invalid(
                        "type argument exceeds the vector width limit".into(),
                        range.span,
                    ));
                }
                write!(key, "[{left}:{right}]").unwrap();
                range.msb = super::aggregates::number(left, range.msb.span());
                range.lsb = super::aggregates::number(right, range.lsb.span());
            }
        }
        // Resolve array type arguments in the caller and distinguish
        // equal element counts with different ranges in the cache.
        let mut count = 1_u64;
        for axis in &mut ty.unpacked {
            let (left, right) =
                super::typedefs::array_bounds(axis, &mut count, |expr| self.bound(expr))?;
            write!(key, "a[{left}:{right}]").unwrap();
            axis.by_size = false;
            axis.start = super::aggregates::number(left, axis.start.span());
            axis.end = super::aggregates::number(right, axis.end.span());
        }
        if let Some(enumeration) = &ty.enumeration {
            let origin = enumeration.span;
            write!(key, "enum{origin:?}").unwrap();
            if let std::collections::hash_map::Entry::Vacant(entry) = labels.entry(origin) {
                let imported = self
                    .parent
                    .sv_types
                    .as_ref()
                    .and_then(|t| t.imported_enums.get(&origin));
                if imported.is_none() && self.local_labels.is_none() {
                    self.local_labels = Some(crate::canonical_ir::digital_lower::validate_enums(
                        self.parent,
                    )?);
                }
                let values = imported
                    .or_else(|| self.local_labels.as_ref()?.get(&origin))
                    .ok_or_else(|| invalid("cannot resolve enum argument labels".into(), span))?;
                for label in values {
                    write!(key, "/{}", label.bits).unwrap();
                }
                entry.insert(values.clone());
            }
        }
        key.push(';');
        Ok(ty)
    }
}

/// A generate template can contain a use that never becomes an instance.
/// Only a selected instance needs to supply every required type parameter.
pub(crate) fn require_actuals(
    instance: &ModuleInstance,
    child: &Module,
) -> Result<(), SemanticError> {
    for formal in &child.type_parameters {
        if formal.required
            && instance
                .type_arguments
                .binary_search_by(|(name, _)| name.cmp(&formal.name))
                .is_err()
        {
            return Err(invalid(
                format!(
                    "instance `{}` needs a type for parameter `{}`",
                    instance.name, formal.name
                ),
                instance.span,
            ));
        }
    }
    Ok(())
}

pub(crate) fn close(
    instance: &ModuleInstance,
    parent: Option<&Module>,
    constants: &DigitalConstants,
    child: &Module,
    key: &mut Vec<(usize, String)>,
) -> Result<Option<Bindings>, SemanticError> {
    require_actuals(instance, child)?;
    if instance.type_arguments.is_empty() {
        return Ok(None);
    }
    let parent = parent
        .ok_or_else(|| invalid("type arguments need a parent module".into(), instance.span))?;
    let mut context = Closing {
        parent,
        constants,
        local_labels: None,
        remaining: super::aggregates::MAX_FIELDS,
    };
    let mut closed = Bindings {
        types: BTreeMap::new(),
        labels: SvEnumValues::default(),
    };
    for (name, actual) in &instance.type_arguments {
        let formal = child
            .type_parameters
            .iter()
            .find(|formal| formal.name == *name)
            .ok_or_else(|| invalid(format!("unknown type parameter `{name}`"), instance.span))?;
        let mut identity = String::new();
        let ty = context.close(actual, &mut identity, &mut closed.labels, 0, instance.span)?;
        // Disjoint from ordinary value indices. The key describes type
        // identity, never a particular instance path or argument order.
        key.push((child.parameters.len() + formal.slot, identity));
        closed.types.insert(name.clone(), ty);
    }
    Ok(Some(closed))
}

/// An override needs the instantiated parameter type before its value can
/// be folded in the caller. When no value argument consumes a type, defer
/// cloning until a specialization actually misses the cache.
pub(crate) fn pattern_target<'a>(
    source: &Module,
    types: &mut Option<Bindings>,
    mut values: impl Iterator<Item = &'a Expression>,
) -> Result<Option<Module>, SemanticError> {
    if types.is_none() {
        return Ok(None);
    }
    let typed_parameter = source.type_template.as_ref().is_some_and(|template| {
        template
            .parameters
            .iter()
            .any(|parameter| parameter.sv_type.is_some())
    });
    if values.any(|value| typed_parameter || crate::parser::assignment_pattern(value)) {
        return instantiate(source, types.take()).map(Some);
    }
    Ok(None)
}

pub(crate) fn instantiate(
    source: &Module,
    bindings: Option<Bindings>,
) -> Result<Module, SemanticError> {
    let Some(bindings) = bindings else {
        return Ok(source.clone());
    };
    let prototype = source
        .type_template
        .as_ref()
        .ok_or_else(|| invalid("missing generic module template".into(), source.span))?;
    let mut module = (**prototype).clone();
    module.type_template = Some(prototype.clone());
    module.reference_sources = source.reference_sources.clone();
    module.reference_context = source.reference_context.clone();
    // The prototype still carries the named type and unconverted default.
    // A previously lowered default may already have truncated it to one bit.
    for (parameter, current) in module.parameters.iter_mut().zip(&source.parameters) {
        if current.is_given {
            parameter.default = current.default.clone();
            parameter.is_given = true;
        }
    }
    let mut types = source
        .sv_types
        .as_deref()
        .cloned()
        .ok_or_else(|| invalid("missing generic module types".into(), source.span))?;
    if !bindings.labels.is_empty() {
        Arc::make_mut(&mut types.imported_enums).extend(bindings.labels);
    }
    // Rebuild dependent aliases and member layouts in declaration order.
    // A later U=T must pick up the overridden T, even at equal bit width.
    for decl in &module.typedefs {
        let mut ty = if let Some(data) = bindings.types.get(&decl.name) {
            data.clone()
        } else {
            decl.data.resolve(Some(&types), |target| {
                invalid(format!("unknown type `{}`", target.written()), target.span)
            })?
        };
        ty.set_array_dimensions(decl.dimensions.clone())?;
        types.resolve_local_fields(&mut ty)?;
        types.aliases.insert(decl.name.clone(), ty);
    }
    apply(&mut module, Arc::new(types))?;
    Ok(module)
}

/// Value overrides must be in place before committing parameter-dependent
/// packed bounds and before expanding the generate template.
pub(crate) fn expand(module: &mut Module) -> crate::error::CompileResult<()> {
    if module.generate_template.is_none() && module.type_template.is_some() {
        super::aggregates::specialize(module)?;
    }
    crate::parser::expand_specialized_generates(module)
}

/// Only the signature is needed while selecting a nested branch. The actual
/// declaration is checked against its lexical typedefs after expansion.
pub(crate) fn query_function(
    routine: &DigitalRoutine,
    types: Option<&SvTypes>,
) -> Option<DigitalRoutine> {
    if !routine.is_function() {
        return None;
    }
    let mut function = routine.clone();
    function.typed = None;
    super::typedefs::bind_signature(&mut function, types, &[]).ok()?;
    Some(function)
}

/// Generated declarations acquire their hierarchical names during expansion.
pub(crate) fn generated_objects(module: &mut Module) -> crate::error::CompileResult<()> {
    for function in &mut module.digital_routines {
        if function.generated_path.is_some() {
            super::typedefs::bind_signature(
                function,
                module.sv_types.as_deref(),
                &module.typedefs,
            )?;
        }
    }
    // Resolved nettypes carry their data range on the declaration. Only
    // record members need an entry for each new hierarchical object.
    let bindings = module
        .sv_types
        .as_deref()
        .and_then(|t| t.generated_nettypes.as_deref());
    if !module.digital_nets.iter().any(|net| {
        let Some(target) = &net.nettype else {
            return false;
        };
        !net.kind.bound_nettype()
            || bindings
                .and_then(|map| map.get(&target.span))
                .and_then(|ty| ty.packed.as_deref())
                .is_some_and(|data| data.record.is_some())
    }) {
        return Ok(());
    }
    let mut types = module.sv_types.take().unwrap_or_default();
    Arc::make_mut(&mut types).register_objects(module, true)?;
    types.apply(module)?;
    module.sv_types = Some(types);
    crate::parser::flatten_typed_objects(module)?;
    Ok(())
}
