//! Whether the solve that lands on an analog event can already hold what the
//! event changes.
//!
//! A transient trial solves the left limit of its endpoint. The body of a
//! `timer`, `cross` or `above` found there runs after the solve
//! ([`VerilogADevice::run_deferred_event_pass`]), a `transition` or `zi_*`
//! ramp only starts or ends there, a `slew` only stops limiting, and an
//! `absdelay` whose arrival is that instant reads the value before it. The
//! interval that ends on any of them is smooth.
//!
//! Three things a module can do put the change into the solve itself:
//!
//! - An equation reads a condition on time or on the solution outside an
//!   event body: `@(timer(t0)); if ($abstime >= t0) ...`, or the comparator
//!   `@(cross(V(in) - th)); x = V(in) > th; V(out) <+ x;`. The condition has
//!   turned at the event's own point.
//! - A `transition` with no duration, or a `zi_*` sample with none, puts out
//!   its new value at the corner.
//! - The landing lies past a corner or an arrival, because the solver's floor
//!   or a neighbouring breakpoint moved it: the value has passed the corner.

use super::{AssignmentStep, CompiledModel, Instruction, VerilogADevice, VmError};
use crate::codegen::{BytecodeProgram, TableInterpolation};

/// What a module's code alone says about its landings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct InPlaceSteps {
    /// An equation can step where time or the solution passes a condition.
    equations: bool,
    /// Some `transition` can have no duration.
    transitions: bool,
    /// Some `zi_*` sample can have no duration.
    samples: bool,
    /// Sites where the enable can change between two accepted points even
    /// if no analog or digital event updates a held input in the meantime.
    pub(super) live_timer_enables: Option<std::sync::Arc<Vec<bool>>>,
    /// For cross and above, distinguish a held gate from a control which
    /// may differ at the crossing from its value at the trial endpoint.
    pub(super) live_detector_controls: std::collections::BTreeMap<usize, (bool, bool)>,
    /// For each delay, every definition must establish the same hold.
    sampled_inputs: std::collections::BTreeMap<usize, bool>,
}

impl VerilogADevice {
    /// Bind only once the instance's parameter defaults and overrides are
    /// final. An accepted checkpoint skips analysis initialization.
    pub(super) fn configure_sampled_delays(&mut self) {
        if self.context.delay_buffers.is_empty()
            || (self.context.zi_filters.is_empty() && self.context.transition_filters.is_empty())
        {
            return;
        }
        let bound;
        let steps = if self.model.parameters.is_empty() {
            self.facts.in_place_steps(&self.model)
        } else {
            bound = InPlaceSteps::scan(&self.model, Some(&self.context)).0;
            &bound
        };
        for (slot, buffer) in self.context.delay_buffers.iter_mut().enumerate() {
            buffer.configure_sampled_input(steps.sampled_inputs.get(&slot) == Some(&true));
        }
    }

    /// Whether the solve of the point at `landing` can hold a change of the
    /// analog events due by it, so that the interval ending there is not
    /// smooth. Asked at an accepted point, about the next landing.
    pub fn landing_can_hold_event_change(&self, landing: f64) -> Result<bool, VmError> {
        let steps = self.facts.in_place_steps(&self.model);
        if steps.equations {
            return Ok(true);
        }
        let now = self.context.time;
        if self
            .context
            .transition_filters
            .iter()
            .filter_map(|filter| filter.next_event_time(now))
            .any(|corner| corner < landing || (corner == landing && steps.transitions))
        {
            return Ok(true);
        }
        if steps.samples {
            // A sample is taken within a few ulps of its instant.
            let reached = landing + 16.0 * f64::EPSILON * landing.abs();
            for filter in &self.context.zi_filters {
                if filter.participates_in_transient_schedule()
                    && filter
                        .next_event_time(now)
                        .map_err(|error| VmError::InvalidRuntimeOperation(error.to_string()))?
                        <= reached
                {
                    return Ok(true);
                }
            }
        }
        for buffer in &self.context.delay_buffers {
            if !buffer.has_arrival_clock() {
                continue;
            }
            let passed = (|| {
                Ok::<_, String>(match buffer.next_discontinuity_after(now)? {
                    Some(arrival) if arrival <= landing => {
                        arrival < landing || !buffer.event_arrives_at(landing)?
                    }
                    _ => false,
                })
            })()
            .map_err(VmError::InvalidRuntimeOperation)?;
            if passed {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether an equation of the module reads a condition on time or on the
    /// solution outside an event body, so that a crossing's landing solve can
    /// hold the change the crossing marks.
    pub fn equations_step_in_place(&self) -> bool {
        self.facts.in_place_steps(&self.model).equations
    }

    /// Whether the evaluation just made found an analog event at its own point
    /// and an equation can have turned with it there. A crossing whose root
    /// falls on a landing chosen for something else is known only so: it asks
    /// for no refinement.
    pub fn found_event_in_place(&self) -> bool {
        self.context.deferred_an_event() && self.equations_step_in_place()
    }
}

/// How a value of one trial moves as its endpoint nears the landing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Motion {
    /// Fixed for the trial: a constant, a parameter, or a value an earlier
    /// event left.
    Held,
    /// Continuous in time and the solution.
    Continuous,
    /// Jumps where time or the solution passes a condition.
    Stepped,
}

/// Unlike motion at a landing, this proof covers the whole interval.
/// Only static arithmetic over held levels preserves a sampled waveform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hold {
    Fixed,
    Sampled,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Value {
    motion: Motion,
    hold: Hold,
    known: Option<f64>,
    /// One of the values selected into this one is the literal zero.
    zero_arm: bool,
    /// The instruction that computed it, or where its selection ended.
    source: usize,
}

impl Value {
    const HELD: Self = Self {
        hold: Hold::Fixed,
        ..Self::moving(Motion::Held)
    };

    const fn moving(motion: Motion) -> Self {
        Self {
            motion,
            hold: Hold::Unknown,
            known: None,
            zero_arm: false,
            source: usize::MAX,
        }
    }

    fn constant(value: f64) -> Self {
        Self {
            known: Some(value),
            zero_arm: value == 0.0,
            ..Self::HELD
        }
    }

    fn join(self, other: Self) -> Self {
        Self {
            motion: self.motion.max(other.motion),
            hold: self.hold.max(other.hold),
            known: self.known.filter(|_| self.known == other.known),
            zero_arm: self.zero_arm || other.zero_arm,
            source: self.source,
        }
    }
}

/// The values live before one instruction, and the motion of the undecided
/// conditions on the way to it.
#[derive(Debug, Clone, PartialEq)]
struct Path {
    stack: Vec<Value>,
    locals: Vec<Value>,
    condition: Motion,
    condition_hold: Hold,
}

impl Path {
    /// Where two paths meet, a value both computed the same way is that
    /// value; any other was selected by the conditions that parted them.
    fn meet(&mut self, other: Self, at: usize) {
        self.condition = self.condition.max(other.condition);
        self.condition_hold = self.condition_hold.max(other.condition_hold);
        let condition = self.condition;
        if self.locals.len() < other.locals.len() {
            self.locals.resize(other.locals.len(), Value::HELD);
        }
        let pairs = self
            .stack
            .iter_mut()
            .zip(other.stack)
            .chain(self.locals.iter_mut().zip(other.locals));
        for (value, arm) in pairs {
            if value.source != arm.source {
                *value = value.join(arm);
                value.source = at;
                // An instantaneous sample can switch arms at a landing
                // while staying perfectly still between samples.
                value.hold = value.hold.max(self.condition_hold);
                if condition > Motion::Held {
                    value.motion = Motion::Stepped;
                }
            }
        }
    }
}

/// How an instruction's result moves with its operands.
enum Rule {
    /// As the fastest of its operands.
    Follows,
    /// Continuous on its own, however still its operands are.
    Continuous,
    /// Jumps where a moving operand passes some value.
    Steps,
    /// Jumps on its own.
    Stepped,
}

struct Scan<'m> {
    model: &'m CompiledModel,
    bound: Option<&'m super::VmContext>,
    /// `None` until an assignment gives the variable a value.
    variables: Vec<Option<Value>>,
    changed: bool,
    found: InPlaceSteps,
    has_delays: bool,
}

impl InPlaceSteps {
    pub(super) fn of(model: &CompiledModel) -> (Self, Box<[usize]>) {
        Self::scan(model, None)
    }

    fn scan(model: &CompiledModel, bound: Option<&super::VmContext>) -> (Self, Box<[usize]>) {
        let mut variables = vec![None; model.num_variables.max(model.variable_names.len())];
        for &slot in &model.event_state_variables {
            if let Some(variable) = variables.get_mut(slot) {
                *variable = Some(Value::HELD);
            }
        }
        let mut scan = Scan {
            model,
            bound,
            variables,
            changed: true,
            found: Self::default(),
            has_delays: false,
        };
        // Assignments are followed without their order, to a fixed point, so
        // every definition of a variable reaches every read of it.
        while std::mem::take(&mut scan.changed) {
            scan.found = Self::default();
            scan.steps(&model.assignment_steps, Motion::Held);
        }
        let mut equations = model
            .switch_branch_variables
            .iter()
            .any(|&slot| scan.variable(slot).motion == Motion::Stepped);
        for stamp in &model.stamp_programs {
            equations |= scan.program(&stamp.value_program).motion == Motion::Stepped;
        }
        scan.found.equations = equations;
        // Delay planning needs the same fixed point. Event slots may also
        // have ordinary assignments, so their storage class alone is not
        // evidence that an input holds between deferred events.
        let held = if scan.has_delays {
            model
                .event_state_variables
                .iter()
                .copied()
                .filter(|slot| {
                    scan.variable(*slot).motion == Motion::Held
                        && model
                            .evaluation_input_variables
                            .binary_search(slot)
                            .is_err()
                })
                .collect()
        } else {
            Box::default()
        };
        (scan.found, held)
    }
}

impl Scan<'_> {
    fn variable(&self, slot: usize) -> Value {
        self.variables
            .get(slot)
            .copied()
            .flatten()
            .unwrap_or(Value::HELD)
    }

    fn assign(&mut self, slot: usize, mut value: Value, condition: Motion) {
        if condition > Motion::Held {
            value.motion = Motion::Stepped;
            value.hold = Hold::Unknown;
        }
        value.zero_arm = false;
        value.source = usize::MAX;
        let Some(variable) = self.variables.get_mut(slot) else {
            return;
        };
        let joined = variable.map_or(value, |held| held.join(value));
        if *variable != Some(joined) {
            *variable = Some(joined);
            self.changed = true;
        }
    }

    /// `condition` is the motion of the loop conditions around the steps.
    fn steps(&mut self, steps: &[AssignmentStep], condition: Motion) {
        for step in steps {
            match step {
                AssignmentStep::Assign(assignment) => {
                    let value = self.program(&assignment.program);
                    self.assign(assignment.var_index, value, condition);
                }
                AssignmentStep::AssignIndexed {
                    base,
                    len,
                    index,
                    value,
                    ..
                } => {
                    let index = self.program(index).motion;
                    let mut value = self.program(value);
                    value.known = None;
                    for slot in *base..base.saturating_add(*len).min(self.variables.len()) {
                        self.assign(slot, value, condition.max(index));
                    }
                }
                AssignmentStep::Loop {
                    condition: test,
                    body,
                } => {
                    let test = self.program(test).motion;
                    self.steps(body, condition.max(test));
                }
                // Initialization runs before the analysis; a task is not an
                // equation.
                AssignmentStep::Initialization { .. } | AssignmentStep::Task(_) => {}
            }
        }
    }

    /// The value `program` leaves. Jumps run forward, so one pass in program
    /// order meets every path before it goes on; a program that loops is
    /// taken to step.
    fn program(&mut self, program: &BytecodeProgram) -> Value {
        let code = &program.instructions;
        let mut paths: Vec<Option<Path>> = vec![None; code.len() + 1];
        paths[0] = Some(Path {
            stack: Vec::new(),
            locals: Vec::new(),
            condition: Motion::Held,
            condition_hold: Hold::Fixed,
        });
        for at in 0..code.len() {
            let Some(mut path) = paths[at].take() else {
                continue;
            };
            let mut go = |target: usize, path: Path| {
                if let Some(slot) = paths.get_mut(target) {
                    match slot {
                        Some(met) => met.meet(path, code.len() + target),
                        None => *slot = Some(path),
                    }
                }
            };
            match &code[at] {
                Instruction::Jump(skip) => go(at + 1 + skip, path),
                Instruction::JumpIfFalse(skip) => {
                    let Some(test) = path.stack.pop() else {
                        return Value::moving(Motion::Stepped);
                    };
                    if test.known.is_none() {
                        path.condition = path.condition.max(test.motion);
                        path.condition_hold = path.condition_hold.max(test.hold);
                    }
                    if test.known != Some(0.0) {
                        go(at + 1, path.clone());
                    }
                    if test.known.is_none_or(|known| known == 0.0) {
                        go(at + 1 + skip, path);
                    }
                }
                Instruction::JumpBack(_) => return Value::moving(Motion::Stepped),
                Instruction::StoreLocal(local) => {
                    let Some(value) = path.stack.pop() else {
                        return Value::moving(Motion::Stepped);
                    };
                    if path.locals.len() <= *local {
                        path.locals.resize(*local + 1, Value::HELD);
                    }
                    path.locals[*local] = value;
                    go(at + 1, path);
                }
                instruction => {
                    let Some(mut value) = self.evaluate(instruction, &mut path) else {
                        return Value::moving(Motion::Stepped);
                    };
                    value.source = at;
                    path.stack.push(value);
                    go(at + 1, path);
                }
            }
        }
        paths
            .pop()
            .flatten()
            .and_then(|mut path| path.stack.pop())
            .unwrap_or(Value::moving(Motion::Stepped))
    }

    /// The value one instruction pushes, with its operands taken off the
    /// stack; `None` when they are not there.
    fn evaluate(&mut self, instruction: &Instruction, path: &mut Path) -> Option<Value> {
        use Instruction::*;
        let (operands, rule) = match instruction {
            PushConst(value) => return Some(Value::constant(*value)),
            PushParam(index) if let Some(ctx) = self.bound => {
                return Some(Value::constant(*ctx.parameters.get(*index)?));
            }
            PushParamGiven(index) if let Some(ctx) = self.bound => {
                return Some(Value::constant(f64::from(ctx.is_param_given(*index))));
            }
            PushVariable(slot) => return Some(self.variable(*slot)),
            LoadLocal(local) => return path.locals.get(*local).copied(),
            // Fixed for the trial: parameters and the host's own values.
            PushParam(_)
            | PushParamGiven(_)
            | PushTemperature
            | PushVt
            | PushVtPerKelvin
            | PushMfactor
            | PushSimParamValue(_)
            | PushSimParamPresent(_)
            | PushPortConnected(_) => (0, Rule::Follows),
            // `initial_step` is over before any landing, and what a
            // `final_step` body does at the stop time is asked separately
            // (`VerilogADevice::final_step_feeds_equations`).
            Analysis(id) => {
                let step = ["__rspice_initial_step", "__rspice_final_step"]
                    .into_iter()
                    .any(|name| rspice_veriloga_runtime::analysis_query_id(name) == Some(*id));
                return Some(if step {
                    Value::constant(0.0)
                } else {
                    Value::HELD
                });
            }
            PushTime
            | PushVoltage(..)
            | PushCurrent(..)
            | PushInternalVoltage(_)
            | PushBranchCurrent(_) => (0, Rule::Continuous),
            // An event found in a trial does not fire in it, and small-signal
            // noise adds nothing to it.
            CrossState(site) | AboveState(site) => {
                let crossing = matches!(instruction, CrossState(_));
                let direction = crossing && path.stack.iter().rev().nth(3)?.motion > Motion::Held;
                let enable = path.stack.last()?.motion > Motion::Held;
                if direction || enable {
                    let flags = self.found.live_detector_controls.entry(*site).or_default();
                    flags.0 |= direction;
                    flags.1 |= enable;
                }
                return zero(path, if crossing { 5 } else { 4 });
            }
            TimerState(site) => {
                if path.stack.last()?.motion > Motion::Held {
                    let sites = std::sync::Arc::make_mut(
                        self.found
                            .live_timer_enables
                            .get_or_insert_with(Default::default),
                    );
                    if sites.len() <= *site {
                        sites.resize(*site + 1, false);
                    }
                    sites[*site] = true;
                }
                return zero(path, 4);
            }
            WhiteNoise => return zero(path, 1),
            FlickerNoise => return zero(path, 2),
            PushVariableDyn(read) => {
                let crate::codegen::VariableRead { base, len, .. } = read.as_ref();
                let index = path.stack.pop()?;
                let mut value = Value::HELD;
                for slot in *base..base.saturating_add(*len).min(self.variables.len()) {
                    value = value.join(self.variable(slot));
                }
                if index.motion > Motion::Held {
                    value.motion = Motion::Stepped;
                    value.hold = Hold::Unknown;
                }
                return Some(value);
            }
            // Discrete values are read at their left limit.
            PushDiscreteVariableDyn(_) | ArrayIndex { .. } => (1, Rule::Steps),
            PushPackedVariableDyn(_) => (2, Rule::Steps),
            Neg
            | Abs
            | Sqrt
            | Exp
            | Log
            | Log10
            | Sin
            | Cos
            | Tan
            | Sinh
            | Cosh
            | Tanh
            | Limexp
            | LimitedExp
            | Asin
            | Acos
            | Atan
            | Asinh
            | Acosh
            | Atanh
            | ExpM1
            | Ln1p
            | IdtJacobian
            | NamedLimiterPrevious(_)
            | DdtState(_)
            | RowIntegratedDdt => (1, Rule::Follows),
            Add
            | Sub
            | Mul
            | Div
            | Pow
            | FnPow
            | Min
            | Max
            | Hypot
            | CheckedValue
            | DiscreteValue
            | LimitState(_)
            | NamedLimiterStore(_)
            | DdtDerivativeState(_)
            | RowIntegratedDdtDerivative => (2, Rule::Follows),
            TangentProduct(op) => (op.operands(), Rule::Follows),
            SumProductsDiv(terms) => (terms.checked_mul(2)?.checked_add(1)?, Rule::Follows),
            Floor | Ceil | Not => (1, Rule::Steps),
            Mod | RemainderQuotient | ExpTail | Atan2 | Shl | Shr | BitAnd | BitOr | BitXor
            | IntegerArithmetic(_) | Gt | Lt | Ge | Le | Eq | Ne | And | Or => (2, Rule::Steps),
            IfElse => {
                let other = path.stack.pop()?;
                let then = path.stack.pop()?;
                let test = path.stack.pop()?;
                return Some(match test.known {
                    Some(known) if known != 0.0 => then,
                    Some(_) => other,
                    None => {
                        let mut value = then.join(other);
                        value.hold = value.hold.max(test.hold);
                        if test.motion > Motion::Held {
                            value.motion = Motion::Stepped;
                        }
                        value
                    }
                });
            }
            LaplaceState(_) | LaplaceStateDerivative(_) => (1, Rule::Continuous),
            AbsDelayState(slot) | AbsDelayStateMax(slot) => {
                self.has_delays = true;
                let operands = if matches!(instruction, AbsDelayState(_)) {
                    2
                } else {
                    3
                };
                let input = path.stack.len().checked_sub(operands)?;
                let sampled = path.stack[input].hold == Hold::Sampled;
                self.found
                    .sampled_inputs
                    .entry(*slot)
                    .and_modify(|held| *held &= sampled)
                    .or_insert(sampled);
                (operands, Rule::Continuous)
            }
            IdtState(_) => (2, Rule::Continuous),
            IdtDerivativeState(_) | SlewState(_) => (3, Rule::Continuous),
            AbsDelayStateDerivative(_) | AbsDelayStateMixedDerivative(_) => (4, Rule::Continuous),
            AbsDelayStateDerivativeMax(_) | AbsDelayStateMixedDerivativeMax(_) => {
                (5, Rule::Continuous)
            }
            SlewStateDerivative(_) => (6, Rule::Continuous),
            // The phase jumps where it wraps.
            IdtModState(_) => (4, Rule::Stepped),
            IdtModDerivativeState(_) => (6, Rule::Stepped),
            LastCrossingState(_) => (2, Rule::Stepped),
            SystemCall { operands, .. } => (usize::try_from(*operands).ok()?, Rule::Stepped),
            SystemOutput { .. } => (1, Rule::Stepped),
            // A ramp of some duration starts from the value before the step
            // that asks for it, so a step of the input stops here. Both times
            // are the `default_transition` where the expression is zero, so
            // only a zero default leaves a ramp none.
            TransitionState(_) => {
                let fall = path.stack.pop()?;
                let rise = path.stack.pop()?;
                let delay = path.stack.pop()?;
                let input = path.stack.pop()?;
                let instant = rise.zero_arm || fall.zero_arm;
                self.found.transitions |= instant;
                let mut value = Value::moving(if instant {
                    input.motion.max(delay.motion).max(Motion::Continuous)
                } else {
                    Motion::Continuous
                });
                if rise.known == Some(0.0)
                    && fall.known == Some(0.0)
                    && delay.hold == Hold::Fixed
                    && input.hold != Hold::Unknown
                {
                    value.hold = Hold::Sampled;
                }
                return Some(value);
            }
            TransitionStateDerivative(_) => (5, Rule::Stepped),
            // The output holds between samples. A filter contributed directly
            // refuses a sample with no duration as it runs.
            ZiState(layout) => {
                let transition = path.stack.last()?.known;
                self.found.samples |=
                    !layout.direct_assignment && !transition.is_some_and(|time| time > 0.0);
                let kept = path.stack.len().checked_sub(layout.operand_count())?;
                path.stack.truncate(kept);
                let mut value = Value::moving(Motion::Continuous);
                if !layout.direct_assignment && transition == Some(0.0) {
                    value.hold = Hold::Sampled;
                }
                return Some(value);
            }
            ZiStateDerivative(layout) => (layout.operand_count(), Rule::Stepped),
            TableLookup(slot) => (1, self.table_rule(*slot)),
            TableGrid {
                slot, dimensions, ..
            } => (usize::from(*dimensions), self.table_rule(*slot)),
            TableDerivativeApply(_) | TableHigherDerivativeApply(..) => (2, Rule::Steps),
            Jump(_) | JumpIfFalse(_) | JumpBack(_) | StoreLocal(_) => return None,
        };
        let taken = path
            .stack
            .split_off(path.stack.len().checked_sub(operands)?);
        if let Some(value) = folded(instruction, &taken) {
            return Some(Value::constant(value));
        }
        let fastest = taken
            .iter()
            .map(|value| value.motion)
            .max()
            .unwrap_or(Motion::Held);
        let mut result = Value::moving(match rule {
            Rule::Follows => fastest,
            Rule::Continuous => fastest.max(Motion::Continuous),
            Rule::Steps if fastest == Motion::Held => Motion::Held,
            Rule::Steps | Rule::Stepped => Motion::Stepped,
        });
        if super::pure_parameter_arity(instruction).is_some() {
            result.hold = taken
                .iter()
                .map(|value| value.hold)
                .max()
                .unwrap_or(Hold::Fixed);
        }
        Some(result)
    }

    /// A closest-point axis steps halfway between its points.
    fn table_rule(&self, slot: usize) -> Rule {
        let closest = |interpolation| interpolation == TableInterpolation::Discrete;
        match self.model.lookup_tables.get(slot) {
            Some(table)
                if !closest(table.control.interpolation)
                    && table.grid.as_ref().is_none_or(|grid| {
                        !grid
                            .controls
                            .iter()
                            .any(|control| closest(control.interpolation))
                    }) =>
            {
                Rule::Follows
            }
            _ => Rule::Steps,
        }
    }
}

/// Take `operands` values off the stack for one that is always zero.
fn zero(path: &mut Path, operands: usize) -> Option<Value> {
    let kept = path.stack.len().checked_sub(operands)?;
    path.stack.truncate(kept);
    Some(Value::constant(0.0))
}

/// The value of a condition whose operands decide it. An event that does not
/// fire reaches its body's guard through these.
fn folded(instruction: &Instruction, operands: &[Value]) -> Option<f64> {
    let truth = |value: bool| Some(f64::from(u8::from(value)));
    match (instruction, operands) {
        (Instruction::Neg, [value]) => Some(-value.known?),
        (Instruction::Abs, [value]) => Some(value.known?.abs()),
        (Instruction::Mul, [a, b]) => Some(a.known? * b.known?).filter(|v| v.is_finite()),
        (Instruction::Not, [value]) => truth(value.known? == 0.0),
        (Instruction::And, [a, b]) => {
            if a.known == Some(0.0) || b.known == Some(0.0) {
                return Some(0.0);
            }
            truth(a.known? != 0.0 && b.known? != 0.0)
        }
        (Instruction::Or, [a, b]) => truth(a.known? != 0.0 || b.known? != 0.0),
        (Instruction::Eq, [a, b]) => truth(a.known? == b.known?),
        (Instruction::Ne, [a, b]) => truth(a.known? != b.known?),
        (Instruction::Gt, [a, b]) => truth(a.known? > b.known?),
        (Instruction::Lt, [a, b]) => truth(a.known? < b.known?),
        (Instruction::Ge, [a, b]) => truth(a.known? >= b.known?),
        (Instruction::Le, [a, b]) => truth(a.known? <= b.known?),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompilerOptions, VerilogACompiler};

    fn steps_with(directives: &str, body: &str) -> InPlaceSteps {
        let source = format!(
            "`include \"disciplines.vams\"\n{directives}\nmodule m(in, out);\n inout in, out;\n \
             electrical in, out;\n parameter real th = 0.5;\n parameter real tr = 1u;\n \
             parameter integer mode = 1;\n real x = 0.0;\n real y = 0.0;\n real w[0:3];\n \
             integer n = 0, i;\n analog begin\n  {body}\n end\nendmodule\n"
        );
        let model = VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(&source, None)
            .unwrap_or_else(|error| panic!("{body}: {error}"))
            .model;
        InPlaceSteps::of(&model).0
    }

    fn equations(body: &str) -> bool {
        steps_with("", body).equations
    }

    #[test]
    fn a_value_an_event_body_leaves_does_not_step_its_own_landing() {
        for body in [
            "@(timer(1u)) x = 1;\n V(out) <+ x;",
            "@(timer(0, 1u)) x = $abstime;\n V(out) <+ x;",
            "@(cross(V(in) - th, +1)) x = V(in) > th;\n V(out) <+ x;",
            "@(above(V(in) - th)) x = 1;\n @(initial_step) x = V(in) > th;\n V(out) <+ x;",
            // A divider: the body's own conditions, and one on what it left.
            "@(cross(V(in) - th, +1)) begin n = n + 1; if (n == 4) begin n = 0; x = 1 - x; end \
             end\n V(out) <+ (n > 2) ? x : -x;",
            "@(timer(1u) or cross(V(in) - th)) begin for (i = 0; i < 4; i = i + 1) w[i] = i; end\n \
             V(out) <+ w[n];",
            // A condition on a parameter decides nothing during the run.
            "if (mode == 1) x = V(in); else x = 2*V(in);\n V(out) <+ x;",
            // A condition no equation reads.
            "y = V(in) > th;\n V(out) <+ V(in) + 1m*sin(6.28*$abstime);",
        ] {
            assert!(!equations(body), "{body}");
        }
    }

    #[test]
    fn a_condition_outside_the_body_steps_the_landing() {
        for body in [
            "@(timer(1u)) ;\n V(out) <+ ($abstime >= 1u) ? 1 : 0;",
            "@(timer(1u)) ;\n if ($abstime >= 1u) x = 1; else x = 0;\n V(out) <+ x;",
            "@(cross(V(in) - th, +1)) ;\n if (V(in) > th) x = 1; else x = 0;\n V(out) <+ x;",
            "@(cross(V(in) - th, +1)) ;\n if (V(in) > th) I(out) <+ V(out)*1m;",
            "@(cross(V(in) - th, +1)) ;\n V(out) <+ last_crossing(V(in) - th, +1);",
            "@(cross(V(in) - th, +1)) ;\n n = V(in);\n V(out) <+ n;",
            "@(cross(V(in) - th, +1)) ;\n V(out) <+ w[V(in) > th];",
            "@(cross(V(in) - th, +1)) ;\n V(out) <+ slew(V(in) > th, 1M, -1M);",
            "@(timer(1u)) ;\n V(out) <+ idtmod(1M, 0, 1);",
        ] {
            assert!(equations(body), "{body}");
        }
    }

    #[test]
    fn a_ramp_of_some_duration_keeps_a_step_off_the_landing() {
        for times in ["", ", 0, 0", ", 0, 10n", ", 0, tr", ", 0, tr, 2*tr"] {
            let body = format!(
                "@(cross(V(in) - th, +1)) ;\n x = V(in) > th;\n V(out) <+ transition(x{times});"
            );
            let steps = steps_with("", &body);
            assert_eq!(steps, InPlaceSteps::default(), "{body}");
            // A zero default leaves a zero time as it is.
            let steps = steps_with("`default_transition 0", &body);
            let instant = !times.ends_with("10n");
            assert_eq!(steps.equations, instant, "{body}");
            assert_eq!(steps.transitions, instant, "{body}");
        }
    }

    #[test]
    fn a_sample_steps_its_edge_only_without_a_transition_time() {
        let zi = |call: &str| steps_with("", call).samples;
        assert!(!zi("V(out) <+ zi_nd(V(in), {1.0}, {1.0}, 1u, tr, 0);"));
        assert!(!zi(
            "x = zi_nd(V(in), {1.0}, {1.0}, 1u, 10n, 0);\n V(out) <+ x;"
        ));
        assert!(zi(
            "x = zi_nd(V(in), {1.0}, {1.0}, 1u, 0, 0);\n V(out) <+ x;"
        ));
        assert!(zi(
            "x = zi_nd(V(in), {1.0}, {1.0}, 1u, tr, 0);\n V(out) <+ x;"
        ));
    }
}
