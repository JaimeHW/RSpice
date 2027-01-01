use super::*;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

fn variable(name: &str, expression: &str) -> DesignVariable {
    DesignVariable::new(
        name,
        expression,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a well-formed variable")
}

fn variables(own: &[DesignVariable]) -> EffectiveDesignVariables {
    EffectiveDesignVariables::of(&[], own)
}

fn with_stop(stop: &str) -> AnalysisDraft {
    let AnalysisDraft::Transient(mut draft) = AnalysisDraft::for_kind(AnalysisKind::Transient)
    else {
        unreachable!("a transient's draft is a transient's")
    };
    draft.stop = stop.to_owned();
    AnalysisDraft::Transient(draft)
}

fn stop_of(draft: &AnalysisDraft) -> f64 {
    let AnalysisDraft::Transient(draft) = draft else {
        unreachable!("a transient's draft is a transient's")
    };
    draft.stop.parse().expect("a number")
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

/// A field is worked out from the test's variables, from the parameters its
/// drawing's notes define, and from the temperature it runs at.
#[test]
fn a_field_reads_the_tests_variables_its_notes_and_its_temperature() {
    let values = TestValues::of(&variables(&[
        variable("period", "2u"),
        variable("tstop", "5*period"),
    ]))
    .with_cards(&[".param cycles=3 late={cycles*period}".to_owned()]);
    for (stop, expected) in [
        ("{tstop}", 1e-5),
        ("{TSTOP/2}", 5e-6),
        ("{tstop + late}", 1.6e-5),
        ("{temp*1u}", 8.5e-5),
    ] {
        let mut draft = with_stop(stop);
        assert!(values.work_out(&mut draft, 85.0).is_empty(), "{stop}");
        assert!(close(stop_of(&draft), expected), "{stop}");
    }
}

/// A name without a value is said by its name: whether the test lacks it or
/// gives it an expression that has none.
#[test]
fn a_name_without_a_value_is_named() {
    let values = TestValues::of(&variables(&[variable("tstop", "2*period")]));
    let reason = |stop: &str| {
        let mut draft = with_stop(stop);
        let unreadable = values.work_out(&mut draft, 27.0);
        let [unreadable] = unreadable.as_slice() else {
            panic!("one field gives no number: {unreadable:?}");
        };
        assert_eq!(unreadable.field, "Stop time");
        assert!(TestValues::is_refusal(&unreadable.reason), "{stop}");
        unreadable.reason.clone()
    };
    assert_eq!(
        reason("{period}"),
        "period is not defined in the active test."
    );
    assert!(reason("{tstop}").starts_with("tstop has no value in the active test: "));

    let mut draft = with_stop("{sqrt(-1)*}");
    let unreadable = values.work_out(&mut draft, 27.0);
    assert!(unreadable[0].reason.contains("gives no number"));
    assert!(!TestValues::is_refusal(&unreadable[0].reason));
}

/// A plan none of whose fields holds an expression is its own; one that has
/// one names the field and why where its reading stops.
#[test]
fn a_plan_is_worked_out_only_where_a_field_holds_an_expression() {
    // A fresh plan is one transient.
    let mut plan = SimulationPlan::new();
    let transient = plan.instances()[0].id();
    let values = TestValues::of(&variables(&[variable("tstop", "20u")]));
    plan.edit(transient, |draft| *draft = with_stop("10u"))
        .expect("its settings");
    assert!(values.work_out_plan(&plan, 27.0).is_none());

    plan.edit(transient, |draft| *draft = with_stop("{tstop}"))
        .expect("its settings");
    let worked_out = values.work_out_plan(&plan, 27.0).expect("an expression");
    let held = worked_out.plan.instance(transient).expect("the transient");
    assert!(close(stop_of(held.draft()), 2e-5));
    assert!(worked_out.unreadable.is_empty());
    assert_eq!(worked_out.plan.id(), plan.id());

    plan.edit(transient, |draft| *draft = with_stop("{tend}"))
        .expect("its settings");
    let worked_out = values.work_out_plan(&plan, 27.0).expect("an expression");
    assert_eq!(worked_out.unreadable_in(transient).len(), 1);
    let name = plan.instance(transient).expect("held").display_name();
    assert_eq!(
        worked_out.explained(vec![
            format!("{name}: {{tend}} is not a number"),
            "No analysis is enabled".to_owned(),
        ]),
        [
            format!("{name}: Stop time: tend is not defined in the active test."),
            "No analysis is enabled".to_owned(),
        ]
    );
}
