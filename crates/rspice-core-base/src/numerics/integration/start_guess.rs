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

    /// Whether starts are asked for.
    pub(super) fn is_enabled(&self) -> bool {
        self.judged.is_some()
    }

    /// Forget every point.
    pub(super) fn clear(&mut self) {
        self.differences.clear();
        self.held = 0;
        self.terms = 0;
    }

    /// How many values [`Self::saved`] may hold for `unknowns`.
    pub(super) fn saved_lengths(unknowns: usize) -> [usize; POINTS + 1] {
        std::array::from_fn(|held| held.saturating_mul(unknowns.saturating_add(1)))
    }

    /// What a run that goes on from here has to know: the number of terms, how
    /// long before the last point each other one is, and the differences.
    pub(super) fn saved(&self) -> Vec<Value> {
        if self.held == 0 {
            return Vec::new();
        }
        let mut saved = vec![self.terms as Value];
        saved.extend(&self.spans[..self.held - 1]);
        (saved).extend((self.differences.iter()).flat_map(|differences| &differences[..self.held]));
        saved
    }

    /// The points `saved` tells of, the last of which is `solution`, judged as
    /// these are.
    pub(super) fn restored(&self, saved: &[Value], solution: &[Value]) -> Result<Self, String> {
        let mut restored = Self {
            judged: self.judged,
            ..Self::default()
        };
        if saved.is_empty() {
            return Ok(restored);
        }
        let held = (Self::saved_lengths(solution.len()).iter())
            .position(|&length| length == saved.len())
            .ok_or("the saved starting points do not fit the solution")?;
        let (&terms, saved) = saved.split_first().ok_or("no starting point was saved")?;
        let (spans, differences) = saved.split_at(held - 1);
        let ascends = spans
            .iter()
            .try_fold(0.0, |last, &span| (span > last).then_some(span));
        if ascends.is_none() || !saved.iter().all(|value| value.is_finite()) {
            return Err("the saved starting points are not in order".to_string());
        }
        restored.terms = (1..=held)
            .find(|&count| terms == count as Value)
            .ok_or("a start is saved with more terms than points")?;
        restored.held = held;
        restored.spans[..held - 1].copy_from_slice(spans);
        for (saved, value) in differences.chunks_exact(held).zip(solution) {
            if saved[0].to_bits() != value.to_bits() {
                return Err(
                    "the last saved starting point is not the accepted solution".to_string()
                );
            }
            let mut differences = [0.0; POINTS];
            differences[..held].copy_from_slice(saved);
            restored.differences.push(differences);
        }
        Ok(restored)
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
        if self.held == 0
            || self.differences.len() != solution.len()
            || dt <= 0.0
            || !dt.is_finite()
        {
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
        let mut misses: [Value; POINTS] = [0.0; POINTS];
        for (row, (differences, &value)) in self.differences.iter_mut().zip(solution).enumerate() {
            let mut difference = value;
            for (kept, weight) in differences.iter_mut().zip(&weights).take(held) {
                let before = std::mem::replace(kept, difference);
                difference -= weight * before;
            }
            if row < nodes {
                let part = 1.0 / (absolute + relative * value.abs());
                // Judge the worst normalized voltage miss. Parallel copies
                // of a device repeat its internal voltages, and must not
                // give those voltages more weight in choosing the order.
                for (miss, difference) in misses[1..].iter_mut().zip(&differences[1..]) {
                    *miss = miss.max(difference.abs() * part);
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
    fn parallel_copies_of_a_node_do_not_change_the_start() {
        // A ramp favors the line by three. A corner favors the constant
        // by two, whether it is seen on one internal node or two.
        for copies in 1..=2 {
            let mut guess = StartGuess::default();
            guess.enable(copies + 1, 0.0, 1.0);
            for (ramp, corner) in [(0.0, 0.0), (3.0, 2.0), (6.0, 2.0)] {
                guess.record(&[ramp, corner, corner][..=copies], 1.0);
            }
            let mut start = Vec::new();
            assert!(guess.find(1.0, &mut start));
            assert_eq!(start, [9.0, 2.0, 2.0][..=copies]);
        }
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
    fn a_saved_start_goes_on_as_the_one_it_was_saved_from() {
        let mut guess = followed([0.0, 0.1, 0.25, 0.3, 0.5], Value::sin);
        for count in [5, 6, 6] {
            let last = [guess.differences[0][0]];
            let saved = guess.saved();
            assert_eq!(saved.len(), 2 * count);
            assert!(StartGuess::saved_lengths(1).contains(&saved.len()));
            let mut fresh = StartGuess::default();
            assert!(!fresh.restored(&saved, &last).unwrap().is_enabled());
            fresh.enable(1, 1e-3, 1e-6);
            assert!(fresh.restored(&saved, &[0.7]).is_err());
            let mut restored = fresh.restored(&saved, &last).unwrap();
            for guess in [&mut guess, &mut restored] {
                guess.record(&[0.6_f64.sin()], 0.1);
            }
            assert_eq!(format!("{guess:?}"), format!("{restored:?}"));
        }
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
