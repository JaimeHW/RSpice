//! Where this process keeps the results stores its transients write, and the stored columns their
//! waveforms read.
//!
//! Each process keeps its segments in a folder of its own in the results folder, beside a lock
//! file it holds for as long as it runs. The results folder is the one Preferences name, or else
//! one in the user's own cache folder: never the system's temporary folder, which other people
//! share, which the system empties while a process runs, and which some systems keep in memory.
//! A segment lives as long as a waveform reads it: the last column dropped deletes it. A process
//! that ended without deleting its folder (a crash, a kill) leaves its lock free, and
//! [`sweep_abandoned_stores`] deletes the folder. Liveness is the lock, never a process id, since
//! process ids are reused.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use rspice_results_store::{FileIo, SegmentIo};

/// What the name of each process's store folder starts with. A results folder a person names may
/// hold files of their own, so a sweep looks at nothing else in it.
const STORE_PREFIX: &str = "rspice-results-";

/// A folder or lock younger than this may belong to a process still creating it.
const CREATION_GRACE: Duration = Duration::from_secs(60);

/// A store folder of this process and the lock that says it is alive.
struct ProcessStores {
    root: PathBuf,
    dir: PathBuf,
    _lock: File,
}

/// The results folder Preferences name; `None` is the user's cache folder.
#[cfg(not(any(test, feature = "test-support")))]
static NAMED_ROOT: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// The same for the runs a test starts from its own thread: other tests run beside it.
    static NAMED_ROOT: Mutex<Option<PathBuf>> = const { Mutex::new(None) };
}

/// `work` on the results folder Preferences name.
fn with_named_root<R>(work: impl FnOnce(&mut Option<PathBuf>) -> R) -> R {
    let work = |named: &Mutex<Option<PathBuf>>| {
        work(&mut named.lock().unwrap_or_else(PoisonError::into_inner))
    };
    #[cfg(not(any(test, feature = "test-support")))]
    {
        work(&NAMED_ROOT)
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        NAMED_ROOT.with(work)
    }
}

/// This process's store folders: one in each results folder it has written to, since results a
/// run wrote stay where they are when another folder is named.
static PROCESS_STORES: Mutex<Vec<ProcessStores>> = Mutex::new(Vec::new());
static NEXT_SEGMENT: AtomicU64 = AtomicU64::new(0);

/// The results folder: the one named, or else this user's own.
pub(crate) fn stores_root() -> PathBuf {
    with_named_root(|named| named.clone()).unwrap_or_else(users_root)
}

/// The results folder of a user who names none: in the cache folder of their account, where only
/// they read and write. Tests keep theirs in the temporary folder.
fn users_root() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        std::env::temp_dir().join("rspice-results")
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        dirs::cache_dir().map_or_else(std::env::temp_dir, |cache| {
            cache.join("RSpice").join("results")
        })
    }
}

/// Keep the results of every run from here on in `folder`, or in the user's cache folder where it
/// is `None`, and sweep it. A run that has started writes where it began, and results already
/// written stay where they are.
pub fn use_results_folder(folder: Option<&Path>) {
    let moved = with_named_root(|named| {
        let moved = named.as_deref() != folder;
        if moved {
            *named = folder.map(Path::to_path_buf);
        }
        moved
    });
    if moved {
        sweep_abandoned_stores();
    }
}

/// Whether results can be written to `folder`: asked by making a store folder there, as a run
/// does, and deleting it.
pub fn try_results_folder(folder: &Path) -> Result<(), String> {
    let ProcessStores {
        dir, _lock: lock, ..
    } = create_process_stores(folder)?;
    let _ = fs::remove_dir(&dir);
    drop(lock);
    let _ = fs::remove_file(lock_path(&dir));
    Ok(())
}

/// The lock file beside a process's store folder.
fn lock_path(dir: &Path) -> PathBuf {
    let mut name = dir.as_os_str().to_owned();
    name.push(".lock");
    PathBuf::from(name)
}

/// This process's store folder in `root`, made when there is none, and made again when something
/// deleted it. A folder that could not be made is tried again by the next run.
fn store_folder<'a>(
    held: &'a mut MutexGuard<'_, Vec<ProcessStores>>,
    root: &Path,
) -> Result<&'a Path, String> {
    let at = held.iter().position(|stores| stores.root == root);
    let at = match at {
        Some(at) if held[at].dir.is_dir() => at,
        gone => {
            if let Some(at) = gone {
                held.remove(at);
            }
            held.push(create_process_stores(root)?);
            sweep_in_background(root.to_path_buf());
            held.len() - 1
        }
    };
    Ok(&held[at].dir)
}

/// Lock a new lock file, then make the folder it guards, so a sweeper that finds the folder finds
/// its lock held. Only this user can open the folder.
fn create_process_stores(root: &Path) -> Result<ProcessStores, String> {
    let refused = |error: std::io::Error| format!("{}: {error}", root.display());
    make_private_folder(root, true).map_err(refused)?;
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut attempt = 0u32;
    loop {
        let name = format!("{STORE_PREFIX}{}-{stamp:x}-{attempt}", std::process::id());
        let dir = root.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path(&dir))
        {
            Ok(lock) => {
                lock.try_lock()
                    .map_err(|error| refused(std::io::Error::other(error)))?;
                make_private_folder(&dir, false).map_err(refused)?;
                return Ok(ProcessStores {
                    root: root.to_path_buf(),
                    dir,
                    _lock: lock,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(refused(error)),
        }
    }
}

/// Make the folder `at`, with the folders above it where `above` says so, for this user only.
fn make_private_folder(at: &Path, above: bool) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(above);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(at)
}

/// Delete, on a thread of its own, the store folders of processes that ended without deleting
/// them. Never blocks its caller; a folder it cannot delete stays for a later sweep.
pub fn sweep_abandoned_stores() {
    sweep_in_background(stores_root());
}

fn sweep_in_background(root: PathBuf) {
    let _ = std::thread::Builder::new()
        .name("rspice-store-sweep".to_owned())
        .spawn(move || sweep(&root, SystemTime::now()));
}

/// Delete each process's store folder in `root` whose lock no process holds, and each whose lock
/// file is gone, unless it is younger than [`CREATION_GRACE`] at `now`. Returns the folders
/// deleted.
fn sweep(root: &Path, now: SystemTime) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let young = |path: &Path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map_or(true, |modified| {
                now.duration_since(modified)
                    .is_ok_and(|age| age < CREATION_GRACE)
                    || modified > now
            })
    };
    let mut deleted = Vec::new();
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STORE_PREFIX))
        {
            continue;
        }
        let path = entry.path();
        let is_lock = path
            .extension()
            .is_some_and(|extension| extension == "lock");
        let dir = if is_lock {
            path.with_extension("")
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            path.clone()
        } else {
            continue;
        };
        let lock = lock_path(&dir);
        if !is_lock && lock.exists() {
            // Its lock file is visited on its own.
            continue;
        }
        if young(&path) {
            continue;
        }
        let held = if is_lock {
            match File::open(&lock) {
                Ok(file) => match file.try_lock() {
                    Ok(()) => {
                        // The owner is gone: delete what it guarded while holding its lock.
                        let removed = remove_dir(&dir);
                        drop(file);
                        removed && fs::remove_file(&lock).is_ok()
                    }
                    Err(_) => false,
                },
                Err(_) => false,
            }
        } else {
            remove_dir(&dir)
        };
        if held {
            deleted.push(dir);
        }
    }
    deleted
}

fn remove_dir(dir: &Path) -> bool {
    match fs::remove_dir_all(dir) {
        Ok(()) => true,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// The free space of the volume holding `segment`, which its run's disk watch reads.
pub(crate) fn free_space(segment: &Path) -> rspice_results_store::FreeSpace {
    #[cfg(test)]
    if let Some(free) =
        tests::FREE_SPACE.with(|free| free.borrow().as_ref().map(|free| free(segment)))
    {
        return free;
    }
    rspice_results_store::volume_free_space(segment.parent().unwrap_or(segment))
}

/// The free space of the volume this process keeps its stores on, which the
/// results a run keeps must fit in; `None` where it cannot be read.
pub(crate) fn stores_free_space() -> Option<u64> {
    free_space(&nearest_folder(&stores_root()).join(STORE_PREFIX))()
}

/// `folder`, or the nearest folder above it that exists: the first run makes the results folder,
/// and its volume can be asked before that.
pub(crate) fn nearest_folder(folder: &Path) -> &Path {
    folder
        .ancestors()
        .find(|above| above.is_dir())
        .unwrap_or(folder)
}

pub use rspice_results_store::StorageBudget;

thread_local! {
    /// The storage budget of the run solving on this thread, which every segment it writes is
    /// counted against. The bridge solves a task on the thread the runner started it on.
    static STORAGE_BUDGET: std::cell::RefCell<Option<Arc<StorageBudget>>> =
        const { std::cell::RefCell::new(None) };
}

/// Count every segment the run on this thread writes against `budget` until the guard drops.
#[must_use]
pub(crate) fn install_storage_budget(budget: Arc<StorageBudget>) -> StorageBudgetGuard {
    let previous = STORAGE_BUDGET.with(|slot| slot.replace(Some(budget)));
    StorageBudgetGuard { previous }
}

/// What removes a run's storage budget from its thread, on every exit path.
pub(crate) struct StorageBudgetGuard {
    previous: Option<Arc<StorageBudget>>,
}

impl Drop for StorageBudgetGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        STORAGE_BUDGET.with(|slot| {
            slot.replace(previous);
        });
    }
}

/// The storage budget of the run on this thread, when its plan set one.
pub(crate) fn storage_budget() -> Option<Arc<StorageBudget>> {
    STORAGE_BUDGET.with(|slot| slot.borrow().clone())
}

pub use rspice_results_store::{DiskGuard, Stopped};

/// The drive a run writes to: the guard that pauses its writers at the drive's reserve, and the
/// results folder on it, which stays the run's own when Preferences name another meanwhile.
#[derive(Clone)]
pub(crate) struct RunDrive {
    guard: Arc<DiskGuard>,
    root: PathBuf,
}

impl RunDrive {
    /// The results folder as it stands now, guarded by `guard`.
    pub(crate) fn guarded(guard: Arc<DiskGuard>) -> Self {
        Self {
            guard,
            root: stores_root(),
        }
    }
}

thread_local! {
    /// The drive of the run solving on this thread, and whether that run was stopped: every
    /// segment it writes goes there and pauses at the drive's reserve.
    static RUN_DRIVE: std::cell::RefCell<Option<(RunDrive, Stopped)>> =
        const { std::cell::RefCell::new(None) };
}

/// Write every segment of the run on this thread to `drive`, pausing at its reserve, until the
/// returned value drops.
#[must_use]
pub(crate) fn install_run_drive(drive: RunDrive, stopped: Stopped) -> RunDriveSlot {
    let previous = RUN_DRIVE.with(|slot| slot.replace(Some((drive, stopped))));
    RunDriveSlot { previous }
}

/// What removes a run's drive from its thread, on every exit path.
pub(crate) struct RunDriveSlot {
    previous: Option<(RunDrive, Stopped)>,
}

impl Drop for RunDriveSlot {
    fn drop(&mut self) {
        let previous = self.previous.take();
        RUN_DRIVE.with(|slot| {
            slot.replace(previous);
        });
    }
}

/// The guard on the results drive of the run on this thread, when its host set one.
pub(crate) fn disk_guard() -> Option<(Arc<DiskGuard>, Stopped)> {
    RUN_DRIVE.with_borrow(|slot| {
        slot.as_ref()
            .map(|(drive, stopped)| (Arc::clone(&drive.guard), Arc::clone(stopped)))
    })
}

/// Where the segment a running transient writes is, while it writes it: the host draws the rows
/// written so far from there, so they reach it without a copy of each accepted point.
pub type LiveSegmentSlot = Arc<std::sync::Mutex<Option<PathBuf>>>;

thread_local! {
    /// The live segment slot of the run solving on this thread, and whether a transient on it is
    /// writing a segment its host reads now.
    static LIVE_SEGMENT: std::cell::RefCell<Option<(LiveSegmentSlot, bool)>> =
        const { std::cell::RefCell::new(None) };
}

/// Name every segment a transient on this thread writes in `slot` until the guard drops.
#[must_use]
pub(crate) fn install_live_segment(slot: LiveSegmentSlot) -> LiveSegmentGuard {
    let previous = LIVE_SEGMENT.with(|live| live.replace(Some((slot, false))));
    LiveSegmentGuard { previous }
}

/// What removes a run's live segment slot from its thread, on every exit path.
pub(crate) struct LiveSegmentGuard {
    previous: Option<(LiveSegmentSlot, bool)>,
}

impl Drop for LiveSegmentGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        LIVE_SEGMENT.with(|live| {
            live.replace(previous);
        });
    }
}

/// Name `path` as the segment the transient on this thread writes, until the returned value
/// drops; nothing when the run installed no slot.
pub(crate) fn publish_live_segment(path: &Path) -> Option<LiveSegmentPublication> {
    LIVE_SEGMENT.with(|live| {
        let mut live = live.borrow_mut();
        let (slot, writing) = live.as_mut()?;
        *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(path.to_path_buf());
        *writing = true;
        Some(LiveSegmentPublication {
            slot: Arc::clone(slot),
        })
    })
}

/// A segment named in its run's live slot; dropping it says the transient is done writing it.
pub(crate) struct LiveSegmentPublication {
    slot: LiveSegmentSlot,
}

impl Drop for LiveSegmentPublication {
    fn drop(&mut self) {
        *self.slot.lock().unwrap_or_else(|p| p.into_inner()) = None;
        LIVE_SEGMENT.with(|live| {
            if let Some((_, writing)) = live.borrow_mut().as_mut() {
                *writing = false;
            }
        });
    }
}

/// Whether a transient on this thread is writing its rows to a segment its host reads live, so
/// its accepted points need not be sent to the host one by one.
pub(crate) fn live_segment_written() -> bool {
    LIVE_SEGMENT.with(|live| live.borrow().as_ref().is_some_and(|(_, writing)| *writing))
}

/// A new segment file in this process's store folder: on the drive of the run on this thread, or
/// in the results folder as it stands.
pub(crate) fn create_segment() -> Result<(PathBuf, TemporaryIo), String> {
    let root = RUN_DRIVE
        .with_borrow(|slot| slot.as_ref().map(|(drive, _)| drive.root.clone()))
        .unwrap_or_else(stores_root);
    let mut held = PROCESS_STORES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let path = store_folder(&mut held, &root)?.join(format!(
        "transient-{}.rsr",
        NEXT_SEGMENT.fetch_add(1, Ordering::Relaxed)
    ));
    FileIo::create(&path)
        .map(|io| (path.clone(), TemporaryIo::new(io)))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// A new segment of this process's store folder holding the rows `write` pushes, finished with
/// `ended` as its `END` and open for reading: where a finished analysis's samples go so that
/// nothing holds them in memory and a saved project names the segment instead of the samples.
/// Deleted with the last column that reads it, as a transient's own segment is.
pub fn write_finished_segment(
    schema: &rspice_results_store::Schema,
    meta: &rspice_results_store::RunMeta,
    ended: rspice_results_store::RunStatus,
    write: impl FnOnce(
        &mut rspice_results_store::SegmentWriter<TemporaryIo>,
    ) -> Result<(), rspice_results_store::StoreError>,
) -> Result<Arc<StoredRun>, String> {
    let (path, io) = create_segment()?;
    let failed = |error: rspice_results_store::StoreError| {
        let _ = fs::remove_file(&path);
        format!("{}: {error}", path.display())
    };
    let mut writer =
        rspice_results_store::SegmentWriter::create(io, schema, meta).map_err(&failed)?;
    write(&mut writer).map_err(&failed)?;
    let (_, io) = writer.finish(ended).map_err(&failed)?;
    let reader = rspice_results_store::SegmentReader::open(
        Box::new(io.into_file()) as rspice_results::store_reader::SegmentBytes
    )
    .map_err(&failed)?;
    Ok(StoredRun::temporary(rspice_results::store_reader::StoreReader::new(reader), path).shared())
}

/// The segment at `path` that its run left without `END`, closed again on the rows it kept with
/// `status`: it then states its logical digest, read once here, so the run is kept and saved by
/// reference instead of being hashed and written sample by sample. `None` when it cannot be
/// closed (a volume with no room left for `END`) or holds no row, leaving it as it was.
pub(crate) fn close_recovered_segment(
    path: &Path,
    status: rspice_results_store::RunStatus,
) -> Option<rspice_results_store::SegmentReader<rspice_results::store_reader::SegmentBytes>> {
    let through = rspice_results_store::SegmentReader::open(FileIo::open(path).ok()?)
        .ok()?
        .x_range()?
        .1;
    let io = TemporaryIo::new(FileIo::open_writable(path).ok()?);
    #[cfg(any(test, feature = "test-support"))]
    let io = io.faulted_at(path);
    let writer = rspice_results_store::SegmentWriter::reopen(io, through).ok()?;
    let (_, io) = writer.finish(status).ok()?;
    rspice_results_store::SegmentReader::open(
        Box::new(io.into_file()) as rspice_results::store_reader::SegmentBytes
    )
    .ok()
}

/// A segment of this process's store folder, as its run writes it.
///
/// Nothing reads the segment once this process ends: the last waveform that reads it deletes
/// it, and the sweep deletes it when the process dies first. So it is never made durable, where a
/// segment in general is synced when its run ends (on macOS a full flush of the drive's cache,
/// which waits for every other process's writes too). A run kept with a project is made durable
/// when the project is saved.
pub struct TemporaryIo {
    file: FileIo,
    #[cfg(any(test, feature = "test-support"))]
    fault: Option<write_faults::Faulted>,
}

impl TemporaryIo {
    fn new(file: FileIo) -> Self {
        Self {
            file,
            #[cfg(any(test, feature = "test-support"))]
            fault: None,
        }
    }

    pub(crate) fn into_file(self) -> FileIo {
        self.file
    }

    /// The segment at `path` of a transient whose deck is titled `title`, written through the
    /// fault a test armed for that title, if one did.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn faulted_for(mut self, title: &str, path: &Path) -> Self {
        self.fault = write_faults::for_segment(title, path).map(write_faults::Faulted::new);
        self
    }

    /// The segment at `path` opened again, through the fault its run was written through: the
    /// volume is as full as the run left it.
    #[cfg(any(test, feature = "test-support"))]
    fn faulted_at(mut self, path: &Path) -> Self {
        self.fault = write_faults::at(path).map(write_faults::Faulted::new);
        self
    }
}

impl SegmentIo for TemporaryIo {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.file.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fault) = &self.fault {
            fault.write(offset, data.len())?;
        }
        self.file.write_at(offset, data)
    }

    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        self.file.truncate(len)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn size(&self) -> std::io::Result<u64> {
        self.file.size()
    }

    fn closing(&mut self) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(fault) = &mut self.fault {
            fault.closing = true;
        }
    }
}

/// A full volume, for tests: a write a segment makes past a set length is refused as the
/// operating system refuses one on a volume with no room left (`ENOSPC`), never by filling a
/// real disk. A fault is armed for the transients whose deck title holds a marker, so a test
/// faults its own run and no other test's running beside it.
#[cfg(any(test, feature = "test-support"))]
pub mod write_faults {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Where the volume fills.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct WriteFault {
        /// The segment's length past which a write is refused.
        pub past: u64,
        /// Whether the writes that close the segment still fit, as when the run's own rows
        /// filled the volume, or are refused too, as when another program took the last byte.
        pub closing_fits: bool,
    }

    /// A fault armed for the transients whose deck title holds `marker`, with the segments it
    /// was applied to.
    struct Arming {
        marker: String,
        fault: WriteFault,
        segments: Vec<PathBuf>,
    }

    static ARMED: Mutex<Vec<Arming>> = Mutex::new(Vec::new());

    fn armed() -> std::sync::MutexGuard<'static, Vec<Arming>> {
        ARMED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Fault the segment of every transient whose deck title holds `marker`, and the segment
    /// opened again to close it, until the guard drops.
    #[must_use]
    pub fn arm(marker: &str, fault: WriteFault) -> Armed {
        armed().push(Arming {
            marker: marker.to_owned(),
            fault,
            segments: Vec::new(),
        });
        Armed(marker.to_owned())
    }

    /// A fault armed by [`arm`], disarmed when dropped.
    pub struct Armed(String);

    impl Drop for Armed {
        fn drop(&mut self) {
            armed().retain(|arming| arming.marker != self.0);
        }
    }

    /// The fault armed for a transient titled `title`, remembered for its segment at `path`.
    pub(super) fn for_segment(title: &str, path: &Path) -> Option<WriteFault> {
        let mut armed = armed();
        let arming = armed
            .iter_mut()
            .find(|arming| title.contains(arming.marker.as_str()))?;
        arming.segments.push(path.to_path_buf());
        Some(arming.fault)
    }

    /// The fault the segment at `path` was written through.
    pub(super) fn at(path: &Path) -> Option<WriteFault> {
        armed()
            .iter()
            .find(|arming| arming.segments.iter().any(|segment| segment == path))
            .map(|arming| arming.fault)
    }

    /// A fault on one segment, which knows when its writer began closing it.
    pub(super) struct Faulted {
        fault: WriteFault,
        pub(super) closing: bool,
    }

    impl Faulted {
        pub(super) fn new(fault: WriteFault) -> Self {
            Self {
                fault,
                closing: false,
            }
        }

        pub(super) fn write(&self, offset: u64, len: usize) -> std::io::Result<()> {
            // Closing writes land where a refused chunk would have, below the fault, so a volume
            // with no room for them refuses them wherever they land.
            let fits = if self.closing {
                self.fault.closing_fits
            } else {
                offset.saturating_add(len as u64) <= self.fault.past
            };
            if fits {
                Ok(())
            } else {
                Err(std::io::ErrorKind::StorageFull.into())
            }
        }
    }
}

/// A finished segment its waveforms read from, deleted with the last of them
/// ([`StoredRun::temporary`]), and its columns and event signals.
pub use rspice_results::store_reader::{
    Segment as StoredRun, SegmentColumn as StoredColumn, SegmentEvents as StoredEventSignal,
};

#[cfg(test)]
pub(crate) mod tests;
