//! A source following a data-file stimulus is written one way: the run's deck
//! and the deck the Netlist workspace exports carry the same line for it and
//! refuse it for the same reason.

use super::startup::rc;
use super::*;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::stimulus_library::definition::StimulusDefinition;

/// The RC lowpass with its drive following `bench_table`, a data-file
/// stimulus reading `file`.
fn rc_following(file: &std::path::Path) -> RSpiceApp {
    let mut app = rc();
    let mut table =
        StimulusDefinition::new("bench_table", ComponentType::VoltageSourcePwlFile, || 42)
            .expect("a stimulus");
    table.value = file.to_string_lossy().into_owned();
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    table.use_on(drive).expect("the drive uses the stimulus");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(table)
        .expect("the library takes it");
    app.state.sync_active_schematic_to_workspace();
    app
}

/// The deck the run reads.
fn run_deck(app: &RSpiceApp) -> Result<String, String> {
    rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_inspection(
        &app.state.model,
    )
    .map_err(|error| error.to_string())
}

/// The deck File ▸ Export ▸ Netlist writes.
fn exported_deck(app: &RSpiceApp) -> Result<String, Vec<String>> {
    rspice_app_code::workbench::menu_bar::netlist_export::build_menu_netlist_in(
        &app.state.model,
        app.state.workbench.messages(),
    )
    .map(|generated| generated.source)
}

/// The drive's line, and the comment naming what it follows.
fn drive_lines(deck: &str) -> Vec<&str> {
    deck.lines()
        .filter(|line| line.starts_with("VIN ") || line.starts_with("* VIN follows"))
        .collect()
}

#[test]
fn a_file_followers_exported_deck_is_the_runs_and_is_refused_for_the_same_reason() {
    let folder = std::env::temp_dir().join(format!("rspice-stimulus-deck-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a scratch folder");
    let file = folder.join("bench_table.csv");
    std::fs::write(&file, "0 0\n1e-4 1\n").expect("the table");

    let app = rc_following(&file);
    let run = run_deck(&app).expect("the run's deck");
    let exported = exported_deck(&app).expect("the exported deck");
    assert_eq!(
        drive_lines(&exported),
        drive_lines(&run),
        "{exported}\n----\n{run}"
    );
    assert!(
        drive_lines(&run).contains(&"* VIN follows stimulus bench_table"),
        "{run}"
    );

    let missing = folder.join("no_such_table.csv");
    let app = rc_following(&missing);
    let run = run_deck(&app).expect_err("the run refuses a table that is not there");
    let exported = exported_deck(&app).expect_err("so does the export");
    assert!(
        exported
            .iter()
            .any(|reason| reason.contains("no_such_table.csv") && run.contains(reason.as_str())),
        "run: {run}\nexport: {exported:?}"
    );
    let _ = std::fs::remove_dir_all(&folder);
}
