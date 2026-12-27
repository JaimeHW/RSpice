//! Going back to a checkpoint: one put back in the open project brings its
//! results back, and a project file that will not open is reached through
//! its checkpoints: offered when the open fails, and listed on the
//! launcher's Recovery page.

#![cfg(not(target_arch = "wasm32"))]

use super::recovery_frames::{app_frame, click_on, offscreen, paint_until, painted, saved_project};
use crate::workbench::RSpiceApp;
use crate::workbench::app_state::AppState;
use crate::workbench::app_state::services_access::restore_checkpoint_in_place;
use rspice_app_services::workbench::lifecycle::project_checkpoint::{
    ProjectCheckpointReason, create, keep_unsaved_checkpoints_in, load,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::canonical_native_path;
use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;
use rspice_app_state::state::{ComponentType, Point};

/// One more part on the open schematic.
fn edit(app: &mut RSpiceApp, index: i32) {
    app.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Capacitor, Point::new(40 * index, 0));
    });
}

fn parts(app: &RSpiceApp) -> usize {
    app.state
        .model
        .schematic
        .editor_ref()
        .design
        .document()
        .components
        .len()
}

/// A checkpoint's results come back with it: a run the project dropped after
/// the checkpoint is retained again once the checkpoint is restored.
#[test]
fn a_restored_checkpoint_brings_its_results_back() {
    let root = unique_temp_dir("restore-results");
    let _unsaved = keep_unsaved_checkpoints_in(root.join("unsaved"));
    let mut state: AppState =
        rspice_app_runs::simulation::controller::test_execution::run_manual_batch_session(
            "a run restored with its checkpoint
V1 in 0 PULSE(0 1 0 1u 1u 50u 100u)
R1 in out 1k
C1 out 0 10n
.tran 0.1u 300u
.end
",
        );
    state.open_project_session();
    assert!(state.save_project_to_path(&root.join("runs.rspiceproj")));
    let runs = state.model.simulation.retained.runs.len();
    assert!(runs > 0, "the session holds its run");
    let checkpoint = create(&mut state, ProjectCheckpointReason::LibraryDeletion)
        .expect("the checkpoint is written");
    drop(std::mem::take(&mut state.model.simulation));
    assert_eq!(state.model.simulation.retained.runs.len(), 0);

    restore_checkpoint_in_place(&mut state, load(&checkpoint).expect("read back"))
        .expect("the checkpoint is restored");
    assert_eq!(
        state.model.simulation.retained.runs.len(),
        runs,
        "the run is retained again"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

/// The save picker of a test: it answers with the path it holds, as if the
/// reader had picked it.
struct PickedPath(std::path::PathBuf);

impl rspice_app_services::workbench::workflows::export_workflow::ExportWorkflowIo for PickedPath {
    fn show_save_dialog(
        &self,
        _config: rspice_app_services::workbench::workflows::export_workflow::SaveDialogConfig<'_>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        Ok(Some(self.0.clone()))
    }

    fn write_text_file(&self, _path: &std::path::Path, _contents: &str) -> Result<(), String> {
        Err("no text is exported here".to_owned())
    }

    fn write_waveform_csv(
        &self,
        _dataset: &rspice_app_services::io::WaveformDataset,
        _path: &std::path::Path,
    ) -> Result<(), String> {
        Err("no waveform is exported here".to_owned())
    }
}

/// A saved project with two more parts in a checkpoint, and its file cut
/// short: the folder, the file, and how many parts the checkpoint holds.
fn damaged_project(label: &str) -> (std::path::PathBuf, std::path::PathBuf, usize, Vec<u8>) {
    let (mut app, root) = saved_project(label);
    let file = root.join("idle.rspiceproj");
    edit(&mut app, 0);
    edit(&mut app, 1);
    let at_checkpoint = parts(&app);
    create(&mut app.state, ProjectCheckpointReason::LibraryDeletion)
        .expect("the checkpoint is written");
    drop(app);
    let bytes = std::fs::read(&file).expect("the file is read");
    std::fs::write(&file, &bytes[..bytes.len() / 2]).expect("the file is cut short");
    let damaged = std::fs::read(&file).expect("the damaged file is read");
    (root, file, at_checkpoint, damaged)
}

/// The copy is the open project, with the checkpoint's drawing, and the
/// damaged file is as it was.
fn opened_from_checkpoint(
    app: &RSpiceApp,
    copy: &std::path::Path,
    at_checkpoint: usize,
    file: &std::path::Path,
    damaged: &[u8],
) {
    assert_eq!(
        std::fs::canonicalize(canonical_native_path(&app.state.platform).expect("bound"))
            .expect("the bound file exists"),
        std::fs::canonicalize(copy).expect("the copy exists"),
        "the checkpoint, saved as a new project, is the open project"
    );
    assert_eq!(parts(app), at_checkpoint, "with the checkpoint's drawing");
    assert_eq!(
        std::fs::read(file).expect("the damaged file is read again"),
        damaged,
        "the damaged file is left as it is"
    );
}

/// A project file cut short does not open. The newest of its checkpoints
/// that reads intact is offered, and saving it as a new project opens it.
#[test]
fn a_truncated_project_file_opens_from_its_checkpoint() {
    let (root, file, at_checkpoint, damaged) = damaged_project("truncated-file");
    let copy = root.join("idle-recovered.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    app.export_workflow_io = Box::new(PickedPath(copy.clone()));
    assert!(
        !app.state.load_project_from_path(&file),
        "the damaged file does not open"
    );
    let ctx = offscreen();
    let asked = paint_until(&ctx, &mut app, |text| {
        text.contains("Open a checkpoint instead?")
    });
    assert!(
        painted(&asked).contains("\u{201c}Before library deletion\u{201d}, is from "),
        "the question names the checkpoint and its time:\n{}",
        painted(&asked)
    );
    assert!(
        !painted(&asked).contains(" UTC"),
        "on the reader's clock, as the Recovery page gives it:\n{}",
        painted(&asked)
    );
    app_frame(
        &ctx,
        &mut app,
        click_on(&asked, "Save as new project\u{2026}"),
    );
    for _ in 0..3 {
        app_frame(&ctx, &mut app, Vec::new());
    }
    opened_from_checkpoint(&app, &copy, at_checkpoint, &file, &damaged);
    let _ = std::fs::remove_dir_all(root);
}

/// On the launcher's Recovery page, select the checkpoint of the recent
/// project `file` and press Save as new project.
fn save_from_recovery_page(ctx: &egui::Context, app: &mut RSpiceApp, file: &std::path::Path) {
    use rspice_app_project::workbench::project::open_project_launcher;
    use rspice_app_project::workbench::project::workspace_state::ProjectLauncherPage;
    use rspice_app_services::services::recent_files::{RecentFile, RecentKind};

    app.state.platform.recent_files = vec![RecentFile {
        kind: RecentKind::Project,
        path: file.to_path_buf(),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
    }];
    open_project_launcher(
        &mut app.state.project,
        &mut app.state.workbench,
        &mut app.state.platform,
    );
    app.state.project.project_launcher_page = ProjectLauncherPage::Recovery;
    let shown = paint_until(ctx, app, |text| {
        text.lines().any(|line| line == "Project checkpoints")
            && text.lines().any(|line| line == "Before library deletion")
    });
    let row = click_where(&shown, |label| {
        label.starts_with("Checkpoint: Before library deletion, Taken: ")
    });
    app_frame(ctx, app, row);
    let selected = app_frame(ctx, app, Vec::new());
    app_frame(ctx, app, click_on(&selected, "Save as new project\u{2026}"));
    for _ in 0..3 {
        app_frame(ctx, app, Vec::new());
    }
}

/// The launcher's Recovery page lists the checkpoints kept beside a recent
/// project's file, under the project; one selected there is saved as a new
/// project and opened, without the damaged file ever opening.
#[test]
fn the_launcher_lists_a_recent_projects_checkpoints() {
    let (root, file, at_checkpoint, damaged) = damaged_project("launcher-checkpoints");
    let copy = root.join("idle-recovered.rspiceproj");
    let mut app = RSpiceApp::test_instance();
    app.export_workflow_io = Box::new(PickedPath(copy.clone()));
    save_from_recovery_page(&offscreen(), &mut app, &file);
    opened_from_checkpoint(&app, &copy, at_checkpoint, &file, &damaged);
    assert!(
        !app.state.project.project_launcher_open,
        "the launcher made way"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A checkpoint that cannot be saved as a new project says so on the
/// Recovery page, which lies over the notices, and the page stays.
#[test]
fn a_checkpoint_not_saved_says_so_on_the_recovery_page() {
    let (root, file, _, _) = damaged_project("launcher-refused");
    let copy = root.join("taken.rspiceproj");
    std::fs::write(&copy, "another file").expect("the name is taken");
    let mut app = RSpiceApp::test_instance();
    app.export_workflow_io = Box::new(PickedPath(copy.clone()));
    let ctx = offscreen();
    save_from_recovery_page(&ctx, &mut app, &file);
    let shown = app_frame(&ctx, &mut app, Vec::new());
    assert!(
        painted(&shown).contains("Not saved as a new project: "),
        "the page says it:\n{}",
        painted(&shown)
    );
    assert!(app.state.project.project_launcher_open, "the page stays");
    assert_eq!(
        std::fs::read_to_string(&copy).expect("the file is read"),
        "another file"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// What the failed open said, in its toast.
fn open_failure(app: &mut RSpiceApp, file: &std::path::Path) -> String {
    assert!(
        !app.state.load_project_from_path(file),
        "the file is damaged"
    );
    app.state.drain_notices(&egui::Context::default());
    let toast = app
        .state
        .workbench
        .toasts
        .queued()
        .last()
        .expect("the failed open is said");
    assert_eq!(toast.title(), "Project open failed");
    toast.message().to_owned()
}

/// A damaged project file's message says where to open a checkpoint of it
/// only when it keeps one, and names the page that lists it: History for the
/// open project's own file, the launcher's Recovery page for a recent
/// project.
#[test]
fn a_damaged_file_names_the_page_of_its_checkpoints_only_when_it_has_one() {
    use rspice_app_services::services::recent_files::{RecentFile, RecentKind};
    const CUT: &str = "The project file is damaged or incomplete: it ends before the project does.";

    // The open project's own file, cut short after a checkpoint of it.
    let (mut app, root) = saved_project("damaged-own-file");
    let file = root.join("idle.rspiceproj");
    create(&mut app.state, ProjectCheckpointReason::LibraryDeletion)
        .expect("the checkpoint is written");
    let bytes = std::fs::read(&file).expect("the file is read");
    std::fs::write(&file, &bytes[..bytes.len() / 2]).expect("the file is cut short");
    assert_eq!(
        open_failure(&mut app, &file),
        format!("{CUT} Restore its latest checkpoint from History.")
    );

    // Another project's file: named only once it is a recent project, which
    // the launcher's Recovery page lists.
    let mut other = RSpiceApp::test_instance();
    assert_eq!(open_failure(&mut other, &file), CUT);
    other.state.platform.recent_files = vec![RecentFile {
        kind: RecentKind::Project,
        path: file.clone(),
        opened_at_unix_ms: 0,
        pinned: false,
        missing: false,
    }];
    assert_eq!(
        open_failure(&mut other, &file),
        format!("{CUT} Open its latest checkpoint from the launcher's Recovery page.")
    );

    // With no checkpoint kept, nothing points at one.
    std::fs::remove_dir_all(root.join("idle.rspice-recovery"))
        .expect("the checkpoint folder is removed");
    assert_eq!(open_failure(&mut other, &file), CUT);
    assert_eq!(open_failure(&mut app, &file), CUT);
    let _ = std::fs::remove_dir_all(root);
}

/// A click on the first control whose spoken label passes `pick`.
fn click_where(output: &egui::FullOutput, pick: impl Fn(&str) -> bool) -> Vec<egui::Event> {
    let label = output
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("the frame publishes its tree")
        .nodes
        .iter()
        .find_map(|(_, node)| node.label().filter(|label| pick(label)))
        .unwrap_or_else(|| panic!("no control is announced as asked"));
    click_on(output, label)
}
