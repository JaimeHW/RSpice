//! What one user's RSpice windows share: the recent files, and the project
//! each window has open.
//!
//! The record lies beside the preferences. A window changes it when it opens,
//! saves or closes a project, over what the other windows wrote and under the
//! file's lease, so no window's list replaces another's. A window that closes
//! takes its entry out. An entry left by a window that no longer runs names
//! the project the next start opens again.
//!
//! A window also says there where it takes links, so that a start with a link
//! can hand it over.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::io::durable_file::open_lease::{
    OpenLease, OpenLeaseAttempt, OpenLeaseHolder, acquire_open_lease,
};
use crate::io::durable_file::{self, CompareExchangeError, ExpectedContent};
use crate::services::links::Door;
use crate::services::recent_files::RecentFile;

const RECORD: &str = "windows.json";
const SESSION: &str = "session.json";

/// How long a change waits for the other windows' own changes.
const PATIENCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Shared {
    recent_files: Vec<RecentFile>,
    windows: Vec<WindowEntry>,
    /// What a close could not keep, in sentences for the next start to say.
    not_kept: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct WindowEntry {
    id: Uuid,
    project: Option<PathBuf>,
    since_unix_ms: u64,
    /// The start opened the project again after RSpice ended with it open,
    /// and it was neither saved nor opened by the reader since.
    opened_again: bool,
    links: Option<Door>,
}

impl Shared {
    fn has_run_a_while(&mut self, id: Uuid) {
        for window in &mut self.windows {
            window.opened_again &= window.id != id;
        }
    }
}

/// A change is made again when another window wrote the record meanwhile.
type Change = Box<dyn Fn(&mut Shared) + Send>;

/// The project a window had open when RSpice ended without closing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeftOpen {
    /// The start opens it again.
    Open(PathBuf),
    /// RSpice ended the same way right after it had opened it again, so this
    /// start leaves it closed.
    LeaveClosed(PathBuf),
}

/// What a start found in the record.
#[derive(Debug, Default)]
pub struct AtStart {
    pub recent_files: Vec<RecentFile>,
    pub left_open: Option<LeftOpen>,
    pub not_kept: Vec<String>,
}

/// This window's part in the record. Its changes are written in order on a
/// thread of their own.
pub struct OpenWindow {
    folder: PathBuf,
    id: Uuid,
    recorded: Mutex<Recorded>,
    writer: Mutex<Option<Writer>>,
    /// Held while this window runs: how the others know that it does.
    _runs: Option<OpenLease>,
}

#[derive(Default)]
struct Recorded {
    project: Option<PathBuf>,
    opened_again: bool,
    opening_again: bool,
    links: Option<Door>,
}

struct Writer {
    changes: Sender<Change>,
    thread: JoinHandle<()>,
}

impl OpenWindow {
    /// Enter this window in the record in `folder`, and take out the entries
    /// of windows that no longer run.
    pub fn start(folder: &Path) -> (Arc<Self>, AtStart) {
        let id = Uuid::new_v4();
        let record = folder.join(RECORD);
        let (runs, mut trouble) = match runs(folder, id) {
            Ok(OpenLeaseAttempt::Held(lease)) => (Some(lease), None),
            Ok(OpenLeaseAttempt::HeldElsewhere(_)) => (None, None),
            Err(error) => (None, Some(error.to_string())),
        };
        // Holding an ended window's lease keeps another start from taking
        // the same project up.
        let ended = read(&record)
            .map(|(_, shared)| shared.windows)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|window| Some((window.id, runs_no_more(folder, window.id)?)))
            .collect::<Vec<_>>();
        let ids = ended.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let entry = WindowEntry {
            id,
            project: None,
            since_unix_ms: now(),
            opened_again: false,
            links: None,
        };
        let entered = change(&record, &|shared| {
            shared.not_kept.clear();
            shared.windows.retain(|window| !ids.contains(&window.id));
            shared.windows.push(entry.clone());
        });
        let mut found = AtStart::default();
        match entered {
            Ok(before) => {
                found.left_open = left_open(&before.windows, &ids);
                found.recent_files = before.recent_files;
                found.not_kept = before.not_kept;
            }
            Err(error) => {
                trouble = Some(error);
                if let Ok((_, shared)) = read(&record) {
                    found.recent_files = shared.recent_files;
                }
            }
        }
        if let Some(error) = trouble {
            found.not_kept.push(format!(
                "The recent files and the open project cannot be recorded in {}: {error}.",
                folder.display()
            ));
        }
        drop(ended);
        let (changes, taken) = channel();
        let thread = std::thread::spawn(move || write_changes(&record, &taken));
        let window = Arc::new(Self {
            folder: folder.to_owned(),
            id,
            recorded: Mutex::default(),
            writer: Mutex::new(Some(Writer { changes, thread })),
            _runs: runs,
        });
        (window, found)
    }

    /// Where the session is kept: the layout, and the project as it was open.
    pub fn session_file(&self) -> PathBuf {
        session_file(&self.folder)
    }

    /// Change the recent files of all windows.
    pub fn change_recent_files(&self, change: impl Fn(&mut Vec<RecentFile>) + Send + 'static) {
        self.send(Box::new(move |shared| change(&mut shared.recent_files)));
    }

    /// The project this window has open now, by its file.
    pub fn project_is(&self, project: Option<&Path>) {
        let mut recorded = lock(&self.recorded);
        let opened_again = recorded.opening_again;
        if recorded.project.as_deref() == project && recorded.opened_again == opened_again {
            return;
        }
        recorded.project = project.map(Path::to_path_buf);
        recorded.opened_again = opened_again;
        let (id, project, since_unix_ms) = (self.id, recorded.project.clone(), now());
        let links = recorded.links.clone();
        self.send(Box::new(move |shared| {
            shared.windows.retain(|window| window.id != id);
            shared.windows.push(WindowEntry {
                id,
                project: project.clone(),
                since_unix_ms,
                opened_again,
                links: links.clone(),
            });
        }));
    }

    /// Take the links that other starts are given, from now on.
    pub fn take_links(&self, take: impl Fn(String) + Send + 'static) {
        let door = match Door::open(take) {
            Ok(door) => door,
            Err(error) => {
                log::warn!("this window cannot take links from other starts: {error}");
                return;
            }
        };
        lock(&self.recorded).links = Some(door.clone());
        let id = self.id;
        self.send(Box::new(move |shared| {
            for window in shared.windows.iter_mut().filter(|window| window.id == id) {
                window.links = Some(door.clone());
            }
        }));
    }

    /// Whether the project opened next is the one RSpice ended with, which a
    /// second such end leaves closed.
    pub fn opening_again(&self, opening: bool) {
        lock(&self.recorded).opening_again = opening;
    }

    /// RSpice has run for a while with the project it opened again, so that
    /// is not what ended it: the next start opens it again as well.
    pub fn has_run_a_while(&self) {
        let mut recorded = lock(&self.recorded);
        if std::mem::take(&mut recorded.opened_again) {
            let id = self.id;
            self.send(Box::new(move |shared| shared.has_run_a_while(id)));
        }
    }

    /// The computer shuts down or its user logs off, which may end RSpice
    /// once this returns: the next start opens the project again. Written
    /// before this returns.
    pub fn session_ends(&self) {
        lock(&self.recorded).opened_again = false;
        let id = self.id;
        if let Err(error) = change(&self.folder.join(RECORD), &|shared| {
            shared.has_run_a_while(id);
        }) {
            log::warn!("the end of the session could not be recorded: {error}");
        }
    }

    /// The window closes: take its entry out and leave what it could not
    /// keep, in sentences, for the next start.
    pub fn close(&self, not_kept: Vec<String>) {
        let id = self.id;
        self.send(Box::new(move |shared| {
            shared.windows.retain(|window| window.id != id);
            shared.not_kept.extend(not_kept.iter().cloned());
        }));
        self.finish();
    }

    fn send(&self, change: Change) {
        if let Some(writer) = &*lock(&self.writer) {
            // The thread takes changes for as long as the window sends them.
            let _ = writer.changes.send(change);
        }
    }

    /// Wait until the changes made so far are written.
    fn finish(&self) {
        let writer = lock(&self.writer).take();
        if let Some(Writer { changes, thread }) = writer {
            drop(changes);
            if thread.join().is_err() {
                log::warn!("the thread that records the open project ended early");
            }
        }
    }
}

impl Drop for OpenWindow {
    fn drop(&mut self) {
        self.finish();
    }
}

impl std::fmt::Debug for OpenWindow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenWindow")
            .field("folder", &self.folder)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Hand `link` to a window that runs with the settings in `folder`, the one
/// that opened its project last first. `before` is told the window's process.
/// False when no window took it.
pub fn hand_link(folder: &Path, link: &str, before: impl Fn(u32)) -> bool {
    let Ok((_, shared)) = read(&folder.join(RECORD)) else {
        return false;
    };
    let mut windows = shared.windows;
    windows.sort_by_key(|window| std::cmp::Reverse(window.since_unix_ms));
    (windows.iter().filter_map(|window| window.links.as_ref())).any(|door| {
        before(door.process);
        door.hand(link)
    })
}

/// Where the session of the RSpice whose settings are in `folder` is kept.
pub fn session_file(folder: &Path) -> PathBuf {
    folder.join(SESSION)
}

/// Move a file that cannot be read as what it is out of the way of the next
/// write, and return where it went.
pub fn set_aside(path: &Path) -> std::io::Result<PathBuf> {
    let stamp = crate::time_compat::unix_epoch().as_secs();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut aside = path.with_file_name(format!("{name}.bad-{stamp}"));
    let mut attempt = 1;
    while aside.exists() {
        attempt += 1;
        aside = path.with_file_name(format!("{name}.bad-{stamp}-{attempt}"));
    }
    std::fs::rename(path, &aside)?;
    Ok(aside)
}

/// The project to open again: the newest one a window in `ended` had open,
/// unless a window that still runs has it.
fn left_open(windows: &[WindowEntry], ended: &[Uuid]) -> Option<LeftOpen> {
    let (ended, running): (Vec<_>, Vec<_>) = windows
        .iter()
        .partition(|window| ended.contains(&window.id));
    let newest = ended
        .into_iter()
        .filter(|window| {
            window.project.is_some() && running.iter().all(|other| other.project != window.project)
        })
        .max_by_key(|window| window.since_unix_ms)?;
    let project = newest.project.clone()?;
    Some(if newest.opened_again {
        LeftOpen::LeaveClosed(project)
    } else {
        LeftOpen::Open(project)
    })
}

fn runs(folder: &Path, id: Uuid) -> std::io::Result<OpenLeaseAttempt> {
    std::fs::create_dir_all(folder)?;
    acquire_open_lease(
        &folder.join(format!("window-{id}")),
        &OpenLeaseHolder::this_process(now()),
    )
}

/// The lease of window `id` when that window has ended.
fn runs_no_more(folder: &Path, id: Uuid) -> Option<OpenLease> {
    match runs(folder, id) {
        Ok(OpenLeaseAttempt::Held(lease)) => Some(lease),
        Ok(OpenLeaseAttempt::HeldElsewhere(_)) | Err(_) => None,
    }
}

fn now() -> u64 {
    crate::time_compat::checked_unix_time_ms().unwrap_or(0)
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Write the changes as they come, those that wait together in one write. A
/// write that fails is made again with the next change.
fn write_changes(record: &Path, taken: &Receiver<Change>) {
    let mut waiting = Vec::new();
    while let Ok(next) = taken.recv() {
        waiting.push(next);
        waiting.extend(taken.try_iter());
        match change(record, &|shared| {
            waiting.iter().for_each(|change| change(shared));
        }) {
            Ok(_) => waiting.clear(),
            Err(error) => log::warn!("the open project could not be recorded: {error}"),
        }
    }
}

/// Change the record at `path`, again while another window writes it too.
/// Returns the record the change was made to. One that cannot be read is
/// moved aside for a new one, which says so at the next start.
fn change(path: &Path, change: &dyn Fn(&mut Shared)) -> Result<Shared, String> {
    let until = Instant::now() + PATIENCE;
    loop {
        let error = match change_once(path, change) {
            Ok(before) => return Ok(before),
            Err(error) => error,
        };
        let another_writes = matches!(
            error,
            CompareExchangeError::Conflict { .. } | CompareExchangeError::LeaseBusy(_)
        );
        if !another_writes || Instant::now() >= until {
            return Err(error.to_string());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn change_once(path: &Path, change: &dyn Fn(&mut Shared)) -> Result<Shared, CompareExchangeError> {
    let (expected, before) = match read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            log::warn!("the recent files did not decode: {error}");
            let aside = set_aside(path)?;
            let not_kept = vec![format!(
                "The list of recent files could not be read, so a new one was started. The old \
                 file is kept as {}.",
                aside.display()
            )];
            let new = Shared {
                not_kept,
                ..Shared::default()
            };
            (ExpectedContent::Missing, new)
        }
        read => read?,
    };
    let mut shared = before.clone();
    change(&mut shared);
    let bytes = serde_json::to_vec_pretty(&shared).map_err(std::io::Error::from)?;
    durable_file::compare_exchange_bytes(path, expected, &bytes)?;
    Ok(before)
}

/// The record at `path`, and what a change to it is written over.
fn read(path: &Path) -> std::io::Result<(ExpectedContent, Shared)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((ExpectedContent::Missing, Shared::default()));
        }
        Err(error) => return Err(error),
    };
    let shared = serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    Ok((
        ExpectedContent::Digest(Sha256::digest(&bytes).into()),
        shared,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::recent_files::RecentKind;

    fn recent(name: &str) -> RecentFile {
        RecentFile {
            kind: RecentKind::Project,
            path: name.into(),
            opened_at_unix_ms: 1,
            pinned: false,
            missing: false,
            project_name: String::new(),
        }
    }

    fn listed(found: &AtStart) -> Vec<&str> {
        let mut names = found
            .recent_files
            .iter()
            .map(|recent| recent.path.to_str().expect("a plain name"))
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rspice-{name}-{}", Uuid::new_v4()))
    }

    /// Two windows add to the recent files at once and close one after the
    /// other: the next start lists what both opened.
    #[test]
    fn two_windows_keep_each_others_recent_files() {
        let folder = folder("two-windows");
        let (first, _) = OpenWindow::start(&folder);
        let (second, _) = OpenWindow::start(&folder);
        for (window, names) in [(&first, ["a", "b"]), (&second, ["c", "d"])] {
            for name in names {
                window.change_recent_files(move |recent_files| {
                    recent_files.retain(|recent| recent.path != Path::new(name));
                    recent_files.push(recent(name));
                });
            }
        }
        first.close(vec!["The results were not kept.".to_owned()]);
        second.close(Vec::new());
        drop((first, second));

        let (window, found) = OpenWindow::start(&folder);
        assert_eq!(listed(&found), ["a", "b", "c", "d"]);
        assert_eq!(found.not_kept, ["The results were not kept."]);
        assert_eq!(found.left_open, None, "both windows closed");
        window.close(Vec::new());
        drop(window);
        let (_window, found) = OpenWindow::start(&folder);
        assert!(found.not_kept.is_empty(), "it is said once");
        let _ = std::fs::remove_dir_all(folder);
    }

    /// A start that was given a link hands it to the window that runs.
    #[test]
    fn a_link_goes_to_the_window_that_runs() {
        let folder = folder("links");
        let hand = |link: &str| hand_link(&folder, link, |_| {});
        assert!(!hand("rspice://share/x"), "nothing runs");
        let (window, _) = OpenWindow::start(&folder);
        let (sender, links) = channel();
        window.take_links(move |link| sender.send(link).expect("the test takes it"));
        window.project_is(Some(Path::new("amp.rspiceproj")));
        window.finish();
        assert!(hand("rspice://share/x/v3"));
        assert_eq!(links.recv().as_deref(), Ok("rspice://share/x/v3"));

        let (_, mut shared) = read(&folder.join(RECORD)).expect("the record");
        let door = shared.windows[0].links.take().expect("it takes links");
        let mut other = serde_json::to_value(&door).expect("a door");
        other["key"] = Uuid::new_v4().to_string().into();
        let other: Door = serde_json::from_value(other).expect("a door");
        assert!(!other.hand("rspice://share/y"), "the key is wrong");
        drop(window);
        let _ = std::fs::remove_dir_all(folder);
    }

    /// The project of a window that ended without closing is opened again
    /// once, and not while another window has it open.
    #[test]
    fn a_window_that_ended_without_closing_names_its_project_once() {
        let folder = folder("window-ended");
        let project = Path::new("amp.rspiceproj");
        let (ended, _) = OpenWindow::start(&folder);
        ended.project_is(Some(project));
        drop(ended);

        let (second, found) = OpenWindow::start(&folder);
        assert_eq!(found.left_open, Some(LeftOpen::Open(project.to_owned())));
        second.opening_again(true);
        second.project_is(Some(project));
        second.opening_again(false);
        drop(second);

        let (third, found) = OpenWindow::start(&folder);
        assert_eq!(
            found.left_open,
            Some(LeftOpen::LeaveClosed(project.to_owned())),
            "RSpice ended again with it"
        );
        third.project_is(Some(project));
        // Let the asynchronous project write reach disk before the other
        // windows inspect it. The third window still holds its open lease.
        third.finish();

        let (fourth, found) = OpenWindow::start(&folder);
        assert_eq!(found.left_open, None, "the third window runs");
        fourth.project_is(Some(project));
        drop(fourth);
        let (_fifth, found) = OpenWindow::start(&folder);
        assert_eq!(found.left_open, None, "the third window has it open");
        drop(third);
        let _ = std::fs::remove_dir_all(folder);
    }
}
