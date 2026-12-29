//! Timing checks (IEEE 1364-2005 section 15).
//!
//! Each check keeps the tick of its last reference and data events. A
//! round's events are taken in three passes, so two at one tick meet in one
//! order whatever order the round drained them in: each reference event
//! first checks the data's last event, then every event records its tick,
//! then each data event checks the reference's last event. OVI Verilog LRM
//! 1.0 B.9 has `$setup` and `$recovery` check before they record a
//! simultaneous event, and `$hold` after. Single-terminal checks keep the
//! transition order of their own clock within the round.
//!
//! With `rel` a data event's tick less its reference event's, a check of a
//! stability window is violated when:
//!
//! - `$setup`: `-limit < rel < 0`; `$hold`: `0 <= rel < limit`;
//! - `$removal`: `-limit < rel <= 0`; `$recovery`: `0 < rel < limit`;
//! - `$setuphold` and `$recrem`: `rel` falls in the union of their pair's
//!   windows. A negative limit narrows the window from its side, and the
//!   closed end lies where the delayed signals of section 15.8 meet.
//!
//! The other checks:
//!
//! - `$skew` is violated when `rel > limit`.
//! - `$timeskew` and `$fullskew` are violated when their timecheck event
//!   follows their timestamp event by more than the limit, reported when
//!   the limit elapses or, event-based, at the late event (section 15.3;
//!   see `skew_step`).
//! - `$period` is violated when a reference edge follows the last by less
//!   than the limit.
//! - `$width` is violated when the opposite edge follows the reference edge
//!   by more than the threshold and less than the limit.
//! - `$nochange` is violated when a data event falls strictly inside
//!   `(lead - start, trail + end)`, `lead` the reference edge and `trail`
//!   its opposite.
//!
//! Pending the IEEE text: `$removal`'s closed end is inferred by symmetry
//! (it complements `$recovery` as `$hold` complements `$setup`), and
//! `$nochange`'s open window is an interpretation.
//!
//! An event counts on its edges of the least significant bit the terminal
//! names, or on any change of the bits it names when it names no edge: the
//! whole signal, or a bit- or part-select's bits (A.7.5.3). It counts only while
//! its `&&&` condition holds (section 15.6).
//!
//! `$setuphold` and `$recrem` take a timestamp and a timecheck condition
//! (sections 15.2.3, 15.2.6 and 15.5.2). Of their pair of checks, the data
//! event is the timestamp event of `$setup` and `$removal` and the reference
//! event their timecheck event; `$hold` and `$recovery` take them the other
//! way round. Here that is: an event records its tick only while the
//! timestamp condition holds, and checks the other event's last tick only
//! while the timecheck condition does. Like `&&&`, each is read when the
//! event occurs.
//!
//! A violation writes a warning record and toggles the check's notifier
//! (section 15.5): `x` to 0, 0 to 1, 1 to 0, and `z` stays `z`.

use super::*;
use rspice_veriloga::canonical_ir::digital::{
    DigitalCheckCondition, DigitalCheckEvent, DigitalSourceLine, DigitalTimingCheckKind as Kind,
};
use rspice_veriloga::four_state::FourStateBit;
use serde::{Deserialize, Serialize};

/// One check, its limits in the plan's ticks.
#[derive(Debug, Clone)]
struct Check {
    kind: Kind,
    reference: DigitalCheckEvent,
    /// The data event: for `$width` the reference's opposite edge; `None`
    /// for `$period`.
    data: Option<DigitalCheckEvent>,
    /// `$nochange`'s reference's opposite edge, which ends its window.
    trailing: Option<DigitalCheckEvent>,
    /// The stability window of `$setup`, `$hold`, `$setuphold`,
    /// `$removal`, `$recovery` and `$recrem`.
    window: Option<Window>,
    limits: [i64; 2],
    /// `$setuphold`'s and `$recrem`'s timestamp and timecheck conditions.
    timestamp: Option<DigitalCheckCondition>,
    timecheck: Option<DigitalCheckCondition>,
    notifier: Option<DigitalSignalId>,
    /// `$timeskew`'s and `$fullskew`'s flags.
    event_based: bool,
    remain_active: bool,
    label: String,
    /// Where the check was written.
    origin: Option<DigitalSourceLine>,
}

impl Check {
    /// A `$timeskew` or `$fullskew` that reports when its limit elapses.
    fn timed(&self) -> bool {
        matches!(self.kind, Kind::TimeSkew | Kind::FullSkew) && !self.event_based
    }

    /// The tick at which an active timer-based skew check that `state`
    /// stamped is violated: the first at which the time since the stamp
    /// exceeds the limit its other event must meet.
    fn deadline(&self, state: &CheckState) -> Option<u64> {
        if !self.timed() || !state.active {
            return None;
        }
        let [after_reference, after_data] = self.limits;
        let (stamp, limit) = match (state.reference, state.data) {
            (Some(stamp), _) => (stamp, after_reference),
            (None, Some(stamp)) => (stamp, after_data),
            (None, None) => return None,
        };
        // A violation beyond the clock has no wakeup. Saturating here
        // would report one on the final tick even inside the valid window.
        stamp
            .checked_add(u64::try_from(limit).ok()?)?
            .checked_add(1)
    }
}

/// A stability window over `rel`, a data event's tick less its reference
/// event's: open on `(-before, after)`, and closed at `junction` when
/// `closed`.
#[derive(Debug, Clone, Copy)]
struct Window {
    before: i64,
    after: i64,
    junction: i64,
    closed: bool,
}

impl Window {
    /// The window of a check with `limits`, its delayed reference and data
    /// delayed by `delays`.
    fn of(kind: Kind, [first, second]: [i64; 2], [reference, data]: [i64; 2]) -> Option<Self> {
        // Which side of the pair closes the window at the junction: `$hold`
        // counts a simultaneous event, `$setup` does not; `$removal` counts
        // one, `$recovery` does not.
        let (before, after, after_closes) = match kind {
            Kind::Setup => (first, 0, true),
            Kind::Hold => (0, first, true),
            Kind::SetupHold => (first, second, true),
            Kind::Removal => (first, 0, false),
            Kind::Recovery => (0, first, false),
            Kind::RecRem => (second, first, false),
            _ => return None,
        };
        // Sections 15.5.1 and 15.8: the delayed signals' delays leave both
        // limits non-negative between them, and the two delayed events meet
        // at `junction`. A delay another check sharing the signal sets can
        // move it inside the window, which then is open at both ends.
        let junction = reference.saturating_sub(data);
        let closed = if after_closes {
            after.saturating_sub(junction) > 0
        } else {
            before.saturating_add(junction) > 0
        };
        Some(Self {
            before,
            after,
            junction,
            closed,
        })
    }

    fn holds(self, rel: i128) -> bool {
        (-i128::from(self.before) < rel && rel < i128::from(self.after))
            || (self.closed && rel == i128::from(self.junction))
    }
}

#[derive(Debug, Clone)]
struct CheckTables {
    checks: Vec<Check>,
    by_signal: BTreeMap<DigitalSignalId, Vec<usize>>,
    /// Condition expressions lowered to synthetic continuous drivers.
    expressions: BTreeMap<DigitalSignalId, DigitalProcessId>,
    /// The timer-based `$timeskew` and `$fullskew` checks, by index.
    timed: Vec<usize>,
}

/// One check's last event ticks, as the host image's `specify` section
/// stores them.
///
/// A `$timeskew` or `$fullskew` keeps only its timestamp event: in
/// `reference` or, a `$fullskew` whose data event came first, in `data`;
/// `active` while it waits for the other event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<u64>,
    /// `$nochange`'s last opposite reference edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trailing: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    active: bool,
}

/// The plan's timing checks and each one's last event ticks.
#[derive(Debug, Clone)]
pub(super) struct TimingChecks {
    tables: Arc<CheckTables>,
    states: Vec<CheckState>,
    /// Scratch for one round. Only conditions and their inputs have a slot
    /// for the transition which superseded their value at the sampled edge.
    earlier: BTreeMap<DigitalSignalId, Option<usize>>,
    events: Vec<(usize, Events)>,
}

/// A violation: the warning text, where its check was written and the
/// notifier to toggle.
pub(super) struct Violation {
    pub(super) message: String,
    pub(super) origin: Option<DigitalSourceLine>,
    pub(super) notifier: Option<DigitalSignalId>,
}

/// The passes over one round's events.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Reference events check the data's last event.
    Reference,
    /// Every event records its tick.
    Stamp,
    /// Data events check the reference's last event.
    Data,
}

/// Which of a check's events one transition is, and whether its timestamp
/// and timecheck conditions hold.
#[derive(Debug, Clone, Copy)]
struct Events {
    reference: bool,
    data: bool,
    trailing: bool,
    stamps: bool,
    checks: bool,
}

impl TimingChecks {
    pub(super) fn annotate(&mut self, changes: &super::sdf::Changes) {
        let table = Arc::make_mut(&mut self.tables);
        for (&index, &limits) in &changes.checks {
            let check = &mut table.checks[index];
            check.limits = limits;
            check.window = Window::of(check.kind, limits, [0, 0]);
        }
    }

    /// The plan's checks; `None` for a plan with none.
    pub(super) fn for_plan(plan: &CanonicalDigitalPlan) -> Option<Self> {
        if plan.delays.checks.is_empty() {
            return None;
        }
        let precision = plan.timing.precision_exponent;
        let mut earlier = BTreeMap::new();
        let mut tables = CheckTables {
            checks: Vec::with_capacity(plan.delays.checks.len()),
            by_signal: BTreeMap::new(),
            expressions: BTreeMap::new(),
            timed: Vec::new(),
        };
        for (index, check) in plan.delays.checks.iter().enumerate() {
            let scale = u32::try_from(i32::from(check.exponent) - i32::from(precision))
                .ok()
                .and_then(|finer| 10_i64.checked_pow(finer))
                .unwrap_or(i64::MAX);
            let opposite = |event: DigitalCheckEvent| DigitalCheckEvent {
                edges: event.edges.map(reversed),
                ..event
            };
            let data = match check.kind {
                Kind::Width => Some(opposite(check.reference)),
                Kind::Period => None,
                _ => check.data,
            };
            for condition in [
                check.reference.condition,
                data.and_then(|event| event.condition),
                check.timestamp_condition,
                check.timecheck_condition,
            ]
            .into_iter()
            .flatten()
            {
                earlier.insert(condition.signal, None);
            }
            for signal in
                std::iter::once(check.reference.signal).chain(data.map(|data| data.signal))
            {
                let entry = tables.by_signal.entry(signal).or_default();
                if entry.last() != Some(&index) {
                    entry.push(index);
                }
            }
            let limits = check.limits.map(|limit| limit.saturating_mul(scale));
            let delays = check.delays.map(|delay| delay.saturating_mul(scale));
            tables.checks.push(Check {
                kind: check.kind,
                reference: check.reference,
                data,
                trailing: (check.kind == Kind::NoChange).then(|| opposite(check.reference)),
                window: Window::of(check.kind, limits, delays),
                limits,
                timestamp: check.timestamp_condition,
                timecheck: check.timecheck_condition,
                notifier: check.notifier,
                event_based: check.event_based,
                remain_active: check.remain_active,
                label: check.label.clone(),
                origin: check.origin.clone(),
            });
            if tables.checks[index].timed() {
                tables.timed.push(index);
            }
        }
        let computed = |signal| plan.signals[usize::from(signal)].is_timing_condition_expression();
        if earlier.keys().copied().any(computed) {
            for driver in &plan.drivers {
                let signal = driver.id.signal;
                if !earlier.contains_key(&signal) || !computed(signal) {
                    continue;
                }
                tables.expressions.insert(signal, driver.process);
                if let Some(inputs) =
                    &plan.processes[usize::from(driver.process)].static_sensitivity
                {
                    for input in &inputs.terms {
                        earlier.insert(input.signal, None);
                    }
                }
            }
        }
        Some(Self {
            states: vec![CheckState::default(); tables.checks.len()],
            tables: Arc::new(tables),
            earlier,
            events: Vec::new(),
        })
    }

    /// The wakeup of a plan's timer-based `$timeskew` and `$fullskew`
    /// checks; `None` for a plan with none, which interns no wakeup.
    pub(super) fn timer_for_plan(
        plan: &CanonicalDigitalPlan,
        scheduler: &mut EventScheduler,
    ) -> Option<TargetId> {
        plan.delays
            .checks
            .iter()
            .any(|check| {
                matches!(check.kind, Kind::TimeSkew | Kind::FullSkew) && !check.event_based
            })
            .then(|| {
                scheduler.intern_target(EventTarget {
                    node_id: usize::MAX,
                    port_name: "timing check limits".to_string(),
                    driver_index: 0,
                    instance: "specify".to_string(),
                })
            })
    }

    /// The warnings a run starts with: each check whose negative limit the
    /// plan took as 0 (sections 15.5.1 and 15.8).
    pub(super) fn start_warnings(plan: &CanonicalDigitalPlan) -> Vec<String> {
        let mut warnings = Vec::new();
        for check in &plan.delays.checks {
            if check.limit_zeroed {
                warnings.push(format!(
                    "{}: its limits sum to no more than 0, so its negative limit is taken as 0 \
                     (IEEE 1364-2005 section 15.8)",
                    check.label
                ));
            }
            if check.limits_inconsistent {
                warnings.push(format!(
                    "{}: no delays of its delayed signals satisfy its limits and those of the \
                     checks sharing them, so the smallest negative limit among them is taken as \
                     0 (IEEE 1364-2005 section 15.5.1)",
                    check.label
                ));
            }
        }
        warnings
    }

    /// The store holds the final values. Walk backwards, undoing each write
    /// *after* taking its events so a condition on the clock sees the new
    /// level. All three passes then see the same sampled conditions.
    fn sample(
        &mut self,
        plan: &CanonicalDigitalPlan,
        store: &DigitalSignalStore,
        drained: &[SignalTransition],
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<(), DigitalRunError> {
        let replay = drained.len() > 1 && !self.earlier.is_empty();
        for (position, transition) in drained.iter().enumerate().rev() {
            if let Some(checks) = self.tables.by_signal.get(&transition.signal) {
                let mut sample = EdgeSample {
                    store,
                    drained,
                    earlier: &self.earlier,
                    plan,
                    expressions: &self.tables.expressions,
                    drive: None,
                    invalid: false,
                };
                for &index in checks.iter().rev() {
                    let check = &self.tables.checks[index];
                    let mut counts = |event: Option<DigitalCheckEvent>| match event {
                        Some(event) if changed(&event, transition) => {
                            sample.holds(event.condition, scratch)
                        }
                        _ => Ok(false),
                    };
                    let reference = counts(Some(check.reference))?;
                    let data = counts(check.data)?;
                    let trailing = counts(check.trailing)?;
                    if !reference && !data && !trailing {
                        continue;
                    }
                    let events = Events {
                        reference,
                        data,
                        trailing,
                        stamps: sample.holds(check.timestamp, scratch)?,
                        checks: sample.holds(check.timecheck, scratch)?,
                    };
                    self.events.push((index, events));
                }
            }
            if replay && let Some(slot) = self.earlier.get_mut(&transition.signal) {
                *slot = Some(position);
            }
        }
        if replay {
            for transition in drained {
                if let Some(slot) = self.earlier.get_mut(&transition.signal) {
                    *slot = None;
                }
            }
        }
        Ok(())
    }

    /// Take a round's transitions at `tick`, and return the violations they
    /// make, in check order within each pass.
    pub(super) fn note(
        &mut self,
        plan: &CanonicalDigitalPlan,
        store: &DigitalSignalStore,
        drained: &[SignalTransition],
        tick: u64,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<Vec<Violation>, DigitalRunError> {
        let precision = plan.timing.precision_exponent;
        // A timer due by now has elapsed before this round's events, so the
        // order the host takes the timer's wakeup and the round in does not
        // matter.
        let mut violations = self.expire(tick, precision);
        if let Err(error) = self.sample(plan, store, drained, scratch) {
            self.earlier.values_mut().for_each(|slot| *slot = None);
            self.events.clear();
            return Err(error);
        }
        // The `$fullskew` checks whose reference event this round was a
        // timecheck event, which therefore stamps nothing.
        let mut timechecked = BTreeSet::new();
        for pass in [Pass::Reference, Pass::Stamp, Pass::Data] {
            for &(index, events) in self.events.iter().rev() {
                let check = &self.tables.checks[index];
                let state = &mut self.states[index];
                let violated = if matches!(check.kind, Kind::TimeSkew | Kind::FullSkew) {
                    skew_step(check, state, events, tick, pass, &mut timechecked, index)
                } else {
                    step(check, state, events, tick, pass)
                };
                if violated {
                    violations.push(Violation {
                        message: format!(
                            "{} violated at {}",
                            check.label,
                            time_text(tick, precision)
                        ),
                        origin: check.origin.clone(),
                        notifier: check.notifier,
                    });
                }
            }
        }
        self.events.clear();
        Ok(violations)
    }

    /// Each check's last event ticks, in plan order.
    pub(super) fn image(&self) -> &[CheckState] {
        &self.states
    }

    /// Install the event ticks a host image's `specify` section names, one
    /// state per check.
    pub(super) fn restore(&mut self, states: &[CheckState], tick: u64) -> Result<(), String> {
        if states.len() != self.states.len() {
            return Err("host specify section names other than one state per timing check".into());
        }
        // Only a `$timeskew` or `$fullskew` is ever active, on one stamp.
        for (check, state) in self.tables.checks.iter().zip(states) {
            if [state.reference, state.data, state.trailing]
                .into_iter()
                .flatten()
                .any(|stamp| stamp > tick)
            {
                return Err("host specify section contains a future timing check event".into());
            }
            let skew = matches!(check.kind, Kind::TimeSkew | Kind::FullSkew);
            if (state.active && (!skew || state.reference.is_none() == state.data.is_none()))
                || (skew && state.reference.is_some() && state.data.is_some())
            {
                return Err("host specify section holds a skew state no check can reach".into());
            }
        }
        self.states.clone_from_slice(states);
        Ok(())
    }

    /// The earliest tick at which a timer-based `$timeskew` or `$fullskew`
    /// is violated, which the host keeps a wakeup at.
    pub(super) fn next_deadline(&self) -> Option<u64> {
        self.tables
            .timed
            .iter()
            .filter_map(|&index| self.tables.checks[index].deadline(&self.states[index]))
            .min()
    }

    /// The violations of every timer-based `$timeskew` and `$fullskew` whose
    /// limit has elapsed by `tick` without its timecheck event, each at the
    /// tick it was violated; each then goes dormant until its next timestamp
    /// event (IEEE 1364-2005 section 15.3).
    pub(super) fn expire(&mut self, tick: u64, precision: i8) -> Vec<Violation> {
        let mut violations = Vec::new();
        for &index in &self.tables.timed {
            let check = &self.tables.checks[index];
            let state = &mut self.states[index];
            let Some(deadline) = check.deadline(state).filter(|deadline| *deadline <= tick) else {
                continue;
            };
            state.active = false;
            violations.push(Violation {
                message: format!(
                    "{} violated at {}",
                    check.label,
                    time_text(deadline, precision)
                ),
                origin: check.origin.clone(),
                notifier: check.notifier,
            });
        }
        violations
    }
}

/// Read the operands as they stood at the edge. The synthetic wire's
/// scheduled update may be a delta later, so capture the expression's
/// drive locally without publishing a second write to the design.
struct EdgeSample<'a> {
    plan: &'a CanonicalDigitalPlan,
    expressions: &'a BTreeMap<DigitalSignalId, DigitalProcessId>,
    store: &'a DigitalSignalStore,
    drained: &'a [SignalTransition],
    earlier: &'a BTreeMap<DigitalSignalId, Option<usize>>,
    drive: Option<(DigitalSignalId, FourStateBit)>,
    invalid: bool,
}

impl EdgeSample<'_> {
    fn holds(
        &mut self,
        condition: Option<DigitalCheckCondition>,
        scratch: &mut DigitalEvaluatorScratch,
    ) -> Result<bool, DigitalRunError> {
        let Some(condition) = condition else {
            return Ok(true);
        };
        let signal = condition.signal;
        let level = if let Some(&process) = self.expressions.get(&signal) {
            self.store
                .evaluator()
                .sample_timing_driver(self.plan, process, self, scratch)
                .map_err(|error| evaluation_error("a timing check condition".into(), error))?;
            let Some((_, level)) = self
                .drive
                .take()
                .filter(|(net, _)| !self.invalid && *net == signal)
            else {
                return Err(DigitalRunError::Compile {
                    detail: "a timing check condition must be a pure expression".into(),
                });
            };
            level
        } else {
            self.value(signal)
                .map_or(FourStateBit::Unknown, |value| value.bit(0))
        };
        Ok(match level {
            FourStateBit::Zero => !condition.enabling,
            FourStateBit::One => condition.enabling,
            _ => condition.unknown_enables,
        })
    }

    fn previous(&self, signal: DigitalSignalId) -> Option<&TransitionValues> {
        let index = (*self.earlier.get(&signal)?)?;
        Some(&self.drained[index].values)
    }

    fn value(&self, signal: DigitalSignalId) -> Option<&FourStateValue> {
        match self.previous(signal) {
            Some(TransitionValues::FourState { previous, .. }) => Some(previous),
            _ => self.store.value(signal),
        }
    }
}

impl DigitalEnvironment for EdgeSample<'_> {
    fn read_signal(&self, signal: DigitalSignalId) -> Option<FourStateValue> {
        self.value(signal).cloned()
    }
    fn read_real_signal(&self, signal: DigitalSignalId) -> Option<f64> {
        match self.previous(signal) {
            Some(TransitionValues::Real { previous, .. }) => Some(*previous),
            _ => self.store.read_real_signal(signal),
        }
    }
    fn read_clock(&self) -> Option<rspice_veriloga::canonical_ir::DigitalClock> {
        self.store.read_clock()
    }
    fn read_analog_potential(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_potential(probe)
    }
    fn read_analog_flow(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_flow(probe)
    }
    fn read_analog_variable(&self, probe: DigitalAnalogProbeId) -> Option<f64> {
        self.store.read_analog_variable(probe)
    }
    fn drive_signal(&mut self, drive: DigitalDrive) {
        let level = (drive.driver.signal, drive.value.bit(0));
        self.invalid |= self.drive.replace(level).is_some();
    }
    fn write_signal(&mut self, _: DigitalSignalId, _: FourStateValue) {
        self.invalid = true;
    }
    fn write_real_signal(&mut self, _: DigitalSignalId, _: f64) {
        self.invalid = true;
    }
    fn drive_real_signal(&mut self, _: DigitalRealDrive) {
        self.invalid = true;
    }
    fn defer_update(&mut self, _: DigitalDeferredUpdate) {
        self.invalid = true;
    }
}

/// One `$timeskew` or `$fullskew` response to its events at `tick` in one
/// pass; whether it is violated (IEEE 1364-2005 section 15.3).
///
/// The timestamp event starts the check, which then waits, active, for its
/// timecheck event; the check is violated when the timecheck event follows
/// the timestamp event by more than the limit, so never by simultaneous
/// events. `$timeskew`'s reference event is its timestamp event and its
/// data event its timecheck event, under its one limit. `$fullskew` takes
/// either order: the first of the two is the timestamp event, and the data
/// event must follow the reference event within the first limit, the
/// reference event the data event within the second. A timestamp event
/// that comes again restarts the check.
///
/// By default the check is timer-based: the violation is reported as the
/// limit elapses ([`TimingChecks::expire`]), at the first tick past it, and
/// a timecheck event within the limit ends the check. With the event-based
/// flag the violation is reported at the late timecheck event, and the
/// check stays active through timecheck events within the limit; after a
/// violation it goes dormant until its next timestamp event unless the
/// remain-active flag is set.
///
/// The passes keep two events at one tick in one order: a `$fullskew`
/// reference event first checks a data timestamp, then events stamp, then
/// data events check a reference timestamp.
fn skew_step(
    check: &Check,
    state: &mut CheckState,
    events: Events,
    tick: u64,
    pass: Pass,
    timechecked: &mut BTreeSet<usize>,
    index: usize,
) -> bool {
    let full = check.kind == Kind::FullSkew;
    let [after_reference, after_data] = check.limits;
    let timecheck = |state: &mut CheckState, stamp: u64, limit: i64| {
        if i128::from(tick.saturating_sub(stamp)) > i128::from(limit) {
            state.active = check.event_based && check.remain_active;
            true
        } else {
            if !check.event_based {
                state.active = false;
            }
            false
        }
    };
    match pass {
        Pass::Reference if full && events.reference => {
            let Some(stamp) = state.data.filter(|_| state.active) else {
                return false;
            };
            timechecked.insert(index);
            timecheck(state, stamp, after_data)
        }
        Pass::Stamp => {
            if events.reference && !timechecked.contains(&index) {
                state.reference = Some(tick);
                state.data = None;
                state.active = true;
            }
            if full && events.data && !(state.active && state.reference.is_some()) {
                state.data = Some(tick);
                state.reference = None;
                state.active = true;
            }
            false
        }
        Pass::Data if events.data => {
            let Some(stamp) = state.reference.filter(|_| state.active) else {
                return false;
            };
            timecheck(state, stamp, after_reference)
        }
        Pass::Reference | Pass::Data => false,
    }
}

/// An edge mask's opposite: each transition in table 14-3's order (01, 10,
/// 0z, z1, 1z, z0, 0x, x1, 1x, x0, xz, zx) taken the other way, so
/// `posedge` becomes `negedge`.
fn reversed(edges: u16) -> u16 {
    const PARTNER: [u16; 12] = [1, 0, 5, 4, 3, 2, 9, 8, 7, 6, 11, 10];
    PARTNER
        .iter()
        .enumerate()
        .filter(|(index, _)| edges & (1 << index) != 0)
        .fold(0, |mask, (_, partner)| mask | (1 << partner))
}

/// Whether `transition` matches the terminal and edge of `event`.
fn changed(event: &DigitalCheckEvent, transition: &SignalTransition) -> bool {
    if event.signal != transition.signal {
        return false;
    }
    let TransitionValues::FourState { previous, next } = &transition.values else {
        return false;
    };
    // A.7.5.3: a select's event is a change of its bits, and an edge of the
    // least significant of them.
    let low = event.bits.map_or(0, |bits| bits.low);
    match (event.edges, event.bits) {
        (None, None) => previous != next,
        (None, Some(bits)) => (bits.low..bits.low.saturating_add(bits.width))
            .any(|bit| previous.bit(bit) != next.bit(bit)),
        (Some(edges), _) => {
            let (from, to) = (previous.bit(low), next.bit(low));
            from != to && edges & (1 << super::paths::transition_index(from, to)) != 0
        }
    }
}

/// One check's response to its events at `tick` in one pass; whether it is
/// violated.
fn step(check: &Check, state: &mut CheckState, events: Events, tick: u64, pass: Pass) -> bool {
    // A difference of two u64 ticks, in either direction, must stay
    // distinguishable from both endpoints of a signed timing limit.
    let since = |earlier: Option<u64>| earlier.map(|at| i128::from(tick.saturating_sub(at)));
    let [limit, second] = check.limits.map(i128::from);
    // A pulse can end and the next one start in a single activation. Check
    // and stamp each edge together before looking at the next transition.
    match check.kind {
        Kind::Period => {
            return pass == Pass::Reference
                && events.reference
                && since(state.reference.replace(tick)).is_some_and(|gap| gap < limit);
        }
        Kind::Width => {
            if pass != Pass::Data {
                return false;
            }
            if events.reference {
                state.reference = Some(tick);
            }
            if !events.data {
                return false;
            }
            // The specify checkpoint records the last opposite edge even
            // when no reference edge has opened a pulse yet.
            state.data = Some(tick);
            return since(state.reference.take())
                .is_some_and(|width| second < width && width < limit);
        }
        _ => {}
    }
    match pass {
        Pass::Reference if events.reference && events.checks => match check.kind {
            Kind::NoChange => since(state.data).is_some_and(|gap| gap < limit),
            _ => check
                .window
                .is_some_and(|window| since(state.data).is_some_and(|gap| window.holds(-gap))),
        },
        Pass::Stamp if events.stamps => {
            if events.reference {
                state.reference = Some(tick);
            }
            if events.data {
                state.data = Some(tick);
            }
            if events.trailing {
                state.trailing = Some(tick);
            }
            false
        }
        Pass::Data if events.data && events.checks => match check.kind {
            Kind::Skew => since(state.reference).is_some_and(|gap| gap > limit),
            Kind::NoChange => {
                let Some(lead) = state.reference else {
                    return false;
                };
                if state.trailing.is_none_or(|trail| trail < lead) {
                    since(Some(lead)).is_some_and(|gap| gap > -limit)
                } else {
                    since(state.trailing).is_some_and(|gap| gap < second)
                }
            }
            _ => check
                .window
                .is_some_and(|window| since(state.reference).is_some_and(|gap| window.holds(gap))),
        },
        Pass::Reference | Pass::Stamp | Pass::Data => false,
    }
}

/// `tick` in the largest SI unit that counts it whole: `25 ns`.
fn time_text(tick: u64, precision: i8) -> String {
    if tick == 0 {
        return "0 s".into();
    }
    for (exponent, unit) in [
        (0_i8, "s"),
        (-3, "ms"),
        (-6, "us"),
        (-9, "ns"),
        (-12, "ps"),
        (-15, "fs"),
    ] {
        let scale = 10_u64.saturating_pow(u32::from(exponent.abs_diff(precision)));
        if exponent < precision {
            // A 10- or 100-unit tick can outgrow u64 in the finer SI unit.
            return format!("{} {unit}", u128::from(tick) * u128::from(scale));
        }
        if tick.is_multiple_of(scale) {
            return format!("{} {unit}", tick / scale);
        }
    }
    format!("{tick} fs")
}
