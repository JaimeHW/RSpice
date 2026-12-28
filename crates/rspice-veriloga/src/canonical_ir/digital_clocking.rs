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
                || s.width != 1
                || !s.procedurally_assignable
                || s.input_variable
                || s.local.is_some()
                || s.kind.is_real()
                || s.kind.is_two_state()
                || s.event != (id == block.event)
                || (id != block.event && !s.synthetic)
            {
                return Err("invalid or shared clocking storage");
            }
        }
    }
    for block in &plan.clocking {
        for id in std::iter::once(block.clock).chain(block.inputs.iter().map(|input| input.source))
        {
            if storage.contains(&id)
                || plan.signal(id).is_none_or(|s| {
                    s.width != 1
                        || s.kind.is_real()
                        || s.event
                        || s.local.is_some()
                        || s.sv_layout.is_some()
                })
            {
                return Err("clocking requires a static one-bit signal");
            }
        }
    }
    Ok(())
}
