//! SystemVerilog fixed-size type queries. Elaboration resolves object
//! dimensions, while operators use the same self-determined shape as a
//! process expression. No operand is evaluated or added to sensitivity.
use super::expressions::{Shape, Shapes};
use super::*;
use crate::ast::{BITS_TYPE, DigitalExpr, ParameterArrayType, RangeSelection, SystemFunction};
use crate::numeric_literal::NumericLiteralValue::Integer;
use crate::semantic::bits::{Object, PackedRanges};

mod dimensions;
mod domain;
pub(super) use dimensions::{check_foreach, lower as lower_dimensions};

#[derive(Clone)]
pub(super) struct Layout {
    pub(super) named: Option<crate::ast::SvIntegralType>,
    writable: bool,
    pub(super) two_state: bool,
    element: Shape,
    packed: Vec<VectorBounds>,
    dimensions: Vec<VectorBounds>,
}

fn extent(left: i64, right: i64) -> Option<u32> {
    u32::try_from(left.abs_diff(right)).ok()?.checked_add(1)
}

impl Object {
    pub(super) fn bounds(&self) -> impl Iterator<Item = &Expression> {
        // Before specialization a packed struct or union still depends on
        // its member ranges. Include them in normal constant cycle checks.
        let mut members = Vec::new();
        let ranges: &[crate::ast::VectorRange] = match &self.packed {
            PackedRanges::Declared(ranges) => ranges,
            PackedRanges::Resolved(_) => &[],
            PackedRanges::Aggregate(data) => {
                let mut pending = vec![data.as_ref()];
                while let Some(ty) = pending.pop() {
                    members.extend(ty.range.iter().chain(&ty.inner));
                    if let Some(aggregate) = &ty.aggregate {
                        for field in &aggregate.fields {
                            members.extend(&field.packed);
                            if let crate::ast::SvTypeSpec::Integral(nested) = &field.ty {
                                pending.push(nested);
                            }
                        }
                    }
                }
                &[]
            }
        };
        ranges
            .iter()
            .chain(members)
            .flat_map(|range| [&range.msb, &range.lsb])
            .chain(self.unpacked.iter().flat_map(|d| [&d.start, &d.end]))
    }

    pub(super) fn layout(
        &self,
        resolved: &ResolvedConstants,
        time_scale: crate::time_scale::ModuleTimeScale,
    ) -> Option<Layout> {
        let bound = |expr: &Expression| match constants::scalar(expr, resolved, time_scale)? {
            Integer(n) => Some(n),
            _ => None,
        };
        let mut width = self.width;
        let count = match &self.packed {
            PackedRanges::Declared(ranges) => ranges.len(),
            PackedRanges::Resolved(axes) => axes.len(),
            PackedRanges::Aggregate(_) => 1,
        };
        let mut packed = Vec::with_capacity(count);
        if width > 1 && !self.real {
            packed.push(VectorBounds {
                msb: i64::from(width) - 1,
                lsb: 0,
            });
        }
        for index in 0..count {
            let (msb, lsb) = match &self.packed {
                PackedRanges::Declared(ranges) => {
                    (bound(&ranges[index].msb)?, bound(&ranges[index].lsb)?)
                }
                PackedRanges::Resolved(axes) => axes[index],
                PackedRanges::Aggregate(data) => {
                    let bounds = crate::semantic::packages::aggregates::query_range(data, bound)?;
                    (bounds.msb, bounds.lsb)
                }
            };
            width = width.checked_mul(extent(msb, lsb)?)?;
            packed.push(VectorBounds { msb, lsb });
            if width > crate::semantic::MAX_DIGITAL_VECTOR_WIDTH {
                return None;
            }
        }
        let mut dimensions = Vec::with_capacity(self.unpacked.len());
        for dimension in &self.unpacked {
            let end = bound(&dimension.end)?;
            let (msb, lsb) = if dimension.by_size {
                u32::try_from(end).ok().filter(|n| *n > 0)?;
                (0, end - 1)
            } else {
                (bound(&dimension.start)?, end)
            };
            extent(msb, lsb)?;
            dimensions.push(VectorBounds { msb, lsb });
        }
        Some(Layout {
            named: self.named,
            writable: self.writable,
            two_state: self.two_state,
            element: Shape {
                width,
                signed: self.signed,
                short: false,
                real: self.real,
            },
            packed,
            dimensions,
        })
    }
}

fn object(expression: &Expression) -> Option<(&str, usize)> {
    match expression {
        Expression::Identifier(id) => Some((&id.name, 0)),
        Expression::ArrayAccess(a) => Some((&a.array, 1)),
        // A packed part-select is itself a vector with normalized bounds.
        // Only single indices consume declaration axes.
        Expression::Digital(DigitalExpr::ArraySelect(a))
            if matches!(a.select, crate::ast::PackedSelect::Bit(_)) =>
        {
            Some((&a.name, 2 + a.additional_indices.len()))
        }
        _ => None,
    }
}

/// Distinguish a type cast from a size cast only after the identifier
/// has been bound. A numeric size preserves the operand's domain and sign.
pub(super) fn named_cast(
    lowerer: &ProcessLowerer<'_>,
    expr: &Expression,
) -> Option<(Shape, crate::ast::SvIntegralType)> {
    let (layout, ty) = named_cast_layout(lowerer, expr)?;
    Some((layout.element, ty))
}

fn named_cast_layout<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    expr: &Expression,
) -> Option<(&'a Layout, crate::ast::SvIntegralType)> {
    let Expression::Identifier(id) = expr else {
        return None;
    };
    let layout = lowerer.constants.layouts.get(&id.name)?;
    layout
        .dimensions
        .is_empty()
        .then_some((layout, layout.named?))
}

/// Constant evaluation has no signal storage. Only supply an object's type,
/// never a value that could be mistaken for a parameter.
pub(super) fn declared_shape(
    lowerer: &ProcessLowerer<'_>,
    expression: &Expression,
) -> Option<Shape> {
    let (name, consumed) = object(expression)?;
    let layout = lowerer.constants.layouts.get(name)?;
    (consumed <= layout.dimensions.len() && lowerer.lookup_local(name).is_none())
        .then_some(layout.element)
}

fn unpacked_rank(lowerer: &ProcessLowerer<'_>, name: &str) -> usize {
    if lowerer.lookup_local(name).is_none()
        && let Some(layout) = lowerer.constants.layouts.get(name)
    {
        layout.dimensions.len()
    } else {
        lowerer.array_rank(name)
    }
}

// Parameter and generate expressions have no writable signal slots. An
// unevaluated output argument still has to name variable storage.
fn writable_argument(lowerer: &ProcessLowerer<'_>, argument: &Expression) -> bool {
    let Some(target) = crate::semantic::digital_routines::expression_as_lvalue(argument) else {
        return false;
    };
    target.written_names().into_iter().all(|(name, _)| {
        if let Some(id) = lowerer.lookup_local(name) {
            return lowerer.locals[usize::from(id)].const_lifetime.is_none();
        }
        lowerer
            .constants
            .layouts
            .get(name)
            .is_some_and(|object| object.writable)
    })
}

// Shape inference uses a one-bit placeholder on a malformed operand. An
// unevaluated query must still reject that operand, especially in a parameter
// default where ordinary procedural name checks cannot run.
fn valid_operand(lowerer: &ProcessLowerer<'_>, shapes: &Shapes, operand: &Expression) -> bool {
    use crate::ast::{BinaryOp, IntegralCastTarget, UnaryOp};
    let known = |name: &str| {
        lowerer.lookup_local(name).is_some()
            || lowerer.index.contains_key(name)
            || lowerer.constants.contains(name)
            || lowerer.constants.layouts.contains_key(name)
            || lowerer.analog_variables.contains_key(name)
    };
    // An unevaluated operand needs the same scalar or integral inputs
    // as the operator would consume during execution.
    let scalar = |value: &Expression| {
        value.query_arms().all(|arm| {
            if matches!(arm, Expression::SystemFunction(call) if call.name == crate::ast::PARAMETER_SUBARRAY) {
                return false;
            }
            let Some(arm) = query_source(arm) else {
                return false;
            };
            let target = match arm {
                Expression::Digital(node) => node
                    .range_selection()
                    .map(|(name, used, _)| (name.as_str(), used))
                    .or_else(|| object(arm)),
                _ => object(arm),
            };
            target.is_none_or(|(name, used)| used >= unpacked_rank(lowerer, name))
        })
    };
    // Only slices of a partially indexed multidimensional array need
    // this membership check. Build it once, even for nested conditionals.
    let mut arms = None;
    let mut query_result = |value: &Expression| {
        std::ptr::eq(value, operand)
            || arms
                .get_or_insert_with(|| {
                    operand
                        .query_arms()
                        .filter_map(query_source)
                        .map(std::ptr::from_ref)
                        .collect::<HashSet<_>>()
                })
                .contains(&std::ptr::from_ref(value))
    };
    let integral = |value: &Expression| scalar(value) && !shapes.get(value).real;
    let comparable = |left: &Expression, right: &Expression| {
        operand_type(lowerer, shapes, left)
            .zip(operand_type(lowerer, shapes, right))
            .and_then(|(a, b)| a.compatible(&b, lowerer))
            == Some(true)
    };
    // A cast to a data type may convert a fixed array as a bit stream
    // only when the destination has exactly the same bit count.
    let castable = |source: &Expression, width: u32| {
        scalar(source)
            || operand_type(lowerer, shapes, source).and_then(|ty| bit_count(lowerer, ty))
                == Some(width)
    };
    // A query has no assignment context of its own. In an unevaluated
    // function call, only the input formals supply one to their arguments.
    let mut pattern_widths = HashMap::<*const Expression, u32>::new();
    let mut valid = true;
    crate::ast::visit_expression_while(operand, &mut |value| {
        valid &= match value {
            Expression::Identifier(id) => known(&id.name),
            Expression::Unary(op) => match op.op {
                UnaryOp::BitNot => integral(&op.operand),
                _ => scalar(&op.operand),
            },
            Expression::Binary(op) => match op.op {
                BinaryOp::BitAnd
                | BinaryOp::BitOr
                | BinaryOp::BitXor
                | BinaryOp::Shl
                | BinaryOp::Shr => integral(&op.left) && integral(&op.right),
                BinaryOp::Eq | BinaryOp::Ne => comparable(&op.left, &op.right),
                _ => scalar(&op.left) && scalar(&op.right),
            },
            Expression::Digital(DigitalExpr::CaseEquality(op)) => comparable(&op.left, &op.right),
            Expression::Digital(DigitalExpr::WildcardEquality(op)) => {
                integral(&op.left) && integral(&op.right)
            }
            Expression::Digital(DigitalExpr::Reduction(op)) => integral(&op.operand),
            Expression::Digital(DigitalExpr::Xnor(op)) => integral(&op.left) && integral(&op.right),
            Expression::Digital(DigitalExpr::ArithmeticShiftRight(op)) => {
                integral(&op.left) && integral(&op.right)
            }
            Expression::Conditional(branch) => {
                if let Some(width) = pattern_widths.remove(&std::ptr::from_ref(value)) {
                    pattern_widths.insert(&*branch.then_expr, width);
                    pattern_widths.insert(&*branch.else_expr, width);
                }
                scalar(&branch.condition)
            }
            Expression::ArrayLiteral(literal) if literal.assignment_pattern => pattern_widths
                .remove(&std::ptr::from_ref(value))
                .is_some_and(|width| {
                    if let Some(keys) = literal.keys.as_deref() {
                        matches!(keys, [key] if key == "default")
                    } else {
                        shapes.group_width(&literal.elements) == Some(width)
                    }
                }),
            Expression::ArrayLiteral(literal) => {
                shapes.group_width(&literal.elements).is_some()
                    && expressions::children(value).into_iter().all(integral)
            }
            Expression::ArrayAccess(access) => known(&access.array) && integral(&access.index),
            Expression::Digital(DigitalExpr::ArraySelect(access)) => {
                let mut rank = unpacked_rank(lowerer, &access.name);
                let coordinates = 1 + access.additional_indices.len();
                if coordinates > rank
                    && let Some(ty) = parameter_array(lowerer, &access.name)
                    && query_result(value)
                {
                    rank = ty.extents.len();
                }
                known(&access.name)
                    && access.children().into_iter().all(integral)
                    && match &access.select {
                        crate::ast::PackedSelect::Bit(_) => coordinates <= rank,
                        crate::ast::PackedSelect::Part { msb, lsb } => {
                            (coordinates == rank || (coordinates < rank && query_result(value)))
                                && shapes
                                    .constant(msb)
                                    .zip(shapes.constant(lsb))
                                    .and_then(|(hi, lo)| ProcessLowerer::bounded_part_width(hi, lo))
                                    .is_some()
                        }
                    }
            }
            Expression::Digital(DigitalExpr::IntegralCast(c)) => match &c.target {
                IntegralCastTarget::Integral(_)
                | IntegralCastTarget::Integer
                | IntegralCastTarget::Time => castable(&c.operand, shapes.get(value).width),
                IntegralCastTarget::Width(w) if named_cast(lowerer, w).is_some() => {
                    castable(&c.operand, shapes.get(value).width)
                }
                IntegralCastTarget::Width(w) => {
                    !shapes.get(w).real && shapes.indexed_width(w).is_some() && integral(&c.operand)
                }
                IntegralCastTarget::Signing(_) => integral(&c.operand),
                _ => true,
            },
            Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => {
                known(&s.name)
                    && s.indices.iter().all(integral)
                    && integral(&s.base)
                    && integral(&s.width)
                    && shapes.indexed_width(&s.width).is_some()
            }
            Expression::Digital(DigitalExpr::PartSelect(s)) => {
                known(&s.name)
                    && shapes
                        .constant(&s.msb)
                        .zip(shapes.constant(&s.lsb))
                        .and_then(|(hi, lo)| ProcessLowerer::bounded_part_width(hi, lo))
                        .is_some()
            }
            Expression::Digital(node) => node.base_name().is_none_or(|name| known(name)),
            Expression::Call(call) => {
                if let Some(sig) = lowerer.user_function(call) {
                    sig.params.len() == call.args.len()
                        && sig.params.iter().zip(&call.args).all(
                            |((direction, shape), argument)| {
                                if *direction != crate::ast::PortDirection::Input {
                                    return !lowerer.constant_expression
                                        || writable_argument(lowerer, argument);
                                }
                                if shape.packed && crate::parser::assignment_pattern(argument) {
                                    pattern_widths.insert(argument, shape.width());
                                }
                                true
                            },
                        )
                } else {
                    super::super::digital_value::DigitalMathFunction::from_ams_name(&call.name)
                        .is_some_and(|function| function.arity() == call.args.len())
                }
            }
            Expression::SystemFunction(call) => {
                use super::super::digital::{DigitalSystemCallKind, DigitalTimeQuery};
                let argc = call.args.len();
                if call.name == BITS_TYPE {
                    type_width(shapes, call).is_some()
                } else if let Some(query) =
                    super::super::digital_value::BitQuery::from_name(&call.name)
                {
                    query.accepts(argc) && call.args.iter().all(|arg| !shapes.get(arg).real)
                } else if call.expression_step().is_some() {
                    // The operand is type-checked but never lowered.
                    argc == 1
                        && (lowerer.constant_expression || !lowerer.calls.stack.is_empty())
                        && crate::semantic::digital_routines::expression_as_lvalue(&call.args[0])
                            .is_some_and(|lv| !matches!(lv, DigitalLValue::Concat { .. }))
                } else if let Some(arity) = call.digital_pure_arity() {
                    argc == arity
                        && (!matches!(call.name.as_str(), "$signed" | "$unsigned")
                            || integral(&call.args[0]))
                } else if matches!(call.name.as_str(), "$realtobits" | "$bitstoreal" | "$size") {
                    argc == 1
                } else if DigitalTimeQuery::from_name(&call.name).is_some() {
                    argc == 0
                } else {
                    DigitalSystemCallKind::from_name(&call.name).is_some_and(|kind| {
                        let (min, max) = kind.arity();
                        kind.is_function() && argc >= min && max.is_none_or(|n| argc <= n)
                    })
                }
            }
            _ => true,
        };
        valid
    });
    valid
}

fn type_width(shapes: &Shapes, call: &SystemFunction) -> Option<u32> {
    let mut width = 1u32;
    for pair in call.args.chunks_exact(2) {
        if shapes.get(&pair[0]).real || shapes.get(&pair[1]).real {
            return None;
        }
        width = width.checked_mul(extent(
            shapes.constant(&pair[0])?,
            shapes.constant(&pair[1])?,
        )?)?;
    }
    (width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH).then_some(width)
}

struct QueryOperand<'a> {
    element: Shape,
    object: Option<(&'a str, usize)>,
    // A slice replaces one unpacked dimension. The remaining dimensions
    // begin just after that axis, whether or not its base was constant.
    first: Option<VectorBounds>,
    parameter: Option<&'a ParameterArrayType>,
}

impl QueryOperand<'_> {
    fn is_array(&self, lowerer: &ProcessLowerer<'_>) -> bool {
        self.first.is_some()
            || self.parameter.is_some()
            || self
                .object
                .is_some_and(|(name, consumed)| consumed < unpacked_rank(lowerer, name))
    }

    // Equivalent fixed arrays have matching element types and equal
    // lengths at every level. Bounds and directions come from the first arm.
    fn array_shape<'a>(
        &'a self,
        lowerer: &'a ProcessLowerer<'_>,
    ) -> Option<(bool, impl Iterator<Item = u64> + 'a)> {
        let (name, consumed) = self.object?;
        let layout = lowerer
            .constants
            .layouts
            .get(name)
            .filter(|_| self.parameter.is_none() && lowerer.lookup_local(name).is_none());
        let declared = layout.map_or(&[][..], |l| l.dimensions.as_slice());
        let live = if layout.is_none() && self.parameter.is_none() {
            lowerer.array_dimensions(name)?
        } else {
            &[]
        };
        let (two_state, parameter) = if let Some(ty) = self.parameter {
            (ty.two_state, ty.extents.as_ref())
        } else {
            (
                layout.map_or_else(|| lowerer.two_state_name(name), |l| l.two_state),
                &[][..],
            )
        };
        let extent = |b: VectorBounds| b.msb.abs_diff(b.lsb);
        let axes = declared
            .iter()
            .copied()
            .map(extent)
            .chain(live.iter().map(|&(left, right)| left.abs_diff(right)))
            .chain(parameter.iter().map(|&n| u64::from(n - 1)))
            .skip(consumed);
        Some((two_state, self.first.into_iter().map(extent).chain(axes)))
    }

    // Whole unpacked elements have the enum type. Selecting into a
    // packed enum instead yields an ordinary integral value.
    fn enum_origin(&self, lowerer: &ProcessLowerer<'_>, arm: Option<&Expression>) -> Option<Span> {
        let enums = lowerer.constants.enums.as_ref()?;
        if let Some((name, consumed)) = self.object {
            let &span = enums.get(name)?;
            return (lowerer.lookup_local(name).is_none()
                && (consumed == 0 || consumed <= unpacked_rank(lowerer, name)))
            .then_some(span);
        }
        if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = query_source(arm?)?
            && let crate::ast::IntegralCastTarget::Width(ty) = &cast.target
            && let Expression::Identifier(id) = ty.as_ref()
            && named_cast_layout(lowerer, ty).is_some()
        {
            return enums.get(&id.name).copied();
        }
        None
    }

    fn compatible(&self, other: &Self, lowerer: &ProcessLowerer<'_>) -> Option<bool> {
        let a_array = self.is_array(lowerer);
        let b_array = other.is_array(lowerer);
        if !a_array || !b_array {
            return Some(a_array == b_array);
        }
        if self.enum_origin(lowerer, None) != other.enum_origin(lowerer, None) {
            return Some(false);
        }
        let (a, left) = self.array_shape(lowerer)?;
        let (b, right) = other.array_shape(lowerer)?;
        Some(
            a == b
                && self.element.width == other.element.width
                && self.element.signed == other.element.signed
                && self.element.real == other.element.real
                && self.element.short == other.element.short
                && left.eq(right),
        )
    }
}

fn query_operand<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &'a Expression,
) -> Option<QueryOperand<'a>> {
    if !valid_operand(lowerer, shapes, operand) {
        return None;
    }
    operand_type(lowerer, shapes, operand)
}

fn operand_type<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &'a Expression,
) -> Option<QueryOperand<'a>> {
    if matches!(operand, Expression::Conditional(_)) {
        let mut arms = operand.query_arms();
        let first = direct_operand(lowerer, shapes, arms.next()?)?;
        for arm in arms {
            if !first.compatible(&direct_operand(lowerer, shapes, arm)?, lowerer)? {
                return None;
            }
        }
        if first.is_array(lowerer) {
            return Some(first);
        }
    }
    direct_operand(lowerer, shapes, operand)
}

fn query_source(operand: &Expression) -> Option<&Expression> {
    if let Expression::SystemFunction(call) = operand
        && call.is_subarray()
    {
        call.args.first()
    } else {
        Some(operand)
    }
}

fn parameter_array<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    name: &str,
) -> Option<&'a ParameterArrayType> {
    lowerer
        .constants
        .parameter_array_types
        .as_ref()?
        .get(name)
        .filter(|_| lowerer.lookup_local(name).is_none())
}

// The marker preserves source coordinates even though the parameter's
// executable value is packed. Require the specialized array type here.
fn parameter_operand<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    shapes: &Shapes,
    call: &'a SystemFunction,
) -> Option<QueryOperand<'a>> {
    let source = call.args.first()?;
    let (name, depth, first) = if let Expression::Digital(node) = source
        && let Some((name, used, select)) = node.range_selection()
    {
        let axis = VectorBounds {
            msb: shapes.constant(call.args.get(1)?)?,
            lsb: shapes.constant(call.args.get(2)?)?,
        };
        (
            name.as_str(),
            used,
            Some(slice_range(lowerer, shapes, axis, select)?),
        )
    } else {
        let (name, consumed) = object(source)?;
        (name, consumed, None)
    };
    let ty = parameter_array(lowerer, name).filter(|ty| depth < ty.extents.len())?;
    Some(QueryOperand {
        element: Shape {
            width: ty.width,
            signed: ty.signed,
            real: false,
            short: false,
        },
        object: Some((name, depth + usize::from(first.is_some()))),
        first,
        parameter: Some(ty),
    })
}

fn direct_operand<'a>(
    lowerer: &'a ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &'a Expression,
) -> Option<QueryOperand<'a>> {
    if let Expression::SystemFunction(call) = operand
        && call.name == crate::ast::PARAMETER_SUBARRAY
    {
        return parameter_operand(lowerer, shapes, call);
    }
    let operand = query_source(operand)?;
    if let Expression::Digital(node) = operand
        && let Some((name, consumed, select)) = node.range_selection()
    {
        let target = if lowerer.lookup_local(name).is_none()
            && let Some(layout) = lowerer.constants.layouts.get(name)
        {
            layout
                .dimensions
                .get(consumed)
                .map(|&dim| (dim, layout.element))
        } else if let Some(&(msb, lsb)) = lowerer
            .array_dimensions(name)
            .and_then(|dims| dims.get(consumed))
        {
            let element = if let Some(id) = lowerer.frame_array(name) {
                Shape {
                    width: lowerer.local_width(id),
                    signed: lowerer.local_signed(id),
                    short: false,
                    real: lowerer.local_is_real(id),
                }
            } else {
                let id = lowerer.digital_array(name)?.base;
                Shape {
                    width: lowerer.width_of(id),
                    signed: lowerer.signed_signal(id),
                    short: false,
                    real: lowerer.real_signal(id),
                }
            };
            Some((VectorBounds { msb, lsb }, element))
        } else {
            None
        };
        if let Some((axis, element)) = target {
            return Some(QueryOperand {
                element,
                object: Some((name, consumed + 1)),
                first: Some(slice_range(lowerer, shapes, axis, select)?),
                parameter: None,
            });
        }
    }
    // A typedef has no executable signal slot. Its bound declaration
    // supplies the same shape in live code as during specialization.
    Some(QueryOperand {
        element: declared_shape(lowerer, operand).unwrap_or_else(|| shapes.get(operand)),
        object: object(operand),
        first: None,
        parameter: None,
    })
}

fn slice_range(
    lowerer: &ProcessLowerer<'_>,
    shapes: &Shapes,
    axis: VectorBounds,
    select: RangeSelection<'_>,
) -> Option<VectorBounds> {
    let ascending = axis.msb < axis.lsb;
    Some(match select {
        RangeSelection::Fixed(left, right) => {
            let msb = shapes.constant(left)?;
            let lsb = shapes.constant(right)?;
            if msb != lsb && (msb < lsb) != ascending {
                return None;
            }
            extent(msb, lsb)?;
            VectorBounds { msb, lsb }
        }
        RangeSelection::Indexed(s) => {
            let delta = i64::from(shapes.indexed_width(&s.width)?) - 1;
            // A nonconstant base is unevaluated. Anchor the static range
            // at the low (+:) or high (-:) limit of the declared dimension.
            let base = lowerer.constant(&s.base).unwrap_or_else(|| {
                if s.ascending {
                    axis.msb.min(axis.lsb)
                } else {
                    axis.msb.max(axis.lsb)
                }
            });
            let (lo, hi) = if s.ascending {
                (base, base.checked_add(delta)?)
            } else {
                (base.checked_sub(delta)?, base)
            };
            if ascending {
                VectorBounds { msb: lo, lsb: hi }
            } else {
                VectorBounds { msb: hi, lsb: lo }
            }
        }
    })
}

fn count(lowerer: &ProcessLowerer<'_>, shapes: &Shapes, call: &SystemFunction) -> Option<u32> {
    if call.name == BITS_TYPE {
        return type_width(shapes, call);
    }
    let [operand] = call.args.as_slice() else {
        return None;
    };
    bit_count(lowerer, query_operand(lowerer, shapes, operand)?)
}

fn bit_count(lowerer: &ProcessLowerer<'_>, target: QueryOperand<'_>) -> Option<u32> {
    let mut width = if target.element.real {
        // A scalar real has a 64-bit representation. An array of reals is
        // not a bit-stream type (IEEE 1800-2017 6.24.3 and 20.6.2).
        if target.is_array(lowerer) {
            return None;
        }
        if target.element.short { 32 } else { 64 }
    } else {
        target.element.width
    };
    if let Some(axis) = target.first {
        width = width.checked_mul(extent(axis.msb, axis.lsb)?)?;
    }
    if let Some((name, consumed)) = target.object {
        if let Some(parameter) = target.parameter {
            for &n in parameter.extents.get(consumed..)? {
                width = width.checked_mul(n)?;
            }
        } else if consumed == 0
            && let Some(array) = lowerer.digital_array(name)
        {
            width = width.checked_mul(array.len)?;
        } else if let Some(dimensions) = lowerer.array_dimensions(name) {
            for &(left, right) in dimensions.iter().skip(consumed) {
                width = width.checked_mul(extent(left, right)?)?;
            }
        } else if lowerer.lookup_local(name).is_none()
            && let Some(layout) = lowerer.constants.layouts.get(name)
        {
            for dim in layout.dimensions.iter().skip(consumed) {
                width = width.checked_mul(extent(dim.msb, dim.lsb)?)?;
            }
        }
    }
    (width > 0 && width <= i32::MAX as u32).then_some(width)
}

pub(super) fn lower(
    lowerer: &mut ProcessLowerer<'_>,
    shapes: &Shapes,
    call: &SystemFunction,
) -> ValueId {
    let Some(width) = count(lowerer, shapes, call) else {
        lowerer.error("`$bits` needs a fixed-size object, expression or integral type with bounded constant dimensions", call.span);
        return lowerer.unknown(32);
    };
    lowerer.builder.push_leaf(
        CfgValueType::FourState { width: 32 },
        CfgValueKind::FourStateConstant(FourStateValue::from_u64(32, u64::from(width))),
    )
}
