//! Where a device changes conduction inside a step: a chargeless junction
//! turning off, or an ideal switch changing state.
//!
//! A diode with no junction or diffusion charge has no state of its own, so no
//! truncation term watches it: when its forward current falls to zero inside a
//! step, the only witness is whatever reactive element carried that current,
//! typically an inductor whose current was a straight line until the junction
//! cut it off. The kink sits between two samples, and the flux's divided
//! difference across it reads, under TRTOL, as an error just inside the step
//! that crossed it: a DCM buck's freewheeling diode turned off 108 ns into an
//! accepted 176 ns step, the trapezoid carried the current on past the
//! turn-off, and the output settled 0.8% high. The step after it then left
//! the corner with the derivative from before it, and the switch node rang
//! from point to point at the trapezoidal rule's undamped alternation.
//!
//! An ideal switch is watched by its threshold truncation, which closes on
//! the threshold to within a thousandth of the control's scale and lets the
//! step that crosses overshoot by about that much. On a slow control that is
//! most of a step: a hysteretic buck's feedback moves a millivolt in 8 ns, so
//! each change of state was dated wherever the step grid put it, and the
//! converter's cycles, each timed by the last, settled into whichever
//! sequence of grid phases the run fell into first, repeating every cycle at
//! one ceiling and every seventh at the next.
//!
//! Both changes are events of the circuit's own state, so they are located the
//! way a model event is: a candidate across which one happens is rejected,
//! and the step is cut to it, where the stepper lands exactly and restarts
//! integration at order one as it does at a breakpoint.
//!
//! A junction's turn-off is where its forward current, extrapolated from the
//! accepted points before it, reaches zero: along the parabola through the
//! last three, or the line through the last two where the parabola has no
//! zero in the step. Across an inductor's straight line that is exact; along
//! a curved current a landing short of the zero is accepted and the next
//! extrapolation starts nearer it. A junction whose extrapolation does not
//! reach zero inside the step was turned off by something else that changed
//! there, a source edge or a switch, and that instant is its owner's to
//! locate. The search stops when the forward current left at the accepted
//! point is within RELTOL of the current the approach began from: the
//! junction has turned off at that point to the tolerance the solver holds
//! the rest of the step to. Measured against the point before instead, each
//! landing's remainder was a few percent of the last one's, and the chase
//! went on down to the solver's floor.
//!
//! A switch's change is where its control's chord across the step crosses the
//! threshold, read as [`super::switch_crossing`] reads it for a locked step,
//! and it is dated to RELTOL of the run's step ceiling, the resolution the run
//! asked for. A step whose end lies within that of the change dates it
//! already, as the threshold truncation's closing steps across a fast gate
//! edge do; landing there anyway cost a buck converter a tenth more points
//! and moved nothing in its sixth digit. Otherwise the cut lands half that
//! short of the change, so the landing still holds the switch's state and
//! the change falls at the start of the step after it, which is solved at
//! order one: a step that ended past the change took the new state's slope
//! at its end for the old one it followed, and its trapezoid carried half
//! the change across the whole step.
//!
//! The step that takes the rest of a change is solved at order one, as the
//! step leaving a breakpoint is: the trapezoidal rule carried a junction's
//! jump on as an alternation that the controller then resolved in steps a
//! hundredth of a nanosecond long.

use super::switch_crossing::{crossing, switch_control, switch_count, switch_dates_changes};
use super::*;
use crate::circuit::CircuitData;

/// How many cuts one accepted point may take toward a change before its next
/// candidate is taken as it stands. A cut lands on the change's estimate,
/// which a candidate that crosses again only brings to that candidate's end;
/// more than a couple means the estimate is not converging on the change.
const CUTS_PER_POINT: usize = 8;

/// What a candidate across a change of conduction asks of its step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ConductionCut {
    /// Cut the step to end at this time.
    Land(Value),
    /// Solve the step again at order one: the change had already happened at
    /// the accepted point, to the tolerance, and the step takes the rest.
    OrderOne,
}

/// A junction at this many volts conducts forward, whatever its card: a
/// smaller voltage is asked for its current.
const CLEARLY_FORWARD: Value = 1.0e-6;

/// The voltages of the chargeless junctions at one accepted point.
struct Sample {
    time: Value,
    voltages: Vec<Value>,
}

/// A chargeless junction the search watches. It keeps what every step asks for:
/// its diode's own record is large, and spread over the memory.
struct Watched {
    /// The index of its diode in the circuit.
    diode: usize,
    anode: usize,
    cathode: usize,
    /// It is no idealized diode, and so carries no forward current against its
    /// voltage. An idealized one may carry none below its knee either.
    junction: bool,
}

impl Watched {
    /// Its voltage at `solution`.
    #[inline]
    fn voltage(&self, solution: &[Value]) -> Value {
        let of = |node: usize| node.checked_sub(1).map_or(0.0, |row| solution[row]);
        of(self.anode) - of(self.cathode)
    }

    /// Whether its voltages alone, `before` and `after` a step, say that it
    /// does not stop conducting in it.
    #[inline]
    fn clearly_holds(&self, before: Value, after: Value) -> bool {
        self.junction && (before <= 0.0 || after >= CLEARLY_FORWARD)
    }
}

/// The search across the run: the chargeless diodes and ideal switches it
/// watches, and the junctions' voltages at the last three accepted points it
/// saw. A junction's current follows from its voltage alone, and is taken
/// only where it matters.
pub(super) struct ConductionChanges {
    /// The diodes with no stored charge.
    diodes: Vec<Watched>,
    /// The accepted points, oldest first, the last one the point the step
    /// being tried leaves from.
    samples: Vec<Sample>,
    /// The cuts taken from the last sample.
    cuts: usize,
    /// Whether the step from the last sample was sent back to order one.
    reordered: bool,
    /// Each junction's forward current at the accepted point its approach to
    /// a turn-off was first cut from, while the approach lasts.
    approach: Vec<Option<Value>>,
    /// How many switches there are, in [`switch_control`] order.
    switches: usize,
}

/// The first zero after `time` of the current through the samples `points`
/// (time, current), the last of them at `time`: of the parabola through
/// three, else of the line through the last two, when it is falling there.
fn extrapolated_zero(points: &[(Value, Value)]) -> Option<Value> {
    let &[.., (t1, i1), (t0, i0)] = points else {
        return None;
    };
    let slope = (i0 - i1) / (t0 - t1);
    let line = (slope < 0.0).then(|| t0 - i0 / slope);
    let &[.., (t2, i2), _, _] = points else {
        return line;
    };
    // Newton form about the last point: i0 + slope*x + curvature*x*(x + d),
    // with x the time after t0 and d = t0 - t1.
    let curvature = (slope - (i1 - i2) / (t1 - t2)) / (t0 - t2);
    let d = t0 - t1;
    let (a, b, c) = (curvature, slope + curvature * d, i0);
    let discriminant = b * b - 4.0 * a * c;
    if !(a.is_finite() && a != 0.0 && discriminant >= 0.0) {
        return line;
    }
    // The roots, written so neither cancels: q = -(b + sign(b) sqrt(disc))/2.
    let q = -0.5 * (b + b.signum() * discriminant.sqrt());
    [q / a, c / q]
        .into_iter()
        .filter(|x| x.is_finite() && *x > 0.0)
        .reduce(Value::min)
        .map(|x| t0 + x)
        .or(line)
}

impl ConductionChanges {
    /// The search for `circuit`, or `None` when it has nothing to watch.
    pub(super) fn new(circuit: &CircuitData) -> Option<Self> {
        let diodes: Vec<Watched> = circuit
            .diodes
            .devices
            .iter()
            .enumerate()
            .filter(|(_, diode)| {
                !diode.has_charge_storage() && diode.node_anode != diode.node_cathode
            })
            .map(|(index, diode)| Watched {
                diode: index,
                anode: diode.node_anode,
                cathode: diode.node_cathode,
                junction: !diode.is_idealized(),
            })
            .collect();
        let switches = switch_count(circuit);
        (!diodes.is_empty() || switches > 0).then(|| Self {
            approach: vec![None; diodes.len()],
            switches,
            diodes,
            samples: Vec::with_capacity(3),
            cuts: 0,
            reordered: false,
        })
    }

    /// The current of the `k`th watched junction at `voltage`.
    fn current(&self, circuit: &CircuitData, k: usize, voltage: Value) -> Value {
        circuit.diodes.devices[self.diodes[k].diode].stamped_conduction_current(voltage)
    }

    /// Whether the `k`th watched junction conducts forward before a step and
    /// not after it.
    fn turns_off(&self, circuit: &CircuitData, k: usize, before: Value, after: Value) -> bool {
        if self.diodes[k].clearly_holds(before, after) {
            return false;
        }
        let junction = self.diodes[k].junction;
        let conducts = |voltage: Value| {
            if junction && voltage <= 0.0 {
                false
            } else {
                junction && voltage >= CLEARLY_FORWARD || self.current(circuit, k, voltage) > 0.0
            }
        };
        !conducts(after) && conducts(before)
    }

    /// Whether no watched junction stops conducting between the accepted
    /// point `accepted` and `candidate`, so that [`Self::cut`] has nothing to
    /// cut there but the change of a switch.
    pub(super) fn junctions_hold(
        &mut self,
        circuit: &CircuitData,
        accepted: (Value, &[Value]),
        candidate: &[Value],
    ) -> bool {
        self.observe(circuit, accepted.0, accepted.1);
        let Some(last) = self.samples.last() else {
            return false;
        };
        let watched = self.diodes.iter().zip(&last.voltages);
        watched.enumerate().all(|(k, (watched, &before))| {
            !self.turns_off(circuit, k, before, watched.voltage(candidate))
        })
    }

    /// Record the accepted point a candidate leaves from, when it is not the
    /// one recorded last. A point earlier than the last one is a rollback, so
    /// the samples restart from it.
    fn observe(&mut self, circuit: &CircuitData, time: Value, solution: &[Value]) {
        match self.samples.last() {
            Some(last) if last.time == time => return,
            Some(last) if last.time < time => {}
            _ => self.samples.clear(),
        }
        if self.samples.len() == 3 {
            self.samples.rotate_left(1);
        } else {
            let voltages = Vec::with_capacity(self.diodes.len());
            self.samples.push(Sample { time, voltages });
        }
        let Some(sample) = self.samples.last_mut() else {
            return;
        };
        sample.time = time;
        sample.voltages.clear();
        (sample.voltages).extend(self.diodes.iter().map(|watched| watched.voltage(solution)));
        // An approach ends where its junction stops conducting, or where it
        // conducts more than it did when the approach began.
        for k in 0..self.approach.len() {
            if let Some(from) = self.approach[k] {
                let voltage = self.samples[self.samples.len() - 1].voltages[k];
                let current = self.current(circuit, k, voltage);
                if current <= 0.0 || current > from {
                    self.approach[k] = None;
                }
            }
        }
        self.cuts = 0;
        self.reordered = false;
    }

    /// What the step from `accepted`, solved at `order`, should do when a
    /// device changes conduction before `candidate`: end at the change, or,
    /// where the change had already happened at the accepted point to its
    /// tolerance, be solved again at order one. `None` when nothing changed
    /// inside the step, when the change lies within `hard_min_dt` of the
    /// accepted point or within its tolerance of the step's end, or when the
    /// step that takes the rest of a change is already at order one. A
    /// switch's change is dated to `switch_resolution`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cut(
        &mut self,
        circuit: &CircuitData,
        accepted: (Value, &[Value]),
        candidate: (Value, &[Value]),
        order: u8,
        hard_min_dt: Value,
        reltol: Value,
        switch_resolution: Value,
    ) -> Option<ConductionCut> {
        let (time, solution) = accepted;
        let (end, candidate_solution) = candidate;
        let interval = end - time;
        if !(interval.is_finite() && interval > 0.0) {
            return None;
        }
        self.observe(circuit, time, solution);
        if self.cuts >= CUTS_PER_POINT {
            return None;
        }
        let mut earliest: Option<Value> = None;
        let mut rest_of_change = false;
        let mut land = |at: Value| {
            earliest = Some(earliest.map_or(at, |earliest: Value| earliest.min(at)));
        };

        let mut points = Vec::with_capacity(3);
        for k in 0..self.diodes.len() {
            let before = self.samples.last()?.voltages[k];
            let after = self.diodes[k].voltage(candidate_solution);
            if !self.turns_off(circuit, k, before, after) {
                continue;
            }
            let forward = self.current(circuit, k, before);
            if !(forward > 0.0 && self.current(circuit, k, after) <= 0.0) {
                continue;
            }
            // Already off at the accepted point, to the solver's tolerance.
            if forward <= reltol * self.approach[k].unwrap_or(forward) {
                rest_of_change |= self.approach[k].is_some();
                continue;
            }
            points.clear();
            points.extend(
                self.samples
                    .iter()
                    .map(|sample| (sample.time, self.current(circuit, k, sample.voltages[k]))),
            );
            // A junction whose current does not reach zero inside the step
            // was turned off by something else that changed there.
            let Some(root) = extrapolated_zero(&points) else {
                continue;
            };
            // Within RELTOL of the step of its end, the candidate is the
            // landing; within the floor of its start, there is nothing to cut.
            if root >= end - reltol * interval || root - time <= hard_min_dt {
                continue;
            }
            self.approach[k].get_or_insert(forward);
            land(root);
        }

        let resolution = switch_resolution.max(hard_min_dt);
        for index in 0..self.switches {
            if !switch_dates_changes(circuit, index) {
                continue;
            }
            let from = switch_control(circuit, solution, index, false);
            let to = switch_control(circuit, candidate_solution, index, true);
            let Some(fraction) = crossing(circuit, index, from, to) else {
                continue;
            };
            let change = fraction * interval;
            // The step's end dates the change to the resolution.
            if interval - change <= resolution {
                continue;
            }
            // So does the accepted point: the step takes it from its start.
            if change <= resolution {
                rest_of_change = true;
                continue;
            }
            // Short of the change, so the landing holds the state.
            land(time + change - 0.5 * resolution);
        }

        if let Some(at) = earliest {
            self.cuts += 1;
            return Some(ConductionCut::Land(at));
        }
        if rest_of_change && order > 1 && !self.reordered {
            self.reordered = true;
            return Some(ConductionCut::OrderOne);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::extrapolated_zero;

    #[test]
    fn a_straight_current_reaches_zero_where_its_line_does() {
        let points = [(0.0, 3.0), (1.0, 2.0), (2.0, 1.0)];
        let zero = extrapolated_zero(&points).expect("a falling line reaches zero");
        assert!((zero - 3.0).abs() < 1e-12, "{zero}");
        assert_eq!(extrapolated_zero(&points[1..]), Some(3.0));
    }

    #[test]
    fn a_curved_current_reaches_zero_where_its_parabola_does() {
        // i = (3 - t)^2 / 9 + (3 - t) / 3: zero at t = 3, flattening as it falls.
        let current = |t: f64| (3.0 - t).powi(2) / 9.0 + (3.0 - t) / 3.0;
        let points = [
            (0.0, current(0.0)),
            (1.0, current(1.0)),
            (2.0, current(2.0)),
        ];
        let zero = extrapolated_zero(&points).expect("the parabola reaches zero");
        assert!((zero - 3.0).abs() < 1e-12, "{zero}");
    }

    #[test]
    fn a_current_that_is_not_falling_has_no_zero_ahead() {
        assert_eq!(extrapolated_zero(&[(0.0, 1.0), (1.0, 1.5)]), None);
        assert_eq!(extrapolated_zero(&[(1.0, 1.5)]), None);
    }
}
