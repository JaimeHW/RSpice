//! Where an ideal switch changes inside a step of a locked segment.
//!
//! A segment from a live image (an event-shooting traversal) runs on a
//! locked mesh, and an ideal switch whose control crosses its threshold
//! inside one of its steps is cut there, so the change is dated where it
//! happens and the period map moves it with the state. Every candidate of
//! the cut solves the same step from the same accepted point to a different
//! end, so the step's path is a function of its end time and the crossing is
//! the root of the controls along it. [`SwitchCrossings`] brackets that root
//! between the latest end on each side and takes the next end where the
//! controls' chord crosses, until the two sides are within the step's
//! resolution.
//!
//! The step is accepted at the end short of the crossing, where the switch
//! still holds its state, and the switch changes at the start of the next
//! step, which restarts integration as a breakpoint does: at order one, over
//! a tenth of the step the mesh took there, after which the step to the
//! mesh's target resumes the order held at the landing once the segment's
//! least resolved time is past ([`RESOLVED_SHARE`]). No step then
//! averages the slopes on both sides of the change: a step that ended just
//! past it took the closed slope at its end for the open one it followed,
//! and its trapezoid carried half of the change's saltation into the period
//! map.
//!
//! The order-one step keeps its length as the crossing moves. Its error grows
//! with the square of its length, and one that ran on to the mesh's target,
//! shorter as the crossing came later, carried that change into the period
//! map's derivative, at nodes the switch never touches: 0.4% of an RC's
//! decay on its own control. Where the tenth of the step does not leave room
//! for a step after it before the target, it is halved until it does, and
//! keeps that length, however short: a landing on a point of the mesh may
//! have a step a thousand times longer before it than after it.
//!
//! A switch that closes on a capacitance charges it in `Ron·C`, under a
//! picosecond for 20 mohm and a diode's 30 pF. One order-one step of 2.7 ps
//! left a tenth of the 10 V jump, which the trapezoid carried on from point
//! to point, its sign alternating, until its steps were shorter than the
//! charging itself, and the orbit's certificate halved every step of the
//! period five times to see it gone. Nothing that fast is the orbit's to
//! resolve, so order one, which damps it, holds through the steps that begin
//! within the least resolved time of the change.
//!
//! One of those steps alone changes its length with the crossing: the one
//! from the last point that moves with it to the first the mesh holds. It
//! takes the order held at the landing, whose error in the derivative falls
//! with the square of its length. At order one that error is as long as the
//! step: where a switch opened on a diode's capacitance the node slews at
//! 11 V/ns, and a step of 1.8 ps left the gain from a buck converter's
//! control 0.08% high however fine the rest of the mesh. The order-one steps
//! before it, [`DAMPING_STEPS`] of one length, damp the change first.
//!
//! A cut once accepted every candidate that fell short of the crossing, each
//! closer than the last: steps a solver floor long, whose trapezoid turned
//! roundoff into the derivative history the next step integrated, so the
//! period map moved by 5e-8 V between iterates 1e-5 V apart and its
//! linearization could not be certified.
//!
//! A logic code model that event shooting carries (a gate, Schmitt trigger,
//! flip-flop or counter) decides at each step from where its inputs stand
//! against their thresholds, and dates the change by interpolating the input
//! across the step it found it in. Its inputs are controls of the search
//! too, after the switches: each input level whose crossing would change
//! the model's decision ([`crate::xspice::CodeModel::event_thresholds`]).
//! The step is landed short of the crossing, the model sees it at the start
//! of the next step, and its output edge follows from there.

use crate::Value;
use crate::circuit::CircuitData;

/// How many ends a search may try before it lands on the latest end short of
/// the crossing, however far from it that still is.
const SEARCH_ENDS: usize = 64;

/// The first step from a landing is this fraction of the step the mesh took
/// across the crossing, as ngspice's `dctran.c` takes the first step after a
/// breakpoint at a tenth of the step it saved.
const RESTART_FRACTION: Value = 0.1;

/// How many order-one steps leave a landing where the first is shorter than
/// the least time the segment resolves. They damp what that first step leaves
/// of a jump before a step of the order held at the landing carries it on.
/// Their number is the same however far the mesh's next point is: one that
/// followed the room there changed as a crossing moved past a point of the
/// mesh, and the period map jumped.
const DAMPING_STEPS: u8 = 3;

/// The least time a segment tells apart, as a share of its span.
pub(in crate::engine) const RESOLVED_SHARE: Value = 1.0e-6;

/// The least time a crossing search tells apart at `time`, but for the
/// resolution its step asks for: sixteen of the last places of `time`. A
/// search whose two sides lie within two of these has met.
pub(in crate::engine) fn least_resolution(time: Value) -> Value {
    16.0 * Value::EPSILON * time.abs()
}

/// The `index`th ideal switch's control, voltage switches first, in circuit
/// order: at a candidate as the crossing reads it, else as the solution
/// holds it. A switch that is not ideal reads NaN, which crosses nothing.
pub(super) fn switch_control(
    circuit: &CircuitData,
    solution: &[Value],
    index: usize,
    candidate: bool,
) -> Value {
    let control = match index.checked_sub(circuit.vswitches.len()) {
        None => circuit.vswitches[index].crossing_control(solution, candidate),
        Some(index) => circuit.iswitches[index].crossing_control(solution, candidate),
    };
    control.unwrap_or(Value::NAN)
}

pub(super) fn switch_count(circuit: &CircuitData) -> usize {
    circuit.vswitches.len() + circuit.iswitches.len()
}

/// Whether a free-running transient dates the `index`th ideal switch's
/// changes; see [`crate::device::VoltageSwitch::undated`].
pub(super) fn switch_dates_changes(circuit: &CircuitData, index: usize) -> bool {
    match index.checked_sub(circuit.vswitches.len()) {
        None => circuit.vswitches[index].dates_changes(),
        Some(index) => circuit.iswitches[index].dates_changes(),
    }
}

/// The fraction of the chord from `from` to `to` at which the `index`th
/// ideal switch's control crosses the threshold that changes its accepted
/// state.
pub(super) fn crossing(
    circuit: &CircuitData,
    index: usize,
    from: Value,
    to: Value,
) -> Option<Value> {
    match index.checked_sub(circuit.vswitches.len()) {
        None => circuit.vswitches[index].crossing_fraction(from, to),
        Some(index) => circuit.iswitches[index].crossing_fraction(from, to),
    }
}

/// Whether every ideal switch keeps its state on the way from the accepted
/// point `accepted` to `candidate`, to which the circuit's devices have moved.
pub(super) fn switches_hold(
    circuit: &CircuitData,
    accepted: &[Value],
    candidate: &[Value],
) -> bool {
    !circuit.ideal_switch_stepped_since_accepted()
        && (0..switch_count(circuit)).all(|index| {
            let from = switch_control(circuit, accepted, index, false);
            let to = switch_control(circuit, candidate, index, true);
            crossing(circuit, index, from, to).is_none()
        })
}

/// A logic input level whose crossing changes a code model's decision:
/// the nodes whose difference is the input, the level and the way it must
/// cross.
struct LogicControl {
    nodes: (usize, usize),
    level: Value,
    rising: Option<bool>,
}

/// Every control of a locked step's search: the ideal switches, in
/// [`switch_control`] order, then the logic inputs, read from the accepted
/// state the step leaves.
struct Controls<'c> {
    circuit: &'c CircuitData,
    switches: usize,
    logic: Vec<LogicControl>,
}

impl<'c> Controls<'c> {
    fn of(circuit: &'c CircuitData) -> Self {
        let logic = circuit
            .xspice_instances
            .iter()
            .flat_map(|instance| instance.event_controls())
            .map(|(nodes, level, rising)| LogicControl {
                nodes,
                level,
                rising,
            })
            .collect();
        Self {
            circuit,
            switches: switch_count(circuit),
            logic,
        }
    }

    fn count(&self) -> usize {
        self.switches + self.logic.len()
    }

    /// The `index`th control in `solution`; see [`switch_control`].
    fn value(&self, solution: &[Value], index: usize, candidate: bool) -> Value {
        match index.checked_sub(self.switches) {
            None => switch_control(self.circuit, solution, index, candidate),
            Some(index) => {
                let voltage = |node: usize| match node.checked_sub(1) {
                    None => 0.0,
                    Some(row) => solution.get(row).copied().unwrap_or(Value::NAN),
                };
                let (pos, neg) = self.logic[index].nodes;
                voltage(pos) - voltage(neg)
            }
        }
    }

    /// The fraction of the chord from `from` to `to` at which the `index`th
    /// control crosses the level that changes its device; see [`crossing`].
    fn crossing(&self, index: usize, from: Value, to: Value) -> Option<Value> {
        let Some(logic) = index.checked_sub(self.switches) else {
            return crossing(self.circuit, index, from, to);
        };
        let LogicControl { level, rising, .. } = self.logic[logic];
        let up = from < level && to >= level;
        let down = from >= level && to < level;
        let crosses = match rising {
            Some(true) => up,
            Some(false) => down,
            None => up || down,
        };
        (crosses && from != to).then(|| ((level - from) / (to - from)).clamp(0.0, 1.0))
    }

    /// The `index`th control in `solution`, or NaN, which crosses nothing,
    /// for one that changed at the landing the step leaves (`crossed`): its
    /// crossing is the step's start.
    fn read(
        &self,
        crossed: Option<&[bool]>,
        solution: &[Value],
        index: usize,
        candidate: bool,
    ) -> Value {
        if crossed.is_some_and(|crossed| crossed.get(index).copied().unwrap_or(false)) {
            Value::NAN
        } else {
            self.value(solution, index, candidate)
        }
    }

    /// The fraction of the chord from `short` to `past`, the search's ends
    /// either side of a crossing, at which the control that dates the
    /// crossing crosses: of those that cross from `start` to `past`, the one
    /// whose own path, at the pace it took from `start` to `short`, reaches
    /// its level soonest, as a landing is dated. A control that another one's
    /// change carries across had not moved toward its level by `short`, and
    /// its jump between the ends says nothing of where the crossing lies:
    /// taken as the earliest chord, a buck's flip-flop output, which its
    /// reset input's crossing carries, held the search to 1% of its bracket
    /// an end, and it ran out of ends. A control that rests on its level at
    /// `short` crosses just past it and waits no time; a chord along a
    /// straight path lands there. With no control on its way, the earliest
    /// is taken.
    fn dating(
        &self,
        start: impl Fn(usize) -> Value,
        short: &[Value],
        past: &[Value],
    ) -> Option<Value> {
        (0..self.count())
            .filter(|&index| self.crossing(index, start(index), past[index]).is_some())
            .filter_map(|index| {
                let fraction = self
                    .crossing(index, short[index], past[index])
                    .unwrap_or(0.0);
                let wait = fraction * (past[index] - short[index]) / (short[index] - start(index));
                (wait >= 0.0 && wait.is_finite()).then_some((wait, fraction))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, fraction)| fraction)
            .or_else(|| self.earliest(|index| short[index], |index| past[index]))
    }

    /// The earliest such fraction over every control.
    fn earliest(
        &self,
        from: impl Fn(usize) -> Value,
        to: impl Fn(usize) -> Value,
    ) -> Option<Value> {
        (0..self.count())
            .filter_map(|index| self.crossing(index, from(index), to(index)))
            .reduce(Value::min)
    }
}

/// One end of the bracket: its time and the switches' controls there.
#[derive(Clone)]
struct End {
    time: Value,
    controls: Vec<Value>,
}

/// The bracketed search for a crossing inside the step from the accepted
/// point `from`.
struct Search {
    from: Value,
    /// The latest end short of the crossing; the accepted point until one is
    /// found.
    before: Option<End>,
    /// The latest end past it.
    after: End,
    /// The latest end past it whose step converged.
    past: Option<End>,
    /// Whether the side kept last was `after`.
    kept_after: bool,
    /// The end the next attempt solves to.
    target: Value,
    /// How close the two sides must come.
    resolution: Value,
    ends: usize,
    /// Whether `target` is the end short of the crossing, solved again to
    /// land there.
    closing: bool,
    /// How far before the end short of the crossing the latest re-solve
    /// lies: zero until that end crosses after all, then doubled with every
    /// re-solve that crosses too ([`SwitchCrossings::back_off`]).
    backed: Value,
}

/// The accepted point a crossing was landed short of.
struct Landing {
    time: Value,
    /// The accepted point the step into it left.
    start: Value,
    /// Which switches, in [`switch_control`] order, change at the start of
    /// the step from it. The search leaves them out of that step: their
    /// crossing is its start.
    crossed: Vec<bool>,
    /// The control whose crossing the landing is, which the others that
    /// change there follow.
    dated_by: Option<usize>,
    /// That control's nodes, when it is a logic input.
    dated_logic: Option<(usize, usize)>,
    /// How many of the controls are switches.
    switches: usize,
    /// Where the order-one steps that leave it end, each a fixed interval
    /// after it, short of the target the step after them runs to. Empty where
    /// the first runs to the target itself.
    moving: Vec<Value>,
    /// The integration order the steps after the order-one steps resume.
    order: Option<u8>,
    /// Where the latest of the steps that leave it begins, after the first:
    /// an order-one step, or the one to the first point that does not move.
    leaving: Option<Value>,
}

impl Landing {
    /// Whether the step from `from` to `to` is one of those that leave the
    /// landing and end a fixed interval after it.
    fn moves_to(&self, from: Value, to: Value) -> bool {
        std::iter::once(&self.time)
            .chain(&self.moving)
            .zip(&self.moving)
            .any(|(&start, &end)| start == from && end == to)
    }
}

/// The crossings of one locked segment: the search inside the step from the
/// latest accepted point, and the crossing that point was landed short of.
#[derive(Default)]
pub(super) struct SwitchCrossings {
    search: Option<Search>,
    landing: Option<Landing>,
    /// The landing a crossing within the step that leaves it replaced: that
    /// step still starts at the instant it dated.
    left: Option<Landing>,
    /// The least time the segment resolves.
    resolved: Value,
}

/// What a candidate of a locked step leaves the search to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitchCrossingStep {
    /// The candidate changes no switch inside it, or ends a resolution short
    /// of a change: accept it.
    Accept,
    /// Solve the step again to [`SwitchCrossings::target`].
    Retry,
}

/// The next estimate between `lower` and `upper` at chord fraction
/// `fraction`: halfway toward the side kept last when the same side is kept
/// twice running, so the chord cannot stall against an end far from the
/// crossing. Kept a resolution inside both sides.
fn estimate(
    (lower, upper): (Value, Value),
    fraction: Option<Value>,
    toward: Option<Value>,
    resolution: Value,
) -> Value {
    let chord = fraction.map_or(0.5 * (lower + upper), |fraction| {
        lower + fraction * (upper - lower)
    });
    let estimate = toward.map_or(chord, |stale| 0.5 * (chord + stale));
    estimate.clamp(lower + resolution, upper - resolution)
}

impl SwitchCrossings {
    /// The crossings of a locked segment as long as `span`.
    pub(super) fn over(span: Value) -> Self {
        Self {
            resolved: RESOLVED_SHARE * span,
            ..Self::default()
        }
    }

    /// Back off from the end short of the crossing that `search` closed on,
    /// whose re-solve from `t` to `step_time`, with `controls` there,
    /// crossed after all.
    ///
    /// Newton leaves a control anywhere within its tolerance of the exact
    /// value. So an end where the control lies within that tolerance of its
    /// level can be solved short once and past once, as the iterate it
    /// starts from falls. Let δ be the time the control takes to move by
    /// that tolerance.
    /// - The end the search closed on was solved both ways, so it lies within
    ///   δ of the crossing.
    /// - An end more than 2δ before that end lies more than δ before the
    ///   crossing. There the control is short of its level by more than the
    ///   tolerance, so the end is solved short whatever Newton converges to.
    /// - The back-off solves the end a resolution before the closed-on end,
    ///   then two, four and so on. Since each try doubles the last, the first
    ///   end it is sure to find short lies less than 4δ before the closed-on
    ///   end, and within 5δ of the crossing, or a resolution when δ is
    ///   shorter.
    ///
    /// The search lands on the first end found short. A landing on the end
    /// that crossed would leave the switch changed inside the accepted step,
    /// whose trapezoid averages the slopes either side of the change over
    /// the whole step. A back-off that reaches within two resolutions of the
    /// step's start dates the change there, as a crossing within a resolution
    /// of the accepted point is.
    fn back_off(
        &mut self,
        mut search: Search,
        t: Value,
        (step_time, controls): (Value, Vec<Value>),
    ) -> SwitchCrossingStep {
        let resolution = search.resolution;
        let Some(closed_on) = search.before.as_ref().map(|end| end.time) else {
            return SwitchCrossingStep::Accept;
        };
        if step_time - t < 2.0 * resolution {
            return SwitchCrossingStep::Accept;
        }
        search.backed = if search.backed > 0.0 {
            2.0 * search.backed
        } else {
            resolution
        };
        search.target = (closed_on - search.backed).max(t + resolution);
        search.after = End {
            time: step_time,
            controls,
        };
        search.ends += 1;
        self.search = Some(search);
        SwitchCrossingStep::Retry
    }

    /// The end the next attempt from `t` solves to, while a search from `t`
    /// runs.
    pub(super) fn target(&self, t: Value) -> Option<Value> {
        self.search
            .as_ref()
            .filter(|search| search.from == t && search.target > t)
            .map(|search| search.target)
    }

    /// Whether the point accepted at `t` was landed short of a crossing, so
    /// the step from it restarts integration.
    pub(super) fn landed_at(&self, t: Value) -> bool {
        self.landing
            .as_ref()
            .is_some_and(|landing| landing.time == t)
    }

    /// The landing at `from`, which the next one may have replaced once the
    /// step from it was accepted.
    fn landing_at(&self, from: Value) -> Option<&Landing> {
        [&self.landing, &self.left]
            .into_iter()
            .flatten()
            .find(|landing| landing.time == from)
    }

    /// The switch whose crossing dated the start of the step from `from`,
    /// when that point is a landing.
    pub(super) fn dated_by(&self, from: Value) -> Option<usize> {
        self.landing_at(from)
            .and_then(|landing| landing.dated_by.filter(|&index| index < landing.switches))
    }

    /// The nodes across the logic input whose crossing dated the start of
    /// the step from `from`, when that point is a landing a logic input's
    /// crossing dated.
    pub(super) fn dated_logic(&self, from: Value) -> Option<(usize, usize)> {
        self.landing_at(from)
            .and_then(|landing| landing.dated_logic)
    }

    /// Hold `order`, the integration order at the landing at `t`, for the
    /// steps after the order-one steps that leave it.
    pub(super) fn hold_order(&mut self, t: Value, order: u8) {
        if let Some(landing) = self.landing.as_mut().filter(|landing| landing.time == t) {
            landing.order = Some(landing.order.map_or(order, |held| held.max(order)));
        }
    }

    /// The order of the step after the one from `from` to `to`, when that one
    /// is an order-one step that left a landing or followed one that did:
    /// order one within the least resolved time of the landing, and the order
    /// held there after it, and for the step from the last point that moves
    /// with the landing.
    pub(super) fn next_order(&mut self, from: Value, to: Value) -> Option<u8> {
        let resolved = self.resolved;
        let landing = self
            .landing
            .as_mut()
            .filter(|landing| landing.time == from || landing.leaving == Some(from))?;
        let leaving = landing.moving.contains(&to) || to < landing.time + resolved;
        landing.leaving = leaving.then_some(to);
        if leaving && landing.moving.last() != Some(&to) {
            Some(1)
        } else {
            landing.order
        }
    }

    /// The end of the order-one step from `t`, a landing or a point that
    /// moves with one, toward `target`: a tenth of the step from the landing
    /// step's start to `target`, halved until it and a step as long after it
    /// fit before `target`. Where that is shorter than the least resolved
    /// time, [`DAMPING_STEPS`] as long as each other leave the landing in its
    /// place, with room for one more. `None` where the step from `t` runs on
    /// to `target`.
    pub(super) fn restart_target(&mut self, t: Value, target: Value) -> Option<Value> {
        let resolved = self.resolved;
        let landing = self.landing.as_mut()?;
        if landing.time == t {
            let mut interval = RESTART_FRACTION * (target - landing.start);
            let steps = if interval < resolved {
                DAMPING_STEPS
            } else {
                1
            };
            let shortest = least_resolution(t);
            while Value::from(steps + 1) * interval > target - t && interval >= shortest {
                interval *= 0.5;
            }
            landing.moving.clear();
            if interval >= shortest {
                let ends = (1..=steps).map(|step| t + Value::from(step) * interval);
                landing.moving.extend(ends);
            }
        }
        landing
            .moving
            .iter()
            .copied()
            .find(|&end| end > t)
            .filter(|&end| end < target && landing.moves_to(t, end))
    }

    /// How far the end of the step from `from` to `to` moves with the landing
    /// before it: an order-one step from the landing, or from a point that
    /// moves with it, cut short of its target, ends a fixed interval after
    /// it. Every other end is where the mesh put it.
    pub(super) fn follows(&self, from: Value, to: Value) -> Value {
        let follows = (self.landing.as_ref()).is_some_and(|landing| landing.moves_to(from, to));
        if follows { 1.0 } else { 0.0 }
    }

    /// Which controls changed at the landing at `t`, which the step from it
    /// leaves out.
    fn crossed_at(&self, t: Value) -> Option<Vec<bool>> {
        self.landing
            .as_ref()
            .filter(|landing| landing.time == t)
            .map(|landing| landing.crossed.clone())
    }

    /// Take the step from the accepted point (`t`, `accepted`) to
    /// `step_time`, whose Newton failed with `iterate` its latest, for one
    /// past a crossing, when the iterate carries a control across its
    /// threshold or a search from `t` is under way, and halve it toward the
    /// side short of the crossing. Whether the next attempt is the search's.
    ///
    /// A logic output with no delay that feeds back to its own input inside
    /// the step changes its decision from one iterate to the next: a 555's
    /// threshold comparator trips, its latch starts the discharge, and the
    /// discharge pulls the threshold back under the trip point, so Newton
    /// cycles through the same six iterates. A free run cuts its step until
    /// the change and its consequences fall in separate steps; a locked one
    /// keeps its steps, and the search that would cut them reads only a
    /// candidate that converged. Halving reaches one that does, short of the
    /// crossing or just past it, and the search lands there as it would
    /// have.
    ///
    /// Just past the crossing there may be no such end. A phase detector
    /// pumping the loop filter that tunes the oscillator feeding it stops
    /// once its input crosses, and stopping moves that input back by what the
    /// pump adds over the step's end: 5e-8 V for a 0.47 ns step of a PLL. An
    /// end within that band past the crossing has no solution with the pump
    /// on or off, and halving toward the end short of the crossing meets it
    /// with no end past the crossing between. Once the sides have met, or the
    /// search has tried every end it may, the step lands on the end short of
    /// the crossing, as it does when the end past it converged.
    pub(super) fn fail(
        &mut self,
        circuit: &CircuitData,
        (t, accepted): (Value, &[Value]),
        (step_time, iterate): (Value, &[Value]),
        resolution: Value,
    ) -> bool {
        let controls_of = Controls::of(circuit);
        let landed = self.crossed_at(t);
        let read = |solution: &[Value], index: usize, at_candidate: bool| {
            controls_of.read(landed.as_deref(), solution, index, at_candidate)
        };
        let current = self.search.take().filter(|search| search.from == t);
        let crosses = controls_of
            .earliest(
                |index| read(accepted, index, false),
                |index| read(iterate, index, true),
            )
            .is_some();
        if current.is_none() && !crosses {
            return false;
        }
        let before = current.as_ref().and_then(|search| search.before.as_ref());
        let lower = before.map_or(t, |end| end.time);
        let (resolution, ends) = current
            .as_ref()
            .map_or((resolution.max(least_resolution(step_time)), 0), |search| {
                (search.resolution, search.ends)
            });
        let after = End {
            time: step_time,
            controls: (0..controls_of.count())
                .map(|index| read(iterate, index, true))
                .collect(),
        };
        if ends >= SEARCH_ENDS || step_time - lower < 2.0 * resolution {
            let Some(mut search) = current.filter(|search| search.before.is_some()) else {
                return false;
            };
            // An end past the crossing whose step converged dates it, unless
            // this iterate carries a control across itself.
            if crosses {
                search.after = after;
            } else if let Some(past) = search.past.clone() {
                search.after = past;
            }
            search.target = lower;
            search.closing = true;
            search.ends = ends + 1;
            self.search = Some(search);
            return true;
        }
        let (before, past) = current.map_or((None, None), |search| (search.before, search.past));
        self.search = Some(Search {
            from: t,
            target: estimate((lower, step_time), None, None, resolution),
            before,
            after,
            past,
            kept_after: true,
            resolution,
            ends: ends + 1,
            closing: false,
            backed: 0.0,
        });
        true
    }

    /// Advance the search with the candidate `candidate` of the step from
    /// the accepted point (`t`, `accepted`) to `step_time`.
    ///
    /// A candidate that carries a control across its threshold relative to
    /// the accepted point becomes the end past the crossing; one that does
    /// not becomes the end short of it, when the search chose its end. Once
    /// the two sides are within two resolutions, no end between them is a
    /// resolution from both, and the step is accepted at the side short of
    /// the crossing, solved again if the latest candidate was past it. So it
    /// is once the search has tried [`SEARCH_ENDS`] ends, wherever between
    /// the sides the crossing lies: no switch changes inside an accepted
    /// step, whose trapezoid would average the slopes either side of the
    /// change over the whole step. A re-solve of that end that crosses after
    /// all backs off from it to an end short of the crossing
    /// ([`Self::back_off`]).
    ///
    /// An end may hold a control on its threshold exactly. The switch changes
    /// past the threshold, not on it, so that end is short of the crossing,
    /// but no chord from it crosses, and the search halves the bracket there.
    /// Candidates once read against such an end, so none crossed again, and
    /// the search closed on whatever end past the crossing it had, with the
    /// change inside the step.
    pub(super) fn advance(
        &mut self,
        circuit: &CircuitData,
        (t, accepted): (Value, &[Value]),
        (step_time, candidate): (Value, &[Value]),
        resolution: Value,
    ) -> SwitchCrossingStep {
        let controls_of = Controls::of(circuit);
        let landed = self.crossed_at(t);
        let read = |solution: &[Value], index: usize, at_candidate: bool| {
            controls_of.read(landed.as_deref(), solution, index, at_candidate)
        };
        let current = self.search.take().filter(|search| search.from == t);
        let before = current.as_ref().and_then(|search| search.before.as_ref());
        let lower = before.map_or(t, |end| end.time);
        let start = |index: usize| read(accepted, index, false);
        let to = |index: usize| read(candidate, index, true);
        let controls = || -> Vec<Value> { (0..controls_of.count()).map(to).collect() };
        if let Some(from_start) = controls_of.earliest(start, to) {
            // The end short of the crossing, solved again to land on, crossed
            // after all.
            if current.as_ref().is_some_and(|search| search.closing) {
                let search = current.expect("a closing search");
                return self.back_off(search, t, (step_time, controls()));
            }
            let fraction = before.map_or(Some(from_start), |end| {
                controls_of.dating(start, &end.controls, &controls())
            });
            let (resolution, ends, repeated) = current.as_ref().map_or(
                (resolution.max(least_resolution(step_time)), 0, false),
                |search| (search.resolution, search.ends, search.kept_after),
            );
            // The sides have met, or the search has tried every end it may:
            // solve the end short of the crossing again and land there. A
            // crossing within a resolution of the accepted point is dated
            // there already.
            let closing = step_time - lower < 2.0 * resolution || ends >= SEARCH_ENDS;
            let target = if closing {
                match before {
                    Some(end) => end.time,
                    None => return SwitchCrossingStep::Accept,
                }
            } else {
                estimate(
                    (lower, step_time),
                    fraction,
                    repeated.then_some(lower),
                    resolution,
                )
            };
            let after = End {
                time: step_time,
                controls: controls(),
            };
            self.search = Some(Search {
                from: t,
                before: current.and_then(|search| search.before),
                past: Some(after.clone()),
                after,
                kept_after: true,
                target,
                resolution,
                ends: ends + 1,
                closing,
                backed: 0.0,
            });
            return SwitchCrossingStep::Retry;
        }
        // A candidate short of the crossing that the search did not ask for,
        // or the end past it solved again and no longer past it, is the step.
        let Some(mut current) =
            current.filter(|search| search.target == step_time && step_time < search.after.time)
        else {
            return SwitchCrossingStep::Accept;
        };
        let before = End {
            time: step_time,
            controls: controls(),
        };
        let upper = current.after.time;
        if current.closing
            || current.ends >= SEARCH_ENDS
            || upper - step_time < 2.0 * current.resolution
        {
            let crossed: Vec<bool> = (0..controls_of.count())
                .map(|index| {
                    controls_of
                        .crossing(index, start(index), current.after.controls[index])
                        .is_some()
                })
                .collect();
            // Several switches change at one instant when they read one
            // control, or when one of them changes the others' controls. The
            // instant is the one's whose own path was about to reach its
            // threshold: what another switch's change carries across is still
            // far from it.
            let dated_by = (0..controls_of.count())
                .filter(|&index| crossed[index])
                .map(|index| {
                    let (from, now) = (start(index), before.controls[index]);
                    let past = current.after.controls[index];
                    let left = controls_of.crossing(index, now, past).unwrap_or(0.0) * (past - now);
                    let wait = left / (now - from) * (step_time - t);
                    (if wait >= 0.0 { wait } else { Value::INFINITY }, index)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, index)| index);
            // A landing in the steps that leave another one takes over the
            // order that one held.
            let order = self
                .landing
                .as_ref()
                .filter(|landing| landing.time == t || landing.leaving == Some(t))
                .and_then(|landing| landing.order);
            let dated_logic = dated_by
                .and_then(|index| index.checked_sub(controls_of.switches))
                .map(|index| controls_of.logic[index].nodes);
            self.left = self.landing.take().filter(|landing| landing.time == t);
            self.landing = Some(Landing {
                time: step_time,
                start: t,
                crossed,
                dated_by,
                dated_logic,
                switches: controls_of.switches,
                moving: Vec::new(),
                order,
                leaving: None,
            });
            return SwitchCrossingStep::Accept;
        }
        let fraction = controls_of.dating(start, &before.controls, &current.after.controls);
        current.target = estimate(
            (step_time, upper),
            fraction,
            (!current.kept_after).then_some(upper),
            current.resolution,
        );
        current.before = Some(before);
        current.kept_after = false;
        current.ends += 1;
        self.search = Some(current);
        SwitchCrossingStep::Retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Engine, SimulationConfig};

    /// Run the search over a step from 0 to `end` along which the controls
    /// of S1 and S2 are `controls`, and return the accepted end, which of the
    /// two change there and which one dates it.
    fn land_two(
        end: Value,
        controls: impl Fn(Value) -> [Value; 2],
    ) -> (Value, Vec<bool>, Option<usize>) {
        land_failing(end, controls, |_| true)
    }

    /// [`land_two`], with Newton failing on every candidate ending where
    /// `converges` says not, its latest iterate the controls there.
    fn land_failing(
        end: Value,
        controls: impl Fn(Value) -> [Value; 2],
        converges: impl Fn(Value) -> bool,
    ) -> (Value, Vec<bool>, Option<usize>) {
        land_resolved(end, 1.0e-9, controls, converges)
    }

    /// [`land_failing`], with the search resolving `resolution`, or the
    /// least time it can tell apart, whichever is the longer.
    fn land_resolved(
        end: Value,
        resolution: Value,
        controls: impl Fn(Value) -> [Value; 2],
        converges: impl Fn(Value) -> bool,
    ) -> (Value, Vec<bool>, Option<usize>) {
        let netlist = crate::Netlist::parse(
            "switches\nvc c 0 1\nvd d 0 1\nvb b 0 1\ns1 b x c 0 swm on\ns2 b x d 0 swm on\n\
             rx x 0 1k\n.model swm sw vt=0.5 vh=0.25 ron=1 roff=1meg\n.end\n",
        )
        .expect("the deck parses");
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("the circuit builds");
        let nodes = ["c", "d"].map(|name| circuit.get_node_by_name(name).expect("a node") - 1);
        let solution = |time: Value| {
            let mut solution = vec![0.0; circuit.matrix_size()];
            for (node, control) in nodes.into_iter().zip(controls(time)) {
                solution[node] = control;
            }
            solution
        };
        let accepted = solution(0.0);
        let mut search = SwitchCrossings::default();
        let mut time = end;
        for _ in 0..2 * SEARCH_ENDS {
            let candidate = solution(time);
            if !converges(time) {
                assert!(
                    search.fail(&circuit, (0.0, &accepted), (time, &candidate), resolution),
                    "the search gives up the step failing to {time}"
                );
                time = search.target(0.0).expect("a shorter attempt");
                continue;
            }
            match search.advance(&circuit, (0.0, &accepted), (time, &candidate), resolution) {
                SwitchCrossingStep::Accept => {
                    let crossed = search
                        .landing
                        .as_ref()
                        .filter(|landing| landing.time == time)
                        .map_or_else(Vec::new, |landing| landing.crossed.clone());
                    return (time, crossed, search.dated_by(time));
                }
                SwitchCrossingStep::Retry => time = search.target(0.0).unwrap_or(end),
            }
        }
        panic!("the search did not end");
    }

    /// [`land_two`] with S2 at rest: the accepted end, and whether S1 changes
    /// there.
    fn land(end: Value, control: impl Fn(Value) -> Value) -> (Value, bool) {
        let (time, crossed, _) = land_two(end, |time| [control(time), 1.0]);
        (time, crossed.first().copied().unwrap_or(false))
    }

    /// S1 opens where its control falls through 0.25.
    #[test]
    fn a_step_lands_just_short_of_the_threshold() {
        let (time, changes) = land(1.0, |time| 0.3 - 0.1 * time * (1.0 + time));
        let crossing = 0.5 * (3.0_f64.sqrt() - 1.0);
        assert!(time <= crossing && crossing - time <= 2.0e-9, "{time}");
        assert!(changes);
    }

    /// S2 opens where its own control falls through 0.25, and that takes S1's
    /// down with it. Both change at the landing, and S2 dates it, though S1
    /// comes first in the circuit.
    #[test]
    fn a_landing_is_dated_by_the_switch_that_crosses_by_itself() {
        let (time, crossed, dated_by) = land_two(1.0, |time| {
            let control = 0.3 - 0.1 * time;
            [
                if control < 0.25 {
                    0.0
                } else {
                    0.9 + 0.1 * control
                },
                control,
            ]
        });
        assert!(time <= 0.5 && 0.5 - time <= 2.0e-9, "{time}");
        assert_eq!((crossed, dated_by), (vec![true, true], Some(1)));
    }

    /// S1's control rests 0.0025 above the level that opens it and falls to
    /// -1 where the step reaches 0.375, as a flip-flop's output does when
    /// another input's crossing makes it jump, with no control on its way
    /// there to date the crossing. The chord across the jump puts each end a
    /// fifth of a percent into the bracket, and at the least time the search
    /// can tell apart it tries every end it may before its sides meet. It
    /// lands at its end short of the crossing, where S1 still holds, and S1
    /// opens at the start of the next step. It used to keep its last end,
    /// here 1.2e-11 past the crossing, so S1 opened inside the accepted step
    /// with no restart after it.
    #[test]
    fn a_search_that_runs_out_of_ends_lands_short_of_the_crossing() {
        let candidates = std::cell::Cell::new(0);
        let (time, crossed, _) = land_resolved(
            1.0,
            0.0,
            |time| {
                candidates.set(candidates.get() + 1);
                [if time < 0.375 { 0.2525 } else { -1.0 }, 1.0]
            },
            |_| true,
        );
        assert!(
            candidates.get() > SEARCH_ENDS,
            "the search tries every end it may: {}",
            candidates.get()
        );
        assert!(time < 0.375, "the step ends short of the crossing: {time}");
        assert_eq!(crossed.first(), Some(&true), "S1 opens at the landing");
    }

    /// S2's control falls through 0.25 at 0.5, and its change carries S1's
    /// from just above that level to -1, as a flip-flop's reset input
    /// carries its output and the switch that output drives. The search
    /// follows S2, whose own path crosses, not the jump of S1, whose chord
    /// says nothing of where the crossing lies. S2's chord meets the crossing
    /// at the search's second end, where S2 rests on its level exactly and
    /// crosses just past it. The search solves:
    /// - the step's own end;
    /// - the first chord's end, from the step's start, where only the
    ///   earliest crossing says anything;
    /// - the crossing's end;
    /// - an end halfway toward the end past the crossing, as the side kept
    ///   twice running asks;
    /// - an end one resolution past the crossing;
    /// - the crossing's end again, where it lands.
    ///
    /// Following S1's chord, the search ran out of ends and landed 5e-13
    /// short of the crossing. Taking S1's chord once S2 rested on its level,
    /// it solved ten ends.
    #[test]
    fn a_search_follows_the_control_whose_own_path_crosses() {
        let candidates = std::cell::Cell::new(0);
        let (time, crossed, dated_by) = land_resolved(
            1.0,
            0.0,
            |time| {
                candidates.set(candidates.get() + 1);
                let own = 0.3 - 0.1 * time;
                [if own < 0.25 { -1.0 } else { 0.2525 }, own]
            },
            |_| true,
        );
        // The least time the search tells apart at the step's end.
        let resolution = 16.0 * Value::EPSILON;
        assert!(time <= 0.5 && 0.5 - time <= 2.0 * resolution, "{time}");
        assert_eq!((crossed, dated_by), (vec![true, true], Some(1)));
        assert!(
            candidates.get() <= 7,
            "the accepted point and six ends: {}",
            candidates.get()
        );
    }

    /// S1's control falls through 0.25 on its own path, as in
    /// [`a_step_lands_just_short_of_the_threshold`], but over the last 1e-8
    /// before the crossing Newton leaves it within its tolerance of the
    /// level. An end there solved a second time, as the search solves again
    /// the end it closes on, comes out just past the level, and so does every
    /// end there solved after that, from the iterate past it.
    ///
    /// The search backs off from the end it closed on by one resolution,
    /// then two, four, eight and sixteen. It lands on the first end short of
    /// the band, and S1 opens there. The closed-on end lies within two
    /// resolutions of the crossing, and the first back-off past the band is
    /// less than twice the band. So the landing lies more than 1e-8 and less
    /// than 2e-8 plus two resolutions before the crossing. Landing on the
    /// end that crossed would have left S1 changed inside the step.
    #[test]
    fn a_re_solve_that_crosses_after_all_backs_off_short_of_the_crossing() {
        let crossing = 0.5 * (3.0_f64.sqrt() - 1.0);
        let (band, resolution) = (1.0e-8, 1.0e-9);
        let solved = std::cell::RefCell::new(Vec::new());
        let past = std::cell::Cell::new(false);
        let (time, crossed, _) = land_resolved(
            1.0,
            resolution,
            |time| {
                let again = solved.borrow().contains(&time);
                solved.borrow_mut().push(time);
                let in_band = time < crossing && crossing - time <= band;
                past.set(past.get() || (in_band && again));
                let control = if in_band && past.get() {
                    0.25 - 1.0e-12
                } else {
                    0.3 - 0.1 * time * (1.0 + time)
                };
                [control, 1.0]
            },
            |_| true,
        );
        assert!(past.get(), "an end in the band was solved again");
        assert!(
            crossing - time > band && crossing - time < 2.0 * band + 2.0 * resolution,
            "lands {:e} before the crossing",
            crossing - time
        );
        assert_eq!(crossed.first(), Some(&true), "S1 opens at the landing");
    }

    /// Newton fails on every step that reaches more than 0.01 past the
    /// crossing, as a 555's comparator trips, starts the discharge and is
    /// pulled back under its trip point within one step. The failed steps
    /// are halved until one converges, and the step still lands just short
    /// of the crossing.
    #[test]
    fn a_step_that_fails_past_the_threshold_still_lands_just_short_of_it() {
        let control = |time: Value| 0.3 - 0.1 * time * (1.0 + time);
        let crossing = 0.5 * (3.0_f64.sqrt() - 1.0);
        let (time, crossed, _) = land_failing(
            1.0,
            |time| [control(time), 1.0],
            |time| time <= crossing + 0.01,
        );
        assert!(time <= crossing && crossing - time <= 2.0e-9, "{time}");
        assert_eq!(crossed.first(), Some(&true));
    }

    /// A step that fails with no control past its threshold, and no search
    /// under way, is not the search's: its own retries recover it or fail
    /// the run.
    #[test]
    fn a_step_that_fails_short_of_every_threshold_is_not_the_searchs() {
        let netlist = crate::Netlist::parse(
            "switch\nvc c 0 1\nvb b 0 1\ns1 b x c 0 swm on\nrx x 0 1k\n\
             .model swm sw vt=0.5 vh=0.25 ron=1 roff=1meg\n.end\n",
        )
        .expect("the deck parses");
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("the circuit builds");
        let node = circuit.get_node_by_name("c").expect("a node") - 1;
        let at = |control: Value| {
            let mut solution = vec![0.0; circuit.matrix_size()];
            solution[node] = control;
            solution
        };
        let mut search = SwitchCrossings::default();
        assert!(!search.fail(&circuit, (0.0, &at(0.3)), (1.0, &at(0.28)), 1.0e-9));
        assert_eq!(search.target(0.0), None);
    }

    /// The control rests on the threshold over an interval wider than the
    /// resolution, as roundoff leaves it over the last few ends of a search.
    /// The change is past it, and the step lands within the interval.
    #[test]
    fn an_end_on_the_threshold_is_short_of_the_crossing() {
        for width in [4.0e-9, 1.0e-6] {
            let control = |time: Value| {
                let past = time - 0.366;
                if past.abs() <= width {
                    0.25
                } else {
                    0.25 - 0.1 * past
                }
            };
            let (time, changes) = land(1.0, control);
            assert!((time - 0.366).abs() <= width + 2.0e-9, "{time}");
            assert!(changes, "S1 opens at the start of the next step");
        }
    }
}
