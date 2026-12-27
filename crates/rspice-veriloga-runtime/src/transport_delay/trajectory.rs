//! The solver certifies continuous piecewise affine durations. Between
//! knots of the clipped duration the read time t - td(t) is monotone in
//! either direction.
use super::DelayBuffer;

#[derive(Debug, Clone, PartialEq)]
pub struct DelayTrajectory(std::sync::Arc<[(f64, f64)]>);

impl DelayTrajectory {
    /// Store the continuous, clipped duration as (time, duration) knots.
    pub fn new(points: &[(f64, f64)], maximum: f64) -> Option<Self> {
        if points.first()?.0 != 0.0 || !maximum.is_finite() || maximum <= 0.0 {
            return None;
        }
        let mut knots = Vec::with_capacity(points.len());
        for (i, &(time, duration)) in points.iter().enumerate() {
            if !(time.is_finite() && duration.is_finite() && duration > 0.0) {
                return None;
            }
            if i > 0 {
                let (from, d) = points[i - 1];
                if time <= from {
                    return None;
                }
                if d.min(duration) < maximum && maximum < d.max(duration) {
                    let crossing = from + (time - from) * ((maximum - d) / (duration - d));
                    if !(from < crossing && crossing < time) {
                        return None;
                    }
                    knots.push((crossing, maximum));
                }
            }
            knots.push((time, duration.min(maximum)));
        }
        Some(Self(knots.into()))
    }

    fn read_time(&self, time: f64) -> f64 {
        let end = self.0.partition_point(|&(at, _)| at <= time);
        let (a, d) = self.0[end - 1];
        let Some(&(b, e)) = self.0.get(end) else {
            return time - d;
        };
        let left = a - d;
        let right = b - e;
        left + ((time - a) / (b - a)) * (right - left)
    }

    fn next_knot(&self, time: f64) -> Option<f64> {
        self.0
            .get(self.0.partition_point(|&(at, _)| at <= time))
            .map(|p| p.0)
    }

    pub(super) fn at_knot(&self, time: f64) -> bool {
        time > 0. && self.next_knot(time.next_down()) == Some(time)
    }

    pub(super) fn agrees(&self, time: f64, delay: f64) -> bool {
        ((time - delay) - self.read_time(time)).abs() <= 128. * f64::EPSILON * time.max(delay)
    }
}

impl DelayBuffer {
    /// Install a per-instance trajectory before the first transient
    /// candidate. Checkpoint restore derives it again from the circuit.
    pub fn set_trajectory(&mut self, trajectory: Option<DelayTrajectory>) {
        self.bounded_constant = None;
        self.trajectory = trajectory;
    }

    /// Always stop at a turn. On the current segment only the nearest
    /// pending input event in the direction of travel can arrive first.
    pub(super) fn next_moving_event(&self, path: &DelayTrajectory, time: f64) -> Option<f64> {
        let knot = path.next_knot(time);
        let start = path.read_time(time);
        let end = knot.map_or(f64::INFINITY, |t| path.read_time(t));
        let forward = end >= start;
        let after = self.left_limits.partition_point(|&(t, _)| t <= start);
        let event = if forward {
            Some(after)
        } else {
            after.checked_sub(1)
        };
        let Some(&(edge, _)) = event.and_then(|i| self.left_limits.get(i)) else {
            return knot;
        };
        let reached = |t| (path.read_time(t) >= edge) == forward;
        let upper = knot.unwrap_or_else(|| (edge + path.0.last().unwrap().1).next_up());
        if !upper.is_finite() || upper <= time || !reached(upper) {
            return knot;
        }
        // Locate the first represented time on the new side. The same
        // comparison below makes trial evaluation and restart agree exactly.
        let (mut lo, mut hi) = (time.abs().to_bits(), upper.to_bits());
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if reached(f64::from_bits(mid)) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Some(f64::from_bits(hi))
    }

    pub(super) fn moving_arrivals(
        &self,
        path: &DelayTrajectory,
        time: f64,
    ) -> Option<(usize, usize)> {
        if self.left_limits.is_empty() || time <= 0.0 {
            return None;
        }
        let a = path.read_time(time.next_down());
        let b = path.read_time(time);
        let i = self.left_limits.partition_point(|&(t, _)| t <= a);
        let j = self.left_limits.partition_point(|&(t, _)| t <= b);
        (i != j).then_some((i, j))
    }

    /// A reverse sweep approaches an input edge from its right. The
    /// landing solves that value until the outgoing interval.
    pub(super) fn moving_limit(&self, path: &DelayTrajectory, time: f64) -> Option<f64> {
        let (i, j) = self.moving_arrivals(path, time)?;
        if (i < j) != self.event_probe.outgoing_arrivals {
            Some(self.left_limits[i.min(j)].1)
        } else {
            let t = self.left_limits[i.max(j) - 1].0;
            Some(self.samples[self.samples.partition_point(|&(s, _)| s < t)].1)
        }
    }
}
