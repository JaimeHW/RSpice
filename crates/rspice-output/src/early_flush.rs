//! Writing a growing file to the disk while its writer is still at work.
//!
//! A large file otherwise sits in the system's cache until its last byte is written, and the
//! writer then waits for all of it. The flush that makes the file durable is still the one that
//! follows the last write and covers the whole file; most of the bytes are on the disk by then.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

/// Bytes that gather in the cache before a flush is worth its cost. A smaller file is flushed
/// once, at its end.
const PENDING_BYTES: usize = 8 << 20;

/// The flushes that run beside a growing file's writer, on a thread of their own that the first
/// [`PENDING_BYTES`] start. The writer never waits for one: while the disk is at the last, the
/// bytes written gather for the next.
#[derive(Debug)]
pub struct EarlyFlush {
    /// Bytes written since a flush was last asked for.
    pending: usize,
    state: State,
}

#[derive(Debug)]
enum State {
    /// Nothing was flushed yet.
    Waiting(Handle),
    Started(Flusher),
    /// Without a thread the flush at the end does all the work.
    Ended,
}

/// A handle to flush the file by that its writer does not write through: a flush holds up the
/// writes made through the same handle.
#[derive(Debug)]
enum Handle {
    Open(File),
    At(PathBuf),
}

#[derive(Debug)]
struct Flusher {
    /// Holds no request: one is taken only while the thread waits for it, so that a slow disk is
    /// never behind by more than the flush it is at.
    requests: SyncSender<()>,
    thread: JoinHandle<io::Result<()>>,
}

impl EarlyFlush {
    /// Flushes of the file at `path`, which the flushing thread opens.
    pub fn at(path: PathBuf) -> Self {
        Self::waiting(Handle::At(path))
    }

    /// Flushes made by `file`, open for writing, which the file's writer must not write through.
    pub fn by(file: File) -> Self {
        Self::waiting(Handle::Open(file))
    }

    /// No flushes, for a file its writer leaves to the system.
    pub(crate) fn never() -> Self {
        Self {
            pending: 0,
            state: State::Ended,
        }
    }

    fn waiting(handle: Handle) -> Self {
        Self {
            pending: 0,
            state: State::Waiting(handle),
        }
    }

    /// Count `bytes` written to the file, and have them flushed when enough are waiting.
    #[inline]
    pub fn wrote(&mut self, bytes: usize) {
        self.pending += bytes;
        if self.pending >= PENDING_BYTES {
            self.request();
        }
    }

    fn request(&mut self) {
        let taken = match &self.state {
            State::Started(flusher) => flusher.requests.try_send(()).is_ok(),
            State::Ended => true,
            State::Waiting(_) => {
                if let State::Waiting(handle) = std::mem::replace(&mut self.state, State::Ended)
                    && let Some(flusher) = Flusher::start(handle)
                {
                    self.state = State::Started(flusher);
                }
                true
            }
        };
        if taken {
            self.pending = 0;
        }
    }

    /// Wait for the flush under way, let go of the file and report a flush that failed. Nothing
    /// is flushed after this.
    ///
    /// The system may report lost bytes to one flush only, so a failure here is a failure of the
    /// file even when the flush after it succeeds.
    pub fn finish(&mut self) -> io::Result<()> {
        let State::Started(Flusher { requests, thread }) =
            std::mem::replace(&mut self.state, State::Ended)
        else {
            return Ok(());
        };
        drop(requests);
        thread.join().unwrap_or_else(|_| {
            Err(io::Error::other(
                "the thread that flushes a growing file stopped unexpectedly",
            ))
        })
    }

    /// Flushes of which one has failed with `error`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn failed(error: io::Error) -> Self {
        let (requests, _) = mpsc::sync_channel(0);
        Self {
            pending: 0,
            state: State::Started(Flusher {
                requests,
                thread: thread::spawn(move || Err(error)),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn has_started(&self) -> bool {
        matches!(self.state, State::Started(_))
    }
}

impl Drop for EarlyFlush {
    /// The file is open here no longer than this. It is abandoned, and with it whatever a flush
    /// had to say about it.
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

impl Flusher {
    /// Flush by `handle` now and at every request. `None` when the host has no thread to spare.
    fn start(handle: Handle) -> Option<Self> {
        let (requests, asked) = mpsc::sync_channel(0);
        let thread = thread::Builder::new()
            .name("early flush".to_owned())
            .spawn(move || {
                let file = match handle {
                    Handle::Open(file) => file,
                    Handle::At(path) => match OpenOptions::new().write(true).open(path) {
                        Ok(file) => file,
                        // The flush at the end does all the work.
                        Err(_) => return Ok(()),
                    },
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
