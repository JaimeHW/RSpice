//! Which transient clocks can affect a transport delay. This is per instance
//! because ideal voltage sources pin different terminals in each circuit.
use super::setup::{SetupValue, for_each_operand_site};
use super::{Instruction, VerilogADevice, VmError, trailing_operands};
use rspice_veriloga_runtime::transport_delay::DelayTrajectory;
use std::sync::{Arc, OnceLock};

/// Only a prescribed node voltage can certify a time-dependent duration.
pub enum DelayDriver<'a> {
    Circuit,
    Independent,
    Constant(f64),
    Pwl {
        points: &'a [(f64, f64)],
        tolerance: f64,
        times: OnceLock<Option<Arc<[f64]>>>,
    },
}

impl<'a> DelayDriver<'a> {
    /// Share a clock across all sites and instances reading the same source.
    /// A PWL used only for other parts of the circuit needs no time array.
    pub fn pwl(points: &'a [(f64, f64)], tolerance: f64) -> Self {
        Self::Pwl {
            points,
            tolerance,
            times: OnceLock::new(),
        }
    }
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
    maximum: f64,
    context: &super::VmContext,
    stop: f64,
    drive: impl Fn(usize) -> &'a DelayDriver<'a>,
) -> Option<Clock> {
    use Instruction::*;
    let times = [(0., 0.), (stop, stop)];
    let mut driver = None;
    let mut stack: Vec<(f64, f64)> = Vec::new();
    // A guard may select the trajectory only if it is fixed for the
    // instance. Follow lazy branches so an unused arm needs no driver.
    let constant = |(value, gain): (f64, f64)| (gain == 0. && value.is_finite()).then_some(value);
    let boolean = |flag: bool| (f64::from(u8::from(flag)), 0.);
    let mut pc = 0;
    while let Some(op) = duration.get(pc) {
        pc += 1;
        let item = match op {
            JumpIfFalse(skip) => {
                if constant(stack.pop()?)? == 0. {
                    pc = pc.checked_add(*skip)?;
                }
                continue;
            }
            Jump(skip) => {
                pc = pc.checked_add(*skip)?;
                continue;
            }
            IfElse => {
                let other = stack.pop()?;
                let selected = stack.pop()?;
                if constant(stack.pop()?)? != 0. {
                    selected
                } else {
                    other
                }
            }
            Not => boolean(constant(stack.pop()?)? == 0.),
            Gt | Lt | Ge | Le | Eq | Ne | And | Or => {
                let b = constant(stack.pop()?)?;
                let a = constant(stack.pop()?)?;
                boolean(match op {
                    Gt => a > b,
                    Lt => a < b,
                    Ge => a >= b,
                    Le => a <= b,
                    Eq => a == b,
                    Ne => a != b,
                    And => a != 0. && b != 0.,
                    Or => a != 0. || b != 0.,
                    _ => unreachable!(),
                })
            }
            PushConst(value) => (*value, 0.0),
            PushParam(index) => (*context.parameters.get(*index)?, 0.0),
            PushParamGiven(index) => {
                let given = *context.param_given.get(*index)? != 0;
                (f64::from(u8::from(given)), 0.0)
            }
            PushTime | PushVoltage(..) if driver.is_none() => {
                driver = Some(match *op {
                    PushTime => &times[..],
                    PushVoltage(p, n) if n == crate::expr_converter::GROUND_NODE => {
                        match drive(p) {
                            DelayDriver::Pwl { points, .. } => *points,
                            DelayDriver::Constant(v) => {
                                stack.push((*v, 0.));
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
    if pc != duration.len() || stack.len() != 1 {
        return None;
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

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Input {
    /// Only parameters, literals and DC-clamped terminals.
    Static,
    /// A held event variable or a discrete lane read. The settled event
    /// pass stages changes directly, without replaying unrelated corners.
    Discrete,
    /// An independent voltage source, possibly through static arithmetic.
    Source,
    /// The only changing operand is this non-repeating, prescribed waveform.
    Pwl { times: Arc<[f64]>, tolerance: f64 },
    /// A nested delay, evaluated on the same analog pass.
    Local(usize),
    /// Unresolved paths through the circuit (including feedback).
    Circuit,
}

impl Input {
    /// Include both ends of every changing segment, including a ramp at
    /// the origin. A flat prefix at zero is not a delayed event. Keep the
    /// conservative schedule for out-of-order tables and pre-zero ramps.
    fn pwl_edges(points: &[(f64, f64)]) -> Option<Arc<[f64]>> {
        let mut edges = Vec::new();
        for pair in points.windows(2) {
            let (a, x) = pair[0];
            let (b, y) = pair[1];
            if !(0. <= a && a <= b && b.is_finite()) {
                return None;
            }
            if x != y {
                if edges.last() != Some(&a) {
                    edges.push(a);
                }
                if b != a {
                    edges.push(b);
                }
            }
        }
        Some(edges.into())
    }

    fn with_terminal(self, driver: &DelayDriver<'_>) -> Option<Self> {
        match driver {
            DelayDriver::Constant(_) => Some(self),
            DelayDriver::Circuit => None,
            DelayDriver::Pwl {
                points,
                times,
                tolerance,
            } => {
                let Some(times) = times.get_or_init(|| Self::pwl_edges(points)) else {
                    return Some(Self::Source);
                };
                if times.is_empty() {
                    return Some(self);
                }
                match self {
                    Self::Static => Some(Self::Pwl {
                        times: times.clone(),
                        // Allow for source merging and landing on that clock.
                        tolerance: 2. * tolerance,
                    }),
                    Self::Pwl {
                        times: ref other, ..
                    } if Arc::ptr_eq(times, other) => Some(self),
                    _ => Some(Self::Source),
                }
            }
            DelayDriver::Independent => Some(Self::Source),
        }
    }
}

impl VerilogADevice {
    /// Compute after binding the terminals. The schedule is derived again on
    /// resume. All event times and values live in the accepted delay histories.
    pub fn plan_delay_inputs<'a>(
        &mut self,
        stop: f64,
        driven: impl Fn(usize) -> &'a DelayDriver<'a>,
    ) {
        if !self.has_delays() {
            return;
        }
        use Instruction::*;
        let mut inputs = vec![None; self.context.delay_buffers.len()];
        let mut bounds = vec![None; inputs.len()];
        let mut parameters = None;
        let ground = DelayDriver::Constant(0.);
        let unknown = DelayDriver::Circuit;
        let driver = |node| {
            if node == crate::expr_converter::GROUND_NODE {
                &ground
            } else if node < self.model.num_terminals {
                driven(self.node_for_terminal(node))
            } else {
                &unknown
            }
        };
        let setup = self.setup_code();
        for_each_operand_site(&self.model, &mut |site| {
            let (slot, args) = match site.instruction {
                AbsDelayState(slot) => (*slot, 1),
                AbsDelayStateMax(slot) => (*slot, 2),
                _ => return,
            };
            if args == 2 {
                let duration = site.delay.as_ref().and_then(|parts| {
                    let context = parameters.get_or_insert_with(|| self.context.clone());
                    let mut value = |(place, program): (usize, &[Instruction])| {
                        setup
                            .value(SetupValue::Operand(place), program, context)
                            .ok()
                    };
                    let [duration, maximum] = site.operands;
                    let maximum = value(maximum?)?;
                    match duration {
                        Some(duration) => value(duration).map(Clock::Constant),
                        None => clock(parts.duration, maximum, context, stop, driver),
                    }
                });
                let entry = &mut bounds[slot];
                *entry = Some(if entry.as_ref().is_some_and(|prior| *prior != duration) {
                    None
                } else {
                    duration
                });
            }
            let input = site
                .delay
                .and_then(|parts| {
                    let signal = parts.signal;
                    // A direct read must be the entire signal, not just the
                    // last instruction of a conditional's false arm.
                    let direct = parts.merges.get(signal.len()).copied().unwrap_or(0) == 0;
                    match signal.last()? {
                        AbsDelayState(upstream) | AbsDelayStateMax(upstream) if direct => {
                            Some(Input::Local(*upstream))
                        }
                        DiscreteValue if direct => Some(Input::Discrete),
                        _ => {
                            let [part] = trailing_operands(signal, parts.merges, |op| {
                                matches!(op, PushVoltage(..) | PushVariable(_))
                            })?;
                            let mut input = Input::Static;
                            let mut held = false;
                            for op in part {
                                match op {
                                    PushVoltage(p, n) => {
                                        for node in [*p, *n] {
                                            input = input.with_terminal(driver(node))?;
                                        }
                                    }
                                    PushVariable(slot) => {
                                        self.facts
                                            .held_event_variables(&self.model)
                                            .binary_search(slot)
                                            .ok()?;
                                        held = true;
                                    }
                                    _ => {}
                                }
                            }
                            if held {
                                // Mixed discrete and changing analog signals
                                // still need both scheduling paths.
                                matches!(input, Input::Static).then_some(Input::Discrete)
                            } else {
                                Some(input)
                            }
                        }
                    }
                })
                .unwrap_or(Input::Circuit);
            let entry = &mut inputs[slot];
            *entry = Some(if entry.as_ref().is_some_and(|prior| *prior != input) {
                Input::Circuit
            } else {
                input
            });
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
                .map_or(&Input::Circuit, |inputs| &inputs[index]);
            let mark = match input {
                Input::Static | Input::Discrete => false,
                Input::Source => source,
                Input::Pwl { times, tolerance } => {
                    source
                        && times
                            .get(times.partition_point(|&t| t < time - tolerance))
                            .is_some_and(|&t| t <= time + tolerance)
                }
                Input::Local(upstream) => {
                    arrival
                        && buffers[*upstream]
                            .event_arrives_at(time)
                            .map_err(VmError::InvalidRuntimeOperation)?
                }
                Input::Circuit => source || arrival,
            };
            if mark {
                buffers[index].declare_candidate_corner();
                nested |= matches!(input, Input::Local(_) | Input::Circuit);
            }
        }
        if arrival {
            let cascaded = nested && buffers.len() > 1;
            self.stage_delay_arrival(cascaded)?;
        }
        Ok(())
    }

    pub(super) fn stage_delay_arrival(&mut self, cascaded: bool) -> Result<(), VmError> {
        // A jump also changes a downstream integral's or local Laplace
        // filter's outgoing rate. The event bodies already sampled the
        // incoming side, while the next interval starts on the other side.
        if (cascaded
            || !self.context.laplace_filters.is_empty()
            || !self
                .facts
                .runtime_layout(&self.model)
                .integral_slots
                .is_empty())
            && self.context.delay_step_arrives()
        {
            self.stage_discrete_delay_steps(std::iter::empty())?;
        }
        Ok(())
    }
}
