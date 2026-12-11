//! The editor's rows and range, to the run set's axis and back.

use super::{Spacing, ValuesDraft};
use rspice_simulation_contract::run_set::{
    RangeSpacing, RunSetDimensionKind, RunSetState, RunSetTargets, WrittenValues,
};

const PART: RunSetDimensionKind = RunSetDimensionKind::InstanceParameter;

/// What the axis reads back as, written from `draft`.
fn written(draft: &ValuesDraft) -> WrittenValues {
    WrittenValues::parse(&draft.text(), draft.kind)
        .expect("the editor writes values the run set reads")
}

/// A new sweep lists the part's own value first; the rows write a list,
/// the empty ones left out, which reads back as the same rows.
#[test]
fn the_rows_write_a_list_and_read_back_as_rows() {
    let mut draft = ValuesDraft::of(None, "10k", PART);
    assert!(!draft.range);
    assert_eq!(draft.values, ["10k"]);

    draft.values = vec!["1k".into(), " 2k ".into(), String::new(), "4k".into()];
    assert_eq!(
        written(&draft),
        WrittenValues::List {
            values: vec!["1k".into(), "2k".into(), "4k".into()]
        }
    );
    let back = ValuesDraft::of(Some(&written(&draft)), "10k", PART);
    assert!(!back.range);
    assert_eq!(back.values, ["1k", "2k", "4k"]);
}

/// A row that does not read is the one marked; the rest, and an empty row,
/// are not.
#[test]
fn a_bad_value_marks_its_own_row() {
    let mut draft = ValuesDraft::of(None, "10k", PART);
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

/// A model file's row lists section names, each row one value, several
/// sections in a row joined by `+`; none is marked, and the list writes
/// as it stands.
#[test]
fn a_model_file_row_lists_section_names() {
    let mut draft = ValuesDraft::of(None, "typical", RunSetDimensionKind::ModelSection);
    draft.values = vec!["typical".into(), "ff + bjt_ff".into(), String::new()];
    assert!(
        draft.problems().iter().all(Option::is_none),
        "{:?}",
        draft.problems()
    );
    assert_eq!(
        written(&draft),
        WrittenValues::List {
            values: vec!["typical".into(), "ff + bjt_ff".into()]
        }
    );
}

/// A linear range writes so many points from From to To, and a log range
/// so many points a decade; each reads back as the range it was.
#[test]
fn a_range_writes_linear_or_log_points_and_reads_back() {
    let mut draft = ValuesDraft::of(None, "1k", PART);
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
    let back = ValuesDraft::of(Some(&written(&draft)), "1k", PART);
    assert_eq!(
        (back.range, back.spacing, back.points.as_str()),
        (true, Spacing::Linear, "4")
    );

    draft.set_spacing(Spacing::Log);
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
    let back = ValuesDraft::of(Some(&written(&draft)), "1k", PART);
    assert_eq!(
        (
            back.range,
            back.spacing,
            back.from.as_str(),
            back.to.as_str()
        ),
        (true, Spacing::Log, "1k", "1meg")
    );
}

/// A stepped range opens as the step it was written with and writes it
/// back unchanged; Step chosen on a linear range starts on the step its
/// points have.
#[test]
fn a_stepped_range_keeps_its_step() {
    let supply = RunSetDimensionKind::Supply;
    let stepped = WrittenValues::parse("1:2:0.3", supply).expect("a stepped range");
    let draft = ValuesDraft::of(Some(&stepped), "", supply);
    assert_eq!(
        (draft.range, draft.spacing, draft.step.as_str()),
        (true, Spacing::Step, "0.3")
    );
    assert_eq!(written(&draft), stepped);

    let mut draft = ValuesDraft::of(None, "1", supply);
    draft.set_range(true);
    draft.to = "2".into();
    draft.points = "5".into();
    draft.set_spacing(Spacing::Step);
    assert_eq!(draft.step, "250m");
    assert_eq!(
        written(&draft),
        WrittenValues::Range {
            start: "1".into(),
            stop: "2".into(),
            spacing: RangeSpacing::Step {
                step: "250m".into()
            },
        }
    );
}

/// Turning a list into a range starts it on the list's first and last
/// values and as many points as it lists. An axis of process sections,
/// whose values are names, stays a list.
#[test]
fn a_list_turned_into_a_range_starts_from_its_ends() {
    let mut draft = ValuesDraft::of(None, "10k", PART);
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

    let mut sections = ValuesDraft::listing("tt, ss", RunSetDimensionKind::ModelSection);
    assert_eq!(sections.values, ["tt", "ss"]);
    assert!(!sections.takes_range());
    sections.set_range(true);
    assert!(!sections.range);
}

/// The line counting the points names the other axes it multiplies by, and
/// has their counts alone for a card too narrow to name them.
#[test]
fn the_points_line_names_the_other_axes_or_counts_them_alone() {
    let trial = RunSetState::pvt_fixture();
    let at = trial
        .dimensions
        .iter()
        .position(|axis| axis.kind() == RunSetDimensionKind::Temperature)
        .expect("the fixture sweeps temperature");
    let mut draft = ValuesDraft::of(None, "-40", RunSetDimensionKind::Temperature);
    draft.values = vec!["-40".into(), "27".into(), "85".into(), "125".into()];
    let reckoning = draft.reckon(trial, at, &RunSetTargets::unchecked());
    assert_eq!(
        reckoning.line,
        "4 \u{d7} 3 of models \u{d7} 3 of Supply voltage = 36 points"
    );
    assert_eq!(reckoning.counts, "4 \u{d7} 3 \u{d7} 3 = 36 points");
}
