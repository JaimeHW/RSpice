//! The Variables page through the real store: cells edited in place, the new
//! row, Resolved, Sweep, and each edit as one step of Undo.

use super::*;
use crate::ui::widgets::table::Selection;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;
use rspice_ui_kit::raster::HeadlessContext as _;

/// A session whose plan owns `variables`, each a number with no label, added
/// through the store.
fn seeded(variables: &[(&str, &str)]) -> (FeatureHarness<SimulateFeature>, SimulationPlanId) {
    let mut harness = SimulateTestHost::harness();
    let plan_id = plan_id(&harness.model).expect("the test instance owns a stable plan");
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
    (harness, plan_id)
}

fn names(harness: &FeatureHarness<SimulateFeature>, plan_id: SimulationPlanId) -> Vec<String> {
    variables(&harness.model, plan_id)
        .iter()
        .map(|variable| variable.name.clone())
        .collect()
}

/// The variable `name` as its row reads it: the test's own, else the shared
/// one.
fn stored<'a>(harness: &'a FeatureHarness<SimulateFeature>, name: &str) -> &'a DesignVariable {
    let plan_id = plan_id(&harness.model).expect("a stable plan");
    variables(&harness.model, plan_id)
        .iter()
        .chain(&harness.model.sim_setup.shared_variables)
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("the test reads no variable {name}"))
}

/// Share `variables` with every test, each a number with no label, as one
/// step of the tests list.
fn share(harness: &mut FeatureHarness<SimulateFeature>, variables: &[(&str, &str)]) {
    let made = variables
        .iter()
        .map(|(name, value)| {
            DesignVariable::new(
                *name,
                *value,
                DesignVariableQuantity::Dimensionless,
                "",
                None,
                false,
            )
            .expect("a valid variable")
        })
        .collect::<Vec<_>>();
    harness
        .model
        .edit_shared_variables("adding the shared variables", |shared| {
            shared.extend(made);
            Ok(())
        })
        .expect("the project shares them");
}

fn shared(harness: &FeatureHarness<SimulateFeature>) -> Vec<(String, String, bool)> {
    harness
        .model
        .sim_setup
        .shared_variables
        .iter()
        .map(|variable| {
            (
                variable.name.clone(),
                variable.expression.clone(),
                variable.tunable,
            )
        })
        .collect()
}

/// Open `col` of `name` as a click does, type `text` over it and close it as
/// Enter does.
fn type_into(
    harness: &mut FeatureHarness<SimulateFeature>,
    name: &str,
    col: Col,
    text: &str,
) -> Result<(), String> {
    let plan_id = plan_id(&harness.model).expect("a stable plan");
    let id = stored(harness, name).id;
    let mut cx = harness.cx();
    open_cell(&mut cx, Row::Stored(id), col);
    let mut cell = cx.state.variables.open.take().expect("the cell opens");
    cell.text = text.to_owned();
    close_cell(&mut cx, plan_id, cell)
}

/// Type `text` into the new row's open cell and close it as Enter does.
fn type_into_new_row(
    harness: &mut FeatureHarness<SimulateFeature>,
    text: &str,
) -> Result<(), String> {
    let plan_id = plan_id(&harness.model).expect("a stable plan");
    let mut cx = harness.cx();
    let mut cell = cx.state.variables.open.take().expect("a cell is open");
    assert_eq!(cell.row, Row::New, "the open cell is on the new row");
    cell.text = text.to_owned();
    close_cell(&mut cx, plan_id, cell)
}

fn open_at(harness: &FeatureHarness<SimulateFeature>) -> Option<(Row, Col)> {
    harness
        .state
        .variables
        .open
        .as_ref()
        .map(|cell| (cell.row, cell.col))
}

fn refused(harness: &FeatureHarness<SimulateFeature>) -> Option<(String, String)> {
    harness
        .state
        .variables
        .refused
        .as_ref()
        .map(|refused| (refused.text.clone(), refused.reason.clone()))
}

#[test]
fn a_cell_edit_lands_as_one_step_of_undo() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);

    type_into(&mut harness, "W1", Col::Name, "W3").expect("a free name");
    assert_eq!(names(&harness, plan_id), ["W3"]);
    type_into(&mut harness, "W3", Col::Value, "8u").expect("a value that reads");
    type_into(&mut harness, "W3", Col::Description, "Input pair width").expect("words");
    assert_eq!(stored(&harness, "W3").expression, "8u");
    assert_eq!(stored(&harness, "W3").description, "Input pair width");

    harness.model.undo_simulation_setup();
    assert_eq!(stored(&harness, "W3").description, "");
    harness.model.undo_simulation_setup();
    assert_eq!(stored(&harness, "W3").expression, "4u");
    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1"]);
    harness.model.redo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W3"]);
}

#[test]
fn a_name_that_is_taken_or_not_an_identifier_is_refused_on_its_cell() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "8u")]);

    let taken = type_into(&mut harness, "W2", Col::Name, "w1").expect_err("w1 is W1's name");
    assert_eq!(taken, "w1 is taken by another variable.");
    assert_eq!(refused(&harness), Some(("w1".to_owned(), taken)));

    let malformed = type_into(&mut harness, "W2", Col::Name, "2x").expect_err("not an identifier");
    assert!(
        malformed.contains("must begin with"),
        "the reason says what a name is: {malformed}"
    );
    assert!(
        !malformed.contains("design_variables[") && !malformed.contains("plan"),
        "the reason names no record path: {malformed}"
    );
    assert_eq!(
        names(&harness, plan_id),
        ["W1", "W2"],
        "the plan is unchanged"
    );

    // The refused text is what the cell opens on again, and Escape lets it go.
    let id = stored(&harness, "W2").id;
    let mut cx = harness.cx();
    open_cell(&mut cx, Row::Stored(id), Col::Name);
    let cell = cx.state.variables.open.take().expect("the cell opens");
    assert_eq!(cell.text, "2x");
    cancel_cell(&mut cx, &cell);
    assert_eq!(refused(&harness), None);
}

#[test]
fn a_value_that_does_not_read_is_refused_and_keeps_its_text() {
    let (mut harness, _) = seeded(&[("W1", "4u")]);

    let reason = type_into(&mut harness, "W1", Col::Value, "2*(").expect_err("does not read");
    assert!(
        reason.starts_with("The value 2*( does not read"),
        "{reason}"
    );
    assert_eq!(stored(&harness, "W1").expression, "4u");
    assert_eq!(refused(&harness), Some(("2*(".to_owned(), reason)));

    let empty = type_into(&mut harness, "W1", Col::Value, "  ").expect_err("no value");
    assert_eq!(empty, "W1 needs a value.");

    // A value that names a variable not yet declared is stored: Resolved
    // says what it lacks.
    type_into(&mut harness, "W1", Col::Value, "VDD/2").expect("an expression");
    assert_eq!(stored(&harness, "W1").expression, "VDD/2");
    assert_eq!(refused(&harness), None, "the cell's refusal goes with it");
}

#[test]
fn a_value_written_with_a_unit_labels_the_variable() {
    let (mut harness, _) = seeded(&[("VDD", "1")]);

    type_into(&mut harness, "VDD", Col::Value, "1.8 V").expect("a voltage");
    assert_eq!(
        stored(&harness, "VDD").quantity,
        DesignVariableQuantity::Voltage
    );
    type_into(&mut harness, "VDD", Col::Value, "3.3").expect("a number");
    assert_eq!(
        stored(&harness, "VDD").quantity,
        DesignVariableQuantity::Voltage,
        "a number written without a unit keeps the label"
    );
}

#[test]
fn a_range_typed_one_end_at_a_time_lands_with_both_ends() {
    let (mut harness, _) = seeded(&[("W1", "4u")]);

    type_into(&mut harness, "W1", Col::Min, "1u").expect("one end is held");
    assert_eq!(stored(&harness, "W1").allowed_range, None);
    assert_eq!(
        harness.state.variables.open.as_ref().map(|cell| cell.col),
        Some(Col::Max),
        "the other end opens"
    );
    let waiting = super::super::drafts::commit_open_drafts(&mut harness.cx())
        .expect_err("half a range is not a range");
    assert!(waiting.contains("needs its maximum"), "{waiting}");

    type_into(&mut harness, "W1", Col::Max, "20u").expect("both ends");
    assert_eq!(
        stored(&harness, "W1").allowed_range,
        Some(DesignVariableRange {
            minimum: "1u".to_owned(),
            maximum: "20u".to_owned(),
        })
    );

    let outside = type_into(&mut harness, "W1", Col::Max, "2u").expect_err("4u is above 2u");
    assert!(outside.contains("outside its range"), "{outside}");

    type_into(&mut harness, "W1", Col::Max, "").expect("an empty end unbounds");
    assert_eq!(stored(&harness, "W1").allowed_range, None);
}

#[test]
fn deleting_a_row_selects_the_next_and_undo_brings_it_back() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "8u")]);
    harness.state.selected_design_variable = Some("W1".to_owned());
    let id = stored(&harness, "W1").id;

    delete(&mut harness.cx(), plan_id, &[id]);
    assert_eq!(names(&harness, plan_id), ["W2"]);
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("W2")
    );

    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1", "W2"]);
}

#[test]
fn space_on_a_selected_row_marks_every_selected_row_tunable_as_one_step_of_undo() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "8u"), ("W3", "1u")]);
    let page = &mut harness.state.variables;
    assert!(page.view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    // W1 and W3 selected, W1 the lead, as a click then Ctrl+click leave them.
    page.table.select(0, None);
    page.table.others.push(Selection {
        row: 2,
        key: None,
        column: None,
    });
    let marks = |harness: &FeatureHarness<SimulateFeature>| {
        variables(&harness.model, plan_id)
            .iter()
            .map(|variable| variable.tunable)
            .collect::<Vec<_>>()
    };

    // Space on the lead, or a press on a selected row's box, or the row
    // menu's Tunable there, reaches every selected row.
    let reached = together(&page.table, &page.view, 0);
    assert_eq!(reached.len(), 2);
    set_tunable(&mut harness.cx(), plan_id, &reached, true);
    assert_eq!(marks(&harness), [true, false, true]);

    // A box on a row outside the selection flips that row alone.
    let page = &harness.state.variables;
    let reached = together(&page.table, &page.view, 1);
    set_tunable(&mut harness.cx(), plan_id, &reached, true);
    assert_eq!(marks(&harness), [true, true, true]);

    harness.model.undo_simulation_setup();
    assert_eq!(marks(&harness), [true, false, true]);
    harness.model.undo_simulation_setup();
    assert_eq!(
        marks(&harness),
        [false, false, false],
        "the selection's change is one step back"
    );
}

#[test]
fn delete_removes_every_selected_row_as_one_step_of_undo() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "8u"), ("W3", "1u")]);
    harness.state.selected_design_variable = Some("W1".to_owned());
    let ids = [stored(&harness, "W1").id, stored(&harness, "W2").id];

    delete(&mut harness.cx(), plan_id, &ids);
    assert_eq!(names(&harness, plan_id), ["W3"]);
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("W3")
    );

    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1", "W2", "W3"]);
}

#[test]
fn a_reading_between_its_bounds_is_placed_and_toned_by_how_near_it_is() {
    let range = |minimum: &str, maximum: &str| DesignVariableRange {
        minimum: minimum.to_owned(),
        maximum: maximum.to_owned(),
    };
    let quantity = DesignVariableQuantity::Dimensionless;
    let place = |value: f64, minimum: &str, maximum: &str| {
        place_in_range(value, &range(minimum, maximum), quantity)
    };
    assert_eq!(place(5.0, "0", "10"), Some((0.5, Tone::Neutral)));
    assert_eq!(
        place(9.6, "0", "10").map(|(_, tone)| tone),
        Some(Tone::Caution)
    );
    assert_eq!(
        place(0.4, "0", "10").map(|(_, tone)| tone),
        Some(Tone::Caution)
    );
    assert_eq!(place(12.0, "0", "10"), Some((1.0, Tone::Error)));
    assert_eq!(place(-1.0, "0", "10"), Some((0.0, Tone::Error)));
    assert_eq!(place(2.0, "2", "2"), Some((0.5, Tone::Caution)));
}

#[test]
fn duplicating_a_row_selects_the_copy() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);
    let id = stored(&harness, "W1").id;

    duplicate(&mut harness.cx(), plan_id, id);
    assert_eq!(names(&harness, plan_id), ["W1", "W1_copy"]);
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("W1_copy")
    );
}

#[test]
fn the_open_cell_commits_before_the_page_changes_and_a_refused_one_holds_it() {
    let (mut harness, _) = seeded(&[("W1", "4u")]);
    let id = stored(&harness, "W1").id;

    let mut cx = harness.cx();
    open_cell(&mut cx, Row::Stored(id), Col::Value);
    cx.state.variables.open.as_mut().expect("open").text = "6u".to_owned();
    super::super::drafts::commit_open_drafts(&mut cx).expect("a value that reads commits");
    assert_eq!(stored(&harness, "W1").expression, "6u");

    let mut cx = harness.cx();
    open_cell(&mut cx, Row::Stored(id), Col::Value);
    cx.state.variables.open.as_mut().expect("open").text = "2*(".to_owned();
    let error = super::super::drafts::commit_open_drafts(&mut cx).expect_err("does not read");
    assert!(
        error.starts_with("The value of W1 was not set: "),
        "{error}"
    );
    assert_eq!(stored(&harness, "W1").expression, "6u");
    assert_eq!(
        refused(&harness).map(|(text, _)| text).as_deref(),
        Some("2*(")
    );
}

#[test]
fn resolved_follows_the_variable_it_names_and_rows_are_made_only_on_change() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "2*W1"), ("A", "B"), ("B", "A")]);
    let resolved = |view: &View, row: usize| view.rows[row][Col::Resolved.index()].text.clone();

    let mut view = View::default();
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert_eq!(resolved(&view, 1), "8.000 \u{b5}");
    assert_eq!(resolved(&view, 2), "A and B name each other");

    // Nothing changed, so nothing is made again.
    let revision = view.revision;
    assert!(!view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert_eq!(view.revision, revision);

    type_into(&mut harness, "W1", Col::Value, "5u").expect("a value that reads");
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert_eq!(resolved(&view, 1), "10.00 \u{b5}", "W2 moves with W1");

    type_into(&mut harness, "W1", Col::Value, "VDD/2").expect("an expression");
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert_eq!(resolved(&view, 0), "VDD is not defined");
}

#[test]
fn a_value_its_bounds_exclude_states_the_value_in_the_readers_digits_then_the_bounds() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "2*W1")]);
    type_into(&mut harness, "W2", Col::Min, "1u").expect("one end is held");
    type_into(&mut harness, "W2", Col::Max, "6u").expect("both ends");
    let resolved = |view: &View| view.rows[1][Col::Resolved.index()].text.clone();

    let mut view = View::default();
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert_eq!(resolved(&view), "8.000 \u{b5} is outside 1u \u{2026} 6u");
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        6,
        Uses::default()
    ));
    assert_eq!(resolved(&view), "8.00000 \u{b5} is outside 1u \u{2026} 6u");
}

#[test]
fn a_variable_added_in_place_is_one_step_of_undo() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);

    begin_add(&mut harness.cx(), plan_id, false);
    assert_eq!(open_at(&harness), Some((Row::New, Col::Name)));
    type_into_new_row(&mut harness, "RL").expect("a free name");
    assert_eq!(
        names(&harness, plan_id),
        ["W1"],
        "a name alone is no variable"
    );
    assert_eq!(open_at(&harness), Some((Row::New, Col::Value)));
    type_into_new_row(&mut harness, "10 kohm").expect("a value");

    assert_eq!(names(&harness, plan_id), ["W1", "RL"]);
    assert_eq!(
        stored(&harness, "RL").quantity,
        DesignVariableQuantity::Resistance
    );
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("RL")
    );
    assert!(harness.state.variables.adding.is_none());
    assert!(
        harness.state.simulation_workflow.is_none(),
        "no dialog opens on the way"
    );

    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1"]);
    harness.model.redo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1", "RL"]);
}

#[test]
fn the_new_rows_name_is_refused_on_its_cell_and_escape_lets_the_row_go() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);

    begin_add(&mut harness.cx(), plan_id, false);
    let taken = type_into_new_row(&mut harness, "w1").expect_err("W1 holds it");
    assert_eq!(taken, "w1 is taken by another variable.");
    assert_eq!(refused(&harness), Some(("w1".to_owned(), taken)));

    let mut cx = harness.cx();
    open_cell(&mut cx, Row::New, Col::Name);
    let reopened = cx.state.variables.open.clone().expect("the cell opens");
    assert_eq!(reopened.text, "w1", "the cell opens on what was refused");
    let malformed = type_into_new_row(&mut harness, "9x").expect_err("not an identifier");
    assert!(malformed.contains("must begin with"), "{malformed}");
    assert_eq!(names(&harness, plan_id), ["W1"]);

    let mut cx = harness.cx();
    open_cell(&mut cx, Row::New, Col::Name);
    let cell = cx.state.variables.open.take().expect("the cell opens");
    cancel_cell(&mut cx, &cell);
    assert!(harness.state.variables.adding.is_none(), "the row goes");
    assert_eq!(refused(&harness), None);
}

/// The shared variables are listed first under their own head, the test's
/// own under another; a shared name the test sets itself is one row, its
/// shared value struck through before the test's own.
#[test]
fn shared_rows_stand_first_and_a_value_the_test_sets_strikes_the_shared_one() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("VDD", "1.05")]);
    let mut view = View::default();
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    assert!(
        view.groups(None).is_empty(),
        "no heads while nothing is shared"
    );

    share(&mut harness, &[("VDD", "1.0"), ("VCM", "VDD/2")]);
    let shared_list = harness.model.sim_setup.shared_variables.clone();
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &shared_list,
        4,
        Uses::default()
    ));
    let listed = view
        .variables()
        .iter()
        .map(|variable| (variable.name.as_str(), variable.expression.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(listed, [("VDD", "1.05"), ("VCM", "VDD/2"), ("W1", "4u")]);
    let heads = view
        .groups(None)
        .iter()
        .map(|group| (group.label.clone(), group.first_row))
        .collect::<Vec<_>>();
    assert_eq!(
        heads,
        [
            ("Shared by every test".to_owned(), 0),
            ("This test".to_owned(), 2)
        ]
    );
    assert_eq!(view.rows[0][Col::Value.index()].text, "1.0  1.05");
    assert_eq!(
        view.rows[1][Col::Resolved.index()].text,
        "0.5250",
        "VCM reads the value this test sets"
    );
}

#[test]
fn a_shared_variable_added_in_place_is_one_step_of_undo_for_every_test() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);
    share(&mut harness, &[("VDD", "1.8")]);

    begin_add(&mut harness.cx(), plan_id, true);
    let taken = type_into_new_row(&mut harness, "vdd").expect_err("VDD holds it");
    assert_eq!(taken, "vdd is taken by another shared variable.");
    open_cell(&mut harness.cx(), Row::New, Col::Name);
    type_into_new_row(&mut harness, "VCM").expect("a free name");
    type_into_new_row(&mut harness, "VDD/2").expect("a value");

    assert_eq!(
        shared(&harness),
        [
            ("VDD".to_owned(), "1.8".to_owned(), false),
            ("VCM".to_owned(), "VDD/2".to_owned(), false)
        ]
    );
    assert_eq!(names(&harness, plan_id), ["W1"], "the test's own stay");
    harness.model.undo_simulation_setup();
    assert_eq!(shared(&harness).len(), 1);
    harness.model.redo_simulation_setup();
    assert_eq!(shared(&harness).len(), 2);
}

/// A shared row's value, tunable mark and the row itself change for every
/// test, each one step of Undo; on a row the test sets itself they change
/// the test's own value alone.
#[test]
fn a_shared_row_is_edited_marked_and_deleted_for_every_test_as_single_steps() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("VCM", "0.6")]);
    share(&mut harness, &[("VDD", "1.8"), ("VCM", "0.9")]);

    type_into(&mut harness, "VDD", Col::Value, "1.2").expect("a value that reads");
    assert_eq!(shared(&harness)[0].1, "1.2");
    type_into(&mut harness, "VCM", Col::Value, "0.7").expect("a value that reads");
    assert_eq!(shared(&harness)[1].1, "0.9", "the shared value stays");
    assert_eq!(stored(&harness, "VCM").expression, "0.7");
    harness.model.undo_simulation_setup();
    harness.model.undo_simulation_setup();
    assert_eq!(shared(&harness)[0].1, "1.8");

    let vdd = stored(&harness, "VDD").id;
    let w1 = stored(&harness, "W1").id;
    set_tunable(&mut harness.cx(), plan_id, &[vdd, w1], true);
    assert!(shared(&harness)[0].2);
    assert!(stored(&harness, "W1").tunable);
    harness.model.undo_simulation_setup();
    assert!(!shared(&harness)[0].2, "one Undo clears both marks");
    assert!(!stored(&harness, "W1").tunable);

    delete(&mut harness.cx(), plan_id, &[vdd]);
    assert_eq!(shared(&harness).len(), 1);
    harness.model.undo_simulation_setup();
    assert_eq!(
        shared(&harness)[0].0,
        "VDD",
        "Undo brings it back for every test"
    );

    let own_vcm = stored(&harness, "VCM").id;
    delete(&mut harness.cx(), plan_id, &[own_vcm]);
    assert_eq!(names(&harness, plan_id), ["W1"]);
    assert_eq!(
        stored(&harness, "VCM").expression,
        "0.9",
        "the test reads the shared value again"
    );
}

#[test]
fn a_new_row_with_nothing_typed_goes_and_one_with_no_value_is_refused() {
    let (mut harness, plan_id) = seeded(&[]);

    begin_add(&mut harness.cx(), plan_id, false);
    type_into_new_row(&mut harness, "").expect("nothing typed");
    assert!(harness.state.variables.adding.is_none());

    begin_add(&mut harness.cx(), plan_id, false);
    type_into_new_row(&mut harness, "RL").expect("a free name");
    let waiting = super::super::drafts::commit_open_drafts(&mut harness.cx())
        .expect_err("a name with no value is not a variable");
    assert_eq!(waiting, "RL needs a value before it is added.");
    let empty = type_into_new_row(&mut harness, " ").expect_err("no value");
    assert_eq!(empty, "RL needs a value.");
    assert!(names(&harness, plan_id).is_empty());
}

#[test]
fn sweep_puts_the_variable_on_an_axis_and_opens_corners_and_sweeps_on_it() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "2*W1")]);
    let axes = harness.model.sim_setup.run_set.dimensions.len();
    let id = stored(&harness, "W1").id;

    sweep_variable(&mut harness.cx(), plan_id, id);
    let axis = harness
        .model
        .sim_setup
        .run_set
        .dimensions
        .last()
        .expect("an axis")
        .clone();
    assert_eq!(harness.model.sim_setup.run_set.dimensions.len(), axes + 1);
    assert_eq!(
        axis.target,
        AxisTarget::Variable {
            name: Some("W1".to_owned())
        }
    );
    assert_eq!(axis.name, "W1");
    assert_eq!(axis.values_text(), "4u", "the axis starts from the value");
    assert_eq!(harness.state.simulation_page, SimulationPage::RunSet);
    assert_eq!(
        harness.state.selected_run_set_dimension.as_deref(),
        Some(axis.id.as_str()),
        "the page opens on the axis"
    );

    // Swept again, the axis it has opens rather than a second one.
    harness.state.simulation_page = SimulationPage::Variables;
    sweep_variable(&mut harness.cx(), plan_id, id);
    assert_eq!(harness.model.sim_setup.run_set.dimensions.len(), axes + 1);
    assert_eq!(harness.state.simulation_page, SimulationPage::RunSet);

    // A value that names another variable starts from what it resolves to.
    let named = stored(&harness, "W2").id;
    sweep_variable(&mut harness.cx(), plan_id, named);
    let resolved = harness
        .model
        .sim_setup
        .run_set
        .dimensions
        .last()
        .expect("an axis")
        .values_text();
    assert_eq!(resolved, format!("{}", 8e-6));

    harness.model.undo_simulation_setup();
    harness.model.undo_simulation_setup();
    assert_eq!(
        harness.model.sim_setup.run_set.dimensions.len(),
        axes,
        "each axis is one step of Undo"
    );
}

/// A design whose root draws a resistor of value `{RLOAD}` and one of `{W1*2}`.
fn using_rload(harness: &mut FeatureHarness<SimulateFeature>) -> Option<Arc<DesignParameterUses>> {
    use crate::state::{Component, ComponentType, Point};
    let components = &mut harness.model.schematic.document_mut_for_test().components;
    for (id, name, value) in [(901, "R3", "{RLOAD}"), (902, "R4", "{W1*2}")] {
        components.push(
            Component::new(id, ComponentType::Resistor, Point::origin())
                .with_name_value(name, value),
        );
    }
    design_parameter_uses(
        &harness.model.library_manager,
        &harness.model.workspace,
        harness.model.sim_setup.design(),
        &harness.model.schematic,
        &harness.model.test_stimuli(),
    )
}

/// A new name typed in the table is taken by every place of the test that
/// reads the variable, and a name that is taken changes none.
#[test]
fn a_name_typed_for_a_variable_reaches_what_reads_it() {
    let (mut harness, _) = seeded(&[("W1", "4u"), ("W2", "2*W1"), ("W3", "W1+W2")]);
    type_into(&mut harness, "W1", Col::Name, "Wn").expect("a free name");
    assert_eq!(stored(&harness, "W2").expression, "2*Wn");
    assert_eq!(stored(&harness, "W3").expression, "Wn+W2");

    let taken = type_into(&mut harness, "Wn", Col::Name, "w2").expect_err("W2 has it");
    assert_eq!(taken, "w2 is taken by another variable.");
    assert_eq!(stored(&harness, "W3").expression, "Wn+W2");

    harness.model.undo_simulation_setup();
    assert_eq!(stored(&harness, "W1").expression, "4u");
    assert_eq!(
        stored(&harness, "W3").expression,
        "W1+W2",
        "one step of Undo"
    );
}

/// What the design alone reads.
fn drawn(design: Option<Arc<DesignParameterUses>>) -> Uses {
    Uses {
        design,
        ..Uses::default()
    }
}

#[test]
fn a_name_the_design_uses_and_the_test_does_not_define_waits_as_a_row_for_its_value() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);
    let uses = using_rload(&mut harness);
    assert!(uses.is_some(), "the test's design resolves");
    let page = &mut harness.state.variables;
    assert!(page.view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        drawn(uses)
    ));
    assert_eq!(page.view.row_at(1), Row::Awaiting(0));
    let cells = &page.view.rows[1];
    assert_eq!(cells[Col::Name.index()].text, "RLOAD");
    assert_eq!(cells[Col::Value.index()].text, "");
    assert_eq!(cells[Col::Resolved.index()].text, AWAITING);
    assert_eq!(
        names(&harness, plan_id),
        ["W1"],
        "it is not stored until it has a value"
    );

    let mut cx = harness.cx();
    open_cell(&mut cx, Row::Awaiting(0), Col::Value);
    let mut cell = cx.state.variables.open.take().expect("its value opens");
    cell.text = "10k".to_owned();
    close_cell(&mut cx, plan_id, cell).expect("a value that reads");
    assert_eq!(names(&harness, plan_id), ["W1", "RLOAD"]);
    assert_eq!(stored(&harness, "RLOAD").expression, "10k");
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("RLOAD")
    );

    let uses = design_parameter_uses(
        &harness.model.library_manager,
        &harness.model.workspace,
        harness.model.sim_setup.design(),
        &harness.model.schematic,
        &harness.model.test_stimuli(),
    );
    let view = &mut harness.state.variables.view;
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        drawn(uses)
    ));
    assert!(view.awaiting.is_empty(), "a defined name waits no more");

    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1"], "one step of Undo");
}

#[test]
fn uses_counts_the_places_the_design_reads_each_name_and_lists_them() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "8u")]);
    let uses = using_rload(&mut harness);
    let listed = uses
        .as_deref()
        .map(|uses| uses_hint(uses.places("W1"), &[]));
    let view = &mut harness.state.variables.view;
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        drawn(uses)
    ));
    let count = |row: usize| view.rows[row][Col::Uses.index()].text.clone();

    assert_eq!(count(0), "1", "R4 reads W1");
    assert_eq!(listed.as_deref(), Some("R4 value"));
    assert_eq!(count(1), "0", "nothing reads W2");
    assert_eq!(count(2), "1", "the waiting RLOAD is read by R3");
}

/// A variable that only another variable or an analysis reads is used, and
/// the hover says where.
#[test]
fn uses_counts_the_places_of_the_test_beside_those_of_the_design() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("W2", "2*W1")]);
    let uses = Uses {
        design: using_rload(&mut harness),
        test: harness.model.variable_uses(),
    };
    let unresolved = uses_cell(
        &Uses {
            design: None,
            ..uses.clone()
        },
        "W1",
    );
    let view = &mut harness.state.variables.view;
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        uses.clone()
    ));
    let count = |row: usize| view.rows[row][Col::Uses.index()].text.clone();
    assert_eq!(count(0), "2", "R4 and W2 read W1");
    assert_eq!(count(1), "0", "nothing reads W2");
    let places = |name: &str| {
        let design = uses.design.as_deref().expect("the design resolves");
        uses_hint(design.places(name), uses.test.places(name))
    };
    assert_eq!(places("W1"), "R4 value, variable W2");
    assert_eq!(places("W2"), "Nothing uses it");
    assert_eq!(unresolved.text, "1", "the test's places are known");
}

/// A rename asks about the parts on the drawing that read the variable, and
/// renames them only when told to.
#[test]
fn a_rename_offers_the_parts_on_the_drawing() {
    use crate::workbench::state::SimulationWorkflowDialog;
    let (mut harness, _) = seeded(&[("W1", "4u"), ("W2", "8u")]);
    using_rload(&mut harness).expect("the design resolves");
    type_into(&mut harness, "W2", Col::Name, "Wp").expect("a free name");
    assert!(
        harness.state.simulation_workflow.is_none(),
        "no part reads W2"
    );

    type_into(&mut harness, "W1", Col::Name, "Wn").expect("a free name");
    let Some(SimulationWorkflowDialog::VariableOnDrawings(draft)) =
        harness.state.simulation_workflow.clone()
    else {
        panic!("R4 reads W1, so the rename asks");
    };
    assert_eq!(draft.places, ["R4 value"]);
    assert!(draft.other_tests.is_empty());
    let value = |harness: &FeatureHarness<SimulateFeature>| {
        let parts = &harness.model.schematic.document().components;
        let part = parts.iter().find(|part| part.id == 902).expect("R4");
        part.value.clone()
    };
    assert_eq!(value(&harness), "{W1*2}", "it waits for the answer");

    let said =
        super::super::variable_on_drawings::rename_parts(&mut harness.cx(), &draft).expect("R4");
    assert_eq!(said, "Renamed W1 to Wn in 1 part.");
    assert_eq!(value(&harness), "{Wn*2}");
}

#[test]
fn find_in_design_selects_every_part_on_the_drawing_that_reads_the_name() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u")]);
    {
        use crate::state::{Component, ComponentType, Point};
        harness
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(
                Component::new(903, ComponentType::Resistor, Point::origin())
                    .with_name_value("R5", "RLOAD/2"),
            );
    }
    let uses = using_rload(&mut harness);
    let view = &mut harness.state.variables.view;
    assert!(view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        drawn(uses)
    ));

    find_in_design(&mut harness.cx(), "RLOAD");
    let reveal = harness
        .wb
        .outbox
        .take::<crate::workbench::framework::requests::ShowOnSchematic>()
        .expect("Find asks the design to reveal the uses");
    let selection = &reveal.selection;
    assert!(selection.has_component(901), "R3 reads RLOAD");
    assert!(selection.has_component(903), "R5 reads RLOAD");
    assert!(!selection.has_component(902), "R4 reads W1 only");
}

#[test]
fn the_filter_typed_in_the_bar_reaches_the_table() {
    let (mut harness, _) = seeded(&[("W1", "4u"), ("VDD", "1.8")]);
    hold_presses(
        &mut harness.cx(),
        BarPresses {
            filter: Some("vdd".to_owned()),
            add: true,
            ..BarPresses::default()
        },
    );
    assert_eq!(harness.state.variables.table.filter, "vdd");
    assert!(
        harness.state.variables.pressed.add,
        "the buttons are still applied after the table"
    );
}

/// What the page's table copied on one frame drawn of it.
fn copied_by_the_table(
    harness: &mut FeatureHarness<SimulateFeature>,
    plan_id: SimulationPlanId,
) -> Option<String> {
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let output = ctx.run_headless(egui::RawInput::default(), |ui| {
        table(ui, &mut harness.cx(), plan_id);
    });
    output
        .platform_output
        .commands
        .iter()
        .find_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        })
}

/// A copied row carries its Tunable tick, and a shared variable the test sets
/// itself the value it has in the test.
#[test]
fn a_copied_variable_keeps_its_tick_and_an_overridden_one_the_tests_value() {
    let (mut source, source_plan) = seeded(&[("VDD", "2.0"), ("W1", "4u")]);
    share(&mut source, &[("VDD", "1.8")]);
    type_into(&mut source, "VDD", Col::Value, "2.5").expect("the value is taken");
    for (name, tunable) in [("VDD", true), ("W1", false)] {
        let mut variable = stored(&source, name).clone();
        variable.tunable = tunable;
        source
            .model
            .workspace
            .content
            .replace_design_variable(source_plan, variable.id, variable)
            .expect("the plan accepts it");
    }
    let page = &mut source.state.variables;
    assert!(page.view.refresh(
        source_plan,
        variables(&source.model, source_plan),
        &source.model.sim_setup.shared_variables,
        4,
        Uses::default()
    ));
    page.table.select(0, None);
    page.table.others.push(Selection {
        row: 1,
        key: None,
        column: None,
    });
    page.copy_asked = true;
    let first = page.view.name_at(0).expect("two rows").to_owned();
    source.state.selected_design_variable = Some(first);
    let copied = copied_by_the_table(&mut source, source_plan).expect("the table copies");

    let (mut other, plan_id) = seeded(&[]);
    paste_rows(&mut other.cx(), plan_id, &copied);
    let vdd = stored(&other, "VDD");
    assert_eq!(
        (vdd.expression.as_str(), vdd.tunable),
        ("2.5", true),
        "{copied}"
    );
    let width = stored(&other, "W1");
    assert_eq!((width.expression.as_str(), width.tunable), ("4u", false));
}

#[test]
fn rows_copied_here_paste_into_another_test_as_one_step_and_a_name_it_has_takes_the_value() {
    let (mut source, source_plan) = seeded(&[("W1", "4u"), ("VDD", "1.8")]);
    let page = &mut source.state.variables;
    assert!(page.view.refresh(
        source_plan,
        variables(&source.model, source_plan),
        &[],
        4,
        Uses::default()
    ));
    page.table.select(0, None);
    page.table.others.push(Selection {
        row: 1,
        key: None,
        column: None,
    });
    source.state.selected_design_variable = Some("W1".to_owned());
    let vdd = stored(&source, "VDD").id;
    copy_rows(&mut source.cx(), Row::Stored(vdd), "VDD");
    let copied = copied_by_the_table(&mut source, source_plan)
        .expect("the row menu's Copy has the table copy the selected rows");
    assert!(
        !source.state.variables.copy_asked,
        "the table copies once for each Copy"
    );
    let lines = copied.lines().collect::<Vec<_>>();
    assert_eq!(
        lines[0],
        "Name\tValue\tResolved\tUses\tMin\tMax\tTunable\tDescription"
    );
    assert!(lines[1].starts_with("W1\t4u\t"), "{copied}");
    assert!(lines[2].starts_with("VDD\t1.8\t"), "{copied}");

    let (mut other, plan_id) = seeded(&[("W1", "2u")]);
    paste_rows(&mut other.cx(), plan_id, &copied);
    assert_eq!(names(&other, plan_id), ["W1", "VDD"]);
    assert_eq!(
        stored(&other, "W1").expression,
        "4u",
        "a name it has takes the value"
    );
    assert_eq!(stored(&other, "VDD").expression, "1.8");

    other.model.undo_simulation_setup();
    assert_eq!(
        names(&other, plan_id),
        ["W1"],
        "the paste is one step of Undo"
    );
    assert_eq!(stored(&other, "W1").expression, "2u");
}

/// Two hundred variables paste, and are deleted, in one step each; the log
/// counts them where their names do not fit its line.
#[test]
fn a_list_of_two_hundred_variables_pastes_and_deletes_in_one_step() {
    let (mut harness, plan_id) = seeded(&[("W1", "2u")]);
    let mut text = "Name\tValue\n".to_owned();
    for index in 0..200 {
        text.push_str(&format!("load_{index}\t{index}k\n"));
    }
    paste_rows(&mut harness.cx(), plan_id, &text);
    assert_eq!(names(&harness, plan_id).len(), 201);

    let pasted = variables(&harness.model, plan_id)
        .iter()
        .filter(|variable| variable.name != "W1")
        .map(|variable| variable.id)
        .collect::<Vec<_>>();
    delete(&mut harness.cx(), plan_id, &pasted);
    assert_eq!(names(&harness, plan_id), ["W1"]);
    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id).len(), 201);
    harness.model.undo_simulation_setup();
    assert_eq!(names(&harness, plan_id), ["W1"]);
}

#[test]
fn copy_on_a_row_outside_the_selection_selects_it_alone() {
    let (mut harness, plan_id) = seeded(&[("W1", "4u"), ("VDD", "1.8")]);
    let page = &mut harness.state.variables;
    assert!(page.view.refresh(
        plan_id,
        variables(&harness.model, plan_id),
        &[],
        4,
        Uses::default()
    ));
    page.table.select(0, None);
    harness.state.selected_design_variable = Some("W1".to_owned());
    let vdd = stored(&harness, "VDD").id;
    copy_rows(&mut harness.cx(), Row::Stored(vdd), "VDD");
    assert_eq!(harness.state.variables.table.selected_rows(), [1]);
    assert_eq!(
        harness.state.selected_design_variable.as_deref(),
        Some("VDD")
    );
    let copied = copied_by_the_table(&mut harness, plan_id).expect("the table copies the row");
    assert_eq!(copied.lines().count(), 2, "{copied}");
    assert!(
        copied
            .lines()
            .nth(1)
            .is_some_and(|line| line.starts_with("VDD\t1.8\t"))
    );
}

#[test]
fn pasted_text_without_name_and_value_heads_changes_nothing() {
    let (mut harness, plan_id) = seeded(&[("W1", "2u")]);
    paste_rows(&mut harness.cx(), plan_id, "just some words\nand more");
    assert_eq!(names(&harness, plan_id), ["W1"]);
    assert_eq!(stored(&harness, "W1").expression, "2u");
}
