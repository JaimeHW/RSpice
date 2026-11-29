//! The states a run saved, as its row in Results saves them to files and
//! brings state files back: each file is offered under the test, the
//! analysis and the time, and the corner when the run saved the analysis at
//! several; a saved file imports as the state it holds, of either kind.

use crate::workbench::RSpiceApp;
use rspice_app_runs::simulation::controller::test_execution::{pvt, run_generated_batches};
use rspice_app_services::io::file_exchange;
use rspice_app_simulate::workbench::surfaces::simulate::{
    checkpoint_exchange, transient_checkpoint_exchange,
};
use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
use rspice_app_state::state::MonteCarloCheckpointEvidence;
use rspice_app_workbench::workbench::docks::console::runs::{saved_states, task_rows};
use rspice_app_workbench::workbench::framework::requests::{StateFile, StateFileAction};
use rspice_formats::monte_carlo_checkpoint as checkpoint_file;
use rspice_simulation_contract::tran_checkpoint::TranCheckpointDraft;

/// An application holding one run of the divider's transient across two
/// supplies and two temperatures, each point's state saved every 7 ns.
fn app_after_a_transient_that_saved_its_state() -> RSpiceApp {
    let mut draft = AnalysisDraft::for_kind(AnalysisKind::Transient);
    let AnalysisDraft::Transient(transient) = &mut draft else {
        unreachable!("a transient's draft")
    };
    transient.stop = "20n".into();
    transient.step = "1n".into();
    transient.max_step = "1n".into();
    transient.checkpoint = Some(TranCheckpointDraft {
        interval: Some("7n".into()),
        resume: Vec::new(),
    });
    let host = run_generated_batches(pvt::run_set_divider(draft, &["-40", "125"]), 1);
    let mut app = RSpiceApp::test_instance();
    app.state.model = host.model;
    app.state.runs = host.runs;
    app
}

/// Raise the run row's request, as its menu does, and let the frame answer
/// it and take what the picker brought.
fn press(app: &mut RSpiceApp, ctx: &egui::Context, action: StateFileAction) {
    app.state.workbench.outbox.push(StateFile {
        ctx: ctx.clone(),
        action,
    });
    app.after_contribution();
    checkpoint_exchange::poll(ctx, &mut crate::workbench::features::cx(app));
    transient_checkpoint_exchange::poll(ctx, &mut crate::workbench::features::cx(app));
}

#[test]
fn a_runs_states_are_offered_under_the_test_the_analysis_the_time_and_the_corner() {
    let app = app_after_a_transient_that_saved_its_state();
    let model = &app.state.model;
    let run = model.simulation.retained.runs.last().expect("the run");
    let states = saved_states(model, run);
    assert_eq!(states.len(), 4, "one state per point: {states:#?}");

    let row = &task_rows(model)[0];
    let lead = format!(
        "{}-{}-",
        row.test.replace(' ', "_"),
        row.analysis.replace(' ', "_")
    );
    let corners = [
        "TT_1.62_V_-40_C",
        "TT_1.62_V_125_C",
        "TT_1.8_V_-40_C",
        "TT_1.8_V_125_C",
    ];
    for (saved, corner) in states.iter().zip(corners) {
        let time = saved
            .stem
            .strip_prefix(&lead)
            .and_then(|rest| rest.strip_suffix(corner))
            .and_then(|rest| rest.strip_suffix('-'))
            .unwrap_or_else(|| panic!("{:?} is not {lead}<time>-{corner}", saved.stem));
        assert!(
            time.len() == 15
                && time.as_bytes()[8] == b'T'
                && time
                    .chars()
                    .enumerate()
                    .all(|(at, digit)| at == 8 || digit.is_ascii_digit()),
            "the run's start, to the second: {time:?}"
        );
        assert!(
            saved.label.starts_with(&row.analysis) && saved.label.contains(" · TT, "),
            "the menu names the analysis and its corner: {:?}",
            saved.label
        );
    }
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_saved_state_imports_back_as_the_state_it_holds_of_either_kind() {
    let mut app = app_after_a_transient_that_saved_its_state();
    let ctx = egui::Context::default();
    let (run, saved, state) = {
        let model = &app.state.model;
        let run = model.simulation.retained.runs.last().expect("the run");
        let saved = saved_states(model, run).remove(1);
        let state = run.analyses[saved.result]
            .transient_checkpoint
            .clone()
            .expect("a transient's state");
        (run.run_id, saved, state)
    };
    let directory =
        std::env::temp_dir().join(format!("rspice-state-files-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();

    let path = directory.join(format!("{}.rspice-tran", saved.stem));
    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path.clone()));
    press(
        &mut app,
        &ctx,
        StateFileAction::Export {
            run,
            result: saved.result,
        },
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        state.bytes(),
        "the file holds the state as the run saved it"
    );

    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path));
    press(&mut app, &ctx, StateFileAction::Import);
    let retained = &app.state.model.simulation.retained;
    assert_eq!(
        retained.imported_transient_checkpoints.get(state.digest()),
        Some(&state),
        "the file imports as the transient's state"
    );

    let (_, bytes, _) =
        rspice_app_runs::simulation::controller::test_execution::monte_carlo::completed_checkpoint_fixture();
    let trials = MonteCarloCheckpointEvidence::from_bytes(bytes).unwrap();
    let path = directory.join("trials.rspice-mc");
    std::fs::write(&path, checkpoint_file::encode(&trials).unwrap()).unwrap();
    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path.clone()));
    press(&mut app, &ctx, StateFileAction::Import);
    assert_eq!(
        app.state
            .model
            .simulation
            .retained
            .imported_monte_carlo_checkpoints
            .get(trials.digest()),
        Some(&trials),
        "a Monte Carlo's file imports as its trials"
    );

    std::fs::write(&path, b"not a state").unwrap();
    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path));
    press(&mut app, &ctx, StateFileAction::Import);
    assert_eq!(
        app.state
            .model
            .simulation
            .retained
            .imported_monte_carlo_checkpoints
            .iter()
            .count(),
        1,
        "a file that holds no state imports nothing"
    );
    assert_eq!(file_exchange::scripted_choices_remaining(), 0);
    std::fs::remove_dir_all(directory).unwrap();
}
