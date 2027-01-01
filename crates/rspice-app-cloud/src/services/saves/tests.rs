//! A Save on its way to a small cloud on this computer.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rspice_app_publish::preview::{Preview, Shows};
use rspice_cloud_client::contract::{MAX_ARTIFACT_BYTES, ProjectFileRole};
use rspice_cloud_live::Uuid;
use rspice_design::deck::ProjectDeck;
use rspice_design::library::{Cell, Library, View, ViewType};
use rspice_project::persistence::serialized_project;
use rspice_project::{ProjectFile, ProjectLibraries, ProjectWorkspace};

use super::files::Source;
use super::record::{Record, Records};
use super::sending::{Order, Sending, Stage, Why};
use super::test_cloud::{TestCloud, TestFile, digest};
use crate::services::server::Server;

const PROJECT: Uuid = Uuid::from_u128(1);
const ADA: Uuid = Uuid::from_u128(7);
const MAX: Uuid = Uuid::from_u128(8);

/// A computer with a project: `buck/buck.rspiceproj`, its results, and the
/// files that it reads from its own folder and from another one.
struct Desk {
    root: PathBuf,
    cloud: TestCloud,
    server: Server,
    saves: std::cell::Cell<u32>,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Desk {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rspice-sending-{}", Uuid::new_v4()));
        let cloud = TestCloud::start();
        let server = Server::at(&cloud.url(), &cloud.url());
        server.sign_in_as(Some(ADA));
        let desk = Self {
            root,
            cloud,
            server,
            saves: Default::default(),
        };
        desk.write(
            "buck/bench/amp.cir",
            b"* A stage\n.include ../models/nmos.lib\n.include ../../shared/pmos.lib\n\
              .include ../models/empty.lib\n\
              V1 in 0 PWL FILE=\"step.csv\"\nR1 in 0 1k\n.tran 1u 1m\n.end\n",
        );
        desk.write("buck/bench/step.csv", b"0 0\n1u 5\n");
        desk.write(
            "buck/models/nmos.lib",
            b".model n1 nmos\n.include \"more/diode.lib\"\n",
        );
        desk.write("buck/models/more/diode.lib", b".model d1 d\n");
        desk.write("buck/models/empty.lib", b"");
        desk.write("buck/notes.txt", b"Nothing reads this.");
        desk.write("shared/pmos.lib", b".model p1 pmos\n");
        desk.write(
            &format!("buck/results/buck/{}.rsr", "a".repeat(64)),
            &[1; 9000],
        );
        desk.write(
            &format!("buck/results/buck/{}.rsr", "b".repeat(64)),
            &[2; 7000],
        );
        desk.write("buck/results/buck/half.partial", b"No result yet.");
        let record = Record::new(PROJECT, ADA, desk.file(), "Buck".to_owned());
        desk.records().write(&record).unwrap();
        desk.save("Buck converter");
        desk
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn file(&self) -> PathBuf {
        self.root.join("buck").join("buck.rspiceproj")
    }

    fn source(&self) -> Source {
        Source {
            file: self.file(),
            folders: Default::default(),
        }
    }

    /// What this computer knows, read again as after a restart.
    fn records(&self) -> Records {
        Records::in_folder(self.root.join("records"))
    }

    fn record(&self) -> Record {
        self.records().read(&self.file(), PROJECT, ADA).unwrap()
    }

    /// Save the project here, under another name.
    fn save(&self, name: &str) {
        let mut workspace = ProjectWorkspace::default();
        workspace.project.description = name.to_owned();
        let folder = self.root.join("buck");
        let deck = folder.join("bench").join("amp.cir");
        (workspace.decks).push(ProjectDeck::for_file(&deck, Some(&folder)));
        let mut top = Cell::new(workspace.project.top_cell.clone());
        let view = workspace.active_view.view.clone();
        top.add_view(View::new(view, ViewType::Schematic));
        let mut library = Library::new(workspace.project.root_library.clone());
        library.add_cell(top);
        let mut libraries = ProjectLibraries::default();
        libraries.add_library(library);
        let project = ProjectFile::new(workspace, libraries);
        let (bytes, _) = serialized_project(&project).unwrap();
        std::fs::write(self.file(), bytes).unwrap();
        self.saves.set(self.saves.get() + 1);
        let saved_at = format!("2026-12-30T10:00:{:02}Z", self.saves.get());
        (self.records()).change(&self.file(), PROJECT, ADA, |record| {
            record.unsent = Some(saved_at);
        });
    }

    fn order(&self) -> Order {
        let record = self.record();
        Order {
            source: self.source(),
            project: PROJECT,
            account: ADA,
            after: record.version.map(|version| version.number),
            name: record.name,
            computer: "Desk".to_owned(),
            with_results: true,
            saved_at: record.unsent.unwrap_or_default(),
            design: None,
            copies: false,
            only_if_new: false,
        }
    }

    fn start(&self) -> Sending {
        Sending::start(&self.server, self.records(), self.order())
    }

    fn send(&self) -> Stage {
        end(&self.start())
    }

    fn versions(&self) -> Vec<u32> {
        self.cloud.versions(PROJECT)
    }
}

fn until(what: &str, is_so: impl Fn() -> bool) {
    let since = Instant::now();
    while !is_so() {
        assert!(since.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn end(sending: &Sending) -> Stage {
    let is_under_way = || matches!(sending.stage(), Stage::UnderWay { .. });
    until("the sending ends", || !is_under_way());
    sending.stage()
}

fn number(stage: &Stage) -> u32 {
    match stage {
        Stage::Sent(version) => version.number,
        other => panic!("it is not in the cloud: {other:?}"),
    }
}

/// What the project reads from its own folder goes along byte for byte, also a
/// file with nothing in it. What it reads from anywhere else is named. The
/// second Save sends the project file alone: the preview is the same.
#[test]
fn a_save_takes_along_what_the_project_reads_in_its_folder() {
    let desk = Desk::new();
    let first = desk.send();
    assert_eq!(number(&first), 1);
    let files = desk.cloud.files(PROJECT, 1);
    let mut names: Vec<_> = (files.iter())
        .map(|(role, name, _)| (role.as_str(), name.as_str()))
        .collect();
    names.sort_unstable();
    let (a, b) = (
        format!("{}.rsr", "a".repeat(64)),
        format!("{}.rsr", "b".repeat(64)),
    );
    assert_eq!(
        names,
        [
            ("linked", "bench/amp.cir"),
            ("linked", "bench/step.csv"),
            ("linked", "models/empty.lib"),
            ("linked", "models/more/diode.lib"),
            ("linked", "models/nmos.lib"),
            ("preview", "preview"),
            ("project", "buck.rspiceproj"),
            ("results", &a),
            ("results", &b),
        ]
    );
    let is_here = |file: &&TestFile| file.0 != ProjectFileRole::Preview;
    for (role, name, bytes) in files.iter().filter(is_here) {
        let path = super::record::path_of(&desk.file(), *role, name);
        assert_eq!(*bytes, std::fs::read(&path).unwrap(), "{name}");
    }
    let look = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(desk.source().look(&[], true));
    let look = look.unwrap();
    let elsewhere: Vec<_> = look.elsewhere.iter().map(|file| &file.name).collect();
    assert_eq!(elsewhere, ["pmos.lib"]);

    let record = desk.record();
    assert_eq!(record.without, ["pmos.lib"]);
    assert_eq!(record.unsent, None);
    assert_eq!(record.version.unwrap().number, 1);
    desk.cloud.take_uploaded();
    desk.save("Buck converter, better");
    assert_eq!(number(&desk.send()), 2);
    let project = std::fs::read(desk.file()).unwrap();
    assert_eq!(desk.cloud.take_uploaded(), [digest(&project)]);
}

/// The preview is made of the files that are sent. A project without a sheet
/// shows its netlist.
#[test]
fn a_preview_shows_what_is_sent() {
    let desk = Desk::new();
    let shown = |number| {
        let (.., bytes) = (desk.cloud.files(PROJECT, number).into_iter())
            .find(|(role, ..)| *role == ProjectFileRole::Preview)
            .expect("the version has a preview");
        match Preview::read(&bytes).unwrap().shows {
            Shows::Text { files, start, .. } => (files, start),
            Shows::Sheet { .. } => panic!("there is no sheet"),
        }
    };
    assert_eq!(number(&desk.send()), 1);
    let (files, start) = shown(1);
    assert_eq!(files, 1);
    assert!(start.starts_with("* A stage\n.include"), "{start}");

    desk.write("buck/bench/amp.cir", b"* Another stage\nR1 in 0 2k\n.end\n");
    desk.save("Changed");
    assert_eq!(number(&desk.send()), 2);
    assert_eq!(shown(2).1, "* Another stage\nR1 in 0 2k\n.end");
}

/// Another version of RSpice draws another preview of the same files. That
/// is no version of somebody else.
#[test]
fn a_version_with_another_preview_is_the_same() {
    let desk = Desk::new();
    assert_eq!(number(&desk.send()), 1);
    let mut files = desk.cloud.files(PROJECT, 1);
    for (role, _, bytes) in &mut files {
        if *role == ProjectFileRole::Preview {
            *bytes = b"drawn in another way".to_vec();
        }
    }
    (desk.cloud).save(PROJECT, "Buck", "Laptop", "2026-12-30T11:00:00Z", &files);
    desk.cloud.take_uploaded();
    (desk.records()).change(&desk.file(), PROJECT, ADA, |record| {
        record.unsent = Some("2026-12-30T12:00:00Z".to_owned());
    });
    assert_eq!(number(&desk.send()), 2);
    assert_eq!(desk.versions(), [1, 2]);
    assert_eq!(desk.record().unsent, None);
}

/// Without results only the results stay behind, and the next Save with them
/// sends them.
#[test]
fn results_stay_here_when_a_save_leaves_them_out() {
    let desk = Desk::new();
    let order = Order {
        with_results: false,
        ..desk.order()
    };
    let sending = Sending::start(&desk.server, desk.records(), order);
    assert_eq!(number(&end(&sending)), 1);
    let roles = |number| {
        let files = desk.cloud.files(PROJECT, number);
        (files.iter())
            .filter(|(role, ..)| *role == ProjectFileRole::Results)
            .count()
    };
    assert_eq!(roles(1), 0);
    desk.save("With them");
    assert_eq!(number(&desk.send()), 2);
    assert_eq!(roles(2), 2);
}

/// A connection that breaks in the middle of a file: what was up stays up,
/// and the broken upload does not take the room of a second one.
#[test]
fn a_lost_connection_sends_nothing_twice() {
    let desk = Desk::new();
    desk.cloud.break_upload_after(8000);
    let sending = desk.start();
    desk.cloud.wait_until_down();
    until("it waits for the connection", || {
        matches!(sending.stage(), Stage::UnderWay { waiting: true, .. })
    });
    desk.cloud.set_down(false);
    assert_eq!(number(&end(&sending)), 1);
    let mut uploaded = desk.cloud.take_uploaded();
    let sent = uploaded.len();
    uploaded.sort_unstable();
    uploaded.dedup();
    assert_eq!((sent, uploaded.len()), (8, 8));
    let Stage::Sent(version) = sending.stage() else {
        unreachable!()
    };
    assert_eq!(desk.cloud.used(), version.size_bytes);
}

/// RSpice was closed before the answer came that a version is made. The next
/// Save goes on top of it, and it is not taken for that of another computer.
#[test]
fn a_version_whose_answer_was_lost_is_no_conflict() {
    let desk = Desk::new();
    desk.cloud.lose_next_answer();
    let sending = desk.start();
    desk.cloud.wait_until_down();
    sending.stop();
    assert_eq!(end(&sending), Stage::Stopped);
    desk.cloud.set_down(false);
    assert_eq!(desk.versions(), [1]);
    assert!(desk.record().version.is_none());
    // The same Save again finds its version.
    let same = desk.start();
    assert_eq!(number(&end(&same)), 1);

    desk.save("Lost again");
    desk.cloud.lose_next_answer();
    let sending = desk.start();
    desk.cloud.wait_until_down();
    sending.stop();
    desk.save("And changed since");
    desk.cloud.set_down(false);
    assert_eq!(number(&desk.send()), 3);
    assert_eq!(desk.versions(), [1, 2, 3]);
}

/// Another computer was faster. Nothing is saved until somebody has decided,
/// and then its version stays in the list.
#[test]
fn a_save_of_another_computer_stops_this_one() {
    let desk = Desk::new();
    desk.send();
    let theirs = [(
        ProjectFileRole::Project,
        "buck.rspiceproj".to_owned(),
        b"from the laptop".to_vec(),
    )];
    (desk.cloud).save(PROJECT, "Buck", "Laptop", "2026-12-30T11:00:00Z", &theirs);
    desk.save("From the desk");
    desk.cloud.take_uploaded();
    let Stage::NotSent(Why::SavedElsewhere(version)) = desk.send() else {
        panic!("it does not say so");
    };
    assert_eq!((version.number, version.computer.as_str()), (2, "Laptop"));
    assert_eq!(desk.cloud.take_uploaded(), Vec::<String>::new());
    let record = desk.record();
    assert_eq!(record.version.unwrap().number, 1);
    assert!(record.unsent.is_some());

    let order = Order {
        after: Some(2),
        ..desk.order()
    };
    let sending = Sending::start(&desk.server, desk.records(), order);
    assert_eq!(number(&end(&sending)), 3);
    assert_eq!(desk.versions(), [1, 2, 3]);
    assert_eq!(desk.cloud.files(PROJECT, 2)[0].2, b"from the laptop");
    assert_eq!(desk.record().unsent, None);
}

/// What one person began is not finished in the name of the next.
#[test]
fn nobody_else_sends_what_somebody_began() {
    let desk = Desk::new();
    desk.cloud.set_down(true);
    let sending = desk.start();
    until("it waits for the connection", || {
        matches!(sending.stage(), Stage::UnderWay { waiting: true, .. })
    });
    desk.server.sign_in_as(Some(MAX));
    desk.cloud.set_down(false);
    assert_eq!(end(&sending), Stage::NotSent(Why::SignedOut));
    assert_eq!(desk.cloud.take_asked(), Vec::<String>::new());
    assert!(desk.record().unsent.is_some());

    desk.server.sign_in_as(None);
    assert_eq!(desk.send(), Stage::NotSent(Why::SignedOut));
    assert_eq!(desk.cloud.take_asked(), Vec::<String>::new());
    desk.server.sign_in_as(Some(ADA));
    assert_eq!(number(&desk.send()), 1);
}

/// A full account and an ended plan stop a Save before anything goes up, and
/// it can be sent later.
#[test]
fn a_full_account_and_an_ended_plan_lose_nothing() {
    let desk = Desk::new();
    desk.cloud.set_room(10_000);
    let Stage::NotSent(Why::StorageFull { needs, free }) = desk.send() else {
        panic!("it does not say so");
    };
    assert_eq!(free, 10_000);
    assert!(needs > 16_000, "{needs}");
    desk.cloud.set_plan(false);
    assert_eq!(desk.send(), Stage::NotSent(Why::NoPlan));
    assert_eq!(desk.cloud.take_uploaded(), Vec::<String>::new());
    assert!(desk.record().unsent.is_some());
    desk.cloud.set_plan(true);
    desk.cloud.set_room(1_000_000);
    assert_eq!(number(&desk.send()), 1);
}

/// The project was deleted in the cloud. It is only made again when somebody
/// asks for it, and then under its id.
#[test]
fn a_deleted_project_is_not_made_again_by_itself() {
    let desk = Desk::new();
    desk.send();
    desk.cloud.delete(PROJECT);
    desk.save("After that");
    assert_eq!(desk.send(), Stage::NotSent(Why::Deleted));
    assert_eq!(desk.versions(), Vec::<u32>::new());
    (desk.records()).change(&desk.file(), PROJECT, ADA, |record| record.version = None);
    assert_eq!(number(&desk.send()), 1);
    assert_eq!(desk.cloud.files(PROJECT, 1).len(), 9);
}

/// A file that is larger than one upload travels in parts and arrives whole.
#[test]
fn a_large_file_travels_in_parts() {
    let desk = Desk::new();
    let mut bytes = vec![3; MAX_ARTIFACT_BYTES as usize + 10];
    let end = bytes.len() - 1;
    bytes[end] = 9;
    let name = format!("{}.rsr", "c".repeat(64));
    desk.write(&format!("buck/results/buck/{name}"), &bytes);
    assert_eq!(number(&desk.send()), 1);
    let files = desk.cloud.files(PROJECT, 1);
    let (.., sent) = files.iter().find(|(_, other, _)| *other == name).unwrap();
    assert!(*sent == bytes);
}
