//! The card's rows and range, to the run set's axis and back.

use super::SweepDraft;
use rspice_simulation_contract::run_set::{RangeSpacing, RunSetDimensionKind, WrittenValues};

/// What the axis reads back as, written from `draft`.
fn written(draft: &SweepDraft) -> WrittenValues {
    WrittenValues::parse(&draft.text(), RunSetDimensionKind::InstanceParameter)
        .expect("the card writes values the run set reads")
}

/// A new sweep lists the part's own value first; the rows write a list,
/// the empty ones left out, which reads back as the same rows.
#[test]
fn the_rows_write_a_list_and_read_back_as_rows() {
    let mut draft = SweepDraft::of(None, "10k");
    assert!(!draft.range);
    assert_eq!(draft.values, ["10k"]);

    draft.values = vec!["1k".into(), " 2k ".into(), String::new(), "4k".into()];
    assert_eq!(
        written(&draft),
        WrittenValues::List {
            values: vec!["1k".into(), "2k".into(), "4k".into()]
        }
    );
    let back = SweepDraft::of(Some(&written(&draft)), "10k");
    assert!(!back.range);
    assert_eq!(back.values, ["1k", "2k", "4k"]);
}

/// A row that does not read is the one marked; the rest, and an empty row,
/// are not.
#[test]
fn a_bad_value_marks_its_own_row() {
    let mut draft = SweepDraft::of(None, "10k");
    draft.values = vec!["1k".into(), "abc".into(), String::new(), "4k".into()];
    let problems = draft.problems();
    assert_eq!(problems.len(), 4);
    assert!(problems[0].is_none() && problems[2].is_none() && problems[3].is_none());
    assert!(
        problems[1]
            .as_deref()
            .is_some_and(|why| why.contains("abc")),
        "{problems:?}"
    );
}

/// A linear range writes so many points from From to To, and a log range
/// so many points a decade; each reads back as the range it was.
#[test]
fn a_range_writes_linear_or_log_points_and_reads_back() {
    let mut draft = SweepDraft::of(None, "1k");
    draft.set_range(true);
    draft.to = "10k".into();
    draft.points = "4".into();
    assert_eq!(
        written(&draft),
        WrittenValues::Range {
            start: "1k".into(),
            stop: "10k".into(),
            spacing: RangeSpacing::Count { count: 4 },
        }
    );
    let back = SweepDraft::of(Some(&written(&draft)), "1k");
    assert_eq!(
        (back.range, back.log, back.points.as_str()),
        (true, false, "4")
    );

    draft.log = true;
    draft.to = "1meg".into();
    draft.points = "3".into();
    assert_eq!(
        written(&draft),
        WrittenValues::Range {
            start: "1k".into(),
            stop: "1meg".into(),
            spacing: RangeSpacing::PerDecade { points: 3 },
        }
    );
    let back = SweepDraft::of(Some(&written(&draft)), "1k");
    assert_eq!(
        (back.range, back.log, back.from.as_str(), back.to.as_str()),
        (true, true, "1k", "1meg")
    );
}

/// Turning a list into a range starts it on the list's first and last
/// values and as many points as it lists.
#[test]
fn a_list_turned_into_a_range_starts_from_its_ends() {
    let mut draft = SweepDraft::of(None, "10k");
    draft.values = vec!["1k".into(), "2k".into(), "8k".into()];
    draft.set_range(true);
    assert_eq!(
        (
            draft.from.as_str(),
            draft.to.as_str(),
            draft.points.as_str()
        ),
        ("1k", "8k", "3")
    );
    draft.set_range(false);
    assert_eq!(draft.values, ["1k", "2k", "8k"], "the list stays");
}
