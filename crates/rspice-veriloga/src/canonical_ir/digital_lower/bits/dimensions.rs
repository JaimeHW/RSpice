//! Static rank and direction metadata stays out of the runtime signal
//! representation. Variable dimension indices select among the same facts.
use super::domain::{two_state_control, two_state_object};
use super::*;
use crate::ast::ArrayQuery;

#[derive(Default, PartialEq, Eq)]
struct Dimensions {
    ranges: Vec<VectorBounds>,
    unpacked: usize,
}

impl Dimensions {
    fn normalize_packed(&mut self, width: u32) {
        // A one-bit vector stays a vector. A scalar has no axes.
        if !self.ranges.is_empty() {
            self.ranges.truncate(1);
            self.ranges[0] = VectorBounds {
                msb: i64::from(width) - 1,
                lsb: 0,
            };
        }
    }

    fn extend_unpacked(&mut self, lowerer: &ProcessLowerer<'_>, name: &str, consumed: usize) {
        if let Some(unpacked) = lowerer.array_dimensions(name) {
            self.ranges.extend(
                unpacked
                    .iter()
                    .skip(consumed)
                    .map(|&(msb, lsb)| VectorBounds { msb, lsb }),
            );
            self.unpacked = self.ranges.len();
        }
    }
}

fn bounds(
    lowerer: &ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &Expression,
) -> Option<Dimensions> {
    // Check the entire expression, including an unevaluated shift or
    // exponent. A packed subarray annotates its source with packed axes,
    // leaving the remaining unpacked bounds in the source's local storage.
    let mut target = query_operand(lowerer, shapes, operand)?;
    if target.element.real && !target.is_array(lowerer) {
        return None;
    }
    let mut operators = Operators::default();
    let mut source = operators.source(lowerer, shapes, operand);
    if !std::ptr::eq(source, operand) {
        target.object = object(query_source(source)?);
        if target.is_array(lowerer) {
            return None;
        }
    }
    let mut dims = Dimensions::default();
    if matches!(source, Expression::Conditional(_)) && target.is_array(lowerer) {
        // Equivalent unpacked choices use the first arm's declared axes.
        source = source.query_arms().next()?;
    }
    if matches!(source, Expression::Conditional(_)) {
        // Matching packed types retain all declared ranges (IEEE 1800
        // 6.22.1). Other integral choices use a normalized result vector.
        let describe = |arm: &Expression, axes: &mut Dimensions| {
            let value = direct_operand(lowerer, shapes, arm)?;
            let signed = value.element.signed;
            let origin = value.enum_origin(lowerer, Some(arm));
            let two_state = fill(lowerer, shapes, arm, value, axes, true)?;
            Some((signed, two_state, origin))
        };
        // A preserving operator can also wrap an inner conditional.
        let (same, two_state, enumerated) = {
            let mut arms = source.query_arms_by(|arm| {
                let arm = operators.source(lowerer, shapes, arm);
                if !operators.four_state
                    && let Expression::Conditional(branch) = arm
                {
                    operators.four_state = !two_state_control(lowerer, shapes, &branch.condition);
                }
                arm
            });
            let first = describe(arms.next()?, &mut dims)?;
            let mut next = Dimensions::default();
            let same = arms.all(|arm| {
                next.ranges.clear();
                describe(arm, &mut next) == Some(first) && next == dims
            });
            (same, first.1, first.2.is_some())
        };
        if same && !(operators.shifted && enumerated) {
            if two_state && operators.four_state && !enumerated {
                dims.normalize_packed(target.element.width);
            }
            return Some(dims);
        }
        dims.ranges.clear();
    } else if operators.shifted && target.enum_origin(lowerer, Some(source)).is_some() {
        // A shifted enum yields an integral result with normalized bounds.
        source = operand;
        target.object = None;
    }
    let width = target.element.width;
    let promote = operators.four_state && !target.is_array(lowerer);
    let two_state = fill(lowerer, shapes, source, target, &mut dims, promote)?;
    if promote && two_state {
        dims.normalize_packed(width);
    }
    Some(dims)
}

// 11.3.4. Even a two-state base can produce X under an ambiguous
// predicate or shift count, or under exponentiation (zero to a negative
// power). Such a result cannot keep the original two-state packed type.
#[derive(Default)]
struct Operators {
    shifted: bool,
    four_state: bool,
}

impl Operators {
    fn source<'a>(
        &mut self,
        lowerer: &ProcessLowerer<'_>,
        shapes: &Shapes,
        mut expr: &'a Expression,
    ) -> &'a Expression {
        while let Some((inner, shift)) = expr.dimension_operand() {
            self.shifted |= shift;
            if !self.four_state {
                self.four_state = match expr {
                    Expression::Binary(op) => {
                        !shift || !two_state_control(lowerer, shapes, &op.right)
                    }
                    Expression::Digital(DigitalExpr::ArithmeticShiftRight(op)) => {
                        !two_state_control(lowerer, shapes, &op.right)
                    }
                    _ => false,
                };
            }
            expr = inner;
        }
        expr
    }
}

// A signed two-state element has a compiler-generated sign view around
// its state conversion. A packed member may also carry a bound field type.
fn two_state_element(lowerer: &ProcessLowerer<'_>, value: &Expression) -> bool {
    use crate::ast::IntegralCastTarget;
    let source = match value {
        Expression::Digital(DigitalExpr::IntegralCast(cast))
            if matches!(cast.target, IntegralCastTarget::SignedMember) =>
        {
            cast.operand.as_ref()
        }
        _ => value,
    };
    match source {
        Expression::Identifier(id) => two_state_object(lowerer, &id.name),
        Expression::Digital(DigitalExpr::IntegralCast(cast)) => match &cast.target {
            IntegralCastTarget::TwoStateElement => true,
            IntegralCastTarget::Width(ty) => {
                named_cast_layout(lowerer, ty).is_some_and(|(layout, _)| layout.two_state)
            }
            _ => false,
        },
        Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => {
            select.member.as_ref().is_some_and(|member| member.coerce)
        }
        _ => false,
    }
}

// Only inspect the live signal's domain for a type comparison or a
// potential promotion. Reuse the same range buffer for every arm.
fn fill(
    lowerer: &ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &Expression,
    target: QueryOperand<'_>,
    dims: &mut Dimensions,
    compare: bool,
) -> Option<bool> {
    dims.ranges.extend(target.first);
    if let Expression::SystemFunction(ty) = operand
        && (ty.name == BITS_TYPE || ty.is_subarray())
    {
        let mut skip = usize::from(ty.is_subarray());
        let local = target
            .object
            .filter(|(name, _)| lowerer.lookup_local(name).is_some());
        if let Some((name, consumed)) = local {
            dims.extend_unpacked(lowerer, name, consumed);
        } else if let Some(parameter) = target.parameter {
            dims.unpacked =
                dims.ranges.len() + parameter.extents.len().checked_sub(target.object?.1)?;
            if target.first.is_some() {
                skip += 2;
            }
        }
        for pair in ty.args.get(skip..)?.chunks_exact(2) {
            dims.ranges.push(VectorBounds {
                msb: shapes.constant(&pair[0])?,
                lsb: shapes.constant(&pair[1])?,
            });
        }
        return Some(
            compare
                && ty.name == crate::ast::PACKED_SUBARRAY
                && local.map_or_else(
                    || {
                        ty.args
                            .first()
                            .is_some_and(|read| two_state_element(lowerer, read))
                    },
                    |(name, _)| lowerer.two_state_name(name),
                ),
        );
    }
    let shape = target.element;
    if let Some((name, consumed)) = target.object {
        let local = lowerer.lookup_local(name);
        if local.is_none()
            && let Some(layout) = lowerer.constants.layouts.get(name)
        {
            dims.unpacked = dims.ranges.len() + layout.dimensions.len().saturating_sub(consumed);
            dims.ranges.extend(
                layout
                    .dimensions
                    .iter()
                    .chain(&layout.packed)
                    .skip(consumed)
                    .copied(),
            );
            return Some(layout.two_state);
        }
        // Only whole values can retain the declared constant type. A
        // selected bit is a scalar even when its parent was a vector.
        if consumed == 0
            && (compare || shape.width == 1)
            && local.is_none()
            && !lowerer.index.contains_key(name)
            && let Some((_, ty)) = lowerer.constants.bits.get(name)
        {
            if ty.packed {
                dims.ranges.push(lowerer.declared_range_of(name));
            }
            return Some(ty.two_state);
        }
        dims.extend_unpacked(lowerer, name, consumed);
        if consumed <= lowerer.array_rank(name) && !shape.real {
            let is_vector = if let Some(id) = local {
                lowerer.locals[usize::from(id)].packed
            } else {
                shape.width > 1
                    || lowerer.constants.bounds.contains_key(name)
                    || lowerer
                        .index
                        .get(name)
                        .is_some_and(|id| lowerer.signals[usize::from(*id)].bounds.is_some())
            };
            if is_vector {
                dims.ranges.push(lowerer.declared_range_of(name));
            }
        }
        return Some(compare && lowerer.two_state_name(name));
    } else if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = operand
        && let crate::ast::IntegralCastTarget::Width(ty) = &cast.target
        && let Some((layout, _)) = named_cast_layout(lowerer, ty)
    {
        dims.ranges.extend(&layout.packed);
        return Some(layout.two_state);
    } else if let Expression::Call(call) = operand
        && let Some(result) = lowerer.user_function(call).and_then(|sig| sig.result)
        && result.packed
    {
        // A call retains its declared result type, including a one-bit
        // vector. Other expression results use a normalized range below.
        dims.ranges.push(result.bounds);
        return Some(result.two_state);
    } else if !shape.real && shape.width > 1 {
        dims.ranges.push(VectorBounds {
            msb: i64::from(shape.width) - 1,
            lsb: 0,
        });
    }
    Some(false)
}

pub(in crate::canonical_ir::digital_lower) fn check_foreach(
    lowerer: &mut ProcessLowerer<'_>,
    operand: &Expression,
    rank: u32,
    span: Span,
) {
    // An out-of-range dimension query ordinarily returns X. Used as an
    // implicit int counter that would silently turn a bad loop into zero
    // iterations. Require every slot to address a declared dimension.
    let shape = expressions::shapes(lowerer, operand);
    let Some(dims) = bounds(lowerer, &shape, operand) else {
        return; // The $left query diagnoses an invalid object.
    };
    if rank as usize > dims.ranges.len() {
        lowerer.error(
            format!(
                "foreach has {rank} index slots for an object with {} dimensions",
                dims.ranges.len()
            ),
            span,
        );
    } else if dims.ranges[..rank as usize]
        .iter()
        .any(|range| i32::try_from(range.msb).is_err() || i32::try_from(range.lsb).is_err())
    {
        lowerer.error("foreach index bounds must be representable as an int", span);
    }
}

fn result(query: ArrayQuery, range: VectorBounds) -> i64 {
    let VectorBounds { msb, lsb } = range;
    match query {
        ArrayQuery::Left => msb,
        ArrayQuery::Right => lsb,
        ArrayQuery::Low => msb.min(lsb),
        ArrayQuery::High => msb.max(lsb),
        ArrayQuery::Increment => {
            if msb >= lsb {
                1
            } else {
                -1
            }
        }
        ArrayQuery::Size => i64::from(extent(msb, lsb).expect("checked dimension extent")),
        ArrayQuery::Dimensions | ArrayQuery::UnpackedDimensions => unreachable!("rank query"),
    }
}

fn integer(lowerer: &mut ProcessLowerer<'_>, n: i64) -> ValueId {
    lowerer.builder.push_leaf(
        CfgValueType::FourState { width: 32 },
        CfgValueKind::FourStateConstant(FourStateValue::from_narrow_planes(32, n as u64, 0)),
    )
}

pub(in crate::canonical_ir::digital_lower) fn lower(
    lowerer: &mut ProcessLowerer<'_>,
    shapes: &Shapes,
    block: BlockId,
    call: &SystemFunction,
    query: ArrayQuery,
    index: Option<ValueId>,
) -> ValueId {
    let Some(dims) = call
        .args
        .first()
        .and_then(|operand| bounds(lowerer, shapes, operand))
    else {
        lowerer.error(
            format!(
                "`{}` needs a fixed-size array or integral expression or type",
                call.name
            ),
            call.span,
        );
        return lowerer.unknown(32);
    };
    match query {
        ArrayQuery::Dimensions => return integer(lowerer, dims.ranges.len() as i64),
        ArrayQuery::UnpackedDimensions => return integer(lowerer, dims.unpacked as i64),
        _ => {}
    }
    let signed = call.args.get(1).is_some_and(|expr| shapes.get(expr).signed);
    // section 20.7: a missing dimension or an out-of-range number returns X.
    let constant = match index.map(|id| lowerer.builder.kind_of(id)) {
        None => Some(Some(1usize)),
        Some(Some(CfgValueKind::FourStateConstant(v))) => {
            Some(v.to_integer(signed).and_then(|n| usize::try_from(n).ok()))
        }
        _ => None,
    };
    if let Some(dimension) = constant {
        return match dimension
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| dims.ranges.get(n))
        {
            Some(&range) => integer(lowerer, result(query, range)),
            None => lowerer.unknown(32),
        };
    }
    let selector = index.expect("variable dimension");
    let width = lowerer.value_width(selector).max(32);
    let selector = lowerer.resize(block, selector, width, signed);
    let mut value = lowerer.unknown(32);
    for (n, range) in dims.ranges.into_iter().enumerate() {
        let label = integer(lowerer, (n + 1) as i64);
        let label = lowerer.resize(block, label, width, false);
        let condition = lowerer.builder.push(
            block,
            CfgValueType::FourState { width: 1 },
            CfgValueKind::DigitalCaseMatch {
                selector,
                label,
                kind: DigitalCaseMatch::Exact,
                signed: false,
            },
        );
        let then_value = integer(lowerer, result(query, range));
        value = lowerer.builder.push(
            block,
            CfgValueType::FourState { width: 32 },
            CfgValueKind::DigitalSelect {
                condition,
                then_value,
                else_value: value,
            },
        );
    }
    value
}
