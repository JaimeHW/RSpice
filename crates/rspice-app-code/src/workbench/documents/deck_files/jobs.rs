//! One outstanding request per editor operation. The application starts
//! workers and polls them on frame wake. A host without a frame loop (CLI
//! or a headless test) executes the same operation inline.

use super::{Landed, MessageCatalog, MessageId, ReadAway, reads_away};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

type Work = Box<dyn FnOnce() + Send>;

/// Keep rapid open, discard and retry sequences bounded even on a blocked
/// network share. The frame neither waits for a slot nor runs the job.
fn queue(work: Work) -> Result<(), Work> {
    use std::sync::{Mutex, OnceLock, mpsc};
    static SEND: OnceLock<mpsc::SyncSender<Work>> = OnceLock::new();
    let send = SEND.get_or_init(|| {
        let (send, receive) = mpsc::sync_channel::<Work>(16);
        let receive = Arc::new(Mutex::new(receive));
        for index in 0..3 {
            let receive = receive.clone();
            let _ = std::thread::Builder::new()
                .name(format!("deck-io-{index}"))
                .spawn(move || {
                    loop {
                        let next = receive
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .recv();
                        let Ok(task) = next else { return };
                        // A panicking task disconnects its receiver. Wake the
                        // frame to surface that failure and reuse the worker.
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
                        if let Some(wake) = super::DECK_READ_WAKER.get() {
                            wake();
                        }
                    }
                });
        }
        send
    });
    send.try_send(work).map_err(|error| match error {
        mpsc::TrySendError::Full(work) | mpsc::TrySendError::Disconnected(work) => work,
    })
}

/// A discarded private recovery file must never be offered again. If
/// there are no worker slots left, finish this small local removal here.
pub(super) fn cleanup(work: impl FnOnce() + Send + 'static) {
    if !reads_away() {
        work();
    } else if let Err(work) = queue(Box::new(work)) {
        work();
    }
}

/// Why a file job gave no result: it was cancelled, or it failed for the
/// reason its sentence gives. A cancel is told apart by its kind, so no
/// change of wording can make one look like a failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobError {
    /// So many files are being read and written that it could not start.
    Busy,
    Cancelled,
    /// The worker running it stopped before it gave a result.
    Stopped,
    Failed(String),
}

impl JobError {
    /// What to tell the user.
    #[must_use]
    pub fn text(self, messages: MessageCatalog) -> String {
        match self {
            Self::Busy => messages.text(MessageId::NetlistFileWorkersBusy),
            Self::Cancelled => messages.text(MessageId::NetlistFileWorkCancelled),
            Self::Stopped => messages.text(MessageId::NetlistFileWorkStopped),
            Self::Failed(why) => why,
        }
    }
}

impl From<String> for JobError {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

impl From<&str> for JobError {
    fn from(why: &str) -> Self {
        Self::Failed(why.to_owned())
    }
}

#[derive(Debug, Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn check(&self) -> Result<(), JobError> {
        if self.0.load(Ordering::Acquire) {
            return Err(JobError::Cancelled);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Job<T> {
    read: ReadAway<Result<T, JobError>>,
    cancel: Cancel,
}

impl<T> Clone for Job<T> {
    fn clone(&self) -> Self {
        Self {
            read: self.read.clone(),
            cancel: self.cancel.clone(),
        }
    }
}

impl<T: Send + 'static> Job<T> {
    pub fn start(
        task: impl FnOnce(Cancel) -> Result<T, JobError> + Send + 'static,
    ) -> Result<Self, JobError> {
        let cancel = Cancel::default();
        let flag = cancel.clone();
        let (send, receive) = std::sync::mpsc::channel();
        if reads_away() {
            #[cfg(any(test, feature = "test-support"))]
            let block = BLOCK.take();
            #[cfg(any(test, feature = "test-support"))]
            let held = block.is_some();
            #[cfg(any(test, feature = "test-support"))]
            let memory = super::super::deck_memory::assumed_machine_memory();
            let work: Work = Box::new(move || {
                #[cfg(any(test, feature = "test-support"))]
                {
                    super::super::deck_memory::assume_machine_memory_here(memory);
                    if let Some(block) = block {
                        let _ = block.recv_timeout(std::time::Duration::from_secs(20));
                    }
                }
                let result = flag.check().and_then(|()| task(flag));
                let _ = send.send(result);
            });
            // A job a test holds waits on its own thread: held on one of the
            // workers every test in the process shares, it would leave the
            // other tests' jobs no worker and, once the queue fills, refuse
            // them as busy.
            #[cfg(any(test, feature = "test-support"))]
            let work = if held {
                std::thread::Builder::new()
                    .name("deck-io-held".to_owned())
                    .spawn(move || {
                        work();
                        // Woken as a worker wakes the frame after its job.
                        if let Some(wake) = super::DECK_READ_WAKER.get() {
                            wake();
                        }
                    })
                    .map_err(|_| JobError::Busy)?;
                None
            } else {
                Some(work)
            };
            #[cfg(not(any(test, feature = "test-support")))]
            let work = Some(work);
            if let Some(work) = work {
                queue(work).map_err(|_| JobError::Busy)?;
            }
        } else {
            let _ = send.send(task(flag));
        }
        let read = ReadAway(Arc::new(std::sync::Mutex::new(receive)));
        Ok(Self { read, cancel })
    }

    pub fn cancel(&self) {
        self.cancel.0.store(true, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.0.load(Ordering::Acquire)
    }

    pub fn poll(&self) -> Option<Result<T, JobError>> {
        match self.read.landed(false) {
            Landed::Read(result) => Some(result),
            Landed::Reading => None,
            Landed::Lost => Some(Err(JobError::Stopped)),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static BLOCK: std::cell::Cell<Option<std::sync::mpsc::Receiver<()>>> = const { std::cell::Cell::new(None) };
}

/// Hold the very next file task started from this test thread until the
/// returned handle drops. Other editors and parallel tests are unaffected.
#[cfg(any(test, feature = "test-support"))]
pub fn hold_next_file_task() -> std::sync::mpsc::Sender<()> {
    let (send, receive) = std::sync::mpsc::channel();
    BLOCK.set(Some(receive));
    send
}
