//! A source following a data-file stimulus is written one way: the run's deck
//! and the deck the Netlist workspace exports carry the same line for it and
//! refuse it for the same reason; and a recording imported as a Wave file
//! plays the channel chosen.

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

/// The recording's frame rate: a frame every 100 µs.
const RATE: u32 = 10_000;
/// Its left channel, as 16-bit codes.
const LEFT: [i16; 6] = [1000, 2000, 3000, 4000, 5000, 6000];
/// Its right channel, as 16-bit codes: the tune the source is set to play.
const RIGHT: [i16; 6] = [0, 8192, -16384, 24576, 4096, -8192];

/// A 16-bit stereo PCM recording of [`LEFT`] and [`RIGHT`] at [`RATE`],
/// written byte by byte as a recorder writes one.
fn recording() -> Vec<u8> {
    let data = (LEFT.len() * 4) as u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for (left, right) in LEFT.iter().zip(RIGHT) {
        bytes.extend_from_slice(&left.to_le_bytes());
        bytes.extend_from_slice(&right.to_le_bytes());
    }
    bytes
}

/// What `waveform` reads at `time`, between the run's points as the run
/// draws it.
fn reading_at(times: &[f64], waveform: &[f64], time: f64) -> f64 {
    let after = times.partition_point(|at| *at < time);
    match times.get(after) {
        Some(at) if (at - time).abs() <= 1e-12 => waveform[after],
        Some(at) if after > 0 => {
            let before = times[after - 1];
            let share = (time - before) / (at - before);
            waveform[after - 1] + share * (waveform[after] - waveform[after - 1])
        }
        _ => panic!("the run does not reach {time}"),
    }
}

/// A WAV recording imported on the Stimulus Library's File form becomes a
/// Wave file stimulus; with its right channel chosen, the drive's line plays
/// that channel and a run of the deck reads the file's own samples at each
/// frame.
#[test]
fn an_imported_recording_plays_the_channel_chosen() {
    use crate::feature_tests::replay::Replay;
    use egui::accesskit::Role;
    use rspice_app_design::workbench::state::stimulus_editor::read_field;
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};

    let folder =
        rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("stimulus-recording");
    let take = folder.join("take.wav");
    std::fs::write(&take, recording()).expect("the recording");

    let mut app = rc();
    let wave = StimulusDefinition::new("bench_wave", ComponentType::VoltageSourcePwlFile, || 42)
        .expect("a stimulus");
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    wave.use_on(drive).expect("the drive uses the stimulus");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(wave)
        .expect("the library takes it");
    app.state.sync_active_schematic_to_workspace();
    let project = folder.join("bench");
    std::fs::create_dir_all(&project).expect("the project's folder");
    assert!(
        app.state
            .save_project_to_path(&project.join("bench.rspiceproj")),
        "the project saves"
    );
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("bench_wave".to_owned());
    let mut replay = Replay::of(app);
    replay.frames(Vec::new());

    let held = |replay: &Replay, field: &str| {
        let library = &replay.app.state.model.workspace.content.stimulus_library;
        read_field(library.by_name("bench_wave").expect("the stimulus"), field)
    };
    script_next_choice(ScriptedChoice::Chose(take.clone()));
    replay.click("Import file\u{2026}", Role::Button);
    let started = std::time::Instant::now();
    while held(&replay, "chan").is_empty() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the recording was not imported: {:?}",
            replay
                .app
                .state
                .workbench
                .prompt
                .as_ref()
                .map(|prompt| &prompt.text)
        );
        replay.frames(Vec::new());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        held(&replay, "chan"),
        "0",
        "a recording opens on its first channel"
    );

    replay.click("Channel", Role::ComboBox);
    replay.click("1 \u{b7} right", Role::Button);
    assert_eq!(held(&replay, "chan"), "1", "the right channel is chosen");

    let deck = run_deck(&replay.app).expect("the run's deck");
    let line = deck
        .lines()
        .find(|line| line.starts_with("VIN "))
        .expect("the drive's line");
    assert!(
        line.contains(" WAVEFILE=") && line.ends_with(" CHAN=1"),
        "{deck}"
    );
    let words = line.split_whitespace().collect::<Vec<_>>();
    assert_eq!(words[2], "0", "the drive is grounded: {line}");

    let netlist = rspice_core::Netlist::parse(&deck).expect("the deck parses");
    let run = rspice_core::Engine::default()
        .run_tran(&netlist, 500e-6, 1e-6)
        .unwrap_or_else(|error| panic!("the run: {error}\n{deck}"));
    let node = run
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(words[1]))
        .expect("the drive's node is kept");
    for (frame, code) in RIGHT.iter().enumerate() {
        let time = frame as f64 / f64::from(RATE);
        let read = reading_at(&run.time, &run.voltages[node], time);
        let sample = f64::from(*code) / 32768.0;
        assert!(
            (read - sample).abs() < 1e-9,
            "frame {frame} at {time} s reads {read}, the file holds {sample}"
        );
    }
    let _ = std::fs::remove_dir_all(&folder);
}
