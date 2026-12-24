//! Writing a growing stage to the disk while its writer is still at work.
//!
//! A large artifact otherwise sits in the system's cache until its last byte is written, and the
//! writer then waits for all of it. The flush that makes a stage durable is still the one that
//! follows the last write and covers the whole file; most of the bytes are on the disk by then.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

/// Bytes that gather in the cache before a flush is worth its cost. A smaller artifact is flushed
/// once, at its end.
const PENDING_BYTES: usize = 8 << 20;

/// The flushes that run beside a stage's writer.
#[derive(Debug, Default)]
pub(crate) struct EarlyFlush {
    /// Bytes written since a flush was last asked for.
    pending: usize,
    flusher: Option<Flusher>,
}

#[derive(Debug)]
struct Flusher {
    /// Holds no request: one is taken only while the thread waits for it, so that a slow disk is
    /// never behind by more than the flush it is at.
    requests: SyncSender<()>,
    thread: JoinHandle<io::Result<()>>,
}

impl EarlyFlush {
    /// Count `bytes` written to `stage`, and have them flushed when enough are waiting.
    pub(crate) fn wrote(&mut self, stage: &Path, bytes: usize) {
        self.pending += bytes;
        if self.pending < PENDING_BYTES {
            return;
        }
        let taken = match &self.flusher {
            Some(flusher) => flusher.requests.try_send(()).is_ok(),
            None => {
                self.flusher = Flusher::start(stage);
                true
            }
        };
        if taken {
            self.pending = 0;
        }
    }

    /// Wait for the flush under way, close the stage and report a flush that failed.
    ///
    /// The system may report lost bytes to one flush only, so a failure here is a failure of the
    /// artifact even when the flush after it succeeds.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        let Some(Flusher { requests, thread }) = self.flusher.take() else {
            return Ok(());
        };
        drop(requests);
        thread.join().unwrap_or_else(|_| {
            Err(io::Error::other(
                "the thread that flushes a staged artifact stopped unexpectedly",
            ))
        })
    }

    /// Flushes of which one has failed with `error`.
    #[cfg(test)]
    pub(crate) fn failed(error: io::Error) -> Self {
        let (requests, _) = mpsc::sync_channel(0);
        Self {
            pending: 0,
            flusher: Some(Flusher {
                requests,
                thread: thread::spawn(move || Err(error)),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_started(&self) -> bool {
        self.flusher.is_some()
    }
}

impl Flusher {
    /// Flush `stage` now and at every request. Without a thread, or a second handle to the stage,
    /// the flush at the end does all the work.
    fn start(stage: &Path) -> Option<Self> {
        let (requests, asked) = mpsc::sync_channel(0);
        let stage = stage.to_path_buf();
        let thread = thread::Builder::new()
            .name("rspice-output-flush".to_owned())
            .spawn(move || {
                // A flush holds up the writes made through the same handle.
                let Ok(file) = OpenOptions::new().write(true).open(stage) else {
                    return Ok(());
                };
                loop {
                    file.sync_data()?;
                    if asked.recv().is_err() {
                        return Ok(());
                    }
                }
            })
            .ok()?;
        Some(Self { requests, thread })
    }
}
