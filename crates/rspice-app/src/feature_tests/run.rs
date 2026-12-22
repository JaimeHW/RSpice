//! The run tier's behaviour, observed through a whole session.

#[cfg(not(target_arch = "wasm32"))]
#[cfg(not(target_arch = "wasm32"))]
mod campaign;
mod completion_paths;
mod controller;
#[cfg(not(target_arch = "wasm32"))]
mod deck_edit_commit;
#[cfg(not(target_arch = "wasm32"))]
mod deck_run_as_shown;
#[cfg(not(target_arch = "wasm32"))]
mod deck_run_control;
#[cfg(not(target_arch = "wasm32"))]
mod deck_source_menu;
#[cfg(not(target_arch = "wasm32"))]
mod deck_source_plot;
#[cfg(not(target_arch = "wasm32"))]
mod drawn_exit_projects;
#[cfg(not(target_arch = "wasm32"))]
mod engine_recovery_path;
mod measurement;
mod output_contract;
pub(super) mod preflight;
mod prepared_run;
mod transient_post;
mod veriloga_project;

use crate::workbench::app_state::AppState;
use rspice_app_runs::simulation::controller::test_host::RunTestHost;

/// A new session holding a run fixture's model and runs' slot, for a case
/// that goes on from the run tier to a feature above it. The session's other
/// slots are a new session's.
fn session_of(host: RunTestHost) -> AppState {
    let mut session = AppState::default();
    session.model = host.model;
    session.runs = host.runs;
    session
}

#[test]
fn source_defaults_choose_the_first_run() {
    use crate::workbench::app::run_flow_tests::{new_project_driven_by, planned, run_to_its_end};
    use rspice_app_state::state::ComponentType;
    use rspice_simulation_contract::analysis_draft::AnalysisDraft;
    for (kind, expected) in [
        (ComponentType::VoltageSourceExp, "5u"),
        (ComponentType::CurrentSourcePwl, "10u"),
        (ComponentType::CurrentSourceAc, "ac"),
    ] {
        let mut user = new_project_driven_by(kind, "");
        if kind == ComponentType::CurrentSourceAc {
            let source = user
                .app
                .state
                .model
                .schematic
                .document()
                .components
                .iter()
                .find(|c| c.kind == kind)
                .unwrap()
                .clone();
            assert_eq!(
                rspice_design::schematic::value_label::component_value_label(&source),
                "AC: 1 A"
            );
            user.app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_only_component(source.id);
            user.settle();
            #[cfg(not(target_arch = "wasm32"))]
            super::desktop_review::capture(&mut user.app, "source-defaults");
        }
        run_to_its_end(&mut user);
        match planned(&user).as_slice() {
            [AnalysisDraft::Transient(setup)] => assert_eq!(setup.stop, expected),
            [AnalysisDraft::Ac(_)] => assert_eq!(expected, "ac"),
            other => panic!("wrong first analysis for {kind:?}: {other:?}"),
        }
        let run = &user.app.state.model.simulation.retained.runs[0];
        assert!(run.analyses.iter().all(|analysis| analysis.success));
    }
}
