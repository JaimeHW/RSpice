//! Newton's path across the window of a rate-limited output.
//!
//! Such an output moves at most `rate * step` away from its accepted value.
//! Inside that window it follows its input along a straight line. Outside it
//! is held at the edge it has reached, and there it has no slope. A range the
//! model gives the same output is an edge like the others: an output that
//! rests at its range has a window that reaches from there to its rate.
//!
//! The window closes in with the step, so a shorter step does not help a solve
//! that misses it. An iterate held at one edge knows nothing of the line and
//! lands beyond the other edge; the next one lands beyond the first again.
//! Below some step the two edges lie within the solver's tolerances, and
//! whichever the solve happens to be on is accepted: the output then zigzags
//! from one accepted point to the next.
//!
//! Two iterates in a row on opposite sides of the line have stepped over it.
//! The second is linearized on the line instead of on the edge it came out at,
//! and it does not count as converged, because the line is not the model's
//! output there. The iterate after that one starts from the line.
//!
//! The rule holds for the outputs of a code model and for the `slew` operator
//! of a Verilog-A module alike. What it remembers belongs to one Newton solve
//! and is no part of accepted history. The solve counts its iterates. A point
//! that is evaluated without a solve, as a line search does, is no iterate, and
//! the image the search goes back to brings back the record it was taken with.

use std::cmp::Ordering;

/// Where one rate-limited output stood at a Newton iterate and at the one
/// before it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateLimitIterate {
    /// The iterate, counted by the solves of the linear system.
    iterate: u64,
    /// The candidate point it was evaluated at. Another point is another
    /// window, so an iterate of one says nothing about the other.
    time: f64,
    /// The side the iterate before this one stood on, `Equal` without one.
    before: Ordering,
    /// The line compared with the output: `Equal` on the line, `Greater` when
    /// the output is held below it, `Less` when it is held above it.
    side: Ordering,
    /// This iterate is linearized on the line.
    on_line: bool,
}

impl RateLimitIterate {
    /// The output held on `side` at `time` in `iterate`, after `last`, its
    /// last evaluation.
    ///
    /// One iterate may be evaluated more than once, to prove it and to stamp
    /// it, at the points a line search probes, or because a discrete input
    /// moved while the trial settled. Each of these is compared with the
    /// iterate before and not with one another: what is proved is what is
    /// stamped, and no evaluation inside one iterate is a step over the line.
    pub fn after(last: Option<Self>, iterate: u64, time: f64, side: Ordering) -> Self {
        let before = match last.filter(|last| last.time.to_bits() == time.to_bits()) {
            Some(last) if last.iterate == iterate => last.before,
            Some(last) => last.side,
            None => Ordering::Equal,
        };
        let on_line = side != Ordering::Equal && before == side.reverse();
        Self {
            iterate,
            time,
            before,
            side: if on_line { Ordering::Equal } else { side },
            on_line,
        }
    }

    /// Whether the output is linearized on the line, so that the stamped
    /// system is not the circuit's own.
    pub fn on_line(&self) -> bool {
        self.on_line
    }
}

#[cfg(test)]
mod tests {
    use super::RateLimitIterate;
    use std::cmp::Ordering::{self, Equal, Greater, Less};

    /// Evaluates one output and says whether it is linearized on its line.
    fn at(last: &mut Option<RateLimitIterate>, iterate: u64, time: f64, side: Ordering) -> bool {
        *last = Some(RateLimitIterate::after(*last, iterate, time, side));
        last.unwrap().on_line()
    }

    #[test]
    fn a_step_over_the_line_lands_on_it_and_the_next_iterate_starts_from_it() {
        let mut last = None;
        assert!(!at(&mut last, 0, 1.0, Greater));
        assert!(at(&mut last, 1, 1.0, Less));
        assert!(!at(&mut last, 2, 1.0, Greater));
        assert!(!at(&mut last, 3, 1.0, Greater));
        assert!(!at(&mut last, 4, 1.0, Equal));
        assert!(!at(&mut last, 5, 1.0, Less));
    }

    /// A line search probes several points, and a discrete input may flip
    /// while a trial settles. Neither is an iterate of its own.
    #[test]
    fn evaluations_of_one_iterate_are_compared_with_the_iterate_before() {
        let mut last = None;
        assert!(!at(&mut last, 0, 1.0, Greater));
        assert!(!at(&mut last, 0, 1.0, Less), "no iterate came before");
        assert!(!at(&mut last, 0, 1.0, Greater));
        for _ in 0..2 {
            assert!(at(&mut last, 1, 1.0, Less));
            assert!(!at(&mut last, 1, 1.0, Greater));
        }
        // The last evaluation is the one Newton goes on from.
        assert!(at(&mut last, 2, 1.0, Less));
    }

    #[test]
    fn an_iterate_of_another_candidate_decides_nothing() {
        let mut last = None;
        assert!(!at(&mut last, 0, 1.0, Greater));
        assert!(!at(&mut last, 1, 2.0, Less));
    }
}
