//! Elaboration system tasks are evaluated per specialized instance. They
//! never acquire runtime storage, scheduled activations or system call sites.

use super::super::digital::{DigitalElaborationMessage, DigitalElaborationSeverity, DigitalRadix};
use super::super::digital_format::{self, FormatArgument, FormatContext, TimeFormat};
use super::*;
use crate::numeric_literal::NumericLiteralValue;

pub(super) fn evaluate(
    process: &AnalyzedDigitalProcess,
    constants: &ResolvedConstants,
    frame: &ScopeFrame,
    calls: &PlanCalls,
    precision: i8,
) -> Result<DigitalElaborationMessage, DigitalLoweringDiagnostic> {
    let DigitalStatement::SystemTask(call) = &process.body else {
        return Err(DigitalLoweringDiagnostic::invariant(
            "expected an elaboration task",
            process.span.into(),
        ));
    };
    let scope = match &process.generate_scope {
        None => frame.id,
        Some(name) => {
            let path = format!("{}.{name}", frame.path);
            *calls.generate_scopes.get(path.as_str()).ok_or_else(|| {
                DigitalLoweringDiagnostic::invariant(
                    format!("missing generate scope {path}"),
                    process.span.into(),
                )
            })?
        }
    };
    let path = &calls.scopes[scope.index()].path;
    let invalid = |expression: &Expression, reason: &str| {
        DigitalLoweringDiagnostic::refusal_with_kind(
            DigitalRefusalKind::InvalidExpression,
            format!("{} during elaboration of {path} {reason}", call.name),
            expression.span().into(),
        )
    };
    let mut args = call.args.as_slice();
    if call.name == "$fatal"
        && let Some((first, rest)) = args.split_first()
        && !matches!(first, Expression::StringLit(_))
    {
        if !matches!(first, Expression::NullArgument(_))
            && !matches!(
                constants::scalar(first, constants, frame.time_scale),
                Some(NumericLiteralValue::Integer(0..=2))
            )
        {
            return Err(invalid(
                first,
                "requires a constant finish number of 0, 1 or 2",
            ));
        }
        args = rest;
    }
    // Use the same constant evaluator as sized expressions and the runtime
    // display formatter, including signed operands and the instance's %m.
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        match arg {
            Expression::StringLit(_) | Expression::NullArgument(_) => (),
            _ => values.push(
                constants::constant_value(
                    arg,
                    constants,
                    frame.time_scale,
                    None,
                    Context::SELF_DETERMINED,
                    None,
                )
                .ok_or_else(|| invalid(arg, "requires constant arguments"))?,
            ),
        }
    }
    let mut values = values.iter();
    let args: Vec<_> = args
        .iter()
        .map(|arg| match arg {
            Expression::StringLit(literal) => FormatArgument::Literal(&literal.value),
            Expression::NullArgument(_) => FormatArgument::Empty,
            _ => {
                let (value, signed) = values.next().expect("each nonliteral was evaluated");
                FormatArgument::Value(value, *signed)
            }
        })
        .collect();
    let text = digital_format::format(
        &args,
        &FormatContext {
            radix: DigitalRadix::Decimal,
            scope: path,
            module: &frame.module,
            time_unit: frame.time_scale.unit_exponent(),
            time_format: &TimeFormat::default_for(precision),
        },
    );
    let severity = match call.name.as_str() {
        "$info" => DigitalElaborationSeverity::Info,
        "$warning" => DigitalElaborationSeverity::Warning,
        "$error" | "$fatal" => {
            return Err(DigitalLoweringDiagnostic::refusal_with_kind(
                DigitalRefusalKind::Elaboration {
                    fatal: call.name == "$fatal",
                },
                format!("{} during elaboration of {path}: {text}", call.name),
                process.span.into(),
            ));
        }
        _ => {
            return Err(DigitalLoweringDiagnostic::invariant(
                "unexpected elaboration task",
                process.span.into(),
            ));
        }
    };
    Ok(DigitalElaborationMessage {
        severity,
        scope,
        text,
        span: process.span.into(),
        origin: None,
    })
}
