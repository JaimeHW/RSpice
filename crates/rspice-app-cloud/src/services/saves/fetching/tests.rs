//! A version of the cloud comes to this computer whole, in the background, and
//! goes on where it stopped.

use std::path::Path;
use std::time::{Duration, Instant};

use rspice_cloud_client::contract::PREVIEW_NAME;
use rspice_cloud_client::contract::ProjectFileRole::{Linked, Preview, Project, Results};

use rspice_formats::project_results::segment_folder;

use super::*;
use crate::services::saves::record::path_of;
use crate::services::saves::test_cloud::{TestCloud, TestFile, digest};

const PROJECT: Uuid = Uuid::from_u128(1);

/// Something of `length` bytes that no other `seed` gives.
fn bytes(seed: u8, length: usize) -> Vec<u8> {
    (0..length)
        .map(|index| (index / 251) as u8 ^ (index as u8).wrapping_mul(seed))
        .collect()
}

fn files() -> Vec<TestFile> {
    vec![
        (Project, "Buck.rspiceproj".to_owned(), bytes(3, 25_000)),
        (Results, "one.rsr".to_owned(), bytes(5, 38_000)),
        (Results, "two.rsr".to_owned(), bytes(7, 9_000)),
        (Linked, "models/nmos.lib".to_owned(), bytes(11, 12_000)),
        (Linked, "models/empty.lib".to_owned(), Vec::new()),
    ]
}

/// The digests of the parts of `files`, in alphabetical order.
fn parts(files: &[TestFile]) -> Vec<String> {
    let mut parts: Vec<String> = (files.iter())
        .flat_map(|(_, _, bytes)| bytes.chunks(10_000))
        .map(digest)
        .collect();
    parts.sort();
    parts
}

/// A folder of its own for a test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("rspice-fetching-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Bench {
    cloud: TestCloud,
    server: Server,
    folder: Folder,
}

impl Bench {
    fn new() -> Self {
        let cloud = TestCloud::start();
        let server = Server::at(&cloud.url(), &cloud.url());
        server.sign_in_as(Some(Uuid::from_u128(7)));
        Self {
            cloud,
            server,
            folder: Folder::new(),
        }
    }

    fn save(&self, files: &[TestFile]) -> u32 {
        self.cloud
            .save(PROJECT, "Buck", "Laptop", "2026-12-21T09:12:00Z", files)
    }

    fn fetch(&self, number: u32, place: Place) -> Fetching {
        let here = match &place {
            Place::Over(file) => Some(file.clone()),
            Place::New { .. } => None,
        };
        let order = Order {
            project: PROJECT,
            number,
            place,
            here,
        };
        Fetching::start(self.server.clone(), order)
    }

    fn new_place(&self) -> Place {
        Place::New {
            folder: self.folder.0.clone(),
            name: "Buck".to_owned(),
            copy: false,
        }
    }

    /// What was downloaded since the last time, in alphabetical order.
    fn downloaded(&self) -> Vec<String> {
        let mut parts = self.cloud.take_downloaded();
        parts.sort();
        parts
    }

    /// The names in the folder, hidden ones too.
    fn names(&self) -> Vec<String> {
        names_in(&self.folder.0)
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = (folder.read_dir().unwrap())
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// How the way ends.
fn end(fetching: &Fetching) -> Way {
    let start = Instant::now();
    loop {
        match fetching.way() {
            Way::Coming { .. } => {}
            way => return way,
        }
        assert!(start.elapsed() < Duration::from_secs(60), "it never ends");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn place(fetching: &Fetching) -> Placed {
    assert_eq!(end(fetching), Way::Here);
    fetching.arrived().unwrap().place().unwrap()
}

#[test]
fn a_lost_connection_goes_on_without_a_part_coming_twice() {
    let bench = Bench::new();
    let files = files();
    let number = bench.save(&files);
    bench.cloud.lose_connection_after(4);
    let fetching = bench.fetch(number, bench.new_place());
    let Way::Stopped { done, of, trouble } = end(&fetching) else {
        panic!("the connection was lost");
    };
    assert_eq!(trouble, Trouble::Cloud(Failure::NoConnection));
    assert_eq!(of, 84_000);
    let first = bench.downloaded();
    assert_eq!(first.len(), 4);
    assert!(done > 0 && done < of);
    // Nobody sees anything of it yet.
    let names = bench.names();
    assert!(names.len() == 1 && names[0].starts_with(".rspice-cloud-"));

    // It goes on into another folder with what it has.
    bench.cloud.set_down(false);
    let other = bench.folder.0.join("other");
    fetching.go(Some(other.clone()));
    let placed = place(&fetching);
    let mut all = [first, bench.downloaded()].concat();
    all.sort();
    assert_eq!(all, parts(&files));
    let own = other.join("Buck");
    assert_eq!(placed.project, own.join("Buck.rspiceproj"));
    assert!(placed.settle(&[]).is_empty());
    drop(fetching);
    assert_eq!(bench.names(), ["other"]);
    assert_eq!(names_in(&other), ["Buck"]);
    for (role, name, bytes) in &files {
        let path = path_of(&own.join("Buck.rspiceproj"), *role, name);
        assert_eq!(std::fs::read(path).unwrap(), *bytes, "{name}");
    }
}

/// The preview is for the windows, and no file of the project.
#[test]
fn a_project_comes_without_its_preview() {
    let bench = Bench::new();
    let mut files = files();
    let preview = (Preview, PREVIEW_NAME.to_owned(), bytes(13, 15_000));
    files.push(preview);
    let number = bench.save(&files);
    let fetching = bench.fetch(number, bench.new_place());
    let placed = place(&fetching);
    files.pop();
    assert_eq!(bench.downloaded(), parts(&files));
    let folder = placed.project.parent().unwrap();
    assert_eq!(names_in(folder), ["Buck.rspiceproj", "models", "results"]);
    let results = segment_folder(&placed.project);
    assert_eq!(names_in(&results), ["one.rsr", "two.rsr"]);
}

#[test]
fn a_damaged_part_is_refused_and_leaves_nothing() {
    let bench = Bench::new();
    let files = files();
    let number = bench.save(&files);
    bench.cloud.damage(&files[2].2, true);
    let fetching = bench.fetch(number, bench.new_place());
    let Way::Stopped { trouble, .. } = end(&fetching) else {
        panic!("a damaged part is not taken");
    };
    assert_eq!(trouble, Trouble::Damaged);
    assert!(fetching.arrived().is_none());
    fetching.stop();
    let start = Instant::now();
    while !bench.names().is_empty() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            bench.names()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The project `Buck` as it was at version `number`, in the folder.
fn put_here(bench: &Bench, number: u32) -> std::path::PathBuf {
    let place = place(&bench.fetch(number, bench.new_place()));
    let project = place.project.clone();
    assert!(place.settle(&[]).is_empty());
    bench.downloaded();
    project
}

#[test]
fn a_newer_version_brings_what_is_missing_and_keeps_what_is_only_here() {
    let bench = Bench::new();
    let mut files = files();
    let first = bench.save(&files);
    let project = put_here(&bench, first);
    let folder = project.parent().unwrap();
    let results = segment_folder(&project);
    std::fs::write(results.join("local.rsr"), "only here").unwrap();
    std::fs::write(folder.join("models/nmos.lib"), "changed here").unwrap();

    // The newer version shares the start of the project file, has another
    // model and none of the results.
    let known = files.clone();
    files.retain(|(role, ..)| *role != Results);
    files[0].2.extend(bytes(13, 10_000));
    files[1].2 = bytes(17, 12_500);
    let second = bench.save(&files);
    let known: Vec<_> = {
        let recorded =
            |(role, name, bytes): &TestFile| rspice_cloud_client::contract::ProjectFile {
                role: *role,
                name: name.clone(),
                parts: (bytes.chunks(10_000))
                    .map(|part| rspice_cloud_client::contract::ProjectFilePart {
                        sha256: digest(part),
                        size_bytes: part.len() as u64,
                    })
                    .collect(),
            };
        known.iter().map(recorded).collect()
    };
    let fetching = bench.fetch(second, Place::Over(project.clone()));
    let placed = place(&fetching);
    assert_eq!(bench.downloaded().len(), 4, "two parts were here already");
    let says = placed.settle(&known);
    assert_eq!(says.len(), 1, "{says:?}");
    assert!(says[0].contains("nmos, this computer.lib"), "{says:?}");
    drop(fetching);
    assert_eq!(std::fs::read(&project).unwrap(), files[0].2);
    assert_eq!(names_in(&results), ["local.rsr", "one.rsr", "two.rsr"]);
    let models = folder.join("models");
    assert_eq!(std::fs::read(models.join("nmos.lib")).unwrap(), files[1].2);
    let kept = std::fs::read_to_string(models.join("nmos, this computer.lib"));
    assert_eq!(kept.unwrap(), "changed here");
    assert_eq!(names_in(folder).len(), 3, "{:?}", names_in(folder));
}

#[test]
fn a_failure_halfway_leaves_the_old_project_whole() {
    let bench = Bench::new();
    let mut files = files();
    let first = bench.save(&files);
    let project = put_here(&bench, first);
    let folder = project.parent().unwrap().to_path_buf();
    let before = files.clone();
    files[0].2 = bytes(19, 30_000);
    files[3].2 = bytes(23, 5_000);
    files.push((Results, "three.rsr".to_owned(), bytes(29, 4_000)));
    files.push((Linked, "new/deep/pmos.lib".to_owned(), bytes(31, 4_000)));
    let second = bench.save(&files);
    let fetching = bench.fetch(second, Place::Over(project.clone()));
    assert_eq!(end(&fetching), Way::Here);
    // The project file goes last. What stands in its way now cannot be moved.
    let open = std::fs::File::open(&project).unwrap();
    #[cfg(windows)]
    let open = {
        use std::os::windows::fs::OpenOptionsExt as _;
        drop(open);
        (std::fs::OpenOptions::new().read(true).share_mode(1)).open(&project)
    }
    .unwrap();
    let refused = fetching.arrived().unwrap().place();
    if cfg!(windows) {
        let why = refused.err().expect("a file that is held cannot be moved");
        assert!(why.contains("RSpice cannot write"), "{why}");
        drop(open);
    } else {
        drop(open);
        refused
            .unwrap_or_else(|why| panic!("{why}"))
            .put_back()
            .unwrap();
    }
    let is_as_before = || {
        for (role, name, bytes) in &before {
            let path = path_of(&project, *role, name);
            assert_eq!(std::fs::read(path).unwrap(), *bytes, "{name}");
        }
        let results = names_in(&segment_folder(&project));
        assert_eq!(results, ["one.rsr", "two.rsr"]);
        assert_eq!(names_in(&folder.join("models")), ["empty.lib", "nmos.lib"]);
        assert!(!folder.join("new").exists());
    };
    is_as_before();

    // The next try has everything already.
    bench.downloaded();
    fetching.go(None);
    let placed = place(&fetching);
    assert_eq!(bench.downloaded(), Vec::<String>::new());
    assert_eq!(std::fs::read(&project).unwrap(), files[0].2);
    assert!(folder.join("new/deep/pmos.lib").exists());
    // A version that does not open goes away again.
    placed.put_back().unwrap();
    is_as_before();
}
