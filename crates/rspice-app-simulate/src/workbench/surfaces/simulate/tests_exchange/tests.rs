//! Export setup and Import setup over the real store, the file's text
//! standing in for the file: a setup comes back whole whatever its size,
//! named after the file, and what cannot be read is left out and said.

use super::*;
use crate::state::model_library::ModelFileChoice;
use crate::state::{DesignVariable, DesignVariableQuantity};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

fn harness() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    let first = open(&harness.model);
    harness.model.rename_test(first, "ota_ac").unwrap();
    harness
}

fn open(model: &Model) -> SimulationPlanId {
    model.sim_setup.stable_analysis_plan().unwrap().id()
}

fn variable(index: usize) -> DesignVariable {
    DesignVariable::new(
        format!("W{index}"),
        format!("{index}p"),
        DesignVariableQuantity::Capacitance,
        "x".repeat(200),
        None,
        false,
    )
    .unwrap()
}

/// A setup comes back as a new test with everything it held, named after
/// the file and numbered past the names taken, however large the file.
#[test]
fn an_exported_setup_imports_whole_whatever_its_size() {
    let mut harness = harness();
    let first = open(&harness.model);
    let content = &mut harness.model.workspace.content;
    content.migrate_active_plan_data(first);
    let payload = content.plan_data_mut(first).unwrap();
    payload.design_variables = (0..25_000).map(variable).collect();
    harness.model.sim_setup.options.reltol = 4e-3;

    let text = export_test_setup(&harness.model, first).unwrap();
    assert!(text.len() > 4 * 1024 * 1024, "{} bytes", text.len());
    let unread = import_test_setup(&mut harness.cx(), "ota_ac", &text).unwrap();
    assert_eq!(unread, Vec::<String>::new());

    let imported = open(&harness.model);
    assert_ne!(imported, first);
    assert_eq!(
        harness.model.sim_setup.active_plan_name().as_str(),
        "ota_ac 2"
    );
    assert_eq!(harness.model.sim_setup.options.reltol, 4e-3);
    let variables = &harness
        .model
        .workspace
        .content
        .plan_data(imported)
        .unwrap()
        .design_variables;
    assert_eq!(variables.len(), 25_000);
    assert_eq!(variables[24_999].expression, "24999p");
    assert!(
        super::super::tests_compare::test_differences(&harness.model, first, imported)
            .unwrap()
            .is_empty(),
        "the import sets everything as the export did"
    );

    harness.model.undo_simulation_setup().unwrap().unwrap();
    assert_eq!(harness.model.sim_setup.plan_count(), 1, "one Undo step");
}

/// The file carries the shared variables the test reads. Imported where the
/// project shares the same value, the test reads the project's; where the
/// project shares another value or none, the test keeps the file's as its
/// own, so it runs as it was written.
#[test]
fn a_setup_keeps_the_shared_values_its_test_read() {
    let shared = |name: &str, value: &str| {
        DesignVariable::new(
            name,
            value,
            DesignVariableQuantity::Voltage,
            "",
            None,
            false,
        )
        .unwrap()
    };
    let mut harness = harness();
    let first = open(&harness.model);
    harness
        .model
        .edit_shared_variables("adding the shared variables", |list| {
            list.push(shared("VDD", "1.8"));
            list.push(shared("VCM", "0.9"));
            Ok(())
        })
        .unwrap();
    let text = export_test_setup(&harness.model, first).unwrap();
    assert!(text.contains("\"shared_variables\""), "{text}");

    harness
        .model
        .edit_shared_variables("editing the shared variable VCM", |list| {
            list[1].expression = "0.6".to_owned();
            Ok(())
        })
        .unwrap();
    import_test_setup(&mut harness.cx(), "ota_ac", &text).unwrap();
    let imported = open(&harness.model);
    let own = harness
        .model
        .workspace
        .content
        .plan_data(imported)
        .unwrap()
        .design_variables
        .iter()
        .map(|variable| (variable.name.as_str(), variable.expression.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(own, [("VCM", "0.9")], "VDD is read from the project");
    assert_eq!(
        harness.model.sim_setup.shared_variables[1].expression,
        "0.6"
    );
}

/// What a file holds that cannot be read, and a choice about a model file
/// this project does not hold, are left out and said; the rest comes in.
#[test]
fn what_cannot_be_read_is_left_out_and_said() {
    let mut harness = harness();
    let first = open(&harness.model);
    let content = &mut harness.model.workspace.content;
    content.migrate_active_plan_data(first);
    let pages = content.plan_data_mut(first).unwrap();
    pages.design_variables = vec![variable(1), variable(2)];
    pages.regression_baseline_run = Some(crate::product::RunId::new());
    let text = export_test_setup(&harness.model, first).unwrap();
    let mut file: Value = serde_json::from_str(&text).unwrap();
    file["pages"]["design_variables"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({ "not": "a variable" }));
    file["test"]["model_file_choices"] = serde_json::to_value(vec![ModelFileChoice {
        file: "foundry-models".to_owned(),
        enabled: true,
        sections: vec!["TT".to_owned()],
    }])
    .unwrap();
    file["test"]["options"] = serde_json::json!("unreadable");

    let unread = import_test_setup(&mut harness.cx(), "bias", &file.to_string()).unwrap();
    assert_eq!(
        unread,
        [
            "The solver options could not be read.",
            "1 of the 3 variables could not be read.",
            "The model file foundry-models is not in this project, so the test's choice for it was left out.",
            "The reference run is a run of the exported test, so it was left out; choose one in Verify after this test has run.",
        ]
    );
    let imported = open(&harness.model);
    assert_eq!(harness.model.sim_setup.active_plan_name().as_str(), "bias");
    assert_eq!(
        harness
            .model
            .workspace
            .content
            .plan_data(imported)
            .unwrap()
            .design_variables
            .len(),
        2
    );
    assert!(harness.model.sim_setup.model_file_choices.is_empty());
}

/// A file that is not a test setup is refused, and the project keeps its
/// tests.
#[test]
fn a_file_that_is_not_a_setup_is_refused() {
    let mut harness = harness();
    for (text, said) in [
        ("not json", "does not read as JSON"),
        (
            r#"{"format":"rspice.schematic"}"#,
            "not an RSpice test setup",
        ),
        (
            r#"{"format":"rspice.test-setup","version":99}"#,
            "newer RSpice",
        ),
        (
            r#"{"format":"rspice.test-setup","version":1}"#,
            "no analyses",
        ),
    ] {
        let refused = import_test_setup(&mut harness.cx(), "x", text).unwrap_err();
        assert!(refused.contains(said), "{refused}");
    }
    assert_eq!(harness.model.sim_setup.plan_count(), 1);
}
