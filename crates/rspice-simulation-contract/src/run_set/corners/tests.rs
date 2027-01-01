//! Named corners: what a corner holds, and the edits that change it.

use super::super::*;

/// The id of the axis of `kind`.
fn axis(state: &RunSetState, kind: RunSetDimensionKind) -> String {
    state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == kind)
        .expect("the run set declares the axis")
        .id
        .clone()
}

/// Add a corner named `name`, which must be adopted, and return its id.
fn add_corner(state: &mut RunSetState, name: &str) -> String {
    let transaction = dispatch(
        state,
        RunSetAction::AddCorner {
            name: name.to_owned(),
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    state
        .corners
        .last()
        .expect("the corner was added")
        .id
        .clone()
}

fn set_corner_value(
    state: &mut RunSetState,
    corner: &str,
    kind: RunSetDimensionKind,
    text: &str,
) -> RunSetTransaction {
    let dimension_id = axis(state, kind);
    dispatch(
        state,
        RunSetAction::SetCornerValue {
            id: corner.to_owned(),
            dimension_id,
            text: text.to_owned(),
        },
    )
}

#[test]
fn a_corner_is_added_switched_on_and_fixing_nothing() {
    let mut state = RunSetState::pvt_fixture();
    let id = add_corner(&mut state, " SS_hot ");

    let corner = state.corner(&id).expect("the corner is held");
    assert_eq!(corner.name, "SS_hot");
    assert!(corner.enabled);
    assert_eq!(corner.values().count(), 0);
    assert_ne!(
        id,
        add_corner(&mut state, "FF_cold"),
        "every corner has its own identity"
    );
}

#[test]
fn a_corner_name_already_in_the_run_set_is_refused_with_the_reason() {
    let mut state = RunSetState::pvt_fixture();
    let ss = add_corner(&mut state, "SS_hot");
    let ff = add_corner(&mut state, "FF_cold");
    let before = state.snapshot();

    for name in ["ss_hot", "SS_hot", "  "] {
        let transaction = dispatch(
            &mut state,
            RunSetAction::AddCorner {
                name: name.to_owned(),
            },
        );
        let refusal = transaction.refusal.expect("the name is refused");
        assert_eq!(refusal.id, "RUNSET-CORNER-NAME");
        if name.trim().is_empty() {
            assert_eq!(refusal.message, "A corner needs a name.");
        } else {
            assert!(
                refusal.message.contains("already a corner named"),
                "{}",
                refusal.message
            );
        }
    }
    let transaction = dispatch(
        &mut state,
        RunSetAction::RenameCorner {
            id: ff.clone(),
            name: "SS_HOT".to_owned(),
        },
    );
    let refusal = transaction
        .refusal
        .expect("a rename onto a taken name is refused");
    assert_eq!(refusal.corner_id.as_deref(), Some(ff.as_str()));
    assert_eq!(state.snapshot().corners, before.corners);

    let transaction = dispatch(
        &mut state,
        RunSetAction::RenameCorner {
            id: ss.clone(),
            name: "ss_HOT".to_owned(),
        },
    );
    assert!(
        transaction.was_adopted(),
        "a corner keeps its own name in another case: {:?}",
        transaction.refusal
    );
    assert_eq!(
        state.corner(&ss).map(|corner| corner.name.as_str()),
        Some("ss_HOT")
    );
}

#[test]
fn a_corner_value_is_read_as_its_axis_reads_one() {
    let mut state = RunSetState::pvt_fixture();
    let corner = add_corner(&mut state, "SS_hot");

    let set = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, "125");
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let set = set_corner_value(&mut state, &corner, RunSetDimensionKind::ModelSection, "ss");
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let held = state.corner(&corner).expect("the corner is held");
    let temperature = axis(&state, RunSetDimensionKind::Temperature);
    let process = axis(&state, RunSetDimensionKind::ModelSection);
    assert_eq!(
        held.value_for(&temperature)
            .and_then(|value| value.canonical),
        Some(125.0)
    );
    assert_eq!(
        held.value_for(&process).map(|value| value.sections.clone()),
        Some(vec!["ss".to_owned()]),
        "a model section reads as the axis reads ss"
    );

    for (text, says) in [
        ("1V", "1V"),
        ("-40, 125", "one value"),
        ("-300", "absolute zero"),
    ] {
        let refused = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, text);
        let refusal = refused.refusal.expect("the value is refused");
        assert_eq!(refusal.id, "RUNSET-CORNER-VALUE");
        assert!(
            refusal.message.starts_with("SS_hot: Temperature: ") && refusal.message.contains(says),
            "{text}: {}",
            refusal.message
        );
    }
    assert_eq!(
        state
            .corner(&corner)
            .and_then(|corner| corner.value_for(&temperature))
            .map(|value| value.lexical.as_str()),
        Some("125"),
        "a refused value keeps the value held"
    );

    let cleared = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, " ");
    assert!(cleared.was_adopted(), "{:?}", cleared.refusal);
    assert!(
        state
            .corner(&corner)
            .is_some_and(|corner| corner.value_for(&temperature).is_none()),
        "a blank value leaves the axis to the sweep"
    );
}

#[test]
fn removing_an_axis_takes_the_corners_values_on_it_with_it() {
    let mut state = RunSetState::pvt_fixture();
    let corner = add_corner(&mut state, "SS_hot");
    let set = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, "125");
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let temperature = axis(&state, RunSetDimensionKind::Temperature);

    let removed = dispatch(
        &mut state,
        RunSetAction::RemoveDimension {
            id: temperature.clone(),
        },
    );
    assert!(removed.was_adopted(), "{:?}", removed.refusal);
    assert_eq!(
        state.corner(&corner).map(|corner| corner.values().count()),
        Some(0)
    );
}

#[test]
fn corners_survive_the_project_file_and_a_run_set_without_them_stores_none() {
    let without = serde_json::to_string(&RunSetState::pvt_fixture()).expect("serializes");
    assert!(!without.contains("corners"), "{without}");

    let mut state = RunSetState::pvt_fixture();
    let corner = add_corner(&mut state, "SS_hot");
    let set = set_corner_value(
        &mut state,
        &corner,
        RunSetDimensionKind::Temperature,
        "125 °C",
    );
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let switched = dispatch(
        &mut state,
        RunSetAction::SetCornerEnabled {
            id: corner.clone(),
            enabled: false,
        },
    );
    assert!(switched.was_adopted(), "{:?}", switched.refusal);

    let text = serde_json::to_string(&state).expect("serializes");
    let read: RunSetState = serde_json::from_str(&text).expect("reads back");
    assert_eq!(read.corners, state.corners);
    let temperature = axis(&read, RunSetDimensionKind::Temperature);
    let value = read
        .corner(&corner)
        .and_then(|corner| corner.value_for(&temperature))
        .expect("the value is stored");
    assert_eq!(value.lexical, "125 °C", "the value is stored as written");
    assert_eq!(
        value.canonical,
        Some(125.0),
        "and read again against its axis"
    );
}

#[test]
fn a_corner_edit_is_said_in_the_words_of_the_page() {
    let mut state = RunSetState::pvt_fixture();
    let before = state.clone();
    let action = RunSetAction::AddCorner {
        name: "SS_hot".to_owned(),
    };
    assert!(dispatch(&mut state, action.clone()).was_adopted());
    assert_eq!(action.describe(&before, &state), "Added corner SS_hot");

    let corner = state.corners[0].id.clone();
    let before = state.clone();
    let action = RunSetAction::SetCornerValue {
        id: corner.clone(),
        dimension_id: axis(&state, RunSetDimensionKind::Temperature),
        text: "125".to_owned(),
    };
    assert!(dispatch(&mut state, action.clone()).was_adopted());
    assert_eq!(action.describe(&before, &state), "SS_hot: Temperature 125");

    let before = state.clone();
    let action = RunSetAction::RemoveCorner { id: corner };
    assert!(dispatch(&mut state, action.clone()).was_adopted());
    assert_eq!(action.describe(&before, &state), "Removed corner SS_hot");
    assert!(state.corners.is_empty());
}

#[test]
fn undoing_a_corner_edit_restores_the_corner() {
    let mut state = RunSetState::pvt_fixture();
    let corner = add_corner(&mut state, "SS_hot");
    let held = state.snapshot();
    let removed = dispatch(
        &mut state,
        RunSetAction::RemoveCorner { id: corner.clone() },
    );
    assert!(removed.was_adopted(), "{:?}", removed.refusal);

    state.restore_snapshot(held);
    assert!(state.corner(&corner).is_some());
}

/// The fixture with only the process and temperature axes on: the process
/// at TT, and two temperatures.
fn two_temperatures() -> RunSetState {
    let mut state = RunSetState::pvt_fixture();
    for dimension in &mut state.dimensions {
        dimension.enabled = matches!(
            dimension.kind(),
            RunSetDimensionKind::ModelSection | RunSetDimensionKind::Temperature
        );
    }
    for (kind, text) in [
        (RunSetDimensionKind::ModelSection, "TT"),
        (RunSetDimensionKind::Temperature, "-40, 125"),
    ] {
        let id = axis(&state, kind);
        let set = dispatch(
            &mut state,
            RunSetAction::SetValues {
                id,
                text: text.to_owned(),
            },
        );
        assert!(set.was_adopted(), "{:?}", set.refusal);
    }
    state
}

/// Add a corner named `name` that sets the process section to `section`.
fn process_corner(state: &mut RunSetState, name: &str, section: &str) -> String {
    let id = add_corner(state, name);
    let set = set_corner_value(state, &id, RunSetDimensionKind::ModelSection, section);
    assert!(set.was_adopted(), "{:?}", set.refusal);
    id
}

/// The value a point takes on the axis of `kind`, as written.
fn coordinate<'a>(point: &'a RunSetPoint<'_>, kind: RunSetDimensionKind) -> &'a str {
    point
        .coordinates
        .iter()
        .find(|(dimension, _)| dimension.kind() == kind)
        .map_or("", |(_, value)| value.lexical.as_str())
}

#[test]
fn corners_ss_tt_ff_cross_two_temperatures_as_ade_runs_them() {
    let mut state = two_temperatures();
    for (name, section) in [("SS", "ss"), ("TT", "tt"), ("FF", "ff")] {
        process_corner(&mut state, name, section);
    }

    let points = resolve(&state).expect("the space resolves");
    let named: Vec<(Option<&str>, &str, &str, String)> = points
        .iter()
        .map(|point| {
            (
                point.corner.map(|corner| corner.name.as_str()),
                coordinate(point, RunSetDimensionKind::ModelSection),
                coordinate(point, RunSetDimensionKind::Temperature),
                point.label(),
            )
        })
        .collect();
    let expected = |corner, process, temperature: &'static str, label: &str| {
        (corner, process, temperature, label.to_owned())
    };
    assert_eq!(
        named,
        vec![
            expected(Some("SS"), "ss", "-40", "SS · -40 °C"),
            expected(Some("SS"), "ss", "125", "SS · 125 °C"),
            expected(Some("TT"), "tt", "-40", "TT · -40 °C"),
            expected(Some("TT"), "tt", "125", "TT · 125 °C"),
            expected(Some("FF"), "ff", "-40", "FF · -40 °C"),
            expected(Some("FF"), "ff", "125", "FF · 125 °C"),
            expected(None, "TT", "-40", "TT · -40 °C"),
            expected(None, "TT", "125", "TT · 125 °C"),
        ],
        "each corner fixes the section and runs at every swept temperature, after which the \
         swept points run at the nominal section"
    );
    let validation = validate(&state, 1);
    assert!(validation.errors.is_empty(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 8);
    assert_eq!(state.point_count(), 8);
    let keys: std::collections::HashSet<String> =
        points.iter().map(RunSetPoint::point_key).collect();
    assert_eq!(keys.len(), 8, "every point has its own key");
}

#[test]
fn a_corner_that_fixes_every_axis_is_one_point_named_by_the_corner() {
    let mut state = two_temperatures();
    let corner = process_corner(&mut state, "slow_hot", "ss");
    let set = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, "125");
    assert!(set.was_adopted(), "{:?}", set.refusal);

    let points = resolve(&state).expect("the space resolves");
    assert_eq!(points.len(), 3);
    assert_eq!(points[0].label(), "slow_hot");
    assert_eq!(
        coordinate(&points[0], RunSetDimensionKind::Temperature),
        "125"
    );
    assert_eq!(points[0].point_key(), corner);
    assert_eq!(point_key_label(&state, &points[0].point_key()), "slow_hot");
}

#[test]
fn a_switched_off_corner_makes_no_point_and_a_corner_point_can_be_switched_off() {
    let mut state = two_temperatures();
    let ss = process_corner(&mut state, "SS", "ss");
    let ff = process_corner(&mut state, "FF", "ff");
    assert_eq!(state.point_count(), 6);

    let off = dispatch(
        &mut state,
        RunSetAction::SetCornerEnabled {
            id: ff,
            enabled: false,
        },
    );
    assert!(off.was_adopted(), "{:?}", off.refusal);
    assert_eq!(state.point_count(), 4);
    assert!(
        resolve(&state)
            .expect("the space resolves")
            .iter()
            .all(|point| point.corner.is_none_or(|corner| corner.id == ss))
    );

    let key = resolve(&state).expect("the space resolves")[1].point_key();
    assert_eq!(point_key_label(&state, &key), "SS · 125 °C");
    let excluded = dispatch(
        &mut state,
        RunSetAction::SwitchPoints {
            keys: vec![key.clone()],
            on: false,
        },
    );
    assert!(excluded.was_adopted(), "{:?}", excluded.refusal);
    assert_eq!(state.point_count(), 3);
    assert!(
        resolve(&state)
            .expect("the space resolves")
            .iter()
            .all(|point| point.point_key() != key)
    );
    assert!(validate(&state, 1).warnings.is_empty());
}

#[test]
fn a_paired_run_set_pairs_the_axes_a_corner_leaves_blank() {
    let mut state = two_temperatures();
    let supply = axis(&state, RunSetDimensionKind::Supply);
    let bound = dispatch(
        &mut state,
        RunSetAction::SetTarget {
            id: supply.clone(),
            text: "VDD".to_owned(),
        },
    );
    assert!(bound.was_adopted(), "{:?}", bound.refusal);
    for action in [
        RunSetAction::SetEnabled {
            id: supply.clone(),
            enabled: true,
        },
        RunSetAction::SetValues {
            id: supply,
            text: "0.9, 1.1".to_owned(),
        },
        RunSetAction::SetComposition(
            RunSetComposition::default().with_mode(RunSetCompositionMode::Zipped),
        ),
    ] {
        let done = dispatch(&mut state, action);
        assert!(done.was_adopted(), "{:?}", done.refusal);
    }
    process_corner(&mut state, "SS", "ss");

    let points = resolve(&state).expect("the space resolves");
    let corner_points: Vec<(&str, &str)> = points
        .iter()
        .filter(|point| point.corner.is_some())
        .map(|point| {
            (
                coordinate(point, RunSetDimensionKind::Supply),
                coordinate(point, RunSetDimensionKind::Temperature),
            )
        })
        .collect();
    assert_eq!(corner_points, vec![("0.9", "-40"), ("1.1", "125")]);
    assert_eq!(validate(&state, 1).forecast.point_count, 4);
}

#[test]
fn the_nominal_point_is_a_swept_one_never_a_corners() {
    let mut state = two_temperatures();
    let temperature = axis(&state, RunSetDimensionKind::Temperature);
    let set = dispatch(
        &mut state,
        RunSetAction::SetValues {
            id: temperature.clone(),
            text: "27, 125".to_owned(),
        },
    );
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let corner = process_corner(&mut state, "TT_room", "tt");
    let set = set_corner_value(&mut state, &corner, RunSetDimensionKind::Temperature, "27");
    assert!(set.was_adopted(), "{:?}", set.refusal);

    let points = resolve(&state).expect("the space resolves");
    assert_eq!(
        points[0].corner.map(|corner| corner.name.as_str()),
        Some("TT_room")
    );
    let own = [(temperature, OwnValue::Number(27.0))]
        .into_iter()
        .collect();
    let nominal = nominal_point_key(&points, &state.nominal_point(&own));
    assert_eq!(nominal, Some(points[1].point_key()));
}

#[test]
fn a_section_only_a_corner_names_is_bound_for_the_run() {
    let mut state = two_temperatures();
    process_corner(&mut state, "FF", "ff");

    let config = state
        .to_corner_config(
            crate::corner_config::CornerBaseAnalysis::Op,
            ReferencePoint::default(),
        )
        .expect("the run set projects");
    let reads = |section: &str| {
        rspice_vocabulary::product::ModelSections::chosen().with("models", &[section.to_owned()])
    };
    assert!(
        config.section_sets.contains(&reads("ff")) && config.section_sets.contains(&reads("TT")),
        "{:?}",
        config.section_sets
    );
    assert_eq!(config.points.len(), 4);
}

/// `state` as its project file reads back after `edit` changed the file:
/// how a corner the run set's own edits refuse reaches its checks.
fn read_back_edited(state: &RunSetState, edit: impl FnOnce(&mut serde_json::Value)) -> RunSetState {
    let mut stored = serde_json::to_value(state).expect("serializes");
    edit(&mut stored);
    serde_json::from_value(stored).expect("reads back")
}

/// The run set's refusals about the corner `id`, by code and message.
fn errors_on(
    state: &RunSetState,
    targets: &RunSetTargets,
    id: &str,
) -> Vec<(&'static str, String)> {
    validate_with_task_count(state, 1, None, targets)
        .errors
        .into_iter()
        .filter(|error| error.corner_id.as_deref() == Some(id))
        .map(|error| (error.id, error.message))
        .collect()
}

#[test]
fn a_corner_value_that_does_not_read_is_an_error_naming_the_corner() {
    let mut state = RunSetState::pvt_fixture();
    let hot = add_corner(&mut state, "hot");
    let set = set_corner_value(&mut state, &hot, RunSetDimensionKind::ModelSection, "SS");
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let held = RunSetTargets {
        model_files: Some(vec![ModelFileTarget {
            name: "models".to_owned(),
            sections: ["ss", "tt", "ff"].map(str::to_owned).to_vec(),
        }]),
        ..RunSetTargets::unchecked()
    };
    assert_eq!(errors_on(&state, &held, &hot), []);

    // A section the file does not hold is named with the corner.
    let state = read_back_edited(&state, |stored| {
        stored["corners"][0]["values"][0]["value"] = "SX".into();
    });
    let process = axis(&state, RunSetDimensionKind::ModelSection);
    let axis_name = state.dimension(&process).expect("the axis").name.clone();
    let errors = errors_on(&state, &held, &hot);
    assert_eq!(
        errors,
        [(
            "RUNSET-CORNER-VALUE",
            format!("hot: {axis_name}: models has no section SX.")
        )]
    );
    // Where the caller cannot say what the file holds, the name is taken as
    // written, and the run refuses it when it reads the file.
    assert_eq!(errors_on(&state, &RunSetTargets::unchecked(), &hot), []);

    // A value that names no section at all does not read anywhere.
    let mut state = read_back_edited(&state, |stored| {
        stored["corners"][0]["values"][0]["value"] = "+".into();
    });
    let errors = errors_on(&state, &RunSetTargets::unchecked(), &hot);
    assert_eq!(
        errors,
        [(
            "RUNSET-CORNER-VALUE",
            format!("hot: {axis_name}: + names no section.")
        )]
    );
    assert!(!validate(&state, 1).is_ready(), "the run set does not run");

    // Switched off, the corner makes no point, and its values are not read;
    // on a switched-off axis, the value does nothing and is not read either.
    state.corners[0].enabled = false;
    assert_eq!(errors_on(&state, &held, &hot), []);
    state.corners[0].enabled = true;
    state
        .dimensions
        .iter_mut()
        .find(|axis| axis.id == process)
        .expect("the axis")
        .enabled = false;
    assert_eq!(errors_on(&state, &held, &hot), []);
}

/// A unit the corner writes is held to what its axis's target takes, as the
/// axis's own values are: bound afterwards to a variable of another
/// quantity, the corner's value is named in the run set's check.
#[test]
fn a_corner_value_its_retargeted_axis_does_not_take_is_an_error_naming_the_corner() {
    use crate::design_variable_quantity::DesignVariableQuantity;

    let targets = RunSetTargets {
        variables: Some(vec!["RLOAD".to_owned(), "CLOAD".to_owned()]),
        quantities: vec![
            ("RLOAD".to_owned(), DesignVariableQuantity::Resistance),
            ("CLOAD".to_owned(), DesignVariableQuantity::Capacitance),
        ],
        ..RunSetTargets::unchecked()
    };
    let mut load = RunSetDimension::new("dimension-load", RunSetDimensionKind::Parameter, &["1k"]);
    load.name = "Load".to_owned();
    load.target = AxisTarget::Variable {
        name: Some("RLOAD".to_owned()),
    };
    let mut state = RunSetState::default();
    state.dimensions.push(load);
    let big = add_corner(&mut state, "big");
    let set = dispatch_for_plan(
        &mut state,
        RunSetAction::SetCornerValue {
            id: big.clone(),
            dimension_id: "dimension-load".to_owned(),
            text: "10kohm".to_owned(),
        },
        &targets,
    );
    assert!(set.was_adopted(), "{:?}", set.refusal);
    assert_eq!(errors_on(&state, &targets, &big), []);

    state.dimensions[0].target = AxisTarget::Variable {
        name: Some("CLOAD".to_owned()),
    };
    assert_eq!(
        errors_on(&state, &targets, &big),
        [(
            "RUNSET-CORNER-VALUE",
            "big: Load: 10kohm is a resistance; the variable CLOAD takes a capacitance.".to_owned()
        )]
    );
}

#[test]
fn a_corner_value_on_an_axis_that_is_gone_is_an_error_naming_the_corner() {
    let mut state = RunSetState::pvt_fixture();
    let hot = add_corner(&mut state, "hot");
    let set = set_corner_value(&mut state, &hot, RunSetDimensionKind::Temperature, "125");
    assert!(set.was_adopted(), "{:?}", set.refusal);

    let mut state = read_back_edited(&state, |stored| {
        stored["corners"][0]["values"][0]["axis"] = "dimension-gone".into();
    });
    let unchecked = RunSetTargets::unchecked();
    assert_eq!(
        errors_on(&state, &unchecked, &hot),
        [(
            "RUNSET-CORNER-AXIS",
            "hot gives 125 to a row that is gone; clear that value.".to_owned()
        )]
    );

    // The value the error names is cleared through the corner, though its
    // axis is gone.
    let cleared = dispatch(
        &mut state,
        RunSetAction::SetCornerValue {
            id: hot.clone(),
            dimension_id: "dimension-gone".to_owned(),
            text: String::new(),
        },
    );
    assert!(cleared.was_adopted(), "{:?}", cleared.refusal);
    assert_eq!(errors_on(&state, &unchecked, &hot), []);
}

#[test]
fn a_corner_name_held_twice_or_missing_is_an_error_naming_the_corner() {
    let mut state = RunSetState::pvt_fixture();
    let hot = add_corner(&mut state, "hot");
    let cold = add_corner(&mut state, "cold");
    let blank = add_corner(&mut state, "blank");
    let set_off = dispatch(
        &mut state,
        RunSetAction::SetCornerEnabled {
            id: cold.clone(),
            enabled: false,
        },
    );
    assert!(set_off.was_adopted(), "{:?}", set_off.refusal);

    let state = read_back_edited(&state, |stored| {
        stored["corners"][1]["name"] = " HOT ".into();
        stored["corners"][2]["name"] = "  ".into();
    });
    let unchecked = RunSetTargets::unchecked();
    assert_eq!(
        errors_on(&state, &unchecked, &hot),
        [],
        "the first corner keeps the name"
    );
    assert_eq!(
        errors_on(&state, &unchecked, &cold),
        [(
            "RUNSET-CORNER-NAME",
            "Two corners are named HOT; give each its own name.".to_owned()
        )],
        "a switched-off corner's name is still checked: it is still a corner's name"
    );
    assert_eq!(
        errors_on(&state, &unchecked, &blank),
        [(
            "RUNSET-CORNER-NAME",
            "A corner has no name; give it one.".to_owned()
        )]
    );
}

/// The corners SS and FF across two temperatures, and the swept TT points:
/// six points, run in Monte Carlo of three trials.
fn monte_carlo_at_corners() -> RunSetState {
    let mut state = two_temperatures();
    process_corner(&mut state, "SS", "ss");
    process_corner(&mut state, "FF", "ff");
    let mode = dispatch(&mut state, RunSetAction::SetMode(RunMode::MonteCarlo));
    assert!(mode.was_adopted(), "{:?}", mode.refusal);
    state.monte_carlo.trials = 3;
    state
}

#[test]
fn monte_carlo_draws_every_trial_at_every_point_of_the_space() {
    let mut state = monte_carlo_at_corners();
    let space = [
        "SS · -40 °C",
        "SS · 125 °C",
        "FF · -40 °C",
        "FF · 125 °C",
        "TT · -40 °C",
        "TT · 125 °C",
    ];

    let points = resolve(&state).expect("the run resolves");
    let named: Vec<(String, Option<u64>)> = points
        .iter()
        .map(|point| (point.label(), point.trial))
        .collect();
    let mut expected: Vec<(String, Option<u64>)> = space
        .iter()
        .map(|point| ((*point).to_owned(), None))
        .collect();
    for trial in 1..=3 {
        expected.extend(
            space
                .iter()
                .map(|point| (format!("{point} · Trial {trial}"), Some(trial))),
        );
    }
    assert_eq!(
        named, expected,
        "each point at its own conditions first, then each trial at every point"
    );
    let keys: std::collections::HashSet<String> =
        points.iter().map(RunSetPoint::point_key).collect();
    assert_eq!(keys.len(), 24, "every point has its own key");
    for point in &points {
        assert_eq!(point_key_label(&state, &point.point_key()), point.label());
    }
    let validation = validate(&state, 2);
    assert!(validation.errors.is_empty(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 24);
    assert_eq!(validation.forecast.task_count, 48);
    assert_eq!(state.point_count(), 24);

    // A point switched off takes every trial drawn there with it.
    let off = resolve_space(&state).expect("the space resolves")[1].space_key();
    let excluded = dispatch(
        &mut state,
        RunSetAction::SwitchPoints {
            keys: vec![off.clone()],
            on: false,
        },
    );
    assert!(excluded.was_adopted(), "{:?}", excluded.refusal);
    let points = resolve(&state).expect("the run resolves");
    assert_eq!(points.len(), 20);
    assert!(points.iter().all(|point| point.space_key() != off));
    assert_eq!(state.point_count(), 20);
    assert!(validate(&state, 1).warnings.is_empty());

    state.monte_carlo.nominal_first = false;
    assert_eq!(resolve(&state).expect("the run resolves").len(), 15);
    assert_eq!(state.point_count(), 15);
}

#[test]
fn monte_carlo_with_nothing_declared_draws_its_trials_at_the_nominal_point() {
    let mut state = RunSetState::pvt_fixture_off();
    state.mode = RunMode::MonteCarlo;
    state.monte_carlo.trials = 2;
    let points = resolve(&state).expect("the run resolves");
    let named: Vec<(String, String)> = points
        .iter()
        .map(|point| (point.label(), point.point_key()))
        .collect();
    assert_eq!(
        named,
        [
            (String::new(), String::new()),
            ("Trial 1".to_owned(), "trial-1".to_owned()),
            ("Trial 2".to_owned(), "trial-2".to_owned()),
        ]
    );
    assert_eq!(state.point_count(), 3);
}

#[test]
fn monte_carlo_an_analysis_scoped_to_a_point_runs_every_trial_drawn_there() {
    let state = monte_carlo_at_corners();
    let chosen = resolve_space(&state).expect("the space resolves")[2].space_key();
    let points = resolve(&state).expect("the run resolves");
    let keys = participating_point_keys(
        &crate::analysis_run_at::AnalysisRunAt::SelectedPoints(vec![chosen]),
        &points,
        &NominalPoint::default(),
    )
    .expect("the selection resolves");
    let labels: Vec<String> = keys
        .iter()
        .map(|key| point_key_label(&state, key))
        .collect();
    assert_eq!(
        labels,
        [
            "FF · -40 °C",
            "FF · -40 °C · Trial 1",
            "FF · -40 °C · Trial 2",
            "FF · -40 °C · Trial 3",
        ]
    );
}

/// Trial 8 of Run 3, a campaign varying one parameter.
fn trial_eight() -> MonteCarloSample {
    let setup = MonteCarloSetup {
        variation: Variation::Mismatch,
        method: SamplingMethod::LatinHypercube,
        trials: 40,
        seed: 777,
        first_trial: 5,
        parameters: vec![StatisticalParameter {
            id: "statistic-001".into(),
            parameter: "rb".into(),
            model: None,
            file: String::new(),
            distribution: StatisticalDistribution::Gaussian,
            sigma: 10.0,
            percent: true,
            varies_in: VariesIn::ProcessAndMismatch,
        }],
        ..MonteCarloSetup::default()
    };
    MonteCarloSample::of(
        &setup,
        8,
        rspice_vocabulary::product::RunId::from_namespace(uuid::Uuid::nil(), b"run-3"),
        "Run 3",
        Some(rspice_vocabulary::product::ContentDigest::from_bytes(
            [3; 32],
        )),
    )
}

/// Add a corner holding `sample`, which must be adopted, and return its id.
fn add_trial_corner(state: &mut RunSetState, sample: &MonteCarloSample) -> String {
    let transaction = dispatch(
        state,
        RunSetAction::AddTrialCorner {
            sample: Box::new(sample.clone()),
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    state
        .corners
        .last()
        .expect("the corner was added")
        .id
        .clone()
}

#[test]
fn a_corner_holding_a_trial_keeps_the_whole_trial_through_the_project_file() {
    let mut state = two_temperatures();
    let sample = trial_eight();
    let corner = add_trial_corner(&mut state, &sample);

    let text = serde_json::to_string(&state).expect("serializes");
    let read: RunSetState = serde_json::from_str(&text).expect("reads back");
    assert_eq!(read.corners, state.corners);
    let held = read.corner(&corner).expect("the corner is stored");
    assert_eq!(held.sample.as_ref(), Some(&sample));
    assert!(held.enabled);
    assert_eq!(held.values().count(), 0, "it fixes no axis yet");

    // Drawing the trial again needs only what the corner holds.
    let setup = sample.setup();
    assert_eq!(
        (setup.seed, setup.variation, setup.method),
        (777, Variation::Mismatch, SamplingMethod::LatinHypercube)
    );
    assert_eq!((setup.first_trial, setup.trials), (5, 40));
    assert_eq!(setup.parameters, sample.parameters);

    // A corner holding nothing stores nothing for it.
    let plain = add_corner(&mut state, "SS");
    let text = serde_json::to_value(&state).expect("serializes");
    let stored = text["corners"]
        .as_array()
        .expect("the corners are stored")
        .iter()
        .find(|stored| stored["id"] == plain.as_str())
        .expect("the plain corner is stored");
    assert!(stored.get("sample").is_none(), "{stored}");
}

#[test]
fn a_corner_holding_a_trial_is_named_by_it_and_never_twice() {
    let mut state = two_temperatures();
    let sample = trial_eight();
    let before = state.clone();
    let action = RunSetAction::AddTrialCorner {
        sample: Box::new(sample.clone()),
    };
    assert!(dispatch(&mut state, action.clone()).was_adopted());
    assert_eq!(
        action.describe(&before, &state),
        "Added corner Trial 8 of Run 3"
    );
    add_trial_corner(&mut state, &sample);
    add_corner(&mut state, "Trial 8 of Run 3 (3)");
    add_trial_corner(&mut state, &sample);
    let names: Vec<&str> = state
        .corners
        .iter()
        .map(|corner| corner.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "Trial 8 of Run 3",
            "Trial 8 of Run 3 (2)",
            "Trial 8 of Run 3 (3)",
            "Trial 8 of Run 3 (4)",
        ]
    );
    let before = state.clone();
    let action = RunSetAction::AddTrialCorner {
        sample: Box::new(sample),
    };
    assert!(dispatch(&mut state, action.clone()).was_adopted());
    assert_eq!(
        action.describe(&before, &state),
        "Added corner Trial 8 of Run 3 (5)"
    );
}

/// A corner holding a trial is fixed in a Monte Carlo run: its points are
/// solved once, with the points run at their own conditions, and draw none
/// of the run's trials; the forecast counts them once.
#[test]
fn monte_carlo_holds_a_trial_corner_fixed_and_draws_its_trials_elsewhere() {
    let mut state = monte_carlo_at_corners();
    let held = add_trial_corner(&mut state, &trial_eight());
    let space = [
        "SS · -40 °C",
        "SS · 125 °C",
        "FF · -40 °C",
        "FF · 125 °C",
        "Trial 8 of Run 3 · -40 °C",
        "Trial 8 of Run 3 · 125 °C",
        "TT · -40 °C",
        "TT · 125 °C",
    ];

    let points = resolve(&state).expect("the run resolves");
    let named: Vec<(String, Option<u64>)> = points
        .iter()
        .map(|point| (point.label(), point.trial))
        .collect();
    let mut expected: Vec<(String, Option<u64>)> = space
        .iter()
        .map(|point| ((*point).to_owned(), None))
        .collect();
    for trial in 1..=3 {
        expected.extend(
            space
                .iter()
                .filter(|point| !point.starts_with("Trial 8"))
                .map(|point| (format!("{point} · Trial {trial}"), Some(trial))),
        );
    }
    assert_eq!(named, expected);
    assert!(
        points
            .iter()
            .filter(|point| point.held_sample().is_some())
            .all(|point| point.trial.is_none()
                && point.corner.map(|corner| &corner.id) == Some(&held))
    );
    let validation = validate(&state, 2);
    assert!(validation.errors.is_empty(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 8 + 3 * 6);
    assert_eq!(state.point_count(), 26);

    // Without the nominal first, the held points still run, once each.
    state.monte_carlo.nominal_first = false;
    let points = resolve(&state).expect("the run resolves");
    assert_eq!(points.len(), 2 + 3 * 6);
    assert_eq!(
        points[..2]
            .iter()
            .map(RunSetPoint::label)
            .collect::<Vec<_>>(),
        ["Trial 8 of Run 3 · -40 °C", "Trial 8 of Run 3 · 125 °C"]
    );
    assert_eq!(state.point_count(), 20);

    // A held point switched off is one solve fewer; a drawn one, a trial's
    // worth.
    let (held_key, drawn_key) = {
        let space = resolve_space(&state).expect("the space resolves");
        (space[4].space_key(), space[0].space_key())
    };
    for (key, count) in [(held_key, 19), (drawn_key, 16)] {
        let excluded = dispatch(
            &mut state,
            RunSetAction::SwitchPoints {
                keys: vec![key],
                on: false,
            },
        );
        assert!(excluded.was_adopted(), "{:?}", excluded.refusal);
        assert_eq!(resolve(&state).expect("the run resolves").len(), count);
        assert_eq!(state.point_count(), count);
    }
}

/// In a sweep a corner holding a trial is one more corner: its points take
/// its blank axes' values, and none of them is a trial of the run.
#[test]
fn a_sweep_runs_a_trial_corner_at_every_value_it_leaves_blank() {
    let mut state = two_temperatures();
    add_trial_corner(&mut state, &trial_eight());
    let points = resolve(&state).expect("the run resolves");
    let named: Vec<(String, bool, Option<u64>)> = points
        .iter()
        .map(|point| (point.label(), point.held_sample().is_some(), point.trial))
        .collect();
    assert_eq!(
        named,
        [
            ("Trial 8 of Run 3 · -40 °C".to_owned(), true, None),
            ("Trial 8 of Run 3 · 125 °C".to_owned(), true, None),
            ("TT · -40 °C".to_owned(), false, None),
            ("TT · 125 °C".to_owned(), false, None),
        ]
    );
    assert_eq!(state.point_count(), 4);
}
