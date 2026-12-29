//! Pending updates of delayed drivers and nets (IEEE 1364-2005 sections
//! 6.1.3 and 7.14).
//!
//! Each delayed driver and each delayed net has one pending slot: the value
//! due and the tick it is due at. The store holds a delayed value back
//! (`store/delays.rs`), and the inertial rule decides what becomes of it:
//!
//! - a value the same as the pending one keeps the pending update and its
//!   original due tick;
//! - any other cancels the pending update, and is scheduled at now plus its
//!   transition's delay when it differs from what the driver or net has now.
//!
//! So a pulse shorter than the delay never arrives. The slots share one
//! wakeup identity kept at the earliest due tick, so a cancelled update
//! simply stops being the next tick, and an analog stepper reading the next
//! tick never steps to it.
//!
//! A module path destination's change made while one is pending is a pulse
//! (IEEE 1364-2005 section 14.6) as wide as the time from the pending
//! update's due tick to the new one's:
//!
//! - narrower than the path's `PATHPULSE$` reject limit (by default its
//!   delay, so every pulse) it is rejected, as above;
//! - narrower than the error limit it shows `x`, from the leading edge's
//!   due tick or, `pulsestyle_ondetect`, from now, to the trailing edge's;
//! - otherwise both edges arrive;
//! - a trailing edge due before the leading one cancels both, or under
//!   `showcancelled` shows `x` from the trailing edge's due tick (or now)
//!   to the leading edge's, then takes the new value.
//!
//! So such a destination may hold several pending updates, in due order.

use super::super::store::DelayRequest;
use super::*;
use rspice_veriloga::four_state::FourStateBit;
use serde::{Deserialize, Serialize};

/// What a run leaves out of a design's `specify` blocks, before it starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Drops {
    /// The module paths (`.options hdl_path_delays=no`).
    pub(super) paths: bool,
    /// The timing checks, and the delays of their delayed signals
    /// (`.options hdl_timing_checks=no`).
    pub(super) checks: bool,
}

/// A pending slot's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum PendingOwner {
    Driver(rspice_veriloga::canonical_ir::digital::DigitalDriverId),
    Net(DigitalSignalId),
    /// One independently timed bit of a parallel module path.
    Bit(DigitalSignalId, u32),
}

impl PendingOwner {
    fn signal(self) -> DigitalSignalId {
        match self {
            Self::Driver(driver) => driver.signal,
            Self::Net(signal) | Self::Bit(signal, _) => signal,
        }
    }
}

/// The pending updates, by due tick and by owner, and the module paths that
/// choose a path destination's delay.
#[derive(Debug, Clone)]
pub(super) struct PendingDrives {
    pub(super) target: TargetId,
    due: BTreeMap<u64, BTreeSet<PendingOwner>>,
    /// Each owner's pending updates in due order, at most one per tick: one
    /// at most but for a module path destination's pulse.
    slots: BTreeMap<PendingOwner, VecDeque<(u64, FourStateValue)>>,
    /// `None` for a plan with no module path, or a run that leaves them out
    /// (`.options hdl_path_delays=no`).
    pub(super) paths: Option<super::paths::PathDelays>,
}

/// One pending update as the host image's `pending_drives` section stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingDriveImage {
    pub(super) due: u64,
    owner: PendingOwner,
    value: FourStateValue,
}

impl PendingDrives {
    /// Slots for a plan with a delayed driver or net; `None` for any other,
    /// which interns no wakeup.
    pub(super) fn for_plan(
        plan: &CanonicalDigitalPlan,
        scheduler: &mut EventScheduler,
    ) -> Option<Self> {
        (!plan.delays.is_empty()).then(|| Self {
            target: scheduler.intern_target(EventTarget {
                node_id: usize::MAX,
                port_name: "delayed drives".to_string(),
                driver_index: 0,
                instance: "delay".to_string(),
            }),
            due: BTreeMap::new(),
            slots: BTreeMap::new(),
            paths: super::paths::PathDelays::for_plan(plan, |_| true),
        })
    }

    /// The earliest pending update.
    pub(super) fn next(&self) -> Option<u64> {
        self.due.first_key_value().map(|(tick, _)| *tick)
    }

    /// Each owner has at most one update per tick. A path may have
    /// several pending edges, all sharing one scheduler wakeup.
    pub(super) fn update_counts(&self) -> impl Iterator<Item = usize> + '_ {
        self.due.values().map(BTreeSet::len)
    }

    /// The owner's last pending update.
    fn last(&self, owner: PendingOwner) -> Option<&(u64, FourStateValue)> {
        self.slots.get(&owner).and_then(VecDeque::back)
    }

    /// Queue an update after the owner's others, cancelling any due later
    /// than it; one due at the tick of the last replaces it.
    fn push(&mut self, due: u64, owner: PendingOwner, value: FourStateValue) {
        while self.last(owner).is_some_and(|(at, _)| *at > due) {
            self.pop(owner);
        }
        let queue = self.slots.entry(owner).or_insert_with(|| {
            // Most bit queues hold a single edge, even on wide buses.
            if matches!(owner, PendingOwner::Bit(..)) {
                VecDeque::with_capacity(1)
            } else {
                VecDeque::new()
            }
        });
        match queue.back_mut() {
            Some(last) if last.0 == due => last.1 = value,
            _ => {
                queue.push_back((due, value));
                self.due.entry(due).or_default().insert(owner);
            }
        }
    }

    /// Take back the owner's last pending update.
    fn pop(&mut self, owner: PendingOwner) -> Option<(u64, FourStateValue)> {
        let queue = self.slots.get_mut(&owner)?;
        let last = queue.pop_back()?;
        if queue.is_empty() {
            self.slots.remove(&owner);
        }
        self.unindex(last.0, owner);
        Some(last)
    }

    /// Pop an update after its due bucket has been removed.
    fn take_due(&mut self, owner: PendingOwner) -> FourStateValue {
        let queue = self.slots.get_mut(&owner).expect("indexed pending owner");
        let (_, value) = queue.pop_front().expect("indexed pending update");
        if queue.is_empty() {
            self.slots.remove(&owner);
        }
        value
    }

    fn cancel(&mut self, owner: PendingOwner) {
        for (due, _) in self.slots.remove(&owner).unwrap_or_default() {
            self.unindex(due, owner);
        }
    }

    fn unindex(&mut self, due: u64, owner: PendingOwner) {
        if let Some(bucket) = self.due.get_mut(&due) {
            bucket.remove(&owner);
            if bucket.is_empty() {
                self.due.remove(&due);
            }
        }
    }

    /// Schedule a module path destination's change to `value` at `tick`
    /// (sections 14.4 and 14.6), as the module documentation describes;
    /// `current` is what it has now. `Err` carries the source tick and
    /// path delay when the due tick exceeds the 64-bit range.
    fn schedule_path(
        &mut self,
        store: &mut DigitalSignalStore,
        (signal, value): (DigitalSignalId, FourStateValue),
        mut current: FourStateValue,
        tick: u64,
    ) -> Result<(), (u64, u64)> {
        let Some(mode) = self.paths.as_ref().map(|paths| paths.mode(signal)) else {
            return Ok(());
        };
        if mode.parallel {
            // A pending edge must still see a return to the published bit.
            // Collect zero-delay edges before exposing the destination.
            let mut changed = false;
            for bit in 0..value.width() {
                let (old, next) = (current.bit(bit), value.bit(bit));
                if old == next && !self.slots.contains_key(&PendingOwner::Bit(signal, bit)) {
                    continue;
                }
                if let Some(shown) = self.schedule_path_value(
                    store,
                    (signal, Some(bit)),
                    mode,
                    FourStateValue::splat(1, old),
                    FourStateValue::splat(1, next),
                    tick,
                )? {
                    current.set_bit(bit, shown.bit(0));
                    changed = true;
                }
            }
            if changed {
                store.apply_net_value(signal, current);
            }
        } else if let Some(shown) =
            self.schedule_path_value(store, (signal, None), mode, current, value, tick)?
        {
            store.apply_net_value(signal, shown);
        }
        Ok(())
    }

    /// Schedule one inertial queue and return any immediately visible value.
    fn schedule_path_value(
        &mut self,
        store: &DigitalSignalStore,
        (signal, bit): (DigitalSignalId, Option<u32>),
        style: super::paths::PathMode,
        current: FourStateValue,
        value: FourStateValue,
        tick: u64,
    ) -> Result<Option<FourStateValue>, (u64, u64)> {
        let owner = bit.map_or(PendingOwner::Net(signal), |bit| {
            PendingOwner::Bit(signal, bit)
        });
        let mut immediate = None;
        loop {
            let mut queue = self.slots.get(&owner).into_iter().flatten().rev();
            let lead = queue.next();
            let before = queue.next().map_or(&current, |(_, value)| value);
            let from = lead.map_or(before, |(_, value)| value);
            if *from == value {
                // The pending update, or what the destination has, stands.
                return Ok(immediate);
            }
            let Some(paths) = &self.paths else {
                return Ok(immediate);
            };
            let delay = paths.delay(store, signal, bit.unwrap_or(0), (from, &value), tick);
            // Section 14.4 counts from the source change. A distributed
            // delay may already have consumed the entire path delay.
            let due = delay
                .source_tick
                .checked_add(delay.ticks)
                .ok_or((delay.source_tick, delay.ticks))?
                .max(tick);
            let Some(&(lead_due, ref lead_value)) = lead else {
                if due == tick {
                    immediate = Some(value);
                } else {
                    self.push(due, owner, value);
                }
                return Ok(immediate);
            };
            let width = due.checked_sub(lead_due);
            match (width, delay.limits) {
                // Section 14.6.4.2: a trailing edge due first.
                (None, _) if style.show_cancelled => {
                    let shown = pulse_value(before, lead_value, store.is_two_state(signal));
                    // An on-event X due now belongs to this settle, even
                    // when a distributed delay consumed the path delay.
                    if style.on_detect || due == tick {
                        self.cancel(owner);
                        immediate = Some(shown);
                    } else {
                        self.pop(owner);
                        self.push(due, owner, shown);
                    }
                    self.push(lead_due, owner, value);
                    return Ok(immediate);
                }
                (Some(width), Some([reject, error])) if width >= reject => {
                    if width < error {
                        // Section 14.6.4.1: the pulse shows `x`.
                        let shown = pulse_value(before, lead_value, store.is_two_state(signal));
                        if style.on_detect {
                            self.cancel(owner);
                            immediate = Some(shown);
                        } else {
                            self.pop(owner);
                            self.push(lead_due, owner, shown);
                        }
                    }
                    self.push(due, owner, value);
                    return Ok(immediate);
                }
                // Rejected: the change is measured again from the value
                // before the leading edge.
                _ => {
                    self.pop(owner);
                }
            }
        }
    }

    /// The pending updates in due order, as the host image stores them.
    pub(super) fn image(&self) -> Vec<PendingDriveImage> {
        self.due
            .iter()
            .flat_map(|(due, owners)| {
                owners.iter().filter_map(move |owner| {
                    // push replaces coincident edges and removes later
                    // ones, so each queue has strictly increasing ticks.
                    let queue = self.slots.get(owner)?;
                    let index = queue.binary_search_by_key(due, |(at, _)| *at).ok()?;
                    Some(PendingDriveImage {
                        due: *due,
                        owner: *owner,
                        value: queue[index].1.clone(),
                    })
                })
            })
            .collect()
    }
}

/// A pulse shown as `x` (section 14.6) replaces each changed bit. This
/// synthetic value bypasses driver conversion, so apply the destination's
/// two-state conversion here, before queueing or publishing the pulse.
fn pulse_value(before: &FourStateValue, lead: &FourStateValue, two_state: bool) -> FourStateValue {
    let changed = if two_state {
        FourStateBit::Zero
    } else {
        FourStateBit::Unknown
    };
    if before.width() != lead.width() {
        return FourStateValue::splat(lead.width(), changed);
    }
    let mut shown = lead.clone();
    for bit in 0..lead.width() {
        if before.bit(bit) != lead.bit(bit) {
            shown.set_bit(bit, changed);
        }
    }
    shown
}

fn owner_of(request: &DelayRequest) -> (PendingOwner, &FourStateValue) {
    match request {
        DelayRequest::Drive { driver, value } => (PendingOwner::Driver(*driver), value),
        DelayRequest::Net { signal, value } => (PendingOwner::Net(*signal), value),
    }
}

impl DigitalHost {
    /// The net a pending update's owner drives, as a refusal names it.
    fn owner_name(&self, owner: PendingOwner) -> String {
        signal_name(&self.plan, owner.signal())
    }

    /// Run every module path destination undelayed (`.options
    /// hdl_path_delays=no`), before the design starts; a timing check's
    /// delayed signal keeps its delay.
    pub(crate) fn drop_path_delays(&mut self) {
        self.drops.paths = true;
        self.apply_drops();
    }

    /// Run no timing check (`.options hdl_timing_checks=no`), before the
    /// design starts: each delayed signal becomes an undelayed copy.
    pub(crate) fn drop_timing_checks(&mut self) {
        self.drops.checks = true;
        self.apply_drops();
    }

    /// Leave out what the host's drops name: the module paths of each kind
    /// they drop, with them the stage of every destination no path left
    /// reaches, and the timing checks.
    pub(super) fn apply_drops(&mut self) {
        let drops = self.drops;
        let keep = |path: &rspice_veriloga::canonical_ir::digital::DigitalModulePath| {
            if path.delayed_signal {
                !drops.checks
            } else {
                !drops.paths
            }
        };
        if let Some(pending) = &mut self.pending {
            pending.paths = super::paths::PathDelays::for_plan(&self.plan, keep);
        }
        let reached: BTreeSet<DigitalSignalId> = self
            .plan
            .delays
            .paths
            .iter()
            .filter(|path| keep(path))
            .map(|path| path.destination)
            .collect();
        self.store
            .drop_path_stages(|signal| !reached.contains(&signal));
        if drops.checks {
            self.checks = None;
        }
    }

    /// Note on each module path the changes of its source among `drained`,
    /// the round's transitions at `tick`.
    pub(super) fn note_path_changes(&mut self, drained: &[SignalTransition], tick: u64) {
        if let Some(paths) = self
            .pending
            .as_mut()
            .and_then(|pending| pending.paths.as_mut())
        {
            for transition in drained {
                paths.note_change(transition, tick);
            }
        }
    }

    /// Take the timing check events among `drained`, the round's
    /// transitions at `tick`: each violation writes a warning record and
    /// toggles its check's notifier (IEEE 1364-2005 section 15.5), which
    /// the next round takes as any change.
    pub(super) fn note_timing_checks(
        &mut self,
        drained: &[SignalTransition],
        tick: u64,
    ) -> Result<(), DigitalRunError> {
        let Some(checks) = &mut self.checks else {
            return Ok(());
        };
        let before = checks.next_deadline();
        let violations = checks.note(
            &self.plan,
            &self.store,
            drained,
            tick,
            &mut self.monitor_scratch,
        )?;
        self.report_violations(violations);
        self.rearm_check_timer(before)
    }

    /// Report the timer-based `$timeskew` and `$fullskew` checks whose
    /// limits have elapsed by `tick`; the wakeup that brought the host here
    /// was the earliest.
    pub(super) fn fire_check_timers(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        let Some(checks) = &mut self.checks else {
            return Ok(());
        };
        let before = checks.next_deadline();
        let violations = checks.expire(tick, self.plan.timing.precision_exponent);
        self.report_violations(violations);
        self.rearm_check_timer(before)
    }

    /// Each violation writes a warning record and toggles its check's
    /// notifier (IEEE 1364-2005 section 15.5).
    fn report_violations(&mut self, violations: Vec<super::checks::Violation>) {
        for violation in violations {
            let clock = DigitalEnvironment::read_clock(&self.store);
            self.effects
                .warn_at(clock, &violation.message, violation.origin.as_ref());
            if let Some(notifier) = violation.notifier {
                self.store.toggle_notifier(notifier);
            }
        }
    }

    /// Keep the one timing check wakeup at the earliest deadline.
    fn rearm_check_timer(&mut self, before: Option<u64>) -> Result<(), DigitalRunError> {
        let (Some(target), Some(checks)) = (self.check_timer, &self.checks) else {
            return Ok(());
        };
        let next = checks.next_deadline();
        if next == before {
            return Ok(());
        }
        self.scheduler.cancel_target(target);
        if let Some(next) = next {
            let at = self.instant_of(next);
            self.scheduler.schedule_id_at(
                at,
                SchedulerRegion::Active,
                target,
                EventValue::Digital(DigitalValue::default()),
            )?;
        }
        Ok(())
    }

    /// Apply an update once, bypassing its own delay stage. The declared
    /// driver type determines the payload and the resolution rule.
    fn publish_delayed(&mut self, request: DelayRequest) {
        if let DelayRequest::Drive { driver, ref value } = request
            && self.store.is_real(driver.signal)
        {
            let bits = value.to_u64().expect("real drive holds 64 known ABI bits");
            if self.store.apply_real_drive(DigitalRealDrive {
                driver,
                value: f64::from_bits(bits),
            }) {
                warn_real_contention(&self.plan, &self.store, &mut self.effects, driver.signal);
            }
        } else {
            apply(&mut self.store, request);
        }
    }

    /// Apply the inertial rule to every value the store held back at `tick`.
    pub(super) fn schedule_pending_drives(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        if !self.store.has_delay_requests() {
            return Ok(());
        }
        let requests = self.store.take_delay_requests();
        let Some(mut pending) = self.pending.take() else {
            return Ok(());
        };
        let before = pending.next();
        for request in requests {
            let (owner, value) = owner_of(&request);
            let current = self
                .store
                .delayed_current(&request)
                .unwrap_or_else(|| FourStateValue::splat(value.width(), FourStateBit::Unknown));
            if let DelayRequest::Net { signal, .. } = &request
                && pending.paths.is_some()
                && self.store.path_destination(*signal)
            {
                let target = (*signal, value.clone());
                if let Err((source, delay)) =
                    pending.schedule_path(&mut self.store, target, current, tick)
                {
                    return Err(DigitalRunError::DelayPastTimeRange {
                        what: format!("the path delay into {}", signal_name(&self.plan, *signal)),
                        tick: source,
                        delay,
                    });
                }
                continue;
            }
            let delays = self
                .store
                .transition_delays(&self.plan, &request)
                .map_err(|error| evaluation_error(self.owner_name(owner), error))?;
            if let Some((_, waiting)) = pending.last(owner)
                && self
                    .store
                    .transition_ticks(&request, waiting, value, delays)
                    .is_none()
            {
                continue;
            }
            pending.cancel(owner);
            match self
                .store
                .transition_ticks(&request, &current, value, delays)
            {
                None => {}
                Some(0) => self.publish_delayed(request),
                Some(delay) => {
                    let due = tick.checked_add(delay).ok_or_else(|| {
                        DigitalRunError::DelayPastTimeRange {
                            what: format!("the delayed drive of {}", self.owner_name(owner)),
                            tick,
                            delay,
                        }
                    })?;
                    pending.push(due, owner, value.clone());
                }
            }
        }
        self.pending = Some(pending);
        self.rearm_pending(before)
    }

    /// Apply every update due by `tick`; the wakeup that brought the host
    /// here was the earliest.
    pub(super) fn fire_pending_drives(&mut self, tick: u64) -> Result<(), DigitalRunError> {
        let Some(mut pending) = self.pending.take() else {
            return Ok(());
        };
        let before = pending.next();
        while let Some(entry) = pending.due.first_entry()
            && *entry.key() <= tick
        {
            let mut owners = entry.remove().into_iter().peekable();
            while let Some(owner) = owners.next() {
                let value = pending.take_due(owner);
                match owner {
                    PendingOwner::Driver(driver) => {
                        self.publish_delayed(DelayRequest::Drive { driver, value });
                    }
                    PendingOwner::Net(signal) => self.store.apply_net_value(signal, value),
                    PendingOwner::Bit(signal, bit) => {
                        // Bit owners sort by destination, then bit. Expose
                        // simultaneous changes as a single net transition.
                        let mut word = self
                            .store
                            .value(signal)
                            .expect("parallel destination")
                            .clone();
                        word.set_bit(bit, value.bit(0));
                        while let Some(&PendingOwner::Bit(next, bit)) = owners.peek()
                            && next == signal
                        {
                            owners.next();
                            word.set_bit(
                                bit,
                                pending.take_due(PendingOwner::Bit(signal, bit)).bit(0),
                            );
                        }
                        self.store.apply_net_value(signal, word);
                    }
                }
            }
        }
        self.pending = Some(pending);
        self.rearm_pending(before)
    }

    /// Keep the one wakeup at the earliest pending update.
    fn rearm_pending(&mut self, before: Option<u64>) -> Result<(), DigitalRunError> {
        let Some(pending) = &self.pending else {
            return Ok(());
        };
        let (target, next) = (pending.target, pending.next());
        if next == before {
            return Ok(());
        }
        self.scheduler.cancel_target(target);
        if let Some(next) = next {
            let at = self.instant_of(next);
            self.scheduler.schedule_id_at(
                at,
                SchedulerRegion::Active,
                target,
                EventValue::Digital(DigitalValue::default()),
            )?;
        }
        Ok(())
    }

    /// Install the updates a host image's `pending_drives` section names.
    /// Each must belong to a delayed driver or net, in due order, and only
    /// a module path destination may have more than one.
    pub(super) fn restore_pending_drives(
        &mut self,
        image: &[PendingDriveImage],
    ) -> Result<(), String> {
        if image.is_empty() {
            return Ok(());
        }
        let mut pending = self.pending.take().ok_or_else(|| {
            "host pending_drives section names updates the design has no delay for".to_string()
        })?;
        let mut previous = 0;
        for update in image {
            let signal = update.owner.signal();
            let Some(net) = self.plan.signal(signal) else {
                return Err("pending drive names a missing signal".into());
            };
            let queues = !matches!(update.owner, PendingOwner::Driver(_))
                && pending.paths.is_some()
                && self.store.path_destination(signal);
            let parallel = queues
                && pending
                    .paths
                    .as_ref()
                    .is_some_and(|paths| paths.mode(signal).parallel);
            let (delayed, width) = match update.owner {
                PendingOwner::Driver(driver) => (
                    self.store.delays_driver(driver),
                    self.store
                        .delayed_current(&DelayRequest::Drive {
                            driver,
                            value: update.value.clone(),
                        })
                        .map(|current| current.width()),
                ),
                PendingOwner::Net(signal) => (
                    !parallel && self.store.delays_net(signal),
                    self.store.value(signal).map(FourStateValue::width),
                ),
                PendingOwner::Bit(_, bit) => (parallel && bit < net.width, Some(1)),
            };
            if !net.valid_record_value(&update.value) {
                return Err("pending drive has an invalid record field".into());
            }
            if update.value.has_unknown() && self.store.is_two_state(signal) {
                return Err("pending two-state drive contains X or Z".into());
            }
            if !delayed
                || matches!(update.owner, PendingOwner::Driver(driver)
                    if self.store.is_real(driver.signal) && update.value.to_u64().is_none())
                || update.due < previous
                || pending
                    .last(update.owner)
                    .is_some_and(|(due, _)| !queues || *due >= update.due)
                || width != Some(update.value.width())
            {
                return Err("pending drive names an undelayed owner, twice or out of order".into());
            }
            pending.push(update.due, update.owner, update.value.clone());
            previous = update.due;
        }
        self.pending = Some(pending);
        Ok(())
    }
}

fn apply(store: &mut DigitalSignalStore, request: DelayRequest) {
    match request {
        DelayRequest::Drive { driver, value } => store.apply_drive(driver, value),
        DelayRequest::Net { signal, value } => store.apply_net_value(signal, value),
    }
}
