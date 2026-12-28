//! What a start finds of the RSpice before it: the session in its own file,
//! and the record all windows share. The settings folder is a temporary one.

#![cfg(not(target_arch = "wasm32"))]

use std::path::Path;

use super::project_autosave::{MemoryStorage, autosave_now, edit, parts};
use super::recovery_frames::{app_frame, offscreen, paint_until};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_workbench::workbench::framework::workbench_host::WorkbenchHost;

/// RSpice as it starts with the settings in `settings`.
fn start(settings: &Path) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state = AppState::restore_from_folder(settings);
    app.state.restore_active_schematic_from_workspace();
    app.state.open_session_project();
    app
}

/// Close RSpice as eframe does: the session is stored, then the exit.
fn close(mut app: RSpiceApp) {
    eframe::App::save(&mut app, &mut MemoryStorage::default());
    eframe::App::on_exit(&mut app);
}

fn open_project(app: &RSpiceApp) -> Option<String> {
    let path = app
        .state
        .platform
        .project_lifecycle
        .canonical_native_path()?;
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

fn says(app: &RSpiceApp, text: &str) -> bool {
    app.state
        .model
        .log_buffer
        .entries()
        .any(|entry| entry.message.contains(text))
}

/// RSpice closed with one project and ended without closing with another: the
/// next start opens the other, offers the work it had autosaved and lists
/// both. When RSpice ends with it again at once, the start after that opens
/// no project.
#[test]
fn a_start_after_a_crash_opens_the_project_that_was_open() {
    let folder = unique_temp_dir("start-after-crash");
    let settings = folder.join("settings");
    let mut app = start(&settings);
    assert!(
        app.state
            .save_project_to_path(&folder.join("first.rspiceproj"))
    );
    close(app);

    let mut app = start(&settings);
    assert_eq!(open_project(&app).as_deref(), Some("first"));
    assert!(!says(&app, "did not close properly"));
    assert!(
        app.state
            .save_project_to_path(&folder.join("second.rspiceproj"))
    );
    let saved = parts(&app);
    edit(&mut app, 1);
    let ctx = offscreen();
    autosave_now(&ctx, &mut app);
    // No session is stored and no exit runs.
    drop(app);

    let mut app = start(&settings);
    assert_eq!(open_project(&app).as_deref(), Some("second"));
    assert_eq!(parts(&app), saved);
    assert!(says(&app, "did not close properly"));
    let listed = app
        .state
        .platform
        .recent_files
        .iter()
        .filter_map(|recent| recent.path.file_stem()?.to_str())
        .collect::<Vec<_>>();
    assert_eq!(listed, ["second", "first"]);
    let asked = paint_until(&ctx, &mut app, |text| {
        text.contains("Recover unsaved changes?")
    });
    drop(asked);
    drop(app);

    let app = start(&settings);
    assert_eq!(open_project(&app), None);
    assert!(says(&app, "ended twice without closing properly"));
    close(app);
    let app = start(&settings);
    assert!(!says(&app, "properly"), "that is over");
    close(app);
    let _ = std::fs::remove_dir_all(folder);
}

/// The untitled project a start opens on is not work: until it is edited,
/// nothing of it is unsaved, at that start and the next one. Work closed
/// without a save still is.
#[test]
fn an_untouched_project_stays_untouched_at_the_next_start() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::has_unsaved_changes_fresh;

    let folder = unique_temp_dir("untouched-start");
    let ctx = offscreen();
    for start_number in 1..=3 {
        let mut app = start(&folder);
        for _ in 0..4 {
            drop(app_frame(&ctx, &mut app, Vec::new()));
        }
        assert!(
            !has_unsaved_changes_fresh(&app.state),
            "start {start_number}"
        );
        // Its title and its tab carry no mark of unsaved work either.
        assert!(!app.title_has_unsaved_work(), "start {start_number}");
        assert!(
            !app.state.model.workspace.any_dirty(),
            "start {start_number}"
        );
        close(app);
    }
    let mut app = start(&folder);
    edit(&mut app, 1);
    assert!(app.title_has_unsaved_work());
    close(app);
    let app = start(&folder);
    assert!(has_unsaved_changes_fresh(&app.state) && app.title_has_unsaved_work());
    let _ = std::fs::remove_dir_all(folder);
}

/// A session file that ends in the middle is kept beside the new one, and the
/// Console says where.
#[test]
fn a_session_cut_short_is_kept_aside_and_the_start_says_so() {
    let folder = unique_temp_dir("session-cut-short");
    let mut app = start(&folder);
    assert!(
        app.state
            .save_project_to_path(&folder.join("amp.rspiceproj"))
    );
    close(app);
    let session = folder.join("session.json");
    let whole = std::fs::read(&session).expect("the session file");
    let cut = &whole[..whole.len() / 2];
    std::fs::write(&session, cut).expect("cut it short");

    let app = start(&folder);
    assert!(says(&app, "The previous session could not be restored"));
    let kept = std::fs::read_dir(&folder)
        .expect("listed")
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("session.json.bad-")
        })
        .expect("the damaged file is kept");
    assert_eq!(std::fs::read(kept.path()).expect("read"), cut);
    assert!(says(&app, &kept.path().display().to_string()));
    assert_eq!(
        app.state.platform.recent_files.len(),
        1,
        "they are kept apart"
    );
    close(app);
    let _ = std::fs::remove_dir_all(folder);
}

/// A close that cannot store the session says so at the next start, once.
#[test]
fn what_a_close_could_not_keep_is_said_at_the_next_start() {
    let folder = unique_temp_dir("close-not-kept");
    let app = start(&folder);
    let session = folder.join("session.json");
    std::fs::create_dir(&session).expect("in the way of the session file");
    close(app);
    std::fs::remove_dir(&session).expect("out of the way");

    let app = start(&folder);
    assert!(says(
        &app,
        "The layout and the open documents could not be kept"
    ));
    close(app);
    let app = start(&folder);
    assert!(!says(&app, "could not be kept"));
    close(app);
    let _ = std::fs::remove_dir_all(folder);
}
