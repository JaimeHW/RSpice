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
//! keeps that length; only where a thousandth does not fit either does the
//! order-one step run on to the target.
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
//! A cut once accepted every candidate that fell short of the crossing, each
//! closer than the last: steps a solver floor long, whose trapezoid turned
//! roundoff into the derivative history the next step integrated, so the
//! period map moved by 5e-8 V between iterates 1e-5 V apart and its
//! linearization could not be certified.

use crate::Value;
use crate::circuit::CircuitData;

/// How many ends a search may try before it keeps the side past the
/// crossing as it stands.
const SEARCH_ENDS: usize = 64;

/// The first step from a landing is this fraction of the step the mesh took
/// across the crossing, as ngspice's `dctran.c` takes the first step after a
/// breakpoint at a tenth of the step it saved.
const RESTART_FRACTION: Value = 0.1;

/// The shortest a step that leaves a landing is cut, as a share of the step
/// the landing was found in.
const SHORTEST_RESTART: Value = 1.0e-3;

/// The least time a segment tells apart, as a share of its span.
pub(in crate::engine) const RESOLVED_SHARE: Value = 1.0e-6;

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

/// The earliest such fraction over every switch.
fn earliest_crossing(
    circuit: &CircuitData,
    from: impl Fn(usize) -> Value,
    to: impl Fn(usize) -> Value,
) -> Option<Value> {
    (0..switch_count(circuit))
        .filter_map(|index| crossing(circuit, index, from(index), to(index)))
        .reduce(Value::min)
}

/// One end of the bracket: its time and the switches' controls there.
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
    /// Whether the side kept last was `after`.
    kept_after: bool,
    /// The end the next attempt solves to.
    target: Value,
    /// How close the two sides must come.
    resolution: Value,
    ends: usize,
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
    /// The switch whose crossing the landing is, which the others that
    /// change there follow.
    dated_by: Option<usize>,
    /// The interval the order-one step that leaves it takes, when that step
    /// is cut short of its target.
    restart: Option<Value>,
    /// The integration order the steps after the order-one steps resume.
    order: Option<u8>,
    /// Where the latest order-one step after the first begins.
    damped: Option<Value>,
}

/// The crossings of one locked segment: the search inside the step from the
/// latest accepted point, and the crossing that point was landed short of.
#[derive(Default)]
pub(super) struct SwitchCrossings {
    search: Option<Search>,
    landing: Option<Landing>,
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

    /// The switch whose crossing dated the start of the step from `from`,
    /// when that point is a landing.
    pub(super) fn dated_by(&self, from: Value) -> Option<usize> {
        self.landing
            .as_ref()
            .filter(|landing| landing.time == from)
            .and_then(|landing| landing.dated_by)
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
    /// held there after it.
    pub(super) fn next_order(&mut self, from: Value, to: Value) -> Option<u8> {
        let resolved = self.resolved;
        let landing = self
            .landing
            .as_mut()
            .filter(|landing| landing.time == from || landing.damped == Some(from))?;
        landing.damped = (to < landing.time + resolved).then_some(to);
        if landing.damped.is_some() {
            Some(1)
        } else {
            landing.order
        }
    }

    /// The end of the order-one step from a landing at `t` toward `target`:
    /// a tenth of the step from the landing step's start to `target`, halved
    /// until it and a step as long after it fit before `target`, down to a
    /// thousandth: a sliver shorter than that would leave the next step a
    /// derivative history made of roundoff. `None` when none of those fits
    /// and the step runs on to `target`.
    pub(super) fn restart_target(&mut self, t: Value, target: Value) -> Option<Value> {
        let landing = self.landing.as_mut().filter(|landing| landing.time == t)?;
        let span = target - landing.start;
        let room = 0.5 * (target - t);
        let mut interval = RESTART_FRACTION * span;
        while interval > room && interval >= SHORTEST_RESTART * span {
            interval *= 0.5;
        }
        landing.restart = (interval >= SHORTEST_RESTART * span).then_some(interval);
        landing.restart.map(|interval| t + interval)
    }

    /// How far the end of the step from `from` to `to` moves with the landing
    /// before it: the order-one step from a landing, cut short of its target,
    /// ends a fixed interval after it. Every other end is where the mesh put
    /// it.
    pub(super) fn follows(&self, from: Value, to: Value) -> Value {
        let follows = self
            .landing
            .as_ref()
            .filter(|landing| landing.time == from)
            .and_then(|landing| landing.restart)
            .is_some_and(|interval| from + interval == to);
        if follows { 1.0 } else { 0.0 }
    }

    /// Advance the search with the candidate `candidate` of the step from
    /// the accepted point (`t`, `accepted`) to `step_time`.
    ///
    /// A candidate that carries a control across its threshold relative to
    /// the accepted point becomes the end past the crossing; one that does
    /// not becomes the end short of it, when the search chose its end. Once
    /// the two sides are within two resolutions, no end between them is a
    /// resolution from both, and the step is accepted at the side short of
    /// the crossing, solved again if the latest candidate was past it.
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
        let landed = self
            .landing
            .as_ref()
            .filter(|landing| landing.time == t)
            .map(|landing| landing.crossed.clone());
        let left_out = |index: usize| landed.as_ref().is_some_and(|crossed| crossed[index]);
        let read = |solution: &[Value], index: usize, at_candidate: bool| {
            if left_out(index) {
                Value::NAN
            } else {
                switch_control(circuit, solution, index, at_candidate)
            }
        };
        let current = self.search.take().filter(|search| search.from == t);
        let before = current.as_ref().and_then(|search| search.before.as_ref());
        let lower = before.map_or(t, |end| end.time);
        let start = |index: usize| read(accepted, index, false);
        let to = |index: usize| read(candidate, index, true);
        let controls = || -> Vec<Value> { (0..switch_count(circuit)).map(to).collect() };
        if let Some(from_start) = earliest_crossing(circuit, start, to) {
            let fraction = before.map_or(Some(from_start), |end| {
                earliest_crossing(circuit, |index| end.controls[index], to)
            });
            let (resolution, ends, repeated) = current.as_ref().map_or(
                (
                    resolution.max(16.0 * Value::EPSILON * step_time.abs()),
                    0,
                    false,
                ),
                |search| (search.resolution, search.ends, search.kept_after),
            );
            if ends >= SEARCH_ENDS {
                return SwitchCrossingStep::Accept;
            }
            let target = if step_time - lower < 2.0 * resolution {
                // The sides have met: solve the end short of the crossing
                // again and land there. A crossing within a resolution of
                // the accepted point is dated there already.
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
                after,
                kept_after: true,
                target,
                resolution,
                ends: ends + 1,
            });
            return SwitchCrossingStep::Retry;
        }
        // A candidate short of the crossing that the search did not ask for,
        // or the end past it solved again and no longer past it, is the step.
        let Some(mut current) = current.filter(|search| {
            search.target == step_time && step_time < search.after.time && search.ends < SEARCH_ENDS
        }) else {
            return SwitchCrossingStep::Accept;
        };
        let before = End {
            time: step_time,
            controls: controls(),
        };
        let upper = current.after.time;
        if upper - step_time < 2.0 * current.resolution {
            let crossed: Vec<bool> = (0..switch_count(circuit))
                .map(|index| {
                    crossing(circuit, index, start(index), current.after.controls[index]).is_some()
                })
                .collect();
            // Several switches change at one instant when they read one
            // control, or when one of them changes the others' controls. The
            // instant is the one's whose own path was about to reach its
            // threshold: what another switch's change carries across is still
            // far from it.
            let dated_by = (0..switch_count(circuit))
                .filter(|&index| crossed[index])
                .map(|index| {
                    let (from, now) = (start(index), before.controls[index]);
                    let past = current.after.controls[index];
                    let left = crossing(circuit, index, now, past).unwrap_or(0.0) * (past - now);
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
                .filter(|landing| landing.time == t || landing.damped == Some(t))
                .and_then(|landing| landing.order);
            self.landing = Some(Landing {
                time: step_time,
                start: t,
                crossed,
                dated_by,
                restart: None,
                order,
                damped: None,
            });
            return SwitchCrossingStep::Accept;
        }
        let fraction = earliest_crossing(
            circuit,
            |index| before.controls[index],
            |index| current.after.controls[index],
        );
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
            match search.advance(&circuit, (0.0, &accepted), (time, &candidate), 1.0e-9) {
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
