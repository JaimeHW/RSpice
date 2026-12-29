//! Static rank and direction metadata stays out of the runtime signal
//! representation. Variable dimension indices select among the same facts.
use super::*;
use crate::ast::ArrayQuery;

#[derive(Default)]
struct Dimensions {
    ranges: Vec<VectorBounds>,
    unpacked: usize,
}

impl Dimensions {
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
    // Only the packed axes are stored in the marker. Its source may
    // still have unpacked axes, including a partially indexed local.
    // Validate other operands in full, including shifts and exponents.
    let checked = match operand {
        Expression::SystemFunction(call) if call.name == crate::ast::PACKED_SUBARRAY => {
            call.args.first()?
        }
        _ => operand,
    };
    let mut target = query_operand(lowerer, shapes, checked)?;
    if target.element.real && !target.is_array(lowerer) {
        return None;
    }
    let mut source = operand;
    while let Some(inner) = source.dimension_operand() {
        source = inner;
    }
    if !std::ptr::eq(source, operand) {
        target.object = object(source);
        if target.is_array(lowerer) {
            return None;
        }
    }
    let operand = source;
    let mut dims = Dimensions::default();
    dims.ranges.extend(target.first);
    if let Expression::SystemFunction(ty) = operand
        && matches!(ty.name.as_str(), BITS_TYPE | crate::ast::PACKED_SUBARRAY)
    {
        let skip = usize::from(ty.name == crate::ast::PACKED_SUBARRAY);
        let axes = ty.args.get(skip..)?;
        if let Some((name, consumed)) = target.object
            && lowerer.lookup_local(name).is_some()
        {
            dims.extend_unpacked(lowerer, name, consumed);
        }
        for pair in axes.chunks_exact(2) {
            dims.ranges.push(VectorBounds {
                msb: shapes.constant(&pair[0])?,
                lsb: shapes.constant(&pair[1])?,
            });
        }
        return Some(dims);
    }
    let shape = target.element;
    if let Some((name, consumed)) = target.object {
        if lowerer.lookup_local(name).is_none()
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
            return Some(dims);
        }
        dims.extend_unpacked(lowerer, name, consumed);
        if consumed <= lowerer.array_rank(name) && !shape.real {
            let is_vector = if let Some(id) = lowerer.lookup_local(name) {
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
    } else if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = operand
        && let crate::ast::IntegralCastTarget::Width(ty) = &cast.target
        && let Some((layout, _)) = named_cast_layout(lowerer, ty)
    {
        dims.ranges.extend(&layout.packed);
    } else if let Expression::Call(call) = operand
        && let Some(result) = lowerer.user_function(call).and_then(|sig| sig.result)
        && result.packed
    {
        // A call retains its declared result type, including a one-bit
        // vector. Other expression results use a normalized range below.
        dims.ranges.push(result.bounds);
    } else if !shape.real && shape.width > 1 {
        dims.ranges.push(VectorBounds {
            msb: i64::from(shape.width) - 1,
            lsb: 0,
        });
    }
    Some(dims)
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
