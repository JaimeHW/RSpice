//! The fields of an analysis that hold a variable or an expression: what they
//! come to, and the field that refuses one which cannot be read.

use super::*;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

/// A session whose test holds `variables`, and its transient.
fn session(variables: &[(&str, &str)]) -> (Model, AnalysisInstanceId) {
    let mut model = Model::session_start();
    let plan = model.sim_setup.stable_analysis_plan().expect("a test");
    let id = plan.id();
    let transient = plan
        .instances()
        .iter()
        .find(|instance| matches!(instance.draft(), AnalysisDraft::Transient(_)))
        .expect("a new project's test holds a transient")
        .id();
    for (name, expression) in variables {
        let variable = DesignVariable::new(
            *name,
            *expression,
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            false,
        )
        .expect("a well-formed variable");
        model
            .workspace
            .content
            .add_design_variable(id, variable)
            .expect("the store takes the variable");
    }
    (model, transient)
}

fn set_stop(model: &mut Model, transient: AnalysisInstanceId, stop: &str) {
    model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a test")
        .edit(transient, |draft| {
            if let AnalysisDraft::Transient(setup) = draft {
                stop.clone_into(&mut setup.stop);
            }
        })
        .expect("its settings");
}

fn stop_in_force(model: &Model, transient: AnalysisInstanceId) -> f64 {
    let settings = model.settings_in_force();
    let plan = settings.stable_analysis_plan().expect("a test");
    let held = plan.instance(transient).expect("the transient");
    let AnalysisDraft::Transient(setup) = held.draft() else {
        unreachable!("it is a transient")
    };
    crate::quantity::parse_engineering_value(&setup.stop).expect("a number")
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

/// A test none of whose fields holds an expression is read as it stands; one
/// that has one is read at its variables' values, worked out again when one
/// of them changes and not otherwise.
#[test]
fn a_test_is_read_at_its_variables_values_and_worked_out_once() {
    let (mut model, transient) = session(&[("tstop", "10u")]);
    set_stop(&mut model, transient, "20u");
    assert_eq!(model.settings_in_force().worked_out_stamp(), None);

    set_stop(&mut model, transient, "{2*tstop}");
    let first = model.settings_in_force().worked_out_stamp();
    assert!(first.is_some());
    assert_eq!(model.settings_in_force().worked_out_stamp(), first);
    assert!(close(stop_in_force(&model, transient), 2e-5));
    assert!(model.settings_in_force().refusals(transient).is_empty());

    let plan = model.sim_setup.stable_analysis_plan().expect("a test").id();
    let held = model
        .workspace
        .content
        .plan_data(plan)
        .expect("its variables")
        .design_variables[0]
        .clone();
    let changed = DesignVariable {
        expression: "50u".to_owned(),
        ..held.clone()
    };
    model
        .workspace
        .content
        .replace_design_variable(plan, held.id, changed)
        .expect("the store takes the value");
    assert_ne!(model.settings_in_force().worked_out_stamp(), first);
    assert!(close(stop_in_force(&model, transient), 1e-4));
}

/// What is typed in a field is read before it is stored in braces, and a
/// name without a value is refused at its field.
#[test]
fn a_typed_name_is_read_without_its_braces_and_refused_at_its_field() {
    let (mut model, transient) = session(&[("tstop", "10u")]);
    let typed = |model: &Model, stop: &str| {
        let plan = model.sim_setup.stable_analysis_plan().expect("a test");
        let mut draft = plan
            .instance(transient)
            .expect("the transient")
            .draft()
            .clone();
        if let AnalysisDraft::Transient(setup) = &mut draft {
            stop.clone_into(&mut setup.stop);
        }
        model.analysis_draft_refusals(&draft)
    };
    assert!(typed(&model, "3*tstop").is_empty());
    let undefined = [FieldRefusal::at(
        "Stop time",
        "tend is not defined in the active test.",
    )];
    assert_eq!(typed(&model, "tend"), undefined);

    set_stop(&mut model, transient, "{tend}");
    assert_eq!(model.settings_in_force().refusals(transient), undefined);
}
