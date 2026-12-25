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
        let mut start = index;
        let mut end = index + 2;
        while start > 0 && index - start < SAMPLES / 2 - 1 && log_frequency(start - 1).is_some() {
            start -= 1;
        }
        while end < len && end - start < SAMPLES && log_frequency(end).is_some() {
            end += 1;
        }
        while start > 0 && end - start < SAMPLES && log_frequency(start - 1).is_some() {
            start -= 1;
        }
        let mut nodes = [0.0; SAMPLES];
        for (offset, node) in nodes[..end - start].iter_mut().enumerate() {
            *node = log_frequency(start + offset)?;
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
        let value = |x| self.at(&sample, x) - target;
        let (low, high) = (value(lo), value(hi));
        if !(low.is_finite() && high.is_finite()) || low * high > 0.0 {
            return None;
        }
        if low == 0.0 {
            return Some(lo);
        }
        if high == 0.0 {
            return Some(hi);
        }
        for _ in 0..80 {
            let middle = 0.5 * (lo + hi);
            if value(lo) * value(middle) <= 0.0 {
                hi = middle;
            } else {
                lo = middle;
            }
        }
        Some(0.5 * (lo + hi))
    }
}
