//! Which of the Save panel's two over-limit lines a size says, and when it
//! says none.

use super::*;

fn estimate(proven_bytes: u64, bytes: u64) -> SaveEstimate {
    SaveEstimate {
        signals: 0,
        bytes,
        proven_bytes,
        outputs_saved: 0,
        occurrences: Arc::default(),
        census: SaveCensus::default(),
    }
}

/// Past the limit on what the outputs alone are known to write, the line
/// says preparation refuses the run; past it on the estimate alone, that the
/// store is likely to stop it; at the limit, there is no line.
#[test]
fn the_over_limit_line_says_refused_only_when_the_outputs_alone_pass_the_limit() {
    let limit = 100;
    assert_eq!(estimate(10, 100).over(limit), OverLimit::No);
    assert_eq!(OverLimit::No.line(), None);
    assert_eq!(estimate(10, 101).over(limit), OverLimit::LikelyStopped);
    assert_eq!(
        OverLimit::LikelyStopped.line(),
        Some("A run this size is likely to reach the limit and be stopped there.")
    );
    assert_eq!(estimate(101, 101).over(limit), OverLimit::Refused);
    assert_eq!(
        OverLimit::Refused.line(),
        Some("That is over the limit, so a run would be refused before it starts.")
    );
}
