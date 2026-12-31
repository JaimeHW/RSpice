//! Elaboration system tasks are evaluated per specialized instance. They
//! never acquire runtime storage, scheduled activations or system call sites.

use super::super::digital::{DigitalElaborationMessage, DigitalElaborationSeverity, DigitalRadix};
use super::super::digital_format::{self, FormatArgument, FormatContext, TimeFormat};
use super::*;
use crate::CompileError;
use crate::ast::{Module, SystemFunction};
use crate::numeric_literal::NumericLiteralValue;
use crate::time_scale::ModuleTimeScale;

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
    let text = format_message(
        call,
        constants,
        path,
        &frame.module,
        frame.time_scale,
        precision,
    )?;
    let severity = match call.name.as_str() {
        "$info" => DigitalElaborationSeverity::Info,
        "$warning" => DigitalElaborationSeverity::Warning,
        "$error" | "$fatal" => return Err(failure(call, path, text)),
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

pub(super) fn format_message(
    call: &SystemFunction,
    constants: &ResolvedConstants,
    path: &str,
    module: &str,
    time_scale: ModuleTimeScale,
    precision: i8,
) -> Result<String, DigitalLoweringDiagnostic> {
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
                constants::scalar(first, constants, time_scale),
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
                    time_scale,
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
    Ok(digital_format::format(
        &args,
        &FormatContext {
            radix: DigitalRadix::Decimal,
            scope: path,
            module,
            time_unit: time_scale.unit_exponent(),
            time_format: &TimeFormat::default_for(precision),
        },
    ))
}

/// A rejected shape can itself be the reason for an elaboration check, as
/// when an unsigned width of zero wraps the port's upper bound. Retain both
/// diagnostics without allocating the rejected signal. Run this path only
/// for a concrete occurrence whose semantic analysis failed before lowering.
#[cold]
pub(crate) fn with_scope_guards(
    cause: CompileError,
    module: &Module,
    root: &str,
    instance: &str,
) -> CompileError {
    let mut failures = Vec::new();
    let mut source = None;
    for process in &module.digital_processes {
        if process.kind != AstKind::Elaboration {
            continue;
        }
        let DigitalStatement::SystemTask(call) = &process.body else {
            continue;
        };
        if !matches!(call.name.as_str(), "$error" | "$fatal") {
            continue;
        }
        let source = source.get_or_insert_with(|| {
            let mut source = DigitalConstants::from_module(module);
            source.language = module.language;
            source
        });
        let Ok(constants) =
            constants::resolve(source, module.time_scale, &[], &[], &[], &call.args)
        else {
            continue;
        };
        let path = [
            root,
            instance,
            process.generate_scope.as_deref().unwrap_or_default(),
        ]
        .into_iter()
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(".");
        let precision = module
            .compilation_precision
            .unwrap_or_else(|| module.time_scale.precision_exponent());
        if let Ok(text) = format_message(
            call,
            &constants,
            &path,
            &module.name,
            module.time_scale,
            precision,
        ) {
            failures.push(failure(call, &path, text));
        }
    }
    if failures.is_empty() {
        cause
    } else {
        CompileError::multiple(vec![
            crate::VerilogACompiler::digital_lowering_error(failures),
            cause,
        ])
    }
}

fn failure(call: &SystemFunction, path: &str, text: String) -> DigitalLoweringDiagnostic {
    DigitalLoweringDiagnostic::refusal_with_kind(
        DigitalRefusalKind::Elaboration {
            fatal: call.name == "$fatal",
        },
        format!("{} during elaboration of {path}: {text}", call.name),
        call.span.into(),
    )
}
