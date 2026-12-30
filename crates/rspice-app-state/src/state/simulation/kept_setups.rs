//! Whether each kept run still stands for its test as the test is now.
//!
//! A run keeps the setup it ran and the design it ran on. While the open
//! test computes as that setup does, on that design, the run is what a run
//! now would be, however many edits came and went in between: an edit taken
//! back, or the setup restored from the run, leaves it current. The
//! judgement is made again only when the test, the design or the kept runs
//! change, and never saved: a loaded project judges it again.

use std::collections::HashMap;

use crate::product::{ContentDigest, RunId};

/// The kept runs of the open test, each judged current or not.
#[derive(Debug, Clone, Default)]
pub struct KeptSetups {
    /// What the judgements were made against: a hash of the open test's
    /// setup, the design, and the runs judged, in order.
    against: Option<(u64, Option<ContentDigest>, Vec<RunId>)>,
    current: HashMap<RunId, bool>,
}

impl KeptSetups {
    /// Whether the run `run` computes what a run of the open test would now.
    /// `None` for a run that kept no setup, as runs stored before they kept
    /// one did, or a run of another test.
    #[must_use]
    pub fn is_current(&self, run: RunId) -> Option<bool> {
        self.current.get(&run).copied()
    }

    /// Every judgement: the runs of the open test that kept a setup.
    #[must_use]
    pub const fn judgements(&self) -> &HashMap<RunId, bool> {
        &self.current
    }

    /// Whether these judgements were made against `against`.
    pub(crate) fn made_against(&self, against: &(u64, Option<ContentDigest>, Vec<RunId>)) -> bool {
        self.against.as_ref() == Some(against)
    }

    /// The judgements `current`, made against `against`.
    pub(crate) fn judged(
        against: (u64, Option<ContentDigest>, Vec<RunId>),
        current: HashMap<RunId, bool>,
    ) -> Self {
        Self {
            against: Some(against),
            current,
        }
    }
}
