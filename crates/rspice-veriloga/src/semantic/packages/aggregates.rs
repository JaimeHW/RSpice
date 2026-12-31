//! Packed records are integral objects with one storage identity. Resolve
//! widths at specialization, then express each member access as a slice of
//! that object. No member table or dynamic name lookup reaches execution.
use super::*;
use crate::semantic::{DigitalConstants, MAX_DIGITAL_VECTOR_WIDTH, VectorBounds};
use std::sync::Arc;

pub(super) const MAX_FIELDS: usize = 65_536;

fn unresolved(target: &TypeRef) -> SemanticError {
    error(
        format!("`{}` is not a visible packed type", target.written()),
        target.span,
    )
}

impl<'u> Parameters<'u> {
    fn lookup_type(
        &self,
        scope: Scope<'u>,
        target: &TypeRef,
    ) -> Result<(Scope<'u>, &'u SvTypedef), SemanticError> {
        let found = match &target.package {
            Some(p) => Some(self.unit.scoped(p, &target.name, target.span)?),
            None => self.unit.lookup(scope, &target.name, target.span)?,
        };
        match found {
            Some((owner, Declared::Typedef(ty))) => Ok((owner, ty)),
            _ => Err(unresolved(target)),
        }
    }

    pub(super) fn bind_parameter_type(
        &mut self,
        scope: Scope<'u>,
        target: &mut TypeRef,
    ) -> Result<(), SemanticError> {
        let (owner, ty) = self.lookup_type(scope, target)?;
        self.register_type(owner, ty)?;
        target.package = Some(match owner {
            Scope::Package(p) => p.into(),
            Scope::Unit => "$unit".into(),
        });
        Ok(())
    }

    pub(super) fn register_type(
        &mut self,
        owner: Scope<'u>,
        ty: &'u SvTypedef,
    ) -> Result<SmolStr, SemanticError> {
        let key = owner.qualify(&ty.name);
        if !self.parameter_types.contains_key(&key) {
            if self.binding_depth >= 128 {
                return Err(error(
                    format!("cyclic or excessively nested package type `{key}`"),
                    ty.span,
                ));
            }
            self.binding_depth += 1;
            let data = self.import_type(owner, ty);
            self.binding_depth -= 1;
            self.parameter_types.insert(key.clone(), data?);
        }
        Ok(key)
    }

    pub(super) fn attach_types(&mut self, mut types: Option<Arc<SvTypes>>) -> Option<Arc<SvTypes>> {
        if !self.parameter_types.is_empty() {
            let data = Arc::make_mut(types.get_or_insert_with(Default::default));
            data.aliases.append(&mut self.parameter_types);
        }
        types
    }

    pub(super) fn bind_fields(
        &mut self,
        scope: Scope<'u>,
        ty: &mut SvPackedType,
        depth: usize,
    ) -> Result<(), SemanticError> {
        let Some(aggregate) = &mut ty.aggregate else {
            return Ok(());
        };
        if depth >= 32 {
            return Err(error(
                "cyclic or excessively nested packed aggregate".into(),
                aggregate.span,
            ));
        }
        self.aggregate_budget = self
            .aggregate_budget
            .checked_sub(aggregate.fields.len())
            .ok_or_else(|| {
                error(
                    "packed type expansion exceeds the field limit".into(),
                    aggregate.span,
                )
            })?;
        let data = Arc::make_mut(aggregate);
        let mut bits = true;
        for field in &mut data.fields {
            // Axes on the member and axes inside its typedef can use
            // identically named constants from different packages.
            for range in &mut field.packed {
                self.bind_constant(scope, &mut range.msb)?;
                self.bind_constant(scope, &mut range.lsb)?;
            }
            let owner = match &field.ty {
                SvTypeSpec::Alias(target) => {
                    let (scope, alias) = self.lookup_type(scope, target)?;
                    let (owner, source) = self.unit.walk_type(scope, alias, |owner, decl| {
                        if !decl.dimensions.is_empty() {
                            return Err(error(
                                "a packed field cannot contain an unpacked element".into(),
                                decl.span,
                            ));
                        }
                        self.import_axes(owner, decl, &mut field.packed)
                    })?;
                    field.ty = SvTypeSpec::Integral(Box::new(source.clone()));
                    owner
                }
                _ => scope,
            };
            let SvTypeSpec::Integral(member) = &mut field.ty else {
                return Err(error("unresolved packed field type".into(), field.span));
            };
            self.bind_fields(owner, member, depth + 1)?;
            for range in member.range.iter_mut().chain(&mut member.inner) {
                self.bind_constant(owner, &mut range.msb)?;
                self.bind_constant(owner, &mut range.lsb)?;
            }
            bits &= member.integral.is_two_state();
        }
        ty.integral = if bits {
            SvIntegralType::Bit
        } else {
            SvIntegralType::Logic
        };
        Ok(())
    }
}

impl SvTypes {
    pub(super) fn resolve_local_fields(&self, ty: &mut SvPackedType) -> Result<(), SemanticError> {
        let mut remaining = MAX_FIELDS;
        self.resolve_inline_fields(ty, 0, &mut remaining)
    }

    fn resolve_inline_fields(
        &self,
        ty: &mut SvPackedType,
        depth: usize,
        remaining: &mut usize,
    ) -> Result<(), SemanticError> {
        let Some(aggregate) = &mut ty.aggregate else {
            return Ok(());
        };
        if depth >= 32 || aggregate.fields.len() > *remaining {
            return Err(error(
                "packed aggregate layout exceeds the expansion limit".into(),
                aggregate.span,
            ));
        }
        *remaining -= aggregate.fields.len();
        let mut bits = true;
        for field in &mut Arc::make_mut(aggregate).fields {
            if let SvTypeSpec::Alias(target) = &field.ty {
                let data = self
                    .aliases
                    .get(target.written().as_str())
                    .ok_or_else(|| unresolved(target))?;
                // The named type was resolved at its own declaration.
                field.ty = SvTypeSpec::Integral(Box::new(data.clone()));
            } else if let SvTypeSpec::Integral(member) = &mut field.ty {
                self.resolve_inline_fields(member, depth + 1, remaining)?;
            }
            let SvTypeSpec::Integral(data) = &field.ty else {
                return Err(error("unresolved packed field type".into(), field.span));
            };
            bits &= data.integral.is_two_state();
        }
        ty.integral = if bits {
            SvIntegralType::Bit
        } else {
            SvIntegralType::Logic
        };
        Ok(())
    }
}

pub(super) fn number(value: i64, span: Span) -> Expression {
    Expression::Number(NumberLit {
        value: value as f64,
        raw: value.to_string().into(),
        span,
    })
}
fn vector(width: u32, span: Span) -> VectorRange {
    VectorRange {
        msb: number(i64::from(width - 1), span),
        lsb: number(0, span),
        span,
    }
}

struct Shapes {
    constants: DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
}

fn parameter_shape(parameter: &mut ParameterDecl, ty: &SvPackedType) {
    parameter.packed_range = Some(
        ty.range
            .clone()
            .unwrap_or_else(|| vector(1, parameter.span)),
    );
    parameter.sv_integral = Some(ty.integral);
    parameter.signedness = Some(ty.signedness);
}

/// Generate conditions see the converted parameter. Keep the authored name on
/// the template so another instance can still choose a different type.
pub(in crate::semantic) fn constant_shape(module: &Module, parameter: &mut ParameterDecl) {
    if let Some(target) = &parameter.sv_type
        && parameter.packed_range.is_none()
        && let Some(types) = &module.sv_types
        && let Some(ty) = types.aliases.get(target.written().as_str())
        && (ty.aggregate.is_none() || module.queries_bits)
        && ty.inner.is_empty()
        && ty.unpacked.is_empty()
    {
        // Before layout, retain a dependency on the aggregate's packed
        // range instead of giving its parameters the scalar default.
        let left = (ty.aggregate.is_some() && ty.range.is_none()).then(|| {
            Expression::SystemFunction(SystemFunction {
                name: "$left".into(),
                args: vec![Expression::Identifier(Identifier {
                    name: target.written().into(),
                    span: target.span,
                })],
                span: target.span,
            })
        });
        parameter_shape(parameter, ty);
        if let (Some(left), Some(range)) = (left, &mut parameter.packed_range) {
            range.msb = left;
        }
    }
}
impl Shapes {
    fn integer(&self, expr: &Expression) -> Result<i64, SemanticError> {
        match crate::canonical_ir::digital_lower::elaboration_constant(
            expr,
            &self.constants,
            self.time,
        ) {
            Some(crate::numeric_literal::NumericLiteralValue::Integer(n)) => Ok(n),
            _ => Err(error(
                "expected a constant integer array bound".into(),
                expr.span(),
            )),
        }
    }
    fn check_array(&self, ty: &SvPackedType) -> Result<(), SemanticError> {
        let mut count = 1_u64;
        for dim in &ty.unpacked {
            super::typedefs::array_bounds(dim, &mut count, |expr| self.integer(expr))?;
        }
        if !ty.inner.is_empty() {
            let mut width = 1_u32;
            for range in ty.range.iter().chain(&ty.inner) {
                width = width
                    .checked_mul(self.bounds(range)?.width())
                    .filter(|w| *w <= MAX_DIGITAL_VECTOR_WIDTH)
                    .ok_or_else(|| {
                        error(
                            "packed typedef exceeds the vector width limit".into(),
                            range.span,
                        )
                    })?;
            }
        }
        Ok(())
    }

    fn bounds(&self, range: &VectorRange) -> Result<VectorBounds, SemanticError> {
        let msb = self.integer(&range.msb)?;
        let lsb = self.integer(&range.lsb)?;
        checked_bounds(range, msb, lsb)
    }
}

fn checked_bounds(range: &VectorRange, msb: i64, lsb: i64) -> Result<VectorBounds, SemanticError> {
    if msb.abs_diff(lsb) >= u64::from(MAX_DIGITAL_VECTOR_WIDTH) {
        return Err(error(
            "packed dimension exceeds the vector width limit".into(),
            range.span,
        ));
    }
    Ok(VectorBounds { msb, lsb })
}

struct Layout {
    key: SmolStr,
    packed: Option<crate::parser::PackedShape>,
    has_range: bool,
    bounds: VectorBounds,
    signed: bool,
    two_state: bool,
    union: bool,
    members: Vec<Member>,
}
struct Member {
    name: SmolStr,
    offset: u32,
    data: Layout,
}

// Both an early type query and final storage use the same packed layout.
// Field aliases and member offsets are only needed for final storage.
struct LayoutBuilder<'a> {
    bounds: &'a dyn Fn(&VectorRange) -> Result<VectorBounds, SemanticError>,
    aliases: Option<&'a mut BTreeMap<SmolStr, SvPackedType>>,
    remaining: usize,
}

pub(crate) fn query_range(
    ty: &SvPackedType,
    bound: impl Fn(&Expression) -> Option<i64>,
) -> Option<VectorBounds> {
    let span = ty.aggregate.as_ref()?.span;
    let bounds = |range: &VectorRange| {
        let (Some(msb), Some(lsb)) = (bound(&range.msb), bound(&range.lsb)) else {
            return Err(error(
                "expected a constant integer array bound".into(),
                range.span,
            ));
        };
        checked_bounds(range, msb, lsb)
    };
    LayoutBuilder {
        bounds: &bounds,
        aliases: None,
        remaining: MAX_FIELDS,
    }
    .layout(SmolStr::default(), &mut ty.clone(), 0, span)
    .ok()
    .map(|layout| layout.bounds)
}

impl LayoutBuilder<'_> {
    fn layout(
        &mut self,
        key: SmolStr,
        ty: &mut SvPackedType,
        depth: usize,
        span: Span,
    ) -> Result<Layout, SemanticError> {
        if depth >= 32 || self.remaining == 0 {
            return Err(error(
                "packed aggregate layout exceeds the expansion limit".into(),
                span,
            ));
        }
        self.remaining -= 1;
        let mut members = Vec::new();
        let mut union = false;
        let bounds = if let Some(data) = &ty.aggregate {
            union = data.union;
            let mut width = 0u32;
            for field in data.fields.iter().rev() {
                let SvTypeSpec::Integral(field_type) = &field.ty else {
                    return Err(error("unresolved packed field type".into(), field.span));
                };
                // Both package imports and locally bound fields reach this
                // layout. Never size a multidimensional field by its first axis.
                if !field_type.unpacked.is_empty() {
                    return Err(error(
                        "a packed field requires a flat element type".into(),
                        field.span,
                    ));
                }
                if field_type.record.is_some() {
                    return Err(error(
                        "a packed field cannot contain an unpacked record".into(),
                        field.span,
                    ));
                }
                let mut inner = (**field_type).clone();
                // The space is not a source identifier character. A field
                // cast uses the exact same conversion as a named type cast.
                let name: SmolStr = if self.aliases.is_some() {
                    format!("{key} {}", field.name).into()
                } else {
                    SmolStr::default()
                };
                let mut child = self.layout(name.clone(), &mut inner, depth + 1, field.span)?;
                if !field.packed.is_empty() || !inner.inner.is_empty() {
                    let mut axes = Vec::with_capacity(field.packed.len() + inner.inner.len() + 1);
                    for range in &field.packed {
                        axes.push((self.bounds)(range)?);
                    }
                    if inner.range.is_some() {
                        axes.push(child.bounds);
                    }
                    for range in &inner.inner {
                        axes.push((self.bounds)(range)?);
                    }
                    let (shape, width) = crate::parser::PackedShape::member(
                        axes,
                        child.two_state,
                        inner
                            .signed_depth(field.packed.len())
                            .or_else(|| child.signed.then_some(field.packed.len())),
                    )
                    .ok_or_else(|| {
                        error(
                            "packed field exceeds the vector width limit".into(),
                            field.span,
                        )
                    })?;
                    child.packed = Some(shape);
                    child.bounds = VectorBounds {
                        msb: i64::from(width - 1),
                        lsb: 0,
                    };
                    // Expose a single contiguous word for casts and traces. A
                    // member of the element type is not a member of the array.
                    inner.range = Some(vector(width, field.span));
                    inner.inner.clear();
                    inner.aggregate = None;
                    inner.enumeration = None;
                }
                if let Some(aliases) = &mut self.aliases {
                    aliases.insert(name, inner);
                }
                let size = child.bounds.width();
                let offset = if union { 0 } else { width };
                if union && width != 0 && width != size {
                    return Err(error(
                        format!(
                            "packed union member `{}` has width {size}, expected {width}",
                            field.name
                        ),
                        field.span,
                    ));
                }
                width = offset
                    .checked_add(size)
                    .filter(|w| *w <= MAX_DIGITAL_VECTOR_WIDTH)
                    .ok_or_else(|| {
                        error(
                            "packed aggregate exceeds the vector width limit".into(),
                            field.span,
                        )
                    })?;
                if self.aliases.is_some() {
                    members.push(Member {
                        name: field.name.clone(),
                        offset,
                        data: child,
                    });
                }
            }
            members.reverse();
            ty.range = Some(vector(width, data.span));
            VectorBounds {
                msb: i64::from(width - 1),
                lsb: 0,
            }
        } else if let Some(range) = &ty.range {
            (self.bounds)(range)?
        } else {
            VectorBounds { msb: 0, lsb: 0 }
        };
        Ok(Layout {
            key,
            packed: None,
            has_range: ty.range.is_some() && ty.enumeration.is_none(),
            bounds,
            signed: ty.signedness.is_signed(),
            two_state: ty.integral.is_two_state(),
            members,
            union,
        })
    }
}

mod access;
mod enum_methods;
mod patterns;
mod waveform;
pub(crate) use waveform::word_layouts;

// Follow the nearest declaration before trying a module-level object.
// A closer scalar or nested generate block also hides an outer record.
fn visible_object<'a>(
    scopes: &'a HashMap<Vec<HierarchicalScopeKey>, HierarchicalScope>,
    path: &'a ScopedHierarchicalReference,
) -> Option<&'a SmolStr> {
    let object = &path.source.segments.first()?.name;
    for level in (1..=path.origin.len()).rev() {
        if let Some(scope) = scopes.get(&path.origin[..level]) {
            if let Some(name) = scope.members.get(object) {
                return Some(name);
            }
            if scope.children.contains(object) {
                return None;
            }
        }
    }
    Some(object)
}

/// A package's function has one closed layout, independent of which
/// instances import it. Reuse the ordinary record layout and slice pass
/// before binding the resulting integral argument and result widths.
pub(super) fn package_routine(
    mut routine: DigitalRoutine,
    mut types: SvTypes,
    mut parameters: Parameters<'_>,
) -> Result<(DigitalRoutine, SvTypes), SemanticError> {
    for a in &routine.arguments {
        if a.dynamic_array && types.objects.contains_key(&a.name) {
            return Err(error(
                "a packed struct argument must be a value".into(),
                a.span,
            ));
        }
    }
    for item in routine.digital_variables.iter().flat_map(|d| &d.items) {
        if !item.dimensions.is_empty() && types.objects.contains_key(&item.name) {
            return Err(error(
                "expected a scalar packed struct local".into(),
                item.span,
            ));
        }
    }
    let mut module = Module::new("$package_routine", routine.span);
    module.language = SourceLanguage::SystemVerilog;
    if let Some(typed) = &mut routine.typed {
        for (symbol, path) in std::mem::take(&mut typed.members) {
            if let Some(root) = path.segments.first()
                && types.objects.contains_key(&root.name)
            {
                if root.index.is_some() {
                    return Err(error(
                        "a struct element requires an array".into(),
                        root.span,
                    ));
                }
                module.pending_hierarchical_references.insert(
                    symbol,
                    ScopedHierarchicalReference {
                        source: path,
                        origin: Vec::new(),
                        scopes: Vec::new(),
                        index_dependencies: Vec::new(),
                    },
                );
            } else {
                typed.members.insert(symbol, path);
            }
        }
    }
    types.aliases.append(&mut parameters.parameter_types);
    module.sv_types = Some(Arc::new(types));
    module.digital_routines.push(routine);
    module
        .digital_routines
        .extend(std::mem::take(&mut parameters.functions).into_values());
    module.localparams = parameters.finish();
    specialize(&mut module)?;
    let mut routine = module.digital_routines.swap_remove(0);
    let mut types = Arc::unwrap_or_clone(module.sv_types.unwrap());
    if let Some(fields) = &types.enum_fields {
        for ((site, _), key) in &fields.references {
            if let Some(origin) = fields.aliases.get(key) {
                Arc::make_mut(routine.enums.get_or_insert_with(Default::default))
                    .fields
                    .insert(*site, origin.clone());
            }
        }
    }
    for key in types.objects.values() {
        if let Some(ty) = types.aliases.get_mut(key) {
            ty.aggregate = None;
        }
    }
    Ok((routine, types))
}

/// Called on the initial module and after every instance override. Keep the
/// template's original ranges, patterns and source paths for the next one.
pub(crate) fn specialize(module: &mut Module) -> Result<(), SemanticError> {
    // This prototype failed before an active type argument was known.
    // Revisiting its partially sized literals can mask the recorded error or
    // reject a valid specialization. Active instances rebuild from the template.
    if module.typed_packed_error.is_some() {
        return Ok(());
    }
    let has_named_params = module
        .parameters
        .iter()
        .chain(&module.localparams)
        .any(|p| p.sv_type.is_some());
    let mut methods = enum_methods::bind(module)?;
    let mut needs_layout =
        has_named_params || module.needs_pattern_types || !methods.sites.is_empty();
    if let Some(types) = &module.sv_types {
        let mut arrays = None;
        for data in types.aliases.values() {
            needs_layout |= data.aggregate.is_some() || data.record.is_some();
            if !data.unpacked.is_empty() || !data.inner.is_empty() {
                let shapes = arrays.get_or_insert_with(|| Shapes {
                    constants: DigitalConstants::from_module(module),
                    time: module.time_scale,
                });
                shapes.check_array(data)?;
            }
        }
    }
    if !needs_layout {
        return Ok(());
    }
    if module.generate_template.is_none() && !module.parameters.is_empty() {
        module.generate_template = Some(Box::new(GenerateTemplate {
            module: module.clone(),
            defparams: Vec::new(),
            next_process_id: 0,
        }));
    }
    // Bind after generate expansion, including each fresh specialization.
    // The unexpanded template still holds authored member paths.
    super::records::bind_module(module)?;
    let shapes = Shapes {
        constants: DigitalConstants::from_module(module),
        time: module.time_scale,
    };
    let mut layouts = BTreeMap::new();
    let mut field_types = BTreeMap::new();
    let mut builder = LayoutBuilder {
        bounds: &|range| shapes.bounds(range),
        aliases: Some(&mut field_types),
        remaining: MAX_FIELDS,
    };
    let types = Arc::make_mut(module.sv_types.get_or_insert_with(Default::default));
    for (key, ty) in &mut types.aliases {
        if ty.aggregate.is_some() {
            let layout = builder.layout(key.clone(), ty, 0, module.span)?;
            layouts.insert(key.clone(), layout);
        }
    }
    for (key, ty) in &field_types {
        if let Some(origin) = &ty.enumeration
            && let Some((_, name)) = key.rsplit_once(' ')
        {
            Arc::make_mut(types.enum_fields.get_or_insert_with(Default::default))
                .aliases
                .insert(key.clone(), (name.into(), origin.span));
        }
    }
    types.aliases.append(&mut field_types);
    waveform::capture_fields(types, &layouts);
    let mut rows = HashMap::new();
    let mut record_arrays = false;
    for parameter in module.parameters.iter_mut().chain(&mut module.localparams) {
        let Some(target) = parameter.sv_type.take() else {
            continue;
        };
        let key: SmolStr = target.written().into();
        let ty = types.aliases.get(&key).ok_or_else(|| unresolved(&target))?;
        if !ty.inner.is_empty() || !ty.unpacked.is_empty() {
            return Err(error(
                "a value parameter requires a flat element type".into(),
                parameter.span,
            ));
        }
        let extra = parameter
            .packed_range
            .take()
            .map(|r| shapes.bounds(&r))
            .transpose()?;
        if let Some(bounds) = extra {
            let columns = ty
                .range
                .as_ref()
                .map(|r| shapes.bounds(r))
                .transpose()?
                .unwrap_or(VectorBounds::SCALAR);
            let size = bounds
                .width()
                .checked_mul(columns.width())
                .filter(|w| *w <= MAX_DIGITAL_VECTOR_WIDTH)
                .ok_or_else(|| {
                    error(
                        "packed parameter exceeds the vector width limit".into(),
                        parameter.span,
                    )
                })?;
            parameter.packed_range = Some(vector(size, parameter.span));
            rows.insert(parameter.name.clone(), (bounds, columns));
            parameter.sv_integral = Some(if ty.integral.is_two_state() {
                SvIntegralType::Bit
            } else {
                SvIntegralType::Logic
            });
            parameter.signedness = Some(Signedness::Unsigned);
        } else {
            parameter_shape(parameter, ty);
        }
        types.objects.insert(parameter.name.clone(), key.clone());
        if let Some(layout) = layouts.get(&key) {
            if !parameter.dimensions.is_empty() {
                if extra.is_some() || parameter.dimensions.len() != 1 {
                    return Err(error(
                        "a packed struct parameter supports one array dimension".into(),
                        parameter.span,
                    ));
                }
                if let Some(expr) = &mut parameter.default {
                    layout.element_patterns(expr, &shapes)?;
                }
                // The element has an explicit packed range even when the
                // struct is one bit wide. Keep its declaration site distinct
                // from the synthetic bounds used by scalar logic.
                parameter.packed_range.as_mut().unwrap().span = target.span;
                module
                    .packed_rows
                    .entry(parameter.name.clone())
                    .or_default();
                record_arrays = true;
            } else if let Some(expr) = &mut parameter.default {
                layout.pattern(expr, extra, &shapes)?;
            }
        }
    }
    if layouts.is_empty()
        && rows.is_empty()
        && !module.needs_pattern_types
        && methods.sites.is_empty()
    {
        return Ok(());
    }
    let range = |key: &SmolStr| {
        let ty = types.objects.get(key)?;
        layouts
            .contains_key(ty)
            .then(|| types.aliases[ty].range.clone())
            .flatten()
    };
    for port in &mut module.port_declarations {
        // A separate non-ANSI direction retains its authored range for
        // comparison with the record declaration. Storage is sized below.
        if port.net_type.is_some()
            && let Some(bounds) = port.names.first().and_then(range)
        {
            port.range = Some(bounds);
        }
    }
    let mut bindings = access::Access::new(shapes, &layouts);
    for (items, range_slot) in module
        .digital_nets
        .iter_mut()
        .map(|d| (&d.items, &mut d.range))
        .chain(
            module
                .digital_variables
                .iter_mut()
                .map(|d| (&d.items, &mut d.range)),
        )
    {
        if let Some(bounds) = items.first().and_then(|i| range(&i.name)) {
            if let Some(outer) = range_slot.as_ref() {
                let rows = bindings.shapes.bounds(outer)?;
                for item in items {
                    bindings.packed_arrays.insert(item.name.clone(), rows);
                    module
                        .packed_rows
                        .insert(item.name.clone(), vec![bounds.clone()]);
                }
                record_arrays = true;
                continue;
            }
            *range_slot = Some(bounds);
            for item in items.iter().filter(|i| !i.dimensions.is_empty()) {
                bindings
                    .arrays
                    .insert(item.name.clone(), item.dimensions.len());
            }
        }
    }
    types.aliases.extend(methods.aliases);
    for (object, ty) in &types.objects {
        let Some(layout) = layouts.get(ty) else {
            continue;
        };
        bindings.objects.insert(object.clone(), layout);
    }
    for (name, method) in &mut methods.sites {
        if let Some(mut reference) = module.pending_hierarchical_references.remove(name)
            && reference.source.segments.len() > 2
        {
            // Only a step method reads the field. Reuse the normal slice
            // calculation, including mixed two-state/four-state coercion.
            reference.source.segments.pop();
            let object = method.object.clone();
            if let Some(current) = method.receiver_mut() {
                *current = bindings.enum_field(&reference, &object, &rows)?;
            }
        }
    }
    bindings.methods = methods.sites;
    let mut seen = Vec::new();
    for (symbol, reference) in &module.pending_hierarchical_references {
        if let Some(object) = visible_object(&module.hierarchical_scopes, reference)
            && let Some(field) = bindings.resolve(reference, object, &rows)?
        {
            // The final bit or part select (if present) extends beyond
            // this path's span. Only an exact whole-member use retains
            // enum type, regardless of how its storage is flattened.
            if let Some(fields) = &mut types.enum_fields
                && fields.aliases.contains_key(&field.layout.key)
            {
                Arc::make_mut(fields).references.insert(
                    (reference.source.span, object.clone()),
                    field.layout.key.clone(),
                );
            }
            bindings.fields.insert(symbol.clone(), field);
            seen.push(symbol.clone());
        }
    }
    for name in seen {
        module.pending_hierarchical_references.remove(&name);
    }
    crate::parser::rewrite_aggregate_accesses(module, &bindings, rows)?;
    bindings.finish()?;
    // Member paths have become checked element selections. Now size
    // the unpacked array and rewrite queries and reads with the same
    // index arithmetic as ordinary integral parameter arrays.
    if record_arrays {
        crate::parser::flatten_typed_objects(module).map_err(|e| error(e.to_string(), e.span))?;
    }
    Ok(())
}
pub(crate) use access::Access;
