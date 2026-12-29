//! Two setups of one test, the second edited the way each page edits it:
//! every edit is a row under its page, standing as it does, and nothing set
//! alike is listed until every setting is asked for.

use super::*;
use crate::design_variable::DesignVariable;
use crate::design_variable_quantity::DesignVariableQuantity;
use crate::plan_model::SimulationPlan;
use crate::plan_payload::SimulationPlanPayloadRecord;
use crate::saved_output::{SavedOutput, SavedOutputCompatibility};
use crate::setup_document::SimulationSetupDocument;
use rspice_vocabulary::product::DesignVariableId;

fn variable(name: &str, expression: &str) -> DesignVariable {
    DesignVariable {
        id: DesignVariableId::new(),
        revision: Default::default(),
        name: name.to_owned(),
        expression: expression.to_owned(),
        quantity: DesignVariableQuantity::Resistance,
        description: String::new(),
        allowed_range: None,
        tunable: false,
    }
}

/// A test with one transient, the variable `rload` and the output `V(out)`.
fn setup() -> TestSetup {
    setup_sharing(Vec::new())
}

/// [`setup`] in a project that shares the variables `shared`.
fn setup_sharing(shared: Vec<DesignVariable>) -> TestSetup {
    let mut document = SimulationSetupDocument {
        shared_variables: shared,
        ..SimulationSetupDocument::default()
    };
    let plan = SimulationPlan::new();
    let test = plan.id();
    document.analysis_plan = Some(plan);
    let payload = SimulationPlanPayload {
        design_variables: vec![variable("rload", "1k")],
        saved_outputs: vec![
            SavedOutput::new("V(out)", "V(out)", SavedOutputCompatibility::default())
                .expect("a valid output"),
        ],
        ..SimulationPlanPayload::default()
    };
    TestSetup::of(
        &document,
        &[SimulationPlanPayloadRecord {
            plan_id: test,
            payload,
        }],
        test,
    )
    .expect("the open test exports")
}

/// `setup` with the first field named `key` anywhere in it set to `value`.
fn with_field(setup: &TestSetup, key: &str, value: Value) -> TestSetup {
    fn set(node: &mut Value, key: &str, value: &Value) -> bool {
        match node {
            Value::Object(fields) => {
                if let Some(field) = fields.get_mut(key) {
                    *field = value.clone();
                    return true;
                }
                fields.values_mut().any(|field| set(field, key, value))
            }
            Value::Array(items) => items.iter_mut().any(|item| set(item, key, value)),
            _ => false,
        }
    }
    let mut written = serde_json::to_value(setup).expect("the setup writes");
    assert!(set(&mut written, key, &value), "no field {key}");
    serde_json::from_value(written).expect("the edited setup reads")
}

/// The analysis line a page shows, here its stop time alone.
fn stop_line(instance: &AnalysisInstance, _: f64) -> String {
    serde_json::to_value(instance.draft())
        .ok()
        .and_then(|draft| {
            fn find(node: &Value) -> Option<String> {
                match node {
                    Value::Object(fields) => fields
                        .get("stop")
                        .and_then(Value::as_str)
                        .map(|stop| format!("to {stop}"))
                        .or_else(|| fields.values().find_map(find)),
                    _ => None,
                }
            }
            find(&draft)
        })
        .unwrap_or_default()
}

/// What a variable's value comes to, by its name, in each of two setups.
type Values<'a> = (
    &'a dyn Fn(&str) -> Option<String>,
    &'a dyn Fn(&str) -> Option<String>,
);

fn rows(first: &TestSetup, second: &TestSetup, values: Values<'_>, all: bool) -> Vec<SettingRow> {
    setting_rows(
        &SetupSide {
            setup: first,
            value: values.0,
            stimulus: &stored_names,
        },
        &SetupSide {
            setup: second,
            value: values.1,
            stimulus: &stored_names,
        },
        &stop_line,
        all,
    )
}

fn silent(_: &str) -> Option<String> {
    None
}

/// A choice's source and stimulus by the names it was made under.
fn stored_names(choice: &StimulusChoice) -> (String, String) {
    (choice.source_name.clone(), choice.stimulus_name.clone())
}

/// `(page, setting, standing)` of each row.
fn standings(rows: &[SettingRow]) -> Vec<(&str, &str, Standing)> {
    rows.iter()
        .map(|row| (GROUPS[row.group], row.setting.as_str(), row.standing()))
        .collect()
}

#[test]
fn a_setup_sets_everything_as_itself_and_all_of_it_reads_alike() {
    let setup = setup();
    assert_eq!(rows(&setup, &setup, (&silent, &silent), false), []);
    assert!(!differ(&setup, &setup));
    let every = rows(&setup, &setup, (&silent, &silent), true);
    assert!(every.len() > 20, "{every:?}");
    assert!(every.iter().all(|row| row.standing() == Standing::Same));
    // A stored choice reads as words, not as the name it is stored under.
    assert!(
        every
            .iter()
            .any(|row| row.setting.ends_with("runs at")
                && row.first.as_deref() == Some("all points")),
        "{every:#?}"
    );
    // Every page with settings is there, in the order a test is set up.
    let pages = every.iter().map(|row| row.group).collect::<Vec<_>>();
    assert!(pages.is_sorted(), "{pages:?}");
    for page in [
        "Analyses",
        "Variables",
        "Outputs",
        "Corners & sweeps",
        "Options",
    ] {
        assert!(
            every.iter().any(|row| GROUPS[row.group] == page),
            "{page}: {every:?}"
        );
    }
}

#[test]
fn each_kind_of_difference_is_a_row_under_its_page() {
    let ran = setup();
    let mut now = with_field(&ran, "reltol", serde_json::json!(5e-4));
    now = with_field(&now, "stop", Value::from("2u"));
    now = with_field(&now, "temperature_celsius", serde_json::json!(85.0));
    now.payload.design_variables[0].expression = "2k".to_owned();
    now.payload.design_variables.push(variable("cload", "1p"));
    now.payload.saved_outputs.clear();
    let ran_values = |name: &str| (name == "rload").then(|| "1 kΩ".to_owned());
    let now_values = |name: &str| match name {
        "rload" => Some("2 kΩ".to_owned()),
        "cload" => Some("1 pF".to_owned()),
        _ => None,
    };
    let differences = rows(&ran, &now, (&ran_values, &now_values), false);
    assert_eq!(
        standings(&differences),
        [
            ("Analyses", "Transient", Standing::Changed),
            ("Variables", "rload", Standing::Changed),
            ("Variables", "rload · value", Standing::Changed),
            ("Variables", "cload", Standing::OnlySecond),
            ("Outputs", "V(out)", Standing::OnlyFirst),
            (
                "Corners & sweeps",
                "Reference temperature",
                Standing::Changed
            ),
            ("Options", "reltol", Standing::Changed),
        ],
        "{differences:#?}"
    );
    let analysis = &differences[0];
    assert_eq!(analysis.first.as_deref(), Some("to 1m"));
    assert_eq!(analysis.second.as_deref(), Some("to 2u"));
    assert!(differ(&ran, &now));
}

/// A field of an analysis its line does not show is listed on its own; one
/// the line shows is not listed twice.
#[test]
fn an_analysis_field_its_line_does_not_show_is_listed_and_one_it_shows_is_not_twice() {
    let ran = setup();
    let now = with_field(&ran, "uic", Value::Bool(true));
    let differences = rows(&ran, &now, (&silent, &silent), false);
    assert_eq!(differences.len(), 1, "{differences:#?}");
    assert_eq!(GROUPS[differences[0].group], "Analyses");
    assert!(
        differences[0].setting.starts_with("Transient · ")
            && differences[0].setting.ends_with("uic"),
        "{differences:#?}"
    );
    assert_eq!(differences[0].first.as_deref(), Some("off"));
    assert_eq!(differences[0].second.as_deref(), Some("on"));
    assert!(differ(&ran, &now));

    let stopped = with_field(&ran, "stop", Value::from("2u"));
    let differences = rows(&ran, &stopped, (&silent, &silent), false);
    assert_eq!(
        standings(&differences),
        [("Analyses", "Transient", Standing::Changed)]
    );
}

/// Identities and revisions count edits; they are not settings.
#[test]
fn an_edit_taken_back_leaves_nothing_to_list() {
    let ran = setup();
    let now = with_field(&ran, "revision", serde_json::json!(9));
    assert!(!differ(&ran, &now));
    assert_eq!(rows(&ran, &now, (&silent, &silent), false), []);
}

/// A shared variable the test reads is one of its variables, as its run
/// reads it; one the test sets itself is read as the test sets it.
#[test]
fn a_shared_variable_the_test_reads_is_compared_as_one_of_its_variables() {
    let ran = setup_sharing(vec![variable("vdd", "1.8"), variable("rload", "5k")]);
    assert_eq!(
        ran.shared_variables
            .iter()
            .map(|shared| shared.name.as_str())
            .collect::<Vec<_>>(),
        ["vdd"],
        "the test sets rload itself"
    );
    let now = setup_sharing(vec![variable("vdd", "3.3"), variable("rload", "5k")]);
    let differences = rows(&ran, &now, (&silent, &silent), false);
    assert_eq!(
        standings(&differences),
        [("Variables", "vdd", Standing::Changed)],
        "{differences:#?}"
    );
    assert_eq!(differences[0].first.as_deref(), Some("1.8"));
    assert_eq!(differences[0].second.as_deref(), Some("3.3"));
}

/// A run computes as its test now would while only what is read from a run
/// after it has changed: its outputs, and the checks on them.
#[test]
fn an_output_changed_since_leaves_a_run_computing_alike() {
    let ran = setup();
    let mut now = ran.clone();
    now.payload.saved_outputs.clear();
    assert!(differ(&ran, &now));
    assert!(compute_alike(&ran, &now));
    let now = with_field(&now, "reltol", serde_json::json!(5e-4));
    assert!(!compute_alike(&ran, &now));
}

/// A choice is compared by its source and its stimulus, never by the names
/// they had when it was made: renaming either since a run leaves the run
/// computing alike; choosing another stimulus does not.
#[test]
fn a_choice_renamed_since_leaves_a_run_computing_alike() {
    use rspice_design_model::cell_view::CellViewRef;
    use rspice_design_model::stimulus::{StimulusChoice, StimulusId, TestbenchSource};

    let chirp = StimulusId::new();
    let choice = |stimulus: StimulusId, source_name: &str, stimulus_name: &str| StimulusChoice {
        source: TestbenchSource {
            cell_view: CellViewRef::new("work", "bench", "schematic"),
            component: 41,
        },
        stimulus,
        source_name: source_name.to_owned(),
        stimulus_name: stimulus_name.to_owned(),
    };
    let mut ran = setup();
    ran.payload.stimulus_choices = vec![choice(chirp, "VIN", "vin_chirp")];
    let mut renamed = ran.clone();
    renamed.payload.stimulus_choices = vec![choice(chirp, "VDRIVE", "drive_chirp")];
    assert!(compute_alike(&ran, &renamed));
    let mut other = ran.clone();
    other.payload.stimulus_choices = vec![choice(StimulusId::new(), "VIN", "vin_chirp")];
    assert!(!compute_alike(&ran, &other));
}

/// The cell a test simulates is listed as a setting of it, and left to the
/// circuits to compare: a cell renamed since a run is the circuit it ran.
#[test]
fn the_cell_a_test_simulates_is_listed_and_not_judged() {
    use rspice_design_model::cell_view::CellViewRef;

    let ran = setup();
    let mut now = ran.clone();
    now.document.simulated_cell = Some(CellViewRef::new("work", "bench", "schematic"));
    assert!(differ(&ran, &now));
    let rows = differences(&ran, &now);
    let [row] = rows.as_slice() else {
        panic!("one setting differs: {rows:?}");
    };
    assert_eq!(row.setting, "Simulates");
    assert_eq!(row.first.as_deref(), Some("the project's top cell"));
    assert_eq!(row.second.as_deref(), Some("work/bench/schematic"));
    assert!(compute_alike(&ran, &now));
}

/// A Save tick turned on an output the run held makes a rerun keep other
/// signals, so the run no longer computes and keeps what its test would.
/// An output added since is read from the run whatever its tick says.
#[test]
fn a_save_tick_turned_since_leaves_a_run_computing_otherwise() {
    let ran = setup();
    let mut now = ran.clone();
    let output = &mut now.payload.saved_outputs[0];
    output.save = !output.save;
    assert!(!compute_alike(&ran, &now));

    let mut added = ran.clone();
    let mut margin = added.payload.saved_outputs[0].clone();
    margin.id = rspice_vocabulary::product::SavedOutputId::new();
    margin.name = "margin".to_owned();
    added.payload.saved_outputs.push(margin);
    assert!(compute_alike(&ran, &added), "an output added since");
    added.payload.saved_outputs[1].save = !added.payload.saved_outputs[1].save;
    assert!(
        compute_alike(&ran, &added),
        "the Save tick of an output the run never held"
    );
}

/// Corners & sweeps is compared as its page names it: a row and a corner by
/// their own names, switched on or off, and a corner's value by its row's
/// name, never by the fields the setup stores them under.
#[test]
fn corners_and_sweeps_read_as_the_page_names_them() {
    use crate::run_set::{RunSetAction, RunSetDimensionKind, RunSetState, dispatch};
    fn set(state: &mut RunSetState, row_on: bool, corner_on: bool, hot: &str) {
        let row = state.dimensions[0].id.clone();
        let corner = state.corners[0].id.clone();
        for action in [
            RunSetAction::SetEnabled {
                id: row.clone(),
                enabled: row_on,
            },
            RunSetAction::SetCornerEnabled {
                id: corner.clone(),
                enabled: corner_on,
            },
            RunSetAction::SetCornerValue {
                id: corner,
                dimension_id: row,
                text: hot.to_owned(),
            },
        ] {
            dispatch(state, action);
        }
    }
    let mut ran = setup();
    let state = &mut ran.document.run_set;
    dispatch(
        state,
        RunSetAction::AddDimension(RunSetDimensionKind::Temperature),
    );
    dispatch(
        state,
        RunSetAction::AddCorner {
            name: "slow".to_owned(),
        },
    );
    let mut now = ran.clone();
    set(&mut ran.document.run_set, true, true, "125");
    set(&mut now.document.run_set, false, false, "150");

    let differences = rows(&ran, &now, (&silent, &silent), false);
    let listed = differences
        .iter()
        .map(|row| {
            (
                GROUPS[row.group],
                row.setting.as_str(),
                row.first.as_deref(),
                row.second.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            (
                "Corners & sweeps",
                "Temperature",
                Some("switched on"),
                Some("switched off")
            ),
            (
                "Corners & sweeps",
                "Corner slow",
                Some("switched on"),
                Some("switched off")
            ),
            (
                "Corners & sweeps",
                "Corner slow · Temperature",
                Some("125"),
                Some("150")
            ),
        ],
        "{differences:#?}"
    );
}
