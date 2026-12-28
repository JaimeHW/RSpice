//! IEEE 1800-2017 sections 4 and 16. Capture only inputs which actually
//! change. Their first old value is the preponed value for this slot.
//! A physical crossing can share its rounded tick with a later timer.
use super::*;
use rspice_veriloga::canonical_ir::DigitalClock;
use rspice_veriloga::canonical_ir::digital_eval::classify_edge;
use rspice_veriloga::canonical_ir::digital_properties::{
    MAX_OPERATIONS, PropertyFailure, PropertyOp as Op, Sample,
};
use rspice_veriloga::four_state::FourStateBit as Bit;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Slot {
    tick: u64,
    seconds: u64,
}
impl From<DigitalClock> for Slot {
    fn from(clock: DigitalClock) -> Self {
        Self {
            tick: clock.tick,
            seconds: clock.absolute_seconds.to_bits(),
        }
    }
}
impl Slot {
    fn time(self) -> f64 {
        f64::from_bits(self.seconds)
    }
    fn valid(self) -> bool {
        self.time().is_finite() && self.time() >= 0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Attempt {
    sample: u64,
    started: Slot,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    sample: u64,
    last: Option<Slot>,
    pending: VecDeque<Attempt>,
    history: Vec<VecDeque<Bit>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Image {
    slot: Option<Slot>,
    previous: BTreeMap<DigitalSignalId, Bit>,
    states: Vec<State>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    clocking: Vec<Option<Slot>>,
}

impl Image {
    pub(super) fn cells(&self) -> usize {
        self.states.iter().fold(
            self.previous.len().saturating_add(self.clocking.len()),
            |total, state| {
                state.history.iter().fold(
                    total.saturating_add(state.pending.len()),
                    |total, values| total.saturating_add(values.len()),
                )
            },
        )
    }
}

#[derive(Debug, Default)]
struct Watched {
    clocks: Vec<usize>,
    blocks: Vec<usize>,
    resets: Vec<(usize, Bit)>,
}

#[derive(Debug, Default)]
struct Index {
    watched: BTreeMap<DigitalSignalId, Watched>,
    histories: Vec<Vec<(DigitalSignalId, usize, Bit)>>,
}

#[derive(Debug, Clone)]
pub(super) struct Properties {
    index: Arc<Index>,
    image: Image,
    ready: Vec<usize>,
    clocked: Vec<usize>,
    failures: Vec<Failure>,
}

#[derive(Clone, Debug)]
struct Failure {
    property: usize,
    attempt: Attempt,
    value: Bit,
    sampled: String,
}

fn binary(value: bool) -> Bit {
    if value { Bit::One } else { Bit::Zero }
}
fn read(store: &DigitalSignalStore, id: DigitalSignalId) -> Bit {
    store.value(id).expect("validated assertion operand").bit(0)
}

// IEEE 1800-2017 16.5.1. A net can be undriven (Z), but its default
// sample comes from its data type. Static variables include the initializer.
fn default_sample(plan: &CanonicalDigitalPlan, id: DigitalSignalId) -> Bit {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let signal = &plan.signals[usize::from(id)];
    if signal.procedurally_assignable
        && let Some(DigitalInitialValue::FourState(value)) = &signal.initial_value
    {
        value.bit(0)
    } else if signal.kind.is_two_state() {
        Bit::Zero
    } else {
        Bit::Unknown
    }
}

impl Properties {
    pub(super) fn for_plan(plan: &CanonicalDigitalPlan) -> Option<Box<Self>> {
        if plan.properties.is_empty() && plan.clocking.is_empty() {
            return None;
        }
        let mut index = Index::default();
        let mut image = Image::default();
        for (n, property) in plan.properties.iter().enumerate() {
            index
                .watched
                .entry(property.clock)
                .or_default()
                .clocks
                .push(n);
            if let Some((id, high)) = property.disable {
                index
                    .watched
                    .entry(id)
                    .or_default()
                    .resets
                    .push((n, binary(high)));
            }
            let mut depths = BTreeMap::<_, usize>::new();
            for op in property.antecedent.iter().chain(&property.consequent) {
                if let &Op::Read(id, kind) = op {
                    index.watched.entry(id).or_default();
                    let depth = kind.history();
                    if depth != 0 {
                        let limit = depths.entry(id).or_default();
                        *limit = (*limit).max(depth);
                    }
                }
            }
            image.states.push(State {
                history: vec![VecDeque::new(); depths.len()],
                ..State::default()
            });
            index.histories.push(
                depths
                    .into_iter()
                    .map(|(id, depth)| (id, depth, default_sample(plan, id)))
                    .collect(),
            );
        }
        image.clocking.resize(plan.clocking.len(), None);
        for (n, block) in plan.clocking.iter().enumerate() {
            index.watched.entry(block.clock).or_default().blocks.push(n);
            for input in &block.inputs {
                if !input.observed {
                    index.watched.entry(input.source).or_default();
                }
            }
        }
        Some(Box::new(Self {
            index: Arc::new(index),
            image,
            ready: Vec::new(),
            clocked: Vec::new(),
            failures: Vec::new(),
        }))
    }

    pub(super) fn watch(&self, store: &mut DigitalSignalStore) {
        for &id in self.index.watched.keys() {
            store.watch(id)
        }
    }

    pub(super) fn changed(
        &mut self,
        plan: &CanonicalDigitalPlan,
        clock: DigitalClock,
        changes: &[SignalTransition],
    ) -> Result<(), DigitalRunError> {
        let slot = Slot::from(clock);
        for change in changes {
            let Some(watch) = self.index.watched.get(&change.signal) else {
                continue;
            };
            let TransitionValues::FourState { previous, next } = &change.values else {
                continue;
            };
            if self.image.slot != Some(slot) {
                if !self.ready.is_empty() || !self.clocked.is_empty() {
                    return Err(DigitalRunError::ExternalExecution {
                        detail:
                            "a new physical clock slot started before assertion evaluation settled"
                                .into(),
                    });
                }
                self.image.previous.clear();
                self.image.slot = Some(slot);
            }
            let (before, after) = (previous.bit(0), next.bit(0));
            self.image.previous.entry(change.signal).or_insert(before);
            // A reset between clock edges cancels all outstanding obligations
            // even if it deasserts before the next Observed region.
            for &(index, level) in &watch.resets {
                if after == level {
                    self.image.states[index].pending.clear()
                }
            }
            let Some(edge) = classify_edge(before, after) else {
                continue;
            };
            for &index in &watch.blocks {
                let block = &plan.clocking[index];
                if block.edge != edge {
                    continue;
                }
                if self.image.clocking[index].replace(slot) == Some(slot) {
                    return Err(DigitalRunError::ExternalExecution {
                        detail: format!(
                            "clocking block `{}` triggered twice at tick {} ({} s)",
                            plan.signals[usize::from(block.event)].name,
                            clock.tick,
                            clock.absolute_seconds
                        ),
                    });
                }
                self.clocked.push(index);
            }
            for &index in &watch.clocks {
                if plan.properties[index].edge != edge {
                    continue;
                }
                let state = &mut self.image.states[index];
                if state.last == Some(slot) {
                    return Err(DigitalRunError::ExternalExecution {
                        detail: format!(
                            "concurrent assertion clock `{}` triggered more than once at tick {} ({} s)",
                            plan.signals[usize::from(change.signal)].name,
                            clock.tick,
                            clock.absolute_seconds
                        ),
                    });
                }
                state.last = Some(slot);
                self.ready.push(index);
            }
        }
        Ok(())
    }

    /// Evaluate all attempts against the shared sample before running
    /// any action. Blocking writes re-enter Active before postponed tasks.
    pub(super) fn observe(
        &mut self,
        plan: &CanonicalDigitalPlan,
        store: &mut DigitalSignalStore,
        effects: &mut HdlEffects,
    ) -> Result<bool, DigitalRunError> {
        if self.ready.is_empty() && self.clocked.is_empty() {
            return Ok(false);
        }
        let slot = self.image.slot.expect("queued clock");
        let clock = DigitalClock {
            tick: slot.tick,
            absolute_seconds: slot.time(),
        };
        let sample = |id, store: &DigitalSignalStore| {
            if clock.absolute_seconds == 0.0 {
                return default_sample(plan, id);
            }
            self.image
                .previous
                .get(&id)
                .copied()
                .unwrap_or_else(|| read(store, id))
        };
        for index in self.ready.drain(..) {
            let property = &plan.properties[index];
            let state = &mut self.image.states[index];
            state.sample = state
                .sample
                .checked_add(1)
                .ok_or(DigitalRunError::EventSequenceOverflow)?;
            let inputs = &self.index.histories[index];
            let operand = |id, kind: Sample| {
                let current = sample(id, store);
                let depth = kind.history();
                if depth == 0 {
                    return current;
                }
                let at = inputs
                    .binary_search_by_key(&id, |&(id, _, _)| id)
                    .expect("history input");
                let old = state.history[at]
                    .get(depth - 1)
                    .copied()
                    .unwrap_or(inputs[at].2);
                match kind {
                    Sample::Current => current,
                    Sample::Past(_) => old,
                    Sample::Stable => binary(current == old),
                    Sample::Rose => binary(current == Bit::One && old != Bit::One),
                    Sample::Fell => binary(current == Bit::Zero && old != Bit::Zero),
                }
            };
            let disabled = property
                .disable
                .is_some_and(|(id, high)| read(store, id) == binary(high));
            if disabled {
                state.pending.clear();
            } else {
                if property.antecedent.is_empty()
                    || evaluate(&property.antecedent, &operand) == Bit::One
                {
                    state.pending.push_back(Attempt {
                        sample: state.sample,
                        started: slot,
                    });
                }
                // Every attempt has the same delay window. A true observation
                // satisfies the whole eligible prefix, otherwise expire only
                // attempts that have exhausted their final possible tick.
                let (min, max) = property.window;
                if state
                    .pending
                    .front()
                    .is_some_and(|a| state.sample - a.sample >= u64::from(min))
                {
                    let value = evaluate(&property.consequent, &operand);
                    let threshold = if value == Bit::One { min } else { max };
                    while state
                        .pending
                        .front()
                        .is_some_and(|a| state.sample - a.sample >= u64::from(threshold))
                    {
                        let attempt = state.pending.pop_front().expect("eligible attempt");
                        if value != Bit::One {
                            self.failures.push(Failure {
                                property: index,
                                attempt,
                                value,
                                sampled: if matches!(property.failure, PropertyFailure::Error(_)) {
                                    sampled_values(plan, property, &operand)
                                } else {
                                    String::new()
                                },
                            });
                        }
                    }
                }
            }
            // disable iff cancels attempts. It does not gate the sampling clock.
            for (&(id, limit, _), history) in inputs.iter().zip(&mut state.history) {
                if history.len() == limit {
                    history.pop_back();
                }
                history.push_front(sample(id, store));
            }
        }
        let mut wrote = false;
        // IEEE 1800-2017 14.13. Sample every input before the named
        // event wakes any waiter. A reactive repair in the same time
        // slot must not change the value already sampled for #0.
        for index in self.clocked.drain(..) {
            let block = &plan.clocking[index];
            for input in &block.inputs {
                let value = if input.observed {
                    read(store, input.source)
                } else {
                    sample(input.source, store)
                };
                if read(store, input.storage) != value {
                    store.write_signal(input.storage, FourStateValue::splat(1, value));
                }
            }
            let next = u64::from(read(store, block.event) != Bit::One);
            store.write_signal(block.event, FourStateValue::from_u64(1, next));
            wrote = true;
        }
        for failure in self.failures.drain(..) {
            let property = &plan.properties[failure.property];
            match &property.failure {
                PropertyFailure::Error(message) => {
                    let detail = format!(
                        "failed at tick {}, sample {} (attempt {} from tick {}, sampled result {}{}){}{}",
                        clock.tick,
                        self.image.states[failure.property].sample,
                        failure.attempt.sample,
                        failure.attempt.started.tick,
                        failure.value.as_char(),
                        failure.sampled,
                        if message.is_empty() { "" } else { " - " },
                        message
                    );
                    effects.report_property(plan, property, clock, true, detail);
                }
                PropertyFailure::Assign(id, value) => {
                    store.write_signal(*id, FourStateValue::from_u64(1, u64::from(*value)));
                    wrote = true;
                }
                PropertyFailure::Silent => {}
            }
        }
        Ok(wrote)
    }

    pub(super) fn finish(
        &mut self,
        plan: &CanonicalDigitalPlan,
        effects: &mut HdlEffects,
        clock: DigitalClock,
    ) {
        for (state, property) in self.image.states.iter_mut().zip(&plan.properties) {
            for attempt in state.pending.drain(..) {
                effects.report_property(
                    plan,
                    property,
                    clock,
                    false,
                    format!(
                        "incomplete at end of run at tick {} (attempt {} from tick {})",
                        clock.tick, attempt.sample, attempt.started.tick
                    ),
                );
            }
        }
    }
    pub(super) fn idle(&self) -> bool {
        self.ready.is_empty() && self.clocked.is_empty() && self.failures.is_empty()
    }
    pub(super) fn image(&self) -> &Image {
        &self.image
    }

    pub(super) fn restore(
        &mut self,
        image: &Image,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
    ) -> Result<(), String> {
        let beyond = |stamp: Slot| {
            !stamp.valid()
                || image
                    .slot
                    .is_none_or(|s| stamp.tick > s.tick || stamp.time() > s.time())
        };
        if image.states.len() != plan.properties.len()
            || image.clocking.len() != plan.clocking.len()
            || image.clocking.iter().flatten().copied().any(beyond)
            || image.slot.is_some_and(|s| {
                !s.valid()
                    || clock.is_none_or(|now| s.tick > now.tick || s.time() > now.absolute_seconds)
            })
            || image.slot.is_some() == image.previous.is_empty()
            || image
                .previous
                .keys()
                .any(|id| !self.index.watched.contains_key(id))
        {
            return Err("assertion snapshot differs from the design or host time".into());
        }
        for ((state, property), inputs) in image
            .states
            .iter()
            .zip(&plan.properties)
            .zip(&self.index.histories)
        {
            if state.last.is_some() != (state.sample != 0)
                || state.last.is_some_and(beyond)
                || state.history.len() != inputs.len()
                || state
                    .history
                    .iter()
                    .zip(inputs)
                    .any(|(h, &(_, depth, _))| h.len() as u64 != state.sample.min(depth as u64))
            {
                return Err("invalid assertion history or sampled clock".into());
            }
            let mut previous: Option<&Attempt> = None;
            for attempt in &state.pending {
                if attempt.sample == 0
                    || previous.is_some_and(|prev| {
                        attempt.sample <= prev.sample
                            || attempt.started.tick < prev.started.tick
                            || attempt.started.time() <= prev.started.time()
                    })
                    || attempt.sample > state.sample
                    || state.sample - attempt.sample >= u64::from(property.window.1)
                    || beyond(attempt.started)
                    || state.last.is_none_or(|last| {
                        if attempt.sample == state.sample {
                            attempt.started != last
                        } else {
                            attempt.started.tick > last.tick
                                || attempt.started.time() >= last.time()
                        }
                    })
                {
                    return Err("invalid pending assertion attempt".into());
                }
                previous = Some(attempt);
            }
        }
        self.image.clone_from(image);
        Ok(())
    }
}

/// Format only on a reported failure, while the sampled functions still
/// see this edge's history and no action has written to the store.
fn sampled_values(
    plan: &CanonicalDigitalPlan,
    property: &rspice_veriloga::canonical_ir::digital_properties::DigitalProperty,
    read: &impl Fn(DigitalSignalId, Sample) -> Bit,
) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    // The antecedent of a delayed implication ran on a different tick.
    let antecedent = if property.window.1 == 0 {
        property.antecedent.as_slice()
    } else {
        &[]
    };
    let mut seen = Vec::new();
    for &op in antecedent.iter().chain(&property.consequent) {
        let Op::Read(id, kind) = op else { continue };
        if seen.contains(&op) {
            continue;
        }
        seen.push(op);
        let name = &plan.signals[usize::from(id)].name;
        match kind {
            Sample::Current => write!(text, ", {name}"),
            Sample::Past(n) => write!(text, ", $past({name},{n})"),
            Sample::Stable => write!(text, ", $stable({name})"),
            Sample::Fell => write!(text, ", $fell({name})"),
            Sample::Rose => write!(text, ", $rose({name})"),
        }
        .unwrap();
        text.push('=');
        text.push(read(id, kind).as_char());
    }
    text
}

fn evaluate(ops: &[Op], read: &impl Fn(DigitalSignalId, Sample) -> Bit) -> Bit {
    use Bit::{One, Unknown, Zero};
    let mut stack = [Unknown; MAX_OPERATIONS];
    let mut size = 0;
    for &op in ops {
        let value = match op {
            Op::Read(id, kind) => read(id, kind),
            Op::Constant(value) => binary(value),
            Op::Not => {
                size -= 1;
                match stack[size] {
                    One => Zero,
                    Zero => One,
                    _ => Unknown,
                }
            }
            _ => {
                size -= 2;
                let (a, b) = (stack[size], stack[size + 1]);
                match op {
                    Op::And if a == Zero || b == Zero => Zero,
                    Op::And if a == One && b == One => One,
                    Op::Or if a == One || b == One => One,
                    Op::Or if a == Zero && b == Zero => Zero,
                    Op::Equal if matches!(a, Zero | One) && matches!(b, Zero | One) => {
                        binary(a == b)
                    }
                    Op::CaseEqual => binary(a == b),
                    _ => Unknown,
                }
            }
        };
        stack[size] = value;
        size += 1;
    }
    stack[0]
}
