//! Checkpoint exchange tests preserve project ownership and stored file identity.

use rspice_formats::monte_carlo_checkpoint as checkpoint_file;

use crate::workbench::{AppState, RSpiceApp};
use rspice_app_services::io::file_exchange;
use rspice_app_simulate::workbench::surfaces::simulate::checkpoint_exchange::{
    begin_export, begin_state_import, poll, state_import_id,
};
use rspice_app_state::state::MonteCarloCheckpointEvidence;

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn monte_carlo_checkpoint_file_actions_preserve_owner_and_project_storage() {
    let (_, bytes, _) =
        rspice_app_runs::simulation::controller::test_execution::monte_carlo::completed_checkpoint_fixture();
    let checkpoint = MonteCarloCheckpointEvidence::from_bytes(bytes).unwrap();
    let ctx = egui::Context::default();
    let mut app = RSpiceApp::test_instance();
    let directory =
        std::env::temp_dir().join(format!("rspice-mc-exchange-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("trials.rspice-mc");
    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path.clone()));
    begin_export(&ctx, &mut app.state.model, &checkpoint, "trials".into());
    poll(&ctx, &mut crate::workbench::features::cx(&mut app));
    let exported = std::fs::read_to_string(&path).unwrap();
    assert_eq!(checkpoint_file::decode(&exported).unwrap(), checkpoint);

    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path.clone()));
    begin_state_import(&ctx, &mut app.state.model);
    app.state.model.design_execution_epoch += 1;
    poll(&ctx, &mut crate::workbench::features::cx(&mut app));
    assert!(
        app.state
            .model
            .simulation
            .retained
            .imported_monte_carlo_checkpoints
            .is_empty(),
        "stale picker cannot import into a replacement design"
    );
    assert!(file_exchange::take_opened_binary(&ctx, state_import_id()).is_none());

    let before =
        rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&app.state).unwrap();
    file_exchange::script_next_choice(file_exchange::ScriptedChoice::Chose(path));
    begin_state_import(&ctx, &mut app.state.model);
    poll(&ctx, &mut crate::workbench::features::cx(&mut app));
    let after =
        rspice_app_services::workbench::lifecycle::project_lifecycle::snapshot(&app.state).unwrap();
    assert_ne!(
        before.file.simulation_results, after.file.simulation_results,
        "import invalidates cached project results"
    );
    assert!(
        before
            .file
            .simulation_results
            .imported_monte_carlo_checkpoints
            .is_empty()
    );
    assert_eq!(
        after
            .file
            .simulation_results
            .imported_monte_carlo_checkpoints
            .get(checkpoint.digest()),
        Some(&checkpoint)
    );
    let json = rspice_app_services::io::project_io::serialize_project_file(&after).unwrap();
    let restored = rspice_app_services::io::project_io::load_project_text(&json, None).unwrap();
    assert!(restored.file.simulation_results_warning.is_none());
    assert_eq!(
        restored
            .file
            .simulation_results
            .imported_monte_carlo_checkpoints
            .get(checkpoint.digest()),
        Some(&checkpoint)
    );
    // The session uses the same results projection and keeps imported inputs.
    let session = serde_json::to_string(&app.state).unwrap();
    let restored: AppState = serde_json::from_str(&session).unwrap();
    assert_eq!(
        restored
            .model
            .simulation
            .retained
            .imported_monte_carlo_checkpoints
            .get(checkpoint.digest()),
        Some(&checkpoint)
    );
    assert_eq!(file_exchange::scripted_choices_remaining(), 0);

    let journal =
        rspice_results::monte_carlo_checkpoint::StudyMonteCarloCheckpoint::from_bytes_with_limits(
            checkpoint.bytes(),
            rspice_core::ResourceLimits::default(),
            &rspice_core::NoAbort,
        )
        .unwrap();
    let inspection = journal.inspection();
    assert_eq!(inspection.successful_trials, 1);
    assert_eq!(inspection.failed_trials, 0);
    assert_eq!(inspection.ranges, ["0"]);
    assert_eq!(inspection.measurements, ["scalar:V(out)"]);
    // Durable publication also leaves its per-destination lease file. This
    // unique test directory has no other writers; remove only its plain files.
    for entry in std::fs::read_dir(&directory).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file());
        std::fs::remove_file(entry.path()).unwrap();
    }
    std::fs::remove_dir(directory).unwrap();
}
