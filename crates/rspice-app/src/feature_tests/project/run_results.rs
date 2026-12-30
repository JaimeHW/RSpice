//! A run keeps its own results, through whole application frames and the
//! project file on disk: a run leaves the window and its tabs unmarked, a
//! quit after it asks nothing, Save after it has nothing to save, and its
//! results are in the file when the project opens again. A design edit and
//! an authored report are still the reader's unsaved work, and runs push out
//! none of the project's checkpoints.

use std::path::{Path, PathBuf};

use crate::workbench::app::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use crate::workbench::commands::vocabulary::ShellCommand;
use crate::workbench::session::project_transactions::create_example_project;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_services::io::result_segments::hold_placements_for_tests;
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    ProjectCheckpointSummary, list,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{
    has_unsaved_changes_fresh, results_unsaved,
};
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_sheets::workbench::app::actions::sheets::sheet_count;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_workbench::workbench::framework::command_registry::ids;

const SAVED: &str = "top \u{2014} RC Lowpass Filter \u{2014} RSpice";
const UNSAVED: &str = "top \u{2014} RC Lowpass Filter* \u{2014} RSpice";

/// The RC example saved to a file of its own, open on its top schematic.
fn saved_example(name: &str) -> (User, PathBuf) {
    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, EXAMPLES[0]).expect("the example opens");
    let path = unique_temp_dir(name).join("RC Lowpass Filter.rspiceproj");
    assert!(app.state.save_project_to_path(&path), "the example saves");
    app.restore_workspace_after_project_load();
    let mut user = User::new(app);
    user.settle();
    assert_eq!(user.app.last_window_title, SAVED);
    (user, path)
}

/// Simulate > Run, framed until the run has ended.
fn run(user: &mut User) {
    let before = user.app.state.model.simulation.retained.runs.len();
    user.app.execute_command_key(SimulateCommand::Run.key());
    user.wait_for("the run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before
            && !simulation.execution.has_active_execution()
            && !simulation.execution.trigger_simulation
    });
}

/// A run of the example with its resistor at `resistance`, saved, so that
/// the run has results of its own: runs of equal results share one file.
fn run_at(user: &mut User, resistance: &str) {
    let model = &mut user.app.state.model;
    let placed = model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.kind == ComponentType::Resistor)
        .expect("the resistor")
        .clone();
    let mut changed = placed.clone();
    changed.value = resistance.to_owned();
    assert_eq!(
        model.edit_component_transaction(&placed, changed, "edit value"),
        Ok(true)
    );
    user.settle();
    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    run(user);
}

/// Frames until the results have been written to the project file, as the
/// application frames while the reader looks at them.
fn written(user: &mut User) {
    user.wait_for("the results written", |app| {
        !results_unsaved(&app.state) && app.state.platform.results_save.is_none()
    });
}

/// What the window says of unsaved work: its title, the title it paints,
/// and the tabs marked unsaved.
fn marks(user: &User) -> (String, String, Vec<String>) {
    let painted = user
        .node_ids
        .iter()
        .map(|(name, _)| name)
        .find(|name| name.starts_with("Active project:"))
        .cloned()
        .expect("the title bar names the project");
    let tabs = user
        .described
        .iter()
        .filter(|(_, description)| description.starts_with("Unsaved changes"))
        .map(|(name, _)| name.clone())
        .collect();
    (user.app.last_window_title.clone(), painted, tabs)
}

fn assert_unmarked(user: &User, after: &str) {
    let (title, painted, tabs) = marks(user);
    assert_eq!(title, SAVED, "{after}");
    assert!(painted.ends_with("all changes saved"), "{after}: {painted}");
    assert!(tabs.is_empty(), "{after}: tabs marked unsaved {tabs:?}");
    assert!(!has_unsaved_changes_fresh(&user.app.state), "{after}");
}

/// The project at `path` opened in a new window, as RSpice opens it again.
fn reopened(path: &Path) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    assert!(app.state.load_project_from_path(path), "the project opens");
    app
}

fn run_ids(app: &RSpiceApp) -> Vec<String> {
    app.state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .map(|run| run.run_id.to_string())
        .collect()
}

fn checkpoints(user: &User) -> Vec<ProjectCheckpointSummary> {
    list(&user.app.state.model)
        .expect("the checkpoints are listed")
        .checkpoints
}

fn remove(path: &Path) {
    let _ = std::fs::remove_dir_all(path.parent().expect("the project's folder"));
}

/// A run marks nothing unsaved: not the window's title, not the title it
/// paints, not a tab, neither as it ends nor once its results are written.
/// The project opened again holds the run.
#[test]
fn a_run_leaves_the_project_unmarked_and_its_results_open_with_it() {
    let (mut user, path) = saved_example("run-results-unmarked");
    run(&mut user);
    assert_unmarked(&user, "as the run ends");
    written(&mut user);
    user.settle();
    assert_unmarked(&user, "once its results are written");
    let ran = run_ids(&user.app);
    assert!(!ran.is_empty());
    drop(user);

    assert_eq!(run_ids(&reopened(&path)), ran, "the run is in the file");
    remove(&path);
}

/// File > Exit straight after a run asks nothing, and the run is in the
/// file when the project opens again.
#[test]
fn a_quit_after_a_run_asks_nothing_and_the_run_is_in_the_file() {
    let (mut user, path) = saved_example("run-results-quit");
    run(&mut user);
    let ran = run_ids(&user.app);
    user.app.execute_command_key(ShellCommand::Exit.key());
    assert_eq!(
        user.app.state.workbench.confirmation_dialog.pending_action, None,
        "the quit asks nothing"
    );
    assert!(user.app.state.shell.exit_requested, "the quit goes ahead");
    user.settle();
    assert!(user.app.state.shell.exit_answered, "RSpice closes");
    drop(user);

    assert_eq!(run_ids(&reopened(&path)), ran, "the run is in the file");
    remove(&path);
}

/// A design edit after a run is unsaved work, marked as ever; Save keeps the
/// edit, and the file holds both the edit and the run.
#[test]
fn a_design_edit_after_a_run_is_unsaved_and_a_save_keeps_both() {
    let (mut user, path) = saved_example("run-results-edit");
    run(&mut user);
    let parts = user.app.state.model.schematic.document().components.len();
    user.place(ComponentType::Resistor, Point::new(400, 400));
    user.settle();
    let (title, painted, _) = marks(&user);
    assert_eq!(title, UNSAVED);
    assert!(painted.ends_with("unsaved changes"), "{painted}");
    assert!(has_unsaved_changes_fresh(&user.app.state));

    // Save writes the file once the run's results are beside it, which they
    // may not be yet.
    user.app.execute_command_key(ids::SAVE);
    user.wait_for("the save", |app| app.state.platform.results_save.is_none());
    user.settle();
    let project = user.app.state.model.workspace.content.project.name();
    assert_eq!(
        user.app
            .state
            .prompt_text()
            .map(|said| said.trim_end_matches('\u{a0}').to_owned()),
        Some(format!("Saved {project}"))
    );
    assert_unmarked(&user, "after Save");
    written(&mut user);
    let ran = run_ids(&user.app);
    drop(user);

    let again = reopened(&path);
    assert_eq!(run_ids(&again), ran, "the run is in the file");
    assert_eq!(
        again.state.model.schematic.document().components.len(),
        parts + 1,
        "the edit is in the file"
    );
    remove(&path);
}

/// A part placed on a drawing of two sheets, then a run of it, then Save:
/// the results are of the drawing being saved, and the file holds the part,
/// the sheets and the run.
#[test]
fn a_drawing_of_two_sheets_edited_and_run_is_saved_with_its_run() {
    let (mut user, path) = saved_example("run-results-sheets");
    user.app.execute_command_key(SheetsCommand::NewSheet.key());
    user.settle();
    user.app.execute_command_key(ids::SAVE);
    user.settle();
    assert_unmarked(&user, "after the sheet is saved");

    user.app
        .execute_command_key(SheetsCommand::PreviousSheet.key());
    user.settle();
    let parts = user.app.state.model.schematic.document().components.len();
    user.place(ComponentType::Resistor, Point::new(400, 400));
    user.settle();
    run(&mut user);
    user.app.execute_command_key(ids::SAVE);
    user.wait_for("the save", |app| app.state.platform.results_save.is_none());
    user.settle();
    let project = user.app.state.model.workspace.content.project.name();
    assert_eq!(
        user.app
            .state
            .prompt_text()
            .map(|said| said.trim_end_matches('\u{a0}').to_owned()),
        Some(format!("Saved {project}"))
    );
    assert_unmarked(&user, "after Save");
    written(&mut user);
    let ran = run_ids(&user.app);
    assert_eq!(ran.len(), 1);
    drop(user);

    let again = reopened(&path);
    assert_eq!(run_ids(&again), ran, "the run is in the file");
    assert_eq!(
        again.state.model.schematic.document().components.len(),
        parts + 1,
        "the part is in the file"
    );
    assert_eq!(sheet_count(&again.state), 2, "so are both sheets");
    remove(&path);
}

/// A project changed since it was made and holding a run is copied with the
/// run: by Save a copy, in the browser's copy, and as a checkpoint saved as a
/// new project. A copy whose file is not written leaves no results behind.
#[test]
fn a_project_with_a_run_is_copied_and_restored_with_the_run() {
    use rspice_app_services::io::result_segments::keep_segments_and_write;
    use rspice_app_services::workbench::lifecycle::project_checkpoint::{
        ProjectCheckpointReason, create, publish_recovery_copy,
    };
    use rspice_app_services::workbench::lifecycle::project_lifecycle::save_project_copy_native;
    use rspice_project::lifecycle::{ProjectLifecycle, StagedBrowserSave};

    let (mut user, path) = saved_example("run-results-copied");
    let folder = path.parent().expect("the project's folder").to_path_buf();
    user.app
        .state
        .model
        .workspace
        .content
        .project
        .rename("RC Filter B")
        .expect("a valid name");
    run(&mut user);
    user.app.execute_command_key(ids::SAVE);
    user.wait_for("the save", |app| app.state.platform.results_save.is_none());
    written(&mut user);
    let ran = run_ids(&user.app);
    assert_eq!(ran.len(), 1);

    let copy = folder.join("copy").join("Copy.rspiceproj");
    std::fs::create_dir_all(copy.parent().expect("a folder")).expect("the folder is made");
    save_project_copy_native(&mut user.app.state, &copy).expect("the copy is written");
    let copied = reopened(&copy);
    assert_eq!(run_ids(&copied), ran, "the copy holds the run");
    assert_eq!(
        copied.state.model.simulation.retained.runs[0].unread_results(),
        None,
        "and its results"
    );
    assert_ne!(
        copied.state.model.workspace.content.project.id(),
        user.app.state.model.workspace.content.project.id(),
        "and is a project of its own"
    );

    let checkpoint = create(
        &mut user.app.state,
        ProjectCheckpointReason::LibraryDeletion,
    )
    .expect("the checkpoint is written");
    let restored = folder.join("Restored.rspiceproj");
    publish_recovery_copy(&checkpoint, &restored).expect("the checkpoint is saved");
    assert_eq!(
        run_ids(&reopened(&restored)),
        ran,
        "the project restored from a checkpoint holds the run"
    );

    let file = rspice_app_services::io::load_project_file(&path)
        .expect("the saved project is read")
        .file;
    let mut lifecycle = ProjectLifecycle::default();
    let transaction = lifecycle.begin_save().expect("a save begins");
    let context =
        lifecycle.browser_operation_context(&file.workspace.project.id().to_string(), None);
    let segments = file.simulation_results.stored_segments();
    assert!(!segments.is_empty(), "the run keeps its results in files");
    StagedBrowserSave::new(transaction, context, file, true, "copy.rspiceproj")
        .expect("the browser's copy is made");

    let refused = folder.join("refused").join("Refused.rspiceproj");
    std::fs::create_dir_all(refused.parent().expect("a folder")).expect("the folder is made");
    assert_eq!(
        keep_segments_and_write(
            segments,
            &refused,
            |error| error,
            || Err("the disk is full".to_owned())
        ),
        Err("the disk is full".to_owned())
    );
    assert_eq!(
        std::fs::read_dir(refused.parent().expect("a folder"))
            .expect("the folder is read")
            .count(),
        0,
        "nothing is left of a copy that was not written"
    );
    remove(&path);
}

/// Save while the run's results are still being placed beside the file, as
/// they are written, is the save the reader asked for: it stops that write
/// and writes the edit and the run together.
#[test]
fn a_save_while_the_run_is_being_written_keeps_the_edit_and_the_run() {
    let (mut user, path) = saved_example("run-results-placing");
    hold_placements_for_tests(true);
    run(&mut user);
    user.settle();
    hold_placements_for_tests(false);
    assert!(
        user.app.state.platform.results_save.is_some(),
        "the run's results are being placed beside the file"
    );
    let parts = user.app.state.model.schematic.document().components.len();
    user.place(ComponentType::Resistor, Point::new(400, 400));
    user.app.execute_command_key(ids::SAVE);
    user.wait_for("the save", |app| app.state.platform.results_save.is_none());
    user.settle();
    let project = user.app.state.model.workspace.content.project.name();
    assert_eq!(
        user.app
            .state
            .prompt_text()
            .map(|said| said.trim_end_matches('\u{a0}').to_owned()),
        Some(format!("Saved {project}"))
    );
    assert_unmarked(&user, "after Save");
    let ran = run_ids(&user.app);
    drop(user);

    let again = reopened(&path);
    assert_eq!(run_ids(&again), ran, "the run is in the file");
    assert_eq!(
        again.state.model.schematic.document().components.len(),
        parts + 1,
        "the edit is in the file"
    );
    remove(&path);
}

/// Runs keep no checkpoint of the version their results replace: after
/// several, the project's checkpoints are the ones it had.
#[test]
fn runs_push_out_none_of_the_projects_checkpoints() {
    let (mut user, path) = saved_example("run-results-checkpoints");
    let kept = checkpoints(&user);
    for _ in 0..3 {
        run(&mut user);
        written(&mut user);
    }
    assert_eq!(run_ids(&user.app).len(), 3);
    assert_eq!(checkpoints(&user), kept);
    remove(&path);
}

/// Save after a run with no edit has nothing to save and says so; the run is
/// in the file all the same, and no checkpoint was kept.
#[test]
fn save_after_a_run_says_nothing_to_save() {
    let (mut user, path) = saved_example("run-results-save");
    let kept = checkpoints(&user);
    run(&mut user);
    user.app.state.workbench.prompt = None;
    user.app.execute_command_key(ids::SAVE);
    user.settle();
    assert_eq!(user.app.state.prompt_text(), Some("Nothing to save"));
    assert_unmarked(&user, "after Save");
    assert!(!results_unsaved(&user.app.state), "Save wrote the results");
    assert_eq!(checkpoints(&user), kept);
    let ran = run_ids(&user.app);
    drop(user);

    assert_eq!(run_ids(&reopened(&path)), ran, "the run is in the file");
    remove(&path);
}

/// A run of a plan changed since the last save keeps its results all the
/// same: they are written to the file as the run ends, with nothing said
/// against them, and the project opened again without that change still
/// holds the run.
#[test]
fn a_run_of_an_unsaved_plan_change_is_written_and_opens_with_the_project() {
    use rspice_app_state::simulation::plan::AnalysisKind;
    use rspice_app_state::workbench::app_state::design_history::SetupParts;

    let (mut user, path) = saved_example("run-results-unsaved-plan");
    // The reader adds an operating point on the Setup tab and saves nothing.
    let model = &mut user.app.state.model;
    let step = model.setup_snapshot(SetupParts::ANALYSES);
    model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a plan")
        .insert(AnalysisKind::OperatingPoint)
        .expect("an operating point can be planned");
    model.record_setup_change("Analyses", step);
    user.settle();
    assert!(has_unsaved_changes_fresh(&user.app.state));

    run(&mut user);
    let refused = |app: &RSpiceApp| {
        app.state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.contains("not written to the project file"))
    };
    user.wait_for("the results written", |app| {
        (!results_unsaved(&app.state) && app.state.platform.results_save.is_none()) || refused(app)
    });
    assert!(!refused(&user.app), "nothing is said against the results");
    assert!(
        has_unsaved_changes_fresh(&user.app.state),
        "the plan's change is still the reader's to save"
    );
    let ran = run_ids(&user.app);
    drop(user);

    assert_eq!(run_ids(&reopened(&path)), ran, "the run is in the file");
    remove(&path);
}

/// Whether anything was said against the results.
fn refused(app: &RSpiceApp) -> bool {
    app.state
        .model
        .log_buffer
        .entries()
        .any(|entry| entry.message.starts_with("Results not written"))
}

/// Each run's results files in the folder beside the project at `path`.
fn results_files(path: &Path) -> Vec<String> {
    let mut files: Vec<String> =
        std::fs::read_dir(rspice_formats::project_results::segment_folder(path))
            .expect("the results folder")
            .map(|entry| {
                let entry = entry.expect("a file");
                entry.file_name().to_string_lossy().into_owned()
            })
            .filter(|name| name.ends_with(".rsr"))
            .collect();
    files.sort();
    files
}

/// The model file `extra.lib` added to the open project, an edit of the
/// project itself, which moves its revision.
fn add_model_file(user: &mut User) -> String {
    use rspice_app_state::workbench::app_state::design_history::publish_model_library_candidate;

    let model = &mut user.app.state.model;
    let before = model.workspace.content.project.revision();
    let mut candidate = model.model_library_manager.clone();
    let name = candidate
        .load_library_bytes("extra.lib", b".model dq d(is=1e-14)\n".to_vec(), None)
        .expect("the model file reads");
    publish_model_library_candidate(model, candidate, &name, "add extra.lib")
        .expect("the model file joins the project");
    assert!(model.workspace.content.project.revision() > before);
    user.settle();
    name
}

/// A run made after a model file joins the project, before a save, is
/// written like any other. The project opened again without the model file
/// holds the run, and a save after it keeps both.
#[test]
fn a_run_after_an_unsaved_model_file_is_written_without_it() {
    let (mut user, path) = saved_example("run-results-unsaved-model-file");
    let name = add_model_file(&mut user);
    run(&mut user);
    written(&mut user);
    assert!(!refused(&user.app), "nothing is said against the results");
    assert!(
        has_unsaved_changes_fresh(&user.app.state),
        "the model file is still the reader's to save"
    );
    let ran = run_ids(&user.app);
    let holds = |app: &RSpiceApp| {
        app.state
            .model
            .model_library_manager
            .get_library(&name)
            .is_some()
    };
    let again = reopened(&path);
    assert_eq!(run_ids(&again), ran, "the run is in the file");
    assert!(!holds(&again), "the model file is not");
    drop(again);

    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    drop(user);
    let again = reopened(&path);
    assert_eq!(run_ids(&again), ran, "the run is in the file");
    assert!(holds(&again), "the model file is in the file");
    remove(&path);
}

/// The project's own settings put back as saved after a run made on a
/// change to them: the runs stay, the next one is written, and the project
/// saves. Its revision goes on from the latest a run may name.
#[test]
fn runs_made_before_the_projects_settings_were_reverted_are_kept() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectDocumentId;

    let (mut user, path) = saved_example("run-results-reverted-settings");
    let _ = add_model_file(&mut user);
    run(&mut user);
    let ran_at = user.app.state.model.workspace.content.project.revision();
    crate::workbench::app_state::services_access::revert_document(
        &mut user.app.state,
        ProjectDocumentId::ProjectConfiguration,
    )
    .expect("the settings are put back");
    user.settle();
    assert!(user.app.state.model.workspace.content.project.revision() > ran_at);
    run(&mut user);
    written(&mut user);
    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    assert!(!refused(&user.app), "nothing is said against the results");
    let ran = run_ids(&user.app);
    assert_eq!(ran.len(), 2);
    drop(user);
    assert_eq!(run_ids(&reopened(&path)), ran, "both runs are in the file");
    remove(&path);
}

/// A drawing of two sheets moves the project's revision with each part
/// placed on it. Every run after a save is in the file when the project is
/// closed and opened again.
#[test]
fn runs_after_an_edit_of_a_two_sheet_drawing_are_written() {
    let (mut user, path) = saved_example("run-results-two-sheets");
    user.app.execute_command_key(SheetsCommand::NewSheet.key());
    user.settle();
    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    let saved = user.app.state.model.workspace.content.project.revision();
    user.place(ComponentType::Resistor, Point::new(400, 400));
    user.settle();
    assert!(user.app.state.model.workspace.content.project.revision() > saved);
    run(&mut user);
    run(&mut user);
    written(&mut user);
    assert!(!refused(&user.app), "nothing is said against the results");
    let ran = run_ids(&user.app);
    assert_eq!(ran.len(), 2);
    drop(user);
    assert_eq!(run_ids(&reopened(&path)), ran, "both runs are in the file");
    remove(&path);
}

/// Deleting a cell nothing uses, or a library, leaves every run, its deck
/// and its test's place in the history, in the window and in the file. So
/// does Undo, which puts the cell back.
#[test]
fn deleting_an_unused_cell_or_library_keeps_every_run() {
    use rspice_app_state::state::{Cell, Library, View, ViewType};

    let (mut user, path) = saved_example("run-results-deleted-cell");
    let mut library = Library::new("spares");
    for name in ["first", "second"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    user.app.state.model.library_manager.add_library(library);
    user.settle();
    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    for _ in 0..2 {
        run(&mut user);
        written(&mut user);
    }
    let kept = |app: &RSpiceApp| {
        let retained = &app.state.model.simulation.retained;
        let decks = retained
            .runs
            .iter()
            .map(|run| retained.executed_decks.get(run.id).is_some())
            .collect::<Vec<_>>();
        (run_ids(app), decks)
    };
    let before = kept(&user.app);
    assert_eq!(before.1, [true, true], "each run keeps its deck");
    let test = user.app.state.model.sim_setup.active_plan_name().to_owned();

    user.app.state.project.pending_delete_cell = Some(("spares".into(), "first".into()));
    user.settle();
    let holds = |app: &RSpiceApp, cell: &str| {
        app.state
            .model
            .library_manager
            .get_library("spares")
            .is_some_and(|library| library.get_cell(cell).is_some())
    };
    assert!(!holds(&user.app, "first"), "the cell is deleted");
    assert_eq!(kept(&user.app), before, "after the cell");
    user.app.execute_command_key(ids::UNDO);
    user.settle();
    assert!(holds(&user.app, "first"), "Undo puts the cell back");
    assert_eq!(kept(&user.app), before, "after Undo");
    user.app
        .state
        .delete_library("spares")
        .expect("the library is deleted");
    user.settle();
    assert_eq!(kept(&user.app), before, "after the library");
    assert_eq!(*user.app.state.model.sim_setup.active_plan_name(), test);
    user.app.execute_command_key(ProjectCommand::Save.key());
    user.wait_for("the save", |app| !has_unsaved_changes_fresh(&app.state));
    drop(user);
    assert_eq!(kept(&reopened(&path)), before, "in the file");
    remove(&path);
}

/// Closing the project before its latest run was written to its file
/// writes the run first: by Close project, by safe mode, and by a start
/// that opens no project. The file and the folder beside it hold every run.
#[test]
fn closing_the_project_at_once_after_a_run_keeps_every_run() {
    use rspice_app_state::state::write_policy::LocalSafeModeOptions;
    use rspice_app_state::workbench::preferences::ChoicePreference;

    type Leave = fn(&mut User);
    let ways: [(&str, Leave); 3] = [
        ("close", |user| {
            user.app
                .execute_command_key(ProjectCommand::CloseProject.key());
        }),
        ("safe-mode", |user| {
            crate::workbench::session::project_transactions::start_local_safe_mode(
                &mut user.app.state,
                LocalSafeModeOptions {
                    isolate_prior_documents: true,
                    ..Default::default()
                },
            )
            .expect("safe mode starts");
        }),
        ("no-project-start", |user| {
            user.app
                .state
                .model
                .preferences
                .set_choice(ChoicePreference::StartupProject, 1)
                .expect("a start without a project can be chosen");
            user.app.state.apply_startup_project_choice();
        }),
    ];
    for (name, leave) in ways {
        let (mut user, path) = saved_example(&format!("run-results-{name}"));
        run_at(&mut user, "2k");
        written(&mut user);
        run_at(&mut user, "3k");
        let ran = run_ids(&user.app);
        assert_eq!(ran.len(), 2);
        leave(&mut user);
        assert!(
            !user.app.state.platform.project_lifecycle.is_open(),
            "{name}: the project closes with nothing asked"
        );
        user.settle();
        drop(user);
        assert_eq!(
            run_ids(&reopened(&path)),
            ran,
            "{name}: the file holds both"
        );
        assert_eq!(results_files(&path).len(), 2, "{name}");
        remove(&path);
    }
}

/// The project file changed on disk by another window, then a run: its
/// results cannot be written, so they are unsaved work. Save asks which
/// version to keep, and closing asks as well.
#[test]
fn results_a_changed_file_keeps_out_are_unsaved_work() {
    let (mut user, path) = saved_example("run-results-changed-outside");
    let mut other = reopened(&path);
    assert!(crate::workbench::app_state::services_access::open_anyway(
        &mut other.state
    ));
    other.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Capacitor, Point::new(400, 0));
    });
    other.state.sync_active_schematic_to_workspace();
    assert!(other.state.save_project_to_path(&path));
    drop(other);
    run(&mut user);
    user.wait_for("the refusal", refused);
    user.settle();
    assert_eq!(marks(&user).0, UNSAVED);
    assert!(has_unsaved_changes_fresh(&user.app.state));

    user.app
        .execute_command_key(ProjectCommand::CloseProject.key());
    assert!(
        user.app.state.platform.project_lifecycle.is_open()
            && user
                .app
                .state
                .workbench
                .project_review_dialog
                .request
                .is_some(),
        "closing asks"
    );
    user.app.state.workbench.project_review_dialog.close();
    user.app.execute_command_key(ids::SAVE);
    user.wait_for("the question", |app| {
        app.state.platform.project_lifecycle.save_conflict.is_some()
    });
    remove(&path);
}

/// One run of the file damaged: the others open, the damaged one is named,
/// and no later write takes its record or its results out of the project.
/// Clearing the history does.
#[test]
fn a_damaged_run_stays_in_the_file_and_the_others_open() {
    let (mut user, path) = saved_example("run-results-damaged");
    for resistance in ["2k", "3k", "4k"] {
        run_at(&mut user, resistance);
        written(&mut user);
    }
    let ran = run_ids(&user.app);
    drop(user);
    let files = results_files(&path);
    assert_eq!(files.len(), 3);
    let runs = |path: &Path| -> Vec<serde_json::Value> {
        let text = std::fs::read_to_string(path).expect("the project file");
        let project: serde_json::Value = serde_json::from_str(&text).expect("a JSON file");
        project["simulation_results"]["runs"]
            .as_array()
            .expect("the runs")
            .clone()
    };
    // The middle run's record as no RSpice wrote it: once a value of the
    // wrong kind, which does not read, and once an analysis it does not know.
    for damage in ["does not read", "does not check"] {
        let text = std::fs::read_to_string(&path).expect("the project file");
        let mut project: serde_json::Value = serde_json::from_str(&text).expect("a JSON file");
        let run = &mut project["simulation_results"]["runs"][1];
        if damage == "does not read" {
            run["success"] = "yes".into();
        } else {
            run["success"] = true.into();
            run["analyses"][0]["analysis_type"] = "FutureAnalysis".into();
        }
        std::fs::write(&path, serde_json::to_string(&project).expect("it encodes"))
            .expect("the damaged file is written");
        let damaged = runs(&path)[1].clone();

        let mut user = User::new(reopened(&path));
        user.settle();
        let opened = run_ids(&user.app);
        assert_eq!(opened, [ran[0].clone(), ran[2].clone()], "{damage}");
        assert!(
            user.app
                .state
                .model
                .log_buffer
                .entries()
                .any(|entry| entry.message.contains("so it is not in the run history")),
            "{damage}: the run is named"
        );
        run_and_delete_it(&mut user);
        assert_eq!(runs(&path)[1], damaged, "{damage}: its record is as it was");
        assert_eq!(
            results_files(&path),
            files,
            "{damage}: its results stay beside the project"
        );
        drop(user);
    }
    let mut user = User::new(reopened(&path));
    user.settle();
    user.app.state.model.simulation.clear_runs();
    written(&mut user);
    assert!(run_ids(&reopened(&path)).is_empty());
    let text = std::fs::read_to_string(&path).expect("the project file");
    assert!(!text.contains(&ran[1]), "clearing the history takes it out");
    remove(&path);
}

/// A run, written to the file, and deleted again, which is written too.
fn run_and_delete_it(user: &mut User) {
    run(user);
    written(user);
    let made = user.app.state.model.simulation.retained.runs[0].run_id;
    user.app
        .state
        .model
        .simulation
        .delete_runs(|run| run.run_id != made);
    // The deleted run can be restored until the project closes.
    user.app
        .state
        .model
        .simulation
        .retained
        .deleted_runs
        .clear();
    written(user);
}

/// A save whose recovery folder cannot be written keeps no checkpoint of the
/// version it replaces, so the results only that version reads stay beside
/// the project, and the reader is told.
#[test]
fn results_stay_beside_the_project_until_a_checkpoint_keeps_them() {
    let (mut user, path) = saved_example("run-results-no-checkpoint");
    run_at(&mut user, "2k");
    written(&mut user);
    assert!(user.app.state.save_project_to_path(&path));
    let files = results_files(&path);
    assert_eq!(files.len(), 1);
    let recovery = path.with_file_name("RC Lowpass Filter.rspice-recovery");
    let _ = std::fs::remove_dir_all(&recovery);
    std::fs::write(&recovery, b"no folder").expect("the recovery folder's name is taken");

    let retained = |user: &mut User| {
        let simulation = &mut user.app.state.model.simulation;
        simulation.delete_runs(|_| false);
        simulation.retained.deleted_runs.clear();
    };
    retained(&mut user);
    assert!(user.app.state.save_project_to_path(&path));
    assert!(
        run_ids(&reopened(&path)).is_empty(),
        "the file holds no run"
    );
    assert_eq!(results_files(&path), files);
    assert!(
        user.app
            .state
            .model
            .log_buffer
            .entries()
            .any(|entry| entry.message.starts_with("Checkpoints not updated")),
        "the reader is told"
    );

    std::fs::remove_file(&recovery).expect("the recovery folder can be made again");
    run_at(&mut user, "3k");
    assert!(user.app.state.save_project_to_path(&path));
    assert_eq!(
        results_files(&path).len(),
        1,
        "a save that keeps its checkpoint lets go of what nothing reads"
    );
    remove(&path);
}

#[derive(Default)]
struct MemoryStorage(std::collections::HashMap<String, String>);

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

/// A session stored without its runs, as one that could not keep their
/// results is, says nothing of the runs in the project's file: the next
/// start has them all, and its writes keep them. A run deleted before the
/// session ended, which the file still held, stays deleted.
#[test]
fn a_start_after_a_session_without_its_runs_has_the_runs_of_the_file() {
    use crate::workbench::app_state::AppState;

    let (mut user, path) = saved_example("run-results-lost-session");
    for resistance in ["2k", "3k", "4k"] {
        run_at(&mut user, resistance);
        written(&mut user);
    }
    let ran = run_ids(&user.app);
    let deleted = user.app.state.model.simulation.retained.runs[0].run_id;
    user.app
        .state
        .model
        .simulation
        .delete_runs(|run| run.run_id != deleted);
    rspice_app_services::io::result_segments::close_without_session_results();
    let mut storage = MemoryStorage::default();
    user.app.state.store_session(&mut storage);
    drop(user);

    let mut app = RSpiceApp::test_instance();
    app.state = AppState::restore_eframe_session(&storage).expect("a stored session");
    assert!(
        run_ids(&app).is_empty(),
        "the session was stored without its runs"
    );
    app.state.open_session_project();
    assert_eq!(run_ids(&app), ran[1..], "the start has the file's runs");
    let mut user = User::new(app);
    run(&mut user);
    written(&mut user);
    let all = run_ids(&user.app);
    assert_eq!(all[1..], ran[1..]);
    drop(user);
    assert_eq!(run_ids(&reopened(&path)), all, "the file keeps them");
    assert_eq!(results_files(&path).len(), 3);
    remove(&path);
}
