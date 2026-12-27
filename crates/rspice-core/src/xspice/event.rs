//! Event scheduling for XSPICE event-driven simulation.
//!
//! [`EventValue`] is what a digital or real code-model output carries.
//! [`XspiceEventScheduler`] is the XSPICE face of the discrete-event kernel
//! next door. Both speak in seconds: the kernel is keyed on an
//! [`Instant`](super::event_scheduler::Instant), which is one exact physical
//! time, so a code model's event instant crosses into the kernel and back with
//! nothing done to it.

use super::copy_on_write::CopyOnWrite;
use super::digital::DigitalValue;
#[cfg(feature = "veriloga")]
use super::event_scheduler::EventLattice;
use super::event_scheduler::{
    EventScheduler, EventTarget, Instant, SchedulerError, SchedulerLimits, SchedulerRegion,
};
use crate::{NodeId, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

#[doc(hidden)]
pub mod checkpoint;

//=============================================================================
// Event Types
//=============================================================================

/// Payload carried by a scheduled XSPICE event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EventValue {
    /// 12-state digital event value.
    Digital(DigitalValue),
    /// Real-valued event-node value.
    Real(Value),
}

/// One executed event, in the terms the analog side works in.
///
/// The kernel hands out a `ScheduledEvent` keyed by instant and target; this
/// is the same thing with the instant read back as its seconds and the target
/// flattened, so the drain can move the driver's names straight into its
/// driver key without copying them.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct XspiceEvent {
    /// Absolute time the event occurs, in analog seconds.
    pub time: Value,
    /// Target node identifier (internal representation).
    pub node_id: usize,
    /// Port name on the driving instance.
    pub port_name: String,
    /// Vector element index distinguishing separate drivers on one port.
    pub driver_index: usize,
    /// Instance that scheduled the event.
    pub instance: String,
    /// New event value.
    pub value: EventValue,
}

//=============================================================================
// Times
//=============================================================================

/// Absolute output time for a delay measured from `current_time`.
///
/// A negative delay is legitimate: a code model interpolates an input crossing
/// inside the accepted analog step and dates its output from that crossing,
/// which is behind the timepoint being evaluated. The result is still refused
/// if it lands before the start of the analysis.
fn scheduled_output_time(current_time: Value, delay: Value) -> Option<Value> {
    if !current_time.is_finite() || !delay.is_finite() {
        return None;
    }
    let event_time = current_time + delay;
    if !event_time.is_finite() || event_time < 0.0 {
        return None;
    }
    Some(event_time)
}

//=============================================================================
// Scheduler
//=============================================================================

/// The event queue of one circuit.
///
/// Ordering, supersession and the settling diagnostics all belong to the
/// kernel; what lives here is the shape the XSPICE call sites expect. There is
/// no conversion left to do — a code model's event time *is* the kernel's key,
/// which is why an off-grid delay reaches the transient breakpoint manager
/// exactly where the model dated it.
///
/// The one exception is a coupled run's: where code models share event nets
/// with a mixed module, an output time within one coincidence window of an HDL
/// tick image is keyed at that image, so one instant has one key
/// ([`Instant`]'s "one instant, one key"). Off that path the key is the sum the
/// code model computed, bit for bit.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct XspiceEventScheduler {
    inner: EventScheduler,
    /// The tick lattice code-model outputs are canonical on, present exactly
    /// when the queue is coupled to a mixed module. Set by
    /// `CircuitScheduler`, which owns the coupling and the solver floor.
    ///
    /// Configuration rather than state: a checkpoint does not carry it,
    /// because the keys it produced are already in the queue and a resumed run
    /// re-derives it from the same coupling and the same floor.
    #[cfg(feature = "veriloga")]
    lattice: Option<EventLattice>,
}

impl Default for XspiceEventScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl XspiceEventScheduler {
    /// Create a new empty scheduler.
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            // A settle is bounded by its passes (`note_settle_pass`), each of
            // which runs only the events already due, so neither count has a
            // ceiling of its own.
            inner: EventScheduler::new(SchedulerLimits {
                max_delta_cycles_per_tick: u32::MAX,
                max_events_per_tick: u64::MAX,
                ..SchedulerLimits::default()
            }),
            #[cfg(feature = "veriloga")]
            lattice: None,
        }
    }

    /// The lattice output times are made canonical on, if the queue is
    /// coupled.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn lattice(&self) -> Option<EventLattice> {
        self.lattice
    }

    /// Couple the queue to an HDL tick lattice, or uncouple it with `None`.
    ///
    /// Keys already queued keep their bits: each was canonical under the
    /// lattice in force when it was scheduled, and moving it now would move an
    /// instant something may already have landed on.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn set_lattice(&mut self, lattice: Option<EventLattice>) {
        self.lattice = lattice;
    }

    /// The key an output scheduled from `current_time` is filed under.
    ///
    /// The sum itself, except in a coupled run, where it is the sum made
    /// canonical on the lattice ([`Instant::canonical`]), never earlier than
    /// `current_time` unless the sum already was.
    fn output_instant(&self, current_time: Value, delay: Value) -> Option<Instant> {
        let at = Instant::from_seconds(scheduled_output_time(current_time, delay)?)?;
        #[cfg(feature = "veriloga")]
        if let Some(lattice) = self.lattice {
            return Some(at.canonical(lattice, Instant::from_seconds(current_time)?));
        }
        Some(at)
    }

    /// The sum and the key of an output scheduled from `current_time`, when
    /// the key is not the sum.
    ///
    /// Only a coupled run keys an output anywhere but its sum. A model that
    /// remembers when its own output falls must remember the key, because the
    /// key is the instant it is next evaluated at
    /// ([`super::instance::XspiceInstance::schedule_events`]).
    pub(crate) fn moved_output_key(
        &self,
        current_time: Value,
        delay: Value,
    ) -> Option<(Value, Value)> {
        let sum = scheduled_output_time(current_time, delay)?;
        let key = self.output_instant(current_time, delay)?;
        (Instant::from_seconds(sum)? != key).then(|| (sum, key.seconds()))
    }

    /// Schedule an event at an absolute time, superseding this driver's own
    /// pending output at or after that time.
    ///
    /// Test-only: a code model dates every output from the time it was
    /// evaluated at, which is what keys it ([`Self::schedule_delayed`]).
    #[cfg(test)]
    #[doc(hidden)]
    pub fn schedule(
        &mut self,
        time: Value,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        driver_index: usize,
        value: EventValue,
    ) {
        let Some(at) = Instant::from_seconds(time) else {
            return;
        };
        self.schedule_instant(at, node_id, port_name, instance, driver_index, value);
    }

    /// [`Self::schedule`], at an instant already keyed.
    fn schedule_instant(
        &mut self,
        at: Instant,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        driver_index: usize,
        value: EventValue,
    ) {
        self.inner.schedule_superseding_at(
            at,
            // Every XSPICE output is a blocking assignment: the value is
            // computed and written in the same pass. None of the deferred
            // regions has a spelling in a code model.
            SchedulerRegion::Active,
            EventTarget {
                node_id,
                port_name: port_name.into(),
                driver_index,
                instance: instance.into(),
            },
            value,
        );
    }

    /// Schedule a digital event with delay from current time.
    #[doc(hidden)]
    pub fn schedule_delayed(
        &mut self,
        current_time: Value,
        delay: Value,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        value: DigitalValue,
    ) {
        self.schedule_delayed_with_driver_index(
            current_time,
            delay,
            node_id,
            port_name,
            instance,
            0,
            value,
        );
    }

    /// Schedule a digital event with delay from current time for one driver
    /// element.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn schedule_delayed_with_driver_index(
        &mut self,
        current_time: Value,
        delay: Value,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        driver_index: usize,
        value: DigitalValue,
    ) {
        let Some(at) = self.output_instant(current_time, delay) else {
            return;
        };
        self.schedule_instant(
            at,
            node_id,
            port_name,
            instance,
            driver_index,
            EventValue::Digital(value),
        );
    }

    /// Schedule a real-valued event with delay from current time.
    pub(crate) fn schedule_real_delayed(
        &mut self,
        current_time: Value,
        delay: Value,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        value: Value,
    ) {
        self.schedule_real_delayed_with_driver_index(
            current_time,
            delay,
            node_id,
            port_name,
            instance,
            0,
            value,
        );
    }

    /// Schedule a real-valued event with delay from current time for one
    /// driver element.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn schedule_real_delayed_with_driver_index(
        &mut self,
        current_time: Value,
        delay: Value,
        node_id: usize,
        port_name: impl Into<String>,
        instance: impl Into<String>,
        driver_index: usize,
        value: Value,
    ) {
        let Some(at) = self.output_instant(current_time, delay) else {
            return;
        };
        self.schedule_instant(
            at,
            node_id,
            port_name,
            instance,
            driver_index,
            EventValue::Real(value),
        );
    }

    /// Time of the next pending event.
    ///
    /// The XSPICE publication drain uses each physical instant, including
    /// in builds without Verilog-A. Callers that also need the originating
    /// code-model instance use [`Self::next_event_instance`].
    #[doc(hidden)]
    pub fn next_event_time(&self) -> Option<Value> {
        self.inner.next_instant().map(Instant::seconds)
    }

    /// [`Self::next_event_time`], with the code-model instance that queued it.
    ///
    /// Every driver in this queue is an output port of a code model, so the
    /// earliest event always has an instance to name — unlike the mixed
    /// process queue next door, which also holds wakeups belonging to no
    /// module. What asks is the diagnostic that has to say whose schedule is
    /// holding a run at the solver's minimum step.
    #[doc(hidden)]
    pub fn next_event_instance(&self) -> Option<(&str, Value)> {
        self.inner
            .next_instant_instance()
            .map(|(at, instance)| (instance, at.seconds()))
    }

    /// No event other than the indicated group is at or between the
    /// proposed arrival and the first pending date.
    #[cfg(feature = "veriloga")]
    pub(crate) fn isolated_group(
        &self,
        at: Value,
        proposed: Value,
        accepts: impl Fn(&str) -> bool,
    ) -> bool {
        let Some(through) = Instant::from_seconds(at.max(proposed)) else {
            return false;
        };
        self.inner
            .instances_through(through)
            .all(|(date, name)| date.seconds() == at && accepts(name))
    }

    /// Every circuit net an event at the earliest pending instant writes.
    #[doc(hidden)]
    pub fn next_event_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.inner
            .next_instant_targets()
            .map(|target| self.inner.target(target).node_id)
    }

    /// Whether an event is pending at or before the given time.
    #[doc(hidden)]
    pub fn has_event_at_or_before(&self, time: Value) -> bool {
        self.inner
            .next_instant()
            .is_some_and(|at| at.seconds() <= time)
    }

    /// Execute every event due at or before `time`, in event order.
    ///
    /// Failure means the run was stopped or the queue's order failed; a
    /// settle that does not quiet is refused by
    /// [`XspiceEventScheduler::note_settle_pass`].
    #[doc(hidden)]
    pub fn run_due_events<F>(&mut self, time: Value, mut sink: F) -> Result<(), SchedulerError>
    where
        F: FnMut(XspiceEvent),
    {
        let Some(bound) = Instant::from_seconds(time) else {
            return Ok(());
        };
        self.inner.run_due_events(bound, |event, _| {
            sink(XspiceEvent {
                time: event.at.seconds(),
                node_id: event.target.node_id,
                port_name: event.target.port_name,
                driver_index: event.target.driver_index,
                instance: event.target.instance,
                value: event.value,
            })
        })?;
        Ok(())
    }

    /// Publish one physical group while retaining the enclosing settle budget.
    #[doc(hidden)]
    pub fn run_due_event_slot<F>(
        &mut self,
        time: Value,
        slot: Value,
        mut sink: F,
    ) -> Result<(), SchedulerError>
    where
        F: FnMut(XspiceEvent),
    {
        if time == slot {
            return self.run_due_events(time, sink);
        }
        let (Some(bound), Some(through)) =
            (Instant::from_seconds(time), Instant::from_seconds(slot))
        else {
            return Ok(());
        };
        self.inner
            .run_due_events_through(bound, through, |event, _| {
                sink(XspiceEvent {
                    time: event.at.seconds(),
                    node_id: event.target.node_id,
                    port_name: event.target.port_name,
                    driver_index: event.target.driver_index,
                    instance: event.target.instance,
                    value: event.value,
                })
            })?;
        Ok(())
    }

    /// Mark one pass of a settle at `time` that left outputs changing;
    /// `first` opens the settle.
    ///
    /// Past `passes` of them (ngspice's `max_event_passes`) the network is
    /// going round, and this turns the zero-delay loop into an
    /// [`SchedulerError::Oscillation`] naming its busiest drivers rather
    /// than a hang.
    #[doc(hidden)]
    pub fn note_settle_pass(
        &mut self,
        time: Value,
        first: bool,
        passes: u32,
    ) -> Result<(), SchedulerError> {
        let Some(bound) = Instant::from_seconds(time) else {
            return Ok(());
        };
        self.inner.note_settle_pass(bound, first, passes)
    }

    /// Number of pending events.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.inner.pending()
    }

    /// Whether any event is pending.
    #[cfg(test)]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.inner.pending() == 0
    }
}

//=============================================================================
// The event world, shared with rollback snapshots until something writes
//=============================================================================

/// Identity of one output driver: instance, port, and vector element.
pub(crate) type XspiceDriverId = (String, String, usize);
/// Per-node map of the event world, keyed by node number.
///
/// Every code model reads its event inputs out of these maps on every
/// evaluation, so the keyed lookup is on the Newton path. A node number needs
/// no flood-resistant hash, and nothing reads these maps in iteration order
/// (the one walk that does, the checkpoint image, sorts what it collects), so
/// the cheap hash changes no result.
pub(crate) type EventNodeMap<V> = rustc_hash::FxHashMap<NodeId, V>;

/// The total load each event node presents -- ngspice's summed `LOAD()`
/// contributions -- under a revision number.
///
/// The loads are fixed once the circuit's instances are registered, yet every
/// evaluation used to copy them into the instance's context port by port, one
/// keyed lookup per node, only to find them unchanged. A context records the
/// revision it last copied (`CmContext::event_loads_revision`), and an
/// instance whose connections have not moved since skips the copy while the
/// revision still matches. Every change draws a fresh revision from one
/// process-wide counter, so two maps that share a revision are copies of one
/// another and a context can never match a map it was not filled from.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct EventLoads {
    values: EventNodeMap<Value>,
    revision: u64,
}

impl Default for EventLoads {
    fn default() -> Self {
        Self {
            values: EventNodeMap::default(),
            revision: next_event_loads_revision(),
        }
    }
}

/// A revision no map has carried yet. Zero is never drawn: it is what a
/// context that has copied no loads records.
fn next_event_loads_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl EventLoads {
    /// The total load on `node`, if any instance loads it.
    #[inline]
    pub(crate) fn get(&self, node: NodeId) -> Option<Value> {
        self.values.get(&node).copied()
    }

    /// The revision a context copying these loads records.
    #[inline]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Add one instance's contribution to `node`.
    #[doc(hidden)]
    pub fn add(&mut self, node: NodeId, load: Value) {
        *self.values.entry(node).or_insert(0.0) += load;
        self.revision = next_event_loads_revision();
    }

    /// Forget every contribution, ahead of summing them again.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.values.clear();
        self.revision = next_event_loads_revision();
    }
}

// Node lookup order is immaterial; the driver fold is not. In particular,
// summing real drivers in randomized HashMap order changes cancellation after
// rebuilding a circuit. Keep every fold, including inout other-driver views,
// in this stable identity order without sorting or allocating during resolution.
//
// Each node's bank is copy-on-write. A copy of the event world -- every
// rollback image that a drain later writes through -- shares every bank and
// copies only the ones that drain touches, rather than every driver's two
// `String`s on every node of the design.
/// Per-node digital drive state, one entry per driver of the node.
pub(crate) type XspiceDigitalDrivers =
    EventNodeMap<CopyOnWrite<BTreeMap<XspiceDriverId, DigitalValue>>>;
/// Per-node real-valued drive state, one entry per driver of the node.
pub(crate) type XspiceRealDrivers = EventNodeMap<CopyOnWrite<BTreeMap<XspiceDriverId, Value>>>;

/// What every event-driven net of one circuit currently carries.
///
/// Six maps rather than six fields on `CircuitData` because they are written
/// as a unit and rolled back as a unit: the drain resolves a node's drivers
/// into its value and stamps the event time in the same step, so a snapshot
/// holding any one of them without the others would describe a state the
/// drain never produces. Grouping them is also what lets the whole set ride
/// behind a single [`Arc`] — see [`SharedXspiceEventValues`].
#[derive(Debug, Clone, Default, PartialEq)]
#[doc(hidden)]
pub struct XspiceEventValues {
    pub traces: super::event_trace::EventTraceJournal,
    /// Resolved digital value of each event-driven node.
    pub digital_values: EventNodeMap<DigitalValue>,
    /// Per-output digital driver values, resolved onto digital nodes.
    #[doc(hidden)]
    pub digital_drivers: XspiceDigitalDrivers,
    /// Last event time per digital node.
    pub digital_event_times: EventNodeMap<Value>,
    /// Resolved real-valued value of each event-driven node.
    pub real_values: EventNodeMap<Value>,
    /// Per-output real-valued drivers, summed onto real nodes.
    #[doc(hidden)]
    pub real_drivers: XspiceRealDrivers,
    /// Last event time per real-valued node.
    pub real_event_times: EventNodeMap<Value>,
}

/// A circuit's handle on its resolved event-node state, shared with rollback
/// snapshots until something writes through it.
///
/// Rollback capture used to deep-copy all six maps at every attempted timestep
/// and merit checkpoint. On a gate-level design the driver maps are the
/// expensive half — a `HashMap` per node of `(instance, port, element)` keys,
/// so two `String`s per driver — and a run copied them whether or not any
/// event had fired. Sharing them behind an [`Arc`] turns that capture into a
/// reference-count bump and defers the copy to the first write after it.
///
/// The rollback image this produces is the image the deep copy produced.
/// [`Arc::make_mut`] copies whenever the pointer is shared, so a snapshot that
/// aliases the maps observes every subsequent write on a fresh allocation and
/// never on its own; and writing is the only way to reach that path, because
/// [`Self::make_mut`] is the only mutable view. `DerefMut` is deliberately not
/// implemented, so every mutation site is spelled out.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct SharedXspiceEventValues(Arc<XspiceEventValues>);

impl SharedXspiceEventValues {
    /// Take a mutable view, copying the maps first if a snapshot still shares
    /// them.
    ///
    /// Callers on a per-step path must ask a cheap shared-borrow predicate
    /// whether the write would change anything before calling this — a write
    /// that stores what is already there still costs a copy. The drain's
    /// predicate is [`XspiceEventScheduler::has_event_at_or_before`].
    ///
    /// Each copy this actually takes is counted, so
    /// `engine::xspice_settle_ratchet` can fail a change that puts the deep
    /// copies back.
    #[inline]
    #[doc(hidden)]
    pub fn make_mut(&mut self) -> &mut XspiceEventValues {
        let (values, copied) = crate::xspice::settle_cost::make_mut_reporting_copy(&mut self.0);
        if copied {
            crate::xspice::settle_cost::note_event_values_deep_copy();
        }
        values
    }
}

impl std::ops::Deref for SharedXspiceEventValues {
    type Target = XspiceEventValues;

    #[inline]
    fn deref(&self) -> &XspiceEventValues {
        &self.0
    }
}

impl std::fmt::Debug for SharedXspiceEventValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.0, f)
    }
}

/// A circuit's handle on its event queue, shared with rollback snapshots until
/// something writes through it.
///
/// The scheduler is the mechanism D5 clause 1 is enforced by: a rejected step
/// rolls the event world back completely because the queue rides inside
/// `NonlinearDeviceStateSnapshot`. Sharing it changes nothing about that
/// image. `EventScheduler`'s derived `Clone` is a deep copy of a future tier,
/// four slot queues, a per-driver supersede index and the activation counts,
/// and the settling of one accepted timepoint left all of it unchanged for
/// every rejected trial that followed; the copy now happens on the first
/// write instead of at every capture.
///
/// As with [`SharedXspiceEventValues`], [`Self::make_mut`] is the only mutable
/// view and there is no `DerefMut`, so a snapshot can never observe a write
/// through a handle it aliases.
#[derive(Clone)]
#[doc(hidden)]
pub struct SharedXspiceEventQueue(Arc<XspiceEventScheduler>);

impl SharedXspiceEventQueue {
    /// Create a circuit's empty event queue.
    #[doc(hidden)]
    pub fn new() -> Self {
        Self(Arc::new(XspiceEventScheduler::new()))
    }

    /// Take a mutable view, copying the scheduler first if a snapshot still
    /// shares it.
    ///
    /// Per-step callers must gate this on a shared-borrow predicate:
    /// [`XspiceEventScheduler::has_event_at_or_before`] for the drain, and
    /// `XspiceInstance::has_pending_events` for the scheduling sweep. Both
    /// answer no on a quiet analog step, which is when the sharing pays.
    ///
    /// Each copy this actually takes is counted, so
    /// `engine::xspice_settle_ratchet` can fail a change that puts the deep
    /// copies back.
    #[inline]
    #[doc(hidden)]
    pub fn make_mut(&mut self) -> &mut XspiceEventScheduler {
        let (queue, copied) = crate::xspice::settle_cost::make_mut_reporting_copy(&mut self.0);
        if copied {
            crate::xspice::settle_cost::note_event_queue_deep_copy();
        }
        queue
    }
}

impl Default for SharedXspiceEventQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl std::ops::Deref for SharedXspiceEventQueue {
    type Target = XspiceEventScheduler;

    #[inline]
    fn deref(&self) -> &XspiceEventScheduler {
        &self.0
    }
}

impl std::fmt::Debug for SharedXspiceEventQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(scheduler: &mut XspiceEventScheduler, time: Value) -> Vec<XspiceEvent> {
        let mut drained = Vec::new();
        scheduler
            .run_due_events(time, |event| drained.push(event))
            .expect("a queue nothing feeds back into settles");
        drained
    }

    /// The earliest pending event knows which code model queued it, which is
    /// what a diagnostic naming the schedule that holds a run at the solver's
    /// minimum step prints. Every driver here is a code-model output port, so
    /// the answer is never anonymous — and it is the *earliest* event's
    /// instance, not the most recently scheduled one.
    #[cfg(feature = "veriloga")]
    #[test]
    fn the_next_scheduled_activation_carries_the_code_model_that_queued_it() {
        let mut scheduler = XspiceEventScheduler::new();
        assert_eq!(scheduler.next_event_instance(), None);

        scheduler.schedule(
            4.0e-12,
            1,
            "out",
            "aslow",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        scheduler.schedule(
            1.0e-12,
            2,
            "out",
            "aring",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );

        assert_eq!(scheduler.next_event_instance(), Some(("aring", 1.0e-12)));
        assert_eq!(
            scheduler.next_event_instance().map(|(_, time)| time),
            scheduler.next_event_time(),
            "the time must be the one the stepper lands on, read the same way"
        );

        drain(&mut scheduler, 1.0e-12);
        assert_eq!(
            scheduler.next_event_instance(),
            Some(("aslow", 4.0e-12)),
            "with the ring's event executed the next schedule is the other driver's"
        );
    }

    #[cfg(feature = "veriloga")]
    #[test]
    fn adc_arrivals_require_an_isolated_group() {
        let mut queue = XspiceEventScheduler::new();
        let at: f64 = 10.162375e-9;
        let after = at.next_up().next_up();
        let adc = |name: &str| matches!(name, "adc1" | "adc2");
        queue.schedule_delayed(0.0, at, 1, "out", "adc1", DigitalValue::one());
        queue.schedule_delayed(0.0, at, 2, "out", "adc2", DigitalValue::one());
        queue.schedule_delayed(0.0, after.next_up(), 3, "out", "gate", DigitalValue::one());
        assert!(queue.isolated_group(at, after, adc));
        queue.schedule_delayed(0.0, at.next_up(), 3, "out", "gate", DigitalValue::one());
        assert!(!queue.isolated_group(at, after, adc));
        assert!(queue.isolated_group(at, at.next_down(), adc));
        queue.schedule_delayed(0.0, at, 3, "out", "gate", DigitalValue::one());
        assert!(!queue.isolated_group(at, at.next_down(), adc));
    }

    /// A clock edge one rounding past the 1.000102 ms tick image, and the
    /// gate delay a code model adds to it: the sum lands a few ulps from the
    /// 1.000103 ms image rather than on it.
    fn edge_one_rounding_late() -> (Value, Value) {
        let edge = 1.000102e-3_f64.next_up().next_up();
        (edge, 1.0e-9)
    }

    /// Off the coupled path the key is the sum the code model computed, bit
    /// for bit, however close it is to a tick: an uncoupled queue has no
    /// lattice to be canonical on.
    #[test]
    fn an_uncoupled_queue_keys_the_sum_the_code_model_computed() {
        let (edge, delay) = edge_one_rounding_late();
        let mut scheduler = XspiceEventScheduler::new();
        scheduler.schedule_delayed(edge, delay, 1, "out", "agate", DigitalValue::one());
        scheduler.schedule_real_delayed(edge, delay, 2, "out", "areal", 1.0);
        assert_eq!(
            scheduler.next_event_time().map(f64::to_bits),
            Some((edge + delay).to_bits())
        );
        drain(&mut scheduler, edge + delay);
        assert!(scheduler.is_empty(), "both outputs share the one sum");
    }

    /// A coupled queue keys a digital or real output one rounding from a tick
    /// image at that image's exact bits, and an output near no tick at its
    /// own sum.
    #[cfg(feature = "veriloga")]
    #[test]
    fn a_coupled_queue_keys_an_output_a_rounding_from_a_tick_at_its_image() {
        use super::super::event_scheduler::TimeResolution;
        let resolution = TimeResolution::new(-12).expect("1 ps");
        let image = resolution
            .ticks_to_seconds(1_000_103_000)
            .expect("in range");
        let (edge, delay) = edge_one_rounding_late();
        assert_ne!((edge + delay).to_bits(), image.to_bits());

        let mut scheduler = XspiceEventScheduler::new();
        let floor = crate::numerics::integration::clock_resolution(image);
        scheduler.set_lattice(Some(EventLattice::new(resolution, floor)));
        scheduler.schedule_delayed(edge, delay, 1, "out", "agate", DigitalValue::one());
        scheduler.schedule_real_delayed(edge, delay, 2, "out", "areal", 1.0);
        assert_eq!(
            scheduler.next_event_time().map(f64::to_bits),
            Some(image.to_bits())
        );
        drain(&mut scheduler, image);
        assert!(scheduler.is_empty(), "both outputs are keyed at the image");

        let off_lattice = edge + 0.4e-12;
        scheduler.schedule_delayed(edge, 0.4e-12, 1, "out", "agate", DigitalValue::zero());
        assert_eq!(
            scheduler.next_event_time().map(f64::to_bits),
            Some(off_lattice.to_bits()),
            "an output near no tick keeps its own time"
        );
    }

    #[test]
    fn scheduler_ignores_negative_absolute_output_times() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule(
            -1.0e-12,
            1,
            "out",
            "a_negative_absolute_event_time",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        scheduler.schedule_delayed(
            1.0e-12,
            -1.0e-9,
            1,
            "out",
            "a_negative_digital_event_time",
            DigitalValue::one(),
        );
        scheduler.schedule_real_delayed(
            1.0e-12,
            -1.0e-9,
            2,
            "out",
            "a_negative_real_event_time",
            1.0,
        );

        assert!(
            scheduler.is_empty(),
            "event outputs before the start of transient analysis must be ignored"
        );
    }

    #[test]
    fn scheduler_preserves_valid_rebased_delayed_output_times() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule_delayed(
            10.0e-9,
            -2.0e-9,
            1,
            "out",
            "a_late_digital_output",
            DigitalValue::one(),
        );
        scheduler.schedule_real_delayed(
            10.0e-9,
            -1.0e-9,
            2,
            "real_out",
            "a_late_real_output",
            1.25,
        );

        assert_eq!(
            scheduler.next_event_time(),
            Some(8.0e-9),
            "valid rebased output events should keep their absolute target time"
        );
        let events = drain(&mut scheduler, 10.0e-9);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].time, 8.0e-9);
        assert_eq!(events[1].time, 9.0e-9);
    }

    #[test]
    fn event_times_survive_the_tick_round_trip_exactly() {
        // The times a transient run actually produces are not on any decimal
        // grid; quantizing them would move the breakpoints they generate.
        let mut scheduler = XspiceEventScheduler::new();
        let awkward = [
            0.0,
            1.0e-18,
            1.0 / 3.0e9,
            2.718_281_828_459_045e-9,
            7.234_567_890_123_456e-4,
            123.456_789,
        ];
        for (index, time) in awkward.iter().enumerate() {
            scheduler.schedule(
                *time,
                index + 1,
                "out",
                "driver",
                index,
                EventValue::Real(*time),
            );
        }

        let times: Vec<Value> = drain(&mut scheduler, 1.0e9)
            .into_iter()
            .map(|event| event.time)
            .collect();
        assert_eq!(times, awkward.to_vec());
    }

    /// A code-model output that lands between two HDL ticks keeps its own
    /// instant through the queue.
    ///
    /// This is design decision D1 at the queue: the kernel is keyed on the
    /// instant, not on any declared grid, so a 100.4 ps delay on a design
    /// whose modules declare 1 ns fires at 100.4 ps and is handed to the
    /// transient breakpoint manager there. Quantizing it onto the HDL grid
    /// would move it to 1 ns and break ngspice parity for every
    /// `xspice_digital_models` golden.
    #[test]
    fn an_off_grid_code_model_output_keeps_its_own_instant() {
        let mut scheduler = XspiceEventScheduler::new();
        let off_grid = 1.0e-9 + 100.4e-12;

        scheduler.schedule_delayed(
            1.0e-9,
            100.4e-12,
            1,
            "out",
            "an_off_grid_inverter",
            DigitalValue::one(),
        );

        assert_eq!(scheduler.next_event_time(), Some(off_grid));
        let events = drain(&mut scheduler, 2.0e-9);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].time.to_bits(),
            off_grid.to_bits(),
            "the instant the model dated its output at is the instant it fires at"
        );
    }

    #[test]
    fn a_later_output_replaces_this_drivers_pending_output() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule(
            0.5e-9,
            1,
            "out",
            "a_driver",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );
        scheduler.schedule(
            2.0e-9,
            1,
            "out",
            "a_driver",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        scheduler.schedule(
            2.0e-9,
            1,
            "other",
            "a_driver",
            0,
            EventValue::Digital(DigitalValue::unknown()),
        );
        scheduler.schedule(
            1.0e-9,
            1,
            "out",
            "a_driver",
            0,
            EventValue::Digital(DigitalValue::unknown()),
        );

        assert_eq!(scheduler.len(), 3);
        let values: Vec<_> = drain(&mut scheduler, 2.0e-9)
            .iter()
            .map(|event| event.value)
            .collect();
        assert!(values.contains(&EventValue::Digital(DigitalValue::zero())));
        assert!(values.contains(&EventValue::Digital(DigitalValue::unknown())));
        assert!(!values.contains(&EventValue::Digital(DigitalValue::one())));
    }

    #[test]
    fn distinct_vector_driver_elements_on_one_node_are_distinct_drivers() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule(
            3.0e-9,
            1,
            "out",
            "vector_driver",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );
        scheduler.schedule(
            2.0e-9,
            1,
            "out",
            "vector_driver",
            1,
            EventValue::Digital(DigitalValue::one()),
        );
        scheduler.schedule(
            1.0e-9,
            1,
            "out",
            "vector_driver",
            0,
            EventValue::Digital(DigitalValue::unknown()),
        );

        assert_eq!(scheduler.len(), 2);
        let driver_values: Vec<_> = drain(&mut scheduler, 3.0e-9)
            .iter()
            .map(|event| (event.driver_index, event.value))
            .collect();
        assert!(driver_values.contains(&(0, EventValue::Digital(DigitalValue::unknown()))));
        assert!(driver_values.contains(&(1, EventValue::Digital(DigitalValue::one()))));
        assert!(!driver_values.contains(&(0, EventValue::Digital(DigitalValue::zero()))));
    }

    #[test]
    fn delayed_digital_event_can_target_earlier_time_in_current_step() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule_delayed(4.0e-9, -1.5e-9, 1, "out", "driver", DigitalValue::one());

        let events = drain(&mut scheduler, 4.0e-9);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].time, 2.5e-9);
    }

    #[test]
    fn delayed_real_event_can_target_earlier_time_in_current_step() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule_real_delayed(4.0e-9, -1.5e-9, 1, "out", "driver", 2.0);

        let events = drain(&mut scheduler, 4.0e-9);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].time, 2.5e-9);
        assert_eq!(events[0].value, EventValue::Real(2.0));
    }

    #[test]
    fn an_output_dated_before_a_settled_timepoint_is_still_delivered() {
        // The interpolated-crossing case: after the drain at 4 ns, a model
        // schedules an output dated 3 ns. The old queue had no horizon and
        // delivered it; the kernel's due slot has to as well.
        let mut scheduler = XspiceEventScheduler::new();
        scheduler.schedule(
            4.0e-9,
            1,
            "out",
            "driver",
            0,
            EventValue::Digital(DigitalValue::one()),
        );
        assert_eq!(drain(&mut scheduler, 4.0e-9).len(), 1);

        scheduler.schedule(
            3.0e-9,
            2,
            "out",
            "late_driver",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );
        let events = drain(&mut scheduler, 4.0e-9);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].time, 3.0e-9);
    }

    #[test]
    fn only_due_events_drain_and_the_rest_stay_pending() {
        let mut scheduler = XspiceEventScheduler::new();

        scheduler.schedule(
            0.5e-9,
            1,
            "out",
            "a_driver",
            0,
            EventValue::Digital(DigitalValue::zero()),
        );
        scheduler.schedule(2.0e-9, 2, "out", "a_driver", 0, EventValue::Real(1.25));

        let drained: Vec<_> = drain(&mut scheduler, 1.0e-9)
            .into_iter()
            .map(|event| event.value)
            .collect();

        assert_eq!(drained, vec![EventValue::Digital(DigitalValue::zero())]);
        assert_eq!(scheduler.len(), 1);
        assert_eq!(scheduler.next_event_time(), Some(2.0e-9));
    }

    #[test]
    fn event_trace_groups_preserve_the_enclosing_event_budget() {
        let mut scheduler = XspiceEventScheduler {
            inner: EventScheduler::new(SchedulerLimits {
                max_events_per_tick: 2,
                ..SchedulerLimits::default()
            }),
            #[cfg(feature = "veriloga")]
            lattice: None,
        };
        for time in [1e-9, 2e-9, 3e-9] {
            scheduler.schedule(
                time,
                1,
                "q",
                "driver",
                0,
                EventValue::Digital(DigitalValue::one()),
            );
        }
        scheduler.run_due_event_slot(4e-9, 1e-9, |_| {}).unwrap();
        scheduler.run_due_event_slot(4e-9, 2e-9, |_| {}).unwrap();
        assert!(matches!(
            scheduler.run_due_event_slot(4e-9, 3e-9, |_| {}),
            Err(SchedulerError::Oscillation(_))
        ));
    }

    /// ngspice's bound: a settle may take as many passes as the circuit has
    /// event outputs, plus one, with outputs still changing.
    #[test]
    fn a_settle_loop_that_never_quiets_is_diagnosed() {
        let mut scheduler = XspiceEventScheduler::new();
        let mut reported = None;
        for cycle in 0..20_000u32 {
            scheduler.schedule(
                1.0e-9,
                1,
                "q",
                "an_oscillator",
                0,
                EventValue::Digital(if cycle % 2 == 0 {
                    DigitalValue::zero()
                } else {
                    DigitalValue::one()
                }),
            );
            scheduler
                .run_due_events(1.0e-9, |_| {})
                .expect("the drain itself settles");
            if let Err(error) = scheduler.note_settle_pass(1.0e-9, cycle == 0, 2) {
                reported = Some(error);
                break;
            }
        }

        let Some(SchedulerError::Oscillation(diagnostic)) = reported else {
            panic!("a network that never quiets must be diagnosed, got {reported:?}");
        };
        assert_eq!(
            diagnostic.at,
            Instant::from_seconds(1.0e-9).expect("a schedulable time")
        );
        assert_eq!(
            diagnostic.tick, None,
            "a code-model instant sits on no declared grid, so it names no tick"
        );
        assert_eq!(diagnostic.entities[0].0.instance, "an_oscillator");
        assert_eq!(diagnostic.delta_cycle_limit, 2);
        assert_eq!(
            diagnostic.delta_cycles, 2,
            "the second changing pass leaves neither of the two passes quiet"
        );
    }

    /// A settle's pass bound is the settle's alone: the kernel's limits,
    /// which bound one drain's delta cycles and which a checkpoint records
    /// and its restore compares, stay as configured.
    #[test]
    fn a_settle_bound_leaves_the_kernels_limits_as_configured() {
        let mut scheduler = XspiceEventScheduler::new();
        let configured = scheduler.inner.limits();
        scheduler
            .note_settle_pass(1.0e-9, true, 2)
            .expect("one pass is within the bound");
        assert_eq!(scheduler.inner.limits(), configured);
    }

    /// Every settle of one instant counts its own passes: a Newton iteration
    /// that settles the instant again starts from none.
    #[test]
    fn each_settle_of_an_instant_counts_its_own_passes() {
        let mut scheduler = XspiceEventScheduler::new();
        for _settle in 0..100 {
            for pass in 0..2 {
                scheduler
                    .note_settle_pass(1.0e-9, pass == 0, 3)
                    .expect("two changing passes and a quiet one are within the bound");
            }
        }
    }
}
