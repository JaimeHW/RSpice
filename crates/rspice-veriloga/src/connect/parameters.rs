//! Bind a connect statement once, before it is used at any circuit boundary.

use super::{
    ConnectError, ConnectModuleDecl, Module, ParameterOverride, SmolStr, Span, supply_net_of,
};
use crate::ScalarParameterValue;
use crate::ast::{DigitalExpr, Expression, UnaryOp};
use crate::canonical_ir::digital_value::FourStateValue;
use crate::semantic::{DigitalConstants, close_parameter_override};
use std::collections::HashMap;
use std::sync::Arc;

/// A resolved parameter. The numeric view is for built-in laws. Authored
/// bodies specialize with the exact integral value when one is present.
#[derive(Clone, Debug)]
pub struct ConnectParameter {
    pub name: SmolStr,
    pub value: f64,
    integral: Option<(FourStateValue, bool)>,
}

impl PartialEq for ConnectParameter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.value.to_bits() == other.value.to_bits()
            && self.integral == other.integral
    }
}

impl ConnectParameter {
    pub fn specialization(&self) -> ScalarParameterValue {
        match &self.integral {
            Some((value, signed)) => ScalarParameterValue::Bits {
                value: value.clone(),
                signed: *signed,
            },
            None => ScalarParameterValue::Real(self.value),
        }
    }

    /// Exact sized literal, including signedness, where the numeric view
    /// alone does not describe the assignment.
    pub fn integral_literal(&self) -> Option<String> {
        self.integral.as_ref().map(|(bits, signed)| {
            format!(
                "{}'{}b{}",
                bits.width(),
                if *signed { "s" } else { "" },
                bits.spelling()
            )
        })
    }
}

pub(super) fn bind(
    source: &Module,
    decl: &ConnectModuleDecl,
    arguments: &mut [ParameterOverride],
) -> Result<Arc<[ConnectParameter]>, ConnectError> {
    let invalid = |span: Span, detail: String| ConnectError::InvalidConnectParameter {
        module: source.name.clone(),
        span,
        detail,
    };
    if arguments.is_empty() {
        return Ok(Arc::default());
    }
    let ordered = arguments.first().is_some_and(|arg| arg.name.is_none());
    let mut formals = source
        .parameters
        .iter()
        .filter(|p| !source.scoped_parameters.contains(&p.name));
    let mut bindings = HashMap::new();
    let mut requested = Vec::with_capacity(arguments.len());
    for argument in arguments {
        if argument.name.is_none() != ordered {
            return Err(invalid(
                argument.span,
                "cannot mix named and positional arguments".into(),
            ));
        }
        let name = if let Some(name) = &argument.name {
            if decl.supplies.iter().any(|port| &port.name == name) {
                continue;
            }
            source
                .aliasparams
                .iter()
                .find(|a| &a.alias == name)
                .map(|a| &a.target)
                .unwrap_or(name)
                .clone()
        } else {
            formals
                .next()
                .ok_or_else(|| invalid(argument.span, "too many positional arguments".into()))?
                .name
                .clone()
        };
        if let Some(first) = bindings.insert(name.clone(), argument.span) {
            return Err(ConnectError::DuplicateConnectDeclaration {
                kind: "parameter binding",
                name: format!("{}.{}", source.name, name).into(),
                first,
                second: argument.span,
            });
        }
        argument.name = Some(name.clone());
        if supply_net_of(argument).is_some()
            || matches!(argument.value, Expression::NullArgument(_))
        {
            continue;
        }
        let index = source
            .parameters
            .iter()
            .position(|p| p.name == name && !source.scoped_parameters.contains(&name));
        requested.push((index, argument, name));
    }
    // Resolve earlier formals first, even in a named list. A bound can
    // depend on a parameter whose actual was written after this one.
    requested.sort_unstable_by_key(|(index, _, _)| *index);
    let parent = DigitalConstants::default();
    let mut previous = Vec::new();
    let mut values = Vec::with_capacity(requested.len());
    for (index, argument, name) in requested {
        let value = evaluate(
            source,
            index,
            name.clone(),
            &argument.value,
            &parent,
            &mut previous,
        )
        .map_err(|detail| invalid(argument.span, format!("'{name}': {detail}")))?;
        values.push(value);
    }
    Ok(values.into())
}

fn evaluate(
    module: &Module,
    index: Option<usize>,
    name: SmolStr,
    expr: &Expression,
    parent: &DigitalConstants,
    previous: &mut Vec<(usize, Expression)>,
) -> Result<ConnectParameter, String> {
    let real = |value| ConnectParameter {
        name: name.clone(),
        value,
        integral: None,
    };
    let time_scale = module.time_scale;
    // Only the built-in converter law knows which open bounds (e.g. rz,
    // txdel) and compatibility aliases it supports. Leave those decisions
    // to the selected signature.
    let (atom, sign) = match expr {
        Expression::Unary(u) if matches!(u.op, UnaryOp::Neg | UnaryOp::Pos) => {
            (&*u.operand, if u.op == UnaryOp::Neg { -1.0 } else { 1.0 })
        }
        _ => (expr, 1.0),
    };
    if matches!(atom, Expression::Identifier(id) if id.name == "inf") {
        return Ok(real(sign * f64::INFINITY));
    }
    let Some(index) = index else {
        // Some shipped aliases set more than one declaration. The engine
        // checks those names and the authored compiler diagnoses unknowns.
        return crate::canonical_ir::digital_lower::elaboration_constant(expr, parent, time_scale)
            .ok_or("expected a constant expression")?
            .as_exact_f64(&name)
            .map(real);
    };
    let closed =
        close_parameter_override(module, index, previous, expr.clone(), parent, time_scale)?;
    let parameter = match &closed {
        Expression::Number(num) if num.value.is_finite() => Ok(real(num.value)),
        Expression::Digital(DigitalExpr::FourState(lit)) => {
            let bits = FourStateValue::from_literal(&lit.value);
            let value = bits.to_real(lit.value.signed)?;
            Ok(ConnectParameter {
                name,
                value,
                integral: Some((bits, lit.value.signed)),
            })
        }
        _ => Err(String::from(
            "expected a finite numeric constant expression",
        )),
    }?;
    previous.push((index, closed));
    Ok(parameter)
}
