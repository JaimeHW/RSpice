//! Curves solved off the caller's thread, on the pool every run shares.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::{CurveKey, CurveRequest, CurveRunError, CurveSet};

type Answer = Result<CurveSet, CurveRunError>;

/// One request's curves, solving on the pool of task threads every run of
/// the process shares, so curves and runs share the machine's cores rather
/// than each making threads of its own. Dropping the job cancels it.
pub struct CurveJob {
    key: CurveKey,
    abort: Arc<AtomicBool>,
    answer: Arc<Mutex<Option<Answer>>>,
}

impl CurveJob {
    /// Start solving `request`. `wake` is called once, from the solving
    /// thread, when the answer is ready: a view asks for its next frame.
    pub fn start(request: CurveRequest, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let key = request.key();
        let abort = Arc::new(AtomicBool::new(false));
        let answer = Arc::new(Mutex::new(None));
        let job = Self {
            key,
            abort: Arc::clone(&abort),
            answer: Arc::clone(&answer),
        };
        let solve = move || {
            let outcome = super::run(&request, &abort);
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            wake();
        };
        match crate::runner::shared_task_pool() {
            Ok(pool) => pool.spawn(solve),
            Err(error) => {
                *job.answer.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(Err(CurveRunError::Request(error.to_string())));
            }
        }
        job
    }

    /// The request this job answers.
    #[must_use]
    pub fn key(&self) -> &CurveKey {
        &self.key
    }

    /// Stop the solves under way. The job then answers
    /// [`CurveRunError::Cancelled`], unless it had already finished.
    pub fn cancel(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.abort.load(Ordering::Relaxed)
    }

    /// The answer, once it is ready; `None` while the job is solving. The
    /// answer is handed over once.
    pub fn take(&self) -> Option<Answer> {
        self.answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl std::fmt::Debug for CurveJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CurveJob")
            .field("key", &self.key)
            .field("cancelled", &self.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl Drop for CurveJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
