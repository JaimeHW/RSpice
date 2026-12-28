//! Resolve clocking signals after specialization, within their instance.
use super::*;
use crate::ast::{ClockingBlock, ClockingSkew, Identifier};
use crate::canonical_ir::digital_clocking::{
    DigitalClockingBlock, DigitalClockingInput, DigitalClockingOutput,
};

pub(super) fn skews(block: &ClockingBlock) -> impl Iterator<Item = &Expression> {
    block.signals.iter().filter_map(|var| match &var.skew {
        ClockingSkew::Output { delay } => delay.as_deref(),
        ClockingSkew::Input { .. } => None,
    })
}

pub(super) fn lower(
    block: &ClockingBlock,
    scope: &HashMap<&str, DigitalSignalId>,
    signals: &[DigitalSignal],
    constants: (&ResolvedConstants, crate::time_scale::ModuleTimeScale),
    precision: i8,
    targets: &mut std::collections::BTreeSet<DigitalSignalId>,
) -> Result<DigitalClockingBlock, DigitalLoweringDiagnostic> {
    let lookup = |name: &str, span: Span| {
        scope.get(name).copied().ok_or_else(|| {
            DigitalLoweringDiagnostic::refusal(
                format!("unknown clocking signal `{name}`"),
                span.into(),
            )
        })
    };
    let packed = |id: &Identifier, clock: bool| {
        let signal = lookup(&id.name, id.span)?;
        let s = &signals[usize::from(signal)];
        if (clock && s.width != 1)
            || s.kind.is_real()
            || s.event
            || s.sv_layout.is_some()
            || s.local.is_some()
        {
            return Err(DigitalLoweringDiagnostic::refusal(
                format!(
                    "clocking requires a {}, found `{}`",
                    if clock {
                        "single-bit static clock"
                    } else {
                        "static packed signal"
                    },
                    id.name
                ),
                id.span.into(),
            ));
        }
        Ok(signal)
    };
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for var in &block.signals {
        let source = packed(&var.source, false)?;
        let storage = lookup(&var.storage, var.source.span)?;
        match &var.skew {
            ClockingSkew::Input { observed } => inputs.push(DigitalClockingInput {
                source,
                storage,
                observed: *observed,
            }),
            ClockingSkew::Output { delay } => {
                let s = &signals[usize::from(source)];
                if !s.procedurally_assignable || s.input_variable {
                    return Err(DigitalLoweringDiagnostic::refusal(
                        format!(
                            "clocking output `{}` requires a writable variable",
                            var.source.name
                        ),
                        var.source.span.into(),
                    ));
                }
                if !targets.insert(source) {
                    return Err(DigitalLoweringDiagnostic::refusal(
                        format!(
                            "use a distinct variable for each clocking output, `{}` is already driven by another clocking output",
                            var.source.name
                        ),
                        var.source.span.into(),
                    ));
                }
                let skew = if let Some(value) = delay {
                    constant_delay_ticks(value, constants, precision, "9.7.1")?.ok_or_else(
                        || {
                            DigitalLoweringDiagnostic::refusal(
                                "clocking output skew requires a constant delay",
                                value.span().into(),
                            )
                        },
                    )?
                } else {
                    0
                };
                outputs.push(DigitalClockingOutput {
                    target: source,
                    storage,
                    skew,
                });
            }
        }
    }
    Ok(DigitalClockingBlock {
        event: lookup(&block.name.name, block.name.span)?,
        clock: packed(&block.clock, true)?,
        edge: match block.edge {
            EdgeKind::Posedge => DigitalEdge::Posedge,
            EdgeKind::Negedge => DigitalEdge::Negedge,
        },
        inputs,
        outputs,
    })
}
