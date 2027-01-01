//! Projects that this computer saves in the cloud: what goes there by itself,
//! what waits for the person, and that nothing of either computer is lost.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rspice_app_cloud::services::cloud_account::CloudAccountService;
use rspice_app_cloud::services::saves::test_cloud::{ProjectFileRole, TestCloud, digest};
use rspice_app_cloud::workbench::saves::{
    Ask, EachSave, Here, InCloud, Known, NotSent, Question, Saves, Sending,
};
use rspice_app_services::io::file_exchange::{
    ScriptedChoice, script_next_choice, scripted_choices_remaining,
};
use rspice_app_services::workbench::lifecycle::project_lifecycle::{self, canonical_native_path};
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_workbench::workbench::framework::requests::ProjectFileAction;
use rspice_project::cloud::CloudBinding;
use uuid::Uuid;

use super::saved_projects::run;
use crate::feature_tests::replay::Replay;
use crate::workbench::RSpiceApp;
use crate::workbench::session::project_transactions::create_example_project;

const ADA: Uuid = Uuid::from_u128(0xada);
const MAX: Uuid = Uuid::from_u128(0x3a);
/// The model file that the project reads from its folder, and one that lies
/// elsewhere.
const MODEL: &str = "models/diode.lib";
const ELSEWHERE: &str = "shared.lib";

/// A computer with a project that was never in the cloud: `divider.rspiceproj`
/// and what it reads.
struct Computer {
    root: PathBuf,
    cloud: TestCloud,
    replay: Replay,
}

impl Drop for Computer {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).ok();
    }
}

impl Computer {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rspice-to-cloud-{}", Uuid::new_v4()));
        let cloud = TestCloud::start();
        let mut app = RSpiceApp::test_instance();
        create_example_project(&mut app.state, EXAMPLES[1]).expect("the example opens");
        for (model, name) in [
            (format!("project/{MODEL}"), "one"),
            (ELSEWHERE.into(), "two"),
        ] {
            let model = root.join(model);
            std::fs::create_dir_all(model.parent().unwrap()).expect("the folder is made");
            std::fs::write(&model, format!(".model {name} D (IS=1e-14)\n")).expect("it is written");
            (app.state.model.model_library_manager)
                .load_library_file(&model, None)
                .expect("the model file reads");
        }
        sign_in(&mut app, &cloud, &root);
        let mut computer = Self {
            root,
            cloud,
            replay: Replay::of(app),
        };
        let file = computer.file();
        assert!(computer.app().state.save_project_to_path(&file));
        computer.frames(3);
        computer
    }

    /// The same with the project in the cloud.
    fn with_project_in_cloud(each_save: EachSave) -> Self {
        let mut computer = Self::new();
        computer.ask(Ask::SaveToCloud {
            name: "Divider".to_owned(),
            each_save,
        });
        computer.until("the project is in the cloud", |computer| {
            computer.is_done(1)
        });
        computer
    }

    /// Close RSpice, start it again and open the project.
    fn start_again(&mut self) {
        let mut app = RSpiceApp::test_instance();
        sign_in(&mut app, &self.cloud, &self.root);
        self.replay = Replay::of(app);
        let file = self.file();
        assert!(self.app().state.load_project_from_path(&file));
    }

    fn app(&mut self) -> &mut RSpiceApp {
        &mut self.replay.app
    }

    fn file(&self) -> PathBuf {
        self.root.join("project").join("divider.rspiceproj")
    }

    fn sign_in_as(&mut self, person: Option<Uuid>) {
        (self.app().cloud.account).sign_in_as(person, &["cloud_saves"]);
    }

    fn ask(&mut self, ask: Ask) {
        self.app().cloud.saves.ask(ask);
        self.frames(1);
    }

    fn frames(&mut self, frames: usize) {
        for _ in 0..frames {
            self.replay.frame(Vec::new());
        }
    }

    fn until(&mut self, what: &str, is_so: impl Fn(&Self) -> bool) {
        let since = Instant::now();
        while !is_so(self) {
            let facts = &self.replay.app.cloud.saves.facts;
            assert!(
                since.elapsed() < Duration::from_secs(60),
                "{what}: never. Here: {:?}. Asked: {:?}. Question: {:?}",
                facts.here,
                facts.asked,
                facts.question,
            );
            self.frames(1);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Draw one more part.
    fn draw(&mut self) {
        let state = &mut self.app().state;
        let parts = state.model.schematic.document().components.len() as i32;
        state.model.schematic.with_undo("Place", |schematic| {
            schematic.add_component(ComponentType::Ground, Point::new(40 * parts, 400));
        });
        state.sync_active_schematic_to_workspace();
    }

    /// How many parts are on the sheet.
    fn parts(&self) -> usize {
        let model = &self.replay.app.state.model;
        model.schematic.document().components.len()
    }

    /// File > Save.
    fn save(&mut self) {
        let outbox = &mut self.app().state.workbench.outbox;
        outbox.push(ProjectFileAction::Save);
        self.frames(1);
        self.until("the project is saved", Self::is_saved);
        self.frames(1);
    }

    fn is_saved(&self) -> bool {
        let state = &self.replay.app.state;
        !state.asked_save_goes_on() && !project_lifecycle::has_unsaved_changes_fresh(state)
    }

    fn here(&self) -> &Here {
        (self.replay.app.cloud.saves.facts.here.as_ref()).expect("a project is open")
    }

    fn in_cloud(&self) -> &InCloud {
        self.here().cloud.as_ref().expect("it is in the cloud")
    }

    /// The project of the cloud that the open project says it is.
    fn cloud_of_file(&self) -> Option<CloudBinding> {
        self.replay.app.state.model.workspace.content.cloud
    }

    fn id(&self) -> Uuid {
        self.cloud_of_file().expect("it is in the cloud").id
    }

    /// Whether the last Save is version `number` in the cloud.
    fn is_done(&self, number: u32) -> bool {
        let sending = self.here().cloud.as_ref().map(|cloud| &cloud.sending);
        matches!(sending, Some(Sending::Done { .. })) && self.versions().last() == Some(&number)
    }

    fn versions(&self) -> Vec<u32> {
        self.cloud.versions(self.id())
    }

    fn question(&self) -> Option<&Question> {
        self.replay.app.cloud.saves.facts.question.as_ref()
    }

    fn not_sent(&self) -> Option<&NotSent> {
        match &self.in_cloud().sending {
            Sending::NotSent { why, .. } => Some(why),
            _ => None,
        }
    }

    /// The project file of a version in the cloud.
    fn version(&self, number: u32) -> Vec<u8> {
        (self.cloud.files(self.id(), number).into_iter())
            .find(|(role, ..)| *role == ProjectFileRole::Project)
            .map(|(.., bytes)| bytes)
            .expect("the version has a project file")
    }

    /// Another computer saves `bytes` as the newest version.
    fn save_elsewhere(&self, bytes: &[u8]) -> u32 {
        let name = "divider.rspiceproj".to_owned();
        let files = [(ProjectFileRole::Project, name, bytes.to_vec())];
        let saved_at = "2026-12-30T10:00:00Z";
        (self.cloud).save(self.id(), "Divider", "Laptop", saved_at, &files)
    }

    /// The project file on this computer.
    fn saved(&self) -> Vec<u8> {
        std::fs::read(self.file()).expect("the project file is read")
    }
}

fn sign_in(app: &mut RSpiceApp, cloud: &TestCloud, root: &std::path::Path) {
    app.cloud.saves = Saves::at_start(root.join("records"));
    app.cloud.account = CloudAccountService::at(&cloud.url(), &cloud.url());
    app.cloud.account.sign_in_as(Some(ADA), &["cloud_saves"]);
}

/// Every Save goes to the cloud from the moment that the person asks for it,
/// with what the project reads in its folder. What lies elsewhere is named.
#[test]
fn a_project_goes_to_the_cloud_with_each_save() {
    let mut computer = Computer::new();
    computer.app().state.cloud.saves.save_to_cloud = true;
    computer.until("its size is shown", |computer| {
        computer.here().sizes.is_some()
    });
    let stays = &computer.here().stays_here;
    assert!(
        stays.len() == 1 && stays[0].ends_with(ELSEWHERE),
        "{stays:?}"
    );
    computer.app().state.cloud.saves.save_to_cloud = false;
    assert_eq!(computer.here().cloud, None);

    computer.ask(Ask::SaveToCloud {
        name: "Half".to_owned(),
        each_save: EachSave::WithResults,
    });
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    assert_eq!(computer.version(1), computer.saved());
    assert_eq!(computer.cloud.name(computer.id()).as_deref(), Some("Half"));
    let files = computer.cloud.files(computer.id(), 1);
    let linked = (files.iter()).filter(|(role, ..)| *role == ProjectFileRole::Linked);
    assert_eq!(linked.map(|(_, name, _)| name).collect::<Vec<_>>(), [MODEL]);

    computer.app().state.cloud.saves.versions = true;
    let id = computer.id();
    computer.ask(Ask::ReadVersions(id));
    let listed = |computer: &Computer| match &computer.replay.app.cloud.saves.facts.versions {
        Known::Is(list) => (list.versions.iter())
            .map(|version| version.number)
            .collect(),
        _ => Vec::new(),
    };
    computer.until("the versions are listed", |computer| {
        listed(computer) == [1]
    });
    computer.cloud.take_uploaded();
    computer.draw();
    computer.save();
    computer.until("the next one is there", |computer| computer.is_done(2));
    assert_eq!(listed(&computer), [2, 1]);
    computer.app().state.cloud.saves.versions = false;
    assert_eq!(computer.version(2), computer.saved());
    let changed = (computer.cloud.files(computer.id(), 2).iter())
        .filter(|(role, ..)| matches!(role, ProjectFileRole::Project | ProjectFileRole::Preview))
        .map(|(.., bytes)| digest(bytes))
        .collect::<BTreeSet<_>>();
    let sent = computer.cloud.take_uploaded();
    assert_eq!(sent.len(), 2, "only what changed");
    assert_eq!(BTreeSet::from_iter(sent), changed);

    // There is nothing to save, and no version is made of it.
    computer.save();
    computer.frames(5);
    assert_eq!(computer.versions(), [1, 2]);
}

/// A project that has no file yet is asked where to save it first. It goes to
/// the cloud once it has one, and stays as it was when the person cancels.
#[test]
fn a_project_without_a_file_gets_one_first() {
    let mut computer = Computer::new();
    let state = &mut computer.app().state;
    create_example_project(state, EXAMPLES[1]).expect("the example opens");
    assert_eq!(canonical_native_path(&state.platform), None);
    let save = || Ask::SaveToCloud {
        name: "Divider".to_owned(),
        each_save: EachSave::WithResults,
    };
    script_next_choice(ScriptedChoice::Cancelled);
    computer.ask(save());
    computer.until("the dialog was answered", |_| {
        scripted_choices_remaining() == 0
    });
    computer.frames(5);
    assert_eq!(computer.cloud_of_file(), None);
    assert_eq!(computer.cloud.used(), 0);

    let file = computer.root.join("project").join("new.rspiceproj");
    script_next_choice(ScriptedChoice::Chose(file.clone()));
    computer.ask(save());
    computer.until("it is in the cloud", |computer| {
        computer.cloud_of_file().is_some() && computer.is_done(1)
    });
    assert_eq!(computer.version(1), std::fs::read(file).unwrap());
}

/// A run writes its results into the project's file by itself. They go to the
/// cloud with the next Save, also when nothing else is there to save.
#[test]
fn a_save_sends_the_results_that_kept_themselves() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    run(&mut computer.replay);
    computer.save();
    computer.until("the run is there", |computer| computer.is_done(2));
    let results = |computer: &Computer, number| {
        (computer.cloud.files(computer.id(), number).iter())
            .filter(|(role, ..)| *role == ProjectFileRole::Results)
            .count()
    };
    assert_eq!(results(&computer, 1), 0);
    assert!(results(&computer, 2) > 0);

    (computer.app()).execute_command_key(SimulateCommand::Run.key());
    computer.until("it ran again", |computer| {
        let state = &computer.replay.app.state;
        let simulation = &state.model.simulation;
        simulation.retained.runs.len() == 2
            && !simulation.execution.has_active_execution()
            && !project_lifecycle::has_unsaved_changes_fresh(state)
    });
    computer.frames(5);
    assert_eq!(computer.versions(), [1, 2], "nobody saved");
    computer.save();
    computer.until("the second run is there", |computer| computer.is_done(3));
    assert_eq!(computer.version(3), computer.saved());

    // Everything is there, and no version is made of it.
    computer.save();
    computer.until("it is compared", |computer| {
        matches!(computer.in_cloud().sending, Sending::Done { .. })
    });
    assert_eq!(computer.versions(), [1, 2, 3]);
}

/// A Save that does not happen leaves nothing in the cloud, and nothing of it
/// in the project.
#[test]
fn a_save_that_is_given_up_puts_nothing_in_the_cloud() {
    let mut computer = Computer::new();
    let other = computer.saved();
    computer.draw();
    computer.save();
    std::fs::write(computer.file(), &other).expect("another window saves the file");
    computer.ask(Ask::SaveToCloud {
        name: "Divider".to_owned(),
        each_save: EachSave::WithResults,
    });
    computer.until("RSpice asks what to do with the other file", |computer| {
        let lifecycle = &computer.replay.app.state.platform.project_lifecycle;
        lifecycle.save_conflict.is_some()
    });
    computer.frames(3);
    assert!(
        computer.cloud_of_file().is_some(),
        "the Save can still go on"
    );
    // The person keeps both as they are.
    let lifecycle = &mut computer.app().state.platform.project_lifecycle;
    lifecycle.save_conflict = None;
    computer.frames(3);
    assert_eq!(computer.cloud_of_file(), None);
    assert_eq!(computer.here().cloud, None);
    assert_eq!(computer.saved(), other);
    let records = computer.root.join("records");
    assert!(!records.exists() || records.read_dir().unwrap().next().is_none());
    assert_eq!(computer.cloud.used(), 0);
}

/// A Save without a connection waits, and goes out when RSpice is started
/// again and the project is open.
#[test]
fn a_save_without_a_connection_goes_out_after_a_restart() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    computer.cloud.set_down(true);
    computer.draw();
    computer.save();
    let waits = |computer: &Computer| matches!(computer.in_cloud().sending, Sending::Waits { .. });
    computer.until("it waits for the connection", waits);
    assert!(computer.replay.app.cloud.saves.facts.no_connection);
    let saved = computer.saved();
    computer.start_again();
    computer.frames(1);
    computer.until("it still waits", waits);
    computer.cloud.set_down(false);
    computer.until("it is there", |computer| computer.is_done(2));
    assert_eq!(computer.version(2), saved);
    assert!(!computer.replay.app.cloud.saves.facts.no_connection);

    // Opened once more, there is nothing to send and nothing to ask.
    computer.start_again();
    computer.frames(1);
    computer.until("it is the newest", |computer| computer.is_done(2));
    assert_eq!(computer.question(), None);
}

/// Another computer was faster. This one asks, and both versions are in the
/// list afterwards.
#[test]
fn mine_goes_over_the_one_of_another_computer_which_stays_in_the_list() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    assert_eq!(computer.save_elsewhere(b"Their version."), 2);

    // Nothing changed here since: the newer one is offered.
    computer.start_again();
    computer.until("the newer version is offered", |computer| {
        matches!(computer.question(), Some(Question::Newer { cloud, .. }) if cloud.number == 2)
    });
    computer.ask(Ask::OpenMine);
    assert_eq!(computer.question(), None);

    computer.draw();
    computer.save();
    let asks = |computer: &Computer| match computer.question() {
        Some(Question::SavedElsewhere { cloud, here }) => {
            cloud.number == 2 && cloud.computer == "Laptop" && here.size_bytes > 0
        }
        _ => false,
    };
    computer.until("RSpice asks which one counts", asks);
    assert_eq!(computer.versions(), [1, 2], "nothing is sent over it");
    let why = computer.not_sent();
    assert!(matches!(why, Some(NotSent::SavedElsewhere(newer)) if newer.number == 2));

    // The question comes again after a restart.
    computer.start_again();
    computer.until("RSpice asks again", asks);
    computer.ask(Ask::KeepMine);
    computer.until("mine is the newest", |computer| computer.is_done(3));
    assert_eq!(computer.question(), None);
    assert_eq!(computer.versions(), [1, 2, 3]);
    assert_eq!(computer.version(2), b"Their version.");
    assert_eq!(computer.version(3), computer.saved());
}

/// Nobody else sends the project, and it goes out when its owner is back.
#[test]
fn a_save_waits_for_its_owner() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    computer.sign_in_as(None);
    computer.draw();
    computer.save();
    computer.frames(5);
    assert_eq!(computer.not_sent(), Some(&NotSent::SignedOut));

    computer.sign_in_as(Some(MAX));
    computer.cloud.take_asked();
    computer.draw();
    computer.save();
    computer.frames(5);
    assert_eq!(computer.here().cloud, None, "it is not in the cloud of Max");
    assert_eq!(computer.cloud.take_asked(), Vec::<String>::new());
    assert_eq!(computer.versions(), [1]);

    computer.sign_in_as(Some(ADA));
    computer.until("it goes out", |computer| computer.is_done(2));
    assert_eq!(computer.version(2), computer.saved());
}

/// What each Save does can be changed at any time. A Save that the cloud has
/// no room for, or the plan no right to, goes out later.
#[test]
fn a_save_that_stays_here_goes_out_when_it_can() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithoutResults);
    computer.ask(Ask::EachSave(EachSave::StaysHere));
    computer.draw();
    computer.save();
    computer.frames(5);
    assert_eq!(computer.versions(), [1]);
    assert_eq!(computer.in_cloud().sending, Sending::Quiet);

    computer.cloud.set_room(1);
    computer.ask(Ask::SendAgain(EachSave::WithResults));
    computer.until("there is no room", |computer| {
        matches!(computer.not_sent(), Some(NotSent::StorageFull { .. }))
    });
    computer.cloud.set_room(1 << 30);
    computer.ask(Ask::EachSave(EachSave::WithResults));
    computer.until("it is there", |computer| computer.is_done(2));
    assert_eq!(computer.version(2), computer.saved());

    // Once the storage has room, it goes there by itself.
    computer.cloud.set_room(1);
    computer.ask(Ask::ReadProjects);
    computer.draw();
    computer.save();
    computer.until("there is no room again", |computer| {
        matches!(computer.not_sent(), Some(NotSent::StorageFull { .. }))
    });
    computer.cloud.set_room(1 << 30);
    computer.ask(Ask::ReadProjects);
    computer.until("it went by itself", |computer| computer.is_done(3));

    computer.cloud.set_plan(false);
    computer.draw();
    computer.save();
    computer.until("the plan has ended", |computer| {
        computer.not_sent() == Some(&NotSent::NoPlan)
    });
    computer.cloud.set_plan(true);
    computer.start_again();
    computer.frames(1);
    computer.until("it goes out with the next start", |computer| {
        computer.is_done(4)
    });
}

/// A project that was deleted from the cloud is made there again only when
/// the person wants it, and otherwise belongs to this computer alone.
#[test]
fn a_deleted_project_goes_back_or_stays_here_alone() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    let id = computer.id();
    computer.cloud.delete(id);
    computer.draw();
    computer.save();
    let asks = |computer: &Computer| computer.question() == Some(&Question::Deleted);
    computer.until("RSpice asks what to do", asks);
    assert_eq!(computer.versions(), Vec::<u32>::new());
    computer.ask(Ask::SaveToCloudAgain);
    computer.until("it is there again", |computer| computer.is_done(1));
    assert_eq!(computer.question(), None);

    computer.cloud.delete(id);
    computer.start_again();
    computer.until("RSpice asks again", asks);
    computer.ask(Ask::KeepOnlyHere);
    computer.until("its file says it", Computer::is_saved);
    assert_eq!(computer.here().cloud, None);
    assert_eq!(computer.question(), None);
    computer.start_again();
    computer.frames(5);
    assert_eq!(computer.cloud_of_file(), None);
    assert_eq!(computer.cloud.versions(id), Vec::<u32>::new());
}

/// Closing the project does not stop the sending, and quitting waits for it: a
/// moment without a word, and longer when the person says so.
#[test]
fn closing_and_quitting_lose_no_save() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    let id = computer.id();
    computer.cloud.hold_uploads(true);
    computer.draw();
    computer.save();
    let saved = computer.saved();
    let outbox = &mut computer.app().state.workbench.outbox;
    outbox.push(ProjectFileAction::CloseProject);
    computer.until("the project is closed", |computer| {
        canonical_native_path(&computer.replay.app.state.platform).is_none()
    });
    computer.app().state.shell.exit_requested = true;
    computer.frames(3);
    let shell = &computer.replay.app.state.shell;
    assert!(!shell.exit_answered && !shell.quit_while_sending.asks);
    computer.until("RSpice asks", |computer| {
        computer.replay.app.state.shell.quit_while_sending.asks
    });
    assert!(!computer.replay.app.state.shell.exit_answered);
    computer.cloud.hold_uploads(false);
    computer.until("RSpice quits", |computer| {
        computer.replay.app.state.shell.exit_answered
    });
    assert_eq!(computer.cloud.versions(id), [1, 2]);
    let files = computer.cloud.files(id, 2);
    assert!(files.iter().any(|(.., bytes)| *bytes == saved));
}

/// The version of the other computer comes here, and the one of this computer
/// stays in the list.
#[test]
fn theirs_takes_the_place_of_mine_which_stays_in_the_list() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    let theirs = computer.version(1);
    let parts = computer.parts();
    assert_eq!(computer.save_elsewhere(&theirs), 2);
    computer.draw();
    computer.save();
    let mine = computer.saved();
    computer.until("RSpice asks which one counts", |computer| {
        matches!(computer.question(), Some(Question::SavedElsewhere { .. }))
    });

    // Without a connection mine is not in the list, and stays where it is.
    computer.cloud.set_down(true);
    computer.ask(Ask::TakeFromCloud);
    computer.until("RSpice says why it does not go on", |computer| {
        let asked = &computer.replay.app.cloud.saves.facts.asked;
        asked.as_ref().is_some_and(|asked| asked.failed.is_some())
    });
    assert_eq!(computer.saved(), mine);
    assert_eq!(computer.parts(), parts + 1);
    assert!(computer.question().is_some(), "the person can choose again");

    computer.cloud.set_down(false);
    computer.ask(Ask::TakeFromCloud);
    computer.until("theirs is here", |computer| computer.is_done(4));
    computer.until("the question is over", |computer| {
        computer.question().is_none() && computer.replay.app.cloud.saves.facts.asked.is_none()
    });
    assert_eq!(computer.versions(), [1, 2, 3, 4]);
    assert_eq!(computer.version(3), mine);
    assert_eq!(computer.version(4), theirs);
    assert_eq!(computer.saved(), theirs);
    assert_eq!(computer.parts(), parts);
}

/// A Save that stayed on this computer is in the list before an old version
/// takes its place, also when another computer saved since. Nobody is asked
/// about that one, which the person saw in the list.
#[test]
fn going_back_sends_a_save_that_stayed_here_first() {
    let mut computer = Computer::with_project_in_cloud(EachSave::WithResults);
    let (old, parts) = (computer.version(1), computer.parts());
    computer.ask(Ask::EachSave(EachSave::StaysHere));
    computer.draw();
    computer.save();
    computer.frames(5);
    let mine = computer.saved();
    assert_eq!(computer.versions(), [1]);
    assert_eq!(computer.save_elsewhere(b"Their version."), 2);
    computer.ask(Ask::ReadVersions(computer.id()));
    computer.until("both versions are listed", |computer| {
        let versions = &computer.replay.app.cloud.saves.facts.versions;
        matches!(versions, Known::Is(list) if list.versions.len() == 2)
    });

    computer.ask(Ask::GoBack {
        project: computer.id(),
        number: 1,
    });
    computer.until("the old version is here", |computer| computer.is_done(4));
    computer.until("nothing is going on any more", |computer| {
        computer.replay.app.cloud.saves.facts.asked.is_none()
    });
    assert_eq!(computer.versions(), [1, 2, 3, 4]);
    assert_eq!(computer.version(3), mine);
    assert_eq!(computer.version(4), old);
    assert_eq!(computer.saved(), old);
    assert_eq!(computer.parts(), parts);
    assert_eq!(computer.question(), None);
    assert_eq!(computer.in_cloud().each_save, EachSave::StaysHere);
}
