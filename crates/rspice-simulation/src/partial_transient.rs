//! The rows a transient had written when it was stopped or failed, handed to its host.
//!
//! A run that ends without a result has nothing to return but its error. Its host installs a
//! slot on the solving thread, and the transient leaves there what it had solved until then.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use crate::results::SimulationResult;

/// Where a transient leaves its rows: its host holds the slot for as long as it wants them.
pub(crate) type PartialTransientSlot = Arc<Mutex<Option<SimulationResult>>>;

thread_local! {
    static PARTIAL_TRANSIENT: RefCell<Option<PartialTransient>> = const { RefCell::new(None) };
}

/// The slot of a run's host, as the solving thread sees it: a host that let go of it wants
/// nothing any more.
#[derive(Clone)]
pub(crate) struct PartialTransient(Weak<Mutex<Option<SimulationResult>>>);

impl PartialTransient {
    pub(crate) fn of(slot: &PartialTransientSlot) -> Self {
        Self(Arc::downgrade(slot))
    }

    /// Whether the host still holds the slot.
    pub(crate) fn wanted(&self) -> bool {
        self.0.strong_count() > 0
    }

    /// Leave `result` for the host.
    pub(crate) fn leave(&self, result: SimulationResult) {
        if let Some(slot) = self.0.upgrade() {
            *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        }
    }
}

/// Have a transient on this thread leave its rows in `slot`, until the guard drops.
#[must_use]
pub(crate) fn install(slot: PartialTransient) -> PartialTransientGuard {
    PartialTransientGuard {
        previous: PARTIAL_TRANSIENT.with(|partial| partial.replace(Some(slot))),
    }
}

/// What removes a run's slot from its thread, on every exit path.
pub(crate) struct PartialTransientGuard {
    previous: Option<PartialTransient>,
}

impl Drop for PartialTransientGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        PARTIAL_TRANSIENT.with(|partial| {
            partial.replace(previous);
        });
    }
}

/// The slot of the run on this thread, when its host wants the rows of one that ends early.
pub(crate) fn installed() -> Option<PartialTransient> {
    PARTIAL_TRANSIENT.with(|partial| partial.borrow().clone())
}
