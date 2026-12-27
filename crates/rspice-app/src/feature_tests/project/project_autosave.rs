//! The open project's autosave: written off the frame while there is unsaved
//! work, and offered back once, with its time, when the session that wrote it
//! ended without saving. The session itself keeps no unsaved project work.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::recovery_frames::{app_frame, click_on, close_window, offscreen, paint_until, painted};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use rspice_app_project::workbench::project::health;
use rspice_app_project::workbench::project::library_dialogs::new_cell::create_new_cell;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_project::workbench::workflows::project_workflow::SaveRequestOutcome;
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    ProjectCheckpointReason, list,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    LifecycleSource as _, SaveScope, active_document_is_dirty, has_unsaved_changes,
    has_unsaved_changes_fresh,
};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::{CellViewRef, ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;

/// The folder the crashed session saves its project in, handed to the child
/// process that plays it.
const CRASH_FOLDER: &str = "RSPICE_TEST_CRASHED_SESSION_FOLDER";
/// Set when the crashed session's unsaved work is a new cell, not a part.
const CRASH_NEW_CELL: &str = "RSPICE_TEST_CRASHED_SESSION_NEW_CELL";
/// Set when the crashed session's unsaved work is a model written in the
/// Models workspace's editor and never saved, not a part.
const CRASH_MODEL_EDIT: &str = "RSPICE_TEST_CRASHED_SESSION_MODEL_EDIT";
/// The text of the model the crashed session leaves unsaved in the editor.
const CRASH_MODEL_TEXT: &str = ".model dcrash D(is=10f cjo=2e-14 n=1.05)";
const PROJECT: &str = "amp.rspiceproj";

/// The points read off a datasheet that the crashed session gave the model.
fn crash_points() -> rspice_model_library::DatasheetCurve {
    let axis = |quantity: &str, unit: &str| rspice_model_library::DatasheetAxis {
        quantity: quantity.to_owned(),
        unit: unit.to_owned(),
    };
    rspice_model_library::DatasheetCurve {
        x: axis("VF", "V"),
        y: axis("IF", "mA"),
        conditions: Vec::new(),
        points: vec![(0.6, 1.0), (0.7, 12.0)],
    }
}

pub(super) fn edit(app: &mut RSpiceApp, index: i32) {
    app.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Capacitor, Point::new(40 * index, 0));
    });
}

pub(super) fn parts(app: &RSpiceApp) -> usize {
    app.state
        .model
        .schematic
        .editor_ref()
        .design
        .document()
        .components
        .len()
}

/// Paint frames until `done` holds of the application.
fn frames_until(ctx: &egui::Context, app: &mut RSpiceApp, done: impl Fn(&RSpiceApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(app) {
        assert!(Instant::now() < deadline, "never came about");
        app_frame(ctx, app, Vec::new());
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The session the crash tests end: it saves a project, adds a part (or,
/// asked to, creates a new cell, or writes a model in the editor and leaves
/// it unsaved), lets the autosave interval pass and, once the autosave is on
/// disk, stops the process as a crash would, cleaning nothing up. Run only by [`crashed_session`] in a process of its own.
#[test]
#[ignore = "played in a child process by the crash tests"]
fn crashed_session_child() {
    let Some(folder) = std::env::var_os(CRASH_FOLDER) else {
        // The crate keeps `eprintln!` out of the app; a test writes to the
        // runner's stderr directly.
        let _ = writeln!(
            std::io::stderr(),
            "{CRASH_FOLDER} is unset; the crashed session only runs under its parent test"
        );
        return;
    };
    let folder = PathBuf::from(folder);
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&folder.join(PROJECT)));
    if std::env::var_os(CRASH_MODEL_EDIT).is_some() {
        let workspace = &mut app.state.models.workspace;
        rspice_app_models::workbench::surfaces::workspace::open_new_card(workspace, "dcrash", "D");
        let model = workspace.editing.as_mut().expect("the new model is open");
        model.text = rspice_app_state::state::TextSnapshot::from(CRASH_MODEL_TEXT.to_owned());
        model.points = [crash_points()].into();
        assert!(model.unsaved());
    } else {
        if std::env::var_os(CRASH_NEW_CELL).is_some() {
            add_cell(&mut app, "crashcell");
        } else {
            edit(&mut app, 7);
        }
        assert!(has_unsaved_changes_fresh(&app.state));
    }
    app.state.platform.project_autosave.arm_due();
    let ctx = offscreen();
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    std::process::exit(0);
}

/// A folder holding a saved project and the autosave of one more part that a
/// session wrote before it was killed, and how many parts the saved project
/// has.
fn crashed_session(label: &str) -> (PathBuf, usize) {
    crashed_session_making(label, &[])
}

/// [`crashed_session`], whose session also did what each of `asked` (a
/// `CRASH_` setting) asks: create a cell instead of a part.
fn crashed_session_making(label: &str, asked: &[&str]) -> (PathBuf, usize) {
    let folder = unique_temp_dir(label);
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args([
            "--exact",
            "feature_tests::project::project_autosave::crashed_session_child",
            "--ignored",
            "--test-threads=1",
        ])
        .env(CRASH_FOLDER, &folder);
    for setting in asked {
        child.env(setting, "1");
    }
    let status = child
        .stdout(std::process::Stdio::null())
        .status()
        .expect("the crashed session runs");
    assert!(status.success(), "the crashed session ran: {status}");
    let saved = rspice_app_services::io::load_project_file(&folder.join(PROJECT))
        .expect("the saved project reads");
    let autosaves = rspice_app_services::workbench::lifecycle::project_checkpoint::list_beside(
        &folder.join(PROJECT),
    )
    .expect("the checkpoints are listed")
    .checkpoints
    .into_iter()
    .filter(|checkpoint| checkpoint.reason() == ProjectCheckpointReason::Autosave)
    .count();
    assert_eq!(autosaves, 1, "the crashed session left its autosave");
    let mut opened = RSpiceApp::test_instance();
    assert!(opened.state.load_project_from_path(&folder.join(PROJECT)));
    // This open looks for recovered work on a thread of its own. Let it
    // finish, so the open a test makes next is the only one reading it.
    frames_until(&offscreen(), &mut opened, |app| {
        !app.state.platform.project_autosave.busy()
    });
    let saved_parts = parts(&opened);
    drop(saved);
    (folder, saved_parts)
}

/// Open the project the crashed session left, and paint until the question
/// about its autosave is asked.
fn open_after_crash(folder: &Path) -> (RSpiceApp, egui::Context, egui::FullOutput) {
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&folder.join(PROJECT)));
    let ctx = offscreen();
    let asked = paint_until(&ctx, &mut app, |text| {
        text.contains("Recover unsaved changes?")
    });
    (app, ctx, asked)
}

/// Kill the process after an edit and open the project again: the question
/// names the project and the autosave's time, and Keep puts the part back as
/// unsaved work over the file, which is untouched.
#[test]
fn after_a_crash_keep_puts_the_recovered_changes_back() {
    let (folder, saved_parts) = crashed_session("autosave-crash-keep");
    let saved_bytes = std::fs::read(folder.join(PROJECT)).expect("the file reads");
    let (mut app, ctx, asked) = open_after_crash(&folder);
    let text = painted(&asked);
    assert!(
        text.contains("RSpice closed with unsaved changes to \u{201c}")
            && text.contains("differs from the saved project in 1 document"),
        "{text}"
    );
    assert_eq!(parts(&app), saved_parts, "the saved project is what opened");

    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    app_frame(&ctx, &mut app, Vec::new());
    assert_eq!(parts(&app), saved_parts + 1, "the recovered part is back");
    assert!(has_unsaved_changes(&app.state), "as unsaved work");
    assert_eq!(
        std::fs::read(folder.join(PROJECT)).expect("the file reads again"),
        saved_bytes,
        "the file is untouched until the reader saves"
    );
    assert!(
        app.state.platform.project_autosave.offer.is_none(),
        "asked once"
    );
    let _ = std::fs::remove_dir_all(folder);
}

/// Kill the process while a model written in the Models workspace's editor
/// is unsaved, and open the project again: the question names the model, and
/// Keep opens the editor on its text as it was left, still unsaved.
#[test]
fn after_a_crash_keep_offers_the_unsaved_model_edit_back() {
    let (folder, _) = crashed_session_making("autosave-crash-model-edit", &[CRASH_MODEL_EDIT]);
    let (mut app, ctx, asked) = open_after_crash(&folder);
    let text = painted(&asked);
    assert!(
        text.contains("differs from the saved project in 1 document")
            && text.contains("Models, with the unsaved edit to dcrash"),
        "{text}"
    );
    assert!(
        app.state.models.workspace.editing.is_none(),
        "the saved project is what opened"
    );

    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    app_frame(&ctx, &mut app, Vec::new());
    let workspace = &app.state.models.workspace;
    let model = workspace
        .editing
        .as_ref()
        .expect("the editor is open on the recovered model");
    assert_eq!(model.name, "dcrash");
    assert_eq!(model.text.to_string(), CRASH_MODEL_TEXT, "as it was left");
    assert_eq!(*model.points, [crash_points()], "its datasheet points too");
    assert!(model.unsaved(), "still unsaved");
    assert!(workspace.editor_shown, "the editor is on show");
    assert!(
        app.state.platform.project_autosave.offer.is_none(),
        "asked once"
    );
    let _ = std::fs::remove_dir_all(folder);
}

/// Keep, then File > Save: the file takes the recovered work and nothing
/// reads unsaved any more, not the title, the toolbar, a tab or the
/// Overview; an edit made after it and undone back to where the save left it
/// reads clean. Played for a recovered part and for a recovered new cell.
#[test]
fn after_a_crash_keep_then_save_leaves_nothing_unsaved() {
    for (label, new_cell) in [
        ("autosave-crash-keep-save", false),
        ("autosave-crash-keep-save-cell", true),
    ] {
        let (folder, _) =
            crashed_session_making(label, if new_cell { &[CRASH_NEW_CELL] } else { &[] });
        let (mut app, ctx, asked) = open_after_crash(&folder);
        app_frame(
            &ctx,
            &mut app,
            click_on(&asked, "Keep the recovered changes"),
        );
        app_frame(&ctx, &mut app, Vec::new());
        assert!(
            has_unsaved_changes_fresh(&app.state),
            "{label}: kept as unsaved work"
        );

        assert!(
            matches!(
                app.state.save_project_scope(SaveScope::AllDocuments),
                SaveRequestOutcome::CanonicalComplete
            ),
            "{label}: the save completes"
        );
        app_frame(&ctx, &mut app, Vec::new());
        let unsaved_marks = |app: &RSpiceApp| {
            (
                has_unsaved_changes_fresh(&app.state),
                has_unsaved_changes(&app.state),
                active_document_is_dirty(&app.state),
                app.last_window_title.contains('*'),
                app.state
                    .model
                    .workspace
                    .content
                    .open_views
                    .iter()
                    .filter(|view| view.dirty)
                    .map(|view| view.reference.display_path())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            unsaved_marks(&app),
            (false, false, false, false, Vec::new()),
            "{label}: after the save nothing reads unsaved"
        );

        edit(&mut app, 9);
        app_frame(&ctx, &mut app, Vec::new());
        assert!(
            has_unsaved_changes_fresh(&app.state),
            "{label}: an edit after the save is unsaved"
        );
        assert!(app.state.model.schematic.undo(), "{label}: undone");
        app_frame(&ctx, &mut app, Vec::new());
        assert_eq!(
            unsaved_marks(&app),
            (false, false, false, false, Vec::new()),
            "{label}: the edit undone back to the save reads clean"
        );
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// A cell the crashed session created is only in the autosave: the question
/// lists it as new in the autosave, as the autosave holds it, not as removed.
#[test]
fn after_a_crash_a_cell_only_the_autosave_holds_is_offered_as_new_in_it() {
    let (folder, _) = crashed_session_making("autosave-crash-cell", &[CRASH_NEW_CELL]);
    let (_app, _ctx, asked) = open_after_crash(&folder);
    let text = painted(&asked);
    assert!(
        text.lines()
            .any(|line| line.starts_with("New in the autosave") && line.contains("crashcell")),
        "{text}"
    );
    assert!(!text.contains("Removed since"), "{text}");
    let _ = std::fs::remove_dir_all(folder);
}

/// A cell only the kept autosave holds has never been saved: the project
/// inspector beside the Overview counts it among the documents a save would
/// write.
#[test]
fn a_kept_cell_never_saved_reads_unsaved_on_the_overview() {
    let (folder, _) = crashed_session_making("autosave-crash-cell-overview", &[CRASH_NEW_CELL]);
    let (mut app, ctx, asked) = open_after_crash(&folder);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    app.state.workbench.activate(Workspace::Project);
    app.state.project.project_page = ProjectPage::Overview;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let shown = painted(&app_frame(&ctx, &mut app, Vec::new()));
        let documents = health::unsaved_documents(&app.state.model, &app.state.lifecycle_view());
        if documents
            .iter()
            .any(|document| document.ends_with("crashcell/schematic"))
        {
            let count = match documents.len() {
                1 => "1 document".to_owned(),
                count => format!("{count} documents"),
            };
            assert!(
                shown.lines().skip_while(|line| *line != "Unsaved").nth(1) == Some(count.as_str()),
                "the inspector counts {count}:\n{shown}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "no crashcell:\n{shown}");
    }
    let _ = std::fs::remove_dir_all(folder);
}

/// The session the store keeps, held in memory.
#[derive(Default)]
pub(super) struct MemoryStorage(std::collections::HashMap<String, String>);

impl eframe::Storage for MemoryStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }
    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }
    fn flush(&mut self) {}
}

fn autosaves_beside(file: &Path) -> usize {
    rspice_app_services::workbench::lifecycle::project_checkpoint::list_beside(file)
        .expect("the checkpoints are listed")
        .checkpoints
        .into_iter()
        .filter(|checkpoint| checkpoint.reason() == ProjectCheckpointReason::Autosave)
        .count()
}

/// Give the open project a second cell with a schematic, named `name`, and
/// return its schematic view.
pub(super) fn add_cell(app: &mut RSpiceApp, name: &str) -> CellViewRef {
    let library = app
        .state
        .model
        .workspace
        .content
        .project
        .root_library
        .clone();
    let project = &mut app.state.project;
    project.new_cell_library = library.clone();
    project.new_cell_name = name.to_owned();
    project.new_cell_create_schematic = true;
    project.new_cell_library_revision = app.state.model.library_manager.revision();
    assert!(super::with_cx(app, create_new_cell), "the cell is created");
    app.after_contribution();
    CellViewRef::new(&library, name, "schematic")
}

/// Every edited cell view is in the autosave, not only the one in front:
/// with two cells edited and the interval passed, an open of the project in
/// another session offers both, and Keep brings both edits back.
#[test]
fn the_autosave_holds_every_edited_cell_and_keep_brings_them_back() {
    let folder = unique_temp_dir("autosave-every-cell");
    let file = folder.join(PROJECT);
    let mut app = RSpiceApp::test_instance();
    let top = app.state.model.workspace.content.active_view.clone();
    let second = add_cell(&mut app, "second");
    assert!(app.state.save_project_to_path(&file));
    app.state.open_workspace_view(second.clone());
    let saved_second = parts(&app);
    edit(&mut app, 1);
    app.state.open_workspace_view(top.clone());
    let saved_top = parts(&app);
    edit(&mut app, 2);
    assert!(has_unsaved_changes_fresh(&app.state));
    app.state.platform.project_autosave.arm_due();
    frames_until(&offscreen(), &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    // The session ends as a crash ends it: nothing cleaned up, and the
    // project's open lock let go with it.
    drop(app);

    let mut reopened = RSpiceApp::test_instance();
    assert!(reopened.state.load_project_from_path(&file));
    let ctx = offscreen();
    let asked = paint_until(&ctx, &mut reopened, |text| {
        text.contains("Recover unsaved changes?")
    });
    assert!(
        painted(&asked).contains("differs from the saved project in 2 documents"),
        "{}",
        painted(&asked)
    );
    app_frame(
        &ctx,
        &mut reopened,
        click_on(&asked, "Keep the recovered changes"),
    );
    app_frame(&ctx, &mut reopened, Vec::new());
    reopened.state.open_workspace_view(top);
    assert_eq!(parts(&reopened), saved_top + 1, "the cell in front is back");
    reopened.state.open_workspace_view(second);
    assert_eq!(parts(&reopened), saved_second + 1, "and the cell behind it");
    let _ = std::fs::remove_dir_all(folder);
}

/// An interval in which nothing changed writes nothing, since the autosave
/// on disk already holds the work; the next edit is written at the next one.
#[test]
fn an_interval_with_nothing_changed_writes_no_autosave() {
    let folder = unique_temp_dir("autosave-idle");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&folder.join(PROJECT)));
    edit(&mut app, 1);
    let ctx = offscreen();
    app.state.platform.project_autosave.arm_due();
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    let newest = |app: &RSpiceApp| app.state.platform.project_autosave.written()[0].checkpoint_id();
    let first = newest(&app);

    app.state.platform.project_autosave.arm_due();
    for _ in 0..4 {
        app_frame(&ctx, &mut app, Vec::new());
    }
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.busy()
    });
    assert_eq!(
        newest(&app),
        first,
        "nothing changed, so nothing was written"
    );

    edit(&mut app, 2);
    app.state.platform.project_autosave.arm_due();
    frames_until(&ctx, &mut app, |app| newest(app) != first);
    let _ = std::fs::remove_dir_all(folder);
}

/// Closing the window with two parts unsaved: the work is written as an
/// autosave on the way out, the session restores the saved project with
/// nothing unsaved, and the start asks about the autosave; Keep brings both
/// parts back.
#[test]
fn closing_the_window_leaves_unsaved_work_for_the_next_start_to_offer() {
    let folder = unique_temp_dir("autosave-window-closed");
    let file = folder.join(PROJECT);
    let mut closing = RSpiceApp::test_instance();
    assert!(closing.state.save_project_to_path(&file));
    let saved_parts = parts(&closing);
    edit(&mut closing, 1);
    edit(&mut closing, 2);
    // What closing the window does: the session is stored, then the exit.
    closing.state.sync_active_schematic_to_workspace();
    let mut storage = MemoryStorage::default();
    closing.state.store_session(&mut storage);
    eframe::App::on_exit(&mut closing);
    drop(closing);
    assert_eq!(autosaves_beside(&file), 1, "the unsaved work was autosaved");

    let mut restored = AppState::restore_eframe_session(&storage).expect("the session restores");
    restored.open_session_project();
    let mut app = RSpiceApp::test_instance();
    app.state = restored;
    assert_eq!(parts(&app), saved_parts, "the saved project opened");
    assert!(
        !has_unsaved_changes_fresh(&app.state),
        "the session brought back nothing unsaved"
    );
    let ctx = offscreen();
    let asked = paint_until(&ctx, &mut app, |text| {
        text.contains("Recover unsaved changes?")
    });
    assert!(
        painted(&asked).contains("differs from the saved project in 1 document"),
        "{}",
        painted(&asked)
    );
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    app_frame(&ctx, &mut app, Vec::new());
    assert_eq!(parts(&app), saved_parts + 2, "both parts are back");
    assert!(has_unsaved_changes(&app.state), "as unsaved work");
    let _ = std::fs::remove_dir_all(folder);
}

/// File > Exit asks about unsaved work first; whatever the answer, the
/// autosave this session wrote goes with it and nothing is offered next time.
#[test]
fn an_exit_that_asked_about_unsaved_work_leaves_no_autosave() {
    let folder = unique_temp_dir("autosave-reviewed-exit");
    let file = folder.join(PROJECT);
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&file));
    edit(&mut app, 4);
    app.state.platform.project_autosave.arm_due();
    let ctx = offscreen();
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    assert_eq!(autosaves_beside(&file), 1);
    // The reader answered "Don't save" to File > Exit.
    app.state.shell.exit_requested = true;
    app.process_exit_request(&ctx);
    eframe::App::on_exit(&mut app);
    drop(app);
    assert_eq!(autosaves_beside(&file), 0, "the given-up work left nothing");
    let _ = std::fs::remove_dir_all(folder);
}

/// "Don't save", then "Keep RSpice open" while the session's results are
/// copied: RSpice is as it was before, the part, the model being edited and
/// the autosave included, and the next close asks again and goes through once
/// it is answered.
#[test]
fn a_close_called_off_loses_nothing_and_the_next_close_asks_again() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    use rspice_app_services::io::result_segments::{
        as_another_instance, hold_placements_for_tests, place_by_copy_for_tests,
    };
    use rspice_app_workbench::workbench::app::dialogs::confirmation_state::{
        ConfirmationAction, ConfirmationResponse,
    };
    use rspice_app_workbench::workbench::framework::feature::ModelsPort as _;

    let folder = unique_temp_dir("autosave-close-called-off");
    let file = folder.join(PROJECT);
    as_another_instance(|| {
        let mut app = RSpiceApp::test_instance();
        assert!(app.state.save_project_to_path(&file));
        let saved_parts = parts(&app);
        edit(&mut app, 4);
        let workspace = &mut app.state.models.workspace;
        rspice_app_models::workbench::surfaces::workspace::open_new_card(workspace, "dkept", "D");
        workspace.editing.as_mut().expect("the model is open").text =
            rspice_app_state::state::TextSnapshot::from(CRASH_MODEL_TEXT.to_owned());
        app.state.platform.project_autosave.arm_due();
        let ctx = offscreen();
        frames_until(&ctx, &mut app, |app| {
            !app.state.platform.project_autosave.written().is_empty()
        });
        app.state.model.simulation.retained.runs = vec![finished_run()].into();

        let asked = |app: &RSpiceApp| app.state.workbench.confirmation_dialog.pending_action;
        place_by_copy_for_tests(true);
        hold_placements_for_tests(true);
        app.execute_command_key(ShellCommand::Exit.key());
        assert_eq!(asked(&app), Some(ConfirmationAction::Exit));
        app.handle_confirmation_response(ConfirmationResponse::No);
        app_frame(&ctx, &mut app, Vec::new());
        assert!(
            !close_window(&ctx, &mut app),
            "the results are copied first"
        );
        let copying = paint_until(&ctx, &mut app, |text| {
            text.contains("Copying this session's results")
        });
        app_frame(&ctx, &mut app, click_on(&copying, "Keep RSpice open"));
        hold_placements_for_tests(false);
        place_by_copy_for_tests(false);

        assert_eq!(parts(&app), saved_parts + 1, "the part is still there");
        assert!(
            app.state.models.model_editor_has_unsaved_changes(),
            "the model is still being edited"
        );
        assert!(!close_window(&ctx, &mut app), "the next close asks");
        assert_eq!(asked(&app), Some(ConfirmationAction::Exit));
        app.handle_confirmation_response(ConfirmationResponse::Cancel);
        assert_eq!(autosaves_beside(&file), 1, "the autosave is still kept");

        app.execute_command_key(ShellCommand::Exit.key());
        app.handle_confirmation_response(ConfirmationResponse::No);
        app_frame(&ctx, &mut app, Vec::new());
        let until = Instant::now() + Duration::from_secs(30);
        while !close_window(&ctx, &mut app) {
            assert_eq!(asked(&app), None, "an answered close asks nothing more");
            assert!(
                Instant::now() < until,
                "RSpice closes once the results are kept"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        eframe::App::on_exit(&mut app);
        assert_eq!(autosaves_beside(&file), 0, "the given-up work left nothing");
    });
    let _ = std::fs::remove_dir_all(folder);
}

/// A finished run whose samples are in the results store.
fn finished_run() -> rspice_app_state::state::SimulationRun {
    use rspice_app_state::state::{
        AnalysisResult, AnalysisType, RetainedTrace, SimulationRun, SimulationRunLifecycle,
        SimulationRunProvenance,
    };
    let mut run = SimulationRun::new(1);
    run.mark_running().expect("a new run starts");
    run.finish_lifecycle(SimulationRunLifecycle::Completed)
        .expect("a running run completes");
    run.keep_analysis(
        AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0], vec![1.0, 2.0], "#00aaff"),
        ]),
    );
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .expect("the run's provenance is sealed");
    run
}

/// Paint until the search an open began has ended.
fn searched(ctx: &egui::Context, app: &mut RSpiceApp) {
    frames_until(ctx, app, |app| !app.state.platform.project_autosave.busy());
}

/// Let the autosave interval pass and wait for the autosave it writes.
pub(super) fn autosave_now(ctx: &egui::Context, app: &mut RSpiceApp) {
    let before = app.state.platform.project_autosave.written().to_vec();
    app.state.platform.project_autosave.arm_due();
    frames_until(ctx, app, |app| {
        let written = app.state.platform.project_autosave.written();
        !written.is_empty() && written != before
    });
}

/// Recovered changes the reader discards are gone: the project opens without
/// the question from then on.
#[test]
fn discarded_recovered_changes_are_not_offered_again() {
    let (folder, saved_parts) = crashed_session("autosave-discarded");
    let (mut app, ctx, asked) = open_after_crash(&folder);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Discard the recovered changes"),
    );
    assert_eq!(parts(&app), saved_parts);
    assert_eq!(autosaves_beside(&folder.join(PROJECT)), 0);
    searched(&ctx, &mut app);
    assert!(app.state.platform.project_autosave.offer.is_none());
}

/// A run's results go into the project file as they arrive. The unsaved edits
/// of a session that ends after that are still offered back: only a save of
/// the design leaves its autosave behind.
#[test]
fn an_autosave_is_offered_after_a_run_was_written_to_the_project_file() {
    let folder = unique_temp_dir("autosave-then-run");
    let file = folder.join(PROJECT);
    let ctx = offscreen();
    let mut crashed = RSpiceApp::test_instance();
    assert!(crashed.state.save_project_to_path(&file));
    edit(&mut crashed, 7);
    let edited = parts(&crashed);
    autosave_now(&ctx, &mut crashed);
    let autosaved = std::fs::read(&file).expect("the project file");
    std::thread::sleep(Duration::from_millis(20));
    crashed
        .state
        .model
        .simulation
        .retained
        .runs
        .push(finished_run());
    assert!(
        rspice_app_services::workbench::lifecycle::project_lifecycle::keep_results_now(
            &mut crashed.state
        )
        .expect("the results are written")
    );
    assert_ne!(std::fs::read(&file).expect("the project file"), autosaved);
    drop(crashed);

    let (mut app, ctx, asked) = open_after_crash(&folder);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    assert_eq!(parts(&app), edited);
    // Kept, it is this session's unsaved work: giving it up removes it.
    assert!(app.state.close_project_discard(
        rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench
    ));
    assert_eq!(autosaves_beside(&file), 0);
}

/// A project with no file, or whose folder was moved away while it was open,
/// is autosaved in RSpice's own recovery folder. The first save brings that
/// folder's checkpoints beside the file, and a project opened from its new
/// place is asked about the work the old one left.
#[test]
fn a_project_without_its_file_is_autosaved_and_its_work_found_again() {
    let folder = unique_temp_dir("autosave-no-file");
    let recovery = folder.join("recovery");
    let _root =
        rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in(
            recovery.clone(),
        );
    let home = folder.join("home");
    std::fs::create_dir_all(&home).expect("the project folder");
    let file = home.join(PROJECT);
    let ctx = offscreen();
    let mut app = RSpiceApp::test_instance();
    let own = recovery.join(app.state.model.workspace.content.project.id().to_string());
    edit(&mut app, 3);
    autosave_now(&ctx, &mut app);
    assert!(own.is_dir(), "a project never saved is autosaved");
    assert!(app.state.save_project_to_path(&file));
    app_frame(&ctx, &mut app, Vec::new());
    assert!(!own.exists(), "nothing of it is left once it is saved");
    assert_eq!(autosaves_beside(&file), 0);

    let gone = folder.join("gone");
    app.state.model.workspace.content.project.path = Some(gone.join(PROJECT));
    edit(&mut app, 5);
    let edited = parts(&app);
    autosave_now(&ctx, &mut app);
    assert!(own.is_dir() && !gone.exists());
    drop(app);
    let (mut app, ctx, asked) = open_after_crash(&home);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Keep the recovered changes"),
    );
    assert_eq!(parts(&app), edited);
    assert!(app.state.save_project_to_path(&file));
    app_frame(&ctx, &mut app, Vec::new());
    assert!(!own.exists(), "the save removed the recovered autosave");
}

/// The next start offers the work of a project that was never saved: opened,
/// it is unsaved work again; discarded, it is not offered any more. Work the
/// session brought back itself is not asked about.
#[test]
fn a_start_offers_the_work_of_a_project_never_saved() {
    let folder = unique_temp_dir("autosave-left-project");
    let _root =
        rspice_app_services::workbench::lifecycle::project_checkpoint::keep_unsaved_checkpoints_in(
            folder.clone(),
        );
    let ctx = offscreen();
    let started = |state: Option<AppState>| {
        let mut app = RSpiceApp::test_instance();
        if let Some(state) = state {
            app.state = state;
        }
        app.state.open_session_project();
        frames_until(&ctx, &mut app, |app| {
            !app.state.platform.left_projects.busy()
        });
        app
    };
    let autosaved = || {
        let mut app = RSpiceApp::test_instance();
        edit(&mut app, 3);
        autosave_now(&ctx, &mut app);
        app
    };
    let left = || std::fs::read_dir(&folder).expect("listed").count();
    let question = |text: &str| text.contains("Recover unsaved work?");

    let running = autosaved();
    let edited = parts(&running);
    assert!(
        started(None).state.platform.left_projects.offer.is_none(),
        "the window that wrote it still runs"
    );
    drop(running);
    let mut app = started(None);
    let asked = paint_until(&ctx, &mut app, question);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Open the recovered project"),
    );
    assert_eq!(parts(&app), edited);
    assert!(has_unsaved_changes_fresh(&app.state));
    drop(app);

    let mut app = started(None);
    let asked = paint_until(&ctx, &mut app, question);
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Discard the recovered work"),
    );
    assert_eq!(left(), 0);

    let mut session = MemoryStorage::default();
    let mut closed = autosaved();
    closed.state.sync_active_schematic_to_workspace();
    closed.state.store_session(&mut session);
    drop(closed);
    assert_eq!(left(), 1);
    let app = started(Some(AppState::restore_with_store(Some(&session), None)));
    assert!(app.state.platform.left_projects.offer.is_none());
    assert_eq!(left(), 0);
}

/// Two windows with unsaved changes to one project keep an autosave each: the
/// second is not asked about the first one's while the first runs, neither
/// replaces the other's, and a save in one removes only its own.
#[test]
fn two_windows_on_one_project_keep_their_own_autosaves() {
    let folder = unique_temp_dir("autosave-two-windows");
    let file = folder.join(PROJECT);
    let ctx = offscreen();
    let mut first = RSpiceApp::test_instance();
    assert!(first.state.save_project_to_path(&file));
    edit(&mut first, 3);
    autosave_now(&ctx, &mut first);

    let mut second = RSpiceApp::test_instance();
    assert!(second.state.load_project_from_path(&file));
    searched(&ctx, &mut second);
    assert!(second.state.platform.project_autosave.offer.is_none());
    assert!(crate::workbench::app_state::services_access::open_anyway(
        &mut second.state
    ));
    searched(&ctx, &mut second);
    assert!(second.state.platform.project_autosave.offer.is_none());

    edit(&mut second, 5);
    autosave_now(&ctx, &mut second);
    edit(&mut first, 7);
    autosave_now(&ctx, &mut first);
    assert_eq!(autosaves_beside(&file), 2);
    assert!(second.state.save_project_to_path(&file));
    assert_eq!(autosaves_beside(&file), 1);
    assert_eq!(
        list(&first.state.model)
            .expect("listed")
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.reason() == ProjectCheckpointReason::Autosave)
            .expect("its autosave")
            .checkpoint_id(),
        first.state.platform.project_autosave.written()[0].checkpoint_id()
    );
}

/// Exiting while a simulation runs asks once, unsaved work or not: it names
/// the run, stops it, and closes when the run has ended.
#[test]
fn an_exit_during_a_simulation_asks_once_and_waits_for_it_to_stop() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    use rspice_app_workbench::workbench::app::dialogs::confirmation_state::{
        ConfirmationAction, ConfirmationResponse,
    };

    let folder = unique_temp_dir("exit-during-run");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&folder.join(PROJECT)));
    let ctx = offscreen();
    for (unsaved, asks, answer) in [
        (
            false,
            ConfirmationAction::StopAndExit,
            ConfirmationResponse::Yes,
        ),
        (true, ConfirmationAction::Exit, ConfirmationResponse::No),
    ] {
        if unsaved {
            edit(&mut app, 3);
        }
        let run = app.state.model.simulation.start_run();
        run.mark_running().expect("the run starts");
        let named = format!("Run {} is running", run.id);
        let identity = run.execution_identity();
        app.state.model.simulation.execution.active_execution = identity;

        app.execute_command_key(ShellCommand::Exit.key());
        assert_eq!(
            app.state.workbench.confirmation_dialog.pending_action,
            Some(asks)
        );
        let shown = paint_until(&ctx, &mut app, |text| text.contains(&named));
        drop(shown);
        app.handle_confirmation_response(ConfirmationResponse::Cancel);
        assert!(app.state.model.simulation.can_request_abort_active_run());

        app.execute_command_key(ShellCommand::Exit.key());
        app.handle_confirmation_response(answer);
        app.exit_once_the_run_has_stopped(&ctx);
        assert_eq!(
            app.state.model.simulation.execution.abort_request, identity,
            "the run is asked to stop"
        );
        assert!(!app.state.shell.exit_requested, "RSpice waits for it");
        let waiting = paint_until(&ctx, &mut app, |text| text.contains("Stopping Run"));
        app_frame(&ctx, &mut app, click_on(&waiting, "Keep RSpice open"));
        assert!(!app.state.shell.exit_once_run_stops);

        app.execute_command_key(ShellCommand::Exit.key());
        app.handle_confirmation_response(answer);
        app.state.model.simulation.execution.active_execution = None;
        app.exit_once_the_run_has_stopped(&ctx);
        assert!(app.state.shell.exit_requested, "the run has ended");
        app.state.shell.exit_requested = false;
    }
}

/// A simulation that does not stop can be left behind: RSpice exits at once,
/// the project file has the runs before it, and it is listed as interrupted.
#[test]
fn an_exit_can_leave_behind_a_simulation_that_does_not_stop() {
    use crate::workbench::commands::vocabulary::ShellCommand;
    use rspice_app_state::state::{SimulationRunLifecycle, SimulationRunProvenance};
    use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationResponse;

    let folder = unique_temp_dir("exit-without-results");
    let file = folder.join(PROJECT);
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&file));
    let ctx = offscreen();
    let simulation = &mut app.state.model.simulation;
    simulation.retained.runs = vec![finished_run()].into();
    simulation.retained.next_run_id = 1;
    let run = simulation.start_run();
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .expect("the run's provenance is sealed");
    run.mark_running().expect("the run starts");
    simulation.execution.active_execution = run.execution_identity();

    app.execute_command_key(ShellCommand::Exit.key());
    app.handle_confirmation_response(ConfirmationResponse::Yes);
    let waiting = paint_until(&ctx, &mut app, |text| text.contains("Stopping Run 2"));
    app_frame(
        &ctx,
        &mut app,
        click_on(&waiting, "Exit without its results"),
    );
    app_frame(&ctx, &mut app, Vec::new());
    let until = Instant::now() + Duration::from_secs(30);
    while !close_window(&ctx, &mut app) {
        assert!(Instant::now() < until, "RSpice closes");
        std::thread::sleep(Duration::from_millis(5));
    }
    eframe::App::on_exit(&mut app);
    drop(app);

    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(&file));
    let runs = &app.state.model.simulation.retained.runs;
    assert_eq!(
        runs.iter().map(|run| run.lifecycle).collect::<Vec<_>>(),
        [
            SimulationRunLifecycle::Interrupted,
            SimulationRunLifecycle::Completed
        ]
    );
    let _ = std::fs::remove_dir_all(folder);
}

/// A save of the project removes the autosave this session wrote; closing
/// the project after giving up its changes does too.
#[test]
fn the_autosave_this_session_wrote_goes_when_its_work_is_saved_or_given_up() {
    let folder = unique_temp_dir("autosave-own");
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.save_project_to_path(&folder.join(PROJECT)));
    let ctx = offscreen();
    let autosave_now = |app: &mut RSpiceApp| {
        edit(app, 3);
        assert!(has_unsaved_changes_fresh(&app.state));
        app.state.platform.project_autosave.arm_due();
    };
    let autosaves = |app: &RSpiceApp| {
        list(&app.state.model)
            .expect("listed")
            .checkpoints
            .iter()
            .filter(|checkpoint| checkpoint.reason() == ProjectCheckpointReason::Autosave)
            .count()
    };

    autosave_now(&mut app);
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    assert_eq!(autosaves(&app), 1);
    assert!(app.state.save_project_to_path(&folder.join(PROJECT)));
    frames_until(&ctx, &mut app, |app| {
        autosaves(app) == 0 && app.state.platform.project_autosave.written().is_empty()
    });

    autosave_now(&mut app);
    frames_until(&ctx, &mut app, |app| {
        !app.state.platform.project_autosave.written().is_empty()
    });
    assert_eq!(autosaves(&app), 1);
    let mut reopened = RSpiceApp::test_instance();
    assert!(app.state.close_project_discard(
        rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectCloseDestination::EmptyWorkbench
    ));
    assert!(reopened.state.load_project_from_path(&folder.join(PROJECT)));
    frames_until(&ctx, &mut reopened, |reopened| {
        autosaves(reopened) == 0 && !reopened.state.platform.project_autosave.busy()
    });
    assert!(
        reopened.state.platform.project_autosave.offer.is_none(),
        "work given up is not offered back"
    );
    let _ = std::fs::remove_dir_all(folder);
}
