//! The Newton iterates of rate-limited code model outputs; the rule they obey
//! is [`rspice_veriloga_runtime::rate_limit`]'s.

use crate::Value;
use rspice_veriloga_runtime::rate_limit::RateLimitIterate;
use std::cmp::Ordering;

/// What one instance's rate-limited outputs left at their last evaluation,
/// lent to it for the next one.
#[derive(Debug)]
pub(crate) struct LentRateLimitIterates {
    /// The iterate now being evaluated.
    iterate: u64,
    /// The place in [`RateLimitIterates`] this goes back to.
    slot: usize,
    outputs: Vec<Option<RateLimitIterate>>,
}

/// Where a model's context holds what it was lent, for one evaluation.
///
/// A context is copied to undo an evaluation that fails, or for another
/// evaluation than this one, so a copy holds no loan.
#[derive(Debug, Default)]
pub(crate) struct RateLimitLoan(pub(crate) Option<LentRateLimitIterates>);

impl Clone for RateLimitLoan {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl LentRateLimitIterates {
    /// The tangent to stamp for output `element`, and what the next iterate
    /// needs to know of this one.
    ///
    /// `output` is the model's output and slope, `line` the value and slope of
    /// the straight line at the same input. The next solve makes another
    /// iterate even where it leaves this input as it was, as it does when a
    /// source sets the input. That one starts from the line, so it gets the
    /// model's output, and no output stays on its line for ever.
    pub(super) fn linearize(
        &mut self,
        element: usize,
        time: Value,
        output: (Value, Value),
        line: (Value, Value),
    ) -> (Value, Value) {
        if self.outputs.len() <= element {
            self.outputs.resize(element + 1, None);
        }
        let side = line.0.partial_cmp(&output.0).unwrap_or(Ordering::Equal);
        let iterate = RateLimitIterate::after(self.outputs[element], self.iterate, time, side);
        self.outputs[element] = Some(iterate);
        if iterate.on_line() { line } else { output }
    }
}

/// Where the rate-limited outputs of the instances stood, by instance index,
/// ascending. Only instances of models that declare
/// [`super::CodeModel::limits_output_rate`] have an entry.
pub(crate) type RateLimitRecords = Vec<(usize, Vec<Option<RateLimitIterate>>)>;

/// The last Newton iterate of every rate-limited output of a circuit.
///
/// It belongs to the solve and not to the instances: a transient trial is
/// rolled back after every iterate, and an instance would forget with it.
#[derive(Debug, Clone, Default)]
pub(crate) struct RateLimitIterates {
    /// Counts the solves, so that two evaluations between which there was one
    /// are known for two iterates.
    iterate: u64,
    instances: RateLimitRecords,
}

impl RateLimitIterates {
    /// What `instance` left at its last iterate, to be lent to its next
    /// evaluation and put back with [`Self::put_back`].
    pub(crate) fn lend(&mut self, instance: usize) -> LentRateLimitIterates {
        let slot = self
            .instances
            .binary_search_by_key(&instance, |&(index, _)| index)
            .unwrap_or_else(|slot| {
                self.instances.insert(slot, (instance, Vec::new()));
                slot
            });
        LentRateLimitIterates {
            iterate: self.iterate,
            slot,
            outputs: std::mem::take(&mut self.instances[slot].1),
        }
    }

    pub(crate) fn put_back(&mut self, lent: LentRateLimitIterates) {
        self.instances[lent.slot].1 = lent.outputs;
    }

    /// A solve has moved the trial to its next iterate.
    pub(crate) fn next_iterate(&mut self) {
        self.iterate = self.iterate.wrapping_add(1);
    }

    /// Forget every iterate: the candidate they belong to is over.
    pub(crate) fn clear(&mut self) {
        for (_, iterates) in &mut self.instances {
            iterates.clear();
        }
    }

    /// Where the outputs stand, for an image of the circuit.
    pub(crate) fn records(&self) -> &RateLimitRecords {
        &self.instances
    }

    /// Return to an image. The solve goes on, so its count of iterates stays.
    pub(crate) fn roll_back(&mut self, records: RateLimitRecords) {
        self.instances = records;
    }

    /// Whether an output was linearized on its line at the last iterate, so
    /// that the stamped system is not the circuit's own there.
    pub(crate) fn any_on_line(&self) -> bool {
        self.instances
            .iter()
            .flat_map(|(_, iterates)| iterates)
            .flatten()
            .any(|iterate| iterate.on_line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One output that may move from 1.0 to at most 1.1 and at least 0.8, with
    /// the input itself as its line, in a circuit that has only this instance.
    #[derive(Default)]
    struct Follower(RateLimitIterates);

    impl Follower {
        /// The tangent at the current iterate.
        fn at(&mut self, time: Value, input: Value) -> (Value, Value) {
            let output = input.clamp(0.8, 1.1);
            let slope = if output == input { 1.0 } else { 0.0 };
            let mut lent = self.0.lend(4);
            let tangent = lent.linearize(0, time, (output, slope), (input, 1.0));
            self.0.put_back(lent);
            tangent
        }

        /// The tangent at the next iterate.
        fn next(&mut self, time: Value, input: Value) -> (Value, Value) {
            self.0.next_iterate();
            self.at(time, input)
        }
    }

    #[test]
    fn an_iterate_across_the_line_is_linearized_on_it() {
        let mut follower = Follower::default();
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert!(!follower.0.any_on_line());
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
        assert!(follower.0.any_on_line());
        // The next iterate starts from the line, so either side stands.
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert!(!follower.0.any_on_line());
    }

    #[test]
    fn one_iterate_evaluated_again_gets_the_same_tangent() {
        let mut follower = Follower::default();
        follower.next(1.0, 5.0);
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
        assert_eq!(follower.at(1.0, -5.0), (-5.0, 1.0));
        assert!(follower.0.any_on_line());
        assert_eq!(follower.next(1.0, -4.0), (0.8, 0.0));
        assert_eq!(follower.at(1.0, -4.0), (0.8, 0.0));
    }

    /// A source sets the input: the first iterate still has the accepted
    /// point's value and every later one the same new value, bit for bit.
    #[test]
    fn an_input_that_a_source_sets_leaves_the_line_after_one_solve() {
        let mut follower = Follower::default();
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
        assert_eq!(follower.next(1.0, -5.0), (0.8, 0.0));
        assert!(!follower.0.any_on_line());
        assert_eq!(follower.next(1.0, -5.0), (0.8, 0.0));
    }

    #[test]
    fn an_iterate_on_the_line_or_on_the_same_side_keeps_the_models_output() {
        let mut follower = Follower::default();
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert_eq!(follower.next(1.0, 3.0), (1.1, 0.0));
        assert_eq!(follower.next(1.0, 1.0), (1.0, 1.0));
        assert_eq!(follower.next(1.0, -5.0), (0.8, 0.0));
    }

    #[test]
    fn an_iterate_of_another_candidate_or_of_a_dropped_one_decides_nothing() {
        let mut follower = Follower::default();
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert_eq!(follower.next(2.0, -5.0), (0.8, 0.0));
        follower.0.clear();
        assert_eq!(follower.next(2.0, 5.0), (1.1, 0.0));
    }

    /// A line search goes back to the image of the last iterate and evaluates
    /// points no solve has led to. The iterate it leaves is compared with the
    /// one Newton stood on before the search, whatever it probed.
    #[test]
    fn a_line_search_moves_no_iterate_on_and_loses_none() {
        let mut follower = Follower::default();
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        let image = follower.0.records().clone();
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
        for probe in [-3.0, 4.0, -2.0] {
            follower.0.roll_back(image.clone());
            let tangent = if probe < 0.0 {
                (probe, 1.0)
            } else {
                (1.1, 0.0)
            };
            assert_eq!(follower.at(1.0, probe), tangent);
        }
        // The search ended on the line, so the next iterate starts from it.
        assert_eq!(follower.next(1.0, 5.0), (1.1, 0.0));
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
    }

    /// Every trial evaluation copies its model's context first.
    #[test]
    fn a_copied_context_takes_no_iterates_along() {
        let mut follower = Follower::default();
        follower.next(1.0, 5.0);
        let loan = RateLimitLoan(Some(follower.0.lend(4)));
        assert!(loan.clone().0.is_none());
        follower.0.put_back(loan.0.expect("the loan itself stays"));
        assert_eq!(follower.next(1.0, -5.0), (-5.0, 1.0));
    }
}
