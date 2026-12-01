//! Stopping a design check, or a walk of the design, whose caller has stopped
//! wanting it.
//!
//! A run's preflight worker checks the design and lists its names on a copy of
//! the session's model, which on a design of tens of thousands of parts takes
//! seconds. Its Stop has to end that work promptly, not at the next whole
//! step. The worker installs its stop flag here around the work, and the long
//! loops of the design checks and of the net summaries ask [`interrupted`] as
//! they go. Work that stops returns what it has, unfinished: a check says so
//! with its `completed` flag, and nothing kept for reuse keeps an unfinished
//! result. Work outside such a scope is never interrupted.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static STOP: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Run `body` with `stop` as the flag the work on this thread asks, then
/// restore whatever was installed before, also when `body` unwinds. The
/// innermost scope is the one asked.
pub fn interruptible<R>(stop: &Arc<AtomicBool>, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            let _ = STOP.try_with(|slot| *slot.borrow_mut() = previous);
        }
    }
    let previous = STOP.with(|slot| slot.borrow_mut().replace(Arc::clone(stop)));
    let _restore = Restore(previous);
    body()
}

/// Whether the work on this thread has been told to stop: `false` outside an
/// [`interruptible`] scope.
pub fn interrupted() -> bool {
    STOP.try_with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed))
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{interrupted, interruptible};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn work_is_interrupted_only_inside_a_scope_whose_flag_is_set() {
        let stop = Arc::new(AtomicBool::new(false));
        assert!(!interrupted());
        interruptible(&stop, || {
            assert!(!interrupted());
            stop.store(true, Ordering::Relaxed);
            assert!(interrupted());
            let inner = Arc::new(AtomicBool::new(false));
            interruptible(&inner, || assert!(!interrupted()));
            assert!(interrupted());
        });
        assert!(!interrupted());
    }
}
