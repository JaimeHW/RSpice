//! Run-set model contract.

use super::*;
use crate::analysis_kind::AnalysisKind;
use crate::analysis_run_at::AnalysisRunAt;
use crate::corner_config::CornerBaseAnalysis;
use rspice_vocabulary::hierarchy_path::InstancePath;
use rspice_vocabulary::product::ModelSections;

/// The sections a point reads that names `section` of the fixture's model
/// file.
fn reads(section: &str) -> ModelSections {
    ModelSections::chosen().with("models", &[section.to_owned()])
}

fn reference() -> ReferencePoint {
    ReferencePoint {
        temperature_celsius: 27.0,
    }
}

fn bound_default() -> RunSetState {
    let mut state = RunSetState::pvt_fixture();
    state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .expect("the fixture declares a supply axis")
        .target = AxisTarget::Supply {
        sources: vec!["VDD".to_owned()],
    };
    state
}

/// Give the axis of `kind` the values a stored project holds for it, as they
/// are written, whether or not they read.
fn hold_values(state: &mut RunSetState, kind: RunSetDimensionKind, values: &[&str]) {
    let held = state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == kind)
        .expect("the run set declares the axis");
    let mut stored = RunSetDimension::new(held.id.clone(), kind, values);
    stored.name.clone_from(&held.name);
    stored.target = held.target.clone();
    stored.enabled = held.enabled;
    *held = stored;
}

fn variable(name: &str) -> AxisTarget {
    AxisTarget::Variable {
        name: Some(name.to_owned()),
    }
}

fn enable(state: &mut RunSetState, kind: RunSetDimensionKind, enabled: bool) {
    let id = state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == kind)
        .expect("the default run set declares every kind")
        .id
        .clone();
    let transaction = dispatch(state, RunSetAction::SetEnabled { id, enabled });
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

fn set_values(state: &mut RunSetState, kind: RunSetDimensionKind, text: &str) {
    let id = state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == kind)
        .expect("the default run set declares every kind")
        .id
        .clone();
    let transaction = dispatch(
        state,
        RunSetAction::SetValues {
            id,
            text: text.to_owned(),
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

#[test]
fn the_pvt_space_requires_a_supply_binding() {
    let unbound = RunSetState::pvt_fixture();
    assert!(
        validate(&unbound, 1)
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-TARGET")
    );
    let state = bound_default();
    let validation = validate(&state, 1);

    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 27);
    assert_eq!(state.point_count(), validation.forecast.point_count);
    assert!(
        state
            .enabled_dimension_of(RunSetDimensionKind::Supply)
            .is_some()
    );
}

#[test]
fn plan_aware_validation_refuses_an_empty_plan_without_inventing_a_task() {
    let state = RunSetState::pvt_fixture();
    let validation = validate_for_plan(&state, &[], Some(0), &RunSetTargets::unchecked());

    assert_eq!(validation.forecast.enabled_analysis_count, 0);
    assert_eq!(validation.forecast.task_count, 0);
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-PLAN-EMPTY"),
        "{:?}",
        validation.errors
    );
}

#[test]
fn a_cartesian_space_multiplies_every_enabled_axis() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS\nFF");

    let validation = validate(&state, 2);
    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 3 * 3 * 3);
    assert_eq!(validation.forecast.task_count, 27 * 2);

    let points = resolve(&state).expect("a validating cartesian space resolves");
    assert_eq!(points.len(), 27);
    assert_eq!(points[0].coordinates.len(), 3);

    // Disabling an axis removes it from the space and from every point's
    // identity, rather than pinning it to a value the run did not vary.
    enable(&mut state, RunSetDimensionKind::Supply, false);
    assert_eq!(validate(&state, 1).forecast.point_count, 9);
    assert_eq!(
        resolve(&state).expect("still resolvable")[0]
            .coordinates
            .len(),
        2
    );
}

#[test]
fn a_zipped_space_refuses_unequal_non_scalar_lengths_instead_of_cycling() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS");
    let transaction = dispatch(
        &mut state,
        RunSetAction::SetComposition(RunSetComposition {
            mode: RunSetCompositionMode::Zipped,
            ..RunSetComposition::default()
        }),
    );
    assert!(transaction.was_adopted());

    let validation = validate(&state, 1);
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-ZIP-LENGTH"),
        "{:?}",
        validation.errors
    );
    assert!(
        resolve(&state).is_none(),
        "an unresolvable zip must produce no point list"
    );

    // Equal non-scalar lengths pair index by index, and a scalar axis is
    // shared by every point rather than being cycled.
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS\nFF");
    set_values(&mut state, RunSetDimensionKind::Supply, "1.0");
    let validation = validate(&state, 1);
    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 3);
    let points = resolve(&state).expect("equal lengths resolve");
    assert_eq!(points.len(), 3);
    assert_eq!(points[1].coordinates[0].1.lexical, "SS");
    assert_eq!(points[1].coordinates[1].1.lexical, "1.0");
    assert_eq!(points[1].coordinates[2].1.lexical, "25");
}

/// A paired row shorter than the rows it steps with is refused at that row,
/// naming both rows and their counts, with short words for a line that has
/// room for no more; the longer rows and a row of one value are not.
#[test]
fn a_shorter_paired_row_is_refused_at_itself_naming_the_row_it_must_match() {
    let mut state = bound_default();
    state.composition = state.composition.with_mode(RunSetCompositionMode::Zipped);
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS");
    set_values(&mut state, RunSetDimensionKind::Supply, "1.0");
    let temperature = state
        .enabled_dimension_of(RunSetDimensionKind::Temperature)
        .expect("the fixture declares a temperature axis")
        .name
        .clone();
    let process = state
        .enabled_dimension_of(RunSetDimensionKind::ModelSection)
        .expect("the fixture declares a process axis");
    let (process_id, process_name) = (process.id.clone(), process.name.clone());

    let paired = state
        .paired_rows()
        .iter()
        .map(|row| row.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(paired, [process_name.clone(), temperature.clone()]);
    let refusals = validate(&state, 1)
        .errors
        .into_iter()
        .filter(|error| error.id == "RUNSET-ZIP-LENGTH")
        .collect::<Vec<_>>();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(
        refusals[0].dimension_id.as_deref(),
        Some(process_id.as_str())
    );
    assert_eq!(
        refusals[0].message,
        format!(
            "2 values, but {process_name} is paired with {temperature}, which has 3. Paired \
             rows step together, so give both the same number of values."
        )
    );
    assert_eq!(refusals[0].short, Some("paired rows don't match"));

    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS\nFF");
    assert!(validate(&state, 1).is_ready());
}

#[test]
fn a_value_that_does_not_read_is_refused_and_one_already_held_blocks_the_run_set() {
    let mut state = RunSetState::pvt_fixture();
    let id = state
        .enabled_dimension_of(RunSetDimensionKind::Temperature)
        .expect("the default run set declares a temperature axis")
        .id
        .clone();
    let held = state.clone();
    let refused = dispatch(
        &mut state,
        RunSetAction::SetValues {
            id,
            text: "-40\nwarm\n125".to_owned(),
        },
    );
    assert!(!refused.was_adopted());
    let reason = &refused
        .refusal
        .as_ref()
        .expect("a refusal says why")
        .message;
    assert!(reason.contains("warm"), "{reason}");
    assert_eq!(
        state.dimensions, held.dimensions,
        "a refused edit keeps the values held"
    );

    hold_values(
        &mut state,
        RunSetDimensionKind::Temperature,
        &["-40", "warm", "125"],
    );
    let validation = validate(&state, 1);
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-VALUE-SOURCE"),
        "{:?}",
        validation.errors
    );
    assert!(resolve(&state).is_none());

    let dimension = state
        .enabled_dimension_of(RunSetDimensionKind::Temperature)
        .expect("temperature stays declared");
    assert_eq!(dimension.values().len(), 3, "the invalid value is retained");
    assert_eq!(dimension.values()[1].lexical, "warm");
    assert!(dimension.values()[1].canonical.is_none());
}

/// A machine of 16 GB on which each task holds 1 KiB until it runs.
const SIXTEEN_GB: RunSetMachine = RunSetMachine::with_memory(16 * 1024 * 1024 * 1024, 1024);

/// How large a run set may be is the machine's to say: three axes of 22
/// values are a well-formed declaration on a machine with room, and only
/// where the machine cannot be asked does the engine's fixed count bound it.
#[test]
fn a_run_set_is_not_stopped_at_a_fixed_count_of_tasks() {
    let mut state = RunSetState::default();
    for (index, name) in ["A", "B", "C"].into_iter().enumerate() {
        let mut dimension = RunSetDimension::new(
            format!("dimension-{index}"),
            RunSetDimensionKind::Parameter,
            &[],
        );
        dimension.name = name.to_owned();
        dimension.target = AxisTarget::Variable {
            name: Some(name.to_owned()),
        };
        dimension.set_values("1:22:1").expect("the range reads");
        dimension.enabled = true;
        state.dimensions.push(dimension);
    }

    let validation =
        validate_with_task_count(&state, 1, None, &RunSetTargets::unchecked().on(SIXTEEN_GB));

    assert_eq!(validation.forecast.point_count, 22 * 22 * 22);
    assert_eq!(validation.forecast.task_count, 22 * 22 * 22);
    assert!(validation.errors.is_empty(), "{:?}", validation.errors);

    let unasked = validate(&state, 1);
    assert!(
        unasked
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-MACHINE"
                && error.message.contains("10,648 tasks")
                && error.message.contains("10,000 runs")),
        "{:?}",
        unasked.errors
    );
}

/// A mistyped step is counted, never expanded: 1p to 1 in steps of 1f would
/// make 999,999,999,999,001 points, and the machine refuses it with that
/// count and what it would need, keeping the values the axis held. Were the
/// points held first, this test would end its process rather than fail.
#[test]
fn a_mistyped_step_is_refused_by_the_machine_with_the_count_it_would_make() {
    let mut dimension = RunSetDimension::new("dimension-a", RunSetDimensionKind::Parameter, &["1"]);

    let refusal = dimension
        .set_values_for("1p:1:1f", &RunSetTargets::unchecked().on(SIXTEEN_GB))
        .expect_err("no machine holds a quadrillion points");
    assert!(refusal.contains("999,999,999,999,001 points"), "{refusal}");
    assert!(refusal.contains("16.0 GB this computer has"), "{refusal}");
    assert_eq!(dimension.values_text(), "1", "the held values stay");
    assert_eq!(dimension.values().len(), 1);

    let unasked = dimension
        .set_values("1p:1:1f")
        .expect_err("the fixed count refuses it where the machine cannot be asked");
    assert!(unasked.contains("999,999,999,999,001 points"), "{unasked}");
    assert!(unasked.contains("10,000 runs"), "{unasked}");

    let written = WrittenValues::parse("1p:1:1f", RunSetDimensionKind::Parameter)
        .expect("a mistyped step still reads as a range");
    assert_eq!(
        written.count(RunSetDimensionKind::Parameter),
        Ok(999_999_999_999_001.0)
    );
}

/// Units on a variable axis are optional, and one that is written must be
/// the variable's quantity: 1kohm reads on a resistance variable, and 1V is
/// refused saying what the variable takes. Bound afterwards to a variable of
/// another quantity, the axis is named in the run set's check.
#[test]
fn a_unit_written_on_a_variable_axis_must_be_the_variables_quantity() {
    use crate::design_variable_quantity::DesignVariableQuantity;

    let targets = RunSetTargets {
        variables: Some(vec!["RLOAD".to_owned(), "CLOAD".to_owned()]),
        quantities: vec![
            ("RLOAD".to_owned(), DesignVariableQuantity::Resistance),
            ("CLOAD".to_owned(), DesignVariableQuantity::Capacitance),
        ],
        ..RunSetTargets::unchecked()
    };
    let mut dimension =
        RunSetDimension::new("dimension-r", RunSetDimensionKind::Parameter, &["1k"]);
    dimension.name = "Load".to_owned();
    dimension.target = AxisTarget::Variable {
        name: Some("RLOAD".to_owned()),
    };

    dimension
        .set_values_for("1kohm\n2k", &targets)
        .expect("a resistance and a number without a unit both read");
    assert_eq!(dimension.canonical_values(), [1e3, 2e3]);

    let refusal = dimension
        .set_values_for("1V", &targets)
        .expect_err("a voltage is not a resistance");
    assert_eq!(
        refusal,
        "1V is a voltage; the variable RLOAD takes a resistance."
    );
    assert_eq!(dimension.values_text(), "1kohm\n2k", "the held values stay");

    dimension.target = AxisTarget::Variable {
        name: Some("CLOAD".to_owned()),
    };
    let mut state = RunSetState::default();
    state.dimensions.push(dimension);
    let validation = validate_for_plan(&state, &[AnalysisKind::OperatingPoint], None, &targets);
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-VALUE-UNIT"
                && error.message
                    == "Load: 1kohm is a resistance; the variable CLOAD takes a capacitance."),
        "{:?}",
        validation.errors
    );
}

/// Units on a source axis are optional, and one that is written must be the
/// source's quantity, which its deck name says: 1A is refused on a voltage
/// source and 1V on a current source, and each source's own unit reads.
#[test]
fn a_unit_written_on_a_source_axis_must_be_the_sources_quantity() {
    let mut voltage = RunSetDimension::new("dimension-v", RunSetDimensionKind::Source, &["1"]);
    voltage.target = AxisTarget::Source {
        name: Some("V1".to_owned()),
    };
    assert_eq!(
        voltage
            .set_values("1A")
            .expect_err("a current is not a voltage"),
        "1A is a current; the source V1 takes a voltage."
    );
    voltage
        .set_values("1.5V\n2")
        .expect("a voltage and a number without a unit both read");
    assert_eq!(voltage.canonical_values(), [1.5, 2.0]);

    let mut current = RunSetDimension::new("dimension-i", RunSetDimensionKind::Source, &["1"]);
    current.target = AxisTarget::Source {
        name: Some("I1".to_owned()),
    };
    current.set_values("2mA").expect("a current reads");
    assert!((current.canonical_values()[0] - 2e-3).abs() < 1e-18);
    assert_eq!(
        current
            .set_values("1V")
            .expect_err("a voltage is not a current"),
        "1V is a voltage; the source I1 takes a current."
    );
}

/// A range the machine holds is expanded as before: no fixed count stops a
/// range of 20,000 points on a machine with room.
#[test]
fn a_range_the_machine_holds_is_expanded_however_long() {
    let mut dimension = RunSetDimension::new("dimension-a", RunSetDimensionKind::Parameter, &["1"]);

    dimension
        .set_values_for("1:20000:1", &RunSetTargets::unchecked().on(SIXTEEN_GB))
        .expect("20,000 points fit 16 GB");

    assert_eq!(dimension.values().len(), 20_000);
    assert_eq!(dimension.values()[19_999].canonical, Some(20_000.0));
}

/// The run set's check passes over an axis's values once: a range as long
/// as the machine holds validates at once rather than holding every value
/// against every other.
#[test]
fn a_range_as_long_as_the_machine_holds_validates_at_once() {
    let targets = RunSetTargets::unchecked().on(RunSetMachine::with_memory(60_000 * 1024, 1024));
    let mut dimension = RunSetDimension::new("dimension-a", RunSetDimensionKind::Parameter, &[]);
    dimension.name = "A".to_owned();
    dimension.target = AxisTarget::Variable {
        name: Some("A".to_owned()),
    };
    dimension
        .set_values_for("1:60001:1", &targets)
        .expect_err("one point more than the machine holds");
    dimension
        .set_values_for("1:60000:1", &targets)
        .expect("the machine holds every point");
    dimension.enabled = true;
    let mut state = RunSetState::default();
    state.dimensions.push(dimension);

    let started = std::time::Instant::now();
    let validation = validate_with_task_count(&state, 1, None, &targets);
    let took = started.elapsed();

    assert!(validation.errors.is_empty(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 60_000);
    assert!(
        took < std::time::Duration::from_millis(500),
        "60,000 values took {took:?} to validate"
    );
}

/// A value written twice on one axis would run its points twice; the run
/// set's check names it, however the second was spelled, and a range that
/// counts its points between two ends of one value repeats that value.
#[test]
fn a_value_written_twice_on_an_axis_is_named() {
    let validated = |text: &str| {
        let mut dimension =
            RunSetDimension::new("dimension-a", RunSetDimensionKind::Parameter, &[]);
        dimension.name = "Load".to_owned();
        dimension.target = AxisTarget::Variable {
            name: Some("RLOAD".to_owned()),
        };
        dimension.set_values(text).expect("each value reads");
        dimension.enabled = true;
        let mut state = RunSetState::default();
        state.dimensions.push(dimension);
        validate(&state, 1)
            .errors
            .into_iter()
            .filter(|error| error.id == "RUNSET-VALUE-REPEAT")
            .map(|error| error.message)
            .collect::<Vec<_>>()
    };

    assert_eq!(
        validated("1k\n2k\n1k"),
        ["Load: 1k is written twice; write each value once."]
    );
    assert_eq!(
        validated("1k\n2k\n1000"),
        ["Load: 1k and 1000 are the same value; write each value once."]
    );
    assert_eq!(
        validated("1k:1k:n=3"),
        ["Load: 1k:1k:n=3 makes 3 points of one value; write the value once, or widen the range."]
    );
    assert!(validated("1k\n2k\n3k").is_empty());
    assert!(validated("1k:3k:1k").is_empty());
}

#[test]
fn a_refused_command_changes_nothing_and_still_leaves_a_receipt() {
    let mut state = RunSetState::pvt_fixture();
    let before = state.clone();

    let transaction = dispatch(
        &mut state,
        RunSetAction::RemoveDimension {
            id: "dimension-absent".to_owned(),
        },
    );

    assert!(!transaction.was_adopted());
    assert_eq!(
        transaction.refusal.map(|error| error.id),
        Some("RUNSET-DIMENSION-MISSING")
    );
    assert_eq!(state.dimensions, before.dimensions);
    assert_eq!(state.revision, before.revision);
}

#[test]
fn a_restored_snapshot_is_the_declaration_again() {
    let mut state = RunSetState::pvt_fixture();
    let untouched = state.snapshot();
    set_values(&mut state, RunSetDimensionKind::Temperature, "0\n50");
    assert_eq!(validate(&state, 1).forecast.point_count, 18);
    let edited = state.revision;

    state.restore_snapshot(untouched);
    assert_eq!(validate(&state, 1).forecast.point_count, 27);
    assert!(
        state.revision > edited,
        "a restored space is a new revision, so no revision names two spaces"
    );
}

/// Each model file takes a row of its own, and one file is stepped by one
/// row: a second row switched on for the same file, however it is spelled,
/// is refused on that row; a row for another file is not.
#[test]
fn a_model_file_is_stepped_by_one_row_and_each_file_may_have_one() {
    let mut state = RunSetState::pvt_fixture_off();
    enable(&mut state, RunSetDimensionKind::ModelSection, true);
    assert!(
        state
            .addable_kinds()
            .contains(&RunSetDimensionKind::ModelSection),
        "a row for another file can always be added"
    );
    let row_for = |state: &mut RunSetState, file: &str| -> String {
        let add = dispatch(
            state,
            RunSetAction::AddDimension(RunSetDimensionKind::ModelSection),
        );
        assert!(add.was_adopted(), "{:?}", add.refusal);
        let row = state.dimensions.last_mut().expect("the added row");
        row.target = AxisTarget::ModelFile {
            file: Some(file.to_owned()),
        };
        row.set_values("tt, ss").expect("the sections read");
        row.id.clone()
    };
    let vendor = row_for(&mut state, "vendor");
    assert!(
        validate(&state, 1).is_ready(),
        "{:?}",
        validate(&state, 1).errors
    );
    assert_eq!(validate(&state, 1).forecast.point_count, 6);

    let again = row_for(&mut state, "MODELS");
    let validation = validate(&state, 1);
    assert!(!validation.is_ready());
    let collisions = validation
        .errors
        .iter()
        .filter(|error| error.id == "RUNSET-AUTHORITY-COLLISION")
        .map(|error| (error.dimension_id.clone(), error.message.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        collisions,
        [(
            Some(again.clone()),
            "More than one enabled row sets the sections of MODELS; keep one.".to_owned()
        )]
    );
    assert_ne!(again, vendor);

    // Switched off, the second row is still declared and steps nothing.
    let off = dispatch(
        &mut state,
        RunSetAction::SetEnabled {
            id: again,
            enabled: false,
        },
    );
    assert!(off.was_adopted(), "{:?}", off.refusal);
    assert!(validate(&state, 1).is_ready());
}

#[test]
fn singleton_environment_kinds_are_unique_but_named_authorities_are_repeatable() {
    let mut state = RunSetState::pvt_fixture();
    assert!(state.addable_kinds().contains(&RunSetDimensionKind::Source));
    assert!(
        state
            .addable_kinds()
            .contains(&RunSetDimensionKind::Parameter)
    );
    assert!(!state.addable_kinds().contains(&RunSetDimensionKind::Supply));

    let transaction = dispatch(
        &mut state,
        RunSetAction::AddDimension(RunSetDimensionKind::Supply),
    );
    assert!(!transaction.was_adopted());
    assert_eq!(
        transaction.refusal.map(|error| error.id),
        Some("RUNSET-DIMENSION-KIND")
    );

    let id = state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .expect("supply is declared")
        .id
        .clone();
    assert!(dispatch(&mut state, RunSetAction::RemoveDimension { id }).was_adopted());
    assert!(state.addable_kinds().contains(&RunSetDimensionKind::Supply));
    assert_eq!(
        state
            .addable_kinds()
            .iter()
            .filter(|kind| **kind == RunSetDimensionKind::Supply)
            .count(),
        1
    );

    let transaction = dispatch(
        &mut state,
        RunSetAction::AddDimension(RunSetDimensionKind::Supply),
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    let added = state
        .dimensions
        .last()
        .expect("the new dimension is appended");
    assert!(
        !added.values.is_empty(),
        "a dimension with no values would be refused the moment it appeared"
    );
}

#[test]
fn distinct_parameter_authorities_compose_and_duplicate_authorities_fail_closed() {
    let mut state = RunSetState::pvt_fixture_off();
    let first = state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Parameter)
        .expect("parameter template");
    first.enabled = true;
    first.target = variable("RLOAD");
    first.set_values("1k\n2k").expect("the values read");

    let add = dispatch(
        &mut state,
        RunSetAction::AddDimension(RunSetDimensionKind::Parameter),
    );
    assert!(add.was_adopted(), "{:?}", add.refusal);
    let second_id = state
        .dimensions
        .last()
        .expect("second parameter")
        .id
        .clone();
    {
        let second = state.dimensions.last_mut().expect("second parameter");
        second.target = variable("CLOAD");
        second.set_values("1p\n10p").expect("the values read");
    }
    assert_eq!(validate(&state, 1).forecast.point_count, 4);
    assert!(validate(&state, 1).is_ready());

    state
        .dimensions
        .last_mut()
        .expect("second parameter")
        .target = variable("rload");
    let validation = validate(&state, 1);
    assert!(!validation.is_ready());
    assert!(validation.errors.iter().any(|error| {
        error.id == "RUNSET-AUTHORITY-COLLISION"
            && error.dimension_id.as_deref() == Some(second_id.as_str())
    }));
}

#[test]
fn absolute_source_and_supply_axes_cannot_own_the_same_source() {
    let mut state = RunSetState::pvt_fixture_off();
    let supply = state
        .dimensions
        .iter_mut()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
        .expect("supply template");
    supply.enabled = true;
    supply.target = AxisTarget::Supply {
        sources: vec!["VDD".to_owned()],
    };

    let mut source = RunSetDimension::new(
        "dimension-source-vdd",
        RunSetDimensionKind::Source,
        &["0.8", "1.2"],
    );
    source.target = AxisTarget::Source {
        name: Some("vdd".to_owned()),
    };
    state.dimensions.push(source);

    let validation = validate(&state, 1);
    assert!(!validation.is_ready());
    assert!(validation.errors.iter().any(|error| {
        error.id == "RUNSET-AUTHORITY-COLLISION"
            && error.dimension_id.as_deref() == Some("dimension-source-vdd")
    }));
}

/// A part's row on a source's own value sets that source as a source row or
/// a supply row does, so the two cannot both be on. Another of its numbers,
/// or a part inside a block, is not that source's value.
#[test]
fn a_part_row_cannot_set_a_source_another_row_sets() {
    let collides = |part: &str, parameter: &str, other: AxisTarget| {
        let mut state = RunSetState::pvt_fixture_off();
        let kind = other.kind();
        let mut axis = RunSetDimension::new("dimension-other", kind, &["0.8", "1.2"]);
        axis.name = "Rail".to_owned();
        axis.target = other;
        state
            .dimensions
            .retain(|dimension| dimension.kind() != kind);
        state.dimensions.push(axis);
        let mut swept = RunSetDimension::new(
            "dimension-part",
            RunSetDimensionKind::InstanceParameter,
            &["1", "2"],
        );
        swept.target = AxisTarget::InstanceParameter {
            part: Some(InstancePath::parse(part).expect("a path")),
            parameter: parameter.to_owned(),
        };
        state.dimensions.push(swept);
        validate(&state, 1)
            .errors
            .into_iter()
            .filter(|error| error.id == "RUNSET-AUTHORITY-COLLISION")
            .map(|error| (error.dimension_id.unwrap_or_default(), error.message))
            .collect::<Vec<_>>()
    };
    let refused = [(
        "dimension-part".to_owned(),
        "The source V1 is also set by the axis Rail; one point cannot give a source two values."
            .to_owned(),
    )];
    let source = || AxisTarget::Source {
        name: Some("v1".to_owned()),
    };
    let supply = || AxisTarget::Supply {
        sources: vec!["V2".to_owned(), "V1".to_owned()],
    };
    assert_eq!(collides("/V1", "value", source()), refused);
    assert_eq!(collides("/V1", "value", supply()), refused);
    assert_eq!(collides("/V1", "ac", source()), []);
    assert_eq!(collides("/X1/V1", "value", source()), []);
    assert_eq!(collides("/V3", "value", supply()), []);
}

#[test]
fn every_declared_axis_reaches_the_corner_configuration_it_binds() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS");
    set_values(&mut state, RunSetDimensionKind::Supply, "0.9\n1.1");
    set_values(&mut state, RunSetDimensionKind::Temperature, "-40\n125");

    let config = state
        .to_corner_config(CornerBaseAnalysis::Transient, reference())
        .expect("a validating run set is executable");

    assert_eq!(config.section_sets, vec![reads("TT"), reads("SS")]);
    assert_eq!(config.voltages, vec![0.9, 1.1]);
    assert_eq!(config.temperatures, vec![-40.0, 125.0]);
    assert!(config.full_matrix);
    assert_eq!(config.num_corners(), 8);
}

#[test]
fn an_undeclared_axis_resolves_to_the_plan_reference_rather_than_a_constant() {
    let mut state = RunSetState::pvt_fixture();
    enable(&mut state, RunSetDimensionKind::ModelSection, false);
    enable(&mut state, RunSetDimensionKind::Supply, false);
    enable(&mut state, RunSetDimensionKind::Temperature, false);

    let config = state
        .to_corner_config(
            CornerBaseAnalysis::Op,
            ReferencePoint {
                temperature_celsius: -55.0,
            },
        )
        .expect("an empty space is one point, not an error");

    assert_eq!(config.section_sets, vec![ModelSections::chosen()]);
    assert_eq!(config.temperatures, vec![-55.0]);
    assert_eq!(
        config.voltages,
        vec![1.0],
        "an unswept supply must divide out to a ratio of exactly one"
    );
    assert_eq!(config.num_corners(), 1);
}

#[test]
fn a_run_set_that_does_not_validate_is_never_turned_into_a_configuration() {
    let mut state = bound_default();
    hold_values(&mut state, RunSetDimensionKind::Temperature, &["hot"]);

    let error = state
        .to_corner_config(CornerBaseAnalysis::Transient, reference())
        .expect_err("an invalid declaration cannot become an executable space");
    assert!(error.contains("hot"), "{error}");
}

#[test]
fn byte_counts_round_trip_through_the_form_they_are_shown_in() {
    for bytes in [
        0u64,
        512,
        4 * 1024,
        4 * 1024 * 1024,
        10 * 1024 * 1024 * 1024,
        3 * 1024 * 1024 * 1024 * 1024,
    ] {
        let text = format_bytes(bytes);
        assert_eq!(parse_bytes(&text), Ok(bytes), "{text}");
    }
    assert_eq!(parse_bytes("2 GB"), Ok(2_000_000_000));
    assert_eq!(parse_bytes("1_048_576"), Ok(1_048_576));
    assert!(parse_bytes("plenty").is_err());
}

#[test]
fn byte_formatter_selects_the_largest_exact_binary_unit() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(17), "17 B");
    assert_eq!(format_bytes(1024), "1 KiB");
    assert_eq!(format_bytes(256 * 1024 * 1024), "256 MiB");
    assert_eq!(format_bytes(10 * 1024 * 1024 * 1024), "10 GiB");
    assert_eq!(format_bytes(3 * 1024 * 1024 * 1024 * 1024), "3 TiB");
}

#[test]
fn byte_formatter_preserves_fractional_engineering_scale() {
    assert_eq!(format_bytes(1536), "1.5 KiB");
    assert_eq!(format_bytes(3 * 1024 * 1024 / 2), "1.5 MiB");
    assert_eq!(format_bytes(5 * 1024 * 1024 * 1024 / 2), "2.5 GiB");
}

#[test]
fn byte_formatter_states_four_significant_digits() {
    assert_eq!(format_bytes(1_760_000_176), "1.639 GiB");
    assert_eq!(format_bytes(14 * 1024 + 205), "14.2 KiB");
    assert_eq!(format_bytes(32_768_000), "31.25 MiB");
    assert_eq!(format_bytes(1000 * 1024), "1000 KiB");
    assert_eq!(format_bytes(1024 * 1024 - 1), "1 MiB");
}

/// The identity of the `index`-th point of the composed space.
fn key_of(state: &RunSetState, index: usize) -> String {
    compose(state)
        .expect("the space composes")
        .get(index)
        .expect("the composed space reaches this point")
        .point_key()
}

fn exclude(state: &mut RunSetState, key: &str) {
    let transaction = dispatch(
        state,
        RunSetAction::SwitchPoints {
            keys: vec![key.to_owned()],
            on: false,
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

#[test]
fn excluding_one_point_shortens_the_space_by_exactly_that_point() {
    let mut state = bound_default();
    let key = key_of(&state, 13);
    let label = compose(&state).expect("composes")[13].label();

    exclude(&mut state, &key);

    assert_eq!(
        state.composition.mode,
        RunSetCompositionMode::Cartesian,
        "switching a point off leaves the axes combining as they did"
    );
    let validation = validate(&state, 1);
    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.point_count, 26);
    assert_eq!(state.point_count(), validation.forecast.point_count);
    assert_eq!(validation.forecast.task_count, 26);

    let points = resolve(&state).expect("a filtered space resolves");
    assert_eq!(points.len(), 26);
    assert!(
        points.iter().all(|point| point.label() != label),
        "the excluded point must not be in the executed list"
    );
    assert_eq!(
        compose(&state).expect("composes").len(),
        27,
        "the axes are untouched: exclusion removes a point, not a value"
    );

    // Putting it back is the same transaction in reverse.
    let transaction = dispatch(
        &mut state,
        RunSetAction::SwitchPoints {
            keys: vec![key],
            on: true,
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    assert_eq!(state.composition.mode, RunSetCompositionMode::Cartesian);
    assert_eq!(validate(&state, 1).forecast.point_count, 27);
}

/// Many points are switched together, all of them or none, and one of them
/// that is not there to switch leaves the others as they were.
#[test]
fn points_are_switched_together_or_not_at_all() {
    let mut state = bound_default();
    let keys = compose(&state)
        .expect("composes")
        .iter()
        .take(9)
        .map(RunSetPoint::point_key)
        .collect::<Vec<_>>();
    let switch = |keys: &[String], on| RunSetAction::SwitchPoints {
        keys: keys.to_vec(),
        on,
    };
    let before = state.clone();
    let off = switch(&keys, false);
    assert!(dispatch(&mut state, off.clone()).was_adopted());
    assert_eq!(off.describe(&before, &state), "9 points switched off");
    assert_eq!(state.point_count(), 18);
    assert_eq!(state.revision, before.revision + 1, "one edit");

    let held = state.clone();
    let mixed = [keys[0].clone(), key_of(&state, 20)];
    let refused = dispatch(&mut state, switch(&mixed, true));
    assert!(!refused.was_adopted(), "one of them is on already");
    assert_eq!(state, held, "and the other stays off");

    assert!(dispatch(&mut state, switch(&keys, true)).was_adopted());
    assert_eq!(state.point_count(), 27);
}

/// The points read by key are the points the space expands to: every point
/// of it, none switched off, in either composition and with a corner that
/// leaves some rows to the sweep.
#[test]
fn the_points_read_by_key_are_the_points_the_space_makes() {
    for mode in [
        RunSetCompositionMode::Cartesian,
        RunSetCompositionMode::Zipped,
    ] {
        let mut state = bound_default();
        let supply = state
            .dimensions
            .iter()
            .find(|dimension| dimension.kind() == RunSetDimensionKind::Supply)
            .expect("the supply row")
            .id
            .clone();
        for action in [
            RunSetAction::AddCorner {
                name: "low".to_owned(),
            },
            RunSetAction::SetCornerValue {
                id: format!("corner-{:03}", state.sequence),
                dimension_id: supply,
                text: "0.8".to_owned(),
            },
            RunSetAction::SetComposition(state.composition.with_mode(mode)),
        ] {
            let done = dispatch(&mut state, action);
            assert!(done.was_adopted(), "{:?}", done.refusal);
        }
        let every = compose(&state)
            .expect("composes")
            .iter()
            .map(RunSetPoint::space_key)
            .collect::<Vec<_>>();
        exclude(&mut state, &every[1]);
        let runs = resolve_space(&state)
            .expect("resolves")
            .iter()
            .map(RunSetPoint::space_key)
            .collect::<Vec<_>>();
        let keys = PointKeys::declared(&state).expect("the space is declared");
        for key in &every {
            assert_eq!(keys.runs(key), runs.contains(key), "{mode:?}: {key}");
        }
        for no_point in [
            "",
            "corner-001",
            every[0].split('+').next().unwrap_or_default(),
        ] {
            assert!(!keys.runs(no_point), "{mode:?}: {no_point}");
        }
    }

    // Paired rows of different lengths make no points, by key or expanded.
    let mut unpaired = bound_default();
    unpaired.composition.mode = RunSetCompositionMode::Zipped;
    set_values(&mut unpaired, RunSetDimensionKind::Temperature, "25\n125");
    assert!(resolve_space(&unpaired).is_none());
    assert!(PointKeys::declared(&unpaired).is_none());
}

#[test]
fn a_point_identity_survives_reordering_the_dimensions_that_built_it() {
    let mut state = RunSetState::pvt_fixture();
    let key = key_of(&state, 7);
    exclude(&mut state, &key);

    let id = state
        .dimensions
        .first()
        .expect("the default run set declares axes")
        .id
        .clone();
    let transaction = dispatch(&mut state, RunSetAction::MoveDimension { id, later: true });
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);

    let validation = validate(&state, 1);
    assert_eq!(
        validation.forecast.point_count, 26,
        "reordering axes reorders points; it does not release exclusions"
    );
    assert!(
        validation
            .warnings
            .iter()
            .all(|warning| warning.id != "RUNSET-EXCLUSION-UNKNOWN")
    );
}

#[test]
fn an_exclusion_the_space_outgrew_is_named_and_never_dropped() {
    let mut state = bound_default();
    // Point 26 is the last of the cartesian expansion, so it uses the last
    // value of every axis — including the temperature about to be removed.
    let key = key_of(&state, 26);
    exclude(&mut state, &key);
    assert_eq!(validate(&state, 1).forecast.point_count, 26);

    set_values(&mut state, RunSetDimensionKind::Temperature, "-40\n25");

    let validation = validate(&state, 1);
    let warning = validation
        .warnings
        .iter()
        .find(|warning| warning.id == "RUNSET-EXCLUSION-UNKNOWN")
        .expect("a stranded exclusion is reported");
    assert!(
        warning.message.contains("125 °C") && !warning.message.contains("dimension-"),
        "{}",
        warning.message
    );
    assert!(
        validation.errors.is_empty(),
        "a stranded exclusion must not block the space: {:?}",
        validation.errors
    );
    assert_eq!(
        validation.forecast.point_count, 18,
        "an exclusion that names nothing subtracts nothing"
    );
    assert_eq!(resolve(&state).expect("still resolvable").len(), 18);
    assert!(
        state.composition.excluded_points.contains(&key),
        "the exclusion is retained so restoring the value restores it"
    );

    // Restoring the value restores the exclusion, by the same identity.
    set_values(&mut state, RunSetDimensionKind::Temperature, "-40\n25\n125");
    assert_eq!(validate(&state, 1).forecast.point_count, 26);
}

#[test]
fn a_run_set_with_every_point_excluded_is_refused() {
    let mut state = RunSetState::pvt_fixture();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT");
    set_values(&mut state, RunSetDimensionKind::Supply, "1.0");
    set_values(&mut state, RunSetDimensionKind::Temperature, "25");
    let key = key_of(&state, 0);
    exclude(&mut state, &key);

    let validation = validate(&state, 1);
    assert_eq!(validation.forecast.point_count, 0);
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.id == "RUNSET-ALL-POINTS-EXCLUDED"),
        "{:?}",
        validation.errors
    );
    assert!(
        state
            .to_corner_config(CornerBaseAnalysis::Op, reference())
            .is_err(),
        "a space with nothing to run must never become an executable configuration"
    );
}

/// A point is known by a value on every axis, so one cleared while an axis was
/// off names no point once it is on again. The warning says that its points
/// run, not that its values are gone, for they still stand in the table.
#[test]
fn a_point_cleared_with_fewer_axes_is_said_to_be_on_again() {
    let mut state = bound_default();
    let id = state.dimensions[0].id.clone();
    let enabled = |id: &str, enabled| RunSetAction::SetEnabled {
        id: id.to_owned(),
        enabled,
    };
    let _ = dispatch(&mut state, enabled(&id, false));
    let key = key_of(&state, 0);
    exclude(&mut state, &key);
    let told = |state: &RunSetState| {
        let warnings = validate(state, 1).warnings;
        warnings
            .iter()
            .map(|warning| warning.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(told(&state), [""; 0]);

    let _ = dispatch(&mut state, enabled(&id, true));
    assert_eq!(told(&state), ["RUNSET-EXCLUSION-WIDENED"]);
    assert_eq!(validate(&state, 1).forecast.point_count, 27);
}

#[test]
fn an_exclusion_naming_no_point_is_refused_at_the_transaction() {
    let mut state = RunSetState::pvt_fixture();
    let transaction = dispatch(
        &mut state,
        RunSetAction::SwitchPoints {
            keys: vec!["dimension-process-value-sf".to_owned()],
            on: false,
        },
    );

    assert!(!transaction.was_adopted());
    assert_eq!(
        transaction.refusal.map(|error| error.id),
        Some("RUNSET-EXCLUSION-UNKNOWN")
    );
    assert_eq!(state.composition.mode, RunSetCompositionMode::Cartesian);
}

#[test]
fn a_restored_snapshot_includes_an_excluded_point_and_the_composition_it_changed() {
    let mut state = RunSetState::pvt_fixture();
    let untouched = state.snapshot();
    let key = key_of(&state, 3);
    exclude(&mut state, &key);
    assert_eq!(validate(&state, 1).forecast.point_count, 26);
    let excluded = state.snapshot();

    state.restore_snapshot(untouched);
    assert_eq!(state.composition.mode, RunSetCompositionMode::Cartesian);
    assert_eq!(validate(&state, 1).forecast.point_count, 27);

    state.restore_snapshot(excluded);
    assert_eq!(state.composition.excluded_points.len(), 1);
    assert_eq!(validate(&state, 1).forecast.point_count, 26);
}

#[test]
fn a_filtered_space_narrows_its_axes_to_the_values_its_points_still_use() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT\nSS");
    set_values(&mut state, RunSetDimensionKind::Supply, "1.0");
    set_values(&mut state, RunSetDimensionKind::Temperature, "25\n125");

    // Remove both SS points, leaving a process axis value nothing reaches.
    for index in [2, 3] {
        let key = key_of(&state, index);
        exclude(&mut state, &key);
    }

    let config = state
        .to_corner_config(CornerBaseAnalysis::Op, reference())
        .expect("a filtered space is executable");
    assert_eq!(config.points.len(), 2);
    assert_eq!(
        config.section_sets,
        vec![reads("TT")],
        "a section no point uses must not demand a PDK section it never binds"
    );
}

#[test]
fn a_point_label_states_every_coordinate_with_its_unit() {
    let mut state = RunSetState::pvt_fixture();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT");
    set_values(&mut state, RunSetDimensionKind::Supply, "1.0");
    let points = resolve(&state).expect("the default space resolves");

    assert_eq!(points[0].label(), "TT · 1.0 V · -40 °C");
    assert_eq!(points[2].label(), "TT · 1.0 V · 125 °C");
}

#[test]
fn plan_validation_accepts_spec_driven_analysis_across_active_pvt_axes() {
    let mut state = RunSetState::pvt_fixture_off();
    enable(&mut state, RunSetDimensionKind::Temperature, true);

    let validation = validate_for_plan(
        &state,
        &[AnalysisKind::SParameter],
        Some(3),
        &RunSetTargets::unchecked(),
    );

    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.task_count, 3);
}

#[test]
fn plan_validation_accepts_periodic_analysis_composition() {
    let mut state = bound_default();
    enable(&mut state, RunSetDimensionKind::ModelSection, false);
    enable(&mut state, RunSetDimensionKind::Temperature, false);

    let validation = validate_for_plan(
        &state,
        &[AnalysisKind::Pss],
        Some(3),
        &RunSetTargets::unchecked(),
    );

    assert!(validation.is_ready(), "{:?}", validation.errors);
    assert_eq!(validation.forecast.task_count, 3);
}

/// The declared dimension order is the order the points run in: the first
/// enabled dimension is the outermost loop. Moving one therefore reorders the
/// run.
#[test]
fn the_declared_dimension_order_is_the_point_order() {
    let mut state = bound_default();
    enable(&mut state, RunSetDimensionKind::ModelSection, true);
    enable(&mut state, RunSetDimensionKind::Temperature, true);
    enable(&mut state, RunSetDimensionKind::Supply, false);

    let process_outermost: Vec<String> = resolve(&state)
        .expect("the space expands exactly")
        .iter()
        .map(RunSetPoint::label)
        .collect();
    // The outermost axis is the one that varies slowest, so its first value
    // holds across the whole inner axis.
    assert_eq!(
        &process_outermost[..3],
        &[
            "ss · -40 °C".to_owned(),
            "ss · 25 °C".to_owned(),
            "ss · 125 °C".to_owned(),
        ],
        "the section row is declared first, so it is the outer loop"
    );

    // Move temperature ahead of process. The leaves are the same nine; the
    // order they are visited in is not.
    let temperature = state
        .dimensions
        .iter()
        .position(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
        .expect("the default run set declares a temperature axis");
    let moved = state.dimensions.remove(temperature);
    state.dimensions.insert(0, moved);

    let temperature_outermost: Vec<String> = resolve(&state)
        .expect("the reordered space expands exactly")
        .iter()
        .map(RunSetPoint::label)
        .collect();
    assert_eq!(
        &temperature_outermost[..3],
        &[
            "-40 °C · ss".to_owned(),
            "-40 °C · tt".to_owned(),
            "-40 °C · ff".to_owned(),
        ],
        "moving an axis to the front makes it the outer loop"
    );
    assert_eq!(
        temperature_outermost.len(),
        process_outermost.len(),
        "reordering the axes cannot change how many points run"
    );
}

/// A stored selection that names no point resolves to nothing, and the refusal
/// has to name the fix rather than restating the arithmetic.
///
/// `AnalysisRunAt::validate` refuses an empty selection, but it runs only on the
/// `set_run_at` command path: `run_at` is deserialized under `#[serde(default)]`
/// with no structural check, so a project document can still present one.
#[test]
fn an_empty_point_selection_is_refused_by_name() {
    let mut state = bound_default();
    enable(&mut state, RunSetDimensionKind::Temperature, true);
    let points = resolve(&state).expect("the declared space expands");
    assert!(!points.is_empty());

    let refusal = participating_point_keys(
        &AnalysisRunAt::SelectedPoints(Vec::new()),
        &points,
        &NominalPoint::default(),
    )
    .expect_err("a selection that names nothing runs nowhere");
    assert!(
        refusal.message.contains("none is chosen"),
        "{}",
        refusal.message
    );
    assert!(
        refusal.message.contains("Choose at least one point")
            && refusal.message.contains("switch the analysis off"),
        "the refusal must name the fix: {}",
        refusal.message
    );
    assert!(refusal.orphaned_keys.is_empty());
}

/// A point switched off stays with its conditions, not with its place in the
/// list: a value written before it, the same number spelled another way and a
/// range that steps through it leave it off, and one list holds a number
/// written twice as two values.
#[test]
fn a_point_switched_off_keeps_its_conditions_when_its_row_is_edited() {
    let mut state = bound_default();
    set_values(&mut state, RunSetDimensionKind::ModelSection, "TT");
    set_values(&mut state, RunSetDimensionKind::Supply, "1");
    set_values(&mut state, RunSetDimensionKind::Temperature, "27, 125");
    let off = |state: &RunSetState| -> Vec<f64> {
        let temperature = |point: &RunSetPoint<'_>| {
            point
                .coordinates
                .iter()
                .find(|(axis, _)| axis.kind() == RunSetDimensionKind::Temperature)
                .and_then(|(_, value)| value.canonical)
        };
        let on: Vec<String> = resolve(state)
            .expect("the space expands")
            .iter()
            .map(RunSetPoint::space_key)
            .collect();
        compose(state)
            .expect("the space expands")
            .iter()
            .filter(|point| !on.contains(&point.space_key()))
            .filter_map(temperature)
            .collect()
    };
    let hot = compose(&state)
        .expect("the space expands")
        .iter()
        .find(|point| point.label().contains("125"))
        .map(RunSetPoint::space_key)
        .expect("a point at 125");
    exclude(&mut state, &hot);

    for written in [
        "-40, 27, 125",
        "1.25e2, 27",
        "125, 27, -40",
        "-40:125:16.5",
        "0:130:0.1",
    ] {
        set_values(&mut state, RunSetDimensionKind::Temperature, written);
        assert!(
            off(&state).iter().all(|value| *value == 125.0) && off(&state).len() == 1,
            "{written}: {:?}",
            off(&state)
        );
        assert!(validate(&state, 1).warnings.is_empty(), "{written}");
    }

    // The value taken out is named, and its return switches it off again.
    set_values(&mut state, RunSetDimensionKind::Temperature, "-40, 27");
    assert!(off(&state).is_empty());
    assert_eq!(validate(&state, 1).warnings.len(), 1);
    set_values(&mut state, RunSetDimensionKind::Temperature, "125, 27");
    assert_eq!(off(&state), [125.0]);

    // A number written twice is refused once, as a repeat, and its two points
    // are two.
    set_values(
        &mut state,
        RunSetDimensionKind::Temperature,
        "27, 125, 125.0",
    );
    let errors: Vec<&str> = validate(&state, 1)
        .errors
        .iter()
        .map(|error| error.id)
        .collect();
    assert_eq!(errors, ["RUNSET-VALUE-REPEAT"]);
    let keys: std::collections::HashSet<String> = compose(&state)
        .expect("the space expands")
        .iter()
        .map(RunSetPoint::space_key)
        .collect();
    assert_eq!(keys.len(), 3);

    // Its row deleted, the point cannot return, so nothing is kept of it.
    let id = state
        .dimensions
        .iter()
        .find(|row| row.kind() == RunSetDimensionKind::Temperature)
        .map(|row| row.id.clone())
        .expect("the temperature row");
    assert!(dispatch(&mut state, RunSetAction::RemoveDimension { id }).was_adopted());
    assert!(state.composition.excluded_points.is_empty());
}

/// An orphaned selection names its points the way the point table names them.
///
/// The refusal printed the keys the selection stores —
/// `dimension-temp-value-2.5e1`, which is a value identity — on a message whose
/// whole purpose is to send the reader to look at particular rows. This is
/// reachable from a project document naming values the space no longer
/// declares, which is what a hand-edited or truncated document leaves behind.
#[test]
fn an_orphaned_selection_names_its_points_the_way_the_table_does() {
    let mut state = bound_default();
    enable(&mut state, RunSetDimensionKind::Temperature, true);
    let points = resolve(&state).expect("the declared space expands");
    let live = points[0].point_key();

    // A key composed the way a stored one is, naming a value this declaration
    // still holds and one it never did.
    let orphan = format!("{live}+dimension-vdd-value-9e0");
    let refusal = participating_point_keys(
        &AnalysisRunAt::SelectedPoints(vec![orphan.clone()]),
        &points,
        &NominalPoint::default(),
    )
    .expect_err("the space does not contain that point");
    assert_eq!(refusal.orphaned_keys, vec![orphan.clone()]);
    assert!(
        refusal.message.contains(&orphan),
        "the resolver holds no declaration, so all it can spell is the identity: {}",
        refusal.message
    );

    let label = crate::run_set::point_key_label(&state, &orphan);
    assert!(
        !label.is_empty() && label != orphan,
        "the declaration spells the live half of the key: {label}"
    );
    let named = refusal.clone().named_in(&state);
    assert!(
        named.message.contains(&label),
        "the reader is sent to a row named the way the table names it: {}",
        named.message
    );
    assert!(
        !named.message.contains("dimension-") && label.contains("9 V"),
        "and never to one spelled as a composed value identity: {}",
        named.message
    );
    assert_eq!(
        named.orphaned_keys, refusal.orphaned_keys,
        "naming the points does not change which points they are"
    );
}

/// Every named point that the space still declares resolves, in declared order,
/// and a non-empty unorphaned selection can never resolve to nothing.
#[test]
fn a_named_selection_resolves_to_exactly_those_points_in_declared_order() {
    let mut state = bound_default();
    enable(&mut state, RunSetDimensionKind::Temperature, true);
    let points = resolve(&state).expect("the declared space expands");
    let keys: Vec<String> = points.iter().map(RunSetPoint::point_key).collect();
    assert!(keys.len() >= 2, "{keys:?}");

    let selected = vec![keys[1].clone(), keys[0].clone()];
    let resolved = participating_point_keys(
        &AnalysisRunAt::SelectedPoints(selected),
        &points,
        &NominalPoint::default(),
    )
    .expect("both points are declared");
    assert_eq!(
        resolved,
        vec![keys[0].clone(), keys[1].clone()],
        "the declared order wins over the order the selection was written in"
    );
}

/// The test's variables, as the page and the run's check hand them over.
fn plan_targets(variables: &[&str]) -> RunSetTargets {
    RunSetTargets {
        variables: Some(variables.iter().map(|name| (*name).to_owned()).collect()),
        ..RunSetTargets::unchecked()
    }
}

/// A new variable axis, with the identity it was given.
fn add_variable_axis(state: &mut RunSetState) -> String {
    let added = dispatch(
        state,
        RunSetAction::AddDimension(RunSetDimensionKind::Parameter),
    );
    assert!(added.was_adopted(), "{:?}", added.refusal);
    state
        .dimensions
        .last()
        .expect("the axis is appended")
        .id
        .clone()
}

fn bind(
    state: &mut RunSetState,
    id: &str,
    text: &str,
    targets: &RunSetTargets,
) -> RunSetTransaction {
    dispatch_for_plan(
        state,
        RunSetAction::SetTarget {
            id: id.to_owned(),
            text: text.to_owned(),
        },
        targets,
    )
}

#[test]
fn an_axis_cannot_be_bound_to_a_variable_the_test_lacks() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    let targets = plan_targets(&["RLOAD"]);

    let refused = bind(&mut state, &id, "CLOAD", &targets);
    assert!(!refused.was_adopted());
    let reason = refused.refusal.expect("a refusal says why").message;
    assert!(
        reason.contains("CLOAD") && reason.contains("Design parameter"),
        "{reason}"
    );
    assert_eq!(
        state.dimension(&id).expect("the axis").target,
        AxisTarget::Variable { name: None }
    );

    // A name the test holds binds, spelled as the test spells it.
    let bound = bind(&mut state, &id, "rload", &targets);
    assert!(bound.was_adopted(), "{:?}", bound.refusal);
    assert_eq!(
        state.dimension(&id).expect("the axis").target,
        variable("RLOAD")
    );
}

#[test]
fn removing_a_bound_variable_makes_the_check_name_the_axis() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    assert!(bind(&mut state, &id, "RLOAD", &plan_targets(&["RLOAD"])).was_adopted());
    let check = |variables: &[&str]| {
        validate_for_plan(
            &state,
            &[AnalysisKind::OperatingPoint],
            Some(1),
            &plan_targets(variables),
        )
    };
    assert!(
        check(&["RLOAD"]).is_ready(),
        "{:?}",
        check(&["RLOAD"]).errors
    );

    let validation = check(&[]);
    let error = validation
        .errors
        .iter()
        .find(|error| error.id == "RUNSET-TARGET")
        .expect("the missing variable is refused");
    assert_eq!(error.dimension_id.as_deref(), Some(id.as_str()));
    assert!(
        error.message.starts_with("Design parameter: ") && error.message.contains("RLOAD"),
        "{}",
        error.message
    );
}

#[test]
fn a_new_variable_axis_names_nothing_until_a_variable_is_named() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    let validation = validate(&state, 1);
    assert!(
        validation.errors.iter().any(|error| {
            error.id == "RUNSET-TARGET" && error.dimension_id.as_deref() == Some(id.as_str())
        }),
        "{:?}",
        validation.errors
    );
}

fn write_values(state: &mut RunSetState, id: &str, text: &str) -> RunSetTransaction {
    dispatch(
        state,
        RunSetAction::SetValues {
            id: id.to_owned(),
            text: text.to_owned(),
        },
    )
}

fn axis<'a>(state: &'a RunSetState, id: &str) -> &'a RunSetDimension {
    state
        .dimensions
        .iter()
        .find(|dimension| dimension.id == id)
        .expect("the axis is declared")
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

#[test]
fn five_points_a_decade_from_1p_to_100p_is_eleven_points_kept_as_written() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    let written = write_values(&mut state, &id, "1p:100p:5/dec");
    assert!(written.was_adopted(), "{:?}", written.refusal);

    let axis = axis(&state, &id);
    let points = axis.canonical_values();
    assert_eq!(points.len(), 11, "{points:?}");
    assert_eq!(points[0], 1e-12);
    assert_eq!(points[10], 100e-12);
    assert!(close(points[5], 10e-12), "{points:?}");
    let ratio = 10f64.powf(0.2);
    assert!(
        points
            .windows(2)
            .all(|pair| (pair[1] / pair[0] - ratio).abs() < 1e-9),
        "{points:?}"
    );
    assert_eq!(
        axis.values_text(),
        "1p:100p:5/dec",
        "the range is kept as it was written"
    );
}

#[test]
fn a_step_or_a_count_spreads_points_from_start_to_stop() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    assert!(write_values(&mut state, &id, "0.9:1.1:0.1").was_adopted());
    assert_eq!(axis(&state, &id).canonical_values(), [0.9, 1.0, 1.1]);
    assert_eq!(axis(&state, &id).values_text(), "0.9:1.1:0.1");

    assert!(write_values(&mut state, &id, "1:10:n=5").was_adopted());
    assert_eq!(
        axis(&state, &id).canonical_values(),
        [1.0, 3.25, 5.5, 7.75, 10.0]
    );
    assert_eq!(axis(&state, &id).values_text(), "1:10:n=5");
}

#[test]
fn the_run_set_reads_a_number_written_with_its_unit_as_a_variable_does() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    let written = write_values(&mut state, &id, "1kohm, 2.2 kohm");
    assert!(written.was_adopted(), "{:?}", written.refusal);
    let points = axis(&state, &id).canonical_values();
    assert_eq!(points.len(), 2, "{points:?}");
    assert!(
        close(points[0], 1e3) && close(points[1], 2.2e3),
        "{points:?}"
    );

    let temperature = temperature_axis(&mut state);
    assert!(write_values(&mut state, &temperature, "-40, 27 \u{b0}C, 125C").was_adopted());
    assert_eq!(
        axis(&state, &temperature).canonical_values(),
        [-40.0, 27.0, 125.0]
    );
}

#[test]
fn values_that_do_not_read_are_refused_saying_how_to_write_them() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    assert!(write_values(&mut state, &id, "1k\n2k").was_adopted());
    for (text, names_the_syntax) in [
        ("1k\nwarm", false),
        ("1:2", true),
        ("1p:100p:0/dec", true),
        ("1:10:0", false),
        ("0:1:-0.5", false),
        ("0:1p:1/dec", false),
    ] {
        let refused = write_values(&mut state, &id, text);
        assert!(!refused.was_adopted(), "{text}");
        let reason = &refused
            .refusal
            .as_ref()
            .expect("a refusal says why")
            .message;
        assert_eq!(
            reason.contains(VALUES_SYNTAX),
            names_the_syntax,
            "{text}: {reason}"
        );
    }
    assert_eq!(
        axis(&state, &id).values_text(),
        "1k\n2k",
        "a refused edit keeps the values held"
    );

    let temperature = temperature_axis(&mut state);
    let refused = write_values(&mut state, &temperature, "300 K");
    let reason = &refused
        .refusal
        .as_ref()
        .expect("a refusal says why")
        .message;
    assert!(reason.contains("26.85"), "{reason}");
}

/// A value that does not read is refused in the user's words, never the
/// parser's, and a decimal comma is told it takes a point.
#[test]
fn a_value_that_does_not_read_says_so_in_the_users_words() {
    use RunSetDimensionKind::{InstanceParameter, Supply};
    for (text, kind, expected) in [
        ("1.2.3", InstanceParameter, "1.2.3 is not a number."),
        ("2*(", InstanceParameter, "2*( is not a number."),
        (
            "4,7k",
            InstanceParameter,
            "4,7k is not a number; decimals take a point: 4.7k",
        ),
        (
            "1,8 V",
            Supply,
            "1,8 V is not a number; decimals take a point: 1.8 V",
        ),
    ] {
        assert_eq!(
            read_value(text, kind).expect_err("it does not read"),
            expected
        );
    }
}

/// A stored axis keeps its values as they were written, and reads back the
/// same points.
#[test]
fn an_axis_is_stored_as_its_values_were_written() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    assert!(write_values(&mut state, &id, "1p:100p:5/dec").was_adopted());

    let stored = serde_json::to_value(&state).expect("the run set serializes");
    let axis_json = stored["dimensions"]
        .as_array()
        .expect("the axes are a list")
        .iter()
        .find(|axis| axis["id"] == id.as_str())
        .expect("the axis is stored");
    assert_eq!(axis_json["values"]["form"], "range", "{axis_json}");
    assert_eq!(axis_json["values"]["start"], "1p", "{axis_json}");
    assert_eq!(axis_json["values"]["spacing"]["points"], 5, "{axis_json}");
    let restored: RunSetState = serde_json::from_value(stored).expect("the run set reads back");
    assert_eq!(restored.dimensions, state.dimensions);
}

/// The run set's temperature axis, added when it declares none.
fn temperature_axis(state: &mut RunSetState) -> String {
    if let Some(held) = state
        .dimensions
        .iter()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Temperature)
    {
        return held.id.clone();
    }
    let added = dispatch(
        state,
        RunSetAction::AddDimension(RunSetDimensionKind::Temperature),
    );
    assert!(added.was_adopted(), "{:?}", added.refusal);
    state
        .dimensions
        .last()
        .expect("the axis is appended")
        .id
        .clone()
}

/// A point switched off stays off whichever way the axes combine: changing
/// the mode keeps it out of the run, and a paired space takes a switch on
/// any of its points but refuses a combination it does not hold.
#[test]
fn a_switched_off_point_stays_off_in_either_mode() {
    let mut state = RunSetState::pvt_fixture_off();
    let id = add_variable_axis(&mut state);
    assert!(write_values(&mut state, &id, "1, 2, 3").was_adopted());
    let temperature = temperature_axis(&mut state);
    assert!(write_values(&mut state, &temperature, "-40, 27, 125").was_adopted());
    for axis in [&id, &temperature] {
        let enabled = dispatch(
            &mut state,
            RunSetAction::SetEnabled {
                id: axis.clone(),
                enabled: true,
            },
        );
        assert!(enabled.was_adopted(), "{:?}", enabled.refusal);
    }
    let paired = |state: &mut RunSetState| {
        let composition = state.composition.with_mode(RunSetCompositionMode::Zipped);
        assert!(dispatch(state, RunSetAction::SetComposition(composition)).was_adopted());
    };
    let every = |state: &mut RunSetState| {
        let composition = state
            .composition
            .with_mode(RunSetCompositionMode::Cartesian);
        assert!(dispatch(state, RunSetAction::SetComposition(composition)).was_adopted());
    };

    // The middle pairing, 2 at 27 degrees, is a point of both spaces.
    let middle = key_of(&state, 4);
    exclude(&mut state, &middle);
    assert_eq!(resolve(&state).expect("resolves").len(), 8);
    paired(&mut state);
    assert_eq!(
        resolve(&state).expect("resolves").len(),
        2,
        "the paired space leaves the switched-off pairing out too"
    );
    every(&mut state);
    assert_eq!(resolve(&state).expect("resolves").len(), 8);

    // In the paired space, 3 at -40 degrees is no point at all.
    paired(&mut state);
    let unpaired = key_of_cartesian(&state, 2);
    let refused = dispatch(
        &mut state,
        RunSetAction::SwitchPoints {
            keys: vec![unpaired],
            on: false,
        },
    );
    assert!(!refused.was_adopted());
    let first = key_of(&state, 0);
    exclude(&mut state, &first);
    assert_eq!(resolve(&state).expect("resolves").len(), 1);
}

/// The key of the point at `index` of the every-combination space over the
/// same axes, whatever mode the run set is in.
fn key_of_cartesian(state: &RunSetState, index: usize) -> String {
    let mut every = state.clone();
    every.composition = RunSetComposition::default();
    key_of(&every, index)
}

/// A new plan declares no axes: it runs its reference point until an axis is
/// added, rather than starting from sample process, supply, temperature and
/// load axes.
#[test]
fn a_new_plan_declares_no_axes_and_runs_its_reference_point() {
    for state in [
        RunSetState::default(),
        crate::setup_state::SimulationSetup::new().run_set.clone(),
    ] {
        assert!(state.dimensions.is_empty(), "{:?}", state.dimensions);
        assert_eq!(resolve(&state).expect("resolves").len(), 1);
    }
}

/// The log says what a command did in the page's own words, never the
/// command's name.
#[test]
fn a_command_reads_in_the_log_as_what_it_did() {
    let before = RunSetState::pvt_fixture();
    let temperature = before
        .enabled_dimension_of(RunSetDimensionKind::Temperature)
        .expect("the fixture declares a temperature axis")
        .id
        .clone();
    let line = |action: RunSetAction| {
        let mut after = before.clone();
        assert!(dispatch(&mut after, action.clone()).was_adopted());
        action.describe(&before, &after)
    };

    assert_eq!(
        line(RunSetAction::SetValues {
            id: temperature.clone(),
            text: "-40\n27\n125".to_owned(),
        }),
        "Temperature: -40, 27, 125"
    );
    assert_eq!(
        line(RunSetAction::SetEnabled {
            id: temperature.clone(),
            enabled: false,
        }),
        "Axis Temperature switched off"
    );
    assert_eq!(
        line(RunSetAction::RemoveDimension {
            id: temperature.clone(),
        }),
        "Removed axis Temperature"
    );
    assert_eq!(
        line(RunSetAction::SetComposition(
            RunSetComposition::default().with_mode(RunSetCompositionMode::Zipped)
        )),
        "Axes paired value by value"
    );
}

/// A log line is always one the plan keeps: a list too long for its line is
/// counted from its first value to its last, and a name too long for it
/// leaves the line unnamed rather than losing the edit.
#[test]
fn a_command_too_long_for_the_log_is_counted_or_left_unnamed() {
    let before = RunSetState::pvt_fixture();
    let temperature = before
        .enabled_dimension_of(RunSetDimensionKind::Temperature)
        .expect("the fixture declares a temperature axis")
        .id
        .clone();
    let line = |action: RunSetAction| {
        let mut after = before.clone();
        assert!(dispatch(&mut after, action.clone()).was_adopted());
        action.describe(&before, &after)
    };

    let many = (0..200)
        .map(|degree| degree.to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        line(RunSetAction::SetValues {
            id: temperature.clone(),
            text: many.join("\n"),
        }),
        "Temperature: 200 values, 0 to 199"
    );
    let few = (0..20).map(|degree| degree.to_string()).collect::<Vec<_>>();
    assert_eq!(
        line(RunSetAction::SetValues {
            id: temperature.clone(),
            text: few.join("\n"),
        }),
        format!("Temperature: {}", few.join(", "))
    );
    assert_eq!(
        line(RunSetAction::Rename {
            id: temperature,
            name: "T".repeat(600),
        }),
        "Renamed an axis"
    );
}
