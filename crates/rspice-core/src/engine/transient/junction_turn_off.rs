//! Where a junction with no stored charge stops conducting inside a step.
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
//! The turn-off is an event of the circuit's own state, so it is located the
//! way a model event is: a candidate across which a junction went from
//! forward conduction to none is rejected, and the step is cut to the
//! turn-off, where the stepper lands exactly and restarts integration as it
//! does at a breakpoint. The turn-off is where the junction's forward current,
//! extrapolated from the accepted points before it, reaches zero: along the
//! parabola through the last three, or the line through the last two where
//! the parabola has no zero in the step. Across an inductor's straight line
//! that is exact; along a curved current a landing short of the zero is
//! accepted and the next extrapolation starts nearer it. A junction whose
//! extrapolation does not reach zero inside the step was turned off by
//! something else that changed there, a source edge or a switch, and that
//! instant is its owner's to locate.
//!
//! The search stops when the forward current left at the accepted point is
//! within RELTOL of the current the approach began from: the junction has
//! turned off at that point to the tolerance the solver holds the rest of the
//! step to. Measured against the point before instead, each landing's
//! remainder was a few percent of the last one's, and the chase went on down
//! to the solver's floor. The step that takes the rest is solved at order
//! one, as the step leaving a breakpoint is: the junction's node is then free
//! of it and settles at once, and the trapezoidal rule carried the jump on
//! as an alternation that the controller then resolved in steps a hundredth
//! of a nanosecond long.

use super::*;
use crate::circuit::CircuitData;

/// How many cuts one accepted point may take toward a turn-off before its
/// next candidate is taken as it stands. A cut lands on the extrapolation's
/// zero, which a candidate that crosses again only brings to that
/// candidate's end; more than a couple means the extrapolation is not
/// converging on a zero of the current.
const CUTS_PER_POINT: usize = 8;

/// What a candidate across a junction's turn-off asks of its step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum JunctionCut {
    /// Cut the step to end at this time, the turn-off.
    Land(Value),
    /// Solve the step again at order one: the junction had already turned
    /// off at the accepted point, to the tolerance, and the step takes the
    /// rest.
    OrderOne,
}

/// The forward currents of the chargeless junctions at one accepted point.
struct Sample {
    time: Value,
    currents: Vec<Value>,
}

/// The turn-off search across the run: the chargeless diodes it watches and
/// their currents at the last three accepted points it saw.
pub(super) struct JunctionTurnOffs {
    /// Indices into the circuit's diodes of those with no stored charge.
    diodes: Vec<usize>,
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

impl JunctionTurnOffs {
    /// The search for `circuit`, or `None` when it has no junction to watch.
    pub(super) fn new(circuit: &CircuitData) -> Option<Self> {
        let diodes: Vec<usize> = circuit
            .diodes
            .devices
            .iter()
            .enumerate()
            .filter(|(_, diode)| {
                !diode.has_charge_storage() && diode.node_anode != diode.node_cathode
            })
            .map(|(index, _)| index)
            .collect();
        (!diodes.is_empty()).then(|| Self {
            approach: vec![None; diodes.len()],
            diodes,
            samples: Vec::with_capacity(3),
            cuts: 0,
            reordered: false,
        })
    }

    fn currents(&self, circuit: &CircuitData, solution: &[Value]) -> Vec<Value> {
        self.diodes
            .iter()
            .map(|&index| {
                let diode = &circuit.diodes.devices[index];
                diode.stamped_conduction_current(diode.terminal_voltage(solution))
            })
            .collect()
    }

    /// Record the accepted point a candidate leaves from, when it is not the
    /// one recorded last. A point earlier than the last one is a rollback, so
    /// the samples restart from it.
    fn observe(&mut self, circuit: &CircuitData, time: Value, solution: &[Value]) {
        match self.samples.last() {
            Some(last) if last.time == time => return,
            Some(last) if last.time < time => {
                if self.samples.len() == 3 {
                    self.samples.remove(0);
                }
            }
            _ => self.samples.clear(),
        }
        let currents = self.currents(circuit, solution);
        // An approach ends where its junction stops conducting, or where it
        // conducts more than it did when the approach began.
        for (approach, &current) in self.approach.iter_mut().zip(&currents) {
            if approach.is_some_and(|from| current <= 0.0 || current > from) {
                *approach = None;
            }
        }
        self.samples.push(Sample { time, currents });
        self.cuts = 0;
        self.reordered = false;
    }

    /// What the step from `accepted`, solved at `order`, should do when a
    /// junction conducting forward there conducts none at `candidate`: end at
    /// the turn-off, or, where the junction had already turned off at the
    /// accepted point to within RELTOL of the current its approach began from,
    /// be solved again at order one. `None` when no junction turned off inside
    /// the step, when the turn-off lies within `hard_min_dt` of the accepted
    /// point or within RELTOL of the step of its end, or when the step that
    /// takes the rest of a turn-off is already at order one.
    pub(super) fn cut(
        &mut self,
        circuit: &CircuitData,
        accepted: (Value, &[Value]),
        candidate: (Value, &[Value]),
        order: u8,
        hard_min_dt: Value,
        reltol: Value,
    ) -> Option<JunctionCut> {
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
        let candidate_currents = self.currents(circuit, candidate_solution);
        let mut earliest: Option<Value> = None;
        let mut rest_of_turn_off = false;
        let mut points = Vec::with_capacity(3);
        for (k, &after) in candidate_currents.iter().enumerate() {
            let forward = self.samples.last()?.currents[k];
            if !(forward > 0.0 && after <= 0.0) {
                continue;
            }
            // Already off at the accepted point, to the solver's tolerance.
            if forward <= reltol * self.approach[k].unwrap_or(forward) {
                rest_of_turn_off |= self.approach[k].is_some();
                continue;
            }
            points.clear();
            points.extend(
                self.samples
                    .iter()
                    .map(|sample| (sample.time, sample.currents[k])),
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
            earliest = Some(earliest.map_or(root, |earliest| earliest.min(root)));
        }
        if let Some(root) = earliest {
            self.cuts += 1;
            return Some(JunctionCut::Land(root));
        }
        if rest_of_turn_off && order > 1 && !self.reordered {
            self.reordered = true;
            return Some(JunctionCut::OrderOne);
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
