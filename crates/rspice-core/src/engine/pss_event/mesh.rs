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
//! - **The integration's restarts.** The step that leaves a switch's change,
//!   a source's corner or the boundary restarts the integration, at order one
//!   on a second-order formula, where a state's slope may jump, so no
//!   difference is taken across its start. Backward Euler takes every step at
//!   order one and restarts only there. The order-one step also damps what
//!   the change leaves faster than the mesh, and one too long to resolve it
//!   leaves the trapezoid ringing after it: the steps that follow are sized
//!   once it is short enough.
//! - **The traversal's own landings.** A traversal also lands where no mesh
//!   point is, on a switch's change or a source's corner ([`landings`]). The
//!   stretches either side of one are halved apart, and a mesh point that
//!   leaves a sliver beside one, next to a long step, is left out
//!   ([`clear_of`]): a landing that moves across a mesh point changes which
//!   steps the period takes, and the period map jumps by the long one's
//!   error.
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
use crate::engine::transient::switch_crossing::least_resolution;

/// The longest mesh interval that resolves the circuit over one accepted
/// step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StepLimit {
    pub(super) start: Value,
    pub(super) end: Value,
    pub(super) longest: Value,
}

/// The least distance between a landing and a mesh point, as a share of the
/// step on the point's other side.
const CLEARANCE: Value = 0.25;

/// The instants `traversal` landed on by itself between two points of `mesh`
/// and started afresh from: a switch's change, or a source's corner.
pub(super) fn landings(traversal: &Traversal, mesh: &[Value]) -> Vec<Value> {
    traversal
        .accepted
        .windows(2)
        .skip(1)
        .filter(|pair| pair[1].restart)
        .map(|pair| pair[0].time)
        .filter(|time| {
            mesh.binary_search_by(|point| point.total_cmp(time))
                .is_err()
        })
        .collect()
}

/// The points of `mesh` that `traversal` started afresh from: a source's
/// corner that the mesh holds.
pub(super) fn corners(traversal: &Traversal, mesh: &[Value]) -> Vec<Value> {
    traversal
        .accepted
        .windows(2)
        .skip(1)
        .filter(|pair| pair[1].restart)
        .map(|pair| pair[0].time)
        .filter(|time| mesh.binary_search_by(|point| point.total_cmp(time)).is_ok())
        .collect()
}

/// `mesh`, from `t0`, with its points carried along as each of the `landings`
/// in it moves to its place in `moved`. The `corners` and the period's two
/// ends stay, and the points between two of all these keep their proportions:
/// a run that lands where `moved` has it then steps past each landing as the
/// run that landed at `landings` did, where over `mesh` itself it would step
/// past other points.
///
/// `None` where the landings do not correspond, or one moves past a corner or
/// another landing.
pub(super) fn carried(
    mesh: &[Value],
    t0: Value,
    corners: &[Value],
    (landings, moved): (&[Value], &[Value]),
) -> Option<Vec<Value>> {
    if landings.len() != moved.len() {
        return None;
    }
    let end = *mesh.last()?;
    let mut held: Vec<(Value, Value)> = [t0, end]
        .iter()
        .chain(
            corners
                .iter()
                .filter(|&&corner| corner > t0 && corner < end),
        )
        .map(|&time| (time, time))
        .chain(landings.iter().copied().zip(moved.iter().copied()))
        .collect();
    held.sort_by(|a, b| a.0.total_cmp(&b.0));
    if !held
        .windows(2)
        .all(|pair| pair[1].0 > pair[0].0 && pair[1].1 > pair[0].1)
    {
        return None;
    }
    let carried: Vec<Value> = mesh
        .iter()
        .map(|&time| {
            let next = held.partition_point(|&(from, _)| from < time);
            let (from, to) = held[next];
            if from == time || next == 0 {
                return to;
            }
            let (start, start_to) = held[next - 1];
            if from == to && start == start_to {
                return time;
            }
            start_to + (time - start) * ((to - start_to) / (from - start))
        })
        .collect();
    carried
        .windows(2)
        .all(|pair| pair[1] > pair[0])
        .then_some(carried)
}

/// The points of `mesh` and the `landings` between them in order, each with
/// whether it is the mesh's.
fn stretches(mesh: &[Value], landings: &[Value]) -> Vec<(Value, bool)> {
    let mut ends: Vec<(Value, bool)> = mesh
        .iter()
        .map(|&time| (time, true))
        .chain(landings.iter().map(|&time| (time, false)))
        .collect();
    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    ends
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
        let tolerances = self.state_tolerances(&[traversal]);
        let mut limits = Vec::with_capacity(accepted.len());
        let Some(first) = accepted.first() else {
            return limits;
        };
        let ends = stretches(mesh, &landings(traversal, mesh));
        let interval = |time: Value| {
            let index = ends.partition_point(|&(end, _)| end < time);
            let start = index
                .checked_sub(1)
                .map_or(first.time, |previous| ends[previous].0);
            ends.get(index).map(|(end, _)| end - start)
        };
        // A smooth stretch runs from the start of one restart to the start of
        // the next, or to the point before a filter's output jumps.
        let ends_before = |point: &Accepted| point.restart || point.jumps;
        let mut begin = 0;
        while begin + 1 < accepted.len() {
            // The sliver that holds a jump is as long as it is laid.
            if accepted[begin + 1].jumps {
                begin += 1;
                continue;
            }
            let end = accepted[begin + 2..]
                .iter()
                .position(ends_before)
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

/// `mesh` with every interval, cut at the `landings` inside it, halved where
/// it is longer than a limit inside it until it is not, or until its halves
/// would be shorter than `floor`.
pub(super) fn refine(
    mesh: &[Value],
    landings: &[Value],
    t0: Value,
    limits: &[StepLimit],
    floor: Value,
) -> Vec<Value> {
    let mut refined = Vec::with_capacity(mesh.len());
    let mut previous = t0;
    let mut pending: Vec<(Value, bool)> = Vec::new();
    for stretch in stretches(mesh, landings) {
        pending.push(stretch);
        while let Some(&(end, laid)) = pending.last() {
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
                pending.push((middle, true));
            } else {
                if laid {
                    refined.push(end);
                }
                previous = end;
                pending.pop();
            }
        }
    }
    refined
}

/// `mesh` with no interval longer than `ceiling`, as far as `floor` allows.
pub(super) fn under_ceiling(
    mesh: &[Value],
    landings: &[Value],
    t0: Value,
    ceiling: Value,
    floor: Value,
) -> Vec<Value> {
    let everywhere = StepLimit {
        start: t0,
        end: Value::INFINITY,
        longest: ceiling,
    };
    refine(mesh, landings, t0, &[everywhere], floor)
}

/// The longest interval of `mesh`, the first from `t0`.
pub(super) fn longest(mesh: &[Value], t0: Value) -> Value {
    std::iter::once(&t0)
        .chain(mesh)
        .zip(mesh)
        .fold(0.0, |longest, (start, end)| longest.max(end - start))
}

/// `mesh` with every interval, including the first from `t0` and cut at the
/// `landings` inside it, halved where each half is at least two of the
/// crossing search's resolutions long ([`least_resolution`]).
///
/// Two landings may lie a search's resolution apart, where a change carries
/// a control across its threshold just after the crossing it follows. A
/// point laid between them lies within that resolution of a crossing, which
/// the search takes as dated at the point it leaves, though no landing dates
/// it there: a buck's clock edge and the flip-flop it sets went undated on
/// the finer mesh, and its recurrence gave way to differences.
///
/// Every longer stretch is halved, however short. A stretch shorter than a
/// millionth of the period can lie where the circuit still moves fast after
/// a switch changes, and a halving that skips it compares two answers that
/// share its error: a body-diode buck's response to its control settled
/// 0.8% from its transient's, and came within 3.3e-4 of it once the
/// picoseconds at its switch's opening were halved too.
pub(super) fn halved(mesh: &[Value], landings: &[Value], t0: Value) -> Vec<Value> {
    let mut refined = Vec::with_capacity(2 * (mesh.len() + landings.len()));
    let mut previous = t0;
    for (time, laid) in stretches(mesh, landings) {
        let half = 0.5 * (time - previous);
        let middle = previous + half;
        if half >= 2.0 * least_resolution(time) && middle > previous && middle < time {
            refined.push(middle);
        }
        if laid {
            refined.push(time);
        }
        previous = time;
    }
    refined
}

/// `mesh` without the points that crowd one of `landings`: those closer to it
/// than [`CLEARANCE`] of the step on their other side. The short steps a run
/// restarts by after a change grow from one to the next and stay, as noise
/// may need them where the orbit does not. A source's corner may go, since a
/// traversal lands on every one; the last point and those `kept` stay.
pub(super) fn clear_of(
    mesh: &[Value],
    landings: &[Value],
    t0: Value,
    kept: impl Fn(Value) -> bool,
) -> Vec<Value> {
    let ends = stretches(mesh, landings);
    let mut crowds = vec![false; ends.len()];
    let mut clear = |landing: Value, outward: &mut dyn Iterator<Item = usize>| {
        let mut outward = outward.peekable();
        while let Some(index) = outward.next() {
            let (time, laid) = ends[index];
            let beyond = match outward.peek() {
                Some(&next) => ends[next].0,
                None if time < landing => t0,
                None => break,
            };
            if !laid || kept(time) || (time - landing).abs() >= CLEARANCE * (beyond - time).abs() {
                break;
            }
            crowds[index] = true;
        }
    };
    for (index, &(landing, laid)) in ends.iter().enumerate() {
        if !laid {
            clear(landing, &mut (0..index).rev());
            clear(landing, &mut (index + 1..ends.len()));
        }
    }
    ends.iter()
        .zip(crowds)
        .filter(|((_, laid), crowds)| *laid && !crowds)
        .map(|(&(time, _), _)| time)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRAPEZOID: StepOrder = StepOrder::Two {
        error_constant: 1.0 / 12.0,
    };

    /// A landing that moves takes the points beside it along in proportion,
    /// as far as the corner on either side, and every other point stays. One
    /// that would pass a corner, or has none to correspond to, carries none.
    #[test]
    fn a_carried_mesh_keeps_its_proportions_beside_a_landing_that_moves() {
        let mesh = [1.0, 2.0, 4.0, 4.5, 6.0, 8.0, 9.0];
        let corners = [2.0, 8.0];
        let carry =
            |landings: &[Value], moved: &[Value]| carried(&mesh, 0.0, &corners, (landings, moved));
        assert_eq!(
            carry(&[4.0], &[5.0]),
            Some(vec![1.0, 2.0, 5.0, 5.375, 6.5, 8.0, 9.0])
        );
        assert_eq!(carry(&[5.0], &[5.0]), Some(mesh.to_vec()));
        assert_eq!(carry(&[4.0], &[8.0]), None);
        assert_eq!(carry(&[4.0], &[1.5]), None);
        assert_eq!(carry(&[4.0], &[]), None);
    }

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
        assert_eq!(halved(&[1.0, 2.0], &[], 0.0), vec![0.5, 1.0, 1.5, 2.0]);
        assert_eq!(
            halved(&[1.0, 2.0], &[1.5], 0.0),
            vec![0.5, 1.0, 1.25, 1.75, 2.0],
            "a landing is an end of the stretches beside it, and no mesh point"
        );
        // Two landings a resolution apart, and two a few more apart.
        let (close, apart) = (
            1.5 + least_resolution(1.5),
            1.5 + 8.0 * least_resolution(1.5),
        );
        assert_eq!(
            halved(&[1.0, 2.0], &[1.5, close], 0.0),
            vec![0.5, 1.0, 1.25, close + 0.5 * (2.0 - close), 2.0],
            "no point is laid within two resolutions of a landing"
        );
        assert_eq!(
            halved(&[1.0, 2.0], &[1.5, apart], 0.0),
            vec![
                0.5,
                1.0,
                1.25,
                1.5 + 0.5 * (apart - 1.5),
                apart + 0.5 * (2.0 - apart),
                2.0
            ],
            "a stretch however short is halved where its halves clear them"
        );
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
            refine(&mesh, &[], 0.0, &limits, 1.0e-6),
            vec![1.0, 1.25, 1.5, 2.0, 3.0]
        );
        assert_eq!(
            refine(&mesh, &[], 0.0, &limits, 0.4),
            vec![1.0, 1.5, 2.0, 3.0],
            "no step is shorter than the floor"
        );
        assert_eq!(
            under_ceiling(&mesh, &[], 0.5, 0.5, 1.0e-6),
            vec![1.0, 1.5, 2.0, 2.5, 3.0]
        );
    }

    /// A point crowds a landing closer than a quarter of the step on its other
    /// side. Steps that grow away from one stay, as do the period's end and a
    /// kept point.
    #[test]
    fn a_mesh_keeps_clear_of_the_landings_inside_it() {
        let mesh = [1.0, 1.999, 2.02, 2.06, 2.2, 3.0, 3.9999];
        let clear =
            |landings: &[Value], kept: Value| clear_of(&mesh, landings, 0.0, |time| time == kept);
        assert_eq!(
            clear(&[2.0], 0.0),
            vec![1.0, 2.02, 2.06, 2.2, 3.0, 3.9999],
            "a sliver before the landing goes, the growing steps after it stay"
        );
        assert_eq!(clear(&[2.0], 1.999), mesh.to_vec());
        assert_eq!(
            clear(&[0.9, 2.95], 0.0),
            vec![1.999, 2.02, 2.06, 2.2, 3.9999]
        );
        assert_eq!(clear(&[3.99], 0.0), mesh.to_vec(), "the period's end stays");
    }
}
