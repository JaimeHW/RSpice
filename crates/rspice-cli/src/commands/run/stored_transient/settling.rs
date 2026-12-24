//! A closed store on its way to the disk while its run's outputs are written.
//!
//! The rows of a run that saves a checkpoint are to be on the disk before it: a run resumed from
//! it goes on from them. Its segment and the staged manifest are flushed at once, beside the
//! output, which waits for both only before it replaces an earlier one ([`Settling::wait`]). A
//! long run's segment is mostly on the disk by then: it is flushed beside the run as it grows.
//!
//! Any other run leaves its store to the system, as it does its output
//! ([`Durability::WithSystem`]): another run gives both again. A store such a run deletes gets no
//! manifest either, unless the run turns out to need it ([`Settling::keep`]). It is flushed then:
//! something has gone wrong with the run's storage.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};

use rspice_output::{Durability, EarlyFlush};
use rspice_results_store::{FileIo, SegmentIo, StagedManifest, StoreDir, StoreError};

use super::Fate;

/// The file a run writes its segment to.
pub(super) struct SegmentFile {
    io: FileIo,
    flushes: Flushes,
}

/// What forces a run's segment to the disk.
enum Flushes {
    /// The segment's writer, when it asks for it.
    Writer,
    /// [`Settling`], once the segment is closed.
    Settling(SegmentFlush),
    /// Nothing: the run deletes the segment.
    Nothing,
}

/// The flush of a new store's segment.
pub(super) struct SegmentFlush {
    /// The flushes beside the run as the segment grows, when the run is to keep it.
    growing: Option<EarlyFlush>,
    /// A handle of its own to flush the closed segment by: a flush holds up every read through
    /// the handle it is made by. `None` where the segment is left to the system.
    by: Option<File>,
}

impl SegmentFlush {
    /// Make every byte of the segment as durable as it is to be.
    fn finish(&mut self) -> io::Result<()> {
        if let Some(growing) = &mut self.growing {
            growing.finish()?;
        }
        self.by.as_ref().map_or(Ok(()), File::sync_all)
    }
}

impl SegmentFile {
    /// The empty file of a new store's segment, whose run leaves it to `fate` and wants it as
    /// durable as `kept` when it keeps it. Its writer flushes only as it closes the segment or
    /// gives up on it, and those flushes are left to [`Settling`]. Until then nothing but the run
    /// reads the store: it is under its private name, and a run that finds it there after a crash
    /// deletes it.
    pub(super) fn create(path: &Path, fate: Fate, kept: Durability) -> io::Result<Self> {
        let io = FileIo::create(path)?;
        // Opened now, while the file is empty: a virus scanner reads a file that was written
        // before it lets another handle open it.
        let handle = || std::fs::OpenOptions::new().write(true).open(path);
        let flushes = match (fate, kept) {
            (Fate::Deleted, _) => Flushes::Nothing,
            (Fate::Kept, Durability::WithSystem) => Flushes::Settling(SegmentFlush {
                growing: None,
                by: None,
            }),
            (Fate::Kept, Durability::OnDisk) => {
                let by = handle()?;
                Flushes::Settling(SegmentFlush {
                    growing: Some(EarlyFlush::by(by.try_clone()?)),
                    by: Some(by),
                })
            }
            (Fate::KeptIfOutputsFail, _) => Flushes::Settling(SegmentFlush {
                growing: None,
                by: Some(handle()?),
            }),
        };
        Ok(Self { io, flushes })
    }

    /// The segment at `path`, which a resumed run appends to. It holds an earlier run's rows
    /// under the name readers know, so its writer's flushes are made when it asks for them.
    pub(super) fn reopen(path: &Path) -> io::Result<Self> {
        Ok(Self {
            io: FileIo::open_writable(path)?,
            flushes: Flushes::Writer,
        })
    }

    /// The closed segment, and its flush when that is still to be made.
    pub(super) fn into_parts(self) -> (FileIo, Option<SegmentFlush>) {
        let flush = match self.flushes {
            Flushes::Settling(flush) => Some(flush),
            Flushes::Writer | Flushes::Nothing => None,
        };
        (self.io, flush)
    }
}

impl SegmentIo for SegmentFile {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.io.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.io.write_at(offset, data)?;
        if let Flushes::Settling(SegmentFlush {
            growing: Some(growing),
            ..
        }) = &mut self.flushes
        {
            growing.wrote(data.len());
        }
        Ok(())
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.io.truncate(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.flushes {
            Flushes::Writer => self.io.flush(),
            Flushes::Settling(_) | Flushes::Nothing => Ok(()),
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

/// A new store being made as durable as it is to be, where it takes the disk on a thread of its
/// own: its segment, and then the manifest that names it.
pub(super) struct Settling(Mutex<Progress>);

enum Progress {
    /// Not begun: the run means to delete the store.
    HeldBack(Work),
    UnderWay(JoinHandle<Result<(), Unsettled>>),
    Over(Result<(), Unsettled>),
}

/// The files a closed store still has to put on the disk, or in their place.
struct Work {
    /// Whether the segment and its manifest are to be on the disk.
    durability: Durability,
    segment: Mutex<SegmentFlush>,
    store: StoreDir,
    manifest: StagedManifest,
    /// The flush of the segment fails so, when a test says it does.
    #[cfg(test)]
    fails: Option<io::ErrorKind>,
}

impl Settling {
    /// The closed segment that `segment` flushes, and `manifest`, staged in `store`, which takes
    /// its place there once both are durable. That begins now, unless the store's `fate` is to be
    /// deleted.
    pub(super) fn start(
        segment: SegmentFlush,
        store: StoreDir,
        manifest: StagedManifest,
        fate: Fate,
    ) -> Self {
        let work = Work {
            durability: match segment.by {
                Some(_) => Durability::OnDisk,
                None => Durability::WithSystem,
            },
            segment: Mutex::new(segment),
            store,
            manifest,
            #[cfg(test)]
            fails: super::tests::FLUSH_FAILS.with(std::cell::Cell::get),
        };
        Self(Mutex::new(match fate {
            Fate::Kept => work.begin(),
            Fate::KeptIfOutputsFail | Fate::Deleted => Progress::HeldBack(work),
        }))
    }

    /// The run keeps the store after all: begin what was held back.
    pub(super) fn keep(&self) {
        let mut progress = self.progress();
        *progress = match std::mem::replace(&mut *progress, Progress::Over(Ok(()))) {
            Progress::HeldBack(work) => work.begin(),
            begun => begun,
        };
    }

    /// Wait until a store the run keeps is durable, or could not be made so. No file of it is
    /// open here after this. There is nothing to wait for in a store the run deletes.
    pub(super) fn wait(&self) -> Result<(), Unsettled> {
        let mut progress = self.progress();
        let (now, outcome) = match std::mem::replace(&mut *progress, Progress::Over(Ok(()))) {
            Progress::HeldBack(work) => (Progress::HeldBack(work), Ok(())),
            Progress::UnderWay(thread) => {
                let outcome = thread
                    .join()
                    .unwrap_or_else(|_| Err(Unsettled::Segment(panicked())));
                (Progress::Over(outcome.clone()), outcome)
            }
            Progress::Over(outcome) => (Progress::Over(outcome.clone()), outcome),
        };
        *progress = now;
        outcome
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Work {
    /// Make the store as durable as it is to be, on a thread of its own where that takes the disk.
    fn begin(self) -> Progress {
        if self.durability == Durability::WithSystem {
            return Progress::Over(self.name_segment());
        }
        let work = Arc::new(self);
        let threads = Arc::clone(&work);
        match Builder::new()
            .name("results store settling".into())
            .spawn(move || threads.run())
        {
            Ok(thread) => Progress::UnderWay(thread),
            // A host with no thread to spare: the run waits here.
            Err(_) => Progress::Over(work.run()),
        }
    }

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
        manifest.map_err(Unsettled::Manifest)?;
        self.name_segment()
    }

    /// Put the manifest in place. It names the segment, so this comes last.
    fn name_segment(&self) -> Result<(), Unsettled> {
        (self.store.commit_manifest(&self.manifest)).map_err(Unsettled::Manifest)
    }

    fn flush_segment(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(kind) = self.fails {
            return Err(kind.into());
        }
        let mut segment = self.segment.lock().unwrap_or_else(PoisonError::into_inner);
        segment.finish()
    }
}

fn panicked() -> StoreError {
    StoreError::Io {
        kind: io::ErrorKind::Other,
        message: "the thread that flushes the results store panicked".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A segment some of whose bytes the disk lost as it grew is not durable, though the flush
    /// that follows finds nothing wrong.
    #[test]
    fn a_flush_that_failed_as_the_segment_grew_fails_the_segment() {
        let path = std::env::temp_dir().join(format!("rspice-segment-{}", std::process::id()));
        let mut flush = SegmentFlush {
            growing: Some(EarlyFlush::failed(io::Error::other("lost bytes"))),
            by: Some(File::create(&path).unwrap()),
        };
        assert_eq!(flush.finish().unwrap_err().to_string(), "lost bytes");
        drop(flush);
        std::fs::remove_file(path).unwrap();
    }
}
