//! The shared variables' edits through the real model: each is one step of
//! the tests list, every test reads them, and the open test's own steps
//! still undo after one.

use super::*;
use crate::state::pdk_config::PdkConfig;
use crate::workbench::app_state::design_history::SetupParts;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn model() -> Model {
    Model::session_start(
        PdkConfig::default(),
        None,
        crate::workbench::workspace::restore_model_library_manager,
    )
}

fn variable(name: &str, value: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Voltage,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

/// Each name the test `id` reads, with its value as written.
fn reads(model: &Model, id: SimulationPlanId) -> Vec<(String, String)> {
    model
        .variables_of_test(id)
        .iter()
        .map(|variable| (variable.name.clone(), variable.expression.clone()))
        .collect()
}

fn pairs(listed: &[(&str, &str)]) -> Vec<(String, String)> {
    listed
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn undo(model: &mut Model) {
    model
        .undo_simulation_setup()
        .expect("a step to undo")
        .expect("the step is undone");
}

fn redo(model: &mut Model) {
    model
        .redo_simulation_setup()
        .expect("a step to redo")
        .expect("the step is redone");
}

/// The open test's own variable `name` set to `value` as a Variables page
/// edit commits it: one step of the test's own.
fn set_own(model: &mut Model, name: &str, value: &str) {
    let open = model.sim_setup.stable_analysis_plan().unwrap().id();
    let step = model.setup_snapshot(SetupParts::PLAN_DATA);
    let payload = model.workspace.content.ensure_active_plan_data(open);
    payload
        .design_variables
        .retain(|held| !held.name.eq_ignore_ascii_case(name));
    payload.design_variables.push(variable(name, value));
    model
        .sim_setup
        .commit_active_plan_configuration_change("A variable was set.")
        .unwrap();
    model.record_setup_change("Variables", step);
}

/// A shared variable is read by every test; a test that sets the name
/// itself reads its own value. Adding and editing it are each one step.
#[test]
fn every_test_reads_a_shared_variable_and_its_edits_undo() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let second = model.add_test("ota_tran").unwrap();
    set_own(&mut model, "VDD", "3.3");

    model
        .edit_shared_variables("adding the shared variable VDD", |shared| {
            shared.push(variable("VDD", "1.8"));
            shared.push(variable("VCM", "VDD/2"));
            Ok(())
        })
        .unwrap();
    assert_eq!(
        reads(&model, first),
        pairs(&[("VDD", "1.8"), ("VCM", "VDD/2")])
    );
    assert_eq!(
        reads(&model, second),
        pairs(&[("VCM", "VDD/2"), ("VDD", "3.3")]),
        "the open test's own VDD wins"
    );

    model
        .edit_shared_variables("editing the shared variable VDD", |shared| {
            shared[0].expression = "1.2".to_owned();
            Ok(())
        })
        .unwrap();
    assert_eq!(reads(&model, first)[0], pairs(&[("VDD", "1.2")])[0]);

    undo(&mut model);
    assert_eq!(reads(&model, first)[0], pairs(&[("VDD", "1.8")])[0]);
    undo(&mut model);
    assert!(model.sim_setup.shared_variables.is_empty());
    undo(&mut model);
    assert!(
        reads(&model, second).is_empty(),
        "the test's own step undoes"
    );
    redo(&mut model);
    redo(&mut model);
    redo(&mut model);
    assert_eq!(reads(&model, first)[0], pairs(&[("VDD", "1.2")])[0]);
}

/// Sharing a test's variable moves it to the shared list, and keeping a
/// shared one in a test moves it back, each one step.
#[test]
fn a_variable_is_shared_and_kept_in_a_test_in_one_step() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    set_own(&mut model, "W", "4u");
    let second = model.add_test("ota_tran").unwrap();
    let id = model
        .workspace
        .content
        .plan_data(first)
        .unwrap()
        .design_variables[0]
        .id;

    model.share_variable(first, id).unwrap();
    assert_eq!(model.sim_setup.shared_variables.len(), 1);
    assert!(
        model
            .workspace
            .content
            .plan_data(first)
            .unwrap()
            .design_variables
            .is_empty()
    );
    assert_eq!(reads(&model, second), pairs(&[("W", "4u")]));

    model.keep_variable_in_test(second, id).unwrap();
    assert!(model.sim_setup.shared_variables.is_empty());
    assert_eq!(reads(&model, second), pairs(&[("W", "4u")]));
    assert!(reads(&model, first).is_empty());

    undo(&mut model);
    assert_eq!(reads(&model, first), pairs(&[("W", "4u")]));
    assert_eq!(model.sim_setup.shared_variables.len(), 1);
    undo(&mut model);
    assert!(model.sim_setup.shared_variables.is_empty());
    assert_eq!(
        model
            .workspace
            .content
            .plan_data(first)
            .unwrap()
            .design_variables[0]
            .id,
        id,
        "the variable is back in its test"
    );
}

/// A shared variable and one of the test's own deleted together are one
/// step, and its Undo brings both back.
#[test]
fn a_shared_and_an_own_variable_change_together_in_one_step() {
    let mut model = model();
    let open = model.sim_setup.stable_analysis_plan().unwrap().id();
    set_own(&mut model, "W", "4u");
    model
        .edit_shared_variables("adding the shared variable VDD", |shared| {
            shared.push(variable("VDD", "1.8"));
            Ok(())
        })
        .unwrap();
    model
        .edit_variables(open, "deleting VDD and W", |shared, own| {
            shared.clear();
            own.clear();
            Ok(())
        })
        .unwrap();
    assert!(reads(&model, open).is_empty());
    undo(&mut model);
    assert_eq!(reads(&model, open), pairs(&[("VDD", "1.8"), ("W", "4u")]));
}

/// A shared variable that would use a variable only one test sets is
/// refused, and nothing changes.
#[test]
fn a_shared_variable_that_uses_a_tests_own_is_refused() {
    let mut model = model();
    model
        .rename_test(
            model.sim_setup.stable_analysis_plan().unwrap().id(),
            "ota_dc",
        )
        .unwrap();
    set_own(&mut model, "L", "180n");
    let refused = model.edit_shared_variables("adding the shared variable W", |shared| {
        shared.push(variable("W", "2*L"));
        Ok(())
    });
    assert_eq!(
        refused,
        Err(
            "The shared variable W uses L, which only the test ota_dc sets: share L too."
                .to_owned()
        )
    );
    assert!(model.sim_setup.shared_variables.is_empty());
}

/// A shared edit moves on the revision of every test that reads it, so
/// their runs are no longer current, and leaves alone a test that sets the
/// name itself.
#[test]
fn a_shared_edit_makes_the_runs_of_the_tests_that_read_it_old() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let second = model.add_test("ota_tran").unwrap();
    set_own(&mut model, "VDD", "3.3");
    let revision = |model: &Model, id| revision_of(&model.sim_setup, id).unwrap();
    let (first_before, second_before) = (revision(&model, first), revision(&model, second));

    model
        .edit_shared_variables("adding the shared variable VDD", |shared| {
            shared.push(variable("VDD", "1.8"));
            Ok(())
        })
        .unwrap();
    assert!(revision(&model, first) > first_before);
    assert_eq!(revision(&model, second), second_before);
}
