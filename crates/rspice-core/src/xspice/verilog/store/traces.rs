//! Indexed waveform subscriptions, independent of functional event fanout.
use super::*;
use crate::xspice::event_trace::{EventChanges, EventTraceJournal};
use crate::xspice::{DigitalValue, EventValue};

#[derive(Clone, Copy)]
pub(crate) enum TraceSource {
    ResolvedBit(usize),
    SignalBit(DigitalSignalId, u32),
    Real(DigitalSignalId),
    /// A net published from the resolved event net without being traced from
    /// it: a deck net whose port moved to a converter's endpoint. Its trace
    /// follows the port, and an accepted point publishes the endpoint's value
    /// where a code model drives the net too.
    FollowsNet(usize),
}

/// The nets each value of the store reaches, traced or not: the journal keeps
/// the changes of the traced ones and names every one that moved.
#[derive(Clone, Default, serde::Serialize)]
struct TraceBindings {
    bits: BTreeMap<DigitalSignalId, Vec<(usize, u32)>>,
    reals: BTreeMap<DigitalSignalId, Vec<usize>>,
    resolved: BTreeMap<usize, Vec<usize>>,
    followers: BTreeMap<usize, Vec<usize>>,
}

impl EventTraceJournal {
    fn publish(&mut self, clock: Option<DigitalClock>, node: usize, value: EventValue) {
        match clock {
            Some(clock) => self.record(clock.absolute_seconds, node, value),
            None => self.note(node),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct StoreTraces {
    bindings: Arc<TraceBindings>,
    journal: EventTraceJournal,
}

impl StoreTraces {
    pub(super) fn checkpoint_identity(&self) -> Result<[u8; 32], String> {
        if !self.journal.is_empty() {
            return Err("waveform publications are not drained".into());
        }
        super::checkpoint::fingerprint(&(self.bindings.as_ref(), self.journal.retention()))
    }
}

impl DigitalSignalStore {
    pub(crate) fn configure_traces(
        &mut self,
        sources: &[(usize, TraceSource)],
        retained: Arc<[bool]>,
    ) {
        let mut bindings = TraceBindings::default();
        // A run that publishes no events follows none.
        let sources = if retained.is_empty() { &[] } else { sources };
        for &(node, source) in sources {
            match source {
                TraceSource::ResolvedBit(net) => {
                    bindings.resolved.entry(net).or_default().push(node)
                }
                TraceSource::SignalBit(signal, bit) => {
                    bindings.bits.entry(signal).or_default().push((node, bit))
                }
                TraceSource::Real(signal) => bindings.reals.entry(signal).or_default().push(node),
                TraceSource::FollowsNet(net) => {
                    bindings.followers.entry(net).or_default().push(node)
                }
            }
        }
        self.traces.bindings = Arc::new(bindings);
        self.traces.journal.configure(retained);
    }

    pub(crate) fn drain_traces(&mut self, changes: &mut EventChanges) {
        self.traces.journal.drain_into(changes);
    }

    pub(crate) fn has_traces(&self) -> bool {
        !self.traces.journal.is_empty()
    }

    pub(super) fn trace_transition(&mut self, signal: DigitalSignalId, values: &TransitionValues) {
        // Before the first activation there is no instant to trace a change
        // at. The net moved all the same.
        let clock = self.activation_clock;
        match values {
            TransitionValues::FourState { previous, next } => {
                if let Some(nodes) = self.traces.bindings.bits.get(&signal) {
                    for &(node, bit) in nodes {
                        if previous.bit(bit) == next.bit(bit) {
                            continue;
                        }
                        let value = match next.bit(bit) {
                            FourStateBit::Zero => DigitalValue::zero(),
                            FourStateBit::One => DigitalValue::one(),
                            FourStateBit::Unknown => DigitalValue::unknown(),
                            FourStateBit::HighImpedance => DigitalValue::new(
                                crate::xspice::DigitalState::HighZ,
                                crate::xspice::DigitalStrength::Strong,
                            ),
                        };
                        self.traces
                            .journal
                            .publish(clock, node, EventValue::Digital(value));
                    }
                }
            }
            TransitionValues::Real { next, .. } => {
                if let Some(nodes) = self.traces.bindings.reals.get(&signal) {
                    for &node in nodes {
                        self.traces
                            .journal
                            .publish(clock, node, EventValue::Real(*next));
                    }
                }
            }
        }
    }

    pub(super) fn trace_resolved_bit(&mut self, net: usize, value: DigitalValue) {
        let clock = self.activation_clock;
        if let Some(nodes) = self.traces.bindings.resolved.get(&net) {
            for &node in nodes {
                self.traces
                    .journal
                    .publish(clock, node, EventValue::Digital(value));
            }
        }
        if let Some(nodes) = self.traces.bindings.followers.get(&net) {
            for &node in nodes {
                self.traces.journal.note(node);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A write before the first activation has no instant to be traced at. Its
    /// net moved all the same: the journal names it and keeps no change.
    #[test]
    fn a_write_before_the_first_activation_names_its_net() {
        let source = "module written; reg a; real r; initial begin a = 0; r = 0; end endmodule";
        let plan = rspice_veriloga::VerilogACompiler::default()
            .compile_canonical_ir(source)
            .unwrap()
            .digital;
        let mut store = DigitalSignalStore::from_plan(Arc::new(plan));
        let [bit, real] = ["a", "r"].map(|name| {
            let signals = &store.plan.signals;
            signals
                .iter()
                .find(|signal| signal.name == name)
                .unwrap()
                .id
        });
        store.configure_traces(
            &[
                (1, TraceSource::SignalBit(bit, 0)),
                (2, TraceSource::Real(real)),
            ],
            Arc::from([true, true]),
        );
        let write = |store: &mut DigitalSignalStore, value: u64| {
            store.write_signal(bit, FourStateValue::from_u64(1, value));
            store.write_real_signal(real, value as f64);
            let mut changes = EventChanges::default();
            store.drain_traces(&mut changes);
            changes
        };
        let early = write(&mut store, 1);
        assert_eq!(early.nets, [1, 2]);
        assert_eq!(early.points, []);
        store.set_activation_clock(DigitalClock {
            tick: 3,
            absolute_seconds: 2.75e-9,
        });
        let timed = write(&mut store, 0);
        assert_eq!(timed.nets, [1, 2]);
        assert!(timed.points.iter().all(|point| point.time == 2.75e-9));
        assert_eq!(timed.points.len(), 2);
    }
}
