//! A run's setup given back through the real store: every part at once, as
//! one step Undo and Redo take whole, and refused in words where it cannot.

use super::*;
use crate::simulation::plan::AnalysisDraft;
use crate::state::pdk_config::PdkConfig;
use rspice_design::schematic::history::SchematicSnapshot;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn model() -> Model {
    Model::session_start(
        PdkConfig::default(),
        None,
        crate::workbench::workspace::restore_model_library_manager,
    )
}

fn open(model: &Model) -> SimulationPlanId {
    model.sim_setup.stable_analysis_plan().expect("a test").id()
}

fn stop(model: &Model) -> String {
    model
        .sim_setup
        .stable_analysis_plan()
        .expect("the plan resolves")
        .instances()
        .iter()
        .find_map(|instance| match instance.draft() {
            AnalysisDraft::Transient(setup) => Some(setup.stop.clone()),
            _ => None,
        })
        .expect("the plan holds a transient")
}

/// The transient's stop set to `stop`, as the Analyses page commits it.
fn set_stop(model: &mut Model, stop: &str) {
    let step = model.setup_snapshot(SetupParts::ANALYSES);
    let plan = model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the plan resolves");
    let transient = plan
        .instances()
        .iter()
        .find(|instance| matches!(instance.draft(), AnalysisDraft::Transient(_)))
        .expect("the plan holds a transient")
        .id();
    plan.edit(transient, |draft| {
        if let AnalysisDraft::Transient(setup) = draft {
            stop.clone_into(&mut setup.stop);
        }
    })
    .expect("the transient takes its stop time");
    model.record_setup_change("Analyses", step);
}

/// The relative tolerance set to `reltol`, as the Options page commits it.
fn set_reltol(model: &mut Model, reltol: f64) {
    let step = model.setup_snapshot(SetupParts::OPTIONS);
    let mut options = model.sim_setup.options.clone();
    options.reltol = reltol;
    model.sim_setup.commit_options(&options);
    model
        .sim_setup
        .commit_active_plan_configuration_change("relative tolerance")
        .expect("the plan takes the options");
    model.record_setup_change("Options", step);
}

/// The open test's variables, by name and value.
fn variables(model: &Model) -> Vec<(String, String)> {
    model
        .workspace
        .content
        .plan_data(open(model))
        .map(|payload| {
            payload
                .design_variables
                .iter()
                .map(|variable| (variable.name.clone(), variable.expression.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn add_variable(model: &mut Model, name: &str, value: &str) {
    let test = open(model);
    let variable = DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable");
    model.workspace.content.migrate_active_plan_data(test);
    model
        .workspace
        .content
        .add_design_variable(test, variable)
        .expect("the store takes the variable");
}

/// A run of the open test as it stands, keeping its setup as a run does.
fn run_now(model: &mut Model) -> RunId {
    let kept = TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        open(model),
    )
    .and_then(|setup| setup.kept(None, Vec::new(), Vec::new()))
    .expect("the open test is kept");
    let run = model.simulation.start_run();
    run.setup = Some(kept);
    run.run_id
}

#[test]
fn restoring_a_runs_setup_is_one_step_that_undo_and_redo_take_whole() {
    let mut model = model();
    add_variable(&mut model, "rload", "1k");
    let ran_stop = stop(&model);
    let ran_reltol = model.sim_setup.options.reltol;
    let ran_variables = variables(&model);
    let design = SchematicSnapshot::capture(model.schematic.document());
    let run = run_now(&mut model);

    set_stop(&mut model, "2u");
    set_reltol(&mut model, ran_reltol * 5.0);
    add_variable(&mut model, "cload", "1p");
    assert_ne!(variables(&model), ran_variables);

    model.restore_run_setup(run).expect("the setup is restored");
    assert_eq!(stop(&model), ran_stop);
    assert_eq!(
        model.sim_setup.options.reltol.to_bits(),
        ran_reltol.to_bits()
    );
    assert_eq!(variables(&model), ran_variables);
    assert!(
        design.is_equal_document(model.schematic.document()),
        "restoring a setup leaves the design as it is"
    );
    let (_, ran) = model.run_setup(run).expect("the run keeps its setup");
    let now = TestSetup::of(
        &model.sim_setup,
        &model.workspace.content.simulation_plan_payloads,
        open(&model),
    )
    .expect("the open test");
    assert!(
        !rspice_simulation_contract::setup_compare::differ(&ran, &now),
        "nothing differs once the setup is restored"
    );

    model
        .undo_simulation_setup()
        .expect("a step to undo")
        .expect("the restore is undone");
    assert_eq!(stop(&model), "2u");
    assert_eq!(
        model.sim_setup.options.reltol.to_bits(),
        (ran_reltol * 5.0).to_bits()
    );
    assert_eq!(
        variables(&model).len(),
        2,
        "one Undo takes the restore back whole"
    );

    model
        .redo_simulation_setup()
        .expect("a step to redo")
        .expect("the restore is redone");
    assert_eq!(stop(&model), ran_stop);
    assert_eq!(
        model.sim_setup.options.reltol.to_bits(),
        ran_reltol.to_bits()
    );
    assert_eq!(variables(&model), ran_variables);
}

/// A shared value the run read that has changed since comes back as the
/// test's own; the shared list, which every test reads, is left as it is.
#[test]
fn a_shared_value_changed_since_the_run_comes_back_as_the_tests_own() {
    let mut model = model();
    let vdd = DesignVariable::new(
        "vdd",
        "1.8",
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable");
    model
        .edit_shared_variables("sharing vdd", |shared| {
            shared.push(vdd);
            Ok(())
        })
        .expect("vdd is shared");
    let run = run_now(&mut model);
    model
        .edit_shared_variables("setting vdd", |shared| {
            "3.3".clone_into(&mut shared[0].expression);
            Ok(())
        })
        .expect("vdd changes");

    model.restore_run_setup(run).expect("the setup is restored");
    assert_eq!(variables(&model), [("vdd".to_owned(), "1.8".to_owned())]);
    assert_eq!(
        model.sim_setup.shared_variables[0].expression, "3.3",
        "the shared list is left as it is"
    );
    assert!(
        model
            .run_setup_restore_refusal(run)
            .is_some_and(|refusal| refusal.starts_with("The test's setup already matches")),
        "nothing differs once the setup is restored"
    );
}

#[test]
fn a_run_of_another_test_opens_that_test_to_restore_it() {
    let mut model = model();
    let ran_stop = stop(&model);
    let producer = open(&model);
    let run = run_now(&mut model);
    set_stop(&mut model, "3u");
    let other = model.add_test("second").expect("a second test opens");
    assert_eq!(open(&model), other);

    model.restore_run_setup(run).expect("the setup is restored");
    assert_eq!(open(&model), producer, "the run's own test is open");
    assert_eq!(stop(&model), ran_stop);
}

#[test]
fn a_run_whose_test_was_deleted_or_that_stands_as_it_ran_is_refused_in_words() {
    let mut model = model();
    let first = open(&model);
    let unchanged = run_now(&mut model);
    assert_eq!(
        model.restore_run_setup(unchanged),
        Err("The test's setup already matches Run 1.".to_owned())
    );
    assert_eq!(
        model.run_setup_restore_refusal(unchanged).as_deref(),
        Some("The test's setup already matches Run 1."),
        "the view's button is refused as Restore is"
    );

    let second = model.add_test("second").expect("a second test opens");
    let run = run_now(&mut model);
    model.open_test(first).expect("the first test opens");
    model.delete_tests(&[second]).expect("the second test goes");
    let refusal = model.restore_run_setup(run).expect_err("its test is gone");
    assert_eq!(
        refusal,
        "The test that made Run 2 has been deleted, so its setup cannot be restored."
    );
    assert_eq!(open(&model), first, "a refusal opens nothing");

    let deck = model.simulation.start_run().run_id;
    assert_eq!(
        model.restore_run_setup(deck),
        Err("Run 3 was not made by a test, so it has no setup.".to_owned())
    );
}
