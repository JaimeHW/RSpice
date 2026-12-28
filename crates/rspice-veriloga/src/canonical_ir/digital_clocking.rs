//! Digital storage for single-edge clocking blocks.
use super::digital::{CanonicalDigitalPlan, DigitalEdge};
use super::ids::DigitalSignalId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalClockingBlock {
    pub clock: DigitalSignalId,
    pub edge: DigitalEdge,
    pub event: DigitalSignalId,
    pub inputs: Vec<DigitalClockingInput>,
    pub outputs: Vec<DigitalClockingOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalClockingInput {
    pub source: DigitalSignalId,
    pub storage: DigitalSignalId,
    /// #0 selects the observed value. #1step selects the preponed sample.
    pub observed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalClockingOutput {
    pub target: DigitalSignalId,
    /// A synthetic, typed destination for synchronous drives. No sampled value.
    pub storage: DigitalSignalId,
    /// Delay from the selected edge in simulation ticks.
    pub skew: u64,
}

impl DigitalClockingBlock {
    pub(super) fn read_only(&self) -> impl Iterator<Item = DigitalSignalId> + '_ {
        std::iter::once(self.event).chain(self.inputs.iter().map(|input| input.storage))
    }

    pub(super) fn remap(&mut self, signals: &[DigitalSignalId]) {
        let remap = |id: &mut DigitalSignalId| *id = signals[usize::from(*id)];
        remap(&mut self.clock);
        remap(&mut self.event);
        for input in &mut self.inputs {
            remap(&mut input.source);
            remap(&mut input.storage);
        }
        for output in &mut self.outputs {
            remap(&mut output.target);
            remap(&mut output.storage);
        }
    }
}

pub(super) fn validate(plan: &CanonicalDigitalPlan) -> Result<(), &'static str> {
    if plan.clocking.is_empty() {
        return Ok(());
    }
    let mut storage = std::collections::HashSet::new();
    for block in &plan.clocking {
        if block.inputs.is_empty() && block.outputs.is_empty() {
            return Err("clocking block has no signals");
        }
        for id in block
            .read_only()
            .chain(block.outputs.iter().map(|o| o.storage))
        {
            let Some(s) = plan.signal(id) else {
                return Err("undeclared clocking storage");
            };
            if !storage.insert(id)
                || !s.procedurally_assignable
                || s.input_variable
                || s.local.is_some()
                || s.kind.is_real()
                || s.sv_layout.is_some()
                || s.event && (s.width != 1 || s.kind.is_two_state())
                || s.event != (id == block.event)
                || (id != block.event && !s.synthetic)
            {
                return Err("invalid or shared clocking storage");
            }
        }
    }
    let source = |id| {
        plan.signal(id).filter(|s| {
            !storage.contains(&id)
                && !s.kind.is_real()
                && !s.event
                && s.local.is_none()
                && s.sv_layout.is_none()
        })
    };
    let mut targets = std::collections::HashSet::new();
    for block in &plan.clocking {
        if source(block.clock).is_none_or(|s| s.width != 1) {
            return Err("clocking requires a static one-bit clock");
        }
        for output in &block.outputs {
            let target = source(output.target).ok_or("invalid clocking output")?;
            if !target.procedurally_assignable
                || target.input_variable
                || !targets.insert(output.target)
            {
                return Err("clocking output needs a distinct writable variable");
            }
        }
        for (id, storage) in block
            .inputs
            .iter()
            .map(|i| (i.source, i.storage))
            .chain(block.outputs.iter().map(|o| (o.target, o.storage)))
        {
            let value = source(id).ok_or("invalid clocking signal")?;
            let sample = &plan.signals[usize::from(storage)];
            if sample.width != value.width
                || sample.signed != value.signed
                || sample.bounds != value.bounds
                || sample.integer != value.integer
                || sample.kind.is_two_state() != value.kind.is_two_state()
            {
                return Err("clocking signal and storage types differ");
            }
        }
    }
    Ok(())
}
