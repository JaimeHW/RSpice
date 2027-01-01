//! Which curves of a family the reader hid: each by its own key, and every
//! member but one in a single entry, whatever the family's size.

use std::collections::{HashMap, HashSet};

use rspice_results::result_presentation::AnalysisPresentationKey;

use super::{FamilyTraceVisibilityKey, stable_hash};

/// The curves of families the reader hid.
///
/// A family of which one member is shown alone is one entry, not a key for
/// each curve of every other member: a Monte Carlo run has thousands of
/// trials with as many signals each.
#[derive(Debug, Clone, Default)]
pub struct HiddenFamilyTraces {
    hidden: HashSet<FamilyTraceVisibilityKey>,
    /// The families showing one member alone, by the analysis that hosts
    /// them on the strip.
    alone: HashMap<AnalysisPresentationKey, ShownAlone>,
}

/// The member a family shows alone. Its own curves are shown but for those
/// in the set of hidden ones.
#[derive(Debug, Clone)]
struct ShownAlone {
    member: u64,
    /// The curves of other members the reader has shown again since.
    also: HashSet<FamilyTraceVisibilityKey>,
}

impl HiddenFamilyTraces {
    /// Whether the curve `key` names is hidden.
    #[must_use]
    pub fn contains(&self, key: &FamilyTraceVisibilityKey) -> bool {
        match self.alone.get(&key.analysis) {
            Some(alone) if alone.member != key.group_key => !alone.also.contains(key),
            _ => self.hidden.contains(key),
        }
    }

    /// Hide the curve `key` names, or show it again.
    pub fn toggle(&mut self, key: FamilyTraceVisibilityKey) {
        let set = match self.alone.get_mut(&key.analysis) {
            Some(alone) if alone.member != key.group_key => &mut alone.also,
            _ => &mut self.hidden,
        };
        if !set.insert(key) {
            set.remove(&key);
        }
    }

    /// Of the family `host` hosts, show every curve of `member` and no
    /// other's.
    pub(super) fn show_alone(&mut self, host: AnalysisPresentationKey, member: u64) {
        self.hidden.retain(|key| key.analysis != host);
        let also = HashSet::new();
        self.alone.insert(host, ShownAlone { member, also });
    }

    /// Keep what concerns the analyses `live` holds.
    pub fn retain(&mut self, live: impl Fn(AnalysisPresentationKey) -> bool) {
        self.hidden.retain(|key| live(key.analysis));
        self.alone.retain(|host, _| live(*host));
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hidden.is_empty() && self.alone.is_empty()
    }

    /// What is hidden, as a number two equal states share.
    pub(super) fn fingerprint(&self) -> u64 {
        let sorted = |keys: &HashSet<FamilyTraceVisibilityKey>| {
            let mut keys: Vec<u64> = keys.iter().map(stable_hash).collect();
            keys.sort_unstable();
            keys
        };
        let mut alone: Vec<_> = self
            .alone
            .iter()
            .map(|(host, alone)| (host.order_key(), alone.member, sorted(&alone.also)))
            .collect();
        alone.sort_unstable();
        stable_hash(&(sorted(&self.hidden), alone))
    }

    /// How many entries it holds.
    #[cfg(test)]
    pub(super) fn entries(&self) -> usize {
        let also: usize = self.alone.values().map(|alone| alone.also.len()).sum();
        self.hidden.len() + self.alone.len() + also
    }
}
