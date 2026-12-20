//! Which transient clocks can affect a transport delay. This is per instance
//! because ideal voltage sources pin different terminals in each circuit.
use super::{Instruction, VerilogADevice, VmError, parameter_only_operands, trailing_operands};
use rspice_veriloga_runtime::transport_delay::DelayTrajectory;

/// Only a prescribed node voltage can certify a time-dependent duration.
#[derive(Clone, Copy)]
pub enum DelayDriver<'a> {
    Circuit,
    Independent,
    Constant(f64),
    Pwl(&'a [(f64, f64)]),
}

#[derive(Clone, PartialEq)]
enum Clock {
    Constant(f64),
    Moving(DelayTrajectory),
}

/// Recognize affine arithmetic over time or a single prescribed waveform.
/// Multiplication of two changing operands cannot preserve linear segments.
fn clock<'a>(
    duration: &[Instruction],
    maximum: &[Instruction],
    context: &mut super::VmContext,
    stop: f64,
    drive: impl Fn(usize) -> DelayDriver<'a>,
) -> Option<Clock> {
    use Instruction::*;
    let mut value = |ops: &[Instruction]| {
        super::Vm::new(context)
            .execute(&crate::codegen::BytecodeProgram {
                instructions: ops.to_vec(),
            })
            .ok()
    };
    let maximum = value(maximum)?;
    if parameter_only_operands(duration, 1).is_some() {
        return value(duration).map(Clock::Constant);
    }
    let times = [(0., 0.), (stop, stop)];
    let mut driver = None;
    let mut stack: Vec<(f64, f64)> = Vec::new();
    for op in duration {
        let item = match op {
            PushConst(_) | PushParam(_) | PushParamGiven(_) => {
                (value(std::slice::from_ref(op))?, 0.0)
            }
            PushTime | PushVoltage(..) if driver.is_none() => {
                driver = Some(match *op {
                    PushTime => &times[..],
                    PushVoltage(p, n) if n == crate::expr_converter::GROUND_NODE => {
                        match drive(p) {
                            DelayDriver::Pwl(points) => points,
                            DelayDriver::Constant(v) => {
                                stack.push((v, 0.));
                                continue;
                            }
                            _ => return None,
                        }
                    }
                    _ => return None,
                });
                (0., 1.)
            }
            Neg => {
                let (a, b) = stack.pop()?;
                (-a, -b)
            }
            Add | Sub | Mul | Div => {
                let (c, d) = stack.pop()?;
                let (a, b) = stack.pop()?;
                match op {
                    Add => (a + c, b + d),
                    Sub => (a - c, b - d),
                    Mul if b == 0. || d == 0. => (a * c, b * c + a * d),
                    Div if d == 0. && c != 0. => (a / c, b / c),
                    _ => return None,
                }
            }
            _ => return None,
        };
        stack.push(item);
    }
    let (offset, gain) = stack.pop()?;
    if gain == 0. {
        return Some(Clock::Constant(offset));
    }
    let points = driver?
        .iter()
        .map(|&(time, x)| (time, offset + gain * x))
        .collect::<Vec<_>>();
    DelayTrajectory::new(&points, maximum).map(Clock::Moving)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    /// Only parameters, literals and DC-clamped terminals.
    Static,
    /// A direct read of the discrete lane, explicitly staged at the barrier.
    Discrete,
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
    pub fn plan_delay_inputs<'a>(&mut self, stop: f64, driven: impl Fn(usize) -> DelayDriver<'a>) {
        if !self.has_delays() {
            return;
        }
        use Instruction::*;
        let mut inputs = vec![None; self.context.delay_buffers.len()];
        let mut bounds = vec![None; inputs.len()];
        let mut parameters = None;
        let driver = |node| {
            if node == crate::expr_converter::GROUND_NODE {
                DelayDriver::Constant(0.)
            } else if node < self.model.num_terminals {
                driven(self.node_for_terminal(node))
            } else {
                DelayDriver::Circuit
            }
        };
        Self::for_each_bytecode_program(&self.model, false, &mut |program, _| {
            for (at, op) in program.instructions.iter().enumerate() {
                let (slot, args) = match op {
                    AbsDelayState(slot) => (*slot, 1),
                    AbsDelayStateMax(slot) => (*slot, 2),
                    _ => continue,
                };
                let before = &program.instructions[..at];
                let parts =
                    trailing_operands(before, args, |op| matches!(op, PushTime | PushVoltage(..)));
                if args == 2 {
                    let duration = parts.as_ref().and_then(|parts| {
                        parameter_only_operands(parts[1], 1)?;
                        clock(
                            parts[0],
                            parts[1],
                            parameters.get_or_insert_with(|| self.context.clone()),
                            stop,
                            driver,
                        )
                    });
                    let entry = &mut bounds[slot];
                    *entry = Some(if entry.as_ref().is_some_and(|prior| *prior != duration) {
                        None
                    } else {
                        duration
                    });
                }
                let input = parts
                    .and_then(|duration| {
                        let end = at - duration.iter().map(|part| part.len()).sum::<usize>();
                        let signal = &before[..end];
                        match signal.last()? {
                            AbsDelayState(upstream) | AbsDelayStateMax(upstream) => {
                                Some(Input::Local(*upstream))
                            }
                            DiscreteValue => Some(Input::Discrete),
                            _ => {
                                let parts = trailing_operands(signal, 1, |op| {
                                    matches!(op, PushVoltage(..))
                                })?;
                                let mut input = Input::Static;
                                for op in parts[0] {
                                    if let PushVoltage(p, n) = op {
                                        for node in [*p, *n] {
                                            match driver(node) {
                                                DelayDriver::Constant(_) => (),
                                                DelayDriver::Circuit => return None,
                                                _ => input = Input::Source,
                                            }
                                        }
                                    }
                                }
                                Some(input)
                            }
                        }
                    })
                    .unwrap_or(Input::Circuit);
                let entry = &mut inputs[slot];
                *entry = Some(if entry.is_some_and(|prior| prior != input) {
                    Input::Circuit
                } else {
                    input
                });
            }
        });
        for (buffer, bound) in self.context.delay_buffers.iter_mut().zip(bounds) {
            match bound.flatten() {
                Some(Clock::Constant(value)) => buffer.set_bounded_constant(Some(value)),
                Some(Clock::Moving(path)) => buffer.set_trajectory(Some(path)),
                None => buffer.set_bounded_constant(None),
            }
        }
        self.delay_inputs = Some(
            inputs
                .into_iter()
                .map(|s| s.unwrap_or(Input::Circuit))
                .collect(),
        );
    }

    /// Skip the settled pass when every delay is independent of digital reads.
    pub fn delay_may_read_discrete(&self) -> bool {
        self.has_delays()
            && self.delay_inputs.as_ref().is_none_or(|inputs| {
                inputs
                    .iter()
                    .any(|input| matches!(input, Input::Discrete | Input::Circuit))
            })
    }

    pub fn delay_arrives_at(&self, time: f64) -> Result<bool, VmError> {
        for buffer in &self.context.delay_buffers {
            if buffer
                .event_arrives_at(time)
                .map_err(VmError::InvalidRuntimeOperation)?
            {
                return Ok(true);
            }
        }
        Ok(false)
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
                Input::Static | Input::Discrete => false,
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
