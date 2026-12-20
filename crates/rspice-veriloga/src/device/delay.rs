//! Which transient clocks can affect a transport delay. This is per instance
//! because ideal voltage sources pin different terminals in each circuit.
use super::{Instruction, VerilogADevice, VmError, parameter_only_operands, trailing_operands};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    /// An independent voltage source, possibly through static arithmetic.
    Source,
    /// A nested delay, evaluated on the same analog pass.
    Local(usize),
    /// Unresolved paths through the circuit (including feedback).
    Circuit,
}

impl VerilogADevice {
    /// Compute after binding the terminals. The schedule is derived again on
    /// resume. All event times and values live in the accepted delay histories.
    pub fn plan_delay_inputs(&mut self, driven: impl Fn(usize) -> bool) {
        if !self.has_delays() {
            return;
        }
        use Instruction::*;
        let mut inputs = vec![None; self.context.delay_buffers.len()];
        let mut bounds = vec![None; inputs.len()];
        let mut parameters = None;
        let independent = |node| {
            node == crate::expr_converter::GROUND_NODE
                || (node < self.model.num_terminals && driven(self.node_for_terminal(node)))
        };
        Self::for_each_bytecode_program(&self.model, false, &mut |program, _| {
            for (at, op) in program.instructions.iter().enumerate() {
                let (slot, args) = match op {
                    AbsDelayState(slot) => (*slot, 1),
                    AbsDelayStateMax(slot) => (*slot, 2),
                    _ => continue,
                };
                let before = &program.instructions[..at];
                if args == 2 {
                    let duration = parameter_only_operands(before, args).and_then(|parts| {
                        let context = parameters.get_or_insert_with(|| self.context.clone());
                        super::Vm::new(context)
                            .execute(&crate::codegen::BytecodeProgram {
                                instructions: parts[0].to_vec(),
                            })
                            .ok()
                    });
                    let entry = &mut bounds[slot];
                    *entry = Some(if entry.is_some_and(|prior| prior != duration) {
                        None
                    } else {
                        duration
                    });
                }
                let input = parameter_only_operands(before, args).and_then(|duration| {
                    let end = at - duration.iter().map(|part| part.len()).sum::<usize>();
                    let signal = &before[..end];
                    match signal.last()? {
                        AbsDelayState(upstream) | AbsDelayStateMax(upstream) => Some(Input::Local(*upstream)),
                        _ => trailing_operands(signal, 1, |op| {
                            matches!(op, PushVoltage(p,n) if independent(*p) && independent(*n))
                        }).map(|_| Input::Source),
                    }
                }).unwrap_or(Input::Circuit);
                let entry = &mut inputs[slot];
                *entry = Some(if entry.is_some_and(|prior| prior != input) {
                    Input::Circuit
                } else {
                    input
                });
            }
        });
        for (buffer, bound) in self.context.delay_buffers.iter_mut().zip(bounds) {
            buffer.set_bounded_constant(bound.flatten());
        }
        self.delay_inputs = Some(
            inputs
                .into_iter()
                .map(|s| s.unwrap_or(Input::Circuit))
                .collect(),
        );
    }

    pub fn delay_arrives_at(&self, time: f64) -> bool {
        self.context
            .delay_buffers
            .iter()
            .any(|b| b.event_arrives_at(time).unwrap_or(false))
    }

    /// Propagate into speculative histories only. Each downstream delay owns
    /// its own clock, including coincident arrivals at two different sites.
    pub fn stage_delay_corners(&mut self, source: bool, arrival: bool) -> Result<(), VmError> {
        if self.context.analysis_type != 2 || !self.has_delays() || !(source || arrival) {
            return Ok(());
        }
        let time = self.context.time;
        let buffers = &mut self.context.delay_buffers;
        let mut nested = false;
        for index in 0..buffers.len() {
            let input = self
                .delay_inputs
                .as_ref()
                .map_or(Input::Circuit, |inputs| inputs[index]);
            let mark = match input {
                Input::Source => source,
                Input::Local(upstream) => {
                    arrival
                        && buffers[upstream]
                            .event_arrives_at(time)
                            .map_err(VmError::InvalidRuntimeOperation)?
                }
                Input::Circuit => source || arrival,
            };
            if mark {
                buffers[index].declare_candidate_corner();
                nested |= input != Input::Source;
            }
        }
        if nested && arrival && buffers.len() > 1 && self.context.delay_step_arrives() {
            self.stage_discrete_delay_steps(std::iter::empty())?;
        }
        Ok(())
    }
}
