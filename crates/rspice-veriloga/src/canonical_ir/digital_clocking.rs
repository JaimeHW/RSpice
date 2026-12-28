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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigitalClockingInput {
    pub source: DigitalSignalId,
    pub storage: DigitalSignalId,
    /// #0 selects the observed value. #1step selects the preponed sample.
    pub observed: bool,
}

impl DigitalClockingBlock {
    pub(super) fn storage(&self) -> impl Iterator<Item = DigitalSignalId> + '_ {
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
    }
}

pub(super) fn validate(plan: &CanonicalDigitalPlan) -> Result<(), &'static str> {
    if plan.clocking.is_empty() {
        return Ok(());
    }
    let mut storage = std::collections::HashSet::new();
    for block in &plan.clocking {
        if block.inputs.is_empty() {
            return Err("clocking block has no inputs");
        }
        for id in block.storage() {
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
    for block in &plan.clocking {
        if source(block.clock).is_none_or(|s| s.width != 1) {
            return Err("clocking requires a static one-bit clock");
        }
        for input in &block.inputs {
            let value = source(input.source).ok_or("invalid clocking input")?;
            let sample = &plan.signals[usize::from(input.storage)];
            if sample.width != value.width
                || sample.signed != value.signed
                || sample.bounds != value.bounds
                || sample.integer != value.integer
                || sample.kind.is_two_state() != value.kind.is_two_state()
            {
                return Err("clocking input and sampled storage types differ");
            }
        }
    }
    Ok(())
}
