//! Shared by the simulator and standalone Nyquist readers. Only interpolate
//! within a defined run. A zero splits it and cannot be a logarithmic node.

const SAMPLES: usize = 6;

/// A local log-frequency bracket. Six nearly equally spaced samples retain
/// the accuracy of a five-points-per-decade sweep through coincident poles.
/// A single large gap beside tightly clustered nodes makes that polynomial
/// ill conditioned. There, use only the two endpoints and let the engine
/// resolve the bracket with additional measurements when it can.
pub(super) struct Bracket {
    start: usize,
    step: usize,
    len: usize,
    nodes: [f64; SAMPLES],
}

impl Bracket {
    pub(super) fn new(
        index: usize,
        len: usize,
        log_frequency: impl Fn(usize) -> Option<f64>,
    ) -> Option<Self> {
        // Grow out from the crossed pair. Cache each log coordinate on
        // first visit and stop immediately at the nearest zero on each side.
        let mut nodes = [0.0; SAMPLES];
        nodes[0] = log_frequency(index)?;
        nodes[1] = log_frequency(index + 1)?;
        let mut start = index;
        let mut end = index + 2;
        let mut left = start > 0;
        let mut right = end < len;
        while end - start < SAMPLES && (left || right) {
            if left && (index - start < SAMPLES / 2 - 1 || !right) {
                if let Some(log) = log_frequency(start - 1) {
                    nodes.copy_within(..end - start, 1);
                    nodes[0] = log;
                    start -= 1;
                    left = start > 0;
                } else {
                    left = false;
                }
            } else if let Some(log) = log_frequency(end) {
                nodes[end - start] = log;
                end += 1;
                right = end < len;
            } else {
                right = false;
            }
        }
        let step = index - start;
        let (lo, hi) = (nodes[step], nodes[step + 1]);
        if !lo.is_finite() || !hi.is_finite() || lo >= hi {
            return None;
        }
        let mut min = hi - lo;
        let mut max = min;
        for pair in nodes[..end - start].windows(2) {
            let gap = pair[1] - pair[0];
            min = min.min(gap);
            max = max.max(gap);
        }
        if max > 2.0 * min {
            nodes[0] = lo;
            nodes[1] = hi;
            return Some(Self {
                start: index,
                step: 0,
                len: 2,
                nodes,
            });
        }
        Some(Self {
            start,
            step,
            len: end - start,
            nodes,
        })
    }

    /// Keep both the solved quantity and the other ordinate inside their
    /// measured endpoint ranges, including in the presence of ringing.
    pub(super) fn at(&self, sample: impl Fn(usize) -> f64, x: f64) -> f64 {
        let index = self.start + self.step;
        let (a, b) = (sample(index), sample(index + 1));
        let nodes = &self.nodes[..self.len];
        let mut total = 0.0;
        for (i, &xi) in nodes.iter().enumerate() {
            let mut term = sample(self.start + i);
            for (j, &xj) in nodes.iter().enumerate() {
                if i != j {
                    term *= (x - xj) / (xi - xj);
                }
            }
            total += term;
        }
        total.clamp(a.min(b), a.max(b))
    }

    pub(super) fn solve(&self, sample: impl Fn(usize) -> f64, target: f64) -> Option<f64> {
        let (mut lo, mut hi) = (self.nodes[self.step], self.nodes[self.step + 1]);
        // Build Newton coefficients once. Bisection then evaluates only a
        // nested polynomial with cached coordinates and endpoint residuals.
        let mut coefficients = [0.0; SAMPLES];
        for (i, c) in coefficients[..self.len].iter_mut().enumerate() {
            *c = sample(self.start + i);
        }
        let (low, high) = (
            coefficients[self.step] - target,
            coefficients[self.step + 1] - target,
        );
        if !low.is_finite() || !high.is_finite() {
            return None;
        }
        if low == 0.0 {
            return Some(lo);
        }
        if high == 0.0 {
            return Some(hi);
        }
        if low.is_sign_positive() == high.is_sign_positive() {
            return None;
        }
        if self.len == 2 {
            return Some(lo + (hi - lo) * (-low / (high - low)));
        }
        for order in 1..self.len {
            for i in (order..self.len).rev() {
                coefficients[i] = (coefficients[i] - coefficients[i - 1])
                    / (self.nodes[i] - self.nodes[i - order]);
            }
        }
        for _ in 0..80 {
            let middle = 0.5 * (lo + hi);
            if middle == lo || middle == hi {
                break;
            }
            let mut y = coefficients[self.len - 1];
            for i in (0..self.len - 1).rev() {
                y = coefficients[i] + (middle - self.nodes[i]) * y;
            }
            if !y.is_finite() {
                return None;
            }
            if y == target {
                return Some(middle);
            }
            if low.is_sign_positive() == (y - target).is_sign_positive() {
                lo = middle;
            } else {
                hi = middle;
            }
        }
        Some(0.5 * (lo + hi))
    }
}
