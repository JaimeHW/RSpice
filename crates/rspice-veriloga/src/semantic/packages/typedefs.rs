//! Resolve aliases in their declaring scope, before deciding which objects
//! are ordinary nets or variables. Nettypes keep their separate resolver path.
use super::*;
use std::sync::Arc;

fn duplicate(name: &str, prior: Span, span: Span) -> SemanticError {
    error(
        format!(
            "duplicate declaration of `{name}` (first declaration at byte {})",
            prior.start
        ),
        span,
    )
}

pub(super) fn check_module_types(module: &Module) -> Result<(), SemanticError> {
    if module.typedefs.is_empty() {
        return Ok(());
    }
    let mut names = HashMap::new();
    for decl in &module.typedefs {
        if let Some(first) = names.insert(&decl.name, decl.span) {
            return Err(duplicate(&decl.name, first, decl.span));
        }
    }
    for (name, span) in declaration_names(module) {
        if let Some(&first) = names.get(name)
            && first != span
        {
            return Err(duplicate(name, first, span));
        }
    }
    Ok(())
}

fn missing(target: &TypeRef) -> SemanticError {
    error(
        format!("`{}` does not name a visible data type", target.written()),
        target.span,
    )
}

impl Unit {
    pub(super) fn check_types(
        &self,
        scope: Scope<'_>,
        d: &Declarations,
        labels: &mut SvEnumValues,
    ) -> Result<(), SemanticError> {
        let mut names = HashMap::new();
        for (name, span) in d
            .typedefs
            .iter()
            .map(|x| (&x.name, x.span))
            .chain(d.nettypes.iter().map(|x| (&x.name, x.span)))
            .chain(d.parameters.iter().map(|x| (&x.name, x.span)))
            .chain(
                d.constants
                    .iter()
                    .flat_map(|decl| &decl.items)
                    .map(|item| (&item.name, item.span)),
            )
            .chain(d.functions.iter().map(|x| (&x.name, x.span)))
        {
            if let Some(prior) = names.insert(name, span) {
                return Err(duplicate(name, prior, span));
            }
        }
        for decl in &d.typedefs {
            self.walk_type(scope, decl, |_, _| Ok(()))?;
        }
        // Invalid layouts must also be diagnosed in unused packages.
        let check_layout = |decl: &SvTypedef| {
            !decl.dimensions.is_empty()
                || matches!(&decl.data, SvTypeSpec::PackedAlias(..))
                || matches!(&decl.data,
                SvTypeSpec::Integral(ty) if ty.aggregate.is_some() || !ty.inner.is_empty())
        };
        if d.typedefs.iter().any(check_layout) || d.parameters.iter().any(|p| p.sv_type.is_some()) {
            let mut params = Parameters::new(self);
            for ty in &d.typedefs {
                if check_layout(ty) {
                    let data = params.import_type(scope, ty)?;
                    params.parameter_types.insert(scope.qualify(&ty.name), data);
                }
            }
            for p in d.parameters.iter().filter(|p| p.sv_type.is_some()) {
                params.add(scope.qualify(&p.name), scope, p)?;
            }
            let mut module = Module::new("$record", d.span.unwrap_or_else(Span::dummy));
            module.language = SourceLanguage::SystemVerilog;
            module.sv_types = params.attach_types(None);
            module.digital_routines = std::mem::take(&mut params.functions)
                .into_values()
                .collect();
            module.localparams = params.finish();
            let count = module.localparams.len();
            crate::parser::mark_imported_parameters(&mut module, count);
            if !module.packed_rows.is_empty() {
                crate::parser::flatten_typed_objects(&mut module)
                    .map_err(|e| error(e.to_string(), e.span))?;
            }
            aggregates::specialize(&mut module)?;
        }
        if d.typedefs.iter().any(|decl| decl.enumeration().is_some()) {
            // Package constants are checked even if the importing module
            // uses only a subset of the enumeration (or no member at all).
            let mut parameters = Parameters::new(self);
            for decl in &d.typedefs {
                if let Some(enumeration) = decl.enumeration() {
                    for member in &enumeration.members {
                        if let Some(Declared::Parameter(value)) = d.own(&member.name) {
                            parameters.add(member.name.clone(), scope, value)?;
                        }
                    }
                }
            }
            let mut module = Module::new("$enum", d.span.unwrap_or(d.typedefs[0].span));
            module.language = SourceLanguage::SystemVerilog;
            module.typedefs = d.typedefs.clone();
            module.localparams = parameters.finish();
            module.digital_routines = d.functions.clone();
            labels.extend(crate::canonical_ir::digital_lower::validate_enums(&module)?);
        }
        Ok(())
    }

    /// A package using an imported alias keeps that alias's declaring scope.
    pub(super) fn type_source<'a>(
        &'a self,
        scope: Scope<'a>,
        decl: &'a SvTypedef,
    ) -> Result<(Scope<'a>, &'a SvPackedType), SemanticError> {
        self.walk_type(scope, decl, |_, alias| {
            if let Some(dim) = alias.dimensions.first() {
                return Err(error(
                    "this declaration needs a non-array element type".into(),
                    dim.span,
                ));
            }
            if let SvTypeSpec::PackedAlias(_, axes) = &alias.data
                && let Some(range) = axes.first()
            {
                return Err(error(
                    "this declaration needs a flat integral type".into(),
                    range.span,
                ));
            }
            Ok(())
        })
    }

    /// Keep the scope of each size expression, even in a chain of
    /// typedefs in different packages. Visit outermost dimensions first.
    pub(super) fn walk_type<'a>(
        &'a self,
        mut scope: Scope<'a>,
        mut decl: &'a SvTypedef,
        mut visit: impl FnMut(Scope<'a>, &SvTypedef) -> Result<(), SemanticError>,
    ) -> Result<(Scope<'a>, &'a SvPackedType), SemanticError> {
        let mut packed = false;
        for _ in 0..=MAX_ALIAS_DEPTH {
            if packed && !decl.dimensions.is_empty() {
                return Err(error(
                    "a packed array cannot contain an unpacked element".into(),
                    decl.span,
                ));
            }
            visit(scope, decl)?;
            packed |= matches!(&decl.data, SvTypeSpec::PackedAlias(..));
            match &decl.data {
                SvTypeSpec::Integral(data) => return Ok((scope, data)),
                SvTypeSpec::Alias(target) | SvTypeSpec::PackedAlias(target, _) => {
                    let found = match &target.package {
                        Some(p) => Some(self.scoped(p, &target.name, target.span)?),
                        None => self.lookup(scope, &target.name, target.span)?,
                    };
                    let Some((next, Declared::Typedef(alias))) = found else {
                        return Err(missing(target));
                    };
                    if next == scope && alias.span.start >= decl.span.start {
                        return Err(error(
                            format!("typedef `{}` must be declared before use", alias.name),
                            target.span,
                        ));
                    }
                    scope = next;
                    decl = alias;
                }
            }
        }
        Err(error(
            format!("cyclic or excessive typedef chain at `{}`", decl.name),
            decl.span,
        ))
    }
}

impl<'u> Parameters<'u> {
    pub(super) fn import_type(
        &mut self,
        scope: Scope<'u>,
        alias: &'u SvTypedef,
    ) -> Result<SvPackedType, SemanticError> {
        let mut dimensions = Vec::new();
        let mut packed = Vec::new();
        let (scope, ty) = self.unit.walk_type(scope, alias, |owner, decl| {
            for dim in &decl.dimensions {
                let mut dim = dim.clone();
                self.bind_constant(owner, &mut dim.start)?;
                self.bind_constant(owner, &mut dim.end)?;
                dimensions.push(dim);
            }
            self.import_axes(owner, decl, &mut packed)
        })?;
        let mut data = self.import_packed(scope, ty.clone())?;
        data.prepend_axes(packed)?;
        data.set_array_dimensions(dimensions)?;
        Ok(data)
    }

    pub(super) fn import_axes(
        &mut self,
        owner: Scope<'u>,
        decl: &SvTypedef,
        axes: &mut Vec<VectorRange>,
    ) -> Result<(), SemanticError> {
        if let SvTypeSpec::PackedAlias(_, packed) = &decl.data {
            for mut axis in packed.iter().cloned() {
                self.bind_constant(owner, &mut axis.msb)?;
                self.bind_constant(owner, &mut axis.lsb)?;
                axes.push(axis);
            }
        }
        Ok(())
    }

    pub(super) fn import_packed(
        &mut self,
        scope: Scope<'u>,
        mut data: SvPackedType,
    ) -> Result<SvPackedType, SemanticError> {
        self.bind_fields(scope, &mut data, 0)?;
        for range in data.range.iter_mut().chain(&mut data.inner) {
            for expr in [&mut range.msb, &mut range.lsb] {
                let mut result = Ok(());
                rewrite(expr, &mut |id| {
                    if result.is_err() {
                        return;
                    }
                    result = (|| {
                        let Some((qualified, declaring, parameter)) = self.qualified(scope, id)?
                        else {
                            return Err(error(
                                format!(
                                    "unknown size constant `{}` in {}",
                                    id.name,
                                    scope.describe()
                                ),
                                id.span,
                            ));
                        };
                        self.add(qualified.clone(), declaring, parameter)?;
                        id.name = qualified;
                        Ok(())
                    })();
                });
                result?;
            }
        }
        Ok(data)
    }
}

impl<'u> ModuleScope<'_, 'u> {
    pub(super) fn bind_types(
        &self,
        parameters: &mut Parameters<'u>,
        scoped: &[((Scope<'u>, Declared<'u>), Span)],
    ) -> Result<Option<Arc<SvTypes>>, SemanticError> {
        let mut types = SvTypes::default();
        let mut member = |scope, found, name: SmolStr| {
            if let Declared::Parameter(parameter) = found
                && let Some(enumeration) = self
                    .unit
                    .declarations(scope)
                    .typedefs
                    .iter()
                    .filter_map(SvTypedef::enumeration)
                    .find(|e| e.members.iter().any(|m| m.name == parameter.name))
            {
                types.enumerators.insert(name, enumeration.span);
            }
        };
        for (&name, &(scope, found)) in self.bound {
            member(scope, found, name.into());
            if let Declared::Typedef(ty) = found {
                types
                    .aliases
                    .insert(name.into(), parameters.import_type(scope, ty)?);
            }
        }
        for &((scope, found), _) in scoped {
            if let Declared::Parameter(parameter) = found {
                member(scope, found, scope.qualify(&parameter.name));
            }
            if let Declared::Typedef(ty) = found {
                let name = scope.qualify(&ty.name);
                if let std::collections::btree_map::Entry::Vacant(entry) = types.aliases.entry(name)
                {
                    entry.insert(parameters.import_type(scope, ty)?);
                }
            }
        }
        // Resolve local aliases in declaration order, including local
        // aliases of imported aliases. Keep parameter-dependent bounds.
        for decl in &self.module.typedefs {
            if let Some(enumeration) = decl.enumeration() {
                for item in &enumeration.members {
                    if let Some(first) = types
                        .enumerators
                        .insert(item.name.clone(), enumeration.span)
                    {
                        return Err(duplicate(&item.name, first, item.span));
                    }
                }
            }
            let mut data = decl.data.resolve(Some(&types), missing)?;
            data.set_array_dimensions(decl.dimensions.clone())?;
            types.resolve_local_fields(&mut data)?;
            types.aliases.insert(decl.name.clone(), data);
        }
        if types.aliases.is_empty() && types.enumerators.is_empty() {
            return Ok(None);
        }
        for port in &self.module.port_declarations {
            if let Some(target) = &port.nettype {
                let name: SmolStr = target.written().into();
                if types.aliases.contains_key(&name) {
                    for port_name in &port.names {
                        types.objects.insert(port_name.clone(), name.clone());
                    }
                }
            }
        }
        types.register_objects(self.module, false)?;
        // Importing a type alone must retain even its unreferenced labels.
        types.imported_enums = self.unit.enum_values.clone();
        Ok(Some(Arc::new(types)))
    }
}

impl SvTypes {
    // Generic defaults can be replaced at every use. Only the active type
    // argument determines whether the built-in net has a legal data type.
    pub(crate) fn check_net_types(&self, module: &Module) -> Result<(), SemanticError> {
        for (name, span) in &self.explicit_net_types {
            if self
                .aliases
                .get(name)
                .is_some_and(|data| data.integral.is_two_state() || data.record.is_some())
            {
                return Err(error(
                    format!(
                        "a built-in net requires a four-state integral data type, found `{name}`"
                    ),
                    *span,
                ));
            }
        }
        for port in &module.port_declarations {
            if port.direction == PortDirection::Inout
                && port.nettype.is_none()
                && let Some(name) = port.names.first()
                && let Some(ty) = self.objects.get(name)
                && self
                    .aliases
                    .get(ty)
                    .is_some_and(|data| data.integral.is_two_state())
            {
                return Err(error(
                    format!("inout port requires a four-state net, found `{ty}`"),
                    port.span,
                ));
            }
        }
        Ok(())
    }

    pub(super) fn register_objects(
        &mut self,
        module: &Module,
        generated: bool,
    ) -> Result<(), SemanticError> {
        let nettypes = self.generated_nettypes.clone();
        for net in &module.digital_nets {
            let Some(target) = &net.nettype else { continue };
            if net.kind.bound_nettype() {
                if let Some(ty) = nettypes
                    .as_deref()
                    .and_then(|table| table.get(&target.span))
                    .and_then(|bound| bound.packed.as_deref())
                {
                    for item in &net.items {
                        self.attach_record(ty, &item.name);
                    }
                }
                continue;
            }
            let name: SmolStr = target.written().into();
            if !self.aliases.contains_key(&name) {
                if generated {
                    return Err(missing(target));
                }
                continue;
            }
            if let Some(decl) = module.typedefs.iter().find(|ty| ty.name == name)
                && target.span.start < decl.span.start
            {
                return Err(error(
                    format!("typedef `{name}` must be declared before use"),
                    target.span,
                ));
            }
            if net.kind != DigitalNetKind::UNBOUND_NETTYPE {
                self.explicit_net_types.push((name.clone(), target.span));
            }
            for item in &net.items {
                let data = &self.aliases[&name];
                let rank = item.dimensions.len() + data.unpacked.len();
                if rank != 0 && data.enumeration.is_some() {
                    self.enum_ranks.insert(item.name.clone(), rank);
                }
                self.objects.insert(item.name.clone(), name.clone());
            }
        }
        Ok(())
    }

    pub(super) fn apply(&self, module: &mut Module) -> Result<(), SemanticError> {
        // Check the actual type on every specialization, before flattening.
        for net in &module.digital_nets {
            if let (Some(range), Some(target)) = (&net.range, &net.nettype)
                && let Some(data) = self.aliases.get(target.written().as_str())
                && !data.is_plain_integral()
                && !(data.aggregate.is_some()
                    && data.unpacked.is_empty()
                    && net.items.iter().all(|item| {
                        item.dimensions.is_empty()
                            && module.packed_rows.get(&item.name).is_none_or(Vec::is_empty)
                    }))
            {
                return Err(error(
                    "additional packed dimensions require a plain integral element type or one packed struct axis".into(),
                    range.span,
                ));
            }
        }
        let mut wires = BTreeSet::new();
        for port in &mut module.port_declarations {
            let Some(target) = &port.nettype else {
                continue;
            };
            let Some(data) = self.aliases.get(target.written().as_str()) else {
                continue;
            };
            let prefixed = port.range.is_some();
            let integral = data.storage_type(prefixed);
            let variable = match port.net_type {
                Some(PortNetType::Variable(_)) => true,
                Some(PortNetType::Wire(_)) => false,
                _ => {
                    port.direction == PortDirection::Output
                        || (port.direction == PortDirection::Input && data.integral.is_two_state())
                }
            };
            port.net_type = Some(if variable {
                PortNetType::Variable(integral)
            } else {
                wires.extend(port.names.iter().cloned());
                match port.net_type {
                    Some(kind @ PortNetType::Wire(_)) => kind,
                    _ => PortNetType::Wire(DigitalNetKind::Wire),
                }
            });
            port.nettype = None;
            if !prefixed {
                port.range = data.range.clone();
                port.signedness = data.signedness;
            }
        }
        module.digital_nets.retain_mut(|net| {
            let Some(target) = &net.nettype else {
                return true;
            };
            let Some(data) = self.aliases.get(target.written().as_str()) else {
                return true;
            };
            if !data.unpacked.is_empty() {
                for item in &mut net.items {
                    item.dimensions.extend_from_slice(&data.unpacked);
                }
            }
            // An unresolved named declaration may have a pending vector
            // pattern. Records and aggregates have their own pattern layout.
            if (data.aggregate.is_some() || data.record.is_some() || data.enumeration.is_some())
                && let Some(first) = net.items.first()
            {
                module.packed_rows.remove(&first.name);
            }
            // Dimensions written on the object precede all axes of its
            // element type. Preserve declaration order through generate.
            let prefixed = net.range.is_some();
            if data.aggregate.is_some() {
                // The element width depends on every field. Leave only
                // the outer axis here until member layout is complete.
                if !prefixed {
                    net.signedness = data.signedness;
                }
            } else if prefixed {
                for item in &net.items {
                    module
                        .packed_rows
                        .entry(item.name.clone())
                        .or_default()
                        .extend(data.range.iter().chain(&data.inner).cloned());
                }
            } else {
                net.range = data.range.clone();
                net.signedness = data.signedness;
                if !data.inner.is_empty() || data.signed_element.is_some() {
                    for item in &net.items {
                        module
                            .packed_rows
                            .insert(item.name.clone(), data.inner.clone());
                    }
                }
            }
            let explicit = net.kind != DigitalNetKind::UNBOUND_NETTYPE;
            if explicit
                || net
                    .items
                    .first()
                    .is_some_and(|item| wires.contains(&item.name))
            {
                if !explicit {
                    net.kind = DigitalNetKind::Wire;
                }
                net.nettype = None;
                true
            } else {
                module.digital_variables.push(DigitalVariableDecl {
                    local_packed: None,
                    const_lifetime: None,
                    kind: DigitalVariableKind::Integral(data.storage_type(prefixed)),
                    signedness: net.signedness,
                    range: net.range.take(),
                    items: std::mem::take(&mut net.items),
                    span: net.span,
                });
                false
            }
        });
        Ok(())
    }
}

/// Validate each named dimension before materializing any element. Use the
/// same limits in declarations and in type arguments closed in their caller.
pub(super) fn array_bounds(
    dim: &ArrayDimension,
    count: &mut u64,
    bound: impl Fn(&Expression) -> Result<i64, SemanticError>,
) -> Result<(i64, i64), SemanticError> {
    let end = bound(&dim.end)?;
    let (left, right) = if dim.by_size {
        ArrayDimension::size_bounds(end).ok_or_else(|| {
            error(
                "an unpacked typedef size must be a positive integer".into(),
                dim.span,
            )
        })?
    } else {
        (bound(&dim.start)?, end)
    };
    *count = count.saturating_mul(left.abs_diff(right).saturating_add(1));
    if *count > crate::semantic::max_array_elements().min(u32::MAX as usize) as u64 {
        return Err(error(
            "typedef exceeds the array element limit".into(),
            dim.span,
        ));
    }
    Ok((left, right))
}

impl SvTypeSpec {
    pub(super) fn resolve(
        &self,
        types: Option<&SvTypes>,
        unknown: impl FnOnce(&TypeRef) -> SemanticError,
    ) -> Result<SvPackedType, SemanticError> {
        let target = match self {
            Self::Integral(ty) => return Ok((**ty).clone()),
            Self::Alias(target) | Self::PackedAlias(target, _) => target,
        };
        let mut data = types
            .and_then(|types| types.aliases.get(target.written().as_str()))
            .cloned()
            .ok_or_else(|| unknown(target))?;
        if let Self::PackedAlias(_, axes) = self {
            data.prepend_axes(axes.clone())?;
        }
        Ok(data)
    }
}

impl SvPackedType {
    pub(crate) fn signed_depth(&self, prefix: usize) -> Option<usize> {
        if prefix != 0 && self.signedness == Signedness::Signed {
            Some(prefix)
        } else {
            self.signed_element.map(|depth| depth + prefix)
        }
    }

    fn prepend_axes(&mut self, axes: Vec<VectorRange>) -> Result<(), SemanticError> {
        if axes.is_empty() {
            return Ok(());
        }
        if !self.is_plain_integral() {
            return Err(error(
                "additional packed dimensions require a plain integral element type".into(),
                axes[0].span,
            ));
        }
        self.signed_element = self.signed_depth(axes.len());
        self.integral = self.storage_type(true);
        self.signedness = Signedness::Unsigned;
        let mut axes = axes.into_iter();
        let previous = self.range.take();
        self.range = axes.next();
        self.inner = axes
            .chain(previous)
            .chain(std::mem::take(&mut self.inner))
            .collect();
        Ok(())
    }

    pub(crate) fn is_plain_integral(&self) -> bool {
        self.unpacked.is_empty()
            && self.record.is_none()
            && self.aggregate.is_none()
            && self.enumeration.is_none()
    }

    pub(crate) fn storage_type(&self, prefixed: bool) -> SvIntegralType {
        if !prefixed {
            self.integral
        } else if self.integral.is_two_state() {
            SvIntegralType::Bit
        } else {
            SvIntegralType::Logic
        }
    }

    pub(super) fn set_array_dimensions(
        &mut self,
        mut axes: Vec<ArrayDimension>,
    ) -> Result<(), SemanticError> {
        if let Some(first) = axes.first() {
            if self.record.is_some() || self.aggregate.is_some() {
                return Err(error(
                    "an unpacked array typedef requires an integral vector, atom or enum element"
                        .into(),
                    first.span,
                ));
            }
            axes.append(&mut self.unpacked);
            self.unpacked = axes;
        }
        Ok(())
    }
}

impl SvTypedef {
    pub(crate) fn enumeration(&self) -> Option<&SvEnumeration> {
        match &self.data {
            SvTypeSpec::Integral(base) => base.enumeration.as_deref(),
            SvTypeSpec::Alias(_) | SvTypeSpec::PackedAlias(..) => None,
        }
    }
}

impl SvTypes {
    pub(crate) fn object_enum(&self, name: &str) -> Option<Span> {
        let ty = self.aliases.get(self.objects.get(name)?)?;
        Some(ty.enumeration.as_ref()?.span)
    }

    pub(crate) fn enum_element(&self, select: &ArraySelectExpr) -> bool {
        matches!(select.select, PackedSelect::Bit(_))
            && self.enum_ranks.get(&select.name) == Some(&(select.additional_indices.len() + 2))
    }

    pub(crate) fn enum_target<'a>(&self, target: &'a DigitalLValue) -> Option<&'a SmolStr> {
        match target {
            DigitalLValue::Identifier { name, .. } => Some(name),
            DigitalLValue::BitSelect { name, .. } if self.enum_ranks.get(name) == Some(&1) => {
                Some(name)
            }
            DigitalLValue::ArraySelect(s) if self.enum_element(s) => Some(&s.name),
            _ => None,
        }
    }

    pub(crate) fn assignment_error(name: &str, span: Span) -> SemanticError {
        error(
            format!(
                "assignment to enum `{name}` requires a value of the same enum type or an explicit cast"
            ),
            span,
        )
    }
}

/// A routine's named result and input types belong to the scope where
/// the routine is declared. Only flat packed values fit the current ABI.
fn resolve_signature<T: std::borrow::Borrow<SvPackedType>>(
    function: &mut DigitalRoutine,
    mut lookup: impl FnMut(&TypeRef) -> Result<T, SemanticError>,
) -> Result<(), SemanticError> {
    let mut resolve = |ty: &mut DigitalRoutineType| {
        let Some(target) = ty.named.take() else {
            return Ok(None);
        };
        let resolved = lookup(&target)?;
        let data = resolved.borrow();
        if data.aggregate.is_some()
            || !data.inner.is_empty()
            || data.signed_element.is_some()
            || !data.unpacked.is_empty()
        {
            return Err(error(
                "a routine typedef must denote a flat integral value".into(),
                target.span,
            ));
        }
        ty.record = data.record.clone();
        ty.kind = DigitalRoutineValueKind::Integral(data.integral);
        ty.signedness = data.signedness;
        ty.range = data.range.clone();
        Ok(data.enumeration.as_ref().map(|e| e.span))
    };
    if let DigitalRoutineKind::Function(result) = &mut function.kind
        && let Some(origin) = resolve(result)?
    {
        Arc::make_mut(function.enums.get_or_insert_with(Default::default)).result = Some(origin);
    }
    for arg in &mut function.arguments {
        if let Some(origin) = resolve(&mut arg.ty)? {
            Arc::make_mut(function.enums.get_or_insert_with(Default::default))
                .variables
                .insert(arg.name.clone(), origin);
        }
    }
    if let Some(typed) = function.typed.take() {
        records::bind_routine(function, *typed, lookup)?;
    }
    Ok(())
}

pub(super) fn bind_signatures(
    module: &mut Module,
    types: Option<&SvTypes>,
) -> Result<(), SemanticError> {
    for function in &mut module.digital_routines {
        bind_signature(function, types, &module.typedefs)?;
    }
    Ok(())
}

pub(super) fn bind_signature(
    function: &mut DigitalRoutine,
    types: Option<&SvTypes>,
    declarations: &[SvTypedef],
) -> Result<(), SemanticError> {
    resolve_signature(function, |target| {
        if target.package.is_none()
            && declarations
                .iter()
                .any(|decl| decl.name == target.name && decl.span.start >= target.span.start)
        {
            return Err(error(
                format!("typedef `{}` must be declared before use", target.name),
                target.span,
            ));
        }
        types
            .and_then(|types| types.aliases.get(target.written().as_str()))
            .ok_or_else(|| missing(target))
    })
}

impl Unit {
    fn package_signature(
        &self,
        scope: Scope<'_>,
        mut routine: DigitalRoutine,
    ) -> Result<DigitalRoutine, SemanticError> {
        let mut parameters = Parameters::new(self);
        let mut types = SvTypes::default();
        let mut bind = |target: &TypeRef, object: &SmolStr| -> Result<(), SemanticError> {
            let name: SmolStr = target.written().into();
            if !types.aliases.contains_key(&name) {
                let found = match &target.package {
                    Some(p) => Some(self.scoped(p, &target.name, target.span)?),
                    None => self.lookup(scope, &target.name, target.span)?,
                };
                let Some((owner, Declared::Typedef(alias))) = found else {
                    return Err(missing(target));
                };
                if owner == scope && alias.span.start >= target.span.start {
                    return Err(error(
                        format!("typedef `{}` must be declared before use", alias.name),
                        target.span,
                    ));
                }
                types
                    .aliases
                    .insert(name.clone(), parameters.import_type(owner, alias)?);
            }
            if types.aliases[&name].aggregate.is_some() {
                types.objects.insert(object.clone(), name);
            }
            Ok(())
        };
        if let DigitalRoutineKind::Function(result) = &routine.kind
            && let Some(target) = &result.named
        {
            bind(target, &routine.name)?;
        }
        for arg in &routine.arguments {
            if let Some(target) = &arg.ty.named {
                bind(target, &arg.name)?;
            }
        }
        if let Some(typed) = &routine.typed {
            for (index, target) in &typed.locals {
                if let Some(decl) = routine.digital_variables.get(*index) {
                    for item in &decl.items {
                        bind(target, &item.name)?;
                    }
                }
            }
        }
        if !types.objects.is_empty() {
            (routine, types) = aggregates::package_routine(routine, types, parameters)?;
        }
        resolve_signature(&mut routine, |target| {
            types
                .aliases
                .get(target.written().as_str())
                .ok_or_else(|| missing(target))
        })?;
        Ok(routine)
    }

    /// Close package signatures before checking even unused nettypes.
    /// Only functions with a named type need a replacement.
    pub(super) fn bind_routine_types(&mut self) -> Result<(), SemanticError> {
        let mut bound = Vec::new();
        for (package, declarations) in self
            .packages
            .iter()
            .map(|(name, d)| (Some(name), d))
            .chain(std::iter::once((None, &self.unit)))
        {
            let scope = package.map_or(Scope::Unit, |name| Scope::Package(name));
            for (index, routine) in declarations.functions.iter().enumerate() {
                if routine.typed.is_none() {
                    continue;
                }
                let routine = self.package_signature(scope, routine.clone())?;
                bound.push((package.cloned(), index, routine));
            }
        }
        for (package, index, routine) in bound {
            let declarations = match package {
                Some(name) => self.packages.get_mut(&name).expect("collected package"),
                None => &mut self.unit,
            };
            declarations.functions[index] = routine;
        }
        Ok(())
    }
}
