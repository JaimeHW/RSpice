//! What the execution context keeps, and how it refuses what it cannot read.

use super::*;

/// A projection written before this build could name a family still opens.
///
/// The card's retained bytes are what the closure authenticates, and the token
/// they declare is compared exactly here — so a project whose only difference
/// is that its writer had no `Njfet` to write is a faithful projection, not a
/// tampered one. It is accepted in that one direction only: a persisted
/// classification that says something *else* is still a mismatch, and so is
/// one that claims a family the reparse did not reach.
#[test]
fn a_projection_classified_by_the_older_vocabulary_still_matches() {
    let card = |model_type, spice_type: &str| {
        let mut card = DeviceModel::new("JMOD", model_type);
        card.spice_type = Some(spice_type.to_owned());
        card
    };

    let parsed = card(ModelType::Njfet, "NJF");
    assert!(parsed_model_projection_matches_without_section(
        &card(ModelType::Other, "NJF"),
        &parsed
    ));
    assert!(parsed_model_projection_matches_without_section(
        &card(ModelType::Njfet, "NJF"),
        &parsed
    ));
    assert!(
        !parsed_model_projection_matches_without_section(&card(ModelType::Pjfet, "NJF"), &parsed),
        "the wrong polarity is a mismatch, not an older spelling"
    );
    assert!(
        !parsed_model_projection_matches_without_section(
            &card(ModelType::Njfet, "NJF"),
            &card(ModelType::Other, "NJF")
        ),
        "the widening is one-directional: a claimed family the reparse did not \
         reach is a mismatch"
    );
    assert!(
        !parsed_model_projection_matches_without_section(
            &card(ModelType::Other, "NJF"),
            &card(ModelType::Nmos, "NMOS")
        ),
        "only the families added with this vocabulary are excused"
    );
}

#[test]
fn current_schema_rejects_every_retired_singleton_analysis_field() {
    let context =
        ProjectExecutionContext::from_setup(SimulationSetup::new(), Vec::new(), Vec::new(), None)
            .expect("baseline context validates");
    let baseline = serde_json::to_value(context).expect("context serializes");

    for field in [
        "enabled",
        "analysis_order",
        "tran",
        "ac",
        "noise",
        "corner",
        "listed",
    ] {
        let mut value = baseline.clone();
        value["simulation_plan"]
            .as_object_mut()
            .expect("simulation plan is an object")
            .insert(field.to_owned(), serde_json::Value::Null);
        let error = serde_json::from_value::<ProjectExecutionContext>(value)
            .expect_err("current schema must reject retired singleton input")
            .to_string();
        assert!(
            error.contains(&format!("unknown field `{field}`")),
            "{error}"
        );
    }
}

/// A project's shared variables are saved with its tests and read back as
/// they were; a setup saved in the format before them is refused in words
/// that say what to do.
#[test]
fn the_shared_variables_are_saved_with_the_tests() {
    use rspice_simulation_contract::design_variable::DesignVariable;
    use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;

    let mut setup = SimulationSetup::new();
    let vdd = DesignVariable::new(
        "VDD",
        "1.8",
        DesignVariableQuantity::Voltage,
        "",
        None,
        false,
    )
    .expect("a well-formed variable");
    setup.shared_variables = vec![vdd.clone()];
    let context = ProjectExecutionContext::from_setup(setup, Vec::new(), Vec::new(), None)
        .expect("a context with shared variables validates");
    let saved = serde_json::to_string(&context).expect("the context serializes");
    let mut restored: ProjectExecutionContext =
        serde_json::from_str(&saved).expect("the context reads back");
    restored
        .prepare_after_restore()
        .expect("the current format restores");
    restored.validate().expect("the restored context validates");
    assert_eq!(restored.simulation_plan.shared_variables, [vdd]);

    restored.schema_version = PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION - 1;
    let refusal = restored
        .prepare_after_restore()
        .expect_err("the format before shared variables is refused");
    let (previous, current) = (
        PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION - 1,
        PROJECT_EXECUTION_CONTEXT_SCHEMA_VERSION,
    );
    assert_eq!(
        refusal,
        format!(
            "it was saved by an older RSpice (setup format {previous}; this version reads \
             {current}) and cannot be converted. Open it in the RSpice that saved it."
        )
    );
}
