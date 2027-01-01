//! Clicks through the windows: every button hands back what it says.

use egui::accesskit::{Node, Role};
use egui::{Context, Event, Key, Modifiers, Pos2, vec2};
use rspice_cloud_client::contract::{NewerSave, Project, ProjectVersion, StorageUse};
use rspice_cloud_live::Uuid;

use super::super::{
    Account, Ask, Asked, AskedFor, CloudProject, Download, DownloadTrouble, EachSave, Elsewhere,
    Facts, Here, InCloud, Known, LocalVersion, NotSent, OtherFiles, Question, Sending, Sizes,
    Versions,
};
use super::{
    Desk, OpenWindows, Previews, Windows, open_from_cloud, other_files, question, save_to_cloud,
    versions,
};
use crate::services::cloud_account::{
    CloudAccountAvailability, CloudAccountService, CloudSessionPhase, CloudSessionSnapshot,
};
use crate::ui::raster::{HeadlessContext as _, display_input};
use crate::workbench::cloud::commands::CloudCommand;

pub(super) const HERE: Uuid = Uuid::from_u128(1);
pub(super) const THERE: Uuid = Uuid::from_u128(2);

/// The windows on a screen of their own, with a person who presses buttons.
pub(super) struct Bench {
    pub ctx: Context,
    pub size: egui::Vec2,
    pub facts: Facts,
    pub open: OpenWindows,
    pub windows: Windows,
    pub previews: Previews,
    pub account: CloudAccountService,
    /// What was asked for and not taken up yet.
    asks: Vec<Ask>,
    /// What the work was given so far.
    taken: Vec<Ask>,
    then: Option<CloudCommand>,
    frames: u32,
    nodes: Vec<Node>,
}

impl Bench {
    pub fn new(facts: Facts) -> Self {
        let ctx = Context::default();
        crate::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        Self {
            ctx,
            size: vec2(1280.0, 800.0),
            facts,
            open: OpenWindows::default(),
            windows: Windows::default(),
            previews: Previews::default(),
            account: signed_in(CloudSessionPhase::Active),
            asks: Vec::new(),
            taken: Vec::new(),
            then: None,
            frames: 0,
            nodes: Vec::new(),
        }
    }

    /// Give the work what was asked for, and draw what is open.
    pub fn frame(&mut self, events: Vec<Event>) -> egui::FullOutput {
        self.taken.append(&mut self.asks);
        let mut input = display_input(self.size, 2.0);
        self.frames += 1;
        input.time = Some(f64::from(self.frames) * 0.2);
        input.events = events;
        let ctx = self.ctx.clone();
        let output = ctx.run_headless(input, |ui| {
            egui::CentralPanel::default().show(ui, |_| {});
            let mut desk = Desk {
                facts: &self.facts,
                asks: &mut self.asks,
                previews: &mut self.previews,
                open: &mut self.open,
                account: &mut self.account,
                then: None,
            };
            let (desk, windows) = (&mut desk, &mut self.windows);
            if desk.open.open_from_cloud {
                open_from_cloud::show(&ctx, desk, windows);
            }
            if desk.open.save_to_cloud {
                save_to_cloud::show(&ctx, desk, &mut windows.save_to_cloud);
            }
            if desk.open.versions {
                versions::show(&ctx, desk, windows);
            }
            if desk.open.question {
                question::show(&ctx, desk, windows);
            }
            if desk.open.other_files {
                other_files::show(&ctx, desk, &mut windows.other_files);
            }
            self.then = desk.then.or(self.then);
        });
        if let Some(update) = &output.platform_output.accesskit_update {
            self.nodes = update.nodes.iter().map(|(_, node)| node.clone()).collect();
        }
        output
    }

    pub fn settle(&mut self) {
        for _ in 0..6 {
            self.frame(Vec::new());
        }
    }

    /// The button that is called `name`, or whatever else is. A row of a table
    /// is called what its first cell says.
    pub fn node(&self, name: &str) -> Option<&Node> {
        let is_shown = |node: &&Node| node.bounds().is_some();
        let named = |node: &&Node| node.label() == Some(name) && is_shown(node);
        let row = format!(": {name}, ");
        let is_row = |node: &&Node| {
            is_shown(node) && (node.label()).is_some_and(|label| label.contains(&row))
        };
        let buttons = self.nodes.iter().filter(|node| node.role() == Role::Button);
        (buttons.rev().find(named))
            .or_else(|| self.nodes.iter().rev().find(named))
            .or_else(|| self.nodes.iter().find(is_row))
    }

    /// Where `name` is on the screen.
    pub fn place(&self, name: &str) -> Pos2 {
        let bounds = (self.node(name).and_then(Node::bounds)).unwrap_or_else(|| {
            let names: Vec<&str> = self.nodes.iter().filter_map(Node::label).collect();
            panic!("nothing is called {name:?}: {names:?}")
        });
        let middle = |from: f64, to: f64| ((from + to) * 0.5) as f32;
        Pos2::new(middle(bounds.x0, bounds.x1), middle(bounds.y0, bounds.y1))
    }

    pub fn press(&mut self, name: &str) {
        self.settle();
        let at = self.place(name);
        self.press_at(at);
    }

    pub fn press_at(&mut self, at: Pos2) {
        self.click_at(at);
        self.frame(Vec::new());
    }

    /// Press the button `name`, and leave what it asks for to the work.
    fn click(&mut self, name: &str) {
        self.settle();
        let at = self.place(name);
        self.click_at(at);
    }

    fn click_at(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
    }

    pub fn key(&mut self, key: Key) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.frame(Vec::new());
    }

    /// What was asked for since the last time.
    fn asked(&mut self) -> Vec<Ask> {
        self.taken.append(&mut self.asks);
        std::mem::take(&mut self.taken)
    }

    fn is_enabled(&self, name: &str) -> bool {
        self.node(name).is_some_and(|node| !node.is_disabled())
    }
}

pub(super) fn signed_in(phase: CloudSessionPhase) -> CloudAccountService {
    let snapshot = CloudSessionSnapshot {
        phase,
        ..CloudSessionSnapshot::default()
    };
    CloudAccountService::with_snapshot(CloudAccountAvailability::Native, snapshot)
}

/// A version saved at `clock` on `day` of December 2026.
pub(super) fn version(
    number: u32,
    day: u32,
    clock: &str,
    computer: &str,
    size: u64,
) -> ProjectVersion {
    ProjectVersion {
        number,
        saved_at: format!("2026-12-{day:02}T{clock}:00-06:00"),
        computer: computer.to_owned(),
        same_as: None,
        with_results: true,
        size_bytes: size,
        frees_bytes: Some(304_000_000),
        preview: None,
    }
}

pub(super) fn project(id: Uuid, name: &str, mut newest: ProjectVersion) -> Project {
    newest.frees_bytes = None;
    Project {
        id,
        name: name.to_owned(),
        created_at: "2026-10-01T10:00:00Z".to_owned(),
        versions: newest.number,
        newest,
        stored_bytes: 2_200_000_000,
        frees_bytes: 640_000_000,
    }
}

/// A project in front, two in the cloud and three versions of the first.
pub(super) fn facts() -> Facts {
    let newest = version(3, 29, "14:02", "Studio PC", 1_900_000_000);
    let here = project(HERE, "Buck converter", newest);
    let there = project(
        THERE,
        "Headphone amplifier",
        version(5, 28, "09:41", "Laptop", 214_000_000),
    );
    Facts {
        account: Account::Ready,
        computer: "Studio PC".to_owned(),
        storage: Some(StorageUse {
            used_bytes: 3_200_000_000,
            limit_bytes: 20_000_000_000,
        }),
        here: Some(Here {
            name: "Buck converter".to_owned(),
            sizes: Some(Sizes {
                with_results: 1_900_000_000,
                without_results: 412_000,
                too_much_with_results: 0,
                too_much_without_results: 0,
            }),
            ..Here::default()
        }),
        versions: Known::Is(Versions {
            versions: vec![
                here.newest.clone(),
                version(2, 28, "18:20", "Laptop", 1_600_000_000),
                version(1, 21, "09:12", "Laptop", 310_000_000),
            ],
            project: here.clone(),
        }),
        projects: Known::Is(vec![
            CloudProject {
                project: here,
                file: Some("C:\\RSpice\\Buck converter.rspiceproj".to_owned()),
            },
            CloudProject {
                project: there,
                file: None,
            },
        ]),
        ..Facts::default()
    }
}

/// [`facts`] once the project in front is in the cloud.
pub(super) fn facts_in_cloud(sending: Sending) -> Facts {
    let mut facts = facts();
    if let Some(here) = &mut facts.here {
        here.cloud = Some(InCloud {
            id: HERE,
            name: here.name.clone(),
            each_save: EachSave::WithResults,
            sending,
            without: Vec::new(),
        });
    }
    facts
}

pub(super) fn not_sent(why: NotSent) -> Sending {
    Sending::NotSent {
        why,
        saved_at: "2026-12-29T14:02:00-06:00".to_owned(),
        size: 1_900_000_000,
    }
}

/// How the list of versions calls the version `number`.
fn row_of(number: u32) -> String {
    let Known::Is(versions) = facts().versions else {
        unreachable!("the versions are known");
    };
    let mut versions = versions.versions.into_iter();
    let version = versions.find(|version| version.number == number);
    crate::workbench::publish::words::moment(&version.expect("a version").saved_at)
}

fn save_window(facts: Facts) -> Bench {
    let mut bench = Bench::new(facts);
    bench.open.save_to_cloud = true;
    bench
}

fn list_window(facts: Facts) -> Bench {
    let mut bench = Bench::new(facts);
    let folder = std::path::PathBuf::from("projects");
    bench.windows.open_from_cloud = open_from_cloud::OpenFromCloud::new(Some(folder));
    bench.open.open_from_cloud = true;
    bench.settle();
    assert_eq!(bench.asked(), [Ask::ReadProjects]);
    bench
}

fn versions_window(facts: Facts) -> Bench {
    let mut bench = Bench::new(facts);
    let here = bench.facts.here.as_ref();
    let cloud = here
        .and_then(|here| here.cloud.as_ref())
        .expect("in the cloud");
    bench.windows.versions = versions::VersionList::of_the_open_project(cloud);
    bench.open.versions = true;
    bench.settle();
    assert_eq!(bench.asked(), [Ask::ReadVersions(HERE)]);
    bench
}

fn question_window(question: Question) -> Bench {
    let mut facts = facts_in_cloud(Sending::Quiet);
    facts.question = Some(question);
    let mut bench = Bench::new(facts);
    bench.open.question = true;
    bench
}

fn too_large(with_results: u64, without_results: u64) -> Facts {
    let mut facts = facts();
    let here = facts.here.as_mut();
    let sizes = here.and_then(|here| here.sizes.as_mut()).expect("sizes");
    sizes.too_much_with_results = with_results;
    sizes.too_much_without_results = without_results;
    facts
}

fn downloading(trouble: Option<DownloadTrouble>) -> Option<Download> {
    Some(Download {
        name: "Headphone amplifier".to_owned(),
        done: 92_000_000,
        of: 214_000_000,
        trouble,
    })
}

fn local() -> LocalVersion {
    LocalVersion {
        computer: "Studio PC".to_owned(),
        saved_at: "2026-12-29T10:12:00-06:00".to_owned(),
        size_bytes: 1_900_000_000,
    }
}

#[test]
fn save_to_cloud_saves_what_was_chosen() {
    let save = |each_save| Ask::SaveToCloud {
        name: "Buck converter".to_owned(),
        each_save,
        other_files: None,
    };
    let mut bench = save_window(facts());
    bench.press("Save");
    assert_eq!(bench.asked(), [save(EachSave::WithResults)]);
    assert!(!bench.open.save_to_cloud);

    let mut bench = save_window(facts());
    bench.press("The project without its results");
    bench.press("Save");
    assert_eq!(bench.asked(), [save(EachSave::WithoutResults)]);

    // Only what fits can be saved.
    let mut bench = save_window(too_large(1_200_000_000, 0));
    bench.press("Save without results");
    assert_eq!(bench.asked(), [save(EachSave::WithoutResults)]);
    let mut bench = save_window(too_large(1_900_000_000, 400_000));
    bench.press("Make room…");
    assert_eq!(bench.asked(), []);
    assert_eq!(bench.then, Some(CloudCommand::OpenFromCloud));

    let mut nameless = facts();
    nameless.here.as_mut().expect("a project").name = " ".to_owned();
    let mut bench = save_window(nameless);
    bench.settle();
    assert!(!bench.is_enabled("Save"));

    // Whoever is not signed in, or has no plan, is not offered to save.
    for account in [Account::SignedOut, Account::NoPlan] {
        let mut bench = save_window(Facts { account, ..facts() });
        bench.settle();
        bench.key(Key::Enter);
        assert_eq!(bench.asked(), []);
        assert!(!bench.is_enabled("Save"));
    }
}

/// The window stays until the copies are there, and says why there are none.
/// Without copies there is nothing to wait for.
#[test]
fn save_to_cloud_waits_for_the_copies() {
    let save = |other_files| Ask::SaveToCloud {
        name: "Buck converter".to_owned(),
        each_save: EachSave::WithResults,
        other_files: Some(other_files),
    };
    let copies = |failed: Option<&str>| {
        Some(Asked {
            what: AskedFor::Copies,
            failed: failed.map(str::to_owned),
        })
    };
    let mut facts = facts();
    let here = facts.here.as_mut().expect("a project");
    here.elsewhere = Some(Elsewhere {
        names: vec!["nmos.lib".to_owned()],
        sizes: here.sizes.expect("sizes"),
    });
    let mut bench = save_window(facts.clone());
    bench.click("Save");
    assert_eq!(bench.asked(), [save(OtherFiles::Copy)]);
    bench.facts.asked = copies(None);
    bench.settle();
    assert!(bench.open.save_to_cloud && !bench.is_enabled("Save"));
    bench.facts.asked = copies(Some("“nmos.lib” could not be copied: it is locked."));
    bench.click("Save");
    assert_eq!(bench.asked(), [save(OtherFiles::Copy)]);
    bench.facts.asked = copies(None);
    bench.settle();
    bench.facts.asked = None;
    bench.settle();
    assert!(!bench.open.save_to_cloud);
    assert_eq!(bench.asked(), []);

    // Who gives the window up gives the copies up.
    let mut bench = save_window(facts.clone());
    bench.click("Save");
    bench.asked();
    bench.facts.asked = copies(None);
    bench.press("Cancel");
    assert_eq!(bench.asked(), [Ask::Forget]);

    let mut bench = save_window(facts);
    bench.press("Other files");
    bench.press("Leave on this computer");
    bench.press("Save");
    assert_eq!(bench.asked(), [save(OtherFiles::Leave)]);
    assert!(!bench.open.save_to_cloud);
}

/// What the title bar says of a Save that went without a file is answered in
/// a window of its own.
#[test]
fn files_of_other_folders_are_copied_or_stay() {
    let done = Sending::Done {
        saved_at: "2026-12-29T14:02:00-06:00".to_owned(),
    };
    let window = || {
        let mut facts = facts_in_cloud(done.clone());
        let cloud = facts.here.as_mut().and_then(|here| here.cloud.as_mut());
        let cloud = cloud.expect("in the cloud");
        cloud.without = vec!["nmos.lib".to_owned()];
        let files = other_files::FilesElsewhere::of(cloud);
        let mut bench = Bench::new(facts);
        bench.windows.other_files = files;
        bench.open.other_files = true;
        bench
    };
    let mut bench = window();
    bench.click("Copy into the project");
    assert_eq!(bench.asked(), [Ask::OtherFiles(OtherFiles::Copy)]);
    bench.facts.asked = Some(Asked {
        what: AskedFor::Copies,
        failed: None,
    });
    bench.settle();
    assert!(bench.open.other_files);
    bench.facts.asked = None;
    bench.settle();
    assert!(!bench.open.other_files);

    let mut bench = window();
    bench.press("Leave it here");
    let answers = [Ask::OtherFiles(OtherFiles::Leave), Ask::Forget];
    assert_eq!(bench.asked(), answers);
    assert!(!bench.open.other_files);
}

/// The server says who signed in after the window asked for that person's
/// projects. What it had is forgotten then, and the window asks again.
#[test]
fn a_window_asks_again_for_another_person() {
    let mut list = list_window(facts());
    list.facts.projects = Known::NotAsked;
    list.frame(Vec::new());
    assert_eq!(list.asked(), [Ask::ReadProjects]);

    let mut save = save_window(facts());
    save.settle();
    assert_eq!(save.asked(), []);
    save.facts.projects = Known::NotAsked;
    save.facts.storage = None;
    save.frame(Vec::new());
    assert_eq!(save.asked(), [Ask::ReadProjects]);

    let done = Sending::Done {
        saved_at: "2026-12-29T14:02:00-06:00".to_owned(),
    };
    let mut versions = versions_window(facts_in_cloud(done));
    versions.facts.versions = Known::NotAsked;
    versions.frame(Vec::new());
    assert_eq!(versions.asked(), [Ask::ReadVersions(HERE)]);
}

#[test]
fn open_from_cloud_acts_on_the_selected_project() {
    let there = "Headphone amplifier";
    let mut bench = list_window(facts());
    bench.press("Open");
    let opens_file = Ask::Open {
        project: HERE,
        folder: None,
    };
    assert_eq!(bench.asked(), [opens_file]);
    assert!(!bench.open.open_from_cloud, "the project is open");

    let opens_there = [Ask::Open {
        project: THERE,
        folder: Some("projects".into()),
    }];
    let mut bench = list_window(facts());
    bench.press(there);
    bench.press("Open");
    assert_eq!(bench.asked(), opens_there);

    // What the search hides is not what a button acts on.
    let mut bench = list_window(facts());
    bench.press("Find a project");
    bench.frame(vec![Event::Text("headph".to_owned())]);
    bench.press("Open");
    assert_eq!(bench.asked(), opens_there);

    // The window waits for the download, and stays when it is given up.
    let mut bench = list_window(facts());
    bench.press(there);
    bench.press("Open");
    bench.asked();
    let mut bench = list_window(Facts {
        download: downloading(None),
        ..facts()
    });
    bench.press("Cancel");
    assert_eq!(bench.asked(), [Ask::StopDownload]);
    bench.facts.download = downloading(Some(DownloadTrouble::NoConnection));
    bench.press("Go on");
    assert_eq!(bench.asked(), [Ask::GoOn { folder: None }]);
    bench.key(Key::Escape);
    assert_eq!(bench.asked(), [Ask::StopDownload]);
    bench.facts.download = None;
    bench.settle();
    assert!(bench.open.open_from_cloud);
}

#[test]
fn a_project_of_the_list_is_renamed_and_deleted() {
    let there = "Headphone amplifier";
    let mut bench = list_window(facts());
    bench.press(there);
    bench.press("Rename…");
    bench.frame(vec![Event::Text("Amplifier, 8 ohms".to_owned())]);
    bench.key(Key::Escape);
    assert_eq!(bench.asked(), []);
    assert!(bench.open.open_from_cloud, "Escape leaves only the field");
    bench.press("Rename…");
    bench.frame(vec![Event::Text("Amplifier, 8 ohms".to_owned())]);
    bench.key(Key::Enter);
    let renames = Ask::Rename {
        project: THERE,
        name: "Amplifier, 8 ohms".to_owned(),
    };
    assert_eq!(bench.asked(), [renames]);

    let deletes = [Ask::DeleteProject { project: THERE }];
    let mut bench = list_window(facts());
    bench.press(there);
    bench.press("Delete…");
    assert_eq!(bench.asked(), []);
    bench.press("Delete");
    assert_eq!(bench.asked(), deletes);
    // What failed can be tried again, and is forgotten with the question.
    let failed = Asked {
        what: AskedFor::DeleteProject { project: THERE },
        failed: Some("The connection was lost.".to_owned()),
    };
    let mut bench = list_window(facts());
    bench.press(there);
    bench.press("Delete…");
    bench.facts.asked = Some(failed);
    bench.press("Try again");
    assert_eq!(bench.asked(), deletes);
    bench.key(Key::Escape);
    assert_eq!(bench.asked(), [Ask::Forget]);
    assert!(bench.open.open_from_cloud);
}

#[test]
fn versions_take_the_place_of_the_list_and_give_it_back() {
    let mut bench = list_window(facts());
    bench.press("Versions…");
    assert_eq!(bench.asked(), [Ask::ReadVersions(HERE)]);
    assert!(bench.open.versions && !bench.open.open_from_cloud);
    bench.press("Close");
    assert!(!bench.open.versions && bench.open.open_from_cloud);
}

#[test]
fn versions_act_on_the_selected_version() {
    let in_cloud = || facts_in_cloud(Sending::Quiet);
    let mut bench = versions_window(in_cloud());
    // The newest version is there already, and goes only with the project.
    bench.press(&row_of(3));
    bench.key(Key::Delete);
    assert!(!bench.is_enabled("Go back to this version"));
    assert!(!bench.is_enabled("Delete…"));
    assert!(bench.node("Delete").is_none() && bench.asked().is_empty());

    bench.press(&row_of(1));
    bench.press("Go back to this version");
    let (project, number) = (HERE, 1);
    assert_eq!(bench.asked(), [Ask::GoBack { project, number }]);
    bench.press(&row_of(1));
    bench.press("Delete…");
    bench.press("Delete");
    assert_eq!(bench.asked(), [Ask::DeleteVersion { project, number }]);
    bench.press(&row_of(1));
    bench.press("Open as a copy");
    assert_eq!(bench.asked(), [Ask::OpenAsCopy { project, number }]);
    assert!(!bench.open.versions, "the copy is open");

    let mut bench = versions_window(in_cloud());
    bench.press("Each Save");
    bench.press("Stays on this computer");
    assert_eq!(bench.asked(), [Ask::EachSave(EachSave::StaysHere)]);

    // Without the plan, what is in the cloud can still be opened and deleted.
    let mut bench = versions_window(Facts {
        account: Account::NoPlan,
        ..in_cloud()
    });
    bench.press(&row_of(1));
    bench.settle();
    assert!(!bench.is_enabled("Go back to this version"));
    assert!(bench.is_enabled("Open as a copy") && bench.is_enabled("Delete…"));
}

#[test]
fn a_save_that_did_not_go_is_sent_again() {
    let (needs, free) = (1_900_000_000, 700_000_000);
    let full = facts_in_cloud(not_sent(NotSent::StorageFull { needs, free }));
    let mut bench = versions_window(full);
    bench.press("Save without results");
    let without = Ask::SendAgain(EachSave::WithoutResults);
    assert_eq!(bench.asked(), [without]);
    bench.press("Try again");
    let again = Ask::SendAgain(EachSave::WithResults);
    assert_eq!(bench.asked(), [again]);
    // Without its results it is too large as well.
    let mut too_large = too_large(1, 1);
    too_large.here.as_mut().expect("a project").cloud = bench
        .facts
        .here
        .as_ref()
        .and_then(|here| here.cloud.clone());
    let mut bench = versions_window(too_large);
    bench.settle();
    assert!(bench.node("Save without results").is_none());
    assert!(bench.is_enabled("Try again"));

    let newer = NewerSave {
        number: 4,
        computer: "Laptop".to_owned(),
        saved_at: "2026-12-29T09:41:00-06:00".to_owned(),
    };
    let mut both = facts_in_cloud(not_sent(NotSent::SavedElsewhere(newer)));
    both.question = Some(Question::SavedElsewhere {
        cloud: version(4, 29, "09:41", "Laptop", 1_900_000_000),
        here: local(),
    });
    let mut bench = versions_window(both);
    bench.press("Decide…");
    assert!(bench.open.question && !bench.open.versions);
}

#[test]
fn a_question_is_answered_or_waits() {
    let cloud = version(4, 29, "09:41", "Laptop", 1_900_000_000);
    let newer = || Question::Newer {
        cloud: cloud.clone(),
        here: local(),
        download_bytes: Some(12_000_000),
    };
    let both = || Question::SavedElsewhere {
        cloud: cloud.clone(),
        here: local(),
    };
    for (question, button, answer) in [
        (newer(), "Open mine", Ask::OpenMine),
        (newer(), "Take the newer one", Ask::TakeFromCloud),
        (both(), "Keep mine", Ask::KeepMine),
        (both(), "Take the one from Laptop", Ask::TakeFromCloud),
        (Question::Deleted, "Keep it only here", Ask::KeepOnlyHere),
        (
            Question::Deleted,
            "Save to cloud again",
            Ask::SaveToCloudAgain,
        ),
    ] {
        let mut bench = question_window(question);
        bench.press(button);
        assert_eq!(bench.asked(), [answer], "{button}");
    }
    let mut bench = question_window(newer());
    bench.settle();
    bench.key(Key::Escape);
    assert_eq!(bench.asked(), [Ask::OpenMine]);

    // Closed without an answer, it comes again only for another version.
    let mut bench = question_window(both());
    bench.settle();
    bench.key(Key::Escape);
    assert_eq!(bench.asked(), []);
    assert!(!bench.open.question);
    let mut asks = |facts: &Facts| question::has_to_ask(facts, &mut bench.windows.question);
    assert!(!asks(&bench.facts));
    bench.facts.question = Some(Question::SavedElsewhere {
        cloud: version(5, 29, "11:30", "Laptop", 1_900_000_000),
        here: local(),
    });
    assert!(asks(&bench.facts));

    let mut bench = question_window(both());
    bench.press("Versions…");
    assert!(bench.open.versions && !bench.open.question);
}
