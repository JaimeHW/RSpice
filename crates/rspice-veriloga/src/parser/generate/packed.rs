//! Packed dimensions are contiguous, with the rightmost dimension
//! varying fastest. Rewrite a row to an unsigned indexed part-select on
//! one flat vector. This preserves one driver, one event identity and the
//! existing four-state arithmetic, including X/Z rows and dynamic writes.

mod parameter_arrays;
mod pattern;
pub(in crate::parser) use pattern::vector_pattern_default;
pub(super) use pattern::{LocalPatterns, cast_types};
pub(crate) use pattern::{has_pattern, size_packed_override};

use super::*;
use crate::semantic::{DigitalConstants, MAX_DIGITAL_VECTOR_WIDTH, VectorBounds};

#[derive(Clone, Copy)]
struct Axis {
    range: VectorBounds,
    stride: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeUse {
    Data,
    Local,
    Parameter,
    ArrayParameter(usize),
    PatternOnly,
}

#[derive(Clone)]
pub(crate) struct Shape {
    axes: std::sync::Arc<[Axis]>,
    unpacked: Unpacked,
    two_state: bool,
    usage: ShapeUse,
    signed_element: Option<usize>,
}

pub(crate) struct MemberOrigin<'a> {
    pub name: &'a SmolStr,
    pub offset: u32,
    pub coerce: bool,
    pub index: Option<&'a Expression>,
}

// Ordinary selections and positional patterns need only the rank. Evaluate
// extents only for declarations that may have a named array default.
#[derive(Clone)]
enum Unpacked {
    Rank(usize),
    Extents(std::sync::Arc<[u32]>),
}

impl Unpacked {
    fn len(&self) -> usize {
        match self {
            Self::Rank(n) => *n,
            Self::Extents(axes) => axes.len(),
        }
    }

    fn resolve(
        dims: &[ArrayDimension],
        defaults: bool,
        constants: &DigitalConstants,
        time: crate::time_scale::ModuleTimeScale,
    ) -> Self {
        let rank = Self::Rank(dims.len());
        if dims.is_empty() || !defaults {
            return rank;
        }
        let extent = |dim: &ArrayDimension| {
            let right = bound(&dim.end, constants, time).ok()?;
            let size = if dim.by_size {
                u64::try_from(right).ok()?
            } else {
                bound(&dim.start, constants, time)
                    .ok()?
                    .abs_diff(right)
                    .checked_add(1)?
            };
            u32::try_from(size).ok().filter(|&n| n > 0)
        };
        // Leave errors on a shape without defaults to the normal array checker.
        match dims.iter().map(extent).collect::<Option<Vec<_>>>() {
            Some(extents) => Self::Extents(extents.into()),
            None => rank,
        }
    }
}

impl Shape {
    fn integer(unpacked: Unpacked) -> Self {
        Self {
            axes: std::sync::Arc::from([Axis {
                range: VectorBounds { msb: 31, lsb: 0 },
                stride: 1,
            }]),
            unpacked,
            two_state: false,
            usage: ShapeUse::PatternOnly,
            signed_element: None,
        }
    }
    pub(crate) fn member(
        ranges: Vec<VectorBounds>,
        two_state: bool,
        signed_element: Option<usize>,
    ) -> Option<(Self, u32)> {
        let mut axes = Vec::with_capacity(ranges.len());
        let mut width = 1u32;
        for range in ranges.into_iter().rev() {
            axes.push(Axis {
                range,
                stride: width,
            });
            width = width
                .checked_mul(range.width())
                .filter(|&w| w <= MAX_DIGITAL_VECTOR_WIDTH)?;
        }
        axes.reverse();
        Some((
            Self {
                axes: axes.into(),
                unpacked: Unpacked::Rank(0),
                two_state,
                usage: ShapeUse::Data,
                signed_element,
            },
            width,
        ))
    }

    pub(super) fn pair(rows: VectorBounds, columns: VectorBounds) -> Self {
        Self {
            axes: [
                Axis {
                    range: rows,
                    stride: columns.width(),
                },
                Axis {
                    range: columns,
                    stride: 1,
                },
            ]
            .into(),
            unpacked: Unpacked::Rank(0),
            two_state: false,
            usage: ShapeUse::Data,
            signed_element: None,
        }
    }
}

fn integer(value: i64, span: Span) -> Expression {
    Expression::Number(NumberLit {
        value: value as f64,
        raw: value.to_string().into(),
        span,
    })
}

fn binary(op: BinaryOp, left: Expression, right: Expression, span: Span) -> Expression {
    Expression::Binary(BinaryExpr {
        op,
        left: Box::new(left),
        right: Box::new(right),
        span,
    })
}

fn error(span: Span, found: &str) -> ParseError {
    ParseError::new(
        ParseErrorKind::UnsupportedConstruct {
            context: "multidimensional packed data".into(),
            found: found.into(),
        },
        span,
    )
}

fn bound(
    value: &Expression,
    constants: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
) -> Result<i64, ParseError> {
    match crate::canonical_ir::digital_lower::elaboration_constant(value, constants, time) {
        Some(crate::numeric_literal::NumericLiteralValue::Integer(n)) => Ok(n),
        _ => Err(error(
            value.span(),
            "expected a constant integer coordinate or width",
        )),
    }
}

fn flatten_range(
    outer: &mut VectorRange,
    inner: &[VectorRange],
    constants: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
) -> Result<std::sync::Arc<[Axis]>, ParseError> {
    let bounds = |range: &VectorRange| -> Result<_, ParseError> {
        let msb = bound(&range.msb, constants, time)?;
        let lsb = bound(&range.lsb, constants, time)?;
        if msb.abs_diff(lsb) >= u64::from(MAX_DIGITAL_VECTOR_WIDTH) {
            return Err(error(
                range.span,
                "packed dimension exceeds the vector width limit",
            ));
        }
        Ok(VectorBounds { msb, lsb })
    };
    let mut axes = Vec::with_capacity(inner.len() + 1);
    let mut width = 1u32;
    for dim in inner.iter().rev().chain(std::iter::once(&*outer)) {
        let range = bounds(dim)?;
        axes.push(Axis {
            range,
            stride: width,
        });
        width = width
            .checked_mul(range.width())
            .filter(|&w| w <= MAX_DIGITAL_VECTOR_WIDTH)
            .ok_or_else(|| error(dim.span, "packed dimensions exceed the vector width limit"))?;
    }
    axes.reverse();
    if !inner.is_empty() {
        outer.msb = integer(i64::from(width) - 1, outer.span);
        outer.lsb = integer(0, outer.span);
    }
    Ok(axes.into())
}

pub(in crate::parser) fn has_parameters(module: &Module) -> bool {
    !module.packed_rows.is_empty()
        && module
            .parameters
            .iter()
            .chain(&module.localparams)
            .any(|p| module.packed_rows.contains_key(&p.name))
}

/// Named patterns have to wait for package and compilation-unit bindings.
pub(crate) fn patterns_need_types(module: &Module) -> bool {
    module.has_type_casts
        || module
            .pattern_targets
            .as_ref()
            .is_some_and(|p| !p.locals.is_empty())
        || module.hierarchical_names.values().any(|path| {
            path.segments.first().is_some_and(|s| {
                s.index.is_some() && (!module.imports.is_empty() || s.name.contains("::"))
            })
        })
        || (!module.generates.is_empty()
            && (module.pattern_targets.is_some()
                || module.has_routine_patterns()
                || !module.imports.is_empty()
                || !module.typedefs.is_empty()
                || module
                    .identifier_uses
                    .iter()
                    .any(|(key, _)| key.contains("::"))))
        || !module.packed_rows.is_empty()
            && module
                .parameters
                .iter()
                .chain(&module.localparams)
                .any(|p| p.sv_type.is_some() && module.packed_rows.contains_key(&p.name))
}

// Constant evaluation snapshots functions before selecting a generate branch.
// Size routine assignments before taking that snapshot, including imports.
pub(super) fn prepare_routine_patterns(module: &mut Module) -> Result<(), ParseError> {
    if !module.has_routine_patterns() {
        return Ok(());
    }
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.time_scale = module.time_scale;
    resolver.constants = super::module_constants(module);
    resolver.query_types = module.sv_types.clone();
    let mut function = 0;
    for routine in &mut module.digital_routines {
        if let Some(targets) = routine.pattern_targets.take() {
            targets.check_order(&module.typedefs)?;
            resolver.patterns = Some(LocalPatterns::new(targets));
            resolver.substitute_routine(routine);
            // A later function may use this result to declare its width.
            if routine.is_function() {
                std::sync::Arc::make_mut(&mut resolver.constants.functions)[function] =
                    routine.clone();
            }
        }
        function += usize::from(routine.is_function());
    }
    if let Some(err) = resolver.packed_error.into_inner() {
        record_error(module, err)?;
    }
    Ok(())
}

/// A generate condition, a later parameter or a signal bound can select
/// a row of a packed parameter. Normalize these before the first use,
/// with the current instance's overrides. Signal ranges wait until after
/// generation, as they can depend on generated names.
pub(super) fn prepare_parameters(
    module: &mut Module,
) -> Result<HashMap<SmolStr, Shape>, ParseError> {
    prepare_routine_patterns(module)?;
    if (!module.parameters.is_empty() || !module.localparams.is_empty())
        && let Some(types) = cast_types(module)
    {
        pattern::prepare_casts(module, types)?;
    }
    if !has_parameters(module) {
        return Ok(HashMap::new());
    }
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.time_scale = module.time_scale;
    resolver.constants = super::module_constants(module);
    for (slot, parameter) in module
        .parameters
        .iter_mut()
        .chain(&mut module.localparams)
        .enumerate()
    {
        let inner = module.packed_rows.remove(&parameter.name);
        let key = prepare_declared(
            &mut resolver,
            slot,
            parameter,
            inner,
            module.sv_types.as_deref(),
        )?;
        if let Some(key) = key
            && let Some(types) = &mut module.sv_types
        {
            std::sync::Arc::make_mut(types)
                .objects
                .insert(parameter.name.clone(), key);
        }
    }
    for range in module.packed_rows.values_mut().flatten() {
        resolver.substitute(&mut range.msb);
        resolver.substitute(&mut range.lsb);
    }
    resolver.rewrite_items(module);
    if let Some(error) = resolver.packed_error.into_inner() {
        record_error(module, error)?;
    }
    module.parameter_array_types = resolver.constants.parameter_array_types;
    Ok(resolver.packed)
}

pub(super) fn record_error(module: &mut Module, error: ParseError) -> Result<(), ParseError> {
    // The initial generic type can differ from every active instance.
    // Its template predates this rewrite, so each specialization starts
    // with the original expression and checks its own shape.
    if module.type_template.is_none() {
        return Err(error);
    }
    module
        .typed_packed_error
        .get_or_insert_with(|| Box::new((error.span, error.to_string())));
    Ok(())
}

// Resolve an integral alias once. The aggregate pass must not interpret a
// flattened bit select as another select of the original outer dimension.
pub(super) fn prepare_declared(
    resolver: &mut Unroller<'_>,
    slot: usize,
    parameter: &mut ParameterDecl,
    mut inner: Option<Vec<VectorRange>>,
    types: Option<&SvTypes>,
) -> Result<Option<SmolStr>, ParseError> {
    let mut key = None;
    let mut signed_element = None;
    if let (Some(ranges), Some(target)) = (inner.as_mut(), &parameter.sv_type) {
        let name: SmolStr = target.written().into();
        let ty = types.and_then(|types| types.aliases.get(&name));
        if let Some(ty) = ty.filter(|ty| ty.is_plain_integral()) {
            key = Some(name);
            parameter.sv_type = None;
            let prefixed = parameter.packed_range.is_some();
            parameter.sv_integral = Some(ty.storage_type(prefixed));
            signed_element = ty
                .signed_depth(usize::from(prefixed) + ranges.len())
                .map(|n| parameter.dimensions.len() + n);
            if prefixed {
                parameter.signedness = Some(Signedness::Unsigned);
                ranges.extend(ty.range.iter().cloned());
            } else {
                parameter.signedness = Some(ty.signedness);
                parameter.packed_range = Some(ty.range.clone().unwrap_or_else(|| {
                    crate::parser::digital_routines::fixed_range(0, parameter.span)
                }));
            }
            ranges.extend_from_slice(&ty.inner);
            resolver.constants.definitions[slot] = parameter.clone();
        } else if !ranges.is_empty() {
            return Err(error(
                parameter.span,
                "multiple packed parameter dimensions require a plain integral element type",
            ));
        } else {
            inner = None;
        }
    }
    prepare_one(resolver, slot, parameter, inner)?;
    if let Some(depth) = signed_element
        && let Some(shape) = resolver.packed.get_mut(&parameter.name)
    {
        shape.signed_element = Some(depth);
    }
    Ok(key)
}

fn vector_axes(
    range: &mut Option<VectorRange>,
    inner: &[VectorRange],
    kind: Option<DigitalVariableKind>,
    span: Span,
    constants: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
) -> Result<std::sync::Arc<[Axis]>, ParseError> {
    Ok(if let Some(outer) = range {
        flatten_range(outer, inner, constants, time)?
    } else if !inner.is_empty() {
        return Err(error(span, "missing outer packed range"));
    } else if kind == Some(DigitalVariableKind::Integer) {
        Shape::integer(Unpacked::Rank(0)).axes
    } else {
        std::sync::Arc::from([])
    })
}

fn prepare_one(
    resolver: &mut Unroller<'_>,
    slot: usize,
    parameter: &mut ParameterDecl,
    inner: Option<Vec<VectorRange>>,
) -> Result<(), ParseError> {
    // Fold bounds against the processed prefix. Size patterns here, but
    // leave references in the authored defaults for the final rewrite.
    if !resolver.packed.is_empty() && parameter.dimensions.is_empty() {
        let mut definition = resolver.constants.definitions[slot].clone();
        resolver.substitute_range(&mut definition.packed_range);
        if let Some(value) = &mut definition.default {
            resolver.substitute(value);
        }
        resolver.constants.definitions[slot] = definition;
    }
    let Some(mut inner) = inner else {
        return Ok(());
    };
    if !parameter.dimensions.is_empty() {
        return parameter_arrays::prepare(resolver, slot, parameter, inner);
    }
    let scalar = inner.is_empty() && parameter.scalar_integral();
    let mut integer_range;
    let outer = if let Some(outer) = &mut parameter.packed_range {
        outer
    } else if parameter.type_is_explicit && parameter.param_type == ParamType::Integer {
        integer_range = crate::parser::digital_routines::fixed_range(31, parameter.span);
        &mut integer_range
    } else {
        return Err(error(parameter.span, "missing outer packed range"));
    };
    for range in std::iter::once(&mut *outer).chain(&mut inner) {
        resolver.substitute(&mut range.msb);
        resolver.substitute(&mut range.lsb);
    }
    let axes = if scalar {
        std::sync::Arc::from([])
    } else {
        flatten_range(outer, &inner, &resolver.constants, resolver.time_scale)?
    };
    resolver.constants.definitions[slot].packed_range = Some(outer.clone());
    resolver.packed.insert(
        parameter.name.clone(),
        Shape {
            axes,
            unpacked: Unpacked::Rank(0),
            two_state: parameter.sv_integral.is_some_and(|ty| ty.is_two_state()),
            usage: if inner.is_empty() {
                ShapeUse::PatternOnly
            } else {
                ShapeUse::Parameter
            },
            signed_element: None,
        },
    );
    if let Some(value) = &mut parameter.default
        && pattern::has_pattern(value)
    {
        resolver.packed_initializer(&parameter.name, value);
        let mut default = value.clone();
        resolver.substitute(&mut default);
        resolver.constants.definitions[slot].default = Some(default);
    }
    Ok(())
}

pub(super) fn flatten(
    module: &mut Module,
    constants: &DigitalConstants,
) -> Result<HashMap<SmolStr, Shape>, ParseError> {
    let packed = std::mem::take(&mut module.packed_rows);
    let unpacked = |dims: &[ArrayDimension]| {
        Unpacked::resolve(
            dims,
            module.needs_pattern_types,
            constants,
            module.time_scale,
        )
    };
    let mut shapes = HashMap::new();
    let nets = module.digital_nets.iter_mut().map(|decl| {
        (
            &decl.items,
            &mut decl.range,
            None,
            decl.nettype.is_some() && !decl.kind.bound_nettype(),
        )
    });
    let vars = module
        .digital_variables
        .iter_mut()
        .map(|decl| (&decl.items, &mut decl.range, Some(decl.kind), false));
    for (items, range, kind, deferred) in nets.chain(vars) {
        let Some(first) = items.first() else {
            continue;
        };
        let Some(inner) = packed.get(&first.name) else {
            continue;
        };
        if deferred {
            // An unbound type can add more axes after generate expansion.
            for item in items {
                module.packed_rows.insert(item.name.clone(), inner.clone());
            }
            continue;
        }
        let two_state = kind.is_some_and(DigitalVariableKind::is_two_state);
        let axes = vector_axes(range, inner, kind, first.span, constants, module.time_scale)?;
        let element = module
            .sv_types
            .as_deref()
            .and_then(|types| types.aliases.get(types.objects.get(&first.name)?));
        // Preserve the array shape even in the absence of a query.
        // A single record's waveform layout cannot cover all rows.
        if !inner.is_empty()
            && (module.queries_bits || element.is_some_and(|t| t.aggregate.is_some()))
        {
            let table = std::sync::Arc::make_mut(
                module
                    .packed_query_axes
                    .get_or_insert_with(Default::default),
            );
            let bounds: std::sync::Arc<[(i64, i64)]> = axes
                .iter()
                .map(|axis| (axis.range.msb, axis.range.lsb))
                .collect();
            for item in items {
                table.insert(item.name.clone(), bounds.clone());
            }
        }
        let signed_depth = element.and_then(|ty| {
            let depth = axes
                .len()
                .checked_sub(usize::from(ty.range.is_some()) + ty.inner.len())?;
            ty.signed_depth(depth)
        });
        for item in items {
            shapes.insert(
                item.name.clone(),
                Shape {
                    axes: axes.clone(),
                    unpacked: unpacked(&item.dimensions),
                    two_state,
                    usage: if inner.is_empty() {
                        ShapeUse::PatternOnly
                    } else {
                        ShapeUse::Data
                    },
                    signed_element: signed_depth.map(|n| n + item.dimensions.len()),
                },
            );
        }
    }
    for decl in &module.variables {
        if decl.var_type == VarType::Integer {
            for item in &decl.items {
                if packed.contains_key(&item.name) {
                    shapes.insert(
                        item.name.clone(),
                        Shape::integer(unpacked(&item.dimensions)),
                    );
                }
            }
        }
    }
    // A typed port and its corresponding storage declaration must see the
    // same specialized width. Keep individual axes on the source template.
    for port in &mut module.port_declarations {
        if let Some(shape) = port.names.first().and_then(|name| shapes.get(name))
            && shape.usage != ShapeUse::PatternOnly
            && let Some(range) = &mut port.range
        {
            let outer = shape.axes[0];
            let width = outer.range.width() * outer.stride;
            range.msb = integer(i64::from(width) - 1, range.span);
            range.lsb = integer(0, range.span);
        }
    }
    for input in module.clocking.iter().flat_map(|block| &block.signals) {
        if let Some(shape) = shapes.get(&input.source.name).cloned() {
            shapes.insert(input.storage.clone(), shape);
        }
    }
    Ok(shapes)
}

#[derive(Clone, Copy)]
enum Selection<'a> {
    Row(&'a Expression),
    Part(&'a Expression, &'a Expression),
    Indexed(&'a IndexedPartSelectExpr),
    Column(&'a ArraySelectExpr),
}

impl Selection<'_> {
    fn depth(self) -> usize {
        match self {
            Self::Row(_) | Self::Part(_, _) => 1,
            Self::Column(s) => 2 + s.additional_indices.len(),
            Self::Indexed(s) => 1 + s.indices.len(),
        }
    }
    fn single(self) -> bool {
        matches!(self, Self::Row(_))
            || matches!(self,Self::Column(s) if matches!(s.select,PackedSelect::Bit(_)))
    }
}

impl Unroller<'_> {
    fn packed_bound(&self, value: &Expression) -> Result<i64, ParseError> {
        // Locals keep their source spelling. Never turn a coordinate
        // such as a[i+1] into a fixed offset using a hidden parameter i.
        if !self.scoped_names.is_empty() && !self.constants.definitions.is_empty() {
            let mut local = false;
            crate::ast::visit_expression(value, &mut |expr| {
                local |= super::default_read(expr)
                    .is_some_and(|name| self.scoped_names.contains_key(name));
            });
            if local {
                return Err(error(value.span(), "a local coordinate is not constant"));
            }
        }
        bound(value, &self.constants, self.time_scale)
    }

    /// A selected subarray still has its declared inner axes. The flattened
    /// storage expression would lose these and present a normalized vector.
    pub(super) fn flatten_query(&self, function: &mut SystemFunction) {
        let bits = function.name == "$bits";
        if !bits && ArrayQuery::from_name(&function.name).is_none() {
            return;
        }
        let Some(operand) = function.args.first_mut() else {
            return;
        };
        // Bounds and replication counts can refer to an earlier packed
        // local. Turn a bare reference into the same fixed type query used
        // for literal types. Keep selections intact for index validation.
        if let Expression::Identifier(id) = &*operand
            && self.scoped_names.get(&id.name) == Some(&id.name)
            && let Some(shape) = self.packed.get(&id.name)
            && matches!(shape.usage, ShapeUse::Local | ShapeUse::PatternOnly)
            && shape.unpacked.len() == 0
        {
            let span = id.span;
            let ty = SystemFunction {
                name: BITS_TYPE.into(),
                args: shape
                    .axes
                    .iter()
                    .flat_map(|axis| [integer(axis.range.msb, span), integer(axis.range.lsb, span)])
                    .collect(),
                span,
            };
            if bits {
                *function = SystemFunction {
                    span: function.span,
                    ..ty
                };
            } else {
                *operand = Expression::SystemFunction(ty);
            }
            return;
        }
        if bits && self.constants.parameter_array_types.is_none() {
            return;
        }
        operand.visit_dimension_sources_mut(|source, inherited| {
            self.flatten_query_source(source, inherited, bits)
        });
    }

    fn flatten_query_source(&self, operand: &mut Expression, inherited: bool, bits: bool) {
        // Queries run before their operands are rewritten into bit selects.
        // Consult the active generate scope without renaming the operand yet.
        let lookup = |name: &SmolStr| self.packed.get(self.scoped_names.get(name).unwrap_or(name));
        let (name, depth, slice) = match &*operand {
            Expression::Identifier(id)
                if lookup(&id.name).is_some_and(|shape| {
                    matches!(
                        shape.usage,
                        ShapeUse::Parameter | ShapeUse::Local | ShapeUse::ArrayParameter(_)
                    )
                }) || self
                    .aggregates
                    .is_some_and(|a| a.member_origin(&id.name).is_some()) =>
            {
                (&id.name, 0, None)
            }
            Expression::ArrayAccess(a) => (&a.array, 1, None),
            Expression::Digital(DigitalExpr::ArraySelect(a)) => match &a.select {
                PackedSelect::Bit(_) => (&a.name, 2 + a.additional_indices.len(), None),
                PackedSelect::Part { msb, lsb } => (
                    &a.name,
                    1 + a.additional_indices.len(),
                    Some(Tail::Part(msb, lsb)),
                ),
            },
            Expression::Digital(DigitalExpr::PartSelect(s)) => {
                (&s.name, 0, Some(Tail::Part(&s.msb, &s.lsb)))
            }
            Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => {
                (&s.name, s.indices.len(), Some(Tail::Indexed(s)))
            }
            _ => return,
        };
        let Some(shape) = lookup(name) else {
            return;
        };
        // Query operands have not been renamed yet. A declaration in a
        // generated scope takes precedence over a module parameter.
        if shape.usage == ShapeUse::PatternOnly {
            return;
        }
        if matches!(
            shape.usage,
            ShapeUse::Parameter | ShapeUse::ArrayParameter(_)
        ) && (self.scoped_names.get(name) == Some(name) || self.bindings.contains_key(name))
        {
            return;
        }
        let parameter = matches!(shape.usage, ShapeUse::ArrayParameter(rank) if depth < rank);
        if bits && !parameter {
            return;
        }
        // An unpacked slice is still a query operand. Keep the original
        // declaration axes so lowering can check and apply the selection.
        let (consumed, slice) = if parameter {
            (depth, None)
        } else if depth < shape.unpacked.len() && shape.usage == ShapeUse::Local {
            (0, None)
        } else {
            let Some(consumed) = depth.checked_sub(shape.unpacked.len()) else {
                return;
            };
            if consumed == 0 && depth != 0 && slice.is_none() && shape.usage != ShapeUse::Local {
                return;
            }
            (consumed, slice)
        };
        let Some(rest) = shape.axes.get(consumed..) else {
            return;
        };
        // An innermost part-select in an expression is normalized.
        // A slice of rows still has the remaining packed axes.
        if inherited && slice.is_some() && rest.len() <= 1 {
            return;
        }
        let span = operand.span();
        // Ranges preserve the selected axis, including its direction. A
        // nonconstant indexed base names a type anchored at the relevant
        // end of the declared axis. Never evaluate the base for a query.
        let mut first = match slice {
            Some(Tail::Part(msb, lsb)) => {
                self.packed_bound(msb).ok().zip(self.packed_bound(lsb).ok())
            }
            Some(Tail::Indexed(s)) => {
                let Some(axis) = rest.first() else {
                    return;
                };
                let range = axis.range;
                let base = self.packed_bound(&s.base).unwrap_or_else(|_| {
                    if s.ascending {
                        range.msb.min(range.lsb)
                    } else {
                        range.msb.max(range.lsb)
                    }
                });
                let Some(width) = self
                    .packed_bound(&s.width)
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                else {
                    return;
                };
                crate::canonical_ir::digital::indexed_part_bounds(range, base, width, s.ascending)
            }
            _ => None,
        };
        // Keep the actual expression for name, rank and selector checks.
        let mut args = Vec::with_capacity(1 + 2 * rest.len());
        args.push(std::mem::replace(operand, integer(0, span)));
        for axis in rest {
            let (msb, lsb) = first.take().unwrap_or((axis.range.msb, axis.range.lsb));
            args.extend([integer(msb, span), integer(lsb, span)]);
        }
        *operand = Expression::SystemFunction(SystemFunction {
            name: if parameter {
                PARAMETER_SUBARRAY
            } else {
                PACKED_SUBARRAY
            }
            .into(),
            args,
            span,
        });
    }

    pub(super) fn flatten_read(&self, expression: &mut Expression) {
        let span = expression.span();
        let (name, selection) = match expression {
            Expression::Identifier(id)
                if self
                    .packed
                    .get(&id.name)
                    .is_some_and(|s| matches!(s.usage, ShapeUse::ArrayParameter(_))) =>
            {
                self.packed_error.borrow_mut().get_or_insert_with(|| {
                    error(
                        span,
                        "an unpacked parameter array requires an index on each unpacked dimension",
                    )
                });
                return;
            }
            Expression::ArrayAccess(access) => (&access.array, Selection::Row(&access.index)),
            Expression::Digital(DigitalExpr::PartSelect(select)) => {
                (&select.name, Selection::Part(&select.msb, &select.lsb))
            }
            Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => {
                (&select.name, Selection::Indexed(select))
            }
            Expression::Digital(DigitalExpr::ArraySelect(select)) => {
                (&select.name, Selection::Column(select))
            }
            _ => return,
        };
        if let Some(target) = self.flatten_selection(name, selection, span) {
            let shape = &self.packed[name];
            // A single coordinate selects one element, which can itself
            // be a packed array. A part select retains X padding instead.
            let mut read = Parser::lvalue_as_expression(&target);
            if selection.single() {
                if shape.two_state {
                    read = IntegralCastTarget::TwoStateElement.apply(read);
                }
                if shape.signed_element == Some(selection.depth()) {
                    read = IntegralCastTarget::SignedMember.apply(read);
                }
            }
            *expression = read;
        } else if selection.single()
            && self.packed.get(name).is_some_and(|shape| {
                shape.usage == ShapeUse::PatternOnly
                    && shape.signed_element == Some(selection.depth())
            })
        {
            // A named signed scalar needs no coordinate rewrite.
            *expression = IntegralCastTarget::SignedMember.apply(expression.clone());
        }
    }

    pub(super) fn flatten_write(&self, target: &mut DigitalLValue) {
        let span = target.span();
        let (name, selection) = match target {
            DigitalLValue::BitSelect { name, index, .. } => (&*name, Selection::Row(index)),
            DigitalLValue::PartSelect { name, msb, lsb, .. } => (&*name, Selection::Part(msb, lsb)),
            DigitalLValue::IndexedPartSelect(select) => (&select.name, Selection::Indexed(select)),
            DigitalLValue::ArraySelect(select) => (&select.name, Selection::Column(select)),
            _ => return,
        };
        if let Some(flat) = self.flatten_selection(name, selection, span) {
            *target = flat;
        }
    }

    fn flatten_selection(
        &self,
        name: &SmolStr,
        selection: Selection<'_>,
        span: Span,
    ) -> Option<DigitalLValue> {
        let shape = self.packed.get(name)?;
        // A range can slice an unpacked dimension too. Leave both indices
        // and slices on those axes to the array checker, including in
        // unevaluated queries on arrays of multidimensional packed elements.
        if shape.usage == ShapeUse::PatternOnly || selection.depth() <= shape.unpacked.len() {
            return None;
        }
        if let ShapeUse::ArrayParameter(rank) = shape.usage
            && selection.depth() < rank + usize::from(!selection.single())
        {
            self.packed_error.borrow_mut().get_or_insert_with(|| {
                error(
                    span,
                    "an unpacked parameter array requires an index on each unpacked dimension",
                )
            });
            return None;
        }
        let bound = |value: &Expression| self.packed_bound(value);
        let origin = self
            .aggregates
            .and_then(|access| access.member_origin(name));
        match shape.selection(name, selection, span, origin, bound) {
            Ok(value) => Some(value),
            Err(error) => {
                self.packed_error.borrow_mut().get_or_insert(error);
                None
            }
        }
    }
}

// A reversed constant part select is invalid in either dimension. Check
// it before flattening erases the declaration's original orientation.
fn check_direction(
    name: &str,
    range: VectorBounds,
    first: i64,
    last: i64,
    span: Span,
) -> Result<(), ParseError> {
    if first != last && (first > last) != (range.msb >= range.lsb) {
        return Err(ParseError::expected(
            format!(
                "a part select of '{name}' in the declared direction [{}:{}]",
                range.msb, range.lsb
            ),
            format!("[{first}:{last}]"),
            span,
        ));
    }
    Ok(())
}

// A dynamic index must be checked in the coordinate system where it
// was written. Clipping the final flat vector would allow an invalid
// inner coordinate to select a bit of the next row.
impl Axis {
    fn displacement(self, index: &Expression, span: Span) -> Expression {
        let range = self.range;
        let coordinate = Expression::SystemFunction(SystemFunction {
            name: PACKED_AXIS_INDEX.into(),
            args: vec![
                index.clone(),
                integer(range.msb, span),
                integer(range.lsb, span),
            ],
            span,
        });
        let normalized = if range.msb >= range.lsb {
            coordinate
        } else {
            binary(
                BinaryOp::Sub,
                integer(i64::from(range.width() - 1), span),
                coordinate,
                span,
            )
        };
        if self.stride == 1 {
            normalized
        } else {
            binary(
                BinaryOp::Mul,
                normalized,
                integer(i64::from(self.stride), span),
                span,
            )
        }
    }
}

enum Tail<'a> {
    One(&'a Expression),
    Part(&'a Expression, &'a Expression),
    Indexed(&'a IndexedPartSelectExpr),
}

impl Shape {
    fn selection(
        &self,
        name: &SmolStr,
        selection: Selection<'_>,
        span: Span,
        origin: Option<MemberOrigin<'_>>,
        bound: impl Fn(&Expression) -> Result<i64, ParseError>,
    ) -> Result<DigitalLValue, ParseError> {
        let mut coordinates = Vec::new();
        let tail = match selection {
            Selection::Row(x) => Tail::One(x),
            Selection::Part(a, b) => Tail::Part(a, b),
            Selection::Column(s) => {
                coordinates.push(s.index.as_ref());
                coordinates.extend(s.additional_indices.iter());
                match &s.select {
                    PackedSelect::Bit(bit) => Tail::One(bit),
                    PackedSelect::Part { msb, lsb } => Tail::Part(msb, lsb),
                }
            }
            Selection::Indexed(s) => {
                coordinates.extend(s.indices.iter());
                Tail::Indexed(s)
            }
        };
        let Some(packed) = coordinates.get(self.unpacked.len()..) else {
            return Err(error(
                span,
                "a packed slice must follow all unpacked coordinates",
            ));
        };
        let Some(&axis) = self.axes.get(packed.len()) else {
            return Err(error(span, "too many packed coordinates"));
        };
        let mut indices = coordinates[..self.unpacked.len()]
            .iter()
            .map(|x| (*x).clone())
            .collect::<Vec<_>>();
        let range = axis.range;
        let stride = i64::from(axis.stride);
        let (last, count, ascending) = match tail {
            Tail::One(index) => (index, 1, true),
            Tail::Part(a, b) => {
                let (left, right) = (bound(a)?, bound(b)?);
                check_direction(name, range, left, right, span)?;
                let diff = left.abs_diff(right);
                if diff >= u64::from(MAX_DIGITAL_VECTOR_WIDTH) {
                    return Err(error(span, "slice exceeds the vector width limit"));
                }
                (b, diff as i64 + 1, left >= right)
            }
            Tail::Indexed(s) => (s.base.as_ref(), bound(&s.width)?, s.ascending),
        };
        let width = count
            .checked_mul(stride)
            .filter(|n| (1..=i64::from(MAX_DIGITAL_VECTOR_WIDTH)).contains(n))
            .ok_or_else(|| error(span, "invalid width of a packed slice"))?;
        let mut fixed = 0i64;
        let mut prefix = origin.as_ref().map(|field| {
            let outer = self.axes[0];
            (field.offset, outer.range.width() * outer.stride)
        });
        let coerce = origin.as_ref().is_some_and(|field| field.coerce);
        let name = if let Some(field) = &origin {
            indices.extend(field.index.cloned());
            fixed = i64::from(field.offset);
            field.name
        } else {
            name
        };
        let mut terms = Vec::new();
        for (depth, (&coordinate, &dim)) in packed.iter().zip(self.axes.iter()).enumerate() {
            if let Ok(n) = bound(coordinate)
                && dim.range.contains(n)
            {
                fixed += dim.range.position_of(n) * i64::from(dim.stride);
            } else {
                // IEEE 1800-2017 11.5.3. Preserve the contiguous subarray
                // before the first runtime index, including inside a field.
                if depth != 0 && terms.is_empty() {
                    prefix = Some((fixed as u32, dim.range.width() * dim.stride));
                }
                terms.push(dim.displacement(coordinate, span));
            }
        }
        // Keep the generated tree logarithmic for high-rank arrays. A long
        // left-associated sum would make subsequent AST walks recursive in rank.
        let mut dynamic = if terms.is_empty() {
            None
        } else {
            fn sum(
                terms: &mut impl Iterator<Item = Expression>,
                count: usize,
                span: Span,
            ) -> Expression {
                if count == 1 {
                    return terms.next().unwrap();
                }
                let left = sum(terms, count / 2, span);
                let right = sum(terms, count - count / 2, span);
                binary(BinaryOp::Add, left, right, span)
            }
            let count = terms.len();
            Some(sum(&mut terms.into_iter(), count, span))
        };
        // An aggregate array read can already carry a checked member
        // select. Relocate its origin to the chosen element without
        // replacing the field's bounds by those of the entire row.
        if let Tail::Indexed(sel) = tail
            && let Some(field) = sel.member.as_deref()
            && !packed.is_empty()
        {
            let element = range.width() * axis.stride;
            let interval = match &field.offset {
                IndexedPartOrigin::Fixed(n) => IndexedPartField {
                    offset: *n,
                    width: field.bounds.0.abs_diff(field.bounds.1) as u32 + 1,
                    stride: element,
                },
                IndexedPartOrigin::Dynamic { expr, field } => {
                    let row = (**expr).clone();
                    dynamic = Some(match dynamic {
                        Some(outer) => binary(BinaryOp::Add, outer, row, span),
                        None => row,
                    });
                    let (offset, width) = field.map_or((0, element), |f| (f.offset, f.width));
                    IndexedPartField {
                        offset,
                        width,
                        stride: element,
                    }
                }
            };
            let offset = match dynamic {
                Some(row) => IndexedPartOrigin::Dynamic {
                    expr: Box::new(if fixed == 0 {
                        row
                    } else {
                        binary(BinaryOp::Add, row, integer(fixed, span), span)
                    }),
                    field: Some(interval),
                },
                None => IndexedPartOrigin::Fixed(fixed as u32 + interval.offset),
            };
            return Ok(DigitalLValue::IndexedPartSelect(IndexedPartSelectExpr {
                name: name.clone(),
                indices,
                member: Some(Box::new(IndexedPartMember {
                    offset,
                    ..field.clone()
                })),
                base: sel.base.clone(),
                width: sel.width.clone(),
                ascending: sel.ascending,
                span,
            }));
        }
        let mut member = None;
        let descending = range.msb >= range.lsb;
        let adjustment = if ascending == descending {
            0
        } else {
            stride - width
        };
        let known = bound(last).ok();
        let offset = known
            .and_then(|start| range.position_of(start).checked_mul(stride))
            .and_then(|position| position.checked_add(adjustment));
        let extent = i64::from(range.width()) * stride;
        if let Some(offset) = offset.filter(|&p| p >= 0 && p <= extent - width) {
            fixed += offset;
        } else if count == 1 {
            if !packed.is_empty() && dynamic.is_none() {
                prefix = Some((fixed as u32, extent as u32));
            }
            let displacement = axis.displacement(last, span);
            dynamic = Some(match dynamic {
                Some(old) => binary(BinaryOp::Add, old, displacement, span),
                None => displacement,
            });
        } else {
            // A varying inner slice is clipped to this contiguous subarray.
            // Its base remains signed so negative indices can overlap bit zero.
            if !packed.is_empty() || origin.is_some() {
                member = Some(Box::new(IndexedPartMember {
                    bounds: (extent - 1, 0),
                    offset: match dynamic.take() {
                        None => IndexedPartOrigin::Fixed(fixed as u32),
                        Some(origin) => {
                            if let Some((offset, _)) = prefix {
                                fixed -= i64::from(offset);
                            }
                            let origin = if fixed == 0 {
                                origin
                            } else {
                                binary(BinaryOp::Add, origin, integer(fixed, span), span)
                            };
                            IndexedPartOrigin::Dynamic {
                                expr: Box::new(origin),
                                field: prefix.map(|(offset, width)| IndexedPartField {
                                    offset,
                                    width,
                                    stride: 0,
                                }),
                            }
                        }
                    },
                    coerce,
                }));
                fixed = 0;
            }
            let index = Expression::SystemFunction(SystemFunction {
                name: PACKED_ROW_INDEX.into(),
                args: vec![last.clone()],
                span,
            });
            let origin = integer(range.lsb, span);
            let row = if descending {
                binary(BinaryOp::Sub, index, origin, span)
            } else {
                binary(BinaryOp::Sub, origin, index, span)
            };
            dynamic = Some(if stride == 1 {
                row
            } else {
                binary(BinaryOp::Mul, row, integer(stride, span), span)
            });
            fixed += adjustment;
        }

        // Static selectors remain constants for the net-driver planner.
        if member.is_none()
            && (coerce || dynamic.is_some())
            && let Some((offset, bits)) = prefix
        {
            member = Some(Box::new(IndexedPartMember {
                bounds: (i64::from(bits) - 1, 0),
                offset: IndexedPartOrigin::Fixed(offset),
                coerce,
            }));
            fixed -= i64::from(offset);
        }
        if member.is_none() && dynamic.is_none() && indices.is_empty() {
            return Ok(DigitalLValue::PartSelect {
                name: name.clone(),
                msb: Box::new(integer(fixed + width - 1, span)),
                lsb: Box::new(integer(fixed, span)),
                span,
            });
        }
        let base = match dynamic {
            Some(expr) if fixed != 0 => binary(BinaryOp::Add, expr, integer(fixed, span), span),
            Some(expr) => expr,
            None => integer(fixed, span),
        };
        Ok(DigitalLValue::IndexedPartSelect(IndexedPartSelectExpr {
            member,
            name: name.clone(),
            indices,
            base: Box::new(base),
            width: Box::new(integer(width, span)),
            ascending: true,
            span,
        }))
    }
}
