//! The disk watch around a run's segment: a preflight that refuses a run whose rows cannot fit
//! before it solves, a guard that pauses a run whose drive comes down to its reserve until there
//! is room again, and a watch that stops it cleanly, keeping every whole chunk, when the volume
//! fills while it runs.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rspice_core_base::result_sink::{
    EventChange, ResultSchema, ResultSink, RunMeta, RunStatus, SinkReceipt, SinkStop,
};

use crate::io::SegmentIo;
use crate::run_writer::RunIo;
use crate::sink::StoreSink;

/// Free bytes on the store's volume, asked when the run begins and before each write that grows
/// its segment; `None` when the host cannot say.
pub type FreeSpace = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// The least free space a segment keeps for closing once a write was refused. The writer asks for
/// more as the segment grows: its last event frames, summaries, index and `END`, which copies
/// every index entry ([`SegmentIo::reserve`]).
pub const CLOSING_RESERVE: u64 = 1 << 20;

/// The free space of the volume holding `dir`, as the operating system reports it to an
/// unprivileged writer.
///
/// A run writes many small pieces, and asking takes longer than most of them. An answer of more
/// than any drive takes in the time stands for some milliseconds.
#[cfg(any(unix, windows))]
pub fn volume_free_space(dir: &Path) -> FreeSpace {
    const AMPLE: u64 = 4 << 30;
    const STANDS: Duration = Duration::from_millis(20);
    let dir = dir.to_path_buf();
    let last = Mutex::new(None);
    Arc::new(move || {
        let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((asked, free)) = *last
            && Instant::elapsed(&asked) < STANDS
        {
            return Some(free);
        }
        let free = available_bytes(&dir);
        *last = (free.filter(|&free| free >= AMPLE)).map(|free| (Instant::now(), free));
        free
    })
}

/// Bytes an unprivileged writer may still use on the volume holding `path`.
#[cfg(unix)]
pub fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and outlives the call, and `stat` is a writable `statvfs`
    // that the call fills when it returns 0, the only case in which it is read.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0 {
            return None;
        }
        stat.assume_init()
    };
    #[allow(clippy::unnecessary_cast)]
    Some((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}

/// Bytes the calling user may still use on the volume holding `path`, quotas included.
#[cfg(windows)]
pub fn available_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    // A share's root is named with its trailing separator.
    if wide.last() != Some(&u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    let mut available = 0u64;
    // SAFETY: `wide` is NUL-terminated and outlives the call, `available` is a writable `u64` the
    // call fills when it succeeds, and the two totals it is not asked for are null.
    let succeeded = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (succeeded != 0).then_some(available)
}

/// Without a free-space query, the operating system's own refusal of a write is the stop.
#[cfg(not(any(unix, windows)))]
pub fn available_bytes(_path: &Path) -> Option<u64> {
    None
}

/// Whether the run a writer writes for was stopped: a paused writer asks it as it waits.
pub type Stopped = Arc<dyn Fn() -> bool + Send + Sync>;

/// How often a paused writer asks whether its run was stopped: well under what a person notices.
const PAUSE_POLL: Duration = Duration::from_millis(50);

/// A run's guard on the drive its results go to, shared by every writer of the run. When a write
/// would take the drive below the reserve, the run pauses: that writer waits, holding its rows,
/// and so does every other writer of the run at its next write, while the solvers wait on them.
/// Nothing is lost. [`DiskGuard::resume`] looks at the drive again; with
/// [`DiskGuard::rechecking_every`] a paused writer also looks by itself. A run stopped while it is
/// paused writes on, its writers no longer waiting, and stops as a run stops.
pub struct DiskGuard {
    free: FreeSpace,
    reserve: u64,
    recheck: Option<Duration>,
    said: Option<Box<dyn Fn(Option<u64>) + Send + Sync>>,
    /// The bytes free when the drive was last looked at, while the run is paused.
    paused: Mutex<Option<u64>>,
    changed: Condvar,
}

impl DiskGuard {
    /// A guard keeping `reserve` bytes free on the drive `free` reads.
    pub fn new(free: FreeSpace, reserve: u64) -> Self {
        Self {
            free,
            reserve,
            recheck: None,
            said: None,
            paused: Mutex::new(None),
            changed: Condvar::new(),
        }
    }

    /// Have a paused writer look at the drive again every `interval`, and write on once there is
    /// room: how a run with no one to press Resume waits, on the command line.
    #[must_use]
    pub fn rechecking_every(mut self, interval: Duration) -> Self {
        self.recheck = Some(interval);
        self
    }

    /// Tell `said` when the run pauses, with the bytes free, and when it writes on, with `None`.
    #[must_use]
    pub fn saying(mut self, said: impl Fn(Option<u64>) + Send + Sync + 'static) -> Self {
        self.said = Some(Box::new(said));
        self
    }

    /// The free space the run leaves on its drive.
    pub fn reserve(&self) -> u64 {
        self.reserve
    }

    /// The drive's free space, as the guard reads it.
    pub fn free_space(&self) -> FreeSpace {
        Arc::clone(&self.free)
    }

    /// The bytes the drive had free when it was last looked at, while the run is paused.
    pub fn paused(&self) -> Option<u64> {
        *self.lock()
    }

    /// Look at the drive again: the run writes on if it has room above the reserve, and stays
    /// paused, at what the drive has now, if not. Whether it writes on.
    pub fn resume(&self) -> bool {
        let mut paused = self.lock();
        paused.is_none() || self.look(&mut paused)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<u64>> {
        self.paused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Look at the drive while the run is paused; see [`Self::resume`].
    fn look(&self, paused: &mut Option<u64>) -> bool {
        match (self.free)() {
            Some(free) if free < self.reserve.saturating_add(CLOSING_RESERVE) => {
                *paused = Some(free);
                false
            }
            _ => {
                *paused = None;
                self.changed.notify_all();
                if let Some(said) = &self.said {
                    said(None);
                }
                true
            }
        }
    }

    /// Before a write that grows a segment by `grows` bytes, keeping `closing` bytes to close it:
    /// return at once while the drive has room for it above the reserve; else pause the run, and
    /// wait until it resumes with room for the write, or until `stopped` says it was stopped.
    pub(crate) fn wait_for_room(&self, grows: u64, closing: u64, stopped: &dyn Fn() -> bool) {
        let mut paused = self.lock();
        loop {
            if stopped() {
                return;
            }
            if paused.is_none() {
                match (self.free)() {
                    Some(free) if free < grows.saturating_add(closing.max(self.reserve)) => {
                        *paused = Some(free);
                        if let Some(said) = &self.said {
                            said(Some(free));
                        }
                    }
                    _ => return,
                }
            }
            let mut looked = Instant::now();
            while paused.is_some() && !stopped() {
                paused = self
                    .changed
                    .wait_timeout(paused, PAUSE_POLL)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                if let Some(every) = self.recheck
                    && paused.is_some()
                    && looked.elapsed() >= every
                {
                    looked = Instant::now();
                    self.look(&mut paused);
                }
            }
        }
    }
}

/// The bytes one run may keep in its results store, its plan's storage budget, and the bytes the
/// segments it writes hold so far: one count for the whole run, shared by every segment it writes,
/// whichever task writes it.
#[derive(Debug)]
pub struct StorageBudget {
    limit: u64,
    written: AtomicU64,
}

impl StorageBudget {
    /// A run's budget of `limit` bytes, with nothing written yet.
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            written: AtomicU64::new(0),
        })
    }

    /// The bytes the run may keep.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// The bytes the run's segments hold.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Count `bytes` more against the budget, or refuse them, counting nothing, when they would
    /// take it past its limit; the refusal says what was written. A segment closing is never
    /// refused: `refusable` is false for the writes that close it.
    fn take(&self, bytes: u64, refusable: bool) -> Result<(), u64> {
        self.written
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |written| {
                let after = written.saturating_add(bytes);
                (!refusable || after <= self.limit).then_some(after)
            })
            .map(drop)
    }

    /// Give back `bytes` a segment no longer holds.
    fn release(&self, bytes: u64) {
        let _ = self
            .written
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |written| {
                Some(written.saturating_sub(bytes))
            });
    }
}

/// A write the run's storage budget refused, carried through the segment's I/O error.
#[derive(Debug)]
pub(crate) struct BudgetRefusal {
    pub(crate) budget: u64,
    pub(crate) written: u64,
}

impl std::fmt::Display for BudgetRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the write would take the run's results past their {}-byte storage limit ({} bytes \
             written)",
            self.budget, self.written
        )
    }
}

impl std::error::Error for BudgetRefusal {}

/// A segment that keeps room on its volume for the segment to close: a write that grows it past
/// the free space less the reserve fails as storage full. The reserve is what the writer last
/// said closing can take ([`SegmentIo::reserve`]), and at least [`CLOSING_RESERVE`]. Where the
/// host cannot say how much is free, the segment holds the reserve itself: its file is kept that
/// much longer than the segment, and a write the volume will not make room for is refused. With a
/// run's [`StorageBudget`], every byte the segment grows by is counted against it, and a write
/// that would take the run past it fails as [`crate::StoreError::StorageBudget`]. Every write
/// after either refusal, and every write once the writer says it is closing, is the writer
/// closing the segment, which the reserve is for and the budget never refuses.
pub struct WatchedIo<I> {
    io: I,
    free: FreeSpace,
    budget: Option<Arc<StorageBudget>>,
    /// The run's guard on its drive, and whether the run was stopped.
    guard: Option<(Arc<DiskGuard>, Stopped)>,
    /// The bytes this segment has counted against the budget.
    counted: u64,
    /// A write was refused or the writer is closing the segment: nothing is refused any more.
    closing: bool,
    /// The bytes kept for closing.
    reserve: u64,
    /// Where the host cannot say what is free: the segment's length, the file past it being the
    /// reserve, held.
    held: Option<u64>,
}

impl<I> WatchedIo<I> {
    pub fn new(io: I, free: FreeSpace) -> Self {
        Self {
            io,
            free,
            budget: None,
            guard: None,
            counted: 0,
            closing: false,
            reserve: CLOSING_RESERVE,
            held: None,
        }
    }

    /// Count what the segment writes against `budget`, the run's, shared by its segments.
    #[must_use]
    pub fn with_budget(mut self, budget: Option<Arc<StorageBudget>>) -> Self {
        self.budget = budget;
        self
    }

    /// Pause the run at `guard`'s reserve rather than write past it, until it resumes or
    /// `stopped` says the run was stopped.
    #[must_use]
    pub fn with_guard(mut self, guard: Option<(Arc<DiskGuard>, Stopped)>) -> Self {
        self.guard = guard;
        self
    }

    /// The segment's own I/O.
    pub fn into_inner(self) -> I {
        self.io
    }
}

impl<I: SegmentIo> SegmentIo for WatchedIo<I> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.io.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let watched = !self.closing || self.budget.is_some() || self.held.is_some();
        let size = if watched { self.size()? } else { 0 };
        let end = offset + data.len() as u64;
        let grows = end.saturating_sub(size);
        if grows > 0 && watched {
            if !self.closing {
                if let Some((guard, stopped)) = &self.guard {
                    guard.wait_for_room(grows, self.reserve, &**stopped);
                }
                match (self.free)() {
                    Some(free) if free < grows.saturating_add(self.reserve) => {
                        self.closing = true;
                        return Err(std::io::ErrorKind::StorageFull.into());
                    }
                    Some(_) => {}
                    None => self.hold(size, end)?,
                }
            }
            if let Some(budget) = &self.budget {
                if let Err(written) = budget.take(grows, !self.closing) {
                    self.closing = true;
                    return Err(std::io::Error::other(BudgetRefusal {
                        budget: budget.limit(),
                        written,
                    }));
                }
                self.counted += grows;
            }
        }
        let written = self.io.write_at(offset, data);
        if written.is_ok()
            && let Some(held) = &mut self.held
        {
            *held = (*held).max(end);
        }
        if let Err(error) = &written {
            // The volume filled before the watch saw it: the writes closing the segment still try.
            if error.kind() == std::io::ErrorKind::StorageFull {
                self.closing = true;
            }
            // What the failed write did not grow the segment by is not the run's.
            if grows > 0
                && let Some(budget) = &self.budget
            {
                let grew = self
                    .io
                    .size()
                    .map_or(0, |after| after.saturating_sub(size))
                    .min(grows);
                budget.release(grows - grew);
                self.counted -= grows - grew;
            }
        }
        written
    }

    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        let size = self.size()?;
        self.io.truncate(len)?;
        if let Some(held) = &mut self.held {
            *held = len;
            // What was cut is gone, and the reserve is held again past the new end, zeroed; once
            // the segment is closing, its file ends with it.
            if !self.closing {
                let _ = self.io.truncate(len.saturating_add(self.reserve));
            }
        }
        // A segment cut back holds less: its provisional tail, overwritten and cut, is not kept.
        if let Some(budget) = &self.budget {
            let shrinks = size.saturating_sub(len).min(self.counted);
            budget.release(shrinks);
            self.counted -= shrinks;
        }
        Ok(())
    }

    fn closing(&mut self) {
        self.closing = true;
        self.io.closing();
    }

    fn reserve(&mut self, closing: u64) {
        self.reserve = closing.max(CLOSING_RESERVE);
        self.io.reserve(closing);
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.io.flush()
    }

    fn size(&self) -> std::io::Result<u64> {
        match self.held {
            Some(len) => Ok(len),
            None => self.io.size(),
        }
    }
}

impl<I: SegmentIo> WatchedIo<I> {
    /// Before a write that takes a segment of `size` bytes to `end`, on a host that cannot say
    /// what is free: make the file the reserve longer than `end`, or refuse the write as storage
    /// full when the volume will not, keeping the reserve already held for closing.
    fn hold(&mut self, size: u64, end: u64) -> std::io::Result<()> {
        let wanted = end.saturating_add(self.reserve);
        if self.io.size()? < wanted
            && let Err(error) = self.io.truncate(wanted)
        {
            if error.kind() != std::io::ErrorKind::StorageFull {
                return Err(error);
            }
            self.closing = true;
            return Err(error);
        }
        self.held.get_or_insert(size);
        Ok(())
    }
}

/// Told the bytes a run likely writes and the bytes free, when the first exceed the second but the
/// rows the run cannot avoid writing fit.
pub type SpaceWarning = Box<dyn FnMut(u64, u64) + Send>;

/// A store's sink with the disk preflight: when the run begins, the rows it cannot avoid writing
/// must fit in the free space, or the run is refused before it solves.
pub struct WatchedSink<I: RunIo> {
    inner: StoreSink<WatchedIo<I>>,
    free: FreeSpace,
    /// The fewest rows the run can write: no step is longer than its largest.
    rows_needed: f64,
    /// The rows it likely writes.
    rows_likely: f64,
    /// `(bytes needed, bytes free)` when the preflight refused the run.
    refused: Option<(u64, u64)>,
    warning: Option<SpaceWarning>,
}

impl<I: RunIo> WatchedSink<I> {
    /// `inner` with the preflight for a run that writes at least `rows_needed` rows and likely
    /// `rows_likely`.
    pub fn new(
        inner: StoreSink<WatchedIo<I>>,
        free: FreeSpace,
        rows_needed: f64,
        rows_likely: f64,
    ) -> Self {
        Self {
            inner,
            free,
            rows_needed,
            rows_likely,
            refused: None,
            warning: None,
        }
    }

    /// Tell `warning` when the run likely writes more than the volume holds.
    #[must_use]
    pub fn with_space_warning(mut self, warning: SpaceWarning) -> Self {
        self.warning = Some(warning);
        self
    }

    /// Bytes `rows` rows of `slots` values take in a segment at most: every value uncompressed,
    /// plus 3.5 % for frames, indexes and summaries.
    pub fn bytes(rows: f64, slots: usize) -> u64 {
        let bytes = (rows.max(1.0) * (slots as f64 + 1.0) * 8.0 * 1.035).ceil();
        if bytes.is_finite() && bytes < u64::MAX as f64 {
            bytes as u64
        } else {
            u64::MAX
        }
    }

    /// `(bytes needed, bytes free)` when the preflight refused the run before it began.
    pub fn refused(&self) -> Option<(u64, u64)> {
        self.refused
    }

    /// The fewest rows the run can write.
    pub fn rows_needed(&self) -> f64 {
        self.rows_needed
    }

    /// [`StoreSink::end_unless`]: the run ends, unless `stopped` says it was stopped while its
    /// segment closes.
    pub fn end_unless(
        &mut self,
        status: RunStatus,
        stopped: &dyn Fn() -> bool,
    ) -> Result<SinkReceipt, SinkStop> {
        self.inner.end_unless(status, stopped)
    }

    /// The store's sink and the free space it was watched against.
    pub fn into_parts(self) -> (StoreSink<WatchedIo<I>>, FreeSpace) {
        (self.inner, self.free)
    }
}

impl<I: RunIo> ResultSink for WatchedSink<I> {
    fn begin(&mut self, schema: &ResultSchema, meta: &RunMeta) -> Result<(), SinkStop> {
        if let Some(free) = (self.free)() {
            let needed = Self::bytes(self.rows_needed, schema.slots());
            if needed > free {
                self.refused = Some((needed, free));
                return Err(SinkStop::DiskFull {
                    needed: Some(needed),
                    available: Some(free),
                });
            }
            let likely = Self::bytes(self.rows_likely, schema.slots());
            if likely > free
                && let Some(warning) = &mut self.warning
            {
                warning(likely, free);
            }
        }
        self.inner.begin(schema, meta)
    }

    #[inline]
    fn row(&mut self, x: f64, values: &[f64]) -> Result<(), SinkStop> {
        self.inner.row(x, values)
    }

    fn amend_open_row(&mut self, row: u64, column: u32, value: f64) -> Result<(), SinkStop> {
        self.inner.amend_open_row(row, column, value)
    }

    fn events(&mut self, changes: &[EventChange]) -> Result<(), SinkStop> {
        self.inner.events(changes)
    }

    fn end(&mut self, status: RunStatus) -> Result<SinkReceipt, SinkStop> {
        self.inner.end(status)
    }

    fn restart(&mut self) -> Result<(), SinkStop> {
        self.inner.restart()
    }
}
