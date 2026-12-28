//! Resolve clocking signals after specialization, within their instance.
use super::*;
use crate::ast::{ClockingBlock, Identifier};
use crate::canonical_ir::digital_clocking::{DigitalClockingBlock, DigitalClockingInput};

pub(super) fn lower(
    block: &ClockingBlock,
    scope: &HashMap<&str, DigitalSignalId>,
    signals: &[DigitalSignal],
) -> Result<DigitalClockingBlock, DigitalLoweringDiagnostic> {
    let lookup = |name: &str, span: Span| {
        scope.get(name).copied().ok_or_else(|| {
            DigitalLoweringDiagnostic::refusal(
                format!("unknown clocking signal `{name}`"),
                span.into(),
            )
        })
    };
    let scalar = |id: &Identifier| {
        let signal = lookup(&id.name, id.span)?;
        let s = &signals[usize::from(signal)];
        if s.width != 1 || s.kind.is_real() || s.event || s.sv_layout.is_some() || s.local.is_some()
        {
            return Err(DigitalLoweringDiagnostic::refusal(
                format!(
                    "clocking requires a single-bit static signal, found `{}`",
                    id.name
                ),
                id.span.into(),
            ));
        }
        Ok(signal)
    };
    let mut inputs = Vec::with_capacity(block.inputs.len());
    for input in &block.inputs {
        inputs.push(DigitalClockingInput {
            source: scalar(&input.source)?,
            storage: lookup(&input.storage, input.source.span)?,
            observed: input.observed,
        });
    }
    Ok(DigitalClockingBlock {
        event: lookup(&block.name.name, block.name.span)?,
        clock: scalar(&block.clock)?,
        edge: match block.edge {
            EdgeKind::Posedge => DigitalEdge::Posedge,
            EdgeKind::Negedge => DigitalEdge::Negedge,
        },
        inputs,
    })
}
