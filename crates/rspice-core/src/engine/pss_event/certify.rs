//! Certification of an event orbit before it is published.
//!
//! - **Periodicity** is the Newton exit itself: every coordinate closes to
//!   its tolerance, the correction Newton would still make is within it, and
//!   the discrete state comes back.
//! - **Mesh**: the orbit on the bisected mesh agrees with the orbit on the
//!   nominal one at every nominal point and every event, within the engine's
//!   transient tolerances. The state is compared pointwise, as SPICE holds
//!   its truncation error on charges and fluxes: every node a capacitor or a
//!   device charge reaches and every inductor's current, each held to its
//!   peak over the period as native shooting holds its waveforms. An
//!   algebraic node follows the state and jumps where a switch changes, so
//!   it is compared through the events' times, each against the run's time
//!   tolerance. Bisection goes on by Richardson's rule
//!   ([`MeshConvergence`]): the observed order and the error it extrapolates
//!   to the finer mesh decide, not a count.
//! - **Linearization**: `Φ` predicts the map's central differences along
//!   three seeded directions to 1e-4, once the differences' own second-order
//!   error is extrapolated away.
//! - **Event margins**: no two state-dependent events of different sources
//!   lie within the guard of each other, and no crossing grazes: neither a
//!   crossing whose expression moves less than its tolerance across the
//!   guard, nor a detector whose expression turns back within its tolerance
//!   of zero without crossing.
//!
//! A failed check refuses the orbit by name; it is never returned.

use super::Refusal;
use super::boundary::ObservedEvent;
use super::newton::{FD_STEP, Orbit, Traversal};
use super::pac::Linearizer;
use crate::Value;
use crate::analysis::pss::RefinementTolerance;
use crate::engine::SimulationError;
use crate::engine::transient::state_capture::CapturedTransientState;

/// How far the linearization may miss the map along a seeded direction.
const DIRECTION_AGREEMENT: Value = 1.0e-4;
/// The relative tolerance of a `cross` expression, against the largest value
/// the expression takes over the orbit.
const EXPRESSION_TOLERANCE: Value = 1.0e-6;
/// The least order a bisection's prediction assumes: once its steps resolve
/// the waveform, a consistent integration's error falls at least in
/// proportion to its step, though short of that it may fall slower.
const MIN_MESH_ORDER: Value = 1.0;

/// The deviation between two orbits, in units of the transient tolerances,
/// and where the worst of it is.
#[derive(Clone, Debug)]
pub(super) struct MeshDeviation {
    pub(super) deviation: Value,
    pub(super) worst: String,
}

/// Richardson's rule over a sequence of bisected meshes. From the deviation
/// `D_k` between each mesh's answer and its bisection's, in tolerances, the
/// observed order `p = log2(D_(k-1)/D_k)` and the error it extrapolates to
/// the finer mesh, `D_k/(2^p - 1)`, decide whether to bisect again. An order
/// below the first is taken as the first: a deviation near tolerance, where
/// the traversals' own errors weigh, falls irregularly.
#[derive(Debug, Default)]
pub(super) struct MeshConvergence {
    previous: Option<Value>,
}

/// What [`MeshConvergence`] makes of one bisection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MeshVerdict {
    /// The finer mesh's error is within tolerance.
    Converged { error: Value },
    /// The error is above tolerance; `needed` more bisections bring it
    /// within at the observed order, when one is known.
    Refine { needed: Option<usize> },
    /// The deviation did not fall: halving the steps does not converge.
    Stalled { order: Value },
}

impl MeshConvergence {
    /// Judge the deviation between the latest mesh and its bisection.
    pub(super) fn judge(&mut self, deviation: Value) -> MeshVerdict {
        let previous = self.previous.replace(deviation);
        if deviation <= 1.0 {
            return MeshVerdict::Converged { error: deviation };
        }
        let Some(previous) = previous else {
            return MeshVerdict::Refine { needed: None };
        };
        let order = (previous / deviation).log2();
        if order.is_nan() || order <= 0.0 {
            return MeshVerdict::Stalled { order };
        }
        let order = order.max(MIN_MESH_ORDER);
        let error = deviation / (order.exp2() - 1.0);
        if error <= 1.0 {
            return MeshVerdict::Converged { error };
        }
        MeshVerdict::Refine {
            needed: Some((error.log2() / order).ceil().max(1.0) as usize),
        }
    }
}

impl Orbit<'_> {
    /// Whether a mesh bisected `bisections` times from the nominal one still
    /// steps by at least the guard, the instant two events are told apart
    /// by.
    pub(super) fn mesh_resolves(&self, bisections: usize) -> bool {
        let halvings = i32::try_from(bisections).unwrap_or(i32::MAX);
        self.max_step * (-Value::from(halvings)).exp2() >= self.guard
    }

    /// Which MNA unknowns hold the orbit's state: the rows the circuit's
    /// charges and fluxes reach at `image` (`C` is not zero there), every
    /// node a capacitor or a device charge touches and every inductor's
    /// current.
    pub(super) fn reactive_rows(
        &self,
        image: &CapturedTransientState,
    ) -> Result<Vec<bool>, SimulationError> {
        let structure = self.engine.build_matrix(&image.circuit)?;
        let operator = Linearizer::new(&image.circuit, &structure, None).operator(
            image.time,
            &image.circuit,
            &image.solution,
            1.0,
            false,
        )?;
        let mut reactive = vec![false; image.solution.len()];
        for ((row, _), &charge) in structure.stored_positions().zip(&operator.c) {
            if charge != 0.0
                && let Some(state) = reactive.get_mut(row)
            {
                *state = true;
            }
        }
        Ok(reactive)
    }

    /// Compare an orbit with its refinement: its state at every point of the
    /// coarser mesh, and its events by time.
    pub(super) fn mesh_deviation(
        &self,
        coarse: &Traversal,
        fine: &Traversal,
        reactive: &[bool],
    ) -> MeshDeviation {
        let (reltol, vntol, abstol) = self.mesh_tolerance;
        let mut worst = MeshDeviation {
            deviation: 0.0,
            worst: String::new(),
        };
        let mut note = |deviation: Value, what: &dyn Fn() -> String| {
            if deviation > worst.deviation {
                worst.deviation = deviation;
                worst.worst = what();
            }
        };
        let nodes = coarse.result.voltages.len();
        let branch = |traversal: &Traversal, name: &str| {
            traversal
                .result
                .branch_names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
        };
        let mut states: Vec<(&str, &[Value], &[Value], RefinementTolerance)> = Vec::new();
        for (index, _) in reactive.iter().enumerate().filter(|(_, state)| **state) {
            let name = self.basis.name(index);
            let pair = if index < nodes {
                coarse
                    .result
                    .voltages
                    .get(index)
                    .zip(fine.result.voltages.get(index))
                    .map(|(a, b)| (a, b, vntol))
            } else {
                name.strip_prefix("I(")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .and_then(|current| {
                        let (a, b) = (branch(coarse, current)?, branch(fine, current)?);
                        Some((
                            &coarse.result.branch_currents[a],
                            &fine.result.branch_currents[b],
                            abstol,
                        ))
                    })
            };
            if let Some((a, b, floor)) = pair {
                states.push((
                    name,
                    a.as_slice(),
                    b.as_slice(),
                    RefinementTolerance::of(a, b, reltol, floor),
                ));
            }
        }
        for (coarse_index, &time) in coarse.result.time.iter().enumerate() {
            let Ok(fine_index) = fine
                .result
                .time
                .binary_search_by(|probe| probe.total_cmp(&time))
            else {
                continue;
            };
            for (name, a, b, tolerance) in &states {
                let (Some(&a), Some(&b)) = (a.get(coarse_index), b.get(fine_index)) else {
                    continue;
                };
                note(tolerance.deviation(a, b), &|| {
                    format!("{name} at t={time:.6e} s")
                });
            }
        }
        let period = traversal_period(coarse);
        let time_tolerance = (reltol * period).max(self.guard);
        for (a, b) in coarse.events.iter().zip(&fine.events) {
            note((a.time - b.time).abs() / time_tolerance, &|| {
                format!(
                    "the event on {} at t={:.6e} s",
                    self.basis.discrete_name(a.quantity),
                    a.time
                )
            });
        }
        worst
    }

    /// Check `Φ` against the map along three seeded directions; return the
    /// worst relative miss.
    ///
    /// Each direction's derivative is the map's central difference, whose
    /// error is second order in its step. Where it misses `Φ` by more than
    /// [`DIRECTION_AGREEMENT`], a quarter of the step tells whose error the
    /// miss is: the difference's falls sixteenfold, and Richardson's
    /// extrapolation `(16·D(ε/4) − D(ε))/15` removes it. A miss the
    /// extrapolation leaves is `Φ`'s own, and refuses the orbit at the
    /// coordinate it is largest at.
    pub(super) fn certify_linearization(
        &self,
        image: &CapturedTransientState,
        z: &[Value],
        base: &Traversal,
        mesh: &[Value],
        phi: &[Vec<Value>],
    ) -> Result<Value, SimulationError> {
        let n = z.len();
        if n == 0 {
            return Ok(0.0);
        }
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as Value / (1u64 << 53) as Value * 2.0 - 1.0
        };
        let mut worst: Value = 0.0;
        for _ in 0..3 {
            let direction: Vec<Value> = (0..n)
                .map(|index| next() * self.basis.unit(index).scale(z[index]))
                .collect();
            let predicted: Vec<Value> = phi
                .iter()
                .map(|row| row.iter().zip(&direction).map(|(a, b)| a * b).sum())
                .collect();
            // A response below a millionth of the direction is what the
            // traversals' Newton tolerance leaves, not the map's: a map that
            // contracts it away (a clamped capacitor) has nothing to miss.
            let floor = 1.0e-6 * direction.iter().map(|d| d.abs()).fold(0.0, Value::max);
            let difference = |epsilon: Value| {
                self.central_difference(image, z, &direction, mesh, &base.events, epsilon)?
                    .ok_or_else(|| Refusal::grazing_under_perturbation("a seeded direction"))
            };
            let (epsilon, coarse) = difference(FD_STEP)?;
            let (_, mut miss) = worst_miss(&coarse, &predicted, floor);
            if miss > DIRECTION_AGREEMENT {
                let (finer_epsilon, finer) = difference(0.25 * epsilon)?;
                let ratio = (epsilon / finer_epsilon).powi(2);
                let extrapolated: Vec<Value> = finer
                    .iter()
                    .zip(&coarse)
                    .map(|(finer, coarse)| (ratio * finer - coarse) / (ratio - 1.0))
                    .collect();
                let (row, remaining) = worst_miss(&extrapolated, &predicted, floor);
                if remaining > DIRECTION_AGREEMENT {
                    return Err(Refusal::linearization(self.basis.name(row), remaining));
                }
                miss = remaining;
            }
            worst = worst.max(miss);
        }
        Ok(worst)
    }

    /// The smallest gap between state-dependent events of different sources
    /// and the smallest crossing rate on the orbit; refuses an ambiguous
    /// order or a grazing crossing.
    pub(super) fn certify_margins(
        &self,
        traversal: &Traversal,
    ) -> Result<(Option<Value>, Option<Value>), SimulationError> {
        let period = traversal_period(traversal);
        let crossing_offset = self.basis.crossing_offset();
        let dependent: Vec<&ObservedEvent> = traversal
            .events
            .iter()
            .filter(|event| event.state_dependent)
            .collect();
        let mut min_gap: Option<Value> = None;
        for (index, event) in dependent.iter().enumerate() {
            for other in dependent.iter().skip(index + 1) {
                // Two switches changing together are solved at one accepted
                // point; their order has no meaning to compete over.
                if other.quantity == event.quantity
                    || (event.quantity < crossing_offset && other.quantity < crossing_offset)
                {
                    continue;
                }
                let direct = (other.time - event.time).abs();
                let gap = direct.min((period - direct).abs());
                min_gap = Some(min_gap.map_or(gap, |best: Value| best.min(gap)));
                if gap <= self.guard {
                    return Err(Refusal::order_ambiguous(
                        (self.basis.discrete_name(event.quantity), event.time),
                        (self.basis.discrete_name(other.quantity), other.time),
                        self.guard,
                    ));
                }
            }
        }
        let detectors = traversal
            .crossings
            .first()
            .map_or(0, |(_, values)| values.len());
        let mut scale = vec![0.0_f64; detectors];
        for (_, values) in &traversal.crossings {
            for (slot, value) in scale.iter_mut().zip(values) {
                *slot = slot.max(value.abs());
            }
        }
        let tolerance: Vec<Value> = scale
            .iter()
            .map(|scale| (EXPRESSION_TOLERANCE * scale).max(1.0e-12))
            .collect();
        let mut min_slope: Option<Value> = None;
        for event in &dependent {
            let Some(slope) = event.slope else {
                continue;
            };
            let detector = event.quantity.saturating_sub(crossing_offset);
            let floor = tolerance.get(detector).copied().unwrap_or(1.0e-12);
            min_slope = Some(min_slope.map_or(slope.abs(), |best: Value| best.min(slope.abs())));
            if slope.abs() * self.guard < floor {
                return Err(Refusal::grazing(
                    self.basis.discrete_name(event.quantity),
                    event.time,
                    slope,
                ));
            }
        }
        for (detector, &floor) in tolerance.iter().enumerate() {
            let series: Vec<(Value, Value)> = traversal
                .crossings
                .iter()
                .filter_map(|(time, values)| values.get(detector).map(|value| (*time, *value)))
                .collect();
            for window in series.windows(3) {
                let [(t0, a), (t1, b), (t2, c)] = [window[0], window[1], window[2]];
                let turning = (b - a) * (c - b) < 0.0;
                if !turning || a.signum() != b.signum() || b.signum() != c.signum() {
                    continue;
                }
                let extremum = parabolic_extremum((t0, a), (t1, b), (t2, c));
                if extremum.abs() < floor {
                    return Err(Refusal::grazing(
                        self.basis.discrete_name(crossing_offset + detector),
                        t1,
                        0.0,
                    ));
                }
            }
        }
        Ok((min_gap, min_slope))
    }
}

/// The largest miss of `measured` against `predicted`, relative to the
/// largest magnitude either takes and at least `floor`, and its row.
fn worst_miss(measured: &[Value], predicted: &[Value], floor: Value) -> (usize, Value) {
    let reference = measured
        .iter()
        .chain(predicted)
        .map(|value| value.abs())
        .fold(floor, Value::max)
        .max(Value::MIN_POSITIVE);
    measured
        .iter()
        .zip(predicted)
        .map(|(a, b)| (a - b).abs() / reference)
        .enumerate()
        .fold(
            (0, 0.0),
            |best, (row, miss)| {
                if miss > best.1 { (row, miss) } else { best }
            },
        )
}

/// The span a traversal covered.
fn traversal_period(traversal: &Traversal) -> Value {
    traversal.end.time - traversal.result.time.first().copied().unwrap_or(0.0)
}

/// The extreme value of the parabola through three points.
fn parabolic_extremum(a: (Value, Value), b: (Value, Value), c: (Value, Value)) -> Value {
    let (x0, y0) = a;
    let (x1, y1) = b;
    let (x2, y2) = c;
    let denominator = (x0 - x1) * (x0 - x2) * (x1 - x2);
    if denominator == 0.0 {
        return y1;
    }
    let p = (x2 * (y1 - y0) + x1 * (y0 - y2) + x0 * (y2 - y1)) / denominator;
    let q = (x2 * x2 * (y0 - y1) + x1 * x1 * (y2 - y0) + x0 * x0 * (y1 - y2)) / denominator;
    let r = (x1 * x2 * (x1 - x2) * y0 + x2 * x0 * (x2 - x0) * y1 + x0 * x1 * (x0 - x1) * y2)
        / denominator;
    if p == 0.0 {
        return y1;
    }
    let vertex = -q / (2.0 * p);
    if vertex < x0.min(x2) || vertex > x0.max(x2) {
        return y1;
    }
    r - q * q / (4.0 * p)
}

#[cfg(test)]
mod tests {
    use super::{MeshConvergence, MeshVerdict, parabolic_extremum};

    /// The tight-tolerance DCM boost's mesh deviations, falling fourfold per
    /// bisection (second order): the error extrapolated from the third
    /// bisection is 2.97 tolerances and one more is predicted; the fourth's
    /// is 0.77, within tolerance, where a count of three refused it.
    #[test]
    fn richardsons_rule_converges_a_second_order_mesh_by_its_extrapolated_error() {
        let mut rule = MeshConvergence::default();
        assert_eq!(rule.judge(142.45), MeshVerdict::Refine { needed: None });
        assert!(matches!(
            rule.judge(35.685),
            MeshVerdict::Refine { needed: Some(2) }
        ));
        assert!(matches!(
            rule.judge(8.9141),
            MeshVerdict::Refine { needed: Some(1) }
        ));
        let MeshVerdict::Converged { error } = rule.judge(2.2623) else {
            panic!("a second-order mesh at 2.26 tolerances has converged");
        };
        assert!((error - 0.769).abs() < 1.0e-3, "{error}");
    }

    /// The DCM buck without a snubber: the deviation falls from 649 to 203
    /// and then to 133 tolerances, slower than first order. At first order
    /// 133 tolerances take eight more bisections, which the caller weighs
    /// against the guard.
    #[test]
    fn richardsons_rule_predicts_a_slow_mesh_at_first_order() {
        let mut rule = MeshConvergence::default();
        assert_eq!(rule.judge(648.94), MeshVerdict::Refine { needed: None });
        assert!(matches!(
            rule.judge(203.12),
            MeshVerdict::Refine { needed: Some(4) }
        ));
        assert_eq!(rule.judge(132.83), MeshVerdict::Refine { needed: Some(8) });
    }

    /// The switch across its own control at RELTOL=5e-5: 1.40 and then 1.21
    /// tolerances, near tolerance where the deviation falls irregularly, is
    /// bisected once more; a deviation that rises or holds is refused.
    #[test]
    fn richardsons_rule_stops_only_a_mesh_whose_deviation_does_not_fall() {
        let mut near = MeshConvergence::default();
        near.judge(1.401_080_9);
        assert_eq!(
            near.judge(1.213_797_7),
            MeshVerdict::Refine { needed: Some(1) }
        );
        let mut rising = MeshConvergence::default();
        rising.judge(3.0);
        assert!(matches!(rising.judge(4.0), MeshVerdict::Stalled { .. }));
        let mut holding = MeshConvergence::default();
        holding.judge(5.0);
        assert!(matches!(holding.judge(5.0), MeshVerdict::Stalled { .. }));
    }

    #[test]
    fn the_parabola_through_three_samples_finds_a_touching_peak() {
        // y = 1 - (x - 1)^2 peaks at 1 between its samples at 0.5 and 1.25.
        let at = |x: f64| 1.0 - (x - 1.0) * (x - 1.0);
        let peak = parabolic_extremum((0.5, at(0.5)), (0.75, at(0.75)), (1.25, at(1.25)));
        assert!((peak - 1.0).abs() <= 1.0e-12, "{peak}");
    }
}
