//! The tests list's operations through the real model: each is one Undo
//! step, a step the list has moved past is refused, and Undo on a Simulate
//! page takes whichever of the open test's and the list's steps came last.

use super::*;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn model() -> Model {
    Model::session_start()
}

/// The tests as the list names them, in order.
fn names(model: &Model) -> Vec<String> {
    model
        .sim_setup
        .plan_order()
        .into_iter()
        .map(|id| model.test_name(id))
        .collect()
}

fn open(model: &Model) -> String {
    model.sim_setup.active_plan_name().to_string()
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

fn add_variable(model: &mut Model, name: &str, value: &str) {
    let open = model.sim_setup.stable_analysis_plan().unwrap().id();
    let variable = DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Capacitance,
        "",
        None,
        false,
    )
    .unwrap();
    model
        .workspace
        .content
        .add_design_variable(open, variable)
        .unwrap();
}

fn variables(model: &Model, id: SimulationPlanId) -> Vec<(String, String)> {
    model
        .workspace
        .content
        .plan_data(id)
        .map(|payload| {
            payload
                .design_variables
                .iter()
                .map(|variable| (variable.name.clone(), variable.expression.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// New, Duplicate, Rename and Delete are each one Undo step, and Redo makes
/// each again.
#[test]
fn each_tests_list_command_is_one_undo_step() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    model.rename_test(first, "ota_ac").unwrap();
    model.add_test("ota_tran").unwrap();
    assert_eq!(names(&model), ["ota_ac", "ota_tran"]);
    assert_eq!(open(&model), "ota_tran", "a new test opens");

    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac"]);
    assert_eq!(open(&model), "ota_ac");
    redo(&mut model);
    assert_eq!(names(&model), ["ota_ac", "ota_tran"]);
    assert_eq!(open(&model), "ota_tran");

    model.duplicate_test(first, "ota_ac copy").unwrap();
    assert_eq!(names(&model), ["ota_ac", "ota_ac copy", "ota_tran"]);
    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac", "ota_tran"]);
    assert_eq!(open(&model), "ota_tran");

    let second = model.sim_setup.stable_analysis_plan().unwrap().id();
    model.rename_test(second, "ota_pvt").unwrap();
    assert_eq!(names(&model), ["ota_ac", "ota_pvt"]);
    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac", "ota_tran"]);

    model.delete_tests(&[second]).unwrap();
    assert_eq!(names(&model), ["ota_ac"]);
    assert_eq!(open(&model), "ota_ac");
    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac", "ota_tran"]);
    assert_eq!(
        open(&model),
        "ota_tran",
        "the deleted open test opens again"
    );
    redo(&mut model);
    assert_eq!(names(&model), ["ota_ac"]);
    undo(&mut model);
    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac"], "the new test's step comes next");
}

/// A deleted test comes back with what its pages held, and a duplicate
/// copies it as its own.
#[test]
fn a_test_is_deleted_and_duplicated_with_its_pages_data() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    model.rename_test(first, "ota_ac").unwrap();
    add_variable(&mut model, "CL", "1p");
    let second = model.add_test("ota_tran").unwrap();
    add_variable(&mut model, "IB", "10u");

    let copy = model.duplicate_test(first, "ota_ac copy").unwrap();
    assert_eq!(
        variables(&model, copy),
        [("CL".to_owned(), "1p".to_owned())]
    );
    assert_eq!(open(&model), "ota_ac copy");

    model.delete_tests(&[first, second]).unwrap();
    assert_eq!(names(&model), ["ota_ac copy"]);
    assert!(model.workspace.content.plan_data(first).is_none());
    undo(&mut model);
    assert_eq!(names(&model), ["ota_ac", "ota_ac copy", "ota_tran"]);
    assert_eq!(
        variables(&model, first),
        [("CL".to_owned(), "1p".to_owned())]
    );
    assert_eq!(
        variables(&model, second),
        [("IB".to_owned(), "10u".to_owned())]
    );
    assert_eq!(open(&model), "ota_ac copy");
}

/// The goals of a duplicated test, and of one imported from its file, read
/// that test's own outputs.
#[test]
fn a_copied_tests_goals_read_its_own_outputs() {
    use rspice_simulation_contract::run_set::{GoalKind, OptimizationGoal};
    use rspice_simulation_contract::saved_output::{SavedOutput, SavedOutputCompatibility};

    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let output = SavedOutput::new(
        "BW",
        "bw(V(out))",
        SavedOutputCompatibility::AllCompatibleAnalyses,
    )
    .unwrap();
    model.sim_setup.run_set.optimization.goals = vec![OptimizationGoal {
        id: "bandwidth".to_owned(),
        output: output.id,
        kind: GoalKind::AtLeast,
        target: Some(1e6),
        weight: 1.0,
    }];
    model
        .workspace
        .content
        .add_saved_output(first, output.clone())
        .unwrap();
    let reads_its_own = |model: &Model, id: SimulationPlanId| {
        let outputs = &model.workspace.content.plan_data(id).unwrap().saved_outputs;
        let goals = &model.sim_setup.run_set.optimization.goals;
        assert_eq!((outputs.len(), goals.len()), (1, 1));
        assert_ne!(outputs[0].id, output.id);
        assert_eq!(goals[0].output, outputs[0].id);
    };

    let copy = model.duplicate_test(first, "copy").unwrap();
    reads_its_own(&model, copy);

    let mut document = model.sim_setup.export_plan(first).unwrap();
    document.name = SimulationPlanName::new("imported").unwrap();
    let pages = model.workspace.content.plan_data(first).unwrap().clone();
    let imported = model.import_test(document, &pages).unwrap();
    reads_its_own(&model, imported);
}

/// The open test's setup edit made after a list step is taken back first,
/// and the list's step after it.
#[test]
fn undo_takes_the_newest_step_of_the_test_or_the_list() {
    let mut model = model();
    let drawn = model.sim_setup.options.reltol;
    model.add_test("ota_tran").unwrap();
    let step = model.setup_snapshot(SetupParts::OPTIONS);
    let mut options = model.sim_setup.options.clone();
    options.reltol = 4e-3;
    model.sim_setup.commit_options(&options);
    model
        .sim_setup
        .commit_active_plan_configuration_change("relative tolerance")
        .unwrap();
    model.record_setup_change("Solver", step);

    undo(&mut model);
    assert_eq!(model.plan_count_for_test(), 2, "the edit went first");
    assert_ne!(model.sim_setup.options.reltol, 4e-3);
    undo(&mut model);
    assert_eq!(model.plan_count_for_test(), 1);
    assert_eq!(model.sim_setup.options.reltol, drawn);
    redo(&mut model);
    redo(&mut model);
    assert_eq!(model.plan_count_for_test(), 2);
    assert_eq!(model.sim_setup.options.reltol, 4e-3);
}

/// Taking several tests out of the enabled tests' run is one step, and
/// moving a test is another.
#[test]
fn enabling_several_tests_and_moving_one_are_each_one_step() {
    let mut model = model();
    let first = model.sim_setup.stable_analysis_plan().unwrap().id();
    let second = model.add_test("ota_tran").unwrap();
    let third = model.add_test("ota_pvt").unwrap();
    model.set_tests_enabled(&[first, third], false).unwrap();
    assert_eq!(model.sim_setup.plan_enabled(first), Some(false));
    assert_eq!(model.sim_setup.plan_enabled(third), Some(false));
    model.move_test(third, 0).unwrap();
    assert_eq!(model.sim_setup.plan_order(), [third, first, second]);

    undo(&mut model);
    assert_eq!(model.sim_setup.plan_order(), [first, second, third]);
    undo(&mut model);
    assert_eq!(model.sim_setup.plan_enabled(first), Some(true));
    assert_eq!(model.sim_setup.plan_enabled(third), Some(true));
    assert_eq!(model.sim_setup.plan_enabled(second), Some(true));
}

/// A step the list no longer stands for is refused and kept, and says so.
#[test]
fn a_step_the_list_moved_past_is_refused() {
    let mut model = model();
    let second = model.add_test("ota_tran").unwrap();
    model.rename_test(second, "ota_pvt").unwrap();
    // Renamed again outside the list's history.
    model.sim_setup.rename_plan(second, "elsewhere").unwrap();
    assert!(!model.can_undo_simulation_setup());
    let refused = model.undo_simulation_setup().expect("a step is next");
    assert!(
        refused
            .as_ref()
            .is_err_and(|error| error.contains("the tests list changed since")),
        "{refused:?}"
    );
    assert_eq!(names(&model)[1], "elsewhere");
}

impl Model {
    fn plan_count_for_test(&self) -> usize {
        self.sim_setup.plan_count()
    }
}
