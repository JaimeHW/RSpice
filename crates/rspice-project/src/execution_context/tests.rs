//! What the execution context keeps, and how it refuses what it cannot read.

use super::*;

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

/// The project's model files and each test's choices on them are saved and
/// read back as they were; both are required, and a file listed twice is
/// refused.
#[test]
fn the_model_files_and_each_tests_choices_are_saved() {
    use rspice_model_library::{KeptModelFile, KeptModelSource, ModelFileChoice, ProjectModelFile};

    let mut setup = SimulationSetup::new();
    setup.model_file_choices = vec![ModelFileChoice {
        file: "kit".to_owned(),
        enabled: true,
        sections: vec!["typical".to_owned()],
    }];
    let mut context = ProjectExecutionContext::from_setup(setup, Vec::new(), Vec::new(), None)
        .expect("a context with choices validates");
    context.model_files = vec![
        ProjectModelFile {
            name: "vendor".to_owned(),
            kept: KeptModelFile::Copied {
                sources: vec![KeptModelSource {
                    path: "vendor.lib".to_owned(),
                    bytes: b".model Q1 NPN(BF=200)\n".to_vec(),
                }],
            },
        },
        ProjectModelFile {
            name: "kit".to_owned(),
            kept: KeptModelFile::Linked {
                path: "$PDK/models/sm141064.ngspice".to_owned(),
            },
        },
    ];
    context.validate().expect("the file list validates");
    let saved = serde_json::to_value(&context).expect("the context serializes");
    let restored: ProjectExecutionContext =
        serde_json::from_value(saved.clone()).expect("the context reads back");
    assert_eq!(restored.model_files, context.model_files);
    assert_eq!(
        restored.simulation_plan.model_file_choices,
        context.simulation_plan.model_file_choices
    );

    for (path, field) in [
        (None, "model_files"),
        (Some("simulation_plan"), "model_file_choices"),
    ] {
        let mut value = saved.clone();
        let object = match path {
            Some(path) => &mut value[path],
            None => &mut value,
        };
        object
            .as_object_mut()
            .expect("an object")
            .remove(field)
            .expect("the field is written");
        let error = serde_json::from_value::<ProjectExecutionContext>(value)
            .expect_err("the field is required")
            .to_string();
        assert!(
            error.contains(&format!("missing field `{field}`")),
            "{error}"
        );
    }

    let mut twice = restored;
    let copy = twice.model_files[1].clone();
    twice.model_files.push(copy);
    assert!(twice.validate().is_err());
}
