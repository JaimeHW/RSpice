//! SystemVerilog 23.3.2.3–4. Resolve implicit names against the parent's
//! declared objects only, after the child's port types are specialized.
use super::*;
use crate::ast::{DigitalNetKind, InstanceArray};

pub(super) fn two_state(signal: &AnalyzedDigitalSignal) -> bool {
    signal.class.is_two_state()
}

pub(super) fn resolve(
    instance: &ModuleInstance,
    parent: &ConnectionScope,
    name: &SmolStr,
    formal: &AnalyzedDigitalSignal,
    direction: PortDirection,
    span: Span,
    allow_default: bool,
) -> CompileResult<Option<Expression>> {
    let fail = |reason: &str| {
        error(
            format!(
                "Implicit connection `{}.{name}` {reason}. Use an explicit .{name}(...) connection",
                instance.name
            ),
            span,
        )
    };
    if direction == PortDirection::Inout
        && formal.class == DigitalSignalClass::Net(DigitalNetKind::Uwire)
    {
        return Err(fail("cannot bind an unresolved uwire inout"));
    }
    let declared_before = |declaration: Span| {
        if declaration.source == span.source && declaration.start > span.start {
            Err(fail("uses a name before its declaration"))
        } else {
            Ok(())
        }
    };
    let equivalent = |value: Expression, width: u32, real: bool, signed: bool, two: bool| {
        if formal.class.is_real() != real
            || formal.unpacked.is_some()
            || (!real && (formal.signedness.is_signed() != signed || two_state(formal) != two))
        {
            return Err(fail(
                "requires equivalent data types (signedness and state domain)",
            ));
        }
        if formal.width == width {
            return Ok(Some(value));
        }
        // An array takes either one shared value or the elements of a packed
        // aggregate, in declaration order. Use the explicit binding's bounds.
        if let Some(InstanceArray::Element { position, count }) = instance.array
            && formal.width.checked_mul(count) == Some(width)
        {
            return parent
                .array_slice(&value, formal.width, (position, count), name)
                .map(Some);
        }
        Err(fail("requires equivalent widths"))
    };
    // Generate scopes are flattened with dotted names. Search the innermost
    // scope first so a local declaration shadows its same-named outer signal.
    let mut scope = instance.name.rsplit_once('.').map(|(scope, _)| scope);
    loop {
        let actual = match scope {
            Some(prefix) => SmolStr::from(format!("{prefix}.{name}")),
            None => name.clone(),
        };
        if let Some(signal) = parent.digital.get(&actual) {
            declared_before(signal.declared)?;
            if formal.unpacked.is_some() {
                let value = Expression::Identifier(Identifier { name: actual, span });
                parent.check_array_connection(formal, &value, &instance.name)?;
                return Ok(Some(value));
            }
            if signal.event || !signal.dimensions.is_empty() {
                return Err(fail("does not name an equivalent scalar or packed signal"));
            }
            // A collapsed net retains a single resolution policy. A user nettype
            // or charge-storage policy cannot be compared by keyword alone.
            if let (DigitalSignalClass::Net(kind), Some(actual_kind)) = (formal.class, signal.net)
                && kind.user_declaration().is_none()
                && signal.user_declaration.is_none()
                && (std::mem::discriminant(&kind) != actual_kind
                    || kind.is_real()
                    || matches!(kind, DigitalNetKind::Trireg { .. }))
            {
                return Err(fail("requires equivalent supported net types"));
            }
            return equivalent(
                Expression::Identifier(Identifier { name: actual, span }),
                signal.width,
                signal.real,
                signal.signed,
                signal.two_state,
            );
        }
        if let Some(parameter) = parent
            .constants
            .definitions
            .iter()
            .find(|p| p.name == actual)
        {
            declared_before(parameter.span)?;
            let value = crate::canonical_ir::digital_lower::parameter_override_literal(
                parameter,
                &parent.constants,
                parent.time_scale,
            )
            .map_err(|detail| fail(&detail))?;
            let (width, real, signed, two) = match &value {
                Expression::Digital(DigitalExpr::FourState(bits)) => (
                    bits.value.width(),
                    false,
                    bits.value.signed,
                    parameter.sv_integral.is_some_and(|ty| ty.is_two_state()),
                ),
                Expression::Number(_) => (0, true, false, false),
                _ => return Err(fail("requires an equivalent scalar or packed parameter")),
            };
            return equivalent(value, width, real, signed, two);
        }
        let Some(prefix) = scope else {
            break;
        };
        scope = prefix.rsplit_once('.').map(|(scope, _)| scope);
    }
    // A wildcard can use a default only when no declaration matched. A
    // misspelled .name, a later declaration or a type mismatch still fails.
    if allow_default {
        Ok(None)
    } else {
        Err(fail("has no matching declaration in the parent scope"))
    }
}
