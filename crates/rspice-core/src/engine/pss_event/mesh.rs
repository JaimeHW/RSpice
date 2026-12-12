//! The orbit's time mesh, taken from the traversal's own truncation error.
//!
//! A run sizes its steps by their local truncation error, and so does the
//! orbit. The nominal mesh is the stabilization's accepted points under the
//! ceiling `T/points`, which is too coarse where the circuit moves faster
//! than the ceiling and needs no more points where it does not. Every
//! accepted step of a traversal is measured against the tolerance the orbit's
//! states are compared within: a second-order step of length `h` misses by
//! `c·h³·|x‴|` and an order-one step by `½·h²·|x″|`, the derivatives read as
//! divided differences of the accepted states. The longest mesh interval that
//! holds that miss to one tolerance is the step's [`StepLimit`], and an
//! interval longer than the limits inside it is halved until it is not
//! ([`refine`]), so the meshes nest.
//!
//! - **The order's restarts.** A step at order one leaves a switch's change, a
//!   source's corner or the boundary, where a state's slope may jump, so no
//!   difference is taken across its start. The order-one step also damps what
//!   the change leaves faster than the mesh, and one too long to resolve it
//!   leaves the trapezoid ringing after it: the steps that follow are sized
//!   once it is short enough.
//! - **Smoothness.** A mesh stays fixed while Newton and the linearization
//!   run on it, and moves between solves alone.
//! - **Certification.** The mesh a solve is compared with is every interval
//!   halved and every step's limit halved with it, which is the same control
//!   at an eighth of the tolerance on a second-order step. The ceiling halves
//!   too, so the whole discretization error falls at the integration's order
//!   and Richardson's rule reads it ([`super::certify::MeshConvergence`]).

use super::TRAVERSAL_RELTOL;
use super::newton::{Accepted, Orbit, StepOrder, Traversal};
use crate::Value;

/// The longest mesh interval that resolves the circuit over one accepted
/// step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StepLimit {
    pub(super) start: Value,
    pub(super) end: Value,
    pub(super) longest: Value,
}

/// The most points a divided difference here is taken over.
const STENCIL: usize = 4;

/// The divided difference of `values` at `times`, and the largest error a
/// miss of `noise` in each value leaves in it.
fn divided_difference(points: &[(Value, Value)], noise: Value) -> (Value, Value) {
    points
        .iter()
        .enumerate()
        .fold((0.0, 0.0), |(sum, miss), (index, &(time, value))| {
            let spread: Value = points
                .iter()
                .enumerate()
                .filter(|&(other, _)| other != index)
                .map(|(_, &(at, _))| time - at)
                .product();
            (sum + value / spread, miss + noise / spread.abs())
        })
}

/// The stencil of `count` consecutive points of `0..points` centred on the
/// step that ends at point `step`.
fn stencil(points: usize, step: usize, count: usize) -> std::ops::Range<usize> {
    let count = count.min(points);
    let start = (step + count.div_ceil(2))
        .saturating_sub(count)
        .min(points - count);
    start..start + count
}

/// The local truncation error of the step of `order` that ends at point
/// `step` of one smooth stretch of a state, past what the traversal's own
/// tolerance leaves in the differences.
fn truncation_error(
    times: &[Value],
    values: &[Value],
    step: usize,
    order: StepOrder,
    noise: Value,
) -> Value {
    let h = times[step] - times[step - 1];
    let difference = |count: usize| {
        let mut points = [(0.0, 0.0); STENCIL];
        let range = stencil(times.len(), step, count);
        let count = range.len();
        for (point, index) in points.iter_mut().zip(range) {
            *point = (times[index], values[index]);
        }
        let (difference, miss) = divided_difference(&points[..count], noise);
        (count, (difference.abs() - miss).max(0.0))
    };
    match order {
        // `½·h²·x″`, with `x″ = 2·x[a, b, c]`.
        StepOrder::One => match difference(3) {
            (3, second) => h * h * second,
            _ => 0.0,
        },
        // `c·h³·x‴`, with `x‴ = 6·x[a, b, c, d]`; a stretch of three points
        // shows its second derivative alone, taken to change over one step.
        StepOrder::Two { error_constant } => match difference(STENCIL) {
            (STENCIL, third) => 6.0 * error_constant * h.powi(3) * third,
            (3, second) => 2.0 * error_constant * h * h * second,
            _ => 0.0,
        },
    }
}

impl Orbit<'_> {
    /// The [`StepLimit`] of every accepted step `traversal` took over `mesh`,
    /// with each step's truncation error held to `scale` raised to its order
    /// of the tolerance the orbit is certified within.
    pub(super) fn step_limits(
        &self,
        traversal: &Traversal,
        mesh: &[Value],
        scale: Value,
    ) -> Vec<StepLimit> {
        let accepted = &traversal.accepted;
        let tolerances = self.traversal_tolerances(traversal);
        let mut limits = Vec::with_capacity(accepted.len());
        let Some(first) = accepted.first() else {
            return limits;
        };
        let interval = |time: Value| {
            let index = mesh.partition_point(|&point| point < time);
            let start = index
                .checked_sub(1)
                .map_or(first.time, |previous| mesh[previous]);
            mesh.get(index).map(|end| end - start)
        };
        // A smooth stretch runs from the start of one order-one step to the
        // start of the next.
        let restarts = |point: &Accepted| matches!(point.order, Some(StepOrder::One));
        let mut begin = 0;
        while begin + 1 < accepted.len() {
            let end = accepted[begin + 2..]
                .iter()
                .position(restarts)
                .map_or(accepted.len(), |offset| begin + 2 + offset);
            let stretch = &accepted[begin..end];
            let times: Vec<Value> = stretch.iter().map(|point| point.time).collect();
            let mut errors: Vec<Value> = vec![0.0; stretch.len()];
            let mut values = vec![0.0; stretch.len()];
            for (state, tolerance) in tolerances.iter().enumerate() {
                for (value, point) in values.iter_mut().zip(stretch) {
                    *value = point.state[state];
                }
                let noise =
                    TRAVERSAL_RELTOL * values.iter().fold(0.0, |peak: Value, v| peak.max(v.abs()));
                for step in 1..stretch.len() {
                    let Some(order) = stretch[step].order else {
                        continue;
                    };
                    let error = truncation_error(&times, &values, step, order, noise);
                    errors[step] = errors[step].max(tolerance.deviation(error, 0.0));
                }
            }
            for step in 1..stretch.len() {
                let (Some(order), Some(interval)) = (stretch[step].order, interval(times[step]))
                else {
                    continue;
                };
                if errors[step] <= 0.0 {
                    continue;
                }
                let longest = scale * interval * errors[step].powf(-order.error_order().recip());
                limits.push(StepLimit {
                    start: times[step - 1],
                    end: times[step],
                    longest,
                });
                // What an order-one step too long leaves behind it is not the
                // circuit's.
                if step == 1 && longest < interval && 0.5 * interval >= self.guard {
                    break;
                }
            }
            begin = end - 1;
        }
        limits
    }
}

/// `mesh` with every interval longer than a limit inside it halved until it
/// is not, or until its halves would be shorter than `floor`.
pub(super) fn refine(mesh: &[Value], t0: Value, limits: &[StepLimit], floor: Value) -> Vec<Value> {
    let mut refined = Vec::with_capacity(mesh.len());
    let mut previous = t0;
    let mut pending: Vec<Value> = Vec::new();
    for &time in mesh {
        pending.push(time);
        while let Some(&end) = pending.last() {
            let length = end - previous;
            let first = limits.partition_point(|limit| limit.end <= previous);
            let longest = limits[first..]
                .iter()
                .take_while(|limit| limit.start < end)
                .fold(Value::INFINITY, |least, limit| least.min(limit.longest));
            let middle = previous + 0.5 * length;
            // A limit met but for rounding is met.
            if length > longest * (1.0 + 1.0e-6)
                && 0.5 * length >= floor
                && middle > previous
                && middle < end
            {
                pending.push(middle);
            } else {
                refined.push(end);
                previous = end;
                pending.pop();
            }
        }
    }
    refined
}

/// `mesh` with no interval longer than `ceiling`, as far as `floor` allows.
pub(super) fn under_ceiling(mesh: &[Value], t0: Value, ceiling: Value, floor: Value) -> Vec<Value> {
    let everywhere = StepLimit {
        start: t0,
        end: Value::INFINITY,
        longest: ceiling,
    };
    refine(mesh, t0, &[everywhere], floor)
}

/// `mesh` with every interval, including the first from `t0`, halved.
pub(super) fn halved(mesh: &[Value], t0: Value) -> Vec<Value> {
    let mut refined = Vec::with_capacity(2 * mesh.len());
    let mut previous = t0;
    for &time in mesh {
        let middle = previous + 0.5 * (time - previous);
        if middle > previous && middle < time {
            refined.push(middle);
        }
        refined.push(time);
        previous = time;
    }
    refined
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRAPEZOID: StepOrder = StepOrder::Two {
        error_constant: 1.0 / 12.0,
    };

    /// On unequal steps a cubic's third derivative and a parabola's second
    /// are exact, at the stretch's ends as inside it.
    #[test]
    fn the_truncation_error_is_the_formulas_own() {
        let times = [0.0, 0.1, 0.3, 0.45, 0.7, 0.8];
        let cubic = times.map(|t: Value| 2.0 * t.powi(3) - t);
        let parabola = times.map(|t: Value| 3.0 * t * t + t);
        for step in 1..times.len() {
            let h = times[step] - times[step - 1];
            let error = truncation_error(&times, &cubic, step, TRAPEZOID, 0.0);
            assert!((error / (h.powi(3) * 12.0 / 12.0) - 1.0).abs() < 1.0e-9);
            let error = truncation_error(&times, &parabola, step, StepOrder::One, 0.0);
            assert!((error / (0.5 * h * h * 6.0) - 1.0).abs() < 1.0e-9);
            let noise = truncation_error(&times, &parabola, step, TRAPEZOID, 1.0e-12);
            assert_eq!(noise, 0.0, "a third difference of roundoff is no error");
        }
    }

    #[test]
    fn halving_halves_every_interval_from_the_boundary() {
        assert_eq!(halved(&[1.0, 2.0], 0.0), vec![0.5, 1.0, 1.5, 2.0]);
    }

    /// An interval is halved until it holds every limit that reaches into
    /// it and no further, and the old points stay.
    #[test]
    fn refinement_halves_the_intervals_their_limits_ask_for() {
        let limit = |start: Value, end: Value, longest: Value| StepLimit {
            start,
            end,
            longest,
        };
        let mesh = [1.0, 2.0, 3.0];
        let limits = [limit(0.0, 1.0, 1.0), limit(1.2, 1.3, 0.3)];
        assert_eq!(
            refine(&mesh, 0.0, &limits, 1.0e-6),
            vec![1.0, 1.25, 1.5, 2.0, 3.0]
        );
        assert_eq!(
            refine(&mesh, 0.0, &limits, 0.4),
            vec![1.0, 1.5, 2.0, 3.0],
            "no step is shorter than the floor"
        );
        assert_eq!(
            under_ceiling(&mesh, 0.5, 0.5, 1.0e-6),
            vec![1.0, 1.5, 2.0, 2.5, 3.0]
        );
    }
}
