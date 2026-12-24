//! A closed store on its way to the disk while its run's outputs are written.
//!
//! A run ends with several forced writes: the segment's, the manifest's and the output's. Each
//! waits for the device, so made one after another they are most of a short run. Here the segment
//! and the staged manifest are flushed at once, beside the output, which waits for both only
//! before it replaces an earlier one ([`Settling::wait`]).

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::{Builder, JoinHandle};

use rspice_results_store::{FileIo, SegmentIo, StagedManifest, StoreDir, StoreError};

/// The file a run writes its segment to.
pub(super) struct SegmentFile {
    io: FileIo,
    /// A handle of its own to flush a new store's segment by once it is closed: a flush holds up
    /// every read through the handle it is made by.
    flushed_by: Option<File>,
}

impl SegmentFile {
    /// The empty file of a new store's segment. Its writer flushes only as it closes the segment
    /// or gives up on it, and those flushes are left to [`Settling`]. Until then nothing but the
    /// run reads the store: it is under its private name, and a run that finds it there after a
    /// crash deletes it.
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let io = FileIo::create(path)?;
        // Opened now, while the file is empty: a virus scanner reads a file that was written
        // before it lets another handle open it.
        let flushed_by = std::fs::OpenOptions::new().write(true).open(path)?;
        Ok(Self {
            io,
            flushed_by: Some(flushed_by),
        })
    }

    /// The segment at `path`, which a resumed run appends to. It holds an earlier run's rows
    /// under the name readers know, so its writer's flushes are made when it asks for them.
    pub(super) fn reopen(path: &Path) -> io::Result<Self> {
        Ok(Self {
            io: FileIo::open_writable(path)?,
            flushed_by: None,
        })
    }

    /// The closed segment, and the handle to flush it by when that is still to be done.
    pub(super) fn into_parts(self) -> (FileIo, Option<File>) {
        (self.io, self.flushed_by)
    }
}

impl SegmentIo for SegmentFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.io.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.io.write_at(offset, data)
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.io.truncate(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.flushed_by {
            Some(_) => Ok(()),
            None => self.io.flush(),
        }
    }

    fn size(&self) -> io::Result<u64> {
        self.io.size()
    }
}

/// What of a store could not be made durable.
#[derive(Debug, Clone)]
pub(super) enum Unsettled {
    Segment(StoreError),
    Manifest(StoreError),
}

/// A new store being made durable on a thread of its own: its segment, and then the manifest that
/// names it.
pub(super) struct Settling {
    thread: Mutex<Option<JoinHandle<Result<(), Unsettled>>>>,
    outcome: OnceLock<Result<(), Unsettled>>,
}

struct Work {
    segment: File,
    store: StoreDir,
    manifest: StagedManifest,
    /// The flush of the segment fails so, when a test says it does.
    #[cfg(test)]
    fails: Option<io::ErrorKind>,
}

impl Settling {
    /// Start to make the closed segment that `segment` has open durable, and `manifest`, staged
    /// in `store`, which then takes its place there.
    pub(super) fn start(segment: File, store: StoreDir, manifest: StagedManifest) -> Self {
        let work = Arc::new(Work {
            segment,
            store,
            manifest,
            #[cfg(test)]
            fails: super::tests::FLUSH_FAILS.with(std::cell::Cell::get),
        });
        let threads = Arc::clone(&work);
        let outcome = OnceLock::new();
        let thread = match Builder::new()
            .name("results store settling".into())
            .spawn(move || threads.run())
        {
            Ok(thread) => Some(thread),
            // A host with no thread to spare: the run waits here.
            Err(_) => {
                let _ = outcome.set(work.run());
                None
            }
        };
        Self {
            thread: Mutex::new(thread),
            outcome,
        }
    }

    /// Wait until the store is durable, or could not be made so. No file of it is open here
    /// after this.
    pub(super) fn wait(&self) -> Result<(), Unsettled> {
        let joined = || {
            let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
            thread.take().map_or(Ok(()), |thread| {
                thread
                    .join()
                    .unwrap_or_else(|_| Err(Unsettled::Segment(panicked())))
            })
        };
        self.outcome.get_or_init(joined).clone()
    }
}

impl Work {
    fn run(&self) -> Result<(), Unsettled> {
        let (segment, manifest) = std::thread::scope(|scope| {
            let manifest = Builder::new().spawn_scoped(scope, || self.manifest.sync());
            let segment = self.flush_segment();
            let manifest = match manifest {
                Ok(thread) => thread.join().unwrap_or_else(|_| Err(panicked())),
                Err(_) => self.manifest.sync(),
            };
            (segment, manifest)
        });
        segment.map_err(|error| Unsettled::Segment(error.into()))?;
        // The manifest names the segment, so it is put in place only now.
        manifest
            .and_then(|()| self.store.commit_manifest(&self.manifest))
            .map_err(Unsettled::Manifest)
    }

    fn flush_segment(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(kind) = self.fails {
            return Err(kind.into());
        }
        self.segment.sync_all()
    }
}

fn panicked() -> StoreError {
    StoreError::Io {
        kind: io::ErrorKind::Other,
        message: "the thread that flushes the results store panicked".into(),
    }
}
