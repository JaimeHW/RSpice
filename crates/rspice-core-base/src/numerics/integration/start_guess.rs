//! Where Newton's method starts to look for the solution of the next step.
//!
//! The start is the polynomial through the last accepted points, carried on to
//! the end of the step. It takes no part in what the solution is or in whether
//! it is accepted, but the nearer it is, the fewer iterates the step needs: an
//! iterate that moves less than the tolerance is the last one, and the distance
//! left after an iterate goes with the square of the distance before it.
//!
//! How many points the polynomial best goes through depends on the waveform.
//! On a smooth one each further point brings the start closer by about the part
//! of the waveform's own time a step is; past a corner, or where the points
//! alternate, each one takes it further away. The accepted point itself tells:
//! the order that would have come closest to it is taken for the next one.
//!
//! The points are kept as differences: the first is the last point itself, and
//! the one at `k` how far the last point is from the polynomial through the `k`
//! points before it. So the error of every order is there to be compared, and
//! the next start is a weighted sum of them.

use crate::Value;

/// The points looked back on, one more than the longest polynomial takes.
const POINTS: usize = 6;

/// The accepted points a start is found from.
#[derive(Clone, Debug, Default)]
pub(super) struct StartGuess {
    /// The unknowns the orders are compared by: the first so many, with their
    /// relative and absolute tolerance. None where no start is asked for.
    judged: Option<(usize, Value, Value)>,
    /// The differences of each unknown.
    differences: Vec<[Value; POINTS]>,
    /// How long before the last point each of the points before it is.
    spans: [Value; POINTS - 1],
    /// How many points there are.
    held: usize,
    /// How many of the differences the next start takes.
    terms: usize,
}

impl StartGuess {
    /// Have starts be found, by orders compared over the first `nodes`
    /// unknowns.
    pub(super) fn enable(&mut self, nodes: usize, relative: Value, absolute: Value) {
        self.judged = Some((nodes, relative, absolute));
    }

    /// Forget every point.
    pub(super) fn clear(&mut self) {
        self.differences.clear();
        self.held = 0;
        self.terms = 0;
    }

    /// The weights of the differences in a value `dt` after the last point.
    fn weights(&self, dt: Value) -> [Value; POINTS] {
        let mut weights = [1.0; POINTS];
        let mut before = 0.0;
        for (order, &span) in (1..self.held.max(1)).zip(&self.spans) {
            weights[order] = weights[order - 1] * ((dt + before) / span);
            before = span;
        }
        weights
    }

    /// Take `solution`, accepted `dt` after the last point.
    pub(super) fn record(&mut self, solution: &[Value], dt: Value) {
        let Some((nodes, relative, absolute)) = self.judged else {
            return;
        };
        if self.held == 0 || self.differences.len() != solution.len() || !(dt > 0.0) {
            self.differences.clear();
            (self.differences).extend(solution.iter().map(|&value| {
                let mut differences = [0.0; POINTS];
                differences[0] = value;
                differences
            }));
            (self.held, self.terms) = (1, 1);
            return;
        }
        let weights = self.weights(dt);
        let held = (self.held + 1).min(POINTS);
        let mut misses = [0.0; POINTS];
        for (row, (differences, &value)) in self.differences.iter_mut().zip(solution).enumerate() {
            let mut difference = value;
            for (kept, weight) in differences.iter_mut().zip(&weights).take(held) {
                let before = std::mem::replace(kept, difference);
                difference -= weight * before;
            }
            if row < nodes {
                let part = 1.0 / (absolute + relative * value.abs());
                for (miss, difference) in misses.iter_mut().zip(differences) {
                    *miss += difference.abs() * part;
                }
            }
        }
        self.spans.copy_within(..POINTS - 2, 1);
        for span in &mut self.spans[1..] {
            *span += dt;
        }
        self.spans[0] = dt;
        self.held = held;
        // The difference at `k` is the miss of the polynomial through `k`
        // points. The line through the first two is not judged yet.
        self.terms = if held == 2 { 2 } else { 1 };
        for terms in 2..held {
            if misses[terms] < misses[self.terms] {
                self.terms = terms;
            }
        }
    }

    /// Put the start of a step of `dt` from the last point into `start`.
    pub(super) fn find(&self, dt: Value, start: &mut Vec<Value>) -> bool {
        if self.terms == 0 {
            return false;
        }
        let weights = self.weights(dt);
        let weights = &weights[..self.terms];
        start.clear();
        start.extend(self.differences.iter().map(|differences| {
            let terms = weights.iter().zip(differences);
            terms.fold(0.0, |sum, (weight, difference)| sum + weight * difference)
        }));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn followed(
        points: impl IntoIterator<Item = Value>,
        of: impl Fn(Value) -> Value,
    ) -> StartGuess {
        let mut guess = StartGuess::default();
        guess.enable(1, 1e-3, 1e-6);
        let mut last = 0.0;
        for time in points {
            guess.record(&[of(time)], time - last);
            last = time;
        }
        guess
    }

    #[test]
    fn a_start_carries_a_polynomial_on_over_uneven_steps() {
        let cubic = |t: Value| 1.0 + t * (2.0 - t * (0.5 + 0.25 * t));
        let guess = followed([0.0, 0.1, 0.25, 0.3, 0.5, 0.65], cubic);
        assert!(guess.terms >= 4, "{guess:?}");
        let mut start = Vec::new();
        assert!(guess.find(0.2, &mut start));
        assert!((start[0] - cubic(0.85)).abs() < 1e-12, "{start:?}");
    }

    #[test]
    fn a_waveform_that_alternates_is_not_carried_on() {
        let guess = followed((0..9).map(Value::from), |t| {
            if t % 2.0 == 0.0 { 1.0 } else { -1.0 }
        });
        assert_eq!(guess.terms, 1);
    }

    #[test]
    fn a_corner_is_left_by_few_points() {
        let ramp = |t: Value| (t - 5.0).max(0.0);
        let guess = followed((0..8).map(Value::from), ramp);
        let mut start = Vec::new();
        assert!(guess.find(1.0, &mut start));
        assert_eq!(start, [3.0], "{guess:?}");
    }
}
