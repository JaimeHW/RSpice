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
                refusal.message.contains("already has a corner named"),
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
    let set = set_corner_value(
        &mut state,
        &corner,
        RunSetDimensionKind::ProcessSection,
        "ss",
    );
    assert!(set.was_adopted(), "{:?}", set.refusal);
    let held = state.corner(&corner).expect("the corner is held");
    let temperature = axis(&state, RunSetDimensionKind::Temperature);
    let process = axis(&state, RunSetDimensionKind::ProcessSection);
    assert_eq!(
        held.value_for(&temperature)
            .and_then(|value| value.canonical),
        Some(125.0)
    );
    assert_eq!(
        held.value_for(&process).and_then(|value| value.canonical),
        Some(1.0),
        "a process section reads as the axis reads SS"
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
