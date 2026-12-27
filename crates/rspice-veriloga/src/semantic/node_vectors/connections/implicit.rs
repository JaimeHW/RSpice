//! SystemVerilog 23.3.2.3–4. Resolve implicit names against the parent's
//! declared objects only, after the child's port types are specialized.
use super::*;

pub(super) fn two_state(signal: &AnalyzedDigitalSignal) -> bool {
    matches!(signal.class, DigitalSignalClass::Variable(kind) if kind.is_two_state())
}

pub(super) fn resolve<'a>(
    instance: &ModuleInstance,
    parent: &ConnectionScope,
    formals: &HashMap<&SmolStr, &AnalyzedDigitalSignal>,
    name: &SmolStr,
    lanes: &'a [SmolStr],
    span: Span,
) -> CompileResult<(&'a SmolStr, Expression)> {
    let fail = |reason: &str| {
        error(
            format!(
                "Implicit connection `{}.{name}` {reason}. Use an explicit .{name}(...) connection",
                instance.name
            ),
            span,
        )
    };
    let [lane] = lanes else {
        return Err(fail("requires a single digital port"));
    };
    let Some(&formal) = formals.get(lane) else {
        return Err(fail("requires a digital port"));
    };
    let declared_before = |declaration: Span| {
        if declaration.source == span.source && declaration.start > span.start {
            Err(fail("uses a name before its declaration"))
        } else {
            Ok(())
        }
    };
    let equivalent = |width, real, signed, two| {
        if formal.width == width
            && formal.class.is_real() == real
            && formal.unpacked.is_none()
            && (real || (formal.signedness.is_signed() == signed && two_state(formal) == two))
        {
            Ok(())
        } else {
            Err(fail(
                "requires equivalent data types (width, signedness and state domain)",
            ))
        }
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
            if signal.event || !signal.dimensions.is_empty() {
                return Err(fail("does not name an equivalent scalar or packed signal"));
            }
            equivalent(signal.width, signal.real, signal.signed, signal.two_state)?;
            return Ok((
                lane,
                Expression::Identifier(Identifier { name: actual, span }),
            ));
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
            match &value {
                Expression::Digital(DigitalExpr::FourState(bits)) => {
                    equivalent(
                        bits.value.width(),
                        false,
                        bits.value.signed,
                        parameter.sv_integral.is_some_and(|ty| ty.is_two_state()),
                    )?;
                }
                Expression::Number(_) => equivalent(0, true, false, false)?,
                _ => return Err(fail("requires an equivalent scalar or packed parameter")),
            }
            return Ok((lane, value));
        }
        let Some(prefix) = scope else {
            break;
        };
        scope = prefix.rsplit_once('.').map(|(scope, _)| scope);
    }
    Err(fail("has no matching declaration in the parent scope"))
}
