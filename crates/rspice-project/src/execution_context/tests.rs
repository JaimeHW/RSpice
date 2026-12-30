//! What the execution context keeps, and how it refuses what it cannot read.

use super::*;

#[test]
fn current_schema_rejects_every_retired_singleton_analysis_field() {
    let context = ProjectExecutionContext::from_setup(SimulationSetup::new(), Vec::new())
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
    let context = ProjectExecutionContext::from_setup(setup, Vec::new())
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

/// Each test's choices on the project's model files are saved and read back
/// as they were, and are required.
#[test]
fn each_tests_model_file_choices_are_saved() {
    use rspice_model_library::ModelFileChoice;

    let mut setup = SimulationSetup::new();
    setup.model_file_choices = vec![ModelFileChoice {
        file: "kit".to_owned(),
        enabled: true,
        sections: vec!["typical".to_owned()],
    }];
    let context = ProjectExecutionContext::from_setup(setup, Vec::new())
        .expect("a context with choices validates");
    let saved = serde_json::to_value(&context).expect("the context serializes");
    let restored: ProjectExecutionContext =
        serde_json::from_value(saved.clone()).expect("the context reads back");
    assert_eq!(
        restored.simulation_plan.model_file_choices,
        context.simulation_plan.model_file_choices
    );

    let mut value = saved;
    value["simulation_plan"]
        .as_object_mut()
        .expect("an object")
        .remove("model_file_choices")
        .expect("the field is written");
    let error = serde_json::from_value::<ProjectExecutionContext>(value)
        .expect_err("the field is required")
        .to_string();
    assert!(
        error.contains("missing field `model_file_choices`"),
        "{error}"
    );
}

/// A kept file is read again on reopening as it was read first: a MOSFET
/// subcircuit whose card the file writes outside its body, named there in
/// another case, is still a P-channel one after a save and a reopening.
#[test]
fn a_subcircuits_card_outside_its_body_is_read_again_on_reopening() {
    use rspice_model_library::{ModelLibrary, ModelSourceContent, ModelSourcePin};
    use sha2::{Digest as _, Sha256};

    let root = std::path::Path::new("/kits/fets.lib");
    let text = ".model SI_VD VDMOS(pchan Vto=-1)\n\
                .subckt Q D G S\nM1 D G S SI_VD\n.ends Q\n\
                .subckt R D G S\nM1 D G S si_vd\n.ends R\n";
    let mut library = ProjectModelLibrary::from(&ModelLibrary::new("fets"));
    library.root_path = Some(root.to_path_buf());
    library.source_closure = vec![ModelSourcePin {
        path: root.to_path_buf(),
        digest: rspice_vocabulary::product::ContentDigest::from_bytes(
            Sha256::digest(text.as_bytes()).into(),
        ),
    }];
    library.source_contents = vec![ModelSourceContent {
        path: root.to_path_buf(),
        bytes: text.as_bytes().to_vec().into(),
    }];
    let context = ProjectExecutionContext::from_setup(SimulationSetup::new(), vec![library])
        .expect("a context with a kept file validates");
    let saved = serde_json::to_string(&context).expect("the context serializes");
    let mut restored: ProjectExecutionContext =
        serde_json::from_str(&saved).expect("the context reads back");
    restored
        .prepare_after_restore()
        .expect("the kept file is read again");

    let subcircuits = &restored.model_libraries[0].subcircuits;
    for name in ["Q", "R"] {
        let interface = subcircuits
            .values()
            .find(|interface| interface.name == name)
            .expect("the file's subcircuits are read again");
        let mosfet = interface.power_mosfet.as_ref().expect("it is one MOSFET");
        assert!(mosfet.p_channel, "{name} is still P-channel");
    }
}
