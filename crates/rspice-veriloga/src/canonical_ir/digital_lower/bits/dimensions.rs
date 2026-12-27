//! Static rank and direction metadata stays out of the runtime signal
//! representation. Variable dimension indices select among the same facts.
use super::*;
use crate::ast::ArrayQuery;

#[derive(Default)]
struct Dimensions {
    ranges: Vec<VectorBounds>,
    unpacked: usize,
}

fn bounds(
    lowerer: &ProcessLowerer<'_>,
    shapes: &Shapes,
    operand: &Expression,
) -> Option<Dimensions> {
    if !valid_operand(lowerer, shapes, operand) {
        return None;
    }
    let mut dims = Dimensions::default();
    if let Expression::SystemFunction(ty) = operand
        && ty.name == BITS_TYPE
    {
        for pair in ty.args.chunks_exact(2) {
            dims.ranges.push(VectorBounds {
                msb: shapes.constant(&pair[0])?,
                lsb: shapes.constant(&pair[1])?,
            });
        }
        return Some(dims);
    }
    let shape = shapes.get(operand);
    if let Some((name, consumed)) = object(operand) {
        if lowerer.lookup_local(name).is_none()
            && let Some(layout) = lowerer.constants.layouts.get(name)
        {
            dims.unpacked = layout.dimensions.len().saturating_sub(consumed);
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
        if let Some(unpacked) = lowerer.array_dimensions(name) {
            dims.ranges.extend(
                unpacked
                    .iter()
                    .skip(consumed)
                    .map(|&(msb, lsb)| VectorBounds { msb, lsb }),
            );
            dims.unpacked = dims.ranges.len();
        }
        if consumed <= lowerer.array_rank(name) && !shape.real {
            let is_vector = shape.width > 1
                || lowerer.constants.bounds.contains_key(name)
                || lowerer
                    .index
                    .get(name)
                    .is_some_and(|id| lowerer.signals[usize::from(*id)].bounds.is_some());
            if is_vector {
                dims.ranges.push(lowerer.declared_range_of(name));
            }
        }
    } else if !shape.real && shape.width > 1 {
        dims.ranges.push(VectorBounds {
            msb: i64::from(shape.width) - 1,
            lsb: 0,
        });
    }
    Some(dims)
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
                "`{}` needs a fixed-size object, expression or type",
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
