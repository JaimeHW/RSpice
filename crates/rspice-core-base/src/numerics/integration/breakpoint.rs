//! Breakpoint scheduling.
//!
//! Sources and switches introduce discontinuities that no integration order
//! can absorb. The manager holds the times where that happens and truncates
//! the proposed step to land on them, so the discontinuity falls between two
//! accepted points rather than inside one.

use crate::Value;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Bound::{Excluded, Unbounded};

/// Minimum timestep to use immediately after a breakpoint (for restart behavior)
const MIN_STEP_AFTER_BREAKPOINT: Value = 1e-12;

/// Fallback tolerance for detecting exact breakpoint landing.
///
/// Transient engine paths should prefer an ngspice-style tolerance derived
/// from `CKTminBreak`; this default keeps standalone manager use conservative.
const DEFAULT_BREAKPOINT_TOLERANCE: Value = 1e-15;

/// Xyce 7.10 `Util::BreakPoint::defaultTolerance_`.
#[doc(hidden)]
pub const XYCE_BREAKPOINT_TOLERANCE: Value = 1.0e-20;

/// Ngspice `dctran.c` factor for equalizing the last two pre-breakpoint steps.
const BREAKPOINT_EQUALIZATION_FACTOR: Value = 1.9;

/// Ngspice `dctran.c` scale for the first step after a breakpoint.
///
/// Ngspice limits that step to 10% of the smaller of the saved, uncut
/// pre-breakpoint proposal and the distance to the next breakpoint.
const NGSPICE_BREAKPOINT_RESTART_STEP_SCALE: Value = 0.1;

/// Accuracy guard for dynamic-charge implementations whose post-breakpoint
/// LTE path has not yet demonstrated stability at the native ngspice scale.
const CONSERVATIVE_BREAKPOINT_RESTART_STEP_SCALE: Value = 0.005;

/// Xyce 7.10 OneStep/Gear12 scale for the first step after a breakpoint.
///
/// This is deliberately distinct from TIMEINT `RESTARTSTEPSCALE=0.005`, which
/// bounds the initial step at the beginning of an analysis. The legacy Xyce
/// integrators restart after later breakpoints at 10% of the saved, uncut
/// proposal.
const XYCE_BREAKPOINT_RESTART_STEP_SCALE: Value = 0.1;

/// Whether `earlier` is the instant `later`, computed another way.
///
/// The transient solver cannot take an interval shorter than its hard minimum
/// step, `floor`, so two clocks less than one floor apart have no analog
/// instant between them: they are one instant computed twice. `.tran 1n 100n`
/// parses its stop time as `100 * 1e-9`, one ulp above the double a 10 ns
/// clock's tenth tick converts to; a pulse corner at `25n + 0.1n` and a line
/// arrival at `5.1n + 10n + 10n` are one ulp apart.
///
/// The rule every scheduler applies to such a pair is the same: whatever is
/// owed a timepoint at `earlier` is delivered at `later`. That keeps the
/// analog point at or after every event, which is all an event is owed, and
/// it never leaves the solver a sub-floor sliver to step. A floor that is not
/// a finite positive interval declares no resolution, and then only equal
/// clocks are one instant.
///
/// What a code model counts as the current instant is a wider window, since
/// the schedule also lands a step early: [`code_model_coincidence`].
#[doc(hidden)]
pub fn coincides_before(earlier: Value, later: Value, floor: Value) -> bool {
    floor.is_finite() && floor > 0.0 && earlier < later && later - earlier < floor
}

/// The window a code model compares its stored instants with before this
/// window had a source: the narrowest it ever is.
const CODE_MODEL_COINCIDENCE_FLOOR: Value = 1.0e-18;

/// How far ahead of the clock an instant a code model scheduled is still the
/// current instant.
///
/// A code model keeps the instants it owes an action — the next toggle of an
/// oscillator, the end of an output delay — and at each evaluation asks
/// whether the clock has reached one. The stepper does not always land on it.
/// A request within the merge tolerance after a breakpoint already scheduled
/// is absorbed into that breakpoint
/// ([`BreakpointManager::merge_tolerance`]), so the step lands up to that
/// tolerance *before* the instant; and an instant less than the solver's
/// hard minimum step, `floor`, after the clock cannot be stepped to at all
/// ([`coincides_before`]). A model that compares exactly reads either landing
/// as "not yet", asks again for an instant the schedule then drops, and acts
/// one step late. So an instant no further ahead of the clock than this window
/// is now, and is acted on now; whatever the action dates is dated from the
/// stored instant, not from the clock, so acting early by less than the window
/// leaves nothing late.
///
/// The `1e-18` lower bound is a compatibility floor, not physics: it is the
/// window every model used before. Wherever the floor and the merge tolerance
/// are both below it the window is exactly that, and every answer read from
/// it is unchanged. A term that is not a finite positive interval declares
/// nothing.
#[doc(hidden)]
pub fn code_model_coincidence(floor: Value, merge_tolerance: Value) -> Value {
    let interval = |term: Value| {
        if term.is_finite() && term > 0.0 {
            term
        } else {
            0.0
        }
    };
    CODE_MODEL_COINCIDENCE_FLOOR
        .max(interval(floor))
        .max(interval(merge_tolerance))
}

/// How many units in the last place of the clock its resolution spans: the
/// `zi_*` sample comparison's window (`rspice_veriloga::zfilter`), so a
/// sampled filter accepts every timepoint this resolution reconciles onto its
/// sample instant.
const CLOCK_RESOLUTION_ULPS: Value = 8.0;

/// The shortest interval the transient clock resolves at `time`.
///
/// A solver floor below this is not an interval at that clock: `time + floor`
/// rounds back to `time`, or onto a neighbour a different distance away, so a
/// step at the floor cannot advance the clock or does not end where its
/// coefficients were formed for. A floor fixed when the run starts — ngspice's
/// `1e-11 * TMAX` — reaches that point late in a run whose maximum step is
/// small against its stop time: `1e-17` at a 1 µs maximum is a third of an ulp
/// at 0.128 s. Two clocks computed two ways for one instant — `0.8m` parsed as
/// `0.8 * 1e-3` and the 25600th tick of a 31.25 ns clock — then differ by more
/// than that floor, are treated as distinct, and the one-ulp interval between
/// them is left to a step that cannot take it.
///
/// The transient stepper's hard minimum is therefore never below this at its
/// accepted clock. It is constant within a binade, so a run of floor landings
/// stays on one grid between powers of two.
#[doc(hidden)]
pub fn clock_resolution(time: Value) -> Value {
    let magnitude = time.abs();
    if magnitude < Value::MAX {
        CLOCK_RESOLUTION_ULPS * (magnitude.next_up() - magnitude)
    } else if magnitude == Value::MAX {
        // MAX shares its spacing with the rest of the final binade.
        CLOCK_RESOLUTION_ULPS * (Value::MAX - Value::MAX.next_down())
    } else {
        0.0
    }
}

/// Dialect-specific behavior for approaching and leaving breakpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakpointStepPolicy {
    /// Apply ngspice's 1.9-factor equalization before truncating to a corner.
    Ngspice,
    /// Match Xyce OneStep/Gear12: truncate directly to the stop time and
    /// restart at 10% of the saved pre-truncation proposal.
    Xyce,
}

#[derive(Debug, Clone, Copy)]
struct BreakpointTimeKey(Value);

impl PartialEq for BreakpointTimeKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.total_cmp(&other.0) == Ordering::Equal
    }
}

impl Eq for BreakpointTimeKey {}

impl PartialOrd for BreakpointTimeKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BreakpointTimeKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Breakpoint manager for handling discontinuities
///
/// Ensures the solver lands exactly on breakpoints and restarts according to
/// the selected simulator dialect's time-integration policy.
#[derive(Debug)]
pub struct BreakpointManager {
    /// Sorted list of breakpoint times
    breakpoints: Vec<Value>,
    /// Breakpoints added out of order, not yet merged into `breakpoints`.
    ///
    /// Several sources' corners arrive one source after another, so each
    /// later source's corners land between earlier ones, and a run adds
    /// arrivals just ahead of the clock; inserting each into the sorted table
    /// moved the rest of it, which made a schedule of a few million corners
    /// take hours. An add looks up its neighbours in both sets, so it keeps or
    /// drops a time exactly as an insert into one table would. Every query
    /// reads both sets, and they merge in one pass (`settle`) once this set is
    /// as large as the part of the table not yet passed, or before an
    /// operation that rewrites the table.
    pending: BTreeSet<BreakpointTimeKey>,
    /// Runtime XSPICE breakpoints/events for the next transient advance.
    ///
    /// Code-model event requests are re-issued from accepted model state. They
    /// should therefore replace the prior runtime schedule instead of
    /// accumulating with source/permanent breakpoints.
    runtime_breakpoints: BTreeSet<BreakpointTimeKey>,
    /// Index of next unprocessed breakpoint (for efficiency)
    current_index: usize,
    /// Flag indicating we just passed a breakpoint
    just_passed_breakpoint: bool,
    /// Timestep that was proposed before it was cut/equalized for a breakpoint.
    saved_delta_before_breakpoint: Option<Value>,
    /// Integrator-specific fraction of the saved pre-breakpoint proposal used
    /// to initialize the first post-breakpoint step.
    restart_step_scale: Value,
    /// Whether to equalize the final two steps before a breakpoint.
    equalize_pre_breakpoint_steps: bool,
    /// Xyce's breakpoint equality includes the exact tolerance boundary;
    /// ngspice-style scheduling preserves the established strict comparison.
    inclusive_tolerance: bool,
    /// Tolerance for merging and detecting breakpoint times.
    tolerance: Value,
    /// The solver's hard minimum step, once the stepper declares it
    /// ([`Self::set_step_floor`]).
    step_floor: Option<Value>,
    /// Whether that floor, rather than the merge tolerance, says how far
    /// ahead of a time a breakpoint is reached: ngspice's rule, not Xyce's
    /// ([`Self::set_step_floor`]).
    floor_reaches: bool,
    /// The runtime breakpoints that complete a zero-duration edge
    /// ([`Self::replace_edge_completions`]).
    edge_completions: BTreeSet<BreakpointTimeKey>,
    /// Every breakpoint the code models asked for at the last accepted point,
    /// those past the run's stop time included
    /// ([`Self::replace_model_requests`]).
    model_requests: Vec<Value>,
    /// Every temporary breakpoint the code models asked for at the last
    /// accepted point ([`Self::replace_model_landings`]).
    model_landings: Vec<Value>,
    /// The edge the stepper is crossing, from its landing to its completion.
    edge_crossing: Option<EdgeCrossing>,
    /// The permanent breakpoints a behavioral expression's own clock produced
    /// ([`Self::extend_expression_clocks`]).
    expression_clocks: BTreeSet<BreakpointTimeKey>,
    /// The permanent breakpoints that only sample a smooth formula
    /// ([`FormulaInstant::Sample`]).
    samples: BTreeSet<BreakpointTimeKey>,
    /// The runtime breakpoints that are landings only: instants the stepper
    /// lands on without restarting ([`Self::replace_landings`]).
    landings: BTreeSet<BreakpointTimeKey>,
}

/// What a formula does at an instant its own structure names.
///
/// The kind is known only where the instant is derived, from the operation
/// that names it. An instant several parts of a formula name is the greatest
/// of their kinds, so a corner of one part is a corner of the whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)]
pub enum FormulaInstant {
    /// A turning point or a zero of a smooth formula. The stepper lands on it
    /// so that no step passes over a cycle, and nothing restarts there: the
    /// formula and all its derivatives run on through it.
    Sample,
    /// An instant the formula, or a derivative of it, may step at.
    Corner,
}

/// An edge between its landing and its completion.
#[derive(Debug, Clone, Copy)]
struct EdgeCrossing {
    /// The completion breakpoint the crossing ends on.
    completion: Value,
    /// The proposal [`BreakpointManager::limit_step`] last cut to land on the
    /// completion: the restart the edge's landing proposed, or what the
    /// controller grew it to inside the realization.
    resume: Option<Value>,
}

/// The part of a [`BreakpointManager`]'s schedule that a checkpoint carries:
/// the zero-duration edge completions still ahead, ascending, and the edge
/// being crossed as `(completion, resume)`
/// ([`BreakpointManager::edge_completion_schedule`]).
#[derive(Debug, Clone, Default, PartialEq)]
#[doc(hidden)]
pub struct EdgeCompletionSchedule {
    pub completions: Vec<Value>,
    pub crossing: Option<(Value, Option<Value>)>,
}

impl Default for BreakpointManager {
    fn default() -> Self {
        Self::new()
    }
}

impl BreakpointManager {
    pub fn new() -> Self {
        Self::new_with_tolerance(DEFAULT_BREAKPOINT_TOLERANCE)
    }

    pub fn new_with_tolerance(tolerance: Value) -> Self {
        Self::new_with_tolerance_and_policy(tolerance, BreakpointStepPolicy::Ngspice)
    }

    pub fn new_with_tolerance_and_policy(tolerance: Value, policy: BreakpointStepPolicy) -> Self {
        let (restart_step_scale, equalize_pre_breakpoint_steps, inclusive_tolerance) = match policy
        {
            BreakpointStepPolicy::Ngspice => (NGSPICE_BREAKPOINT_RESTART_STEP_SCALE, true, false),
            BreakpointStepPolicy::Xyce => (XYCE_BREAKPOINT_RESTART_STEP_SCALE, false, true),
        };
        let floor_reaches = policy == BreakpointStepPolicy::Ngspice;
        Self {
            breakpoints: Vec::new(),
            pending: BTreeSet::new(),
            runtime_breakpoints: BTreeSet::new(),
            landings: BTreeSet::new(),
            current_index: 0,
            just_passed_breakpoint: false,
            saved_delta_before_breakpoint: None,
            restart_step_scale,
            equalize_pre_breakpoint_steps,
            inclusive_tolerance,
            tolerance: if tolerance.is_finite() && tolerance > 0.0 {
                tolerance
            } else {
                DEFAULT_BREAKPOINT_TOLERANCE
            },
            step_floor: None,
            floor_reaches,
            edge_completions: BTreeSet::new(),
            model_requests: Vec::new(),
            model_landings: Vec::new(),
            edge_crossing: None,
            expression_clocks: BTreeSet::new(),
            samples: BTreeSet::new(),
        }
    }

    /// The interval inside which two breakpoint times are merged into one:
    /// ngspice's `CKTminBreak`, Xyce's `defaultTolerance_`, or what the manager
    /// was built with. A runtime request this close after a scheduled
    /// breakpoint is absorbed into it, which is the early landing
    /// [`code_model_coincidence`] measures.
    #[doc(hidden)]
    pub fn merge_tolerance(&self) -> Value {
        self.tolerance
    }

    /// Reserve the same room for a native user-clock interval as a source gap.
    #[doc(hidden)]
    pub fn preserve_native_gap(&mut self, gap: Value) {
        if gap.is_finite() && gap > 0. {
            self.tolerance = self.tolerance.min(gap * 0.125);
        }
    }

    /// Declare the solver's hard minimum step, the shortest interval it can
    /// advance by.
    ///
    /// A breakpoint less than one floor after a time is reached at that time,
    /// because no step can end on it: [`Self::at_breakpoint`] and
    /// [`Self::snap_to_breakpoint`] find it, and [`Self::next_after`] skips
    /// it. One a floor or more ahead is a step target. Before this is set the
    /// merge tolerance plays both parts, and a time was taken to have reached
    /// a breakpoint up to ten floors ahead of it: a step that ended two floors
    /// short of a breakpoint was relabelled with the breakpoint's time,
    /// although it had been integrated only to its own end. ngspice's
    /// `dctran.c` takes a breakpoint as reached within `CKTdelmin` ahead and
    /// keeps `CKTminBreak` for merging breakpoints, as this does.
    ///
    /// A Xyce schedule keeps its merge tolerance for both parts. Xyce's
    /// floor, ten machine epsilons of the clock, is below the 1e-20 s
    /// tolerance for the first 4.5 us of a run, and below the rounding a
    /// clock gathers over many steps: a thousand 50 ps steps end 9.8e-22 s,
    /// nine floors, short of 50 ns. Taken as a step target, that remainder
    /// became a step of its own, the restart after it was no longer than that
    /// step, as Xyce's is, and the run crawled from the breakpoint at
    /// zeptosecond steps until its retries ran out.
    #[doc(hidden)]
    pub fn set_step_floor(&mut self, floor: Value) {
        if floor.is_finite() && floor > 0.0 {
            self.step_floor = Some(floor);
        }
    }

    /// How far ahead of a time a breakpoint counts as reached: the floor,
    /// never more than the merge tolerance, where the floor decides
    /// ([`Self::set_step_floor`]).
    fn reach(&self) -> Value {
        self.step_floor
            .filter(|_| self.floor_reaches)
            .map_or(self.tolerance, |floor| floor.min(self.tolerance))
    }

    /// Whether `breakpoint`, the neighbour a tolerance lookup found for
    /// `time`, is one `time` has reached: at or before it within the merge
    /// tolerance, as the lookup found it, or less than [`Self::reach`] ahead.
    fn reached(&self, time: Value, breakpoint: Value) -> bool {
        breakpoint <= time
            || Self::difference_within_tolerance(
                breakpoint - time,
                self.reach(),
                self.inclusive_tolerance,
            )
    }

    /// The earliest breakpoint not yet passed, infinite where none is left,
    /// when it lies further ahead of `time` than any comparison reaches.
    ///
    /// The schedule asks about the clock several times a step and most steps
    /// are far from every breakpoint. Here that takes the head of each set
    /// rather than a search of it: no breakpoint is then near `time`, and the
    /// head is the next one after it.
    #[inline]
    fn next_out_of_reach(&self, time: Value) -> Option<Value> {
        let head = |set: &BTreeSet<BreakpointTimeKey>| {
            if set.is_empty() {
                Value::INFINITY
            } else {
                set.first().map_or(Value::INFINITY, |first| first.0)
            }
        };
        let next = self
            .breakpoints
            .get(self.current_index)
            .copied()
            .unwrap_or(Value::INFINITY)
            .min(head(&self.pending))
            .min(head(&self.runtime_breakpoints));
        // The two comparisons round differently, and each is one a search
        // makes.
        (next - time > self.tolerance && next > time + self.tolerance).then_some(next)
    }

    /// The breakpoint `time` has reached, permanent before runtime.
    fn reached_breakpoint(&self, time: Value) -> Option<Value> {
        if self.next_out_of_reach(time).is_some() {
            return None;
        }
        self.permanent_breakpoint_within_tolerance(time)
            .filter(|breakpoint| self.reached(time, *breakpoint))
            .or_else(|| {
                self.runtime_breakpoint_within_tolerance(time)
                    .filter(|breakpoint| self.reached(time, *breakpoint))
            })
    }

    /// An empty schedule that merges and compares times as this one does.
    #[doc(hidden)]
    pub fn empty_like(&self) -> Self {
        Self {
            breakpoints: Vec::new(),
            pending: BTreeSet::new(),
            runtime_breakpoints: BTreeSet::new(),
            landings: BTreeSet::new(),
            current_index: 0,
            just_passed_breakpoint: false,
            saved_delta_before_breakpoint: None,
            restart_step_scale: self.restart_step_scale,
            equalize_pre_breakpoint_steps: self.equalize_pre_breakpoint_steps,
            inclusive_tolerance: self.inclusive_tolerance,
            tolerance: self.tolerance,
            step_floor: self.step_floor,
            floor_reaches: self.floor_reaches,
            edge_completions: BTreeSet::new(),
            model_requests: Vec::new(),
            model_landings: Vec::new(),
            edge_crossing: None,
            expression_clocks: BTreeSet::new(),
            samples: BTreeSet::new(),
        }
    }

    /// Retain the established small restart for device families whose dynamic
    /// charge integration still needs the extra breakpoint warmup resolution.
    #[doc(hidden)]
    pub fn use_conservative_restart_step(&mut self) {
        self.restart_step_scale = self
            .restart_step_scale
            .min(CONSERVATIVE_BREAKPOINT_RESTART_STEP_SCALE);
    }

    /// Add a breakpoint time (deduplicates automatically)
    pub fn add(&mut self, time: Value) -> bool {
        self.restart_at_samples_near(time);
        // A time near one already passed is that breakpoint, as an insert
        // into the whole table found it.
        if !time.is_finite() || self.neighbour_within_tolerance(time, 0).is_some() {
            return false;
        }
        self.insert_distinct(time);
        true
    }

    /// Keep distinct independent-source clocks on the native schedule.
    /// A long quiet run can make a tolerance scaled from its maximum step
    /// wider than a whole pulse. Leave room inside each resolvable gap
    /// for a restart or an equalized step. Even if the two clocks are
    /// distinct, snapping their midpoint to the second one would lose
    /// half the interval. A true return asks the caller to finish with
    /// [`Self::coalesce_native_source_clocks`] after all sources arrive.
    #[doc(hidden)]
    pub fn add_native_source_clock(&mut self, time: Value, stop: Value) -> bool {
        if !time.is_finite() || time < 0.0 || time > stop {
            return false;
        }
        self.restart_at_samples_near(time);
        let [prior, next] = self.neighbours(time, 0);
        let mut tolerance = self.tolerance;
        let mut adjacent = false;
        for (clock, boundary) in [(prior, 0.0), (next, stop)] {
            let other = clock.unwrap_or(boundary);
            let gap = (time - other).abs();
            // The step starts on the earlier clock. Its spacing can be
            // half the later spacing when a gap crosses a power of two.
            if gap < clock_resolution(time.min(other)) {
                if gap == 0.0 && clock.is_some() {
                    return false;
                }
                adjacent |= gap > 0.0 && time.min(other) > 0.0;
            } else {
                tolerance = tolerance.min(gap * 0.125);
            }
        }
        self.tolerance = tolerance;
        self.insert_distinct(time);
        adjacent
    }

    /// Fold each sub-floor source corner onto the latest clock that
    /// serves it. Work backwards so a pair one floor apart survives even
    /// when a third clock is close to both. The result bounds the range
    /// whose owners need their original clocks for incoming limits.
    #[doc(hidden)]
    pub fn coalesce_native_source_clocks(
        &mut self,
        stop: Value,
        initial_tolerance: Value,
    ) -> Option<(Value, Value)> {
        self.settle();
        // A clock eliminated below may have briefly narrowed the
        // tolerance, depending on the source enumeration order.
        let mut tolerance = initial_tolerance;
        let from = self.current_index;
        let mut write = self.breakpoints.len();
        let mut landing = stop;
        let mut first = stop;
        let mut last: Value = 0.0;
        for i in (from..write).rev() {
            let time = self.breakpoints[i];
            if time > 0.0 && coincides_before(time, landing, clock_resolution(time)) {
                first = time;
                last = last.max(landing);
                if write == self.breakpoints.len() {
                    // The stop is added later in an ordinary run. Here it
                    // is already the representative of the latest source.
                    write -= 1;
                    self.breakpoints[write] = stop;
                }
            } else {
                if landing > time && (time > 0.0 || landing >= clock_resolution(0.0)) {
                    tolerance = tolerance.min((landing - time) * 0.125);
                }
                landing = time;
                write -= 1;
                self.breakpoints[write] = time;
            }
        }
        if landing >= clock_resolution(0.0) {
            tolerance = tolerance.min(landing * 0.125);
        }
        self.tolerance = tolerance;
        self.breakpoints.drain(from..write);
        (first < last).then_some((first, last))
    }

    fn insert_distinct(&mut self, time: Value) {
        if self.pending.is_empty()
            && self
                .breakpoints
                .last()
                .is_none_or(|last| last.total_cmp(&time).is_lt())
        {
            self.breakpoints.push(time);
            return;
        }
        self.pending.insert(BreakpointTimeKey(time));
        if self.pending.len() >= self.breakpoints.len().saturating_sub(self.current_index) {
            self.settle();
        }
    }

    /// Merge the pending adds into the part of the sorted table not yet
    /// passed.
    ///
    /// The two sets hold no pair within the merge tolerance of each other, so
    /// this is a plain merge. The stepper steps past pending entries as it
    /// passes table entries, so the processed prefix keeps its index.
    fn settle(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        let table = self.breakpoints.split_off(self.current_index);
        let mut merged = std::mem::take(&mut self.breakpoints);
        merged.reserve(table.len() + pending.len());
        let mut table = table.into_iter().peekable();
        for BreakpointTimeKey(time) in pending {
            while let Some(earlier) = table.next_if(|existing| existing.total_cmp(&time).is_lt()) {
                merged.push(earlier);
            }
            merged.push(time);
        }
        merged.extend(table);
        self.breakpoints = merged;
    }

    /// The not-yet-passed permanent breakpoint nearest `time` from below,
    /// or else from above, that lies within the merge tolerance of it.
    fn permanent_neighbour_within_tolerance(&self, time: Value) -> Option<Value> {
        self.neighbour_within_tolerance(time, self.current_index)
    }

    /// The permanent breakpoint from table index `from` on, or pending,
    /// nearest `time` from below, or else from above, that lies within the
    /// merge tolerance of it.
    ///
    /// These are the two neighbours `time` would have in the merged table,
    /// and they are checked in that order, as a lookup in the table is.
    fn neighbour_within_tolerance(&self, time: Value, from: usize) -> Option<Value> {
        self.neighbours(time, from)
            .into_iter()
            .flatten()
            .find(|neighbour| {
                Self::difference_within_tolerance(
                    (time - neighbour).abs(),
                    self.tolerance,
                    self.inclusive_tolerance,
                )
            })
    }

    fn neighbours(&self, time: Value, from: usize) -> [Option<Value>; 2] {
        let remaining = self.breakpoints.get(from..).unwrap_or(&[]);
        // Consecutive source clocks usually append or repeat a shared seam.
        if self.pending.is_empty()
            && let Some((&last, prior)) = remaining.split_last()
        {
            match last.total_cmp(&time) {
                Ordering::Less => return [Some(last), None],
                Ordering::Equal => return [prior.last().copied(), Some(last)],
                Ordering::Greater => {}
            }
        }
        let position = Self::sorted_insert_position(remaining, time);
        let key = BreakpointTimeKey(time);
        let below = [
            position
                .checked_sub(1)
                .and_then(|index| remaining.get(index))
                .copied(),
            self.pending.range(..key).next_back().map(|key| key.0),
        ]
        .into_iter()
        .flatten()
        .max_by(Value::total_cmp);
        let above = [
            remaining.get(position).copied(),
            self.pending.range(key..).next().map(|key| key.0),
        ]
        .into_iter()
        .flatten()
        .min_by(Value::total_cmp);
        [below, above]
    }

    /// Deliver every permanent breakpoint less than one `floor` before `stop`
    /// at `stop` itself ([`coincides_before`]).
    ///
    /// Two breakpoints inside the merge tolerance keep the one the schedule
    /// had first, and a run's stop time is added after its sources' corners.
    /// A corner computed one ulp before the stop time — a PWL knot at `30u`,
    /// read as `30 * 1e-6`, under a `3e-5` stop — therefore replaced the stop
    /// time: the run landed on the corner and was left a one-ulp interval to
    /// the stop time, a step no floor admits. The stop time is the instant the
    /// run ends on, so it is the one kept. A corner one floor or more before it
    /// keeps its own instant.
    #[doc(hidden)]
    pub fn reconcile_onto_stop(&mut self, stop: Value, floor: Value) {
        self.settle();
        let pending = self.current_index.min(self.breakpoints.len());
        let mut ahead = self.breakpoints.split_off(pending);
        let before = ahead.len();
        ahead.retain(|&time| !coincides_before(time, stop, floor));
        if ahead.len() != before {
            let position = Self::sorted_insert_position(&ahead, stop);
            if ahead.get(position) != Some(&stop) {
                ahead.insert(position, stop);
            }
        }
        self.breakpoints.append(&mut ahead);
    }

    /// Merge a sorted or unsorted permanent schedule in linear time after one
    /// canonical sort. Non-finite values are ignored and points within the
    /// manager tolerance are coalesced exactly as repeated [`Self::add`]
    /// calls would be, without their quadratic insertion cost.
    pub fn extend<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        let times = times.into_iter().collect::<Vec<_>>();
        for &time in &times {
            self.restart_at_samples_near(time);
        }
        self.merge(times);
    }

    /// Merge `times` into the permanent schedule ([`Self::extend`]), leaving
    /// what each breakpoint of it is alone.
    fn merge(&mut self, times: Vec<Value>) {
        self.settle();
        let processed_through = self
            .current_index
            .checked_sub(1)
            .and_then(|index| self.breakpoints.get(index))
            .copied();
        let mut incoming = times
            .into_iter()
            .filter(|time| time.is_finite())
            .collect::<Vec<_>>();
        if incoming.is_empty() {
            return;
        }
        incoming.sort_by(Value::total_cmp);

        let mut merged = Vec::with_capacity(self.breakpoints.len().saturating_add(incoming.len()));
        let mut existing_index = 0usize;
        let mut incoming_index = 0usize;
        while existing_index < self.breakpoints.len() || incoming_index < incoming.len() {
            let value = match (
                self.breakpoints.get(existing_index).copied(),
                incoming.get(incoming_index).copied(),
            ) {
                (Some(existing), Some(candidate))
                    if Self::difference_within_tolerance(
                        (existing - candidate).abs(),
                        self.tolerance,
                        self.inclusive_tolerance,
                    ) =>
                {
                    // Repeated `add` calls retain an established breakpoint
                    // when a new point falls inside its tolerance window.
                    existing_index += 1;
                    incoming_index += 1;
                    existing
                }
                (Some(existing), Some(candidate)) if existing.total_cmp(&candidate).is_le() => {
                    existing_index += 1;
                    existing
                }
                (Some(_), Some(candidate)) => {
                    incoming_index += 1;
                    candidate
                }
                (Some(existing), None) => {
                    existing_index += 1;
                    existing
                }
                (None, Some(candidate)) => {
                    incoming_index += 1;
                    candidate
                }
                (None, None) => break,
            };
            if merged.last().is_none_or(|last: &Value| {
                !Self::difference_within_tolerance(
                    (value - *last).abs(),
                    self.tolerance,
                    self.inclusive_tolerance,
                )
            }) {
                merged.push(value);
            }
        }
        self.breakpoints = merged;
        self.current_index = processed_through.map_or(0, |time| {
            self.breakpoints
                .partition_point(|breakpoint| *breakpoint <= time + self.tolerance)
        });
    }

    /// Replace the dynamic runtime breakpoint schedule.
    ///
    /// XSPICE runtime requests mirror ngspice's event/temp-breakpoint machinery:
    /// they are valid for the next accepted model state, not permanent source
    /// breakpoints. Keeping them separate prevents stale predicted event times
    /// from forcing later transient steps.
    pub fn replace_runtime_breakpoints<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        self.runtime_breakpoints.clear();
        self.landings.clear();
        for time in times {
            if !time.is_finite() || time < 0.0 {
                continue;
            }
            self.add_runtime_restart(time);
        }
    }

    /// Schedule the restart a model asks for at `time`, unless a permanent
    /// breakpoint within the merge tolerance already restarts there. A sample
    /// of a formula does not: the request takes that instant as its own.
    fn add_runtime_restart(&mut self, time: Value) {
        let time = match self.permanent_neighbour_within_tolerance(time) {
            Some(permanent) if self.is_sample(permanent) => permanent,
            Some(_) => return,
            None => time,
        };
        Self::insert_runtime_unique(
            &mut self.runtime_breakpoints,
            time,
            self.tolerance,
            self.inclusive_tolerance,
        );
    }

    /// Add the instants the stepper lands on without restarting, after the
    /// runtime schedule ([`Self::replace_runtime_breakpoints`]) is in place.
    ///
    /// A landing is an instant something must be evaluated at that is no
    /// discontinuity of the analog solution: an event whose readers drive no
    /// analog output. The step is cut to land on it as on any breakpoint, and
    /// the step after it is the controller's, not a restart: no order or
    /// history reset, no tenth of the interrupted step. This is ngspice's
    /// temporary breakpoint (`cm_analog_set_temp_bkpt`; dctran.c:550-560 cuts
    /// the step to it and leaves its size to truncation), where a permanent
    /// one (`cm_analog_set_perm_bkpt`) also takes a tenth of the step
    /// (dctran.c:487-506). Ngspice drops to first order after either
    /// (dctran.c:481-483), since an XSPICE output may step at a temporary
    /// breakpoint; nothing steps at a landing, so the order is kept. An
    /// instant that is also a permanent or restarting runtime breakpoint is
    /// that breakpoint.
    pub fn replace_landings<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        self.landings.clear();
        for time in times {
            if !time.is_finite()
                || time < 0.0
                || self.permanent_breakpoint_within_tolerance(time).is_some()
                || self.runtime_breakpoint_within_tolerance(time).is_some()
            {
                continue;
            }
            Self::insert_runtime_unique(
                &mut self.runtime_breakpoints,
                time,
                self.tolerance,
                self.inclusive_tolerance,
            );
            Self::insert_runtime_unique(
                &mut self.landings,
                time,
                self.tolerance,
                self.inclusive_tolerance,
            );
        }
    }

    /// Whether `time` is a landing only: a model's
    /// ([`Self::replace_landings`]), or a sample of a formula
    /// ([`FormulaInstant::Sample`]) no model asked a restart at.
    pub fn lands_without_restart(&self, time: Value) -> bool {
        if !time.is_finite() {
            return false;
        }
        match self.permanent_breakpoint_within_tolerance(time) {
            Some(permanent) => {
                self.is_sample(permanent)
                    && self
                        .runtime_breakpoint_within_tolerance(permanent)
                        .is_none()
            }
            None => self.holds(&self.landings, time),
        }
    }

    /// Leave the landing at `time` behind without restarting: it is solved,
    /// and the step cut to reach it is not remembered as one a breakpoint
    /// interrupted.
    ///
    /// Returns the step to leave a formula's sample with, as short as a
    /// restart's ([`Self::mark_breakpoint_solved`]). A narrow feature may
    /// start at a sample, the far side of a pulse's peak, and no error term
    /// has seen it yet. A model's landing gives none: nothing analog happens
    /// there, and the stepper goes on with the step the landing cut.
    pub fn mark_landing_solved(&mut self, time: Value) -> Option<Value> {
        self.remove_runtime_through(time);
        let approach = self.saved_delta_before_breakpoint.take();
        self.permanent_breakpoint_within_tolerance(time)?;
        self.pass_through(time);
        let gap = self.next_after(time).map(|next| next - time);
        approach
            .into_iter()
            .chain(gap)
            .reduce(Value::min)
            .map(|interval| self.restart_step_scale * interval)
    }

    /// Replace the set of runtime breakpoints that complete a zero-duration
    /// edge.
    ///
    /// An edge with no transition time is a step at its own instant, realized
    /// over the shortest transition its model admits and completed at a
    /// breakpoint just after it. The edge is the discontinuity; its completion
    /// is a sliver of that discontinuity's realization, not a second one. So
    /// the stepper restarts once, at the edge, and the completion only cuts
    /// that restart:
    ///
    /// * the restart after the edge's landing is measured past the completion,
    ///   as if the edge were a lone step, and is then cut to land on the
    ///   completion like any proposal that overshoots a breakpoint — where it
    ///   is longer than the realization, the stepper crosses it in one step;
    /// * the step after the completion is the restart that cut interrupted
    ///   ([`Self::edge_completion_resume`]), not a tenth of the realization's
    ///   width. A tenth of a picosecond, doubled one accepted point at a time
    ///   back to the step the edge interrupted, is fourteen points per edge
    ///   that no error term asked for.
    ///
    /// Each time is also a runtime breakpoint
    /// ([`Self::replace_runtime_breakpoints`]); this only says which ones end
    /// an edge.
    #[doc(hidden)]
    pub fn replace_edge_completions<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        self.edge_completions.clear();
        self.edge_completions.extend(
            times
                .into_iter()
                .filter(|time| time.is_finite() && *time >= 0.0)
                .map(BreakpointTimeKey),
        );
    }

    /// Whether `time` is the instant `other` names, to the breakpoint
    /// tolerance.
    fn coincides(&self, time: Value, other: Value) -> bool {
        Self::difference_within_tolerance(
            (time - other).abs(),
            self.tolerance,
            self.inclusive_tolerance,
        )
    }

    /// Whether `set` holds the instant `time` names, to the breakpoint
    /// tolerance.
    fn holds(&self, set: &BTreeSet<BreakpointTimeKey>, time: Value) -> bool {
        self.held(set, time).is_some()
    }

    /// The instant of `set` that `time` names, to the breakpoint tolerance.
    fn held(&self, set: &BTreeSet<BreakpointTimeKey>, time: Value) -> Option<Value> {
        let key = BreakpointTimeKey(time);
        set.range(..=key)
            .next_back()
            .into_iter()
            .chain(set.range((Excluded(key), Unbounded)).next())
            .map(|held| held.0)
            .find(|held| self.coincides(time, *held))
    }

    fn is_edge_completion(&self, time: Value) -> bool {
        self.holds(&self.edge_completions, time)
    }

    /// Add the permanent breakpoints a behavioral expression's own clock
    /// produced — a B-source or capacitor expression of `time`, a switch's
    /// control expression — and remember them as such.
    ///
    /// The expression evaluator publishes some of these at their right limit:
    /// `pwl()` at a last knot that repeats its time, a `pulse()` edge with no
    /// transition time, a switch control compared with `>=`. The point a step
    /// lands on then already holds the change, so the transient stepper
    /// solves the step that lands on any corner of the clock at order one; the
    /// clock does not say which of them step and which only turn. Its samples
    /// ([`FormulaInstant::Sample`]) are samples here too.
    #[doc(hidden)]
    pub fn extend_expression_clocks(&mut self, clocks: &mut Self) {
        let instants = clocks
            .times()
            .to_vec()
            .into_iter()
            .map(|time| (time, clocks.formula_instant(time)))
            .collect::<Vec<_>>();
        self.expression_clocks.extend(
            instants
                .iter()
                .filter(|(_, instant)| *instant == FormulaInstant::Corner)
                .map(|(time, _)| BreakpointTimeKey(*time)),
        );
        self.extend_formula_instants(instants);
    }

    /// Merge the instants a formula names into the permanent schedule, each
    /// as what the formula does there.
    ///
    /// A sample within the merge tolerance of any other breakpoint is that
    /// breakpoint, whichever comes first ([`Self::restart_at_samples_near`]).
    #[doc(hidden)]
    pub fn extend_formula_instants<I>(&mut self, instants: I)
    where
        I: IntoIterator<Item = (Value, FormulaInstant)>,
    {
        let mut samples = Vec::new();
        let mut corners = Vec::new();
        for (time, instant) in instants {
            match instant {
                FormulaInstant::Sample => samples.push(time),
                FormulaInstant::Corner => corners.push(time),
            }
        }
        self.extend(corners);
        samples
            .retain(|&time| time.is_finite() && self.neighbour_within_tolerance(time, 0).is_none());
        samples.sort_by(Value::total_cmp);
        samples.dedup_by(|later, earlier| self.coincides(*later, *earlier));
        self.samples
            .extend(samples.iter().copied().map(BreakpointTimeKey));
        self.merge(samples);
    }

    /// What the permanent breakpoint at exactly `time` is.
    #[doc(hidden)]
    pub fn formula_instant(&self, time: Value) -> FormulaInstant {
        if self.is_sample(time) {
            FormulaInstant::Sample
        } else {
            FormulaInstant::Corner
        }
    }

    /// Whether the permanent breakpoint at exactly `time` only samples a
    /// formula.
    fn is_sample(&self, time: Value) -> bool {
        self.samples.contains(&BreakpointTimeKey(time))
    }

    /// Take every sample within the merge tolerance of `time`, a breakpoint
    /// that restarts, as that breakpoint.
    fn restart_at_samples_near(&mut self, time: Value) {
        while let Some(sample) = self.held(&self.samples, time) {
            self.samples.remove(&BreakpointTimeKey(sample));
        }
    }

    /// Restart at every sample of a formula as at its corners, as Xyce does
    /// at each breakpoint.
    #[doc(hidden)]
    pub fn restart_at_samples(&mut self) {
        self.samples.clear();
    }

    /// Whether `time` is a behavioral expression's own clock
    /// ([`Self::extend_expression_clocks`]).
    #[doc(hidden)]
    pub fn is_expression_clock(&self, time: Value) -> bool {
        self.holds(&self.expression_clocks, time)
    }

    /// The step the stepper resumes with after landing on a zero-duration
    /// edge's completion at `time`: the restart the edge's landing proposed,
    /// which the completion cut.
    ///
    /// The width the stepper lands on the completion with is the edge's
    /// realization, which no error term chose, so neither the restart after it
    /// nor any growth ceiling the caller derives from that width may measure
    /// from it.
    #[doc(hidden)]
    pub fn edge_completion_resume(&self, time: Value) -> Option<Value> {
        self.edge_crossing
            .filter(|crossing| self.coincides(time, crossing.completion))
            .and_then(|crossing| crossing.resume)
    }

    /// A mixed event can finish at the first accepted point inside its
    /// realization. If the model withdrew its request there, move the
    /// completion to that point and resume the interrupted proposal. A
    /// separate root landing has its own restart and must not call this.
    #[doc(hidden)]
    pub fn finish_withdrawn_edge(&mut self, time: Value, proposal: Value) {
        if self.take_withdrawn_edge(time).is_some() {
            self.edge_crossing = Some(EdgeCrossing {
                completion: time,
                resume: Some(proposal),
            });
        }
    }

    /// The accepted point finished an edge early if the device no longer
    /// requests its completion. Retire the crossing, but leave every
    /// independently scheduled breakpoint untouched.
    #[doc(hidden)]
    pub fn take_withdrawn_edge(&mut self, time: Value) -> Option<Value> {
        let crossing = self.edge_crossing?;
        if time < crossing.completion && !self.is_edge_completion(crossing.completion) {
            self.edge_crossing = None;
            Some(crossing.completion)
        } else {
            None
        }
    }

    /// Whether the step leaving the accepted point `time` is inside the
    /// realization of the zero-duration edge being crossed: `time` is the
    /// edge's landing, or a point accepted inside its realization, and the
    /// step ends on the completion at the latest.
    #[doc(hidden)]
    pub fn crosses_edge_from(&self, time: Value) -> bool {
        self.edge_crossing.is_some_and(|crossing| {
            time < crossing.completion && !self.coincides(time, crossing.completion)
        })
    }

    /// The edge completions still ahead of `time` and the edge being crossed,
    /// for a checkpoint taken at the accepted point `time`.
    ///
    /// A model asks for an edge's completion at the edge's own accepted point,
    /// and that request lives only here from then on: a resumed run evaluates
    /// no model at its first point, so it cannot ask again.
    #[doc(hidden)]
    pub fn edge_completion_schedule(&self, time: Value) -> EdgeCompletionSchedule {
        EdgeCompletionSchedule {
            completions: self
                .edge_completions
                .iter()
                .map(|key| key.0)
                .filter(|completion| *completion > time)
                .collect(),
            crossing: self
                .edge_crossing
                .filter(|crossing| crossing.completion > time)
                .map(|crossing| (crossing.completion, crossing.resume)),
        }
    }

    /// Reinstate a checkpoint's [`EdgeCompletionSchedule`] when a run resumes:
    /// each completion at or before `stop` is a runtime breakpoint again, as
    /// [`Self::replace_runtime_breakpoints`] would have taken it from the
    /// model's request, and the crossing continues where the checkpoint left
    /// it.
    #[doc(hidden)]
    pub fn restore_edge_completion_schedule(
        &mut self,
        schedule: &EdgeCompletionSchedule,
        stop: Value,
    ) {
        self.settle();
        for &completion in &schedule.completions {
            if !completion.is_finite() || completion < 0.0 {
                continue;
            }
            if completion <= stop {
                self.add_runtime_restart(completion);
            }
            self.edge_completions.insert(BreakpointTimeKey(completion));
        }
        self.edge_crossing = schedule
            .crossing
            .map(|(completion, resume)| EdgeCrossing { completion, resume });
    }

    /// Replace the breakpoints the code models asked for at the accepted
    /// point, whether or not they fall before the run's stop time.
    ///
    /// A request holds for the next step only: the model asks again at the
    /// point that step accepts. The runtime schedule keeps the requests the
    /// run can reach ([`Self::replace_runtime_breakpoints`]), so a run that
    /// stops at a checkpoint holds none of those past it, and a run resumed
    /// from the checkpoint evaluates no model at its first point to ask
    /// again. The checkpoint carries these instead
    /// ([`Self::model_request_schedule`]).
    #[doc(hidden)]
    pub fn replace_model_requests<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        self.model_requests.clear();
        self.model_requests.extend(
            times
                .into_iter()
                .filter(|time| time.is_finite() && *time >= 0.0),
        );
    }

    /// The model-requested breakpoints still ahead of the accepted point
    /// `time`, for a checkpoint taken there: every one but the edge
    /// completions, which [`Self::edge_completion_schedule`] carries with the
    /// edge being crossed.
    #[doc(hidden)]
    pub fn model_request_schedule(&self, time: Value) -> Vec<Value> {
        self.model_requests
            .iter()
            .copied()
            .filter(|request| *request > time && !self.is_edge_completion(*request))
            .collect()
    }

    /// Reinstate a checkpoint's model-requested breakpoints when a run
    /// resumes: each at or before `stop` is a runtime breakpoint again, as
    /// [`Self::replace_runtime_breakpoints`] took it from the model's request,
    /// until the first accepted point asks the models anew.
    #[doc(hidden)]
    pub fn restore_model_requests(&mut self, times: &[Value], stop: Value) {
        self.settle();
        for &time in times {
            if !time.is_finite() || time < 0.0 {
                continue;
            }
            if time <= stop {
                self.add_runtime_restart(time);
            }
            self.model_requests.push(time);
        }
    }

    /// Replace the temporary breakpoints the code models asked for at the
    /// accepted point, kept for a checkpoint as [`Self::replace_model_requests`]
    /// keeps the others. [`Self::replace_landings`] schedules them.
    #[doc(hidden)]
    pub fn replace_model_landings<I>(&mut self, times: I)
    where
        I: IntoIterator<Item = Value>,
    {
        self.model_landings.clear();
        self.model_landings.extend(
            times
                .into_iter()
                .filter(|time| time.is_finite() && *time >= 0.0),
        );
    }

    /// The model-requested temporary breakpoints still ahead of the accepted
    /// point `time`, for a checkpoint taken there.
    #[doc(hidden)]
    pub fn model_landing_schedule(&self, time: Value) -> Vec<Value> {
        self.model_landings
            .iter()
            .copied()
            .filter(|request| *request > time)
            .collect()
    }

    /// Reinstate a checkpoint's model-requested temporary breakpoints when a
    /// run resumes, after [`Self::restore_model_requests`]: each at or before
    /// `stop` is a landing again unless it is also a breakpoint that restarts.
    #[doc(hidden)]
    pub fn restore_model_landings(&mut self, times: &[Value], stop: Value) {
        self.settle();
        for &time in times {
            if !time.is_finite() || time < 0.0 {
                continue;
            }
            if time <= stop
                && self.permanent_breakpoint_within_tolerance(time).is_none()
                && self.runtime_breakpoint_within_tolerance(time).is_none()
            {
                Self::insert_runtime_unique(
                    &mut self.runtime_breakpoints,
                    time,
                    self.tolerance,
                    self.inclusive_tolerance,
                );
                Self::insert_runtime_unique(
                    &mut self.landings,
                    time,
                    self.tolerance,
                    self.inclusive_tolerance,
                );
            }
            self.model_landings.push(time);
        }
    }

    /// The restart after a landing at `time` that interrupted `approach`.
    ///
    /// Ngspice's rule, a tenth of the smaller of the approach and the gap to the
    /// next breakpoint, except around a zero-duration edge
    /// ([`Self::replace_edge_completions`]). Call with
    /// `just_passed_breakpoint` already set, so the next breakpoint is found
    /// strictly after `time`.
    fn restart_after(&mut self, time: Value, approach: Option<Value>) -> Option<Value> {
        // Landing on the completion of the edge being crossed: the restart it
        // cut is what the stepper was taking.
        let resume = self
            .edge_crossing
            .take()
            .filter(|crossing| self.coincides(time, crossing.completion))
            .and_then(|crossing| crossing.resume);
        let mut next = self.next_after(time).filter(|next| next - time > 0.0);
        let edge_landing = next.filter(|next| self.is_edge_completion(*next));
        if let Some(completion) = edge_landing {
            // A landing whose next breakpoint completes an edge is that edge's
            // landing: measure its restart past the completion.
            self.edge_crossing = Some(EdgeCrossing {
                completion,
                resume: None,
            });
            next = self.next_after(completion);
        }
        if edge_landing.is_none()
            && let Some(resume) = resume
        {
            return Some(resume);
        }
        // An ordinary restart, or a new edge's: from the step this landing
        // interrupted, which on another edge's completion is the one resumed.
        let approach = approach
            .into_iter()
            .chain(resume)
            .filter(|delta| delta.is_finite() && *delta > 0.0)
            .reduce(Value::max)?;
        let next_gap = next.map_or(Value::INFINITY, |next| next - time);
        Some(self.restart_step_scale * approach.min(next_gap))
    }

    fn difference_within_tolerance(difference: Value, tolerance: Value, inclusive: bool) -> bool {
        if inclusive {
            difference <= tolerance
        } else {
            difference < tolerance
        }
    }

    #[cfg(test)]
    fn insert_sorted_unique(
        values: &mut Vec<Value>,
        time: Value,
        tolerance: Value,
        inclusive: bool,
    ) -> bool {
        if !time.is_finite() {
            return false;
        }
        let pos = Self::sorted_insert_position(values, time);
        if Self::neighbors_within_tolerance(values, pos, time, tolerance, inclusive) {
            return false;
        }
        values.insert(pos, time);
        true
    }

    fn insert_runtime_unique(
        values: &mut BTreeSet<BreakpointTimeKey>,
        time: Value,
        tolerance: Value,
        inclusive: bool,
    ) -> bool {
        if !time.is_finite()
            || Self::contains_runtime_within_tolerance(values, time, tolerance, inclusive)
        {
            return false;
        }
        values.insert(BreakpointTimeKey(time))
    }

    fn contains_runtime_within_tolerance(
        values: &BTreeSet<BreakpointTimeKey>,
        time: Value,
        tolerance: Value,
        inclusive: bool,
    ) -> bool {
        let lower = BreakpointTimeKey(time - tolerance);
        let candidate = if inclusive {
            values.range(lower..).next()
        } else {
            values.range((Excluded(lower), Unbounded)).next()
        };
        candidate.is_some_and(|existing| {
            Self::difference_within_tolerance((existing.0 - time).abs(), tolerance, inclusive)
        })
    }

    fn sorted_insert_position(values: &[Value], time: Value) -> usize {
        match values.binary_search_by(|existing| existing.total_cmp(&time)) {
            Ok(pos) | Err(pos) => pos,
        }
    }

    #[cfg(test)]
    fn neighbors_within_tolerance(
        values: &[Value],
        pos: usize,
        time: Value,
        tolerance: Value,
        inclusive: bool,
    ) -> bool {
        values.get(pos).is_some_and(|existing| {
            Self::difference_within_tolerance((*existing - time).abs(), tolerance, inclusive)
        }) || pos
            .checked_sub(1)
            .and_then(|prev| values.get(prev))
            .is_some_and(|existing| {
                Self::difference_within_tolerance((*existing - time).abs(), tolerance, inclusive)
            })
    }

    /// The locked grid may ignore the scheduler's duplicate of an HDL
    /// activation already included in a later analog landing. Never ignore
    /// another owner's request at the same clock.
    #[doc(hidden)]
    pub fn activation_only(&self, time: Value) -> bool {
        self.runtime_breakpoints.contains(&BreakpointTimeKey(time))
            && self.permanent_neighbour_within_tolerance(time).is_none()
            && !self.is_edge_completion(time)
            && !self
                .model_requests
                .iter()
                .chain(&self.model_landings)
                .any(|&requested| self.coincides(time, requested))
    }

    /// Get next breakpoint after given time
    pub fn next_after(&self, time: Value) -> Option<Value> {
        if let Some(next) = self.next_out_of_reach(time) {
            return next.is_finite().then_some(next);
        }
        // A device-refined event may be distinct from a scheduled breakpoint
        // by less than the normal merge tolerance. Immediately after any
        // breakpoint-style restart, retain strict ordering so that later
        // corner is still solved rather than silently consumed as coincident.
        //
        // Otherwise a breakpoint the time has reached is behind it: one less
        // than the merge tolerance ahead, or less than the floor ahead once
        // the stepper has declared one where the floor decides
        // (`set_step_floor`).
        let reach = self.reach();
        let threshold = if self.just_passed_breakpoint || reach < self.tolerance {
            time
        } else {
            time + self.tolerance
        };
        let ahead = |breakpoint: &Value| {
            *breakpoint > threshold
                && (self.just_passed_breakpoint
                    || reach >= self.tolerance
                    || !self.reached(time, *breakpoint))
        };
        let permanent = self
            .breakpoints
            .iter()
            .skip(self.current_index)
            .copied()
            .find(|t| ahead(t));
        let pending = self
            .pending
            .range((Excluded(BreakpointTimeKey(threshold)), Unbounded))
            .map(|time| time.0)
            .find(|t| ahead(t));
        let permanent = match (permanent, pending) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let runtime = self
            .runtime_breakpoints
            .range((Excluded(BreakpointTimeKey(threshold)), Unbounded))
            .map(|time| time.0)
            .find(|t| ahead(t));
        match (permanent, runtime) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Treat breakpoints at or before `time` as already handled.
    pub fn discard_through(&mut self, time: Value) {
        self.pass_through(time);
        self.remove_runtime_through(time);
        if self
            .edge_crossing
            .is_some_and(|crossing| crossing.completion <= time + self.tolerance)
        {
            self.edge_crossing = None;
        }
    }

    /// Step past every permanent breakpoint at or before `time`.
    ///
    /// A pending one is dropped rather than merged behind the processed
    /// prefix, so passing one costs no more than its own removal.
    fn pass_through(&mut self, time: Value) {
        self.pass_permanent_until(time + self.tolerance);
    }

    fn pass_permanent_until(&mut self, through: Value) {
        while self.current_index < self.breakpoints.len()
            && self.breakpoints[self.current_index] <= through
        {
            self.current_index += 1;
        }
        while self.pending.first().is_some_and(|first| first.0 <= through) {
            self.pending.pop_first();
        }
    }

    fn permanent_breakpoint_within_tolerance(&self, time: Value) -> Option<Value> {
        if !time.is_finite() {
            return None;
        }

        self.permanent_neighbour_within_tolerance(time)
    }

    fn runtime_breakpoint_within_tolerance(&self, time: Value) -> Option<Value> {
        if !time.is_finite() {
            return None;
        }

        let key = BreakpointTimeKey(time);
        self.runtime_breakpoints
            .range(..=key)
            .next_back()
            .filter(|breakpoint| {
                Self::difference_within_tolerance(
                    (time - breakpoint.0).abs(),
                    self.tolerance,
                    self.inclusive_tolerance,
                )
            })
            .or_else(|| {
                self.runtime_breakpoints
                    .range((Excluded(key), Unbounded))
                    .next()
                    .filter(|breakpoint| {
                        Self::difference_within_tolerance(
                            (time - breakpoint.0).abs(),
                            self.tolerance,
                            self.inclusive_tolerance,
                        )
                    })
            })
            .map(|breakpoint| breakpoint.0)
    }

    /// Whether `time` has reached a breakpoint: one at or before it within
    /// the merge tolerance, or less than a floor after it where the floor
    /// decides ([`Self::set_step_floor`]).
    pub fn at_breakpoint(&self, time: Value) -> bool {
        self.reached_breakpoint(time).is_some()
    }

    /// Return the exact time of the breakpoint `time` has reached
    /// ([`Self::at_breakpoint`]), or `time` itself. This keeps source
    /// evaluation and breakpoint bookkeeping on the same side of
    /// discontinuities after floating-point timestep cuts.
    pub fn snap_to_breakpoint(&self, time: Value) -> Value {
        self.reached_breakpoint(time).unwrap_or(time)
    }

    /// Limit timestep to land exactly on next breakpoint
    ///
    /// Returns (adjusted_dt, will_land_on_breakpoint)
    pub fn limit_step(&mut self, current_time: Value, proposed_dt: Value) -> (Value, bool) {
        if !current_time.is_finite() || !proposed_dt.is_finite() || proposed_dt <= 0.0 {
            return (proposed_dt, false);
        }

        match self.next_after(current_time) {
            Some(bp) => {
                let time_to_bp = bp - current_time;
                if !time_to_bp.is_finite() || time_to_bp <= 0.0 {
                    return (proposed_dt, false);
                }

                if current_time + proposed_dt >= bp {
                    self.saved_delta_before_breakpoint = Some(proposed_dt);
                    self.just_passed_breakpoint = false;
                    self.cut_for_edge_completion(bp, proposed_dt);
                    (time_to_bp, true)
                } else if self.equalize_pre_breakpoint_steps
                    && current_time + BREAKPOINT_EQUALIZATION_FACTOR * proposed_dt > bp
                {
                    self.saved_delta_before_breakpoint = Some(proposed_dt);
                    self.just_passed_breakpoint = false;
                    self.cut_for_edge_completion(bp, proposed_dt);
                    (time_to_bp / 2.0, false)
                } else {
                    (proposed_dt, false)
                }
            }
            None => (proposed_dt, false),
        }
    }

    /// Whether no breakpoint has a say in a step of `dt` from `time`: none is
    /// near either end, none lies between, and [`Self::limit_step`] would
    /// neither cut the step nor halve it.
    #[doc(hidden)]
    pub fn leaves_step_alone(&self, time: Value, dt: Value) -> bool {
        self.next_out_of_reach(time + dt)
            .is_some_and(|next| time + BREAKPOINT_EQUALIZATION_FACTOR * dt <= next)
    }

    /// Remember `proposed` as the step to resume with when `breakpoint`, the
    /// completion of the edge being crossed, cut it.
    fn cut_for_edge_completion(&mut self, breakpoint: Value, proposed: Value) {
        let tolerance = self.tolerance;
        let inclusive = self.inclusive_tolerance;
        if let Some(crossing) = self.edge_crossing.as_mut()
            && Self::difference_within_tolerance(
                (breakpoint - crossing.completion).abs(),
                tolerance,
                inclusive,
            )
        {
            crossing.resume = Some(proposed);
        }
    }

    /// Put back the step the controller was proposing before a device root
    /// chase cut it down, so the restart after this breakpoint is the one the
    /// approach earned rather than the width of the last refinement.
    ///
    /// A root chase re-solves one interval at ever shorter widths, and every
    /// one of those proposals re-enters [`Self::limit_step`], so by the time
    /// the breakpoint is solved the saved approach delta is a refinement's
    /// width rather than the step the breakpoint interrupted. Ten percent of a
    /// femtosecond is where the post-event restart ladder comes from.
    ///
    /// Only the refinement path calls this, and only with the proposal it
    /// interrupted: every ordinary approach keeps the delta `limit_step`
    /// saved for it, so the native and XSPICE restart policy is untouched.
    #[doc(hidden)]
    pub fn restore_approach_step(&mut self, delta: Value) {
        if !delta.is_finite() || delta <= 0.0 {
            return;
        }
        let restored = match self.saved_delta_before_breakpoint {
            Some(saved) if saved.is_finite() && saved > delta => saved,
            _ => delta,
        };
        self.saved_delta_before_breakpoint = Some(restored);
    }

    /// Mark that we just solved at a breakpoint (call after solving at BP)
    /// Returns the dialect-specific restart timestep.
    pub fn mark_breakpoint_solved(&mut self, time: Value) -> Value {
        self.pass_through(time);
        self.remove_runtime_through(time);
        self.just_passed_breakpoint = true;
        let saved_delta = self.saved_delta_before_breakpoint.take();

        self.restart_after(time, saved_delta)
            .filter(|restart| restart.is_finite() && *restart > 0.0)
            .unwrap_or(MIN_STEP_AFTER_BREAKPOINT)
    }

    /// Whether the current accepted clock landed exactly on a permanent
    /// breakpoint the manager has passed. A proposed or runtime-only stop
    /// cannot establish progress through the sorted schedule.
    #[doc(hidden)]
    pub fn solved_permanent_at(&self, time: Value) -> bool {
        let Some((&last, earlier)) = self.breakpoints[..self.current_index].split_last() else {
            return false;
        };
        // With strict merging two permanent stops exactly one tolerance
        // apart can coexist, and pass_through retires both at the first.
        last == time || (last > time && earlier.last() == Some(&time))
    }

    /// Restart integration after a device-refined discontinuity that is not
    /// part of this manager's schedule.
    ///
    /// A root-refined device event may lie within the merge tolerance of a
    /// later source breakpoint without being the same time. Restarting must
    /// therefore keep every later deadline and its saved approach step.
    /// Retire those already reached, or a short outgoing step can snap
    /// back onto the accepted event.
    #[doc(hidden)]
    pub fn mark_external_breakpoint_solved(&mut self, time: Value, accepted_delta: Value) -> Value {
        self.restore_accepted_time(time, true);
        self.restart_after(time, Some(accepted_delta))
            .filter(|restart| restart.is_finite() && *restart > 0.0)
            .unwrap_or(MIN_STEP_AFTER_BREAKPOINT)
    }

    /// After a landing, the next search must retain even a corner within
    /// the coincidence tolerance. A locked grid can keep this mode active
    /// across several accepted points without another breakpoint cut.
    #[doc(hidden)]
    pub fn strict_breakpoint_cursor(&self) -> bool {
        self.just_passed_breakpoint
    }

    /// Restore the accepted cursor independently of the timestep proposal.
    /// A pending corner inside the merge tolerance may still be unsolved.
    #[doc(hidden)]
    pub fn restore_accepted_time(&mut self, time: Value, strict: bool) {
        self.just_passed_breakpoint = strict;
        self.pass_permanent_until(time);
        if self
            .runtime_breakpoints
            .first()
            .is_some_and(|bp| bp.0 <= time)
        {
            self.remove_runtime_until(time);
        }
    }

    /// Reset the manager for a new simulation
    pub fn reset(&mut self) {
        self.settle();
        self.current_index = 0;
        self.runtime_breakpoints.clear();
        self.landings.clear();
        self.edge_completions.clear();
        self.model_requests.clear();
        self.model_landings.clear();
        self.edge_crossing = None;
        self.just_passed_breakpoint = false;
    }

    /// Get total number of breakpoints
    pub fn len(&self) -> usize {
        self.breakpoints.len() + self.pending.len() + self.runtime_breakpoints.len()
    }

    /// Check if empty
    pub fn is_empty(&self) -> bool {
        self.breakpoints.is_empty()
            && self.pending.is_empty()
            && self.runtime_breakpoints.is_empty()
    }

    /// How many permanent breakpoints the schedule holds.
    pub fn scheduled_len(&self) -> usize {
        self.breakpoints.len() + self.pending.len()
    }

    /// The sorted breakpoint schedule.
    pub fn times(&mut self) -> &[Value] {
        self.settle();
        &self.breakpoints
    }

    /// Preserve just the permanent times and their matching policy before
    /// adding further (e.g. output or solver) stops to this schedule.
    pub fn permanent_snapshot(&mut self) -> Self {
        let mut snapshot = self.empty_like();
        snapshot.breakpoints.extend_from_slice(self.times());
        snapshot
    }

    fn remove_runtime_through(&mut self, time: Value) {
        self.remove_runtime_until(time + self.tolerance);
    }

    fn remove_runtime_until(&mut self, cutoff: Value) {
        let mut retained = self
            .runtime_breakpoints
            .split_off(&BreakpointTimeKey(cutoff));
        while retained
            .first()
            .is_some_and(|breakpoint| breakpoint.0 <= cutoff)
        {
            retained.pop_first();
        }
        self.runtime_breakpoints = retained;
        while self
            .landings
            .first()
            .is_some_and(|landing| landing.0 <= cutoff)
        {
            self.landings.pop_first();
        }
    }
}

#[cfg(test)]
mod breakpoint_manager_tests {
    use super::*;

    /// Each source's corners in order, one source after another, as the
    /// transient setup adds them; neighbours a fraction of the tolerance apart
    /// make the first-added-wins coalescing do real work.
    fn interleaved_corners(sources: usize, cycles: usize) -> Vec<Value> {
        let mut times = Vec::with_capacity(sources * cycles * 2);
        for source in 0..sources {
            let offset = source as Value * 0.25e-9 + (source % 2) as Value * 0.3e-15;
            for cycle in 0..cycles {
                let start = cycle as Value * 1.0e-9 + offset;
                times.push(start);
                times.push(start + 0.1e-9);
            }
        }
        times
    }

    #[test]
    fn interleaved_adds_keep_exactly_the_times_a_sorted_insert_keeps() {
        for policy in [BreakpointStepPolicy::Ngspice, BreakpointStepPolicy::Xyce] {
            let mut manager = BreakpointManager::new_with_tolerance_and_policy(1.0e-15, policy);
            let mut reference = Vec::new();
            for time in interleaved_corners(5, 2_000) {
                let kept = manager.add(time);
                let expected = BreakpointManager::insert_sorted_unique(
                    &mut reference,
                    time,
                    manager.tolerance,
                    manager.inclusive_tolerance,
                );
                assert_eq!(kept, expected, "add({time:e}) under {policy:?}");
            }
            assert_eq!(manager.scheduled_len(), reference.len());
            for (index, &time) in reference.iter().enumerate().step_by(97) {
                assert_eq!(
                    manager.next_after(time - 0.5e-12),
                    Some(time),
                    "entry {index}"
                );
                assert!(manager.at_breakpoint(time + 0.2e-15));
            }
            let times = manager.times().to_vec();
            assert_eq!(
                times.iter().map(|time| time.to_bits()).collect::<Vec<_>>(),
                reference
                    .iter()
                    .map(|time| time.to_bits())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn an_add_after_the_run_has_passed_a_breakpoint_lands_in_the_table() {
        let mut manager = BreakpointManager::new_with_tolerance(1.0e-15);
        for time in interleaved_corners(3, 10) {
            manager.add(time);
        }
        manager.discard_through(2.0e-9);
        assert!(manager.add(5.05e-9));
        assert!(!manager.add(5.05e-9 + 0.5e-15));
        assert_eq!(manager.next_after(5.0e-9 + 1.0e-12), Some(5.05e-9));
    }

    #[test]
    fn adds_during_the_run_are_landed_on_in_order_like_table_entries() {
        let mut manager = BreakpointManager::new_with_tolerance(1.0e-15);
        let mut reference = Vec::new();
        for time in interleaved_corners(3, 200) {
            manager.add(time);
            BreakpointManager::insert_sorted_unique(
                &mut reference,
                time,
                manager.tolerance,
                manager.inclusive_tolerance,
            );
        }
        let start = 50.0e-9;
        manager.discard_through(start);
        for time in interleaved_corners(2, 400) {
            let time = time + 0.05e-9;
            let expected = BreakpointManager::insert_sorted_unique(
                &mut reference,
                time,
                manager.tolerance,
                manager.inclusive_tolerance,
            );
            assert_eq!(manager.add(time), expected, "add({time:e})");
        }
        let mut landed = Vec::new();
        let mut time = start;
        while let Some(next) = manager.next_after(time) {
            assert!(manager.at_breakpoint(next));
            manager.mark_breakpoint_solved(next);
            landed.push(next.to_bits());
            time = next;
        }
        let expected = reference
            .iter()
            .filter(|&&time| time > start + 1.0e-15)
            .map(|time| time.to_bits())
            .collect::<Vec<_>>();
        assert_eq!(landed, expected);
    }

    #[test]
    fn clocks_less_than_one_floor_apart_are_one_instant() {
        let stop: Value = 100.0 * 1.0e-9;
        let tick: Value = 1.0e-7;
        assert!(coincides_before(tick, stop, 1.0e-20));
        assert!(
            !coincides_before(stop, tick, 1.0e-20),
            "only an earlier clock"
        );
        assert!(
            !coincides_before(stop, stop, 1.0e-20),
            "equal clocks need no rule"
        );
        assert!(
            !coincides_before(9.0e-8, stop, 1.0e-20),
            "a floor or more apart"
        );
        for floor in [0.0, -1.0, Value::NAN, Value::INFINITY] {
            assert!(!coincides_before(tick, stop, floor), "floor {floor}");
        }
    }

    #[test]
    fn a_code_model_counts_the_widest_landing_window_as_now() {
        // ngspice: CKTminBreak = 1e-10 * maxstep, here a 1 us maximum step;
        // Xyce: defaultTolerance_.
        let min_break: Value = 1.0e-6 * 1.0e-10;
        let ngspice = BreakpointManager::new_with_tolerance(min_break);
        let xyce = BreakpointManager::new_with_tolerance_and_policy(
            XYCE_BREAKPOINT_TOLERANCE,
            BreakpointStepPolicy::Xyce,
        );
        assert_eq!(ngspice.merge_tolerance(), min_break);
        assert_eq!(xyce.merge_tolerance(), XYCE_BREAKPOINT_TOLERANCE);
        assert_eq!(
            BreakpointManager::new_with_tolerance(Value::NAN).merge_tolerance(),
            DEFAULT_BREAKPOINT_TOLERANCE,
            "a tolerance that is no interval falls back"
        );

        for (floor, tolerance) in [
            (1.0e-17, ngspice.merge_tolerance()),
            (2.2e-16, ngspice.merge_tolerance()),
            (1.2e-17, xyce.merge_tolerance()),
            (1.0e-30, xyce.merge_tolerance()),
            (8.7e-19, 1.0e-18),
        ] {
            let expected = 1.0e-18_f64.max(floor).max(tolerance);
            assert_eq!(
                code_model_coincidence(floor, tolerance).to_bits(),
                expected.to_bits(),
                "floor {floor:e}, tolerance {tolerance:e}"
            );
        }
        assert_eq!(
            code_model_coincidence(1.0e-20, XYCE_BREAKPOINT_TOLERANCE),
            1.0e-18,
            "below both terms the compatibility floor is the window, bit for bit"
        );
        for nothing in [0.0, -1.0, Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
            assert_eq!(code_model_coincidence(nothing, nothing), 1.0e-18);
            assert_eq!(code_model_coincidence(nothing, min_break), min_break);
            assert_eq!(code_model_coincidence(min_break, nothing), min_break);
        }
    }

    #[test]
    fn expression_clocks_join_the_schedule_and_stay_recognizable() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-15);
        breakpoints.add(1.0e-6);
        let mut clocks = breakpoints.empty_like();
        clocks.add(2.0e-6);
        clocks.add(1.0e-6);
        breakpoints.extend_expression_clocks(&mut clocks);

        assert_eq!(breakpoints.times(), &[1.0e-6, 2.0e-6]);
        assert!(breakpoints.is_expression_clock(2.0e-6));
        assert!(
            breakpoints.is_expression_clock(1.0e-6),
            "a clock shared with another producer is still the expression's"
        );
        assert!(breakpoints.is_expression_clock(2.0e-6 + 5.0e-16));
        assert!(!breakpoints.is_expression_clock(3.0e-6));

        breakpoints.discard_through(2.5e-6);
        breakpoints.reset();
        assert!(
            breakpoints.is_expression_clock(2.0e-6),
            "the permanent schedule survives a reset"
        );
    }

    #[test]
    fn a_formula_sample_lands_without_a_restart_unless_something_else_restarts_there() {
        use FormulaInstant::{Corner, Sample};
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-3);
        breakpoints.add(1.0);
        breakpoints.extend_formula_instants([
            (1.0 + 5.0e-4, Sample),
            (2.0, Sample),
            (2.0 + 5.0e-4, Corner),
            (3.0, Sample),
            (3.0 + 5.0e-4, Sample),
            (4.0, Sample),
            (5.0, Corner),
            (6.0, Sample),
        ]);
        // Corners keep their own instants; the first of two samples is kept.
        assert_eq!(
            breakpoints.times(),
            &[1.0, 2.0 + 5.0e-4, 3.0, 4.0, 5.0, 6.0]
        );
        let lands = |breakpoints: &BreakpointManager| {
            [1.0, 2.0 + 5.0e-4, 3.0, 4.0, 5.0, 6.0]
                .map(|time| breakpoints.lands_without_restart(time))
        };
        assert_eq!(lands(&breakpoints), [false, false, true, true, false, true]);

        // A restart a model asks for within the tolerance of a sample is at
        // the sample, for as long as the model asks.
        breakpoints.replace_runtime_breakpoints([4.0 - 5.0e-4]);
        assert_eq!(breakpoints.next_after(3.5), Some(4.0));
        assert_eq!(
            lands(&breakpoints),
            [false, false, true, false, false, true]
        );
        breakpoints.replace_runtime_breakpoints([]);
        assert_eq!(lands(&breakpoints), [false, false, true, true, false, true]);

        // Another breakpoint added there restarts for good.
        assert!(!breakpoints.add(3.0 + 5.0e-4));
        breakpoints.extend([6.0]);
        assert_eq!(
            lands(&breakpoints),
            [false, false, false, true, false, false]
        );
        breakpoints.restart_at_samples();
        assert_eq!(lands(&breakpoints), [false; 6]);
    }

    /// The step that leaves a sample is the one that leaves a breakpoint, and
    /// a model's landing, where nothing analog happens, gives none.
    #[test]
    fn the_step_leaving_a_formula_sample_is_as_short_as_a_restart() {
        let schedule = |instant| {
            let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-3);
            breakpoints.extend_formula_instants([(10.0, instant), (12.0, FormulaInstant::Corner)]);
            breakpoints
        };
        for (approach, step) in [(6.0, 0.2), (1.0, 0.1)] {
            let mut sample = schedule(FormulaInstant::Sample);
            let mut corner = schedule(FormulaInstant::Corner);
            for breakpoints in [&mut sample, &mut corner] {
                assert_eq!(breakpoints.limit_step(9.5, approach), (0.5, true));
            }
            let leaving = sample.mark_landing_solved(10.0);
            assert_eq!(leaving, Some(corner.mark_breakpoint_solved(10.0)));
            assert!((leaving.unwrap() - step).abs() <= 8.0 * Value::EPSILON);
            assert_eq!(sample.next_after(10.0), Some(12.0));
        }
        let mut landing = BreakpointManager::new_with_tolerance(1.0e-3);
        landing.replace_landings([10.0]);
        assert_eq!(landing.limit_step(9.5, 6.0), (0.5, true));
        assert_eq!(landing.mark_landing_solved(10.0), None);
    }

    /// `limit_step(now, proposed)` toward a lone breakpoint at 10.0: the step,
    /// whether it lands on the breakpoint, and whether a minimal step follows.
    fn limit_toward_ten(now: Value, proposed: Value) -> (Value, bool, bool) {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);
        let (dt, lands) = breakpoints.limit_step(now, proposed);
        (dt, lands, breakpoints.just_passed_breakpoint)
    }

    #[test]
    fn limit_step_direct_hit_lands_on_breakpoint() {
        assert_eq!(limit_toward_ten(4.0, 6.0), (6.0, true, false));
    }

    /// Lands a 6.0 step from 4.0 on the breakpoint at 10.0 and returns the
    /// restart step that solving it schedules.
    fn restart_after_landing_on_ten(breakpoints: &mut BreakpointManager) -> Value {
        let (dt, lands_on_breakpoint) = breakpoints.limit_step(4.0, 6.0);
        assert_eq!(dt, 6.0);
        assert!(lands_on_breakpoint);
        breakpoints.mark_breakpoint_solved(10.0)
    }

    #[test]
    fn ngspice_breakpoint_restart_uses_ten_percent_of_saved_attempted_step() {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);

        let restart = restart_after_landing_on_ten(&mut breakpoints);

        assert!((restart - 0.6).abs() <= 8.0 * Value::EPSILON);
        assert!(breakpoints.just_passed_breakpoint);
    }

    /// A root chase re-proposes the interval it is refining, so the last
    /// proposal `limit_step` sees before the breakpoint is a refinement's
    /// width rather than the step the breakpoint interrupted. Restoring the
    /// interrupted proposal restarts from it; ten percent of a femtosecond is
    /// the ladder this exists to prevent.
    #[test]
    fn a_refinement_chase_restarts_from_the_step_it_interrupted() {
        /// The approach the breakpoint interrupted, and the width the chase
        /// had shrunk to by the time it reached the breakpoint.
        fn chased_to_the_breakpoint() -> BreakpointManager {
            let mut breakpoints = BreakpointManager::new();
            breakpoints.add(10.0);
            let (dt, lands_on_breakpoint) = breakpoints.limit_step(4.0, 6.0);
            assert_eq!(dt, 6.0);
            assert!(lands_on_breakpoint);
            // Each refinement re-proposes the interval it is refining, and the
            // last of them is what `limit_step` saves as the approach.
            breakpoints.limit_step(9.999, 1.0e-3);
            breakpoints
        }

        // Vacuity: the chase has to have actually replaced the approach, or
        // restoring it proves nothing.
        let poisoned = chased_to_the_breakpoint().mark_breakpoint_solved(10.0);
        assert!(
            poisoned < 1.0e-3,
            "the chase must leave its own width as the approach, got {poisoned:e}"
        );

        let mut breakpoints = chased_to_the_breakpoint();
        breakpoints.restore_approach_step(6.0);
        let restart = breakpoints.mark_breakpoint_solved(10.0);
        assert!(
            (restart - 0.6).abs() <= 8.0 * Value::EPSILON,
            "the restart must be a tenth of the interrupted 6.0, got {restart:e}"
        );
    }

    /// Restoring never *lowers* an approach the chase did not shrink, and a
    /// nonsense width is ignored rather than installed.
    #[test]
    fn restoring_an_approach_step_keeps_the_wider_of_the_two() {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);

        let (_, lands_on_breakpoint) = breakpoints.limit_step(4.0, 6.0);
        assert!(lands_on_breakpoint);
        breakpoints.restore_approach_step(1.0);
        breakpoints.restore_approach_step(Value::NAN);
        breakpoints.restore_approach_step(-1.0);

        let restart = breakpoints.mark_breakpoint_solved(10.0);
        assert!(
            (restart - 0.6).abs() <= 8.0 * Value::EPSILON,
            "the saved 6.0 must survive a narrower or invalid restore, got {restart:e}"
        );
    }

    #[test]
    fn ngspice_breakpoint_restart_is_limited_by_next_breakpoint_gap() {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);
        breakpoints.add(10.5);

        let restart = restart_after_landing_on_ten(&mut breakpoints);

        assert!((restart - 0.05).abs() <= 8.0 * Value::EPSILON);
    }

    /// An edge with its completion a thousandth after it, landed with a 6.0
    /// approach, and the next breakpoint of any kind at 20.0. `completion` says
    /// whether the model named that completion as the end of the edge.
    fn landed_on_an_edge(completion: bool) -> (BreakpointManager, Value) {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);
        breakpoints.add(20.0);
        let (_, lands_on_breakpoint) = breakpoints.limit_step(4.0, 6.0);
        assert!(lands_on_breakpoint);
        // The model asks for the completion from the edge's own accepted point.
        breakpoints.replace_runtime_breakpoints([10.001]);
        if completion {
            breakpoints.replace_edge_completions([10.001]);
        }
        let restart = breakpoints.mark_breakpoint_solved(10.0);
        (breakpoints, restart)
    }

    /// A zero-duration edge restarts the stepper once. Its landing measures the
    /// restart past its own completion, the completion cuts that restart like
    /// any proposal that overshoots a breakpoint, and the step after the
    /// completion is the restart it cut — not a tenth of the realization's
    /// width, which is what an ordinary breakpoint that close would leave.
    #[test]
    fn a_zero_duration_edge_restarts_once_and_its_completion_resumes_that_restart() {
        let (mut plain, restart) = landed_on_an_edge(false);
        assert!(
            (restart - 1.0e-4).abs() <= 1.0e-15,
            "an ordinary breakpoint a thousandth away limits the restart to a tenth \
             of that gap, got {restart:e}"
        );
        let (dt, lands_on_breakpoint) = plain.limit_step(10.0, restart);
        assert!(!lands_on_breakpoint && dt == restart);
        assert!(!plain.crosses_edge_from(10.0), "no edge is being crossed");

        let (mut breakpoints, restart) = landed_on_an_edge(true);
        assert!(
            breakpoints.crosses_edge_from(10.0),
            "the step leaving the landing crosses the realization"
        );
        assert!(
            (restart - 0.6).abs() <= 8.0 * Value::EPSILON,
            "the edge's restart is measured past its completion: a tenth of the 6.0 \
             approach, got {restart:e}"
        );
        let (dt, lands_on_breakpoint) = breakpoints.limit_step(10.0, restart);
        assert!(
            lands_on_breakpoint,
            "the restart crosses the realization in one step"
        );
        assert!((dt - 0.001).abs() <= 1.0e-15, "{dt:e}");
        assert_eq!(breakpoints.edge_completion_resume(10.001), Some(restart));
        assert_eq!(breakpoints.edge_completion_resume(10.0), None);

        // Accepted at the completion, the model asks for nothing more.
        breakpoints.replace_runtime_breakpoints([]);
        breakpoints.replace_edge_completions([]);
        let resumed = breakpoints.mark_breakpoint_solved(10.001);
        assert_eq!(
            resumed, restart,
            "the step after the completion is the cut restart"
        );
        assert_eq!(breakpoints.edge_completion_resume(10.001), None);
        assert!(
            !breakpoints.crosses_edge_from(10.001),
            "the step leaving the completion is an ordinary one"
        );
        // An ordinary breakpoint after it keeps ngspice's rule.
        let (_, lands_on_breakpoint) = breakpoints.limit_step(19.0, 3.0);
        assert!(lands_on_breakpoint);
        let restart = breakpoints.mark_breakpoint_solved(20.0);
        assert!((restart - 0.3).abs() <= 8.0 * Value::EPSILON, "{restart:e}");
    }

    #[test]
    fn a_withdrawn_completion_resumes_the_proposal_on_either_side_of_a_checkpoint() {
        for proposal in [0.0002, 0.0006] {
            let (mut live, _) = landed_on_an_edge(true);
            let schedule = live.edge_completion_schedule(10.0);
            let mut restored = BreakpointManager::new();
            restored.restore_edge_completion_schedule(&schedule, 20.0);
            for manager in [&mut live, &mut restored] {
                let (dt, lands) = manager.limit_step(10.0, proposal);
                assert!(!lands);
                let time = 10.0 + dt;
                assert_eq!(manager.edge_completion_resume(time), None);
                manager.replace_runtime_breakpoints([]);
                manager.replace_edge_completions([]);
                assert_eq!(manager.edge_completion_resume(time), None);
                manager.finish_withdrawn_edge(time, proposal);
                assert_eq!(manager.edge_completion_resume(time), Some(proposal));
                assert_eq!(manager.mark_external_breakpoint_solved(time, dt), proposal);
                assert_eq!(manager.edge_completion_resume(time), None);
            }
        }
    }

    /// A restart too short to cross the realization grows inside it as the
    /// controller grows it anywhere, and the completion resumes the last
    /// proposal it cut.
    #[test]
    fn a_completion_resumes_what_the_controller_grew_the_restart_to() {
        // Binary fractions, so every sum below is exact.
        let edge = 8.0;
        let approach = 2.0_f64.powi(-8);
        let completion = edge + 2.0_f64.powi(-10);
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(edge);
        let (_, lands_on_breakpoint) = breakpoints.limit_step(edge - approach, approach);
        assert!(lands_on_breakpoint);
        breakpoints.replace_runtime_breakpoints([completion]);
        breakpoints.replace_edge_completions([completion]);
        let restart = breakpoints.mark_breakpoint_solved(edge);
        assert_eq!(restart, 0.1 * approach);
        assert!(
            restart < completion - edge,
            "the restart must not reach the completion"
        );

        let (dt, lands_on_breakpoint) = breakpoints.limit_step(edge, restart);
        assert!(!lands_on_breakpoint && dt == restart);
        let (dt, lands_on_breakpoint) = breakpoints.limit_step(edge + restart, 2.0 * restart);
        assert!(lands_on_breakpoint);
        assert_eq!(dt, completion - (edge + restart));
        breakpoints.replace_runtime_breakpoints([]);
        breakpoints.replace_edge_completions([]);
        assert_eq!(
            breakpoints.mark_breakpoint_solved(completion),
            2.0 * restart
        );
    }

    /// A floor of [`clock_resolution`] always advances the clock and joins
    /// two clocks computed two ways for one instant: C6's `0.8m` stop time
    /// and its 25600th 31.25 ns tick, one ulp apart, which its 2e-20 s floor
    /// held apart and could not step between.
    #[test]
    fn the_clock_resolution_joins_one_instant_computed_two_ways_and_always_advances() {
        let stop: Value = 0.8 * 1.0e-3;
        let tick: Value = 8.0e8 * 1.0e-12;
        assert_eq!(tick.next_up(), stop, "the C6 pair");
        assert!(!coincides_before(tick, stop, 2.0e-20));
        assert!(
            tick + 2.0e-20 == tick,
            "the old floor cannot advance the clock"
        );
        let resolution = clock_resolution(stop);
        assert_eq!(resolution, 8.0 * (stop.next_up() - stop));
        assert!(coincides_before(tick, stop, resolution));
        for time in [1.0e-12, 3.0e-9, 1.0e-4, 0.128_016_059_41, 1.0, 1.0e3_f64] {
            let floor = clock_resolution(time);
            assert!(
                time + floor > time,
                "a floor step advances the clock at {time:e}"
            );
            assert_eq!(
                floor,
                clock_resolution(time.next_up()),
                "one value per binade"
            );
        }
        assert_eq!(clock_resolution(0.0), 8.0 * 0.0_f64.next_up());
        for end in [Value::MAX, -Value::MAX] {
            assert_eq!(
                clock_resolution(end),
                clock_resolution(Value::MAX.next_down())
            );
        }
        assert_eq!(clock_resolution(Value::INFINITY), 0.0);
    }

    /// A corner less than one floor before the stop time is the stop time;
    /// one a floor or more before it keeps its own instant.
    #[test]
    fn a_corner_inside_the_floor_before_the_stop_is_delivered_at_the_stop() {
        let stop: Value = 3.0e-5;
        let corner: Value = 30.0 * 1.0e-6;
        assert_eq!(
            corner.next_up(),
            stop,
            "the PWL corner one ulp before the stop"
        );
        let floor = clock_resolution(stop);
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-14);
        breakpoints.extend([1.0e-5, corner]);
        breakpoints.add(stop);
        assert_eq!(
            breakpoints.times(),
            &[1.0e-5, corner],
            "the merge kept the corner and dropped the stop time"
        );
        breakpoints.reconcile_onto_stop(stop, floor);
        assert_eq!(breakpoints.times(), &[1.0e-5, stop]);

        let early = stop - 2.0 * floor;
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-30);
        breakpoints.extend([early, stop]);
        breakpoints.reconcile_onto_stop(stop, floor);
        assert_eq!(breakpoints.times(), &[early, stop]);
    }

    #[test]
    fn external_event_retires_only_the_deadlines_it_has_reached() {
        let event = 10.0_f64;
        for kind in 0..3 {
            let mut manager = BreakpointManager::new_with_tolerance(1e-6);
            manager.extend([20.0, 30.0]);
            match kind {
                0 => assert!(manager.add(event)),
                1 => manager.replace_runtime_breakpoints([event]),
                _ => manager.replace_landings([event]),
            }
            // A proposed landing was superseded by a root one ulp earlier.
            // It must still lie ahead when the root is accepted.
            assert_eq!(manager.limit_step(8.0, 3.0), (2.0, true));
            manager.mark_external_breakpoint_solved(event.next_down(), 2.0);
            assert_eq!(manager.next_after(event.next_down()), Some(event));
            manager.mark_external_breakpoint_solved(event, 1e-12);
            assert_eq!(manager.next_after(event), Some(20.0));
            assert!(!manager.at_breakpoint(event.next_up()));
            assert_eq!(manager.snap_to_breakpoint(event.next_up()), event.next_up());
        }
    }

    #[test]
    fn external_breakpoint_restart_preserves_a_nearby_scheduled_breakpoint() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-6);
        breakpoints.add(10.0);
        let event_time = 10.0 - 0.5e-6;

        assert!(breakpoints.at_breakpoint(event_time));
        let restart = breakpoints.mark_external_breakpoint_solved(event_time, 2.0);

        assert!((restart - 0.05e-6).abs() <= 8.0 * Value::EPSILON);
        assert_eq!(breakpoints.next_after(event_time), Some(10.0));
        assert!(breakpoints.just_passed_breakpoint);
    }

    #[test]
    fn conservative_restart_guard_only_tightens_the_selected_policy() {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);
        breakpoints.use_conservative_restart_step();

        let restart = restart_after_landing_on_ten(&mut breakpoints);

        assert!((restart - 0.03).abs() <= 8.0 * Value::EPSILON);
    }

    #[test]
    fn xyce_breakpoint_policy_uses_the_integrator_restart_scale() {
        let mut breakpoints =
            BreakpointManager::new_with_tolerance_and_policy(1.0e-15, BreakpointStepPolicy::Xyce);
        breakpoints.add(10.0);

        let restart = restart_after_landing_on_ten(&mut breakpoints);
        assert!((restart - 0.6).abs() <= 8.0 * Value::EPSILON);
    }

    #[test]
    fn xyce_breakpoint_policy_truncates_without_ngspice_equalization() {
        let mut breakpoints =
            BreakpointManager::new_with_tolerance_and_policy(1.0e-15, BreakpointStepPolicy::Xyce);
        breakpoints.add(10.0);

        let (dt, lands_on_breakpoint) = breakpoints.limit_step(0.0, 6.0);

        assert_eq!(dt, 6.0);
        assert!(!lands_on_breakpoint);
    }

    #[test]
    fn limit_step_equalizes_last_two_steps_without_marking_breakpoint_hit() {
        assert_eq!(limit_toward_ten(0.0, 6.0), (5.0, false, false));
    }

    #[test]
    fn a_step_left_alone_is_neither_cut_nor_near_a_breakpoint() {
        let mut manager = BreakpointManager::new_with_tolerance(1.0e-12);
        manager.add(1.0);
        manager.add(2.0);
        for step in 1..400 {
            let dt = 0.01 * Value::from(step);
            for time in [0.0, 0.5, 0.999, 1.0, 1.001, 1.5, 2.5] {
                if manager.leaves_step_alone(time, dt) {
                    assert_eq!(manager.limit_step(time, dt), (dt, false));
                    assert!(!manager.at_breakpoint(time + dt));
                }
            }
        }
        assert!(manager.leaves_step_alone(0.0, 0.5));
        assert!(!manager.leaves_step_alone(0.0, 0.6));
        assert!(!manager.leaves_step_alone(0.0, 1.0));
    }

    #[test]
    fn limit_step_keeps_ordinary_step_before_equalization_window() {
        assert_eq!(limit_toward_ten(0.0, 5.0), (5.0, false, false));
    }

    #[test]
    fn ngspice_sized_tolerance_preserves_near_future_source_corner() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-21);
        breakpoints.add(1.0e-9);

        let current_time = 1.0e-9 - 5.0e-16;
        let (dt, lands_on_breakpoint) = breakpoints.limit_step(current_time, 1.0e-15);

        assert!((dt - 5.0e-16).abs() <= 1.0e-25, "dt={dt:.17e}");
        assert!(lands_on_breakpoint);
    }

    #[test]
    fn native_sources_keep_small_steps_between_resolvable_clocks() {
        let mut schedule = BreakpointManager::new_with_tolerance(1e-10);
        let width = 2.0_f64.powi(-40);
        let stop = 2.0;
        schedule.add_native_source_clock(1., stop);
        schedule.add_native_source_clock(1.0_f64.next_up(), stop);
        assert_eq!(schedule.merge_tolerance(), 1e-10);
        for time in [1. + 2. * width, 1. + width, width, stop - width] {
            schedule.add_native_source_clock(time, stop);
        }
        assert!(schedule.merge_tolerance() < width);
        schedule.add(stop);
        let mut clock = 0.;
        for expected in [width, 1., 1. + width, 1. + 2. * width, stop - width, stop] {
            assert_eq!(schedule.next_after(clock), Some(expected));
            schedule.mark_breakpoint_solved(expected);
            clock = expected;
        }
        assert_eq!(schedule.next_after(clock), None);

        let earlier = 1.0 - 2.0_f64.powi(-50);
        assert_eq!(clock_resolution(earlier), 1.0 - earlier);
        for pair in [[earlier, 1.0], [1.0, earlier]] {
            let mut schedule = BreakpointManager::new_with_tolerance(1e-10);
            for time in pair {
                schedule.add_native_source_clock(time, stop);
            }
            schedule.set_step_floor(clock_resolution(earlier));
            schedule.mark_breakpoint_solved(earlier);
            assert_eq!(schedule.next_after(earlier), Some(1.0));
        }
    }

    #[test]
    fn native_clocks_coalesce_backwards_without_chaining() {
        let first = 1.;
        let middle = first + 7. * Value::EPSILON;
        let last = first + 14. * Value::EPSILON;
        let tolerance = 1e-10;
        for clocks in [
            [first, middle, last],
            [last, middle, first],
            [middle, last, first],
        ] {
            let mut schedule = BreakpointManager::new_with_tolerance(tolerance);
            let mut adjacent = false;
            for time in clocks {
                adjacent |= schedule.add_native_source_clock(time, 2.);
            }
            assert!(adjacent);
            assert_eq!(
                schedule.coalesce_native_source_clocks(2., tolerance),
                Some((middle, last))
            );
            assert_eq!(schedule.times(), &[first, last]);
            assert_eq!(schedule.merge_tolerance(), (last - first) / 8.);
        }
    }

    #[test]
    fn native_source_midpoints_are_distinct_from_both_corners() {
        let start = 1.;
        let fall = start + 9. * Value::EPSILON;
        let stop = fall + 32. * Value::EPSILON;
        for corners in [[start, fall], [fall, start]] {
            let mut schedule = BreakpointManager::new_with_tolerance(1e-10);
            for clock in corners {
                schedule.add_native_source_clock(clock, stop);
            }
            schedule.set_step_floor(clock_resolution(start));
            schedule.mark_breakpoint_solved(start);
            let (dt, hit) = schedule.limit_step(start, clock_resolution(start));
            assert!(!hit);
            let midpoint = start + dt;
            assert_eq!(schedule.snap_to_breakpoint(midpoint), midpoint);
            assert_eq!(schedule.next_after(midpoint), Some(fall));
        }
    }

    #[test]
    fn breakpoint_insertions_stay_sorted_and_tolerance_deduplicated() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-12);

        assert!(breakpoints.add(3.0e-9));
        assert!(breakpoints.add(1.0e-9));
        assert!(breakpoints.add(2.0e-9));
        assert!(!breakpoints.add(2.0e-9 + 0.5e-12));
        assert!(!breakpoints.add(Value::INFINITY));
        assert_eq!(breakpoints.times(), &[1.0e-9, 2.0e-9, 3.0e-9]);

        breakpoints.replace_runtime_breakpoints([
            5.0e-9,
            4.0e-9,
            4.0e-9 + 0.5e-12,
            2.0e-9 + 0.5e-12,
            Value::NAN,
            -1.0,
        ]);

        let runtime_breakpoints = breakpoints
            .runtime_breakpoints
            .iter()
            .map(|time| time.0)
            .collect::<Vec<_>>();
        assert_eq!(runtime_breakpoints, vec![4.0e-9, 5.0e-9]);
        assert_eq!(breakpoints.next_after(3.5e-9), Some(4.0e-9));

        breakpoints.discard_through(4.0e-9);
        let remaining_runtime_breakpoints = breakpoints
            .runtime_breakpoints
            .iter()
            .map(|time| time.0)
            .collect::<Vec<_>>();
        assert_eq!(remaining_runtime_breakpoints, vec![5.0e-9]);
    }

    #[test]
    fn bulk_breakpoint_merge_preserves_existing_points_and_cursor() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0);
        breakpoints.add(10.0);
        breakpoints.add(20.0);
        breakpoints.discard_through(10.0);

        breakpoints.extend([19.5, 15.0, 11.2, 9.5, Value::NAN]);

        assert_eq!(breakpoints.times(), &[10.0, 11.2, 15.0, 20.0]);
        assert_eq!(breakpoints.next_after(10.0), Some(11.2));
        assert!(!breakpoints.at_breakpoint(10.0));
    }

    #[test]
    fn bulk_breakpoint_merge_matches_sorted_individual_insertions() {
        let incoming = [8.8, 9.5, 11.2, 12.0, 15.0, 19.5, 21.2];
        let mut individual = BreakpointManager::new_with_tolerance(1.0);
        let mut bulk = BreakpointManager::new_with_tolerance(1.0);
        for manager in [&mut individual, &mut bulk] {
            manager.add(10.0);
            manager.add(20.0);
        }
        for time in incoming {
            individual.add(time);
        }
        bulk.extend(incoming);

        assert_eq!(bulk.times(), individual.times());
    }

    #[test]
    fn xyce_breakpoint_equality_includes_the_exact_tolerance_boundary() {
        let tolerance = 1.0e-6;
        let mut xyce =
            BreakpointManager::new_with_tolerance_and_policy(tolerance, BreakpointStepPolicy::Xyce);
        let mut ngspice = BreakpointManager::new_with_tolerance_and_policy(
            tolerance,
            BreakpointStepPolicy::Ngspice,
        );
        for manager in [&mut xyce, &mut ngspice] {
            assert!(manager.add(0.0));
        }
        assert!(!xyce.add(tolerance));
        assert!(ngspice.add(tolerance));
        assert!(xyce.at_breakpoint(tolerance));

        let mut bulk =
            BreakpointManager::new_with_tolerance_and_policy(tolerance, BreakpointStepPolicy::Xyce);
        bulk.extend([0.0, tolerance]);
        assert_eq!(bulk.times(), &[0.0]);
    }

    #[test]
    fn limit_step_ignores_non_positive_or_non_finite_inputs() {
        let mut breakpoints = BreakpointManager::new();
        breakpoints.add(10.0);

        for proposed_dt in [0.0, -1.0, Value::INFINITY, Value::NAN] {
            let (dt, lands_on_breakpoint) = breakpoints.limit_step(0.0, proposed_dt);

            if proposed_dt.is_nan() {
                assert!(dt.is_nan());
            } else {
                assert_eq!(dt, proposed_dt);
            }
            assert!(!lands_on_breakpoint);
        }

        let (dt, lands_on_breakpoint) = breakpoints.limit_step(Value::INFINITY, 1.0);

        assert_eq!(dt, 1.0);
        assert!(!lands_on_breakpoint);
    }

    #[test]
    fn discard_through_prevents_t0_breakpoint_from_snapping_startup_steps_backwards() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(2.0e-18);
        breakpoints.add(0.0);
        breakpoints.add(2.0e-6);

        breakpoints.discard_through(0.0);

        assert!(!breakpoints.at_breakpoint(1.0e-18));
        assert_eq!(breakpoints.snap_to_breakpoint(1.0e-18), 1.0e-18);
        assert_eq!(breakpoints.next_after(0.0), Some(2.0e-6));
    }

    #[test]
    fn a_breakpoint_a_floor_or_more_ahead_is_a_step_target_and_not_reached() {
        // ngspice's merge tolerance, ten floors, under a 10 fs floor.
        let floor = 1.0e-14;
        let mut breakpoints = BreakpointManager::new_with_tolerance(10.0 * floor);
        breakpoints.set_step_floor(floor);
        breakpoints.add(4.0e-14);
        breakpoints.replace_runtime_breakpoints([2.0e-13]);

        // Two floors short: the next step's target, and the time keeps its
        // own label.
        assert!(!breakpoints.at_breakpoint(2.0e-14));
        assert_eq!(breakpoints.snap_to_breakpoint(2.0e-14), 2.0e-14);
        assert_eq!(breakpoints.next_after(2.0e-14), Some(4.0e-14));
        assert_eq!(breakpoints.limit_step(2.0e-14, 1.0e-12), (2.0e-14, true));
        // Less than a floor short: no step can end on it, so it is reached.
        assert!(breakpoints.at_breakpoint(3.5e-14));
        assert_eq!(breakpoints.snap_to_breakpoint(3.5e-14), 4.0e-14);
        assert_eq!(breakpoints.next_after(3.5e-14), Some(2.0e-13));
        // A runtime breakpoint follows the same rule.
        assert!(!breakpoints.at_breakpoint(1.8e-13));
        assert_eq!(breakpoints.snap_to_breakpoint(1.8e-13), 1.8e-13);
        assert_eq!(breakpoints.snap_to_breakpoint(1.95e-13), 2.0e-13);
        // Behind a time, the merge tolerance still applies.
        assert!(breakpoints.at_breakpoint(4.0e-14 + 5.0 * floor));
        assert_eq!(
            breakpoints.snap_to_breakpoint(4.0e-14 + 5.0 * floor),
            4.0e-14
        );
    }

    #[test]
    fn a_xyce_schedule_reaches_a_breakpoint_within_its_merge_tolerance_under_any_floor() {
        let mut breakpoints = BreakpointManager::new_with_tolerance_and_policy(
            XYCE_BREAKPOINT_TOLERANCE,
            BreakpointStepPolicy::Xyce,
        );
        // Xyce's floor at 50 ns, under its merge tolerance.
        let floor = crate::numerics::xyce_hard_min_timestep(5.0e-8);
        assert!(floor < XYCE_BREAKPOINT_TOLERANCE / 10.0);
        breakpoints.set_step_floor(floor);
        breakpoints.add(5.0e-8);
        breakpoints.add(1.0e-7);
        // A thousand 50 ps steps from zero: nine floors short of 50 ns.
        let clock = (0..1000).fold(0.0, |time: Value, _| time + 5.0e-11);
        assert!(5.0e-8 - clock > 5.0 * floor && 5.0e-8 - clock < XYCE_BREAKPOINT_TOLERANCE);
        assert!(breakpoints.at_breakpoint(clock));
        assert_eq!(breakpoints.snap_to_breakpoint(clock), 5.0e-8);
        assert_eq!(breakpoints.next_after(clock), Some(1.0e-7));
        // Ahead by more than the tolerance, it is the next step's target.
        let short = 5.0e-8 - 2.0 * XYCE_BREAKPOINT_TOLERANCE;
        assert!(!breakpoints.at_breakpoint(short));
        assert_eq!(breakpoints.next_after(short), Some(5.0e-8));
    }

    #[test]
    fn breakpoint_lookup_preserves_strict_tolerance_and_sorted_tie_breaking() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0);
        breakpoints.add(10.0);
        breakpoints.add(11.0);

        assert!(breakpoints.at_breakpoint(10.5));
        assert_eq!(breakpoints.snap_to_breakpoint(10.5), 10.0);
        assert!(!breakpoints.at_breakpoint(9.0));
        assert_eq!(breakpoints.snap_to_breakpoint(9.0), 9.0);
        assert!(!breakpoints.at_breakpoint(12.0));
        assert_eq!(breakpoints.snap_to_breakpoint(12.0), 12.0);
    }

    #[test]
    fn only_solved_permanent_clocks_establish_schedule_progress() {
        let mut manager = BreakpointManager::new_with_tolerance(1.0);
        manager.add(10.0);
        manager.add(11.0);
        manager.replace_runtime_breakpoints([5.0]);
        assert_eq!(manager.limit_step(0.0, 8.0), (5.0, true));
        manager.mark_breakpoint_solved(5.0);
        assert!(!manager.solved_permanent_at(5.0));
        assert_eq!(manager.limit_step(5.0, 8.0), (5.0, true));
        // Reject the clipped proposal and retry from the same clock.
        assert!(!manager.solved_permanent_at(10.0));
        assert_eq!(manager.limit_step(5.0, 5.0), (5.0, true));
        manager.mark_breakpoint_solved(10.0);
        assert!(manager.solved_permanent_at(10.0));
        assert!(!manager.solved_permanent_at(10.0_f64.next_up()));
        manager.reset();
        assert!(!manager.solved_permanent_at(10.0));
    }

    #[test]
    fn breakpoint_lookup_uses_only_the_unprocessed_permanent_schedule() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0e-12);
        for index in 0..=100_000 {
            breakpoints.add(index as Value * 1.0e-6);
        }

        breakpoints.discard_through(5.0e-2);

        assert!(!breakpoints.at_breakpoint(5.0e-2));
        assert_eq!(breakpoints.snap_to_breakpoint(5.0e-2), 5.0e-2);
        let near_future_knot = 7.5e-2 + 0.25e-12;
        assert!(breakpoints.at_breakpoint(near_future_knot));
        assert_eq!(breakpoints.snap_to_breakpoint(near_future_knot), 7.5e-2);
    }

    #[test]
    fn runtime_breakpoint_lookup_preserves_order_and_strict_tolerance() {
        let mut breakpoints = BreakpointManager::new_with_tolerance(1.0);
        breakpoints.replace_runtime_breakpoints([20.0, 21.0]);

        assert!(breakpoints.at_breakpoint(20.5));
        assert_eq!(breakpoints.snap_to_breakpoint(20.5), 20.0);
        assert!(!breakpoints.at_breakpoint(19.0));
        assert_eq!(breakpoints.snap_to_breakpoint(19.0), 19.0);
        assert!(!breakpoints.at_breakpoint(22.0));
        assert_eq!(breakpoints.snap_to_breakpoint(22.0), 22.0);
    }
}
