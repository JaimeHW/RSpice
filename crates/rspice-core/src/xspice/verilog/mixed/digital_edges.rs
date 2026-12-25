//! Analog event controls on digital events: `@(posedge d)`, `@(negedge d)`
//! and `@(d)` on a discrete signal inside an `analog` block.
//!
//! Verilog-AMS LRM 2.4 section 7.3.4 lists `posedge expression` and a bare
//! `expression` beside the analog event functions, section 5.10.5 names the
//! bare one a state change event, and section 7.3.6.2 runs the guarded
//! statement "at
//! the time corresponding to a real promotion of the digital time". The engine
//! already lands an accepted timepoint on every digital tick it schedules, and
//! an edge an interior A/D crossing causes is refined to that crossing, so the
//! instant the clause names is the coupled trial whose digital settle produced
//! the edge. The compiled body reads one integer flag per watched edge (a
//! discrete input carrying [`DiscreteAnalogInput::edge`]); this module raises
//! it for exactly that trial.
//!
//! The event itself is classified where the value changed â€” one entry of the
//! store's transition list, by the canonical IR's IEEE 1364-2005 section 9.7.2
//! rule on the signal's least significant bit for an edge, and section 9.7.1's
//! for a change: any difference of the value, into or out of `x` or `z`, or of
//! a real net's value â€” so a pulse that rises and falls inside one settle is
//! still a rising edge, and still a change, as it is for a process.
//!
//! Every piece of this state is trial-scoped and none of it is checkpointed:
//!
//! * The [`AnalogEdgeLatch`] lives in the digital store, so a rejected trial's
//!   rollback image takes its edges back with everything else. The shared
//!   coordinator clears it when it opens a trial, before taking that image.
//! * An enrolled instance reads the latch through its signal view, which the
//!   coordinator's `synchronize` refreshes with the values.
//! * Acceptance lowers the flags in the analog device, so its accepted record
//!   never carries a raised flag into the next timepoint, a re-evaluation of
//!   the accepted point, or a checkpoint.
//!
//! Small-signal analyses run no trial and see no events.

use super::super::store::{DigitalSignalStore, TransitionValues};
use super::*;
use rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan;
use rspice_veriloga::canonical_ir::digital::{AnalogDigitalEvent, DigitalSensitivityTerm};
use rspice_veriloga::canonical_ir::digital_eval::DigitalScalar;
use rspice_veriloga::canonical_ir::digital_eval::{real_term_is_satisfied, term_is_satisfied};
use rspice_veriloga::canonical_ir::digital_link::DigitalLinkedInstance;
use std::collections::BTreeMap;

/// Other bits mark the directly watched events. Keep the single load in the
/// write path even for plans without expression observers.
const COMPUTED: u8 = 8;

/// One participant's edge flags and event operands, by analog slot. Shared
/// with its view and candidate; only a triggered participant takes a sample.
pub(crate) use rspice_veriloga::device::DigitalEventRounds;

#[derive(Default)]
struct WatchList {
    watched: Vec<u8>,
    participants: Vec<(usize, Vec<DiscreteAnalogInput>)>,
}

/// Signal -> (watched edge mask, index in the participant table).
/// Only watched signals need storage, even in a large integrated netlist.
#[cfg(test)]
type WatchIndex = BTreeMap<usize, Vec<(u8, usize)>>;

#[derive(Clone)]
struct ComputedEvents {
    inputs: Arc<BTreeMap<DigitalSignalId, Vec<usize>>>,
    previous: Vec<DigitalScalar>,
}

/// The latch bit for one event.
const fn edge_bit(event: AnalogDigitalEvent) -> u8 {
    match event {
        AnalogDigitalEvent::Posedge => 1,
        AnalogDigitalEvent::Negedge => 2,
        AnalogDigitalEvent::Change => 4,
    }
}

/// The digital edges analog event controls wait on, and which of them the
/// store has seen since it was last cleared.
#[derive(Clone, Default)]
pub(crate) struct AnalogEdgeLatch {
    /// Per signal, the edge bits some analog event control waits on. Empty
    /// when none does, which is every design without one.
    watched: Arc<[u8]>,
    /// Per signal, the watched edges seen. Empty until one is.
    seen: Vec<u8>,
    /// Edges since the last Active quiescence. Separate from the aggregate
    /// so another edge later in the same tick starts a fresh event body.
    pending: Vec<u8>,
    participants: Arc<[(usize, Vec<DiscreteAnalogInput>)]>,
    // The measured indexed alternative remains test-only. No index or
    // dirty scratch is built or cloned by a production host.
    #[cfg(test)]
    index: Option<Arc<WatchIndex>>,
    #[cfg(test)]
    changed: Vec<usize>,
    #[cfg(test)]
    visits: usize,
    rounds: BTreeMap<usize, DigitalEventRounds>,
    /// Part of the trial image. On restart these pure baselines are rebuilt
    /// from the restored signal values, so checkpoints carry no extra state.
    computed: Option<Box<ComputedEvents>>,
}

impl AnalogEdgeLatch {
    /// Whether this is, for the rest of the time step being settled, the
    /// state `saved` was; see `DigitalHost::repeats`.
    pub(crate) fn same_step_state(&self, saved: &Self) -> bool {
        // The store's signal comparison already covers the pure baselines.
        self.watched == saved.watched && self.seen == saved.seen && self.pending == saved.pending
    }

    /// Install the watch list, indexed by this store's signal ids.
    fn watch(&mut self, watches: WatchList) {
        let WatchList {
            mut watched,
            participants,
        } = watches;
        #[cfg(test)]
        {
            self.index = None;
        }
        self.participants = participants.into();
        if let Some(computed) = &self.computed {
            for signal in computed.inputs.keys() {
                watched[usize::from(*signal)] |= COMPUTED;
            }
        }
        self.watched = if watched.iter().any(|edges| *edges != 0) {
            watched.into()
        } else {
            Arc::from([])
        };
        self.clear();
    }

    #[cfg(test)]
    pub(crate) fn enable_sparse_experiment(&mut self) {
        let mut index = WatchIndex::new();
        for (position, (_, inputs)) in self.participants.iter().enumerate() {
            for input in inputs {
                if let Some(edge) = input.edge {
                    index
                        .entry(usize::from(input.signal))
                        .or_default()
                        .push((edge_bit(edge), position));
                }
            }
        }
        self.index = Some(Arc::new(index));
    }

    /// Keep another store's watch list, with nothing seen.
    pub(crate) fn inherit(&mut self, source: &Self) {
        self.watched = Arc::clone(&source.watched);
        self.participants = Arc::clone(&source.participants);
        #[cfg(test)]
        self.index.clone_from(&source.index);
        self.clear();
    }

    pub(crate) fn rebase(&mut self, plan: &CanonicalDigitalPlan, previous: Vec<DigitalScalar>) {
        let mut inputs = BTreeMap::new();
        for (index, expression) in plan.analog_event_expressions.iter().enumerate() {
            for &signal in &expression.value.dependencies {
                inputs.entry(signal).or_insert_with(Vec::new).push(index);
            }
        }
        self.computed = Some(Box::new(ComputedEvents {
            inputs: Arc::new(inputs),
            previous,
        }));
    }

    /// Classify one value change of the store. Report whether it feeds a
    /// computed expression as well.
    pub(crate) fn observe(&mut self, signal: DigitalSignalId, values: &TransitionValues) -> bool {
        let index = usize::from(signal);
        let Some(&watched) = self.watched.get(index) else {
            return false;
        };
        let mut edges = 0;
        for event in [
            AnalogDigitalEvent::Posedge,
            AnalogDigitalEvent::Negedge,
            AnalogDigitalEvent::Change,
        ] {
            if watched & edge_bit(event) == 0 {
                continue;
            }
            let term = DigitalSensitivityTerm {
                signal,
                edge: event.edge(),
            };
            let seen = match values {
                TransitionValues::FourState { previous, next } => {
                    term_is_satisfied(&term, previous, next)
                }
                TransitionValues::Real { previous, next } => {
                    real_term_is_satisfied(&term, *previous, *next)
                }
            };
            if seen {
                edges |= edge_bit(event);
            }
        }
        if edges != 0 {
            self.seen.resize(self.watched.len(), 0);
            self.seen[index] |= edges;
            self.pending.resize(self.watched.len(), 0);
            #[cfg(test)]
            if self.index.is_some() && self.pending[index] == 0 {
                self.changed.push(index);
            }
            self.pending[index] |= edges;
        }
        watched & COMPUTED != 0
    }

    /// Observe every intermediate write, even after a flag is already high.
    /// The next transition (including a second edge at this tick) must start
    /// at the value this one left.
    pub(crate) fn observe_computed<E>(
        &mut self,
        plan: &CanonicalDigitalPlan,
        input: DigitalSignalId,
        mut evaluate: impl FnMut(usize) -> Result<DigitalScalar, E>,
    ) -> Result<(), E> {
        let mut computed = self.computed.take().expect("indexed expression");
        let observed = computed.inputs[&input].iter().try_for_each(|&index| {
            let next = evaluate(index)?;
            let previous = std::mem::replace(&mut computed.previous[index], next.clone());
            let values = match (previous, next) {
                (DigitalScalar::FourState(previous), DigitalScalar::FourState(next)) => {
                    TransitionValues::FourState { previous, next }
                }
                (DigitalScalar::Real(previous), DigitalScalar::Real(next)) => {
                    TransitionValues::Real { previous, next }
                }
                _ => unreachable!("validated digital event operand"),
            };
            for &slot in &plan.analog_event_expressions[index].slots {
                self.observe(slot, &values);
            }
            Ok(())
        });
        self.computed = Some(computed);
        observed
    }

    /// The watched edges seen on one signal.
    pub(crate) fn seen(&self, signal: DigitalSignalId) -> u8 {
        self.seen.get(usize::from(signal)).copied().unwrap_or(0)
    }

    /// Whether any watched edge has been seen.
    pub(crate) fn is_raised(&self) -> bool {
        !self.seen.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.seen.clear();
        self.pending.clear();
        #[cfg(test)]
        self.changed.clear();
        self.rounds.clear();
    }

    pub(crate) fn rounds(&self, participant: usize) -> Option<&DigitalEventRounds> {
        self.rounds.get(&participant)
    }

    /// Experimental index, compared with the released linear scan. Reuse
    /// the trigger vector and restore elaboration order before sampling.
    #[cfg(test)]
    fn select_sparse(&mut self, triggered: &mut Vec<usize>) -> bool {
        self.visits = self.participants.len();
        let Some(index) = self
            .index
            .as_ref()
            .filter(|_| self.changed.len() <= self.participants.len() / 4)
        else {
            return false;
        };
        for &signal in &self.changed {
            for &(bit, position) in &index[&signal] {
                if self.pending[signal] & bit != 0 {
                    triggered.push(position);
                }
            }
        }
        triggered.sort_unstable();
        triggered.dedup();
        self.visits = triggered.len();
        true
    }

    /// Verilog-AMS 2023 Â§8.5.3.6. Sample after all blocking activity in
    /// this Active round, before either Inactive (#0) or NBA runs. Never
    /// resample an earlier edge when the digital process resumes.
    pub(crate) fn finish_active(
        store: &mut DigitalSignalStore,
        _tick: u64,
        triggered: &mut Vec<usize>,
    ) {
        if store.analog_edges().pending.is_empty() {
            return;
        }
        let mut latch = std::mem::take(store.analog_edges_mut());
        #[cfg(test)]
        let indexed = latch.select_sparse(triggered);
        #[cfg(not(test))]
        let indexed = false;
        let visits = if indexed {
            triggered.len()
        } else {
            latch.participants.len()
        };
        for i in 0..visits {
            let position = if indexed { triggered[i] } else { i };
            let (participant, inputs) = &latch.participants[position];
            let edge = |input: &DiscreteAnalogInput| {
                input
                    .edge
                    .map(|event| flag(latch.pending[usize::from(input.signal)], event))
            };
            if indexed {
                triggered[i] = *participant;
            } else if inputs.iter().any(|input| edge(input) == Some(1.0)) {
                triggered.push(*participant);
            } else {
                continue;
            }
            let samples = inputs
                .iter()
                .filter(|input| {
                    input.edge.is_some() || input.capture.iter().any(|&(signal, event)| {
                        flag(latch.pending[usize::from(signal)], event) != 0.0
                    })
                })
                .flat_map(|input| {
                    let value = edge(input)
                        .or_else(|| {
                            if input.real {
                                store.real_value(input.signal)
                            } else {
                                store
                                    .value(input.signal)
                                    .and_then(|bits| input.four_state_value(bits))
                            }
                        })
                        .filter(|value| value.is_finite());
                    #[cfg(test)]
                    super::trace::record(_tick, || {
                        format!("Active participant={participant} operand={} slot={} sample={value:?} edge={:?} controls={:?} reads={:?} source_signal={:?}",
                            input.name, input.variable, input.edge, input.capture, input.read_at, input.signal)
                    });
                    let [value, valid] = DiscreteAnalogInput::lanes(value);
                    [(input.variable, value), (input.validity, valid)]
                })
                .collect();
            Arc::make_mut(latch.rounds.entry(*participant).or_default()).push(samples);
        }
        latch.pending.clear();
        #[cfg(test)]
        latch.changed.clear();
        *store.analog_edges_mut() = latch;
    }
}

/// The watch list a plan's signal space needs for these instances' edge
/// inputs, each mapped through its instance's signal map when there is one.
fn watch_list<'a>(
    signals: usize,
    inputs: impl Iterator<Item = (&'a [DiscreteAnalogInput], Option<&'a [DigitalSignalId]>)>,
) -> WatchList {
    let mut watches = WatchList {
        watched: vec![0; signals],
        ..Default::default()
    };
    for (participant, (inputs, map)) in inputs.enumerate() {
        if !inputs.iter().any(|input| input.edge.is_some()) {
            continue;
        }
        let sampled = inputs
            .iter()
            .filter(|input| input.edge.is_some() || !input.capture.is_empty())
            .map(|input| {
                let mut input = input.clone();
                input.signal = map.map_or(input.signal, |map| map[usize::from(input.signal)]);
                if let Some(map) = map {
                    for (signal, _) in &mut input.capture {
                        *signal = map[usize::from(*signal)];
                    }
                }
                if let Some(edge) = input.edge {
                    watches.watched[usize::from(input.signal)] |= edge_bit(edge);
                }
                input
            })
            .collect();
        watches.participants.push((participant, sampled));
    }
    watches
}

/// Watch every enrolled instance's digital edges on the circuit's shared store.
pub(super) fn watch_enrolled(
    digital: &mut DigitalHost,
    hosts: &[MixedSignalHost],
    maps: &[DigitalLinkedInstance],
) {
    if !hosts
        .iter()
        .flat_map(|host| &host.discrete_inputs)
        .any(|input| input.edge.is_some())
    {
        return;
    }
    let watched = watch_list(
        digital.plan().signals.len(),
        hosts.iter().zip(maps).map(|(host, map)| {
            (
                host.discrete_inputs.as_slice(),
                Some(map.signals.as_slice()),
            )
        }),
    );
    digital.analog_edges_mut().watch(watched);
}

/// Clear the shared store's latch before a trial images it, so the image a
/// rejection restores holds no edge either.
pub(super) fn open_trial(digital: &mut super::shared::SharedDigital) {
    if digital.analog_edges().is_raised() {
        digital.make_mut().analog_edges_mut().clear();
    }
}

/// Whether a view's edge bits differ from what the shared latch holds for its
/// instance.
pub(super) fn view_differs(view: &[u8], map: &[DigitalSignalId], latch: &AnalogEdgeLatch) -> bool {
    if !latch.is_raised() {
        return !view.is_empty();
    }
    map.iter()
        .enumerate()
        .any(|(local, global)| view.get(local).copied().unwrap_or(0) != latch.seen(*global))
}

/// Refresh a view's edge bits from the shared latch.
pub(super) fn refresh_view(view: &mut Vec<u8>, map: &[DigitalSignalId], latch: &AnalogEdgeLatch) {
    view.clear();
    if latch.is_raised() {
        view.extend(map.iter().map(|global| latch.seen(*global)));
    }
}

/// The flag an edge input reads: one when the trial saw that event.
pub(super) fn flag(seen: u8, event: AnalogDigitalEvent) -> f64 {
    f64::from(u8::from(seen & edge_bit(event) != 0))
}

impl MixedSignalHost {
    /// Watch this instance's own digital edges on the store it owns. An
    /// enrolled instance is watched on the circuit's store instead.
    pub(super) fn watch_own_digital_edges(&mut self) {
        if !self
            .discrete_inputs
            .iter()
            .any(|input| input.edge.is_some())
        {
            return;
        }
        let MixedDigital::Owned(_) = &*self.state.digital else {
            return;
        };
        let watched = watch_list(
            self.state.digital.plan().signals.len(),
            std::iter::once((self.discrete_inputs.as_slice(), None)),
        );
        if let MixedDigital::Owned(host) = self.state.digital.make_mut() {
            host.analog_edges_mut().watch(watched);
        }
    }

    /// Lower every edge flag once a trial is accepted: in the analog device's
    /// accepted record, and in the discrete half this instance reads.
    ///
    /// Called after the trial's rollback image is dropped, so clearing the
    /// discrete half's bits copies nothing.
    pub(super) fn lower_digital_edges(&mut self) {
        let mut watched = false;
        for input in self
            .discrete_inputs
            .iter()
            .filter(|input| input.edge.is_some())
        {
            watched = true;
            if self
                .analog
                .discrete_state_value(input.variable)
                .is_some_and(|value| value != 0.0)
            {
                // A slot the device validated when the model was built.
                let _ = self
                    .analog
                    .make_mut()
                    .sample_discrete_state(input.variable, 0.0);
            }
        }
        if watched && self.state.digital.has_analog_edges() {
            self.analog.make_mut().set_digital_event_rounds(None);
            self.state.digital.make_mut().clear_analog_edges();
        }
    }
}

#[cfg(test)]
mod sparse_tests {
    use super::*;

    fn bank() -> (DigitalSignalStore, usize) {
        let host = MixedSignalHost::compile(
            include_str!("../../../../tests/veriloga/fixtures/two.va"),
            None,
            "sample",
            &[1],
            SchedulerLimits::default(),
        )
        .unwrap();
        let signals = host.digital_plan().signals.len();
        let mut store = DigitalSignalStore::new(host.digital_plan());
        // Each instance has two private clocks but shares the data net.
        let maps: Vec<_> = (0..512)
            .map(|i| {
                host.digital_plan()
                    .signals
                    .iter()
                    .map(|signal| match signal.name.as_str() {
                        "clk" => DigitalSignalId::from(signals + 2 * i),
                        "clk2" => DigitalSignalId::from(signals + 2 * i + 1),
                        _ => signal.id,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let watches = watch_list(
            signals + 1024,
            maps.iter()
                .map(|map| (host.discrete_inputs.as_slice(), Some(map.as_slice()))),
        );
        store.analog_edges_mut().watch(watches);
        store.analog_edges_mut().enable_sparse_experiment();
        (store, signals)
    }

    fn round(
        store: &mut DigitalSignalStore,
        start: usize,
        active: usize,
        triggered: &mut Vec<usize>,
    ) {
        triggered.clear();
        let latch = store.analog_edges_mut();
        latch.clear();
        latch.visits = 0;
        let change = TransitionValues::FourState {
            previous: FourStateValue::from_u64(1, 0),
            next: FourStateValue::from_u64(1, 1),
        };
        // Reverse publication with two flags each to exercise stable
        // participant ordering and one capture per control.
        for i in (0..active * 2).rev() {
            latch.observe(DigitalSignalId::from(start + i), &change);
        }
        AnalogEdgeLatch::finish_active(store, 1, triggered);
    }

    #[test]
    fn sparse_index_matches_linear_order_and_snapshots_on_retry() {
        let (indexed, start) = bank();
        for count in [0, 1, 16, 512] {
            let mut reference = indexed.clone();
            reference.analog_edges_mut().index = None;
            let mut expected = Vec::new();
            round(&mut reference, start, count, &mut expected);
            let mut triggered = Vec::new();
            for _retry in 0..2 {
                let mut store = indexed.clone();
                round(&mut store, start, count, &mut triggered);
                assert_eq!(triggered.len(), count);
                assert_eq!(triggered, expected);
                assert_eq!(store.analog_edges().rounds, reference.analog_edges().rounds);
                assert_eq!(store.analog_edges().visits, count);
                assert_eq!(
                    store
                        .analog_edges()
                        .rounds
                        .values()
                        .map(|r| r[0].len())
                        .sum::<usize>(),
                    6 * count
                );
            }
        }
    }

    #[test]
    #[ignore = "manual event watcher microbenchmark"]
    fn sparse_index_benchmark() {
        let (source, start) = bank();
        for active in [0, 1, 16, 512] {
            let iterations = if active == 512 { 128 } else { 2048 };
            for indexed in [false, true] {
                let mut store = source.clone();
                if !indexed {
                    store.analog_edges_mut().index = None;
                }
                let mut triggered = Vec::new();
                round(&mut store, start, active, &mut triggered);
                let mut times = Vec::new();
                for _ in 0..5 {
                    let now = std::time::Instant::now();
                    for _ in 0..iterations {
                        round(&mut store, start, active, &mut triggered);
                        std::hint::black_box(&triggered);
                    }
                    times.push(now.elapsed().as_nanos() / iterations);
                }
                times.sort_unstable();
                let latch = store.analog_edges();
                let slots = latch.rounds.values().map(|r| r[0].len()).sum::<usize>();
                println!(
                    "indexed={indexed} active={active} visits={} slots={slots} ns/round={} ns/participant={:.2}",
                    latch.visits,
                    times[2],
                    times[2] as f64 / active.max(1) as f64
                );
            }
        }
    }
}
