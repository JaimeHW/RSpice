//! Fixed unpacked ports retain each side's source coordinates. Resolve the
//! pairing in declaration order at elaboration, before allocating drivers.
use super::*;
use crate::array_index::{UnpackedArrayLayout, element_name};
use crate::semantic::{AnalyzedDigitalSignal, VectorBounds, digital::ElaboratedDigitalBitAlias};

pub(super) fn layout(dimensions: &[VectorBounds]) -> CompileResult<UnpackedArrayLayout> {
    let bounds: Vec<_> = dimensions.iter().map(|axis| (axis.msb, axis.lsb)).collect();
    UnpackedArrayLayout::new(&bounds, crate::semantic::max_array_elements())
        .map_err(|_| internal_error("invalid analyzed array port dimensions".into()))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn bind(
    formal: &AnalyzedDigitalSignal,
    direction: PortDirection,
    own: SmolStr,
    outer: Binding,
    actual: &[VectorBounds],
    span: Span,
    drivers: &mut Vec<AnalyzedContinuousAssign>,
    aliases: &mut Vec<ElaboratedDigitalBitAlias>,
) -> CompileResult<Binding> {
    let mut binding = Binding {
        elaborated: own,
        width: formal.width,
        range: formal.range.unwrap_or(VectorBounds::SCALAR),
        signed: formal.signedness.is_signed(),
        is_variable: formal.class.is_variable(),
        is_input_port: direction == PortDirection::Input,
    };
    let directional = binding.is_variable || outer.is_variable;
    // Identical net views can share the full allocation, including the
    // element IDs used by variable indices. No per-element processes.
    if !directional && actual == formal.dimensions && binding.range == outer.range {
        binding.elaborated = outer.elaborated;
        binding.is_input_port |= outer.is_input_port;
        return Ok(binding);
    }
    let child = layout(&formal.dimensions)?;
    let parent = layout(actual)?;
    if child.len() != parent.len() {
        return Err(internal_error("unvalidated fixed-size array port".into()));
    }
    if directional
        && drivers
            .len()
            .checked_add(child.len())
            .is_none_or(|n| n > crate::compile_stack::unroll_limit())
    {
        return Err(semantic_error(
            SemanticErrorKind::UnsupportedFeature(format!(
                "array port `{}` needs more directional assignments than this computer can hold",
                formal.name
            )),
            span,
        ));
    }
    if !directional
        && child
            .len()
            .checked_mul(formal.width as usize)
            .and_then(|n| n.checked_add(aliases.len()))
            .is_none_or(|n| n > crate::semantic::max_array_elements())
    {
        return Err(semantic_error(
            SemanticErrorKind::UnsupportedFeature(format!(
                "array port `{}` needs more wire-bit aliases than this computer can hold",
                formal.name
            )),
            span,
        ));
    }
    for ordinal in 0..child.len() {
        let left = child
            .declaration_slot(ordinal)
            .expect("validated declaration ordinal");
        let right = parent
            .declaration_slot(ordinal)
            .expect("matching declaration ordinal");
        let inner = element_name(&binding.elaborated, &child, left);
        if directional {
            let source = element_name(&outer.elaborated, &parent, right);
            let (dest, value) = if direction == PortDirection::Input {
                (&inner, &source)
            } else {
                (&source, &inner)
            };
            drivers.push(implicit_port_assignment(dest, value, span));
        } else {
            // Nonidentical net bounds retain independent indices. Join
            // corresponding resolved bits without a pair of feedback drivers.
            let inner: SmolStr = inner.into();
            for bit in 0..formal.width {
                aliases.push(ElaboratedDigitalBitAlias {
                    left: inner.clone(),
                    left_bit: bit,
                    right: outer.elaborated.clone(),
                    right_element: Some(right as u32),
                    right_bit: bit,
                    span,
                });
            }
        }
    }
    Ok(binding)
}
