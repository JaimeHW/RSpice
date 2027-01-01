//! The Corners & sweeps page through the real store: rows of each kind
//! added, corners edited and switched, rows and points switched, each edit
//! one step of Undo, the CSV round trip, and every point of a large set.

use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::run_set::{RunSetDimensionKind, RunSetPoint, RunSetState};

use super::axes::{
    Field, OpenCell, Place, add_corner, close_cell, delete_axes, duplicate_axis, duplicate_corner,
    open_cell, switch_axes,
};
use super::bar::{AddRow, add_row};
use super::exchange::{import_sheet, left_out, sheet_text};
use super::points::switch_points;
use super::*;
use crate::product::DesignVariableId;
use crate::state::DesignVariable;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

mod open_point;

/// A session whose run set declares nothing, whose plan owns `variables`
/// and whose design is the voltage divider, with its supply VCC.
fn seeded(variables: &[(&str, &str)]) -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    harness.model.sim_setup.run_set = RunSetState::default();
    rspice_app_state::workbench::examples::load_example(
        "Voltage Divider",
        &mut harness.model.schematic,
    );
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance owns a stable plan")
        .id();
    for (name, value) in variables {
        let variable = DesignVariable::new(
            *name,
            *value,
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            false,
        )
        .expect("a valid variable");
        harness
            .model
            .workspace
            .content
            .add_design_variable(plan_id, variable)
            .expect("the plan accepts it");
    }
    harness
}

/// `harness` with a model file of three sections, `tt`, `ss` and `ff`, which
/// every test reads; the name the project lists it under.
fn with_sectioned_file(harness: &mut FeatureHarness<SimulateFeature>) -> String {
    harness
        .model
        .model_library_manager
        .load_library_bytes(
            "corners.lib",
            b".lib tt\n.model dx d(is=1e-14)\n.endl tt\n\
              .lib ss\n.model dx d(is=1e-15)\n.endl ss\n\
              .lib ff\n.model dx d(is=1e-13)\n.endl ff\n"
                .to_vec(),
            None,
        )
        .expect("the sectioned file reads")
}

fn state(harness: &FeatureHarness<SimulateFeature>) -> &RunSetState {
    &harness.model.sim_setup.run_set
}

/// The rows, by name, in the table's order.
fn row_names(harness: &FeatureHarness<SimulateFeature>) -> Vec<String> {
    state(harness)
        .dimensions
        .iter()
        .map(|dimension| dimension.name.clone())
        .collect()
}

fn axis_named(harness: &FeatureHarness<SimulateFeature>, name: &str) -> String {
    state(harness)
        .dimensions
        .iter()
        .find(|dimension| dimension.name == name)
        .map(|dimension| dimension.id.clone())
        .unwrap_or_else(|| panic!("no row named {name}"))
}

fn corner_named(harness: &FeatureHarness<SimulateFeature>, name: &str) -> String {
    state(harness)
        .corners
        .iter()
        .find(|corner| corner.name == name)
        .map(|corner| corner.id.clone())
        .unwrap_or_else(|| panic!("no corner named {name}"))
}

/// Open `place` as a click does, type `text` over it and close it as Enter
/// does.
fn type_into(
    harness: &mut FeatureHarness<SimulateFeature>,
    place: Place,
    text: &str,
) -> Result<(), String> {
    let mut cx = harness.cx();
    open_cell(&mut cx, place);
    let mut cell: OpenCell = cx.state.run_set.axes.open.take().expect("the cell opens");
    cell.text = text.to_owned();
    close_cell(&mut cx, cell)
}

/// Paste `text` into `axis`'s Values cell, which a paste writes as the run
/// set reads it, or the table's words for a range.
fn paste_values(
    harness: &mut FeatureHarness<SimulateFeature>,
    axis: String,
    text: &str,
) -> Result<(), String> {
    close_cell(
        &mut harness.cx(),
        OpenCell {
            place: Place::Axis {
                axis,
                field: Field::Values,
            },
            text: text.to_owned(),
            focus: false,
        },
    )
}

fn values(harness: &mut FeatureHarness<SimulateFeature>, name: &str, text: &str) {
    let axis = axis_named(harness, name);
    paste_values(harness, axis, text).expect("the values read");
}

/// Every point the page lists, each as its corner and its values.
fn points(harness: &FeatureHarness<SimulateFeature>) -> Vec<(Option<String>, Vec<String>)> {
    let frame = RunSetFrame::resolve(&harness.model);
    frame
        .points()
        .expect("the run set expands")
        .rows
        .iter()
        .map(|row| {
            (
                row.corner.clone(),
                row.values.iter().map(|value| value.shown()).collect(),
            )
        })
        .collect()
}

fn undo(harness: &mut FeatureHarness<SimulateFeature>) {
    harness
        .model
        .undo_simulation_setup()
        .expect("there is a step to undo")
        .expect("the step undoes");
}

#[test]
fn each_kind_of_row_is_added_named_after_what_it_sets() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    let file = with_sectioned_file(&mut harness);
    for row in [
        AddRow::Temperature,
        AddRow::Supply("VCC".to_owned()),
        AddRow::Variable("VCM".to_owned()),
        AddRow::ModelFile(file.clone()),
    ] {
        add_row(&mut harness.cx(), row);
    }
    assert_eq!(
        row_names(&harness),
        ["Temperature", "VCC", "VCM", file.as_str()]
    );
    let kinds = state(&harness)
        .dimensions
        .iter()
        .map(RunSetDimension::kind)
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            RunSetDimensionKind::Temperature,
            RunSetDimensionKind::Supply,
            RunSetDimensionKind::Parameter,
            RunSetDimensionKind::ModelSection,
        ]
    );
    let vcm = state(&harness)
        .dimension(&axis_named(&harness, "VCM"))
        .expect("the variable's row");
    assert_eq!(vcm.target.names_text(), "VCM");
    assert_eq!(
        vcm.values_text(),
        "0.45",
        "it starts at the variable's value"
    );
    assert_eq!(
        harness.state.selected_run_set_dimension.as_deref(),
        Some(axis_named(&harness, &file).as_str()),
        "the row added last is selected"
    );
    let sections = state(&harness)
        .dimension(&axis_named(&harness, &file))
        .expect("the file's row");
    assert_eq!(
        sections.values_text(),
        "tt\nss\nff",
        "it starts at every section of the file, in the file's order"
    );

    // A source's own value is a row of its own.
    add_row(&mut harness.cx(), AddRow::Source("VCC".to_owned()));
    let source = state(&harness).dimensions.last().expect("the source's row");
    assert_eq!(source.kind(), RunSetDimensionKind::Source);
    assert_eq!(source.target.names_text(), "VCC");

    // Each row is one step of Undo.
    undo(&mut harness);
    assert_eq!(row_names(&harness).len(), 4);
    undo(&mut harness);
    assert_eq!(row_names(&harness), ["Temperature", "VCC", "VCM"]);

    // A second temperature row is refused, and says so.
    add_row(&mut harness.cx(), AddRow::Temperature);
    assert_eq!(row_names(&harness), ["Temperature", "VCC", "VCM"]);
}

#[test]
fn corners_added_from_a_files_sections_leave_the_nominal_point_to_the_test() {
    let mut harness = seeded(&[]);
    let file = with_sectioned_file(&mut harness);
    let choose = |harness: &mut FeatureHarness<SimulateFeature>, section: &str| {
        harness.model.sim_setup.model_file_choices =
            vec![crate::state::model_library::ModelFileChoice {
                file: file.clone(),
                enabled: true,
                sections: vec![section.to_owned()],
            }];
    };
    choose(&mut harness, "tt");
    axes::add_corners_from_sections(
        &mut harness.cx(),
        &file,
        &["ss".to_owned(), "ff".to_owned()],
    );
    let read = |harness: &FeatureHarness<SimulateFeature>| {
        let frame = RunSetFrame::resolve(&harness.model);
        let table = frame.points().expect("the points").clone();
        let nominal = table.rows.iter().filter(|row| row.nominal).count();
        assert_eq!(nominal, 1, "the swept point is the test's own");
        table
            .rows
            .iter()
            .map(|row| row.values[0].shown())
            .collect::<Vec<_>>()
    };
    assert_eq!(read(&harness), ["ss", "ff", "tt"]);

    // The section chosen on the Models page afterwards is the one it reads.
    choose(&mut harness, "ff");
    assert_eq!(read(&harness), ["ss", "ff", "ff"]);

    // A sheet of the rows and corners reads back the same.
    let sheet = sheet_text(state(&harness));
    import_sheet(&mut harness.cx(), "rows.csv", &sheet).expect("the sheet reads");
    assert_eq!(read(&harness), ["ss", "ff", "ff"]);
}

#[test]
fn a_range_is_shown_and_pasted_in_words() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Supply("VCC".to_owned()));
    values(&mut harness, "VCC", "0.9 to 1.1 step 0.1");
    let supply = &state(&harness).dimensions[0];
    assert_eq!(supply.values().len(), 3);
    assert_eq!(axes::values_words(supply.written()), "0.9 to 1.1 step 0.1");
    values(&mut harness, "VCC", "1 to 2, 5 points");
    assert_eq!(state(&harness).dimensions[0].values().len(), 5);
    values(&mut harness, "VCC", "0.9, 1.0");
    assert_eq!(
        axes::values_words(state(&harness).dimensions[0].written()),
        "0.9, 1.0"
    );
}

#[test]
fn a_corner_value_and_its_box_change_the_points() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "-40, 27, 125");
    add_corner(&mut harness.cx());
    // The new corner's name is open for entry; it starts at each row's
    // first value.
    let open = harness
        .state
        .run_set
        .axes
        .open
        .take()
        .expect("its name opens");
    assert_eq!(open.text, "corner_1");
    close_cell(
        &mut harness.cx(),
        OpenCell {
            text: "slow_hot".to_owned(),
            ..open
        },
    )
    .expect("a free name");
    assert_eq!(
        points(&harness)[0],
        (Some("slow_hot".to_owned()), vec!["-40 °C".to_owned()])
    );
    assert_eq!(
        points(&harness).len(),
        4,
        "the corner and three swept points"
    );

    let corner = corner_named(&harness, "slow_hot");
    let axis = axis_named(&harness, "Temperature");
    type_into(
        &mut harness,
        Place::Corner {
            corner: corner.clone(),
            axis,
        },
        "125",
    )
    .expect("a temperature");
    assert_eq!(points(&harness)[0].1, ["125 °C"]);

    commit(
        &mut harness.cx(),
        RunSetAction::SetCornerEnabled {
            id: corner,
            enabled: false,
        },
    );
    assert!(
        points(&harness).iter().all(|(corner, _)| corner.is_none()),
        "a corner switched off makes no point"
    );
}

#[test]
fn a_value_that_does_not_read_is_kept_behind_its_mark() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    let axis = axis_named(&harness, "Temperature");
    let place = Place::Axis {
        axis: axis.clone(),
        field: Field::Values,
    };
    let reason = paste_values(&mut harness, axis, "-40, warm").expect_err("not a number");
    let refused = harness
        .state
        .run_set
        .axes
        .refused
        .as_ref()
        .expect("the cell keeps what was typed");
    assert_eq!(refused.place, place);
    assert_eq!(refused.text, "-40, warm");
    assert_eq!(refused.reason, reason);
    assert!(reason.contains("warm"), "{reason}");
    assert!(!reason.contains("dimension-"), "no id: {reason}");
}

#[test]
fn a_missing_target_marks_its_row_with_the_reason() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    add_row(&mut harness.cx(), AddRow::Variable("VCM".to_owned()));
    let axis = axis_named(&harness, "VCM");
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a stable plan")
        .id();
    let variable: DesignVariableId = harness
        .model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| payload.design_variables.first())
        .map(|variable| variable.id)
        .expect("the variable");
    harness
        .model
        .workspace
        .content
        .remove_design_variable(plan_id, variable)
        .expect("the variable goes");

    let validation = plan_run_set_validation(&harness.model);
    let error = validation
        .errors
        .iter()
        .find(|error| error.dimension_id.as_deref() == Some(axis.as_str()))
        .expect("the row carries the refusal");
    assert!(error.message.contains("VCM"), "{}", error.message);
    let row = state(&harness).dimension(&axis).expect("the row stays");
    let mark = super::axes::reason(row, error);
    assert!(
        mark.starts_with(&error.message) && mark.contains("Add it on the Variables page"),
        "the mark says what to change: {mark}"
    );
    assert!(!validation.is_ready(), "the run is refused");
}

#[test]
fn a_rows_box_and_a_points_box_change_what_runs() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "-40, 27, 125");
    add_row(&mut harness.cx(), AddRow::Variable("VCM".to_owned()));
    values(&mut harness, "VCM", "0.4, 0.5");
    assert_eq!(points(&harness).len(), 6);

    let vcm = axis_named(&harness, "VCM");
    switch_axes(&mut harness.cx(), std::slice::from_ref(&vcm), false);
    assert_eq!(points(&harness).len(), 3, "a row switched off is not swept");
    switch_axes(&mut harness.cx(), &[vcm], true);

    let frame = RunSetFrame::resolve(&harness.model);
    let key = frame.points().expect("points").rows[1].key.clone();
    switch_points(&mut harness.cx(), std::slice::from_ref(&key), false);
    let frame = RunSetFrame::resolve(&harness.model);
    assert_eq!(
        frame.points().expect("points").rows.len(),
        6,
        "every point is listed"
    );
    assert_eq!(frame.points_on(), 5, "the cleared point does not run");
    assert!(
        state(&harness).composition.excluded_points.contains(&key),
        "the box always takes effect"
    );
    undo(&mut harness);
    assert_eq!(RunSetFrame::resolve(&harness.model).points_on(), 6);
}

/// A cleared point and an analysis's chosen point stay with their conditions
/// while the row is edited around them. A value taken out takes the choice of
/// an analysis that is switched off with it, and the edit says so; the page
/// names the cleared point that went, which is cleared again when its value
/// returns.
#[test]
fn a_row_edited_around_a_point_leaves_it_cleared_and_chosen() {
    use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;

    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27, 85, 125");
    let row_at = |harness: &FeatureHarness<SimulateFeature>, value: &str| {
        run_set::compose(state(harness))
            .expect("the run set expands")
            .iter()
            .find(|point| point.label().starts_with(value))
            .map(RunSetPoint::space_key)
    };
    let cleared = row_at(&harness, "125").expect("a point at 125");
    let chosen = row_at(&harness, "85").expect("a point at 85");
    switch_points(&mut harness.cx(), std::slice::from_ref(&cleared), false);
    let plan = harness
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let id = plan.instances()[0].id();
    plan.set_run_at(id, AnalysisRunAt::SelectedPoints(vec![chosen.clone()]))
        .expect("it takes a point");
    plan.set_enabled(id, false).expect("it switches off");
    let run_at = |harness: &FeatureHarness<SimulateFeature>| {
        let plan = harness.model.sim_setup.analysis_plan.as_ref();
        plan.and_then(|plan| plan.instance(id))
            .map(|instance| instance.run_at().clone())
            .expect("the analysis")
    };

    values(&mut harness, "Temperature", "-40, 27, 85, 125");
    assert_eq!(row_at(&harness, "125"), Some(cleared.clone()));
    assert_eq!(RunSetFrame::resolve(&harness.model).points_on(), 3);
    assert!(
        state(&harness)
            .composition
            .excluded_points
            .contains(&cleared)
    );
    assert_eq!(
        run_at(&harness),
        AnalysisRunAt::SelectedPoints(vec![chosen])
    );

    values(&mut harness, "Temperature", "-40, 27");
    assert_eq!(run_at(&harness), AnalysisRunAt::AllPoints);
    let said = harness
        .model
        .log_buffer
        .entries()
        .any(|entry| entry.message.contains("switched off") && entry.message.contains("85 °C"));
    assert!(said, "the edit says what the analysis lost");
    let words = painted_words(&mut harness).join(" ").replace('\n', " ");
    assert!(
        words.contains("no longer in the table") && words.contains("125 °C"),
        "{words}"
    );

    values(&mut harness, "Temperature", "125, 27");
    assert_eq!(RunSetFrame::resolve(&harness.model).points_on(), 1);
    assert!(
        !painted_words(&mut harness)
            .join(" ")
            .contains("no longer in the table")
    );
}

#[test]
fn duplicate_move_and_delete_are_each_one_step_of_undo() {
    let mut harness = seeded(&[("VCM", "0.45"), ("IB", "10u")]);
    add_row(&mut harness.cx(), AddRow::Variable("VCM".to_owned()));
    add_row(&mut harness.cx(), AddRow::Variable("IB".to_owned()));
    add_corner(&mut harness.cx());
    harness.state.run_set.axes.open = None;
    let vcm = axis_named(&harness, "VCM");

    duplicate_axis(&mut harness.cx(), &vcm);
    assert_eq!(
        row_names(&harness),
        ["VCM", "VCM_copy", "IB"],
        "under the row it copies"
    );
    let copy = state(&harness)
        .dimension(&axis_named(&harness, "VCM_copy"))
        .expect("the copy");
    assert_eq!(copy.values_text(), "0.45");
    assert_eq!(copy.target.names_text(), "VCM");
    let corner = &state(&harness).corners[0];
    assert_eq!(
        corner
            .value_for(&copy.id)
            .map(|value| value.lexical.as_str()),
        Some("0.45"),
        "each corner's value comes with it"
    );

    let ib = axis_named(&harness, "IB");
    commit(
        &mut harness.cx(),
        RunSetAction::MoveDimension {
            id: ib,
            later: false,
        },
    );
    assert_eq!(row_names(&harness), ["VCM", "IB", "VCM_copy"]);

    let copy = axis_named(&harness, "VCM_copy");
    delete_axes(&mut harness.cx(), &[copy]);
    assert_eq!(row_names(&harness), ["VCM", "IB"]);

    undo(&mut harness);
    assert_eq!(row_names(&harness), ["VCM", "IB", "VCM_copy"]);
    undo(&mut harness);
    assert_eq!(row_names(&harness), ["VCM", "VCM_copy", "IB"]);
    undo(&mut harness);
    assert_eq!(row_names(&harness), ["VCM", "IB"]);
}

#[test]
fn a_corner_is_renamed_duplicated_and_deleted_in_its_head() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    add_row(&mut harness.cx(), AddRow::Variable("VCM".to_owned()));
    add_corner(&mut harness.cx());
    harness.state.run_set.axes.open = None;
    let corner = corner_named(&harness, "corner_1");

    type_into(
        &mut harness,
        Place::Head {
            corner: corner.clone(),
        },
        "slow_hot",
    )
    .expect("a free name");
    let taken = type_into(
        &mut harness,
        Place::Head {
            corner: corner.clone(),
        },
        "",
    )
    .expect_err("a corner needs a name");
    assert!(!taken.is_empty());

    commit(
        &mut harness.cx(),
        RunSetAction::SetCornerEnabled {
            id: corner.clone(),
            enabled: false,
        },
    );
    duplicate_corner(&mut harness.cx(), &corner);
    let names = |harness: &FeatureHarness<SimulateFeature>| {
        state(harness)
            .corners
            .iter()
            .map(|corner| (corner.name.clone(), corner.enabled))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&harness),
        [
            ("slow_hot".to_owned(), false),
            ("slow_hot_copy".to_owned(), false)
        ]
    );

    commit(&mut harness.cx(), RunSetAction::RemoveCorner { id: corner });
    assert_eq!(names(&harness), [("slow_hot_copy".to_owned(), false)]);
    undo(&mut harness);
    assert_eq!(names(&harness).len(), 2);
    undo(&mut harness);
    assert_eq!(names(&harness).len(), 1, "the duplicate was one step");
}

/// A run's trial 8, as a corner holds it.
fn trial_eight() -> rspice_simulation_contract::run_set::MonteCarloSample {
    use rspice_simulation_contract::run_set::{MonteCarloSample, MonteCarloSetup};

    MonteCarloSample::of(
        &MonteCarloSetup::default(),
        8,
        crate::product::RunId::new(),
        "Run 3",
        None,
    )
}

/// The copy of a corner that holds a Monte Carlo trial holds the same trial,
/// so changing its temperature solves that trial's circuit there.
#[test]
fn the_copy_of_a_corner_that_holds_a_trial_holds_it_too() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27, 125");
    let sample = trial_eight();
    add_trial_corner(&mut harness.cx(), sample.clone()).expect("the corner is added");
    let source = state(&harness).corners[0].clone();
    duplicate_corner(&mut harness.cx(), &source.id);

    let [_, copy] = state(&harness).corners.as_slice() else {
        panic!("one copy: {:?}", state(&harness).corners);
    };
    assert_eq!(copy.sample.as_ref(), Some(&sample));
    assert!(copy.name.starts_with(&source.name) && copy.name != source.name);
    undo(&mut harness);
    assert_eq!(state(&harness).corners, [source], "one step of Undo");
}

#[test]
fn the_sheet_reads_back_to_the_same_table() {
    let mut harness = seeded(&[("VCM", "0.45"), ("IB", "10u")]);
    let file = with_sectioned_file(&mut harness);
    for row in [
        AddRow::Temperature,
        AddRow::Supply("VCC".to_owned()),
        AddRow::Variable("VCM".to_owned()),
        AddRow::Variable("IB".to_owned()),
        AddRow::ModelFile(file.clone()),
    ] {
        add_row(&mut harness.cx(), row);
    }
    values(&mut harness, "Temperature", "-40, 27, 125");
    values(&mut harness, "VCC", "0.9 to 1.1 step 0.1");
    values(&mut harness, &file, "ss, tt + ff, ff");
    let ib = axis_named(&harness, "IB");
    switch_axes(&mut harness.cx(), &[ib], false);
    for name in ["slow_hot", "fast, cold"] {
        add_corner(&mut harness.cx());
        let open = harness
            .state
            .run_set
            .axes
            .open
            .take()
            .expect("its name opens");
        close_cell(
            &mut harness.cx(),
            OpenCell {
                text: name.to_owned(),
                ..open
            },
        )
        .expect("a free name");
    }
    let fast = corner_named(&harness, "fast, cold");
    let temperature = axis_named(&harness, "Temperature");
    type_into(
        &mut harness,
        Place::Corner {
            corner: fast.clone(),
            axis: temperature,
        },
        "",
    )
    .expect("an empty value sweeps the row");
    commit(
        &mut harness.cx(),
        RunSetAction::SetCornerEnabled {
            id: fast,
            enabled: false,
        },
    );

    let table = |state: &RunSetState| {
        let rows = state
            .dimensions
            .iter()
            .map(|dimension| {
                (
                    dimension.name.clone(),
                    dimension.target.clone(),
                    dimension.written().clone(),
                    dimension.enabled,
                )
            })
            .collect::<Vec<_>>();
        let corners = state
            .corners
            .iter()
            .map(|corner| {
                let values = state
                    .dimensions
                    .iter()
                    .map(|dimension| {
                        corner
                            .value_for(&dimension.id)
                            .map(|value| value.lexical.clone())
                    })
                    .collect::<Vec<_>>();
                (corner.name.clone(), corner.enabled, values)
            })
            .collect::<Vec<_>>();
        // Each point the run leaves out, by its name.
        let off = run_set::compose(state)
            .expect("the run set expands")
            .iter()
            .filter(|point| {
                state
                    .composition
                    .excluded_points
                    .contains(&point.space_key())
            })
            .map(RunSetPoint::label)
            .collect::<Vec<_>>();
        (rows, corners, state.composition.mode, off)
    };
    // One swept point and one of the corner that is on are cleared.
    let clear = run_set::compose(state(&harness)).expect("the run set expands");
    let clear: Vec<String> = [clear.first(), clear.last()]
        .into_iter()
        .flatten()
        .map(RunSetPoint::space_key)
        .collect();
    switch_points(&mut harness.cx(), &clear, false);
    let before = table(state(&harness));
    assert_eq!(before.3.len(), 2);
    let sheet = sheet_text(state(&harness));
    import_sheet(&mut harness.cx(), "corners.csv", &sheet).expect("the sheet reads");
    assert_eq!(table(state(&harness)), before, "the same table");
    assert_eq!(sheet_text(state(&harness)), sheet, "and the same sheet");

    // One step of Undo takes the import back.
    undo(&mut harness);
    assert_eq!(table(state(&harness)), before);

    // A sheet written before it said how the rows combine or which points
    // are cleared still reads.
    let earlier: String = sheet
        .lines()
        .filter(|line| !line.starts_with("Combination") && !line.starts_with("Point off"))
        .map(|line| format!("{line}\n"))
        .collect();
    import_sheet(&mut harness.cx(), "corners.csv", &earlier).expect("the sheet reads");
    let after = table(state(&harness));
    assert_eq!((&after.0, &after.1), (&before.0, &before.1));
    assert!(after.3.is_empty(), "every point runs");
}

/// Paired rows, a row that sweeps a parameter other than its part's value and
/// the copy of that row come back as they were; a corner that holds a trial is
/// left out of the sheet and named.
#[test]
fn the_sheet_and_a_copy_keep_the_parameter_a_row_sweeps() {
    use rspice_simulation_contract::run_set::{RunSetComposition, RunSetCompositionMode};
    use rspice_vocabulary::hierarchy_path::InstancePath;

    let mut harness = seeded(&[]);
    for component in &mut harness.model.schematic.document_mut_for_test().components {
        if component.name == "R1" {
            "tc1=1m".clone_into(&mut component.params);
        }
    }
    let part = InstancePath::parse("/R1").expect("a path");
    sweep_part(&mut harness.cx(), &part, "tc1", "R1 tc1", Some("0, 1m")).expect("it is swept");
    let row = axis_named(&harness, "R1 tc1");
    duplicate_axis(&mut harness.cx(), &row);
    let targets = |harness: &FeatureHarness<SimulateFeature>| {
        state(harness)
            .dimensions
            .iter()
            .map(|dimension| dimension.target.names_text())
            .collect::<Vec<_>>()
    };
    assert_eq!(targets(&harness), ["/R1:tc1", "/R1:tc1"]);
    commit(
        &mut harness.cx(),
        RunSetAction::SetComposition(RunSetComposition {
            mode: RunSetCompositionMode::Zipped,
            ..RunSetComposition::default()
        }),
    );
    assert_eq!(left_out(state(&harness)), None);
    add_trial_corner(&mut harness.cx(), trial_eight()).expect("the corner is added");

    let sheet = sheet_text(state(&harness));
    let said = left_out(state(&harness)).expect("the sheet cannot carry it");
    assert!(
        said.contains("Trial 8 of Run 3") && !sheet.contains("Trial 8"),
        "{said}"
    );
    commit(
        &mut harness.cx(),
        RunSetAction::SetComposition(RunSetComposition::default()),
    );
    import_sheet(&mut harness.cx(), "corners.csv", &sheet).expect("the sheet reads");
    assert_eq!(targets(&harness), ["/R1:tc1", "/R1:tc1"]);
    assert_eq!(
        state(&harness).composition.mode,
        RunSetCompositionMode::Zipped
    );
    assert_eq!(sheet_text(state(&harness)), sheet);
}

#[test]
fn a_sheet_line_that_does_not_read_is_named_and_nothing_lands() {
    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    let before = state(&harness).dimensions.clone();
    let sheet = "Row,Kind,Sets,Values,On\nTemperature,Temperature,,\"-40, 27\",yes\nVDD,Supplyy,VCC,0.9,yes\n";
    let reason =
        import_sheet(&mut harness.cx(), "bad.csv", sheet).expect_err("a kind that is not one");
    assert!(
        reason.contains("Line 3") && reason.contains("VDD"),
        "{reason}"
    );
    let offered = reason
        .split_once("; write ")
        .and_then(|(_, kinds)| kinds.strip_suffix('.'))
        .unwrap_or_else(|| panic!("the kinds are offered: {reason}"));
    let offered: Vec<&str> = offered
        .split(", ")
        .flat_map(|kinds| kinds.split(" or "))
        .collect();
    assert_eq!(offered.len(), RunSetDimensionKind::ALL.len(), "{reason}");
    assert!(
        offered.contains(&"Part") && offered.contains(&"Model sections"),
        "{reason}"
    );
    assert_eq!(state(&harness).dimensions, before, "nothing lands");

    let sheet = "Row,Kind,Sets,Values,On\nX,Variable,NOPE,1,yes\n";
    let reason = import_sheet(&mut harness.cx(), "bad.csv", sheet).expect_err("no such variable");
    assert!(reason.contains("Line 2"), "{reason}");
    assert!(!reason.contains("dimension-"), "no id: {reason}");
}

/// A box that would leave an analysis running nowhere is found once for each
/// change of the rows or of the points the analysis runs at, and none of them
/// expands the points again: a frame with nothing changed derives nothing.
#[test]
fn a_frame_with_nothing_changed_expands_and_checks_nothing_again() {
    use rspice_simulation_contract::analysis_run_at::AnalysisRunAt;
    use rspice_simulation_contract::cost_probe::{Derivation, count, reset};

    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    let keys = RunSetFrame::resolve(&harness.model)
        .points()
        .expect("the run set expands")
        .rows
        .iter()
        .map(|row| row.key.clone())
        .collect::<Vec<_>>();
    let choose = |harness: &mut FeatureHarness<SimulateFeature>, keys: &[String]| {
        let plan = harness
            .model
            .sim_setup
            .analysis_plan
            .as_mut()
            .expect("a plan");
        let id = plan.instances()[0].id();
        plan.set_enabled(id, true).expect("it switches on");
        plan.set_run_at(id, AnalysisRunAt::SelectedPoints(keys.to_vec()))
            .expect("it takes points");
    };
    choose(&mut harness, &keys[..1]);
    let row = axis_named(&harness, "Temperature");

    let mut memo = RunSetExpansionMemo::default();
    reset();
    let frame = RunSetFrame::resolve_with(&harness.model, &mut memo);
    assert!(
        frame.boxes.axes[&row].contains("every point"),
        "the row's box takes away all the points it runs at"
    );
    assert_eq!(frame.boxes.points.keys().collect::<Vec<_>>(), [&keys[0]]);
    let again = RunSetFrame::resolve_with(&harness.model, &mut memo);
    assert!(Arc::ptr_eq(&frame.boxes, &again.boxes));
    assert_eq!(
        (
            count(Derivation::SpaceExpansion),
            count(Derivation::RunSetValidation)
        ),
        (1, 1)
    );

    choose(&mut harness, &keys[..2]);
    let frame = RunSetFrame::resolve_with(&harness.model, &mut memo);
    assert!(frame.boxes.points.is_empty(), "one of two may be cleared");
    assert!(frame.boxes.axes.contains_key(&row));

    // The check reads the design too: what a row sets may be gone from it.
    let plan = harness.model.sim_setup.analysis_plan.as_mut();
    let plan = plan.expect("a plan");
    let id = plan.instances()[0].id();
    plan.set_run_at(id, AnalysisRunAt::AllPoints)
        .expect("it runs at every point");
    add_row(&mut harness.cx(), AddRow::Supply("VCC".to_owned()));
    assert_eq!(state(&harness).dimensions.len(), 2, "the row is added");
    let frame = RunSetFrame::resolve_with(&harness.model, &mut memo);
    assert!(frame.validation.is_ready(), "{:?}", frame.validation.errors);
    harness
        .model
        .schematic
        .document_mut_for_test()
        .components
        .retain(|part| part.name != "VCC");
    let frame = RunSetFrame::resolve_with(&harness.model, &mut memo);
    assert!(!frame.validation.is_ready(), "the source is gone");
}

/// Every point pressed off at once is one edit and one step of Undo.
#[test]
fn ten_thousand_points_are_every_one_listed_and_the_41st_can_be_cleared() {
    let mut harness = seeded(&[("VCM", "0.45")]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "1 to 100, 100 points");
    add_row(&mut harness.cx(), AddRow::Variable("VCM".to_owned()));
    values(&mut harness, "VCM", "1 to 100, 100 points");

    let frame = RunSetFrame::resolve(&harness.model);
    let table = frame.points().expect("the run set expands");
    assert_eq!(table.rows.len(), 10_000, "every point, no cap");
    let forty_first = table.rows[40].key.clone();
    assert_eq!(table.rows[40].number, 41);

    switch_points(&mut harness.cx(), std::slice::from_ref(&forty_first), false);
    let frame = RunSetFrame::resolve(&harness.model);
    assert_eq!(frame.points().expect("points").rows.len(), 10_000);
    assert_eq!(frame.points_on(), 9_999);
    assert!(
        state(&harness)
            .composition
            .excluded_points
            .contains(&forty_first)
    );

    let before = state(&harness).revision;
    let keys = frame.points().expect("points").rows[..9_999]
        .iter()
        .map(|row| row.key.clone())
        .collect::<Vec<_>>();
    switch_points(&mut harness.cx(), &keys, false);
    assert_eq!(state(&harness).revision, before + 1, "one edit");
    assert_eq!(RunSetFrame::resolve(&harness.model).points_on(), 1);
    undo(&mut harness);
    assert_eq!(RunSetFrame::resolve(&harness.model).points_on(), 9_999);
}

/// Every word a frame of the page painted.
fn painted_words(harness: &mut FeatureHarness<SimulateFeature>) -> Vec<String> {
    fn walk(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, words)),
            _ => {}
        }
    }
    use crate::workbench::surfaces::verify::raster::{page_input, page_pass};
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let mut output = None;
    for _ in 0..2 {
        output = Some(
            page_pass(&ctx, page_input(Vec::new()), |ui| {
                show(ui, &mut harness.cx())
            })
            .0,
        );
    }
    let mut words = Vec::new();
    for clipped in &output.expect("two frames").shapes {
        walk(&clipped.shape, &mut words);
    }
    words
}

/// A corner holding a Monte Carlo trial is judged against the design its
/// run ran. Added on that design, it is chosen and states its trial with no
/// warning; once the circuit differs from the run's, the corner is still
/// kept, and its facts say it may not reproduce the trial.
#[test]
fn a_trial_corner_warns_once_the_circuit_differs_from_its_runs() {
    use rspice_simulation_contract::run_set::{MonteCarloSample, MonteCarloSetup};

    let mut harness = seeded(&[]);
    add_row(&mut harness.cx(), AddRow::Temperature);
    values(&mut harness, "Temperature", "27, 125");
    let now = trial_design_of(&harness.model);
    let design = harness
        .model
        .plan_inspect_design_projection()
        .ok()
        .and_then(|projection| projection.content_digest())
        .expect("the divider is digested");
    assert_eq!(now, None, "no corner holds a trial yet");
    let sample = MonteCarloSample::of(
        &MonteCarloSetup::default(),
        8,
        crate::product::RunId::new(),
        "Run 3",
        Some(design),
    );
    add_trial_corner(&mut harness.cx(), sample).expect("the corner is added");
    assert_eq!(trial_design_of(&harness.model), Some(design));

    let warning = "The circuit has changed since Run 3, so this corner may not reproduce trial 8.";
    let words = painted_words(&mut harness);
    let of = format!("8 of {}", MonteCarloSetup::default().last_trial());
    for said in ["Monte Carlo run", "Run 3", "Trial", of.as_str()] {
        assert!(words.iter().any(|word| word == said), "{said}: {words:?}");
    }
    assert!(!words.iter().any(|word| word == warning));

    let held = harness
        .model
        .sim_setup
        .run_set
        .corners
        .last_mut()
        .and_then(|corner| corner.sample.as_mut())
        .expect("the corner holds the trial");
    held.design = Some(crate::product::ContentDigest::from_bytes([7; 32]));
    let words = painted_words(&mut harness);
    assert!(words.iter().any(|word| word == warning), "{words:?}");
}

/// A new row starts at what the test runs today: its own temperature, which
/// makes one point the nominal one, and the level the design sets a source
/// to, a supply's with 10 % either side.
#[test]
fn a_new_row_starts_at_the_tests_temperature_and_the_sources_own_level() {
    let starts = |harness: &mut FeatureHarness<SimulateFeature>, row: AddRow| {
        add_row(&mut harness.cx(), row);
        let values = state(harness)
            .dimensions
            .last()
            .expect("the row")
            .values()
            .iter()
            .map(|value| value.lexical.clone())
            .collect::<Vec<_>>();
        undo(harness);
        values
    };
    let mut harness = seeded(&[("VDD", "3.3"), ("SWING", "2*VDD")]);
    assert_eq!(
        starts(&mut harness, AddRow::Temperature),
        ["-40", "27", "125"]
    );
    harness
        .model
        .sim_setup
        .set_reference_pvt(85.0)
        .expect("a temperature");
    assert_eq!(
        starts(&mut harness, AddRow::Temperature),
        ["-40", "85", "125"]
    );
    harness
        .model
        .sim_setup
        .set_reference_pvt(125.0)
        .expect("a temperature");
    assert_eq!(starts(&mut harness, AddRow::Temperature), ["-40", "125"]);

    let supply = || AddRow::Supply("VCC".to_owned());
    let source = || AddRow::Source("VCC".to_owned());
    let set = |harness: &mut FeatureHarness<SimulateFeature>, level: &str| {
        harness
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|part| part.name == "VCC")
            .expect("the divider's supply")
            .value = level.to_owned();
    };
    assert_eq!(starts(&mut harness, supply()), ["4.5", "5", "5.5"]);
    assert_eq!(starts(&mut harness, source()), ["5"]);
    // A level the design works out is the number it stands for.
    set(&mut harness, "{SWING/2}");
    assert_eq!(starts(&mut harness, supply()), ["2.97", "3.3", "3.63"]);
    assert_eq!(starts(&mut harness, source()), ["3.3"]);
    // One that is no number leaves the row's fixed first values.
    set(&mut harness, "{unknown}");
    assert_eq!(starts(&mut harness, supply()), ["0.9", "1.0", "1.1"]);
}

/// A supply drawn as an AC source holds its DC level beside its AC
/// magnitude, and the level is what a Supply row scales.
#[test]
fn a_supply_drawn_as_an_ac_source_is_scaled_from_its_dc_level() {
    let host = crate::simulation::controller::test_execution::pvt::divider();
    assert_eq!(SupplyLevels::of(&host.model).volts("VDD"), Some(1.8));
}

/// One text is one number in a variable, a sweep, a corner's voltage, a
/// setting of the simulator and an analysis's field, with the reader's own
/// decimal mark in each; and each refuses alike what can be read in two ways.
#[test]
fn one_text_is_one_number_in_every_field() {
    use super::super::analysis_form::read_typed_quantity;
    use super::super::{page_solver, page_variables};
    use crate::quantity::{StatedUnit, UiNumberLocale};

    /// What each field holds of `typed`, or why it refuses it.
    fn read(comma: bool, typed: &str) -> Vec<Result<String, String>> {
        let mut harness = seeded(&[("RL", "1")]);
        harness.wb.number_locale = UiNumberLocale {
            decimal_separator: comma.then_some(','),
        };
        let locale = harness.wb.number_locale;
        let plan = page_variables::plan_id(&harness.model).expect("a stable plan");
        let own = |harness: &FeatureHarness<SimulateFeature>| {
            page_variables::listed_variables(&harness.model, plan)[0].clone()
        };
        let id = own(&harness).id;
        let set = page_variables::set_value(&mut harness.cx(), id, typed)
            .map(|()| own(&harness).expression);
        add_row(&mut harness.cx(), AddRow::Variable("RL".to_owned()));
        let axis = axis_named(&harness, "RL");
        let swept = paste_values(&mut harness, axis, typed)
            .map(|()| state(&harness).dimensions[0].values()[0].lexical.clone());
        let shunt = page_solver::commit_field(&mut harness.cx(), page_solver::Field::Rshunt, typed)
            .map(|_| {
                harness
                    .model
                    .sim_setup
                    .options
                    .rshunt
                    .unwrap_or_default()
                    .to_string()
            });
        let analysis = read_typed_quantity(
            typed,
            StatedUnit::of("\u{3a9}"),
            harness.model.preferences.quantity_presentation_policy(),
            locale,
        )
        .map(|read| read.unwrap_or_else(|| typed.to_owned()));
        vec![set, swept, shunt, analysis]
    }
    for (comma, typed, held, number) in [
        (false, "10 k", "10k", "10000"),
        (false, "3.3k", "3.3k", "3300"),
        (false, "4k7", "4.7k", "4700"),
        (false, "2 M", "2Meg", "2000000"),
        (true, "3,3k", "3.3k", "3300"),
        (true, "3.3k", "3.3k", "3300"),
    ] {
        let [set, swept, shunt, analysis] = &read(comma, typed)[..] else {
            unreachable!("four fields");
        };
        // A sweep's cell is a list, where a comma stands between values
        // whatever the decimal mark is.
        let first = if typed == "3,3k" { "3" } else { held };
        assert_eq!(set.as_deref(), Ok(held), "a variable: {typed}");
        assert_eq!(swept.as_deref(), Ok(first), "a sweep: {typed}");
        assert_eq!(shunt.as_deref(), Ok(number), "a setting: {typed}");
        assert_eq!(analysis.as_deref(), Ok(held), "an analysis: {typed}");
    }
    for refused in read(false, "3,3k").into_iter().enumerate() {
        match refused {
            (1, read) => assert_eq!(read, Ok("3".to_owned())),
            (_, read) => assert_eq!(read, Err("Decimals take a point: 3.3k.".to_owned())),
        }
    }
}
