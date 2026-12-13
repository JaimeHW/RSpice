//! Curves solved off the caller's thread, on the pool every run shares.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::{CurveKey, CurveRequest, CurveRunError, CurveSet, FitOutcome, FitRequest, FitStep};

type Answer = Result<CurveSet, CurveRunError>;
type Fitted = Result<FitOutcome, CurveRunError>;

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

/// A fit, run on the pool of task threads every run of the process shares.
/// Dropping the job stops it.
pub struct FitJob {
    abort: Arc<AtomicBool>,
    step: Arc<Mutex<Option<FitStep>>>,
    answer: Arc<Mutex<Option<Fitted>>>,
}

impl FitJob {
    /// Start fitting `request`. `wake` is called from the fitting thread
    /// each time the error falls, and once when the answer is ready.
    pub fn start(request: FitRequest, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let abort = Arc::new(AtomicBool::new(false));
        let step = Arc::new(Mutex::new(None));
        let answer = Arc::new(Mutex::new(None));
        let job = Self {
            abort: Arc::clone(&abort),
            step: Arc::clone(&step),
            answer: Arc::clone(&answer),
        };
        let fit = move || {
            let mut fell = |now: &FitStep| {
                *step.lock().unwrap_or_else(PoisonError::into_inner) = Some(now.clone());
                wake();
            };
            let outcome = super::fit(&request, &abort, &mut fell);
            *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
            wake();
        };
        match crate::runner::shared_task_pool() {
            Ok(pool) => pool.spawn(fit),
            Err(error) => {
                *job.answer.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some(Err(CurveRunError::Request(error.to_string())));
            }
        }
        job
    }

    /// Stop the fit. The job then answers [`CurveRunError::Cancelled`],
    /// unless it had already finished.
    pub fn cancel(&self) {
        self.abort.store(true, Ordering::Relaxed);
    }

    /// The fit as it stood when the error last fell, once.
    pub fn step(&self) -> Option<FitStep> {
        self.step
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// The answer, once it is ready; `None` while the job is fitting. The
    /// answer is handed over once.
    pub fn take(&self) -> Option<Fitted> {
        self.answer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl std::fmt::Debug for FitJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FitJob")
            .field("cancelled", &self.abort.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl Drop for FitJob {
    fn drop(&mut self) {
        self.cancel();
    }
}
