//! Which point of a run set is the nominal one.

use super::*;
use crate::run_set::{
    AxisTarget, RunSetCompositionMode, RunSetDimensionKind, nominal_point_key, resolve, validate,
};

/// A row of `kind` over `values`, named by its kind and `id`.
fn row(id: &str, kind: RunSetDimensionKind, values: &[&str]) -> RunSetDimension {
    let mut row = RunSetDimension::new(id, kind, values);
    if kind == RunSetDimensionKind::ModelSection {
        row.target = AxisTarget::ModelFile {
            file: Some("process.lib".to_owned()),
        };
    }
    row
}

fn run_set(rows: Vec<RunSetDimension>) -> RunSetState {
    RunSetState {
        dimensions: rows,
        ..RunSetState::default()
    }
}

fn own(values: &[(&str, OwnValue)]) -> OwnValues {
    values
        .iter()
        .map(|(row, value)| ((*row).to_owned(), value.clone()))
        .collect()
}

/// The values of every nominal point of `state`, as they are written.
fn nominal(state: &RunSetState, own: &OwnValues) -> Vec<Vec<String>> {
    let nominal = state.nominal_point(own);
    let points = resolve(state).expect("the rows make points");
    let marked = points
        .iter()
        .filter(|point| nominal.is(point))
        .collect::<Vec<_>>();
    assert_eq!(
        nominal_point_key(&points, &nominal),
        marked.first().map(|point| point.point_key())
    );
    marked
        .iter()
        .map(|point| {
            point
                .coordinates
                .iter()
                .map(|(_, value)| value.lexical.clone())
                .collect()
        })
        .collect()
}

#[test]
fn a_model_files_row_left_empty_reads_the_sections_the_test_chooses() {
    let mut state = run_set(vec![
        row("temp", RunSetDimensionKind::Temperature, &["27", "125"]),
        row("models", RunSetDimensionKind::ModelSection, &[]),
    ]);
    assert_eq!(resolve(&state).expect("it makes points").len(), 2);

    // Whatever the test chooses is what the nominal point reads.
    for section in ["TT", "SS"] {
        let test = own(&[
            ("temp", OwnValue::Number(27.0)),
            ("models", OwnValue::Sections(vec![section.to_owned()])),
        ]);
        assert_eq!(nominal(&state, &test), [["27", ""]]);
        assert!(!state.nominal_point(&test).stands_in());
        assert_eq!(
            state.nominal_sections(&test),
            ModelSections::chosen().with("process.lib", &[section.to_owned()])
        );
    }
    assert_eq!(state.rows_stepping("process.lib").count(), 0);

    // The points of the other rows are the ones they were, and an empty
    // value of a row that takes a number is still refused.
    assert!(validate(&state, 1).errors.is_empty());
    state.dimensions[0] = row("temp", RunSetDimensionKind::Temperature, &[""]);
    assert!(!validate(&state, 1).errors.is_empty());
}

#[test]
fn each_row_is_nominal_at_the_tests_own_value_and_else_at_its_first() {
    let state = run_set(vec![
        row("rl", RunSetDimensionKind::Parameter, &["1k", "2k", "3k"]),
        row("vdd", RunSetDimensionKind::Supply, &["1.62", "1.98"]),
        row(
            "temp",
            RunSetDimensionKind::Temperature,
            &["-40", "27", "125"],
        ),
        row("models", RunSetDimensionKind::ModelSection, &["FF", "TT"]),
    ]);

    // The supply's own 1.8 V is not listed, so that row alone takes its first.
    let test = own(&[
        ("rl", OwnValue::Number(2000.0)),
        ("vdd", OwnValue::Number(1.8)),
        ("temp", OwnValue::Number(27.0)),
        ("models", OwnValue::Sections(vec!["tt".to_owned()])),
    ]);
    assert_eq!(nominal(&state, &test), [["2k", "1.62", "27", "TT"]]);
    assert_eq!(
        state.nominal_sections(&test),
        ModelSections::chosen().with("process.lib", &["TT".to_owned()])
    );

    // A name both sections define is looked up in the nominal point's first.
    assert_eq!(
        state
            .sections_named(&state.nominal_sections(&test))
            .of("process.lib"),
        Some(["TT".to_owned(), "FF".to_owned()].as_slice())
    );
    // The point then only stands in for the test's own conditions.
    assert!(state.nominal_point(&test).stands_in());
    let mut listed = state.clone();
    listed.dimensions.retain(|row| row.id != "vdd");
    assert!(!listed.nominal_point(&test).stands_in());

    // A test with no value for any of them has one nominal point all the same.
    assert_eq!(
        nominal(&state, &OwnValues::default()),
        [["1k", "1.62", "-40", "FF"]]
    );
}

#[test]
fn one_number_written_two_ways_is_the_tests_own_value() {
    let written = |values: &[&str], number: f64| {
        nominal(
            &run_set(vec![row("rl", RunSetDimensionKind::Parameter, values)]),
            &own(&[("rl", OwnValue::Number(number))]),
        )
    };
    assert_eq!(written(&["500", "1000", "2k"], 1e3), [["1000"]]);
    assert_eq!(written(&["500", "1k", "2k"], 1e3), [["1k"]]);
    // Read from an expression, 0.1 + 0.2 is not the number 0.3 reads to.
    assert_eq!(written(&["0.1", "0.3"], 0.1 + 0.2), [["0.3"]]);
    // Two numbers that differ are two values, however close they are listed.
    assert_eq!(written(&["1", "1.000001"], 1.000_001), [["1.000001"]]);
}

#[test]
fn rows_that_step_together_are_nominal_at_one_of_their_steps() {
    let mut state = run_set(vec![
        row("a", RunSetDimensionKind::Parameter, &["1", "2", "3"]),
        row("b", RunSetDimensionKind::Source, &["10", "20", "30"]),
        row("temp", RunSetDimensionKind::Temperature, &["27"]),
    ]);
    state.composition.mode = RunSetCompositionMode::Zipped;
    let at = |a: f64, b: f64| {
        nominal(
            &state,
            &own(&[("a", OwnValue::Number(a)), ("b", OwnValue::Number(b))]),
        )
    };
    assert_eq!(at(2.0, 20.0), [["2", "20", "27"]]);
    // Only one of the two lists its own value: the other steps with it.
    assert_eq!(at(3.0, 5.0), [["3", "30", "27"]]);
    // No step holds both, so the nominal point is the first one.
    assert_eq!(at(2.0, 30.0), [["1", "10", "27"]]);
}
