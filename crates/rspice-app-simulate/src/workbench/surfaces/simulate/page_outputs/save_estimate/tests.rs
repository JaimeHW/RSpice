//! Which of the Save panel's over-limit lines a size says, and when it says
//! none; and the words a measured size and an upper bound are given.

use super::*;

fn estimate(proven_bytes: u64, bytes: u64, basis: SizeBasis) -> SaveEstimate {
    SaveEstimate {
        signals: 0,
        bytes,
        basis,
        proven_bytes,
        outputs_saved: 0,
        occurrences: Arc::default(),
        census: SaveCensus::default(),
    }
}

const REFUSED: &str = "That is over the limit, so a run would be refused before it starts.";

/// Weighed by a run the test made on this design, a size past the limit is
/// likely to be stopped there; at the limit, there is no line.
#[test]
fn a_measured_size_past_the_limit_is_likely_to_be_stopped() {
    let limit = 100;
    assert_eq!(
        estimate(10, 100, SizeBasis::Measured).over(limit),
        OverLimit::No
    );
    assert_eq!(OverLimit::No.line(), None);
    assert_eq!(
        estimate(10, 101, SizeBasis::Measured).over(limit),
        OverLimit::LikelyStopped
    );
    assert_eq!(
        OverLimit::LikelyStopped.line(),
        Some("A run this size is likely to reach the limit and be stopped there.")
    );
    assert_eq!(SizeBasis::Measured.qualifier(), "about ");
}

/// With no run to weigh it by, the size is the most a run writes: past the
/// limit, a run only may be stopped there.
#[test]
fn an_upper_bound_past_the_limit_may_be_stopped() {
    let limit = 100;
    assert_eq!(
        estimate(10, 100, SizeBasis::UpperBound).over(limit),
        OverLimit::No
    );
    assert_eq!(
        estimate(10, 101, SizeBasis::UpperBound).over(limit),
        OverLimit::MayBeStopped
    );
    assert_eq!(
        OverLimit::MayBeStopped.line(),
        Some("A run this size may reach the limit and be stopped there.")
    );
    assert_eq!(SizeBasis::UpperBound.qualifier(), "up to ");
}

/// Past the limit on what the outputs alone are known to write, preparation
/// refuses the run, whatever the rest is weighed by: that is a bound, and
/// the line says so as plainly as before.
#[test]
fn the_outputs_alone_past_the_limit_are_refused_on_either_basis() {
    let limit = 100;
    for basis in [SizeBasis::Measured, SizeBasis::UpperBound] {
        assert_eq!(estimate(101, 101, basis).over(limit), OverLimit::Refused);
    }
    assert_eq!(OverLimit::Refused.line(), Some(REFUSED));
}
