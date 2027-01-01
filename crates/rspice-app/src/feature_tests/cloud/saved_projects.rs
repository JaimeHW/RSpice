//! Projects that another computer saved in the cloud: this one opens them,
//! takes a newer version, goes back to an older one and opens one as a copy,
//! and nothing that either computer made is lost.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rspice_app_cloud::services::cloud_account::CloudAccountService;
use rspice_app_cloud::services::saves::test_cloud::TestCloud;
use rspice_app_cloud::workbench::saves::{Ask, DownloadTrouble, Known, Sending};
use rspice_app_design::schematic::symbols::SymbolLibrary;
use rspice_app_services::workbench::lifecycle::project_checkpoint;
use rspice_app_services::workbench::lifecycle::project_lifecycle::canonical_native_path;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::diagnostics::LogSeverity;
use rspice_app_state::state::{ComponentType, Point, SimulationRunLifecycle};
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_workbench::workbench::app::dialogs::confirmation_state::ConfirmationResponse;
use rspice_app_workbench::workbench::framework::requests::SheetRequest;
use rspice_project::cloud::CloudBinding;
use uuid::Uuid;

use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;
use crate::workbench::session::project_transactions::create_example_project;

const ME: Uuid = Uuid::from_u128(0xada);
const PROJECT: Uuid = Uuid::from_u128(0xd1);
const NAME: &str = "Divider";
/// The model file that the project reads from its folder.
const MODEL: &str = "models/diode.lib";
const WITHOUT_RESULTS: &str = "The results of this project were not saved in the cloud.";

/// A folder of its own under the temporary folder, gone when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("rspice-from-cloud-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&folder).expect("the folder is made");
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The computer that made the project, whose files the tests put in the
/// cloud.
struct Workshop {
    replay: Replay,
    file: PathBuf,
}

impl Workshop {
    /// A divider on the first of two sheets that reads a model file, with two
    /// runs.
    fn new(folder: &Path) -> Self {
        let model = folder.join(MODEL);
        std::fs::create_dir_all(model.parent().unwrap()).expect("the folder is made");
        std::fs::write(&model, ".model dlinked D (IS=1e-14)\n").expect("the model is written");
        let mut app = RSpiceApp::test_instance();
        create_example_project(&mut app.state, EXAMPLES[1]).expect("the example opens");
        (app.state.model.model_library_manager)
            .load_library_file(&model, None)
            .expect("the model file reads");
        let binding = CloudBinding {
            id: PROJECT,
            account: ME,
        };
        (app.state.model.workspace.content).set_cloud(Some(binding));
        let mut replay = session(app);
        let sheets = |app: &RSpiceApp| {
            let sheets = app.state.model.active_sheet_catalog()?.sheets();
            let front = app.state.model.active_sheet_id()?;
            Some((sheets.len(), sheets[0].id() == front))
        };
        (replay.app).execute_command_key(SheetsCommand::NewSheet.key());
        until(&mut replay, "the second sheet is there", |app| {
            sheets(app) == Some((2, false))
        });
        (replay.app).execute_command_key(SheetsCommand::PreviousSheet.key());
        until(&mut replay, "the first sheet is in front", |app| {
            sheets(app) == Some((2, true))
        });
        run(&mut replay);
        run(&mut replay);
        let mut workshop = Self {
            replay,
            file: folder.join(format!("{NAME}.rspiceproj")),
        };
        workshop.save();
        workshop
    }

    fn save(&mut self) {
        let state = &mut self.replay.app.state;
        assert!(state.save_project_to_path(&self.file), "it is saved");
    }

    /// Draw one more part, and save the version in the cloud.
    fn send_next(&mut self, cloud: &TestCloud, with_results: bool) {
        draw(&mut self.replay.app);
        self.save();
        self.send(cloud, with_results);
    }

    fn send(&self, cloud: &TestCloud, with_results: bool) {
        let saved_at = "2026-12-21T12:00:00Z";
        let linked = [MODEL];
        cloud.save_from(
            PROJECT,
            NAME,
            "Workshop",
            saved_at,
            &self.file,
            &linked,
            with_results,
        );
    }
}

pub(super) fn session(mut app: RSpiceApp) -> Replay {
    app.symbol_library = SymbolLibrary::load_embedded().ok();
    Replay::of(app)
}

/// The second computer, where the same person is signed in.
fn computer(cloud: &TestCloud) -> Replay {
    let mut app = RSpiceApp::test_instance();
    app.cloud.account = CloudAccountService::at(&cloud.url(), &cloud.url());
    app.cloud.account.sign_in_as(Some(ME), &["cloud_saves"]);
    app.cloud.saves.facts.computer = "Desk".to_owned();
    session(app)
}

/// The second computer with the newest version open, which it has in
/// `folder`.
fn computer_with_project(cloud: &TestCloud, folder: &Path) -> Replay {
    let mut replay = computer(cloud);
    read_projects(&mut replay);
    replay.app.cloud.saves.ask(Ask::Open {
        project: PROJECT,
        folder: Some(folder.to_path_buf()),
    });
    until(&mut replay, "the project is open", |app| {
        file(app).is_some() && app.cloud.saves.facts.download.is_none()
    });
    settle_results(&mut replay);
    replay
}

pub(super) fn read_projects(replay: &mut Replay) {
    replay.app.cloud.saves.ask(Ask::ReadProjects);
    until(replay, "the projects are listed", |app| {
        matches!(app.cloud.saves.facts.projects, Known::Is(_))
    });
}

fn until(replay: &mut Replay, what: &str, done: impl Fn(&RSpiceApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done(&replay.app) {
        let facts = &replay.app.cloud.saves.facts;
        assert!(
            Instant::now() < deadline,
            "{what}: never. Download: {:?}. Asked: {:?}. Said: {:?}",
            facts.download,
            facts.asked,
            warnings(&replay.app)
        );
        replay.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Wait until the kept results of the open project are checked.
fn settle_results(replay: &mut Replay) {
    until(replay, "the results are checked", |app| {
        app.state.platform.segment_checks.is_empty()
    });
}

/// Run the project with another resistor, so that no other run has the same
/// results.
pub(super) fn run(replay: &mut Replay) {
    static OHMS: AtomicU32 = AtomicU32::new(10_001);
    let ohms = OHMS.fetch_add(1, Ordering::Relaxed).to_string();
    let state = &mut replay.app.state;
    state.model.schematic.with_undo("Change", |schematic| {
        (schematic.document_mut_for_test().components.iter_mut())
            .find(|part| part.kind == ComponentType::Resistor)
            .expect("the divider has a resistor")
            .value = ohms;
    });
    state.sync_active_schematic_to_workspace();
    let before = runs(&replay.app);
    replay.app.execute_command_key(SimulateCommand::Run.key());
    until(replay, "the run ends", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before && !simulation.execution.has_active_execution()
    });
    let newest = &replay.app.state.model.simulation.retained.runs[0];
    assert_eq!(newest.lifecycle, SimulationRunLifecycle::Completed);
}

fn runs(app: &RSpiceApp) -> usize {
    app.state.model.simulation.retained.runs.len()
}

/// The runs whose results can be read.
fn whole_runs(app: &RSpiceApp) -> usize {
    (app.state.model.simulation.retained.runs.iter())
        .filter(|run| run.unread_results().is_none())
        .count()
}

/// The open project's file.
fn file(app: &RSpiceApp) -> Option<PathBuf> {
    canonical_native_path(&app.state.platform)
}

fn is_file(app: &RSpiceApp, path: &Path) -> bool {
    file(app).is_some_and(|file| {
        std::fs::canonicalize(file).expect("the file is there")
            == std::fs::canonicalize(path).expect("the file is where it was put")
    })
}

fn draw(app: &mut RSpiceApp) {
    let parts = parts(app) as i32;
    app.state.model.schematic.with_undo("Place", |schematic| {
        schematic.add_component(ComponentType::Ground, Point::new(40 * parts, 400));
    });
    app.state.sync_active_schematic_to_workspace();
}

fn parts(app: &RSpiceApp) -> usize {
    app.state.model.schematic.document().components.len()
}

/// What the Console warns of.
fn warnings(app: &RSpiceApp) -> Vec<String> {
    (app.state.model.log_buffer.entries())
        .filter(|entry| matches!(entry.severity, LogSeverity::Warning | LogSeverity::Error))
        .map(|entry| entry.message.clone())
        .collect()
}

/// The files with results beside the project in `file`.
fn results(file: &Path) -> Vec<String> {
    let folder = rspice_formats::project_results::segment_folder(file);
    let mut names: Vec<String> = (folder.read_dir().expect("the project has results"))
        .map(|entry| {
            let name = entry.expect("the folder is read").file_name();
            name.to_string_lossy().into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Whether `folder` has nothing in it that a download left.
fn is_tidy(folder: &Path) -> bool {
    !(folder.read_dir().expect("the folder is read")).any(|entry| {
        let name = entry.expect("the folder is read").file_name();
        name.to_string_lossy().starts_with(".rspice-cloud")
    })
}

#[test]
fn a_project_of_another_computer_opens_with_its_runs_and_runs_again() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, true);
    drop(workshop);
    std::fs::remove_dir_all(folders.0.join("workshop")).expect("nothing is read from there");

    let here = folders.0.join("here");
    let mut replay = computer_with_project(&cloud, &here);
    let path = here.join(NAME).join(format!("{NAME}.rspiceproj"));
    assert!(is_file(&replay.app, &path), "{:?}", file(&replay.app));
    assert_eq!((runs(&replay.app), whole_runs(&replay.app)), (2, 2));
    assert_eq!(warnings(&replay.app), Vec::<String>::new());
    assert!(is_tidy(&here));

    // The run reads the model file that came with the project.
    let cards = (replay.app.state.model.run_reference_model_cards()).expect("the models are read");
    assert!(cards.join("\n").to_lowercase().contains(".model dlinked"));
    run(&mut replay);
    assert_eq!((runs(&replay.app), whole_runs(&replay.app)), (3, 3));

    // It is on this computer now, so nothing comes again.
    assert!(!cloud.take_downloaded().is_empty());
    replay.app.cloud.saves.ask(Ask::Open {
        project: PROJECT,
        folder: Some(folders.0.join("elsewhere")),
    });
    for _ in 0..5 {
        replay.frame(Vec::new());
    }
    assert!(is_file(&replay.app, &path));
    assert_eq!(cloud.take_downloaded(), Vec::<String>::new());
    assert!(!folders.0.join("elsewhere").exists());
}

#[test]
fn a_newer_version_takes_nothing_that_only_this_computer_has() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let mut workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, true);
    let here = folders.0.join("here");
    let mut replay = computer_with_project(&cloud, &here);
    let path = file(&replay.app).expect("the project has a file");

    // This computer shows the other sheet, and has a run of its own.
    let model = &replay.app.state.model;
    let first = model.active_sheet_id().expect("a sheet is in front");
    let second = (model.active_sheet_catalog())
        .and_then(|sheets| sheets.next_sheet(first))
        .expect("the project has two sheets");
    (replay.app.state.workbench.outbox).push(SheetRequest::Open(second));
    until(&mut replay, "the other sheet is in front", |app| {
        app.state.model.active_sheet_id() == Some(second)
    });
    let before = results(&path);
    run(&mut replay);
    assert!(replay.app.state.save_project_to_path(&path));
    let own: Vec<String> = (results(&path).into_iter())
        .filter(|name| !before.contains(name))
        .collect();
    assert!(!own.is_empty());
    until(&mut replay, "the run is in the cloud", |app| {
        let here = app.cloud.saves.facts.here.as_ref();
        let in_cloud = here.and_then(|here| here.cloud.as_ref());
        cloud.versions(PROJECT) == [1, 2]
            && in_cloud.is_some_and(|cloud| matches!(cloud.sending, Sending::Done { .. }))
    });
    let workspace = replay.app.state.workbench.workspace;

    workshop.send_next(&cloud, true);
    let drawn = parts(&workshop.replay.app);
    cloud.take_downloaded();
    replay.app.cloud.saves.ask(Ask::GoBack {
        project: PROJECT,
        number: 3,
    });
    until(&mut replay, "the newer version is open", |app| {
        runs(app) == 2 && app.cloud.saves.facts.asked.is_none()
    });
    settle_results(&mut replay);
    for _ in 0..3 {
        replay.frame(Vec::new());
    }
    let app = &replay.app;
    assert!(is_file(app, &path));
    assert_eq!(app.cloud.saves.facts.download, None);
    assert_eq!(app.state.model.active_sheet_id(), Some(second));
    assert_eq!(app.state.workbench.workspace, workspace);
    assert_eq!((parts(app), whole_runs(app)), (drawn, 2));
    assert_eq!(warnings(app), Vec::<String>::new());
    assert_eq!(cloud.versions(PROJECT), [1, 2, 3], "nothing was made there");
    // Only the project file is new: the model and the results were here.
    assert!(
        cloud.take_downloaded().len()
            <= 1 + std::fs::metadata(&path).unwrap().len() as usize / 10_000
    );

    // The run of this computer is in the version before, with its results.
    let there = results(&path);
    assert!(own.iter().all(|name| there.contains(name)));
    let kept = project_checkpoint::list(&app.state.model).expect("the checkpoints are listed");
    let kept = (kept.checkpoints.iter())
        .map(|kept| project_checkpoint::load(kept).expect("the checkpoint reads"))
        .find(|kept| kept.file.simulation_results.runs.iter().count() == 3)
        .expect("the version before is a checkpoint");
    let elsewhere = Default::default();
    let unread = (kept.file.simulation_results).runs_without_results(&elsewhere);
    assert!(unread.is_empty(), "{unread:?}");
}

#[test]
fn going_back_asks_about_unsaved_work_and_makes_the_old_version_the_newest() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let mut workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, true);
    let old = parts(&workshop.replay.app);
    workshop.send_next(&cloud, true);
    let here = folders.0.join("here");
    let mut replay = computer_with_project(&cloud, &here);
    let path = file(&replay.app).expect("the project has a file");
    assert_eq!(parts(&replay.app), old + 1);

    let back = Ask::GoBack {
        project: PROJECT,
        number: 1,
    };
    draw(&mut replay.app);
    replay.app.cloud.saves.ask(back.clone());
    let asks = |app: &RSpiceApp| app.state.workbench.confirmation_dialog.visible;
    until(&mut replay, "RSpice asks about the unsaved part", asks);
    (replay.app).handle_confirmation_response(ConfirmationResponse::Cancel);
    until(&mut replay, "nothing is asked any more", |app| {
        app.cloud.saves.facts.asked.is_none()
    });
    assert_eq!(parts(&replay.app), old + 2, "the part is still there");
    assert_eq!(cloud.versions(PROJECT), [1, 2], "nothing was asked there");

    replay.app.cloud.saves.ask(back);
    until(&mut replay, "RSpice asks again", asks);
    (replay.app).handle_confirmation_response(ConfirmationResponse::No);
    until(&mut replay, "the old version is open", |app| {
        parts(app) == old && app.cloud.saves.facts.asked.is_none()
    });
    settle_results(&mut replay);
    assert_eq!(cloud.versions(PROJECT), [1, 2, 3]);
    assert!(is_file(&replay.app, &path));
    assert_eq!(whole_runs(&replay.app), 2);
    assert!(!asks(&replay.app));

    // A version that does not open leaves everything as it was.
    let whole = std::fs::read(&path).expect("the project file is read");
    cloud.save_unreadable(PROJECT, NAME, "Workshop", "2026-12-22T12:00:00Z");
    replay.app.cloud.saves.ask(Ask::GoBack {
        project: PROJECT,
        number: 4,
    });
    until(&mut replay, "RSpice says why it does not open", |app| {
        let download = app.cloud.saves.facts.download.as_ref();
        download.is_some_and(|download| {
            matches!(&download.trouble, Some(DownloadTrouble::Failed(why)) if why.contains("could not be opened"))
        })
    });
    assert_eq!(std::fs::read(&path).expect("it is still there"), whole);
    assert_eq!(parts(&replay.app), old);
    replay.app.cloud.saves.ask(Ask::StopDownload);
    until(&mut replay, "the download is gone", |app| {
        let facts = &app.cloud.saves.facts;
        facts.download.is_none() && facts.asked.is_none()
    });
    assert!(is_tidy(path.parent().unwrap()));
    run(&mut replay);
    assert!(replay.app.state.save_project_to_path(&path), "work goes on");
}

#[test]
fn a_version_opened_as_a_copy_is_a_project_of_its_own() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let mut workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, true);
    let old = parts(&workshop.replay.app);
    workshop.send_next(&cloud, true);
    let here = folders.0.join("here");
    let mut replay = computer_with_project(&cloud, &here);
    let path = file(&replay.app).expect("the project has a file");
    let project = replay.app.state.model.workspace.content.project.id();
    let whole = std::fs::read(&path).expect("the project file is read");

    replay.app.cloud.saves.ask(Ask::ReadVersions(PROJECT));
    until(&mut replay, "the versions are listed", |app| {
        matches!(app.cloud.saves.facts.versions, Known::Is(_))
    });
    replay.app.cloud.saves.ask(Ask::OpenAsCopy {
        project: PROJECT,
        number: 1,
    });
    let name = format!("{NAME}, 21 Dec 2026");
    until(&mut replay, "the copy is open", |app| {
        app.state.model.workspace.content.project.id() != project
    });
    settle_results(&mut replay);
    let app = &replay.app;
    let content = &app.state.model.workspace.content;
    assert!(is_file(
        app,
        &path.with_file_name(format!("{name}.rspiceproj"))
    ));
    assert_eq!(content.project.name(), name);
    assert_eq!(content.cloud, None);
    assert_eq!((parts(app), whole_runs(app)), (old, 2));
    assert_eq!(warnings(app), Vec::<String>::new());
    assert_eq!(std::fs::read(&path).expect("it is still there"), whole);

    // The project still has its own file here.
    cloud.take_downloaded();
    replay.app.cloud.saves.ask(Ask::Open {
        project: PROJECT,
        folder: None,
    });
    until(&mut replay, "the project is open again", |app| {
        is_file(app, &path)
    });
    assert_eq!(cloud.take_downloaded(), Vec::<String>::new());
}

#[test]
fn a_version_without_results_keeps_its_runs_through_a_save() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, false);
    drop(workshop);
    std::fs::remove_dir_all(folders.0.join("workshop")).expect("nothing is read from there");

    let mut replay = computer_with_project(&cloud, &folders.0.join("here"));
    let path = file(&replay.app).expect("the project has a file");
    assert_eq!((runs(&replay.app), whole_runs(&replay.app)), (2, 0));
    let said = warnings(&replay.app);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(WITHOUT_RESULTS), "{said:?}");

    draw(&mut replay.app);
    let drawn = parts(&replay.app);
    assert!(replay.app.state.save_project_to_path(&path));
    assert!(replay.app.state.load_project_from_path(&path));
    settle_results(&mut replay);
    for _ in 0..3 {
        replay.frame(Vec::new());
    }
    assert_eq!((runs(&replay.app), parts(&replay.app)), (2, drawn));
    assert_eq!(warnings(&replay.app), said, "it is said once");

    // A new run is kept beside them.
    run(&mut replay);
    assert!(replay.app.state.save_project_to_path(&path));
    assert!(replay.app.state.load_project_from_path(&path));
    settle_results(&mut replay);
    assert_eq!((runs(&replay.app), whole_runs(&replay.app)), (3, 1));
    assert_eq!(warnings(&replay.app), said);
}

#[test]
fn what_is_changed_in_the_cloud_is_right_in_the_lists_at_once() {
    let (cloud, folders) = (TestCloud::start(), Folder::new());
    let mut workshop = Workshop::new(&folders.0.join("workshop"));
    workshop.send(&cloud, true);
    workshop.send_next(&cloud, true);
    let mut replay = computer_with_project(&cloud, &folders.0.join("here"));
    let path = file(&replay.app).expect("the project has a file");
    replay.app.cloud.saves.ask(Ask::ReadVersions(PROJECT));
    let versions = |app: &RSpiceApp| match &app.cloud.saves.facts.versions {
        Known::Is(versions) => (versions.versions.iter())
            .map(|version| version.number)
            .collect(),
        _ => Vec::new(),
    };
    until(&mut replay, "the versions are listed", |app| {
        versions(app) == [2, 1]
    });
    // The change is over and nothing failed.
    let is_done = |app: &RSpiceApp| app.cloud.saves.facts.asked.is_none();
    let listed = |app: &RSpiceApp| match &app.cloud.saves.facts.projects {
        Known::Is(projects) => (projects.iter())
            .map(|listed| listed.project.name.clone())
            .collect(),
        _ => Vec::new(),
    };

    replay.app.cloud.saves.ask(Ask::Rename {
        project: PROJECT,
        name: " Half of it ".to_owned(),
    });
    replay.frame(Vec::new());
    assert!(!is_done(&replay.app), "it is under way");
    until(&mut replay, "it has the new name", is_done);
    assert_eq!(listed(&replay.app), ["Half of it"]);
    assert_eq!(cloud.name(PROJECT).as_deref(), Some("Half of it"));

    replay.app.cloud.saves.ask(Ask::DeleteVersion {
        project: PROJECT,
        number: 1,
    });
    replay.frame(Vec::new());
    until(&mut replay, "the version is gone", is_done);
    assert_eq!(versions(&replay.app), [2]);
    assert_eq!(cloud.versions(PROJECT), [2]);

    // The server is not there: it is said, and the list stays.
    cloud.set_down(true);
    replay
        .app
        .cloud
        .saves
        .ask(Ask::DeleteProject { project: PROJECT });
    until(&mut replay, "it says that it failed", |app| {
        (app.cloud.saves.facts.asked.as_ref()).is_some_and(|asked| asked.failed.is_some())
    });
    assert_eq!(listed(&replay.app), ["Half of it"]);
    cloud.set_down(false);
    replay
        .app
        .cloud
        .saves
        .ask(Ask::DeleteProject { project: PROJECT });
    replay.frame(Vec::new());
    until(&mut replay, "the project is gone", is_done);
    assert_eq!(listed(&replay.app), Vec::<String>::new());
    assert_eq!(cloud.versions(PROJECT), Vec::<u32>::new());
    assert!(path.is_file(), "the file on this computer stays");
}
