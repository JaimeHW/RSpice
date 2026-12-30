//! A file imported into a stimulus is read and checked beside the window.
//!
//! The engine's loader reads the whole of a picked table to check it, and
//! the project keeps a copy of it, so a large file, or one on a slow share,
//! would hold the window for as long as both take. These hold the import's
//! work where it stands and draw whole frames meanwhile.

use std::time::Duration;

use egui::accesskit::Role;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_services::workbench::results_job::hold_jobs_for_tests;
use rspice_app_state::state::stimulus_library::definition::{
    StimulusFamily, StimulusId, StimulusKind,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::localization::{MessageCatalog, MessageId, UiTextLocale};

use super::super::replay::{Control, Replay};
use crate::workbench::RSpiceApp;

/// A File stimulus on screen in the Stimulus Library, and its id.
fn file_stimulus_in_front() -> (Replay, StimulusId) {
    let mut replay = Replay::of(RSpiceApp::test_instance());
    let state = &mut replay.app.state;
    let held = state
        .model
        .workspace
        .content
        .stimulus_library
        .new_definition(StimulusFamily::PwlFile, StimulusKind::Voltage)
        .expect("a File stimulus");
    let (id, name) = (held.id(), held.name().to_owned());
    state.design.selected_stimulus_definition = Some(name);
    state.workbench.activate(Workspace::Stimulus);
    (replay, id)
}

/// The button at the end of the file's field, as the catalogue names it.
fn choose_file() -> String {
    MessageCatalog::new(UiTextLocale::EnglishUnitedStates)
        .text(MessageId::StimulusChooseFile)
        .to_string()
}

/// The bytes the stimulus `id` stores, if it stores any.
fn stored(replay: &Replay, id: StimulusId) -> Option<Vec<u8>> {
    replay
        .app
        .state
        .model
        .workspace
        .content
        .stimulus_library
        .get(id)
        .and_then(|held| held.data_file.as_ref())
        .map(|file| file.bytes().to_vec())
}

/// Whether `control` states `text`: a button by its name, a label by its
/// value.
fn says(control: &Control, text: &str) -> bool {
    control.label == text || control.value == text
}

/// Let the import still running, if one is, end.
fn finish_imports(replay: &Replay) {
    let running = replay.app.state.design.stimulus_imports.first().cloned();
    if let Some(import) = running {
        assert!(
            import.release_and_wait(Duration::from_secs(30)),
            "the import ended"
        );
    }
}

/// While the picked file is read and checked the stimulus is as it was and
/// the status bar says what is being imported; on the frame after the work
/// ends the stimulus stores the file, and the bar says nothing more of it.
#[test]
fn a_picked_file_is_read_beside_the_window_and_goes_in_the_frame_after() {
    let folder = unique_temp_dir("stimulus-import-beside");
    let table = folder.join("steps.csv");
    std::fs::write(&table, b"0 0\n1e-9 1\n").expect("the table is written");
    let (mut replay, id) = file_stimulus_in_front();

    hold_jobs_for_tests(true);
    script_next_choice(ScriptedChoice::Chose(table));
    replay.click(&choose_file(), Role::Button);
    let shown = replay.frames(Vec::new());
    hold_jobs_for_tests(false);
    assert_eq!(
        stored(&replay, id),
        None,
        "the stimulus took the file while it was still being read"
    );
    assert!(
        shown
            .iter()
            .any(|control| says(control, "Importing steps.csv")),
        "the status bar says what is being imported"
    );

    finish_imports(&replay);
    let shown = replay.frames(Vec::new());
    assert_eq!(
        stored(&replay, id).as_deref(),
        Some(&b"0 0\n1e-9 1\n"[..]),
        "the frame after the work ends, the stimulus stores the file"
    );
    assert!(
        !shown
            .iter()
            .any(|control| says(control, "Importing steps.csv")),
        "and the status bar no longer says it is importing"
    );
    std::fs::remove_dir_all(folder).ok();
}

/// A file the engine would not read is refused with one notice that says
/// why, and the stimulus is left as it was.
#[test]
fn a_refused_file_says_why_in_a_notice() {
    let folder = unique_temp_dir("stimulus-import-refused");
    let junk = folder.join("capture.bin");
    std::fs::write(&junk, [0x52, 0x49, 0xff, 0xfe]).expect("the file is written");
    let (mut replay, id) = file_stimulus_in_front();

    script_next_choice(ScriptedChoice::Chose(junk));
    replay.click(&choose_file(), Role::Button);
    replay.frames(Vec::new());
    finish_imports(&replay);
    replay.frames(Vec::new());
    let notices = replay.app.state.raised_notices();
    assert!(
        matches!(
            notices.as_slice(),
            [(title, why)] if title == "Stimulus unchanged"
                && why.starts_with("'capture.bin' was not imported: ")
        ),
        "{notices:?}"
    );
    assert_eq!(stored(&replay, id), None, "the stimulus is as it was");
    std::fs::remove_dir_all(folder).ok();
}
