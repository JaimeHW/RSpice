//! The signals enrolled instances read through their views that changed
//! since the circuit last refreshed those views.
//!
//! The circuit's one store holds every enrolled instance's signals, and each
//! instance reads its own through a view the circuit refreshes after a settle
//! (`MixedDigitalCoordinator::synchronize`). Comparing every view against the
//! store costs every instance every signal, at every refresh of every trial,
//! whether or not anything moved; this log is what lets the refresh visit
//! only the instances whose signals did.
//!
//! The log is part of the store, so a trial's rollback image carries it and
//! a rejected trial takes back its entries with the values they name. Its
//! epoch names one unbroken run of entries: it changes whenever the log is
//! emptied, so a position recorded against one run is never read against
//! another.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// The source of [`LinkedChanges::epoch`]. Zero is never handed out, so a
/// store that has watched nothing is never mistaken for one that has.
static EPOCHS: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(crate) struct LinkedChanges {
    /// Per signal, whether an enrolled instance reads it. Empty while no
    /// circuit has enrolled instances on this store: nothing is logged.
    watched: Arc<[bool]>,
    epoch: u64,
    changed: Vec<DigitalSignalId>,
}

impl LinkedChanges {
    /// Log a change of `signal` if an instance reads it.
    #[inline]
    pub(super) fn note(&mut self, signal: DigitalSignalId) {
        if self
            .watched
            .get(usize::from(signal))
            .copied()
            .unwrap_or(false)
        {
            self.changed.push(signal);
        }
    }

    /// Start logging the signals `watched` marks, on an empty log.
    pub(crate) fn watch(&mut self, watched: Arc<[bool]>) {
        self.watched = watched;
        self.restart();
    }

    /// Empty the log under a new epoch.
    pub(crate) fn restart(&mut self) {
        self.changed.clear();
        self.epoch = EPOCHS.fetch_add(1, Ordering::Relaxed);
    }

    /// Keep `source`'s watch list on an empty log: wiring, not state.
    pub(super) fn inherit(&mut self, source: &Self) {
        self.watch(Arc::clone(&source.watched));
    }

    /// Whether anything is being logged.
    pub(crate) fn is_watching(&self) -> bool {
        !self.watched.is_empty()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn len(&self) -> usize {
        self.changed.len()
    }

    /// The signals logged from position `start` on.
    pub(crate) fn since(&self, start: usize) -> &[DigitalSignalId] {
        self.changed.get(start..).unwrap_or(&[])
    }
}

impl Clone for LinkedChanges {
    fn clone(&self) -> Self {
        Self {
            watched: Arc::clone(&self.watched),
            epoch: self.epoch,
            changed: self.changed.clone(),
        }
    }

    /// Refills this log's allocation, as the store's `clone_from` does.
    fn clone_from(&mut self, source: &Self) {
        self.watched = Arc::clone(&source.watched);
        self.epoch = source.epoch;
        self.changed.clone_from(&source.changed);
    }
}
