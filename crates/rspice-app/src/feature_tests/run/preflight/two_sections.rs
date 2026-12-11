//! Two sections of one model file read together that write one card two
//! ways: the run check refuses them once, on the Models card or on the
//! file's row of the run set, whichever the run reads them from.

use super::*;
use rspice_simulation_contract::run_set::RunSetAction;

/// A model file whose `TT` and `SS` sections each write `nch` and `nlow`
/// their own way, and `pch` with the same text, as a card both include
/// would be.
const TWO_WAYS: &[u8] = b"\
.lib TT
.model nch NMOS (LEVEL=1 KP=1e-3)
.model nlow NMOS (LEVEL=1 KP=5e-4)
.model pch PMOS (LEVEL=1 KP=4e-4)
.endl TT
.lib SS
.model nch NMOS (LEVEL=1 KP=8e-4)
.model nlow NMOS (LEVEL=1 KP=4e-4)
.model pch PMOS (LEVEL=1 KP=4e-4)
.endl SS
";

#[test]
fn two_sections_that_write_one_card_two_ways_are_one_models_row() {
    use rspice_app_state::state::model_library::ModelFileChoice;

    let mut state = AppState::default();
    disable_global_process_axis(&mut state);
    let name = state
        .model
        .model_library_manager
        .load_library_bytes("two_ways.lib", TWO_WAYS.to_vec(), None)
        .expect("the fixture source parses");
    let models = |state: &AppState| -> Vec<PreflightIssue> {
        collect_report(state)
            .blockers
            .into_iter()
            .filter(|issue| issue.check == "Models")
            .collect()
    };

    // Read alone, either section defines each card once.
    state.model.sim_setup.model_file_choices = vec![ModelFileChoice {
        file: name.clone(),
        enabled: true,
        sections: vec!["SS".to_owned()],
    }];
    assert_eq!(models(&state), Vec::new());

    state.model.sim_setup.model_file_choices[0].sections = vec!["TT".to_owned(), "SS".to_owned()];
    let refused = models(&state);
    assert_eq!(
        refused.len(),
        1,
        "one row for the two sections: {refused:?}"
    );
    // The file is named alone, as the Models card names it.
    let path = state.model.plan_model_file(&name);
    let file = path.rsplit(['/', '\\']).next().unwrap_or(&path);
    assert_eq!(
        refused[0].observed,
        format!("TT and SS in {file} both define nch and 1 more card. Choose one of them.")
    );
    assert_eq!(
        refused[0].remediation,
        PreflightRemediation::PlanModels {
            library: Some(name.clone())
        }
    );

    // A point of the run set that reads both is refused on the file's row,
    // and the Models card's choice, which no point then reads, is not.
    let run_set = &mut state.model.sim_setup.run_set;
    let apply = |run_set: &mut rspice_simulation_contract::run_set::RunSetState,
                 action: RunSetAction| {
        let transaction = rspice_simulation_contract::run_set::dispatch(run_set, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.receipt);
    };
    apply(
        run_set,
        RunSetAction::AddDimension(
            rspice_simulation_contract::run_set::RunSetDimensionKind::ModelSection,
        ),
    );
    let row = run_set
        .dimensions
        .last()
        .expect("the file's row")
        .id
        .clone();
    for action in [
        RunSetAction::SetTarget {
            id: row.clone(),
            text: name.clone(),
        },
        RunSetAction::SetValues {
            id: row.clone(),
            text: "TT + SS".to_owned(),
        },
    ] {
        apply(run_set, action);
    }
    let refused = models(&state);
    assert_eq!(refused.len(), 1, "one row for the point: {refused:?}");
    assert_eq!(
        refused[0].remediation,
        PreflightRemediation::RunSet {
            dimension: Some(row),
            mode: state.model.sim_setup.run_set.mode,
        }
    );
}
