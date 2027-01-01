//! IEEE 1800-2017 sections 4 and 16. Capture only inputs which actually
//! change. Their first old value is the preponed value for this slot.
//! A physical crossing can share its rounded tick with a later timer.
use super::*;
use rspice_veriloga::canonical_ir::DigitalClock;
use rspice_veriloga::canonical_ir::digital::{DigitalWriteSelect, DigitalWriteTarget};
use rspice_veriloga::canonical_ir::digital_clocking::{
    DigitalClockingInput, DigitalClockingOutput,
};
use rspice_veriloga::canonical_ir::digital_eval::DigitalUpdate;
use rspice_veriloga::canonical_ir::digital_eval::checkpoint::{
    DigitalCheckpointReader, DigitalScalarCheckpoint,
};
use rspice_veriloga::canonical_ir::digital_eval::classify_edge;
use rspice_veriloga::canonical_ir::digital_properties::{
    MAX_OPERATIONS, PropertyFailure, PropertyOp as Op, Sample,
};
use rspice_veriloga::four_state::FourStateBit as Bit;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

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
    disabled: u64,
    vacuous: u64,
    passed: u64,
    failed: u64,
    canceled: u64,
    unfinished: u64,
    last: Option<Slot>,
    pending: VecDeque<Attempt>,
    /// Matching tail shared by all overlapping attempts. Newer attempts
    /// must also reach their own earliest completion edge.
    consecutive: u16,
    history: Vec<VecDeque<Bit>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "V: Deserialize<'de>"))]
pub(super) struct Image<V = DigitalScalarCheckpoint> {
    slot: Option<Slot>,
    previous: BTreeMap<DigitalSignalId, Bit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vectors: BTreeMap<DigitalSignalId, V>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    words: Vec<VecDeque<V>>,
    states: Vec<State>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    clocking: Vec<Option<Slot>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    drives: Vec<Option<V>>,
}

impl<V> Image<V> {
    fn with_values<W>(
        &self,
        vectors: BTreeMap<DigitalSignalId, W>,
        words: Vec<VecDeque<W>>,
        drives: Vec<Option<W>>,
    ) -> Image<W> {
        Image {
            slot: self.slot,
            previous: self.previous.clone(),
            vectors,
            words,
            states: self.states.clone(),
            clocking: self.clocking.clone(),
            drives,
        }
    }

    pub(super) fn cells(&self) -> usize {
        self.states.iter().fold(
            self.previous
                .len()
                .saturating_add(self.vectors.len())
                .saturating_add(self.words.iter().map(VecDeque::len).sum::<usize>())
                .saturating_add(self.clocking.len())
                .saturating_add(self.drives.len()),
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
    resets: Vec<usize>,
}

#[derive(Debug, Default)]
struct Index {
    events: BTreeMap<DigitalSignalId, usize>,
    outputs: BTreeMap<DigitalSignalId, usize>,
    drives: Vec<(usize, DigitalClockingOutput)>,
    watched: BTreeMap<DigitalSignalId, Watched>,
    histories: Vec<Vec<(DigitalSignalId, usize, Bit)>>,
    words: BTreeMap<usize, Vec<WordHistory>>,
}

#[derive(Debug)]
struct WordHistory {
    signal: DigitalSignalId,
    depth: usize,
    slot: usize,
    initial: FourStateValue,
}

#[derive(Debug, Clone)]
pub(super) struct Properties {
    index: Arc<Index>,
    image: Image<FourStateValue>,
    ready: Vec<usize>,
    clocked: Vec<usize>,
    driven: Vec<usize>,
    due: Vec<usize>,
    matured: Vec<Option<FourStateValue>>,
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
fn initial_value(plan: &CanonicalDigitalPlan, id: DigitalSignalId) -> Cow<'_, FourStateValue> {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let signal = &plan.signals[usize::from(id)];
    if signal.procedurally_assignable
        && let Some(DigitalInitialValue::FourState(value)) = &signal.initial_value
    {
        return Cow::Borrowed(value);
    }
    let default = if signal.kind.is_two_state() {
        Bit::Zero
    } else {
        Bit::Unknown
    };
    Cow::Owned(FourStateValue::splat(signal.width, default))
}

impl Image<FourStateValue> {
    fn clock_input<'a>(
        &'a self,
        plan: &'a CanonicalDigitalPlan,
        store: &'a DigitalSignalStore,
        input: &DigitalClockingInput,
        at_zero: bool,
    ) -> Cow<'a, FourStateValue> {
        let id = input.source;
        if !input.observed {
            if at_zero {
                return initial_value(plan, id);
            }
            if plan.signals[usize::from(id)].width == 1 {
                if let Some(&bit) = self.previous.get(&id) {
                    return Cow::Owned(FourStateValue::splat(1, bit));
                }
            } else if let Some(value) = self.vectors.get(&id) {
                return Cow::Borrowed(value);
            }
        }
        Cow::Borrowed(store.value(id).expect("validated clocking input"))
    }
}

impl Properties {
    pub(super) fn reports(
        &self,
        plan: &CanonicalDigitalPlan,
    ) -> Vec<super::super::HdlPropertyReport> {
        self.image
            .states
            .iter()
            .zip(&plan.properties)
            .map(|(state, property)| super::super::HdlPropertyReport {
                kind: if property.assumption {
                    "assume_property"
                } else {
                    "concurrent"
                },
                scope: plan.scopes[property.scope.index()].path.to_string(),
                label: property.label.as_ref().map(ToString::to_string),
                file: property
                    .origin
                    .as_ref()
                    .map_or_else(String::new, |o| o.file.to_string()),
                line: property.origin.as_ref().map_or(0, |o| o.line),
                clock: Some(plan.signals[usize::from(property.clock)].name.to_string()),
                edge: Some(property.edge.keyword()),
                samples: state.sample,
                disabled: state.disabled,
                attempts: state.sample - state.disabled - state.vacuous,
                vacuous: state.vacuous,
                passed: state.passed,
                failed: state.failed,
                canceled: state.canceled,
                pending: state.unfinished + state.pending.len() as u64,
            })
            .collect()
    }

    pub(super) fn for_plan(plan: &CanonicalDigitalPlan) -> Option<Box<Self>> {
        if plan.properties.is_empty() && plan.clocking.is_empty() {
            return None;
        }
        let mut index = Index::default();
        let mut image = Image {
            slot: None,
            previous: BTreeMap::new(),
            vectors: BTreeMap::new(),
            words: Vec::new(),
            states: Vec::with_capacity(plan.properties.len()),
            clocking: vec![None; plan.clocking.len()],
            drives: Vec::new(),
        };
        for (n, property) in plan.properties.iter().enumerate() {
            index
                .watched
                .entry(property.clock)
                .or_default()
                .clocks
                .push(n);
            for &op in &property.disable {
                if let Op::Read(id, _) = op {
                    let watchers = &mut index.watched.entry(id).or_default().resets;
                    if watchers.last() != Some(&n) {
                        watchers.push(n);
                    }
                }
            }
            for expr in &property.expressions {
                for &id in &expr.dependencies {
                    index.watched.entry(id).or_default();
                }
            }
            let mut depths = BTreeMap::<_, usize>::new();
            let mut words = BTreeMap::<_, usize>::new();
            for op in property.antecedent.iter().chain(&property.consequent) {
                if let &Op::Read(id, kind) = op {
                    index.watched.entry(id).or_default();
                    if let Sample::EqualPast { now, .. } = kind {
                        index.watched.entry(now).or_default();
                    }
                    let depth = kind.history();
                    if depth != 0 {
                        let vector = matches!(kind, Sample::EqualPast { .. })
                            || plan.signals[usize::from(id)].width > 1;
                        let limit = if vector { &mut words } else { &mut depths }
                            .entry(id)
                            .or_default();
                        *limit = (*limit).max(depth);
                    }
                }
            }
            if !words.is_empty() {
                let inputs = words
                    .into_iter()
                    .map(|(signal, depth)| {
                        let slot = image.words.len();
                        image.words.push(VecDeque::new());
                        WordHistory {
                            signal,
                            depth,
                            slot,
                            initial: initial_value(plan, signal).into_owned(),
                        }
                    })
                    .collect();
                index.words.insert(n, inputs);
            }
            image.states.push(State {
                history: vec![VecDeque::new(); depths.len()],
                ..State::default()
            });
            index.histories.push(
                depths
                    .into_iter()
                    .map(|(id, depth)| (id, depth, initial_value(plan, id).bit(0)))
                    .collect(),
            );
        }
        for (n, block) in plan.clocking.iter().enumerate() {
            index.events.insert(block.event, n);
            index.watched.entry(block.clock).or_default().blocks.push(n);
            for output in &block.outputs {
                index.outputs.insert(output.storage, index.drives.len());
                index.drives.push((n, output.clone()));
                image.drives.push(None);
            }
            for input in &block.inputs {
                if !input.observed {
                    index.watched.entry(input.source).or_default();
                }
            }
        }
        let drive_count = index.drives.len();
        Some(Box::new(Self {
            index: Arc::new(index),
            image,
            ready: Vec::new(),
            clocked: Vec::new(),
            driven: Vec::new(),
            due: Vec::new(),
            matured: vec![None; drive_count],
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
        store: &DigitalSignalStore,
    ) -> Result<(), DigitalRunError> {
        let slot = Slot::from(clock);
        for (position, change) in changes.iter().enumerate() {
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
                self.image.vectors.clear();
                self.image.slot = Some(slot);
            }
            // Share the prior vector across all sampled predicates,
            // #1step clocking inputs and later updates of this slot.
            if previous.width() != 1 {
                self.image
                    .vectors
                    .entry(change.signal)
                    .or_insert_with(|| previous.clone());
                continue;
            }
            let (before, after) = (previous.bit(0), next.bit(0));
            self.image.previous.entry(change.signal).or_insert(before);
            // A reset between clock edges cancels all outstanding obligations
            // even if it deasserts before the next Observed region.
            for &index in &watch.resets {
                let state = &mut self.image.states[index];
                if state.pending.is_empty() {
                    continue;
                }
                let live = |id, _| {
                    if id == change.signal {
                        return after;
                    }
                    // The store holds the end of this batch. For compound
                    // resets, undo any later write to another operand.
                    for later in &changes[position + 1..] {
                        if later.signal == id
                            && let TransitionValues::FourState { previous, .. } = &later.values
                        {
                            return previous.bit(0);
                        }
                    }
                    read(store, id)
                };
                if evaluate(&plan.properties[index].disable, &live) == Bit::One {
                    state.canceled += state.pending.len() as u64;
                    state.pending.clear();
                    state.consecutive = 0;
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
                for output in &block.outputs {
                    let drive = self.index.outputs[&output.storage];
                    if self.image.drives[drive].is_some() {
                        self.driven.push(drive);
                    }
                }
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
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<bool, DigitalRunError> {
        if self.ready.is_empty() && self.clocked.is_empty() {
            return Ok(false);
        }
        let slot = self.image.slot.expect("queued clock");
        let clock = DigitalClock {
            tick: slot.tick,
            absolute_seconds: slot.time(),
        };
        let sample = |id| {
            if clock.absolute_seconds == 0.0 {
                return initial_value(plan, id).bit(0);
            }
            self.image
                .previous
                .get(&id)
                .copied()
                .unwrap_or_else(|| read(store, id))
        };
        let sampled_word = |id| {
            let signal = plan.signal(id)?;
            if signal.width == 1 {
                Some(FourStateValue::splat(1, sample(id)))
            } else if clock.absolute_seconds == 0.0 {
                Some(initial_value(plan, id).into_owned())
            } else {
                self.image
                    .vectors
                    .get(&id)
                    .or_else(|| store.value(id))
                    .cloned()
            }
        };
        for index in self.ready.drain(..) {
            let property = &plan.properties[index];
            let state = &mut self.image.states[index];
            state.sample = state
                .sample
                .checked_add(1)
                .ok_or(DigitalRunError::EventSequenceOverflow)?;
            let inputs = &self.index.histories[index];
            let words = self.index.words.get(&index).map_or(&[][..], Vec::as_slice);
            let previous_word = |id, depth: usize| {
                let at = words
                    .binary_search_by_key(&id, |w| w.signal)
                    .expect("word history input");
                let input = &words[at];
                self.image.words[input.slot]
                    .get(depth - 1)
                    .unwrap_or(&input.initial)
            };
            let operand = |id, kind: Sample| {
                if let Sample::EqualPast { now, depth, exact } = kind {
                    use rspice_veriloga::canonical_ir::digital_value::{self, DigitalCaseMatch};
                    let current = sampled_word(now).expect("sampled signal");
                    let previous = previous_word(id, usize::from(depth));
                    let signed = plan.signals[usize::from(id)].signed
                        && plan.signals[usize::from(now)].signed;
                    return if exact {
                        digital_value::case_match(
                            DigitalCaseMatch::Exact,
                            &current,
                            previous,
                            signed,
                        )
                    } else {
                        digital_value::equality(&current, previous, false, signed)
                    }
                    .bit(0);
                }
                let depth = kind.history();
                if depth == 0 {
                    return sample(id);
                }
                if plan.signals[usize::from(id)].width > 1 {
                    let current = sampled_word(id).expect("sampled signal");
                    let previous = previous_word(id, depth);
                    return match kind {
                        Sample::Stable => binary(&current == previous),
                        Sample::Rose => {
                            binary(current.bit(0) == Bit::One && previous.bit(0) != Bit::One)
                        }
                        Sample::Fell => {
                            binary(current.bit(0) == Bit::Zero && previous.bit(0) != Bit::Zero)
                        }
                        _ => unreachable!("validated vector history"),
                    };
                }
                let current = sample(id);
                let at = inputs
                    .binary_search_by_key(&id, |&(id, _, _)| id)
                    .expect("history input");
                let old = state.history[at]
                    .get(depth - 1)
                    .copied()
                    .unwrap_or(inputs[at].2);
                match kind {
                    Sample::Current => current,
                    Sample::EqualPast { .. } => unreachable!("handled packed comparison"),
                    Sample::Past(_) => old,
                    Sample::Stable => binary(current == old),
                    Sample::Rose => binary(current == Bit::One && old != Bit::One),
                    Sample::Fell => binary(current == Bit::Zero && old != Bit::Zero),
                }
            };
            let mut check = |ops: &[Op]| -> Result<Bit, DigitalRunError> {
                if let [Op::Expression(n)] = ops {
                    store
                        .evaluator()
                        .sampled_expression(plan, index, usize::from(*n), &sampled_word, scratch)
                        .map_err(|error| {
                            evaluation_error(
                                plan.scopes[property.scope.index()].path.to_string(),
                                error,
                            )
                        })
                } else {
                    Ok(evaluate(ops, &operand))
                }
            };
            let disabled = !property.disable.is_empty()
                && evaluate(&property.disable, &|id, _| read(store, id)) == Bit::One;
            if disabled {
                state.disabled += 1;
                state.canceled += state.pending.len() as u64;
                state.pending.clear();
                state.consecutive = 0;
            } else {
                if property.antecedent.is_empty() || check(&property.antecedent)? == Bit::One {
                    state.pending.push_back(Attempt {
                        sample: state.sample,
                        started: slot,
                    });
                } else {
                    state.vacuous += 1;
                }
                // All attempts see the same samples. A complete run
                // satisfies the eligible prefix. A mismatch expires
                // attempts that cannot start another run within the window.
                let (min, max) = property.window;
                if state
                    .pending
                    .front()
                    .is_some_and(|a| state.sample - a.sample >= u64::from(min))
                {
                    let value = check(&property.consequent)?;
                    let matched = if value == Bit::One {
                        state.consecutive + 1
                    } else {
                        0
                    };
                    let complete = matched >= property.repeat;
                    let threshold = if complete {
                        min + property.repeat - 1
                    } else {
                        max
                    };
                    while (complete || matched == 0)
                        && state
                            .pending
                            .front()
                            .is_some_and(|a| state.sample - a.sample >= u64::from(threshold))
                    {
                        let attempt = state.pending.pop_front().expect("eligible attempt");
                        if complete {
                            state.passed += 1;
                        } else {
                            state.failed += 1;
                            self.failures.push(Failure {
                                property: index,
                                attempt,
                                value,
                                sampled: if matches!(property.failure, PropertyFailure::Error(_)) {
                                    sampled_values(
                                        plan,
                                        property,
                                        &operand,
                                        &sampled_word,
                                        &previous_word,
                                    )
                                } else {
                                    String::new()
                                },
                            });
                        }
                    }
                    if property.repeat > 1 {
                        // Keep just the suffix still usable by the oldest
                        // open attempt. No per-edge scan or per-attempt run.
                        state.consecutive = state.pending.front().map_or(0, |a| {
                            let samples = state.sample - a.sample + 1;
                            matched.min(samples.saturating_sub(u64::from(min)) as u16)
                        });
                    }
                }
            }
            // disable iff cancels attempts. It does not gate the sampling clock.
            for input in words {
                let history = &mut self.image.words[input.slot];
                if history.len() == input.depth {
                    history.pop_back();
                }
                history.push_front(sampled_word(input.signal).expect("sampled signal"));
            }
            for (&(id, limit, _), history) in inputs.iter().zip(&mut state.history) {
                if history.len() == limit {
                    history.pop_back();
                }
                history.push_front(sample(id));
            }
        }
        let mut wrote = false;
        // IEEE 1800-2017 14.13. Sample every input before the named
        // event wakes any waiter. A reactive repair in the same time
        // slot must not change the value already sampled for #0.
        for index in self.clocked.drain(..) {
            let block = &plan.clocking[index];
            for input in &block.inputs {
                let value =
                    self.image
                        .clock_input(plan, store, input, clock.absolute_seconds == 0.0);
                if store.value(input.storage) != Some(value.as_ref()) {
                    store.write_signal(input.storage, value.into_owned());
                }
            }
            let next = u64::from(read(store, block.event) != Bit::One);
            store.write_signal(block.event, FourStateValue::from_u64(1, next));
            wrote = true;
        }
        for failure in self.failures.drain(..) {
            let property = &plan.properties[failure.property];
            match &property.failure {
                PropertyFailure::Error(args) => {
                    let scope = &plan.scopes[property.scope.index()];
                    let message =
                        effects
                            .property_message(plan, scope, args, clock)
                            .map_err(|error| DigitalRunError::Evaluation {
                                process: scope.path.to_string(),
                                error,
                            })?;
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

    pub(super) fn clocking_triggered(&self, id: DigitalSignalId, clock: DigitalClock) -> bool {
        // A detected edge may still be queued for Observed. Do not release
        // a ##0 waiter until its sample and named event are both visible.
        self.index.events.get(&id).is_some_and(|&index| {
            self.image.clocking[index] == Some(clock.into()) && !self.clocked.contains(&index)
        })
    }

    pub(super) fn output_index(&self, id: DigitalSignalId) -> Option<usize> {
        self.index.outputs.get(&id).copied()
    }

    pub(super) fn valid_skew(&self, update: &DigitalDeferredUpdate) -> bool {
        self.output_index(update.target.signal).is_none_or(|i| {
            let output = &self.index.drives[i].1;
            update.region == DigitalSchedulingRegion::NonBlockingAssign
                && update.target.select == DigitalWriteSelect::Whole
                && matches!(update.wait, Some(DigitalWaitRequest::Delay(skew)) if skew != 0 && skew == output.skew)
        })
    }

    // A drive captures the RHS now. A drive between events waits for its
    // block's next edge. Replace an earlier drive in the same Re-NBA pass.
    pub(super) fn drive(
        &mut self,
        index: usize,
        update: DigitalDeferredUpdate,
        store: &DigitalSignalStore,
    ) -> Result<(), DigitalRunError> {
        let (block, output) = &self.index.drives[index];
        let invalid = || DigitalRunError::ExternalExecution {
            detail: "invalid synchronous clocking drive".into(),
        };
        if update.region != DigitalSchedulingRegion::NonBlockingAssign
            || update.target.select != DigitalWriteSelect::Whole
        {
            return Err(invalid());
        }
        let DigitalUpdate::FourState(mut value) = update.value else {
            return Err(invalid());
        };
        if store.is_two_state(output.target) {
            value.coerce_two_state();
        }
        if update.wait.is_some() {
            // A skewed drive has reached its due time. It must not wait for
            // another clock, nor replace a drive pending for a later edge.
            if self.matured[index].replace(value).is_none() {
                self.due.push(index);
            }
        } else if self.image.drives[index].replace(value).is_none()
            && store
                .read_clock()
                .is_some_and(|clock| self.image.clocking[*block] == Some(clock.into()))
        {
            self.driven.push(index);
        }
        Ok(())
    }

    // Run only after Observed and any processes woken by the block. Publish
    // all due writes before dispatching changes or evaluating monitors.
    pub(super) fn publish_drives(&mut self, store: &mut DigitalSignalStore) -> bool {
        if self.driven.is_empty() && self.due.is_empty() {
            return false;
        }
        for index in self.due.drain(..) {
            let output = &self.index.drives[index].1;
            store.write_signal(
                output.target,
                self.matured[index].take().expect("due drive"),
            );
        }
        for index in self.driven.drain(..) {
            let output = &self.index.drives[index].1;
            let value = self.image.drives[index].take().expect("scheduled drive");
            if output.skew == 0 {
                store.write_signal(output.target, value);
            } else {
                store.defer_update(DigitalDeferredUpdate {
                    target: DigitalWriteTarget {
                        signal: output.storage,
                        select: DigitalWriteSelect::Whole,
                    },
                    value: DigitalUpdate::FourState(value),
                    region: DigitalSchedulingRegion::NonBlockingAssign,
                    wait: Some(DigitalWaitRequest::Delay(output.skew)),
                });
            }
        }
        true
    }

    pub(super) fn finish(
        &mut self,
        plan: &CanonicalDigitalPlan,
        effects: &mut HdlEffects,
        clock: DigitalClock,
    ) {
        for (state, property) in self.image.states.iter_mut().zip(&plan.properties) {
            state.unfinished += state.pending.len() as u64;
            state.consecutive = 0;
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
        self.ready.is_empty()
            && self.clocked.is_empty()
            && self.failures.is_empty()
            && self.driven.is_empty()
            && self.due.is_empty()
    }
    pub(super) fn cells(&self) -> usize {
        self.image.cells()
    }
    pub(super) fn checkpoint(&self) -> Image {
        let capture = |v: &FourStateValue| {
            DigitalScalarCheckpoint::capture(&DigitalScalar::FourState(v.clone()))
        };
        self.image.with_values(
            self.image
                .vectors
                .iter()
                .map(|(&id, value)| (id, capture(value)))
                .collect(),
            self.image
                .words
                .iter()
                .map(|values| values.iter().map(capture).collect())
                .collect(),
            self.image
                .drives
                .iter()
                .map(|v| v.as_ref().map(capture))
                .collect(),
        )
    }
    pub(super) fn restore(
        &mut self,
        image: &Image,
        reader: &mut DigitalCheckpointReader<'_>,
        plan: &CanonicalDigitalPlan,
        clock: Option<DigitalClock>,
    ) -> Result<(), String> {
        let beyond = |stamp: Slot| {
            !stamp.valid()
                || image
                    .slot
                    .is_none_or(|s| stamp.tick > s.tick || stamp.time() > s.time())
        };
        if image.words.len() != self.image.words.len()
            || image.states.len() != plan.properties.len()
            || image.clocking.len() != plan.clocking.len()
            || image.drives.len() != self.index.drives.len()
            || image.clocking.iter().flatten().copied().any(beyond)
            || image.slot.is_some_and(|s| {
                !s.valid()
                    || clock.is_none_or(|now| s.tick > now.tick || s.time() > now.absolute_seconds)
            })
            || image.slot.is_some() == (image.previous.is_empty() && image.vectors.is_empty())
            || image.previous.iter().any(|(id, value)| {
                !self.index.watched.contains_key(id)
                    || plan.signal(*id).is_none_or(|s| {
                        s.width != 1
                            || s.kind.is_two_state() && !matches!(value, Bit::One | Bit::Zero)
                    })
            })
        {
            return Err("assertion snapshot differs from the design or host time".into());
        }
        for ((state, property), inputs) in image
            .states
            .iter()
            .zip(&plan.properties)
            .zip(&self.index.histories)
        {
            let total = [
                state.disabled,
                state.vacuous,
                state.passed,
                state.failed,
                state.canceled,
                state.unfinished,
            ]
            .into_iter()
            .try_fold(state.pending.len() as u64, u64::checked_add);
            if total != Some(state.sample)
                || (property.disable.is_empty() && (state.disabled != 0 || state.canceled != 0))
                || (property.antecedent.is_empty() && state.vacuous != 0)
                || (property.last_offset() == 0 && (state.canceled != 0 || state.unfinished != 0))
            {
                return Err("invalid assertion outcome counts".into());
            }
            if state.last.is_some() != (state.sample != 0)
                || state.last.is_some_and(beyond)
                || state.consecutive >= property.repeat
                || state.consecutive != 0
                    && state.pending.front().is_none_or(|a| {
                        state.sample.saturating_sub(a.sample).saturating_add(1)
                            < u64::from(property.window.0) + u64::from(state.consecutive)
                    })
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
                    || state.sample - attempt.sample
                        >= u64::from(property.window.1) + u64::from(state.consecutive)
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
        let mut words = Vec::with_capacity(image.words.len());
        for (&n, inputs) in &self.index.words {
            for input in inputs {
                let saved = &image.words[input.slot];
                if saved.len() as u64 != image.states[n].sample.min(input.depth as u64) {
                    return Err("invalid assertion word history depth".into());
                }
                let mut history = VecDeque::with_capacity(saved.len());
                let signal = &plan.signals[usize::from(input.signal)];
                for value in saved {
                    let DigitalScalar::FourState(bits) =
                        reader.restore_scalar(value).map_err(|e| e.to_string())?
                    else {
                        return Err("assertion history expects packed values".into());
                    };
                    if bits.width() != signal.width
                        || (signal.kind.is_two_state() && bits.has_unknown())
                    {
                        return Err("assertion history differs from the sampled type".into());
                    }
                    history.push_back(bits);
                }
                words.push(history);
            }
        }
        let mut vectors = BTreeMap::new();
        for (&id, value) in &image.vectors {
            let DigitalScalar::FourState(word) =
                reader.restore_scalar(value).map_err(|e| e.to_string())?
            else {
                return Err("clocking snapshot expects a packed value".into());
            };
            if !self.index.watched.contains_key(&id)
                || plan.signal(id).is_none_or(|s| {
                    s.width <= 1
                        || s.width != word.width()
                        || s.kind.is_two_state() && word.has_unknown()
                })
            {
                return Err("clocking snapshot differs from the sampled input type".into());
            }
            vectors.insert(id, word);
        }
        let mut drives = Vec::with_capacity(image.drives.len());
        for (value, (_, output)) in image.drives.iter().zip(&self.index.drives) {
            let Some(value) = value else {
                drives.push(None);
                continue;
            };
            let DigitalScalar::FourState(word) =
                reader.restore_scalar(value).map_err(|e| e.to_string())?
            else {
                return Err("clocking drive expects a packed value".into());
            };
            let signal = &plan.signals[usize::from(output.target)];
            if word.width() != signal.width || signal.kind.is_two_state() && word.has_unknown() {
                return Err("clocking drive differs from the output type".into());
            }
            drives.push(Some(word));
        }
        self.image = image.with_values(vectors, words, drives);
        Ok(())
    }
}

/// Format only on a reported failure, while the sampled functions still
/// see this edge's history and no action has written to the store.
fn sampled_values<'a>(
    plan: &CanonicalDigitalPlan,
    property: &rspice_veriloga::canonical_ir::digital_properties::DigitalProperty,
    read: &impl Fn(DigitalSignalId, Sample) -> Bit,
    word: &impl Fn(DigitalSignalId) -> Option<FourStateValue>,
    old: &impl Fn(DigitalSignalId, usize) -> &'a FourStateValue,
) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    // The antecedent of a delayed implication ran on a different tick.
    let antecedent = if property.last_offset() == 0 {
        property.antecedent.as_slice()
    } else {
        &[]
    };
    let mut seen = Vec::new();
    for &op in antecedent.iter().chain(&property.consequent) {
        if let Op::Expression(n) = op {
            for &id in &property.expressions[usize::from(n)].dependencies {
                let read = Op::Read(id, Sample::Current);
                if seen.contains(&read) {
                    continue;
                }
                seen.push(read);
                let name = &plan.signals[usize::from(id)].name;
                let bits = word(id).expect("validated operand");
                write!(text, ", {name}={}", bits.spelling()).unwrap();
            }
            continue;
        }
        let Op::Read(id, kind) = op else { continue };
        if seen.contains(&op) {
            continue;
        }
        seen.push(op);
        let name = &plan.signals[usize::from(id)].name;
        match kind {
            Sample::Current => write!(text, ", {name}"),
            Sample::Past(n) => write!(text, ", $past({name},{n})"),
            Sample::EqualPast { now, depth, .. } => {
                let current = &plan.signals[usize::from(now)].name;
                write!(
                    text,
                    ", {current}={}, $past({name},{depth})={}",
                    word(now).unwrap().spelling(),
                    old(id, usize::from(depth)).spelling()
                )
                .unwrap();
                continue;
            }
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
