//! Keeping the segments a saved project, recovery or session reads beside its file.
//!
//! A saved file names each stored run's segment by its logical digest and holds none of its
//! samples. Before the file is written, every segment it names goes into its folder
//! ([`segment_folder`]): a clone where the volume can share blocks, else a copy, so the file
//! never names a segment its folder lacks. After it is written, the folder
//! lets go of the segments the file no longer names.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rspice_formats::project_results::{ProjectSimulationResults, StoredSegment, segment_folder};
use rspice_results::store_reader::{
    PlaceError, PlaceWays, SegmentDigest, StoreReader, UncheckedSegment, awaiting_check,
    defer_check, kept_segment, kept_segment_name, parse_digest, place_segment,
    remove_unkept_segments, segment_verified,
};
use rspice_results::visualization_document::VisualizationDocument;

/// The segments a save must still put in its folder before it writes its file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SegmentsToKeep {
    pub folder: PathBuf,
    /// Each segment's digest and the file it is read from now.
    pub segments: Vec<(SegmentDigest, PathBuf)>,
    /// Their bytes: what a copy of all of them moves.
    pub bytes: u64,
}

impl SegmentsToKeep {
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }
}

/// Each segment a file holding `results` and `documents` reads, once: its runs', and those of
/// the runs its documents archived, which outlive the runs' leaving the history.
pub fn file_segments(
    results: &ProjectSimulationResults,
    documents: &[VisualizationDocument],
) -> Vec<StoredSegment> {
    let mut segments = results.stored_segments();
    for hex in documents
        .iter()
        .flat_map(VisualizationDocument::archived_segments)
    {
        let Ok(digest) = parse_digest(hex) else {
            continue;
        };
        if segments.iter().all(|segment| segment.digest != digest) {
            // A file still being checked is copied as it is: the save never waits for its check.
            let source = kept_segment(digest)
                .map(|segment| segment.path().to_path_buf())
                .or_else(|| rspice_results::store_reader::file_being_checked(digest.0));
            segments.push(StoredSegment { digest, source });
        }
    }
    segments
}

/// What saving a file that reads `segments` to `file` has to keep that its folder does not
/// hold yet. A segment no file holds any more (deleted outside RSpice) stays named, and missing.
///
/// A file the folder holds under a segment's name, ending as that segment ends but not checked
/// yet, is kept as it is and left for a check of its own ([`defer_check`]), which puts the
/// segment's own copy in its place if it is not the segment. The save goes on meanwhile, and
/// never reads the file whole first.
pub fn segments_to_keep(segments: Vec<StoredSegment>, file: &Path) -> SegmentsToKeep {
    segments_to_keep_in(segments, segment_folder(file), true)
}

/// What keeping `segments` in `folder` has to place that it does not hold yet. A file a check of
/// its own already reads is not read again. With `check_later`, a file the folder holds unchecked
/// is left for one too, as [`segments_to_keep`] says; without, it is placed, which checks it.
fn segments_to_keep_in(
    segments: Vec<StoredSegment>,
    folder: PathBuf,
    check_later: bool,
) -> SegmentsToKeep {
    let segments: Vec<_> = segments
        .into_iter()
        .filter(|segment| {
            let target = folder.join(kept_segment_name(&segment.digest));
            if segment_verified(&target, &segment.digest) || awaiting_check(&target) {
                return false;
            }
            let ends_as_the_segment = || {
                StoreReader::open_file(&target)
                    .is_ok_and(|reader| reader.digest() == Some(segment.digest))
            };
            match &segment.source {
                Some(source) if check_later && *source != target && ends_as_the_segment() => {
                    defer_check(UncheckedSegment {
                        digest: segment.digest,
                        path: target,
                        replace_from: Some(source.clone()),
                    });
                    false
                }
                _ => true,
            }
        })
        .filter_map(|segment| Some((segment.digest, segment.source?)))
        .collect();
    let bytes = segments
        .iter()
        .filter_map(|(_, source)| std::fs::metadata(source).ok())
        .map(|metadata| metadata.len())
        .sum();
    SegmentsToKeep {
        folder,
        segments,
        bytes,
    }
}

thread_local! {
    static PLACE_BY_COPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The ways a save started on this thread keeps its segments: every way, unless a test made it
/// copy as a folder on another volume must.
pub fn place_ways() -> PlaceWays {
    if PLACE_BY_COPY.with(std::cell::Cell::get) {
        PlaceWays::COPY
    } else {
        PlaceWays::ALL
    }
}

/// Make saves started on this thread copy their segments, as to a folder on another volume.
#[cfg(any(test, feature = "test-support"))]
pub fn place_by_copy_for_tests(copy: bool) {
    PLACE_BY_COPY.with(|cell| cell.set(copy));
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static HOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make placements started on this thread wait to keep anything until they are cancelled, so a
/// test cancels a copy before it ends however fast the volume is. One that copies says so while
/// it waits.
#[cfg(any(test, feature = "test-support"))]
pub fn hold_placements_for_tests(hold: bool) {
    HOLD.with(|cell| cell.set(hold));
}

fn held_for_tests() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        HOLD.with(std::cell::Cell::get)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    false
}

/// Keep `plan`'s segments by `ways`. `copied` is told, while a segment is copied, the bytes kept
/// so far across all of them; a clone or a link tells it nothing. `cancel` stops a copy and
/// leaves nothing of it.
pub fn keep_segments(
    plan: &SegmentsToKeep,
    ways: PlaceWays,
    cancel: &AtomicBool,
    copied: &mut dyn FnMut(u64),
) -> Result<(), PlaceError> {
    let mut done = 0;
    for (digest, source) in &plan.segments {
        place_segment(source, &plan.folder, digest, ways, cancel, &mut |bytes| {
            copied(done + bytes);
        })?;
        done += std::fs::metadata(source).map_or(0, |metadata| metadata.len());
    }
    Ok(())
}

/// A save's first phase: its segments kept on a thread of their own, so a copy to a folder on
/// another volume never holds the window. The save writes its file only once they are all in
/// place; a cancel abandons it with nothing of the copy left.
#[derive(Clone)]
pub struct SegmentPlacement {
    shared: Arc<PlacementShared>,
    total: u64,
    volume: String,
}

#[derive(Default)]
struct PlacementShared {
    cancel: AtomicBool,
    copying: AtomicBool,
    copied: AtomicU64,
    outcome: Mutex<Option<Result<(), PlaceError>>>,
}

impl std::fmt::Debug for SegmentPlacement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SegmentPlacement")
            .field("total", &self.total)
            .field("volume", &self.volume)
            .field("copied", &self.shared.copied.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SegmentPlacement {
    /// Start keeping `plan`'s segments by `ways`.
    pub fn start(plan: SegmentsToKeep, ways: PlaceWays) -> Self {
        let shared = Arc::new(PlacementShared::default());
        let total = plan.bytes;
        let volume = volume_name(&plan.folder);
        let worker = Arc::clone(&shared);
        let held = held_for_tests();
        let spawned = std::thread::Builder::new()
            .name("rspice-keep-results".to_owned())
            .spawn(move || {
                worker.copying.store(held && !ways.clone, Ordering::Relaxed);
                while held && !worker.cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let outcome = keep_segments(&plan, ways, &worker.cancel, &mut |bytes| {
                    worker.copied.store(bytes, Ordering::Relaxed);
                    worker.copying.store(true, Ordering::Relaxed);
                });
                *lock(&worker.outcome) = Some(outcome);
            });
        if let Err(error) = spawned {
            *lock(&shared.outcome) = Some(Err(PlaceError::Io(format!(
                "the results could not be kept beside the project: {error}"
            ))));
        }
        Self {
            shared,
            total,
            volume,
        }
    }

    /// The bytes kept so far and the bytes to keep, while a copy runs; `None` while the
    /// segments are cloned or linked, which takes no time, and once the placement ended.
    pub fn copy_progress(&self) -> Option<(u64, u64)> {
        (self.shared.copying.load(Ordering::Relaxed) && self.outcome().is_none()).then(|| {
            (
                self.shared.copied.load(Ordering::Relaxed).min(self.total),
                self.total,
            )
        })
    }

    /// The volume the segments are kept on, as a reader knows it.
    pub fn volume(&self) -> &str {
        &self.volume
    }

    /// How the placement ended, once it has.
    pub fn outcome(&self) -> Option<Result<(), PlaceError>> {
        lock(&self.shared.outcome).clone()
    }

    /// Stop a copy between blocks; the thread deletes what it wrote and ends cancelled.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// Cancel and wait, at most `patience`, for the thread to delete what it wrote: what quitting
    /// in the middle of a copy does. Returns whether the placement ended.
    pub fn cancel_and_wait(&self, patience: std::time::Duration) -> bool {
        self.cancel();
        let until = std::time::Instant::now() + patience;
        while self.outcome().is_none() {
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The volume `folder` is on, named as the reader sees it: the name it is mounted under
/// (`Backup` for `/Volumes/Backup` or `/media/me/Backup`), or its drive (`D:`), or the folder
/// itself on the startup disk.
pub fn volume_name(folder: &Path) -> String {
    let existing = folder
        .ancestors()
        .find(|path| path.exists())
        .unwrap_or(folder);
    let mount = mount_point(existing);
    #[cfg(unix)]
    {
        let named = if cfg!(target_os = "macos") {
            mount.parent() == Some(Path::new("/Volumes"))
        } else {
            mount.parent().is_some()
        };
        match mount.file_name() {
            Some(name) if named => name.to_string_lossy().into_owned(),
            _ => folder.display().to_string(),
        }
    }
    #[cfg(not(unix))]
    {
        mount.display().to_string()
    }
}

/// The folder `path`'s volume is mounted at: its farthest ancestor on the same device.
#[cfg(unix)]
fn mount_point(path: &Path) -> PathBuf {
    use std::os::unix::fs::MetadataExt as _;
    let device = |path: &Path| std::fs::metadata(path).map(|metadata| metadata.dev()).ok();
    let own = device(path);
    let mut mount = path.to_path_buf();
    for ancestor in path.ancestors().skip(1) {
        if device(ancestor) != own {
            break;
        }
        mount = ancestor.to_path_buf();
    }
    mount
}

/// The drive `path` is on.
#[cfg(not(unix))]
fn mount_point(path: &Path) -> PathBuf {
    path.components().next().map_or_else(
        || path.to_path_buf(),
        |prefix| PathBuf::from(prefix.as_os_str()),
    )
}

/// After a file that reads `segments` was saved to `file`: delete the segments its folder
/// keeps that it no longer reads, and any partial copy.
pub fn release_unread_segments(segments: &[StoredSegment], file: &Path) {
    release_unread_segments_in(segments, &segment_folder(file));
}

fn release_unread_segments_in(segments: &[StoredSegment], folder: &Path) {
    if !folder.is_dir() {
        return;
    }
    let read = segments.iter().map(|segment| segment.digest).collect();
    remove_unkept_segments(folder, &read);
}

/// Keep every one of `segments` beside `file` now, on this thread: what a save that did not
/// place them first does before it writes.
pub fn keep_segments_now(segments: Vec<StoredSegment>, file: &Path) -> Result<(), String> {
    keep_segments_in_folder(segments, segment_folder(file))
}

/// [`keep_segments_now`] in `folder` itself, which more than one file reads.
pub fn keep_segments_in_folder(
    segments: Vec<StoredSegment>,
    folder: PathBuf,
) -> Result<(), String> {
    let plan = segments_to_keep_in(segments, folder, false);
    if plan.is_empty() {
        return Ok(());
    }
    keep_segments(&plan, place_ways(), &AtomicBool::new(false), &mut |_| {})
        .map_err(|error| format!("the results could not be kept beside the project: {error}"))
}

/// Keep `segments` beside `file`, which a copy of a project is about to be written to, then
/// write it by `write`. A copy that is not written leaves none of the segments placed for it
/// behind; what its folder held before stays.
pub fn keep_segments_and_write<E>(
    segments: Vec<StoredSegment>,
    file: &Path,
    not_kept: impl FnOnce(String) -> E,
    write: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    let folder = segment_folder(file);
    let new = segments
        .iter()
        .map(|segment| folder.join(kept_segment_name(&segment.digest)))
        .filter(|target| !target.exists())
        .collect::<Vec<_>>();
    let written = keep_segments_now(segments, file)
        .map_err(not_kept)
        .and_then(|()| write());
    if written.is_err() {
        for target in new {
            let _ = std::fs::remove_file(target);
        }
        // Each folder made for the copy goes with its last file.
        if std::fs::remove_dir(&folder).is_ok()
            && let Some(results) = folder.parent()
        {
            let _ = std::fs::remove_dir(results);
        }
    }
    written
}

/// The folder that holds every instance's session folder, beside the application's other local
/// data.
#[cfg(not(any(test, feature = "test-support")))]
fn session_root() -> Option<PathBuf> {
    dirs::data_local_dir().map(|data| data.join("RSpice").join("results").join("session"))
}

/// A test keeps its sessions' results under the temporary folder, never in the reader's own, and
/// each test thread is a machine of its own there: the instances it runs share a folder no test
/// beside it reads. With one folder for every test, a test launching beside another took over
/// what the other's ended instance kept and then let it go, and the other's relaunch read NaN.
/// The folder goes when the thread ends.
#[cfg(any(test, feature = "test-support"))]
fn session_root() -> Option<PathBuf> {
    struct Machine(PathBuf);
    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    static MACHINES: AtomicU64 = AtomicU64::new(0);
    thread_local! {
        static MACHINE: Machine = Machine(std::env::temp_dir().join("rspice-session-tests").join(
            format!("{}-{}", std::process::id(), MACHINES.fetch_add(1, Ordering::Relaxed)),
        ));
    }
    MACHINE.try_with(|machine| machine.0.clone()).ok()
}

/// The lock file beside an instance's session folder, held for as long as the instance runs.
fn session_lock_path(folder: &Path) -> PathBuf {
    let mut name = folder.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// An instance's session folder and its hold on the folder's lock: while the hold lasts, no
/// other instance touches the folder.
struct InstanceFolder {
    folder: PathBuf,
    _lock: std::fs::File,
}

/// What this instance knows of the sessions it reads and stores.
#[derive(Default)]
struct SessionSegments {
    own: Option<InstanceFolder>,
    /// The segments the session on disk reads: the one read at launch, then each one stored. Its
    /// folder keeps them until the next session stored is on disk.
    previous: std::collections::HashSet<SegmentDigest>,
    /// The session's segments going into its folder while closing waits.
    placing: Option<SegmentPlacement>,
    /// Closing chose not to wait for them: the session is stored without its runs.
    without_runs: bool,
}

#[cfg(not(any(test, feature = "test-support")))]
static SESSION: Mutex<Option<SessionSegments>> = Mutex::new(None);

// Each test thread is an instance of its own, so tests running together never share a folder.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SESSION: std::cell::RefCell<Option<SessionSegments>> =
        const { std::cell::RefCell::new(None) };
}

fn with_session<T>(act: impl FnOnce(&mut SessionSegments) -> T) -> T {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        act(lock(&SESSION).get_or_insert_with(SessionSegments::default))
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        SESSION.with(|session| {
            act(session
                .borrow_mut()
                .get_or_insert_with(SessionSegments::default))
        })
    }
}

/// Make this instance's folder: lock a new lock file, then make the folder it guards.
fn create_instance_folder(root: &Path) -> std::io::Result<InstanceFolder> {
    std::fs::create_dir_all(root)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut attempt = 0u32;
    loop {
        let folder = root.join(format!("{}-{stamp:x}-{attempt}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(session_lock_path(&folder))
        {
            Ok(lock) => {
                lock.try_lock().map_err(std::io::Error::other)?;
                std::fs::create_dir(&folder)?;
                return Ok(InstanceFolder {
                    folder,
                    _lock: lock,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

/// This instance's own session folder, made the first time it is asked for.
fn own_session_folder(session: &mut SessionSegments) -> Option<PathBuf> {
    if session.own.is_none() {
        let root = session_root()?;
        session.own = create_instance_folder(&root)
            .inspect_err(|error| log::warn!("{}: {error}", root.display()))
            .ok();
    }
    session.own.as_ref().map(|own| own.folder.clone())
}

/// The session folders of the other instances, each with whether that instance still runs.
fn other_session_folders(own: &Path) -> Vec<(PathBuf, bool)> {
    let Some(entries) = session_root().and_then(|root| std::fs::read_dir(root).ok()) else {
        return Vec::new();
    };
    let mut folders: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|folder| folder.is_dir() && folder != own)
        .map(|folder| {
            let running = std::fs::File::open(session_lock_path(&folder))
                .is_ok_and(|lock| lock.try_lock().is_err());
            (folder, running)
        })
        .collect();
    folders.sort();
    folders
}

/// Before the stored session is read: this instance takes over what the instances that have
/// ended kept, moving it into its own folder, and looks for the session's segments there first,
/// then in the folders of the instances still running. Any of them may have stored the session;
/// a segment is read only when its rows are the digest its run names.
pub fn read_stored_session_segments() {
    let Some(own) = with_session(own_session_folder) else {
        return;
    };
    for (folder, running) in other_session_folders(&own) {
        if running {
            rspice_formats::project_results::keep_segments_in(&folder);
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let target = own.join(entry.file_name());
            if target.exists() {
                let _ = std::fs::remove_file(entry.path());
            } else if let Err(error) = std::fs::rename(entry.path(), &target) {
                log::warn!("{}: {error}", entry.path().display());
            }
        }
        if std::fs::remove_dir(&folder).is_ok() {
            let _ = std::fs::remove_file(session_lock_path(&folder));
        }
    }
    rspice_formats::project_results::keep_segments_in(&own);
}

/// The stored session just read reads `segments`: this instance's folder keeps them until a
/// session it stores is on disk.
pub fn stored_session_reads(segments: &[StoredSegment]) {
    with_session(|session| {
        session.previous = segments.iter().map(|segment| segment.digest).collect();
    });
}

/// Keep every one of `segments` in this instance's session folder before the session is
/// stored, so a relaunch reads them after this process's own store is gone. Fails when closing
/// chose not to wait for them.
pub fn keep_session_segments(segments: Vec<StoredSegment>) -> Result<(), String> {
    let (folder, placing, without_runs) = with_session(|session| {
        (
            own_session_folder(session),
            session.placing.take(),
            session.without_runs,
        )
    });
    if let Some(placing) = placing {
        placing.cancel_and_wait(std::time::Duration::from_secs(5));
    }
    if without_runs {
        return Err("closing did not wait for the results to be kept".to_owned());
    }
    let folder =
        folder.ok_or_else(|| "no local folder is available to keep the results in".to_owned())?;
    keep_segments_in_folder(segments, folder)
}

/// After the session was stored with `segments`: this instance's folder lets go of what neither
/// it nor the session on disk reads. The stored session is written out after this, and a crash
/// before then leaves the one on disk, whose segments stay. Another instance's folder is never
/// touched.
pub fn release_unread_session_segments(segments: &[StoredSegment]) {
    let read: std::collections::HashSet<SegmentDigest> =
        segments.iter().map(|segment| segment.digest).collect();
    with_session(|session| {
        let kept = read.union(&session.previous).copied().collect();
        if let Some(own) = &session.own {
            remove_unkept_segments(&own.folder, &kept);
        }
        session.previous = read;
    });
}

/// What keeping the session's results asks of closing.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionResultsAtClose {
    /// The session's folder holds them: closing goes on.
    Kept,
    /// They are cloned into it or checked there, which takes a moment.
    Placing,
    /// They are copied to the volume named, the bytes copied and the bytes to copy so far.
    Copying {
        volume: String,
        copied: u64,
        total: u64,
    },
}

/// Closing: start putting `segments` into this instance's session folder off the frame, unless
/// it holds them. Closing waits while this says they are not kept yet.
pub fn place_session_segments_for_close(segments: Vec<StoredSegment>) -> SessionResultsAtClose {
    with_session(|session| {
        if session.without_runs {
            return SessionResultsAtClose::Kept;
        }
        if session.placing.is_none() {
            let Some(folder) = own_session_folder(session) else {
                return SessionResultsAtClose::Kept;
            };
            let plan = segments_to_keep_in(segments, folder, false);
            if plan.is_empty() {
                return SessionResultsAtClose::Kept;
            }
            session.placing = Some(SegmentPlacement::start(plan, place_ways()));
        }
        placement_at_close(session)
    })
}

/// Where keeping the session's results for closing stands. A placement that ended is let go:
/// what it could not keep, storing the session tries once more.
pub fn session_results_at_close() -> SessionResultsAtClose {
    with_session(placement_at_close)
}

fn placement_at_close(session: &mut SessionSegments) -> SessionResultsAtClose {
    let Some(placing) = &session.placing else {
        return SessionResultsAtClose::Kept;
    };
    if let Some(outcome) = placing.outcome() {
        if let Err(error) = outcome {
            log::warn!("the session's results were not kept: {error}");
        }
        session.placing = None;
        return SessionResultsAtClose::Kept;
    }
    match placing.copy_progress() {
        Some((copied, total)) => SessionResultsAtClose::Copying {
            volume: placing.volume().to_owned(),
            copied,
            total,
        },
        None => SessionResultsAtClose::Placing,
    }
}

/// Closing does not wait for the session's results: the copy stops and leaves nothing, and the
/// session is stored without its runs.
pub fn close_without_session_results() {
    with_session(|session| {
        if let Some(placing) = session.placing.take() {
            placing.cancel_and_wait(std::time::Duration::from_secs(5));
        }
        session.without_runs = true;
    });
}

/// Closing was called off: the copy stops and leaves nothing.
pub fn stop_placing_session_segments() {
    with_session(|session| {
        if let Some(placing) = session.placing.take() {
            placing.cancel();
        }
    });
}

/// Run `act` as another instance of the application: with a session folder of its own, let go
/// of when `act` returns, as the instance ending.
#[cfg(any(test, feature = "test-support"))]
pub fn as_another_instance<T>(act: impl FnOnce() -> T) -> T {
    let this = SESSION.with(|session| session.borrow_mut().take());
    let acted = act();
    let other = SESSION.with(|session| std::mem::replace(&mut *session.borrow_mut(), this));
    drop(other);
    acted
}

/// The first check of a kept segment, run as a Results job: a project open or a save left it to
/// run beside them.
pub type SegmentCheck = crate::workbench::results_job::ResultsJob<SegmentDigest>;

/// Start a job for each kept segment this thread left for a check since it last asked.
pub fn start_segment_checks(checks: &mut Vec<SegmentCheck>) {
    use crate::workbench::results_job::{JobStop, ResultsJob};
    for segment in rspice_results::store_reader::take_unchecked_segments() {
        checks.push(ResultsJob::start("segment-check", move |job| {
            job.step("Checking results", 0);
            let mut known = 0;
            let checked = rspice_results::store_reader::check(&segment, &mut |done, total| {
                if total != known {
                    job.step("Checking results", total);
                    known = total;
                }
                job.done(done);
                !job.cancelled()
            });
            match checked {
                None => Err(JobStop::Cancelled),
                Some(Ok(())) => Ok(segment.digest),
                Some(Err(reason)) => Err(JobStop::Failed(format!(
                    "{} is not the results it is named for: {reason}",
                    segment.path.display()
                ))),
            }
        }));
    }
}

/// Where the checks of the kept segments stand.
#[derive(Debug, Default)]
pub struct SegmentChecks {
    /// Whether any still runs.
    pub running: bool,
    /// The runs whose results a check that ended just now found cannot be read, each with why.
    pub unread: Vec<(String, String)>,
}

/// The checks that ended since the last frame: each run that reads a segment one of them
/// checked reads it again, as the segment or as what is wrong with it. Starts the checks left
/// since the last frame first.
pub fn poll_segment_checks(
    simulation: &mut crate::state::SimulationState,
    checks: &mut Vec<SegmentCheck>,
) -> SegmentChecks {
    use crate::workbench::results_job::JobOutcome;
    start_segment_checks(checks);
    let mut ended = false;
    checks.retain(|check| {
        if !check.is_finished() {
            return true;
        }
        match check.take_outcome() {
            Some(JobOutcome::Failed(reason)) => log::warn!("{reason}"),
            Some(JobOutcome::Done(_) | JobOutcome::Cancelled) | None => {}
        }
        ended = true;
        false
    });
    let mut unread = Vec::new();
    if ended {
        // What stood in for a segment whose own file was checked is read again from the folders
        // it was read from, so nothing it showed meanwhile is kept and no other file's segment
        // of the same rows stands in for it. One still waiting is left as it is: reading it
        // would wait for its check here.
        let runs = (0..simulation.retained.runs.len()).collect();
        for index in read_runs_again(simulation, runs, ReadAgain::Checked) {
            let run = &simulation.retained.runs[index];
            unread.extend(
                run.unread_results()
                    .map(|reason| (run.label.clone(), reason)),
            );
        }
    }
    SegmentChecks {
        running: !checks.is_empty(),
        unread,
    }
}

/// What runs are read again for.
#[derive(Clone, Copy)]
enum ReadAgain {
    /// Checks of kept files ended: what stood in for each reads its own file now.
    Checked,
    /// More folders may hold what could not be read.
    Located,
}

/// Locate results: look for kept segments in `folder` too, and read again every run of the
/// history that could not read its samples, its signals sharing one axis as on a fresh run. The
/// runs that now read every sample; a run whose segment `folder` does not hold stays as it was.
/// A save keeps the segments found beside the project, so they are found there from then on.
pub fn locate_results(simulation: &mut crate::state::SimulationState, folder: &Path) -> usize {
    rspice_formats::project_results::keep_segments_in(folder);
    let unread: Vec<usize> = (0..simulation.retained.runs.len())
        .filter(|&index| simulation.retained.runs[index].unread_results().is_some())
        .collect();
    read_runs_again(simulation, unread.clone(), ReadAgain::Located);
    unread
        .into_iter()
        .filter(|&index| simulation.retained.runs[index].unread_results().is_none())
        .count()
}

/// Read again each of `runs` for `why`: each waveform and event history that reads otherwise
/// now, its signals sharing one axis as on a fresh run. Returns the runs that had one.
fn read_runs_again(
    simulation: &mut crate::state::SimulationState,
    runs: Vec<usize>,
    why: ReadAgain,
) -> Vec<usize> {
    use rspice_formats::project_results::{
        read_again, read_checked, read_events_again, read_events_checked,
    };
    use rspice_results::events::points::{EventPoint, EventPoints};
    use rspice_results::store_reader::ColumnReference;
    let read = |values: &rspice_results::waveform::WaveformValues| match why {
        ReadAgain::Checked => read_checked(values),
        ReadAgain::Located => read_again(values),
    };
    fn read_events<P: EventPoint>(
        points: &EventPoints<P>,
        why: ReadAgain,
    ) -> Option<EventPoints<P>> {
        match why {
            ReadAgain::Checked => read_events_checked(points),
            ReadAgain::Located => read_events_again(points),
        }
    }
    let mut changed = Vec::new();
    for index in runs {
        let run = &mut simulation.retained.runs[index];
        let mut reads_otherwise = false;
        let mut axes: Vec<(ColumnReference, rspice_results::waveform::WaveformValues)> = Vec::new();
        for analysis in &mut run.data.analyses {
            for waveform in &mut analysis.data.waveforms {
                let x = &mut waveform.data.x;
                if let Some(reference) = ColumnReference::of(x) {
                    match axes.iter().find(|(met, _)| *met == reference) {
                        Some((_, axis)) => *x = axis.clone(),
                        None => {
                            if let Some(axis) = read(x) {
                                *x = axis;
                                reads_otherwise = true;
                            }
                            axes.push((reference, x.clone()));
                        }
                    }
                }
                let complex = waveform
                    .data
                    .complex
                    .iter_mut()
                    .flat_map(|complex| [&mut complex.real, &mut complex.imag]);
                for values in std::iter::once(&mut waveform.data.y).chain(complex) {
                    if let Some(again) = read(values) {
                        *values = again;
                        reads_otherwise = true;
                    }
                }
            }
            if let Some(
                rspice_results::analysis_payload::AnalysisResultPayload::TransientEvents {
                    digital_traces,
                    real_traces,
                    ..
                },
            ) = analysis.data.result_payload.as_mut()
            {
                for trace in digital_traces {
                    if let Some(again) = read_events(&trace.points, why) {
                        trace.points = again;
                        reads_otherwise = true;
                    }
                }
                for trace in real_traces {
                    if let Some(again) = read_events(&trace.points, why) {
                        trace.points = again;
                        reads_otherwise = true;
                    }
                }
            }
        }
        if reads_otherwise {
            changed.push(index);
        }
    }
    changed
}
