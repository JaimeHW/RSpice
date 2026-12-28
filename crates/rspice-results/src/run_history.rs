//! Retained simulation history, retention policy and mutation tracking.
//!
//! A mutable borrow invalidates retained revisions before exposing any run,
//! analysis, or sample storage. Reads and unchanged clones preserve revisions.
//! Revision handles keep their allocation alive, so replacing or dropping a
//! history cannot recycle an identity still held by a snapshot cache.
//!
//! The history records which runs were deleted on purpose: by the reader, or by the limit on
//! kept runs. A project file lets go of a run only for a deletion recorded here, so a history
//! that lost a run in any other way never costs the file that run.

use std::collections::HashSet;
use std::ops::{Deref, DerefMut};

use crate::run::{RunRetention, SimulationRun};
use crate::run_receipt::PreparedRunReceipt;
use rspice_vocabulary::product::{DatasetId, RunId, SimulationPlanId};

#[cfg(test)]
mod tests;

mod queries;
pub use queries::{has_retained_op_state, newest_retained_op_state};

pub type RunHistoryRevision = rspice_vocabulary::source_revision::SourceRevision;

/// Retained runs with a revision that covers every mutable collection access.
#[derive(Debug, Clone)]
pub struct RunHistory<R = SimulationRun> {
    runs: Vec<R>,
    revision: RunHistoryRevision,
    /// The runs deleted on purpose that the project's file may still hold.
    deleted: HashSet<RunId>,
}

impl<R> RunHistory<R> {
    pub fn revision(&self) -> RunHistoryRevision {
        self.revision.clone()
    }

    /// The runs deleted on purpose that the project's file may still hold.
    #[must_use]
    pub const fn deleted(&self) -> &HashSet<RunId> {
        &self.deleted
    }

    /// Record `runs` as deleted on purpose: the project's file lets go of them.
    pub fn record_deleted(&mut self, runs: impl IntoIterator<Item = RunId>) {
        self.deleted.extend(runs);
    }

    /// Forget the deletions `file_holds` says no file waits for any more.
    pub fn forget_deleted(&mut self, file_holds: impl Fn(&RunId) -> bool) {
        self.deleted.retain(file_holds);
    }
}

impl<R> RunHistory<R> {
    /// Put `run` into the history at `index`. A run in the history is no deleted one, so the
    /// record of its deletion goes: a run restored after the project's file was asked to let go
    /// of it is one the file keeps.
    pub fn insert<A>(&mut self, index: usize, run: R)
    where
        R: AsRef<SimulationRun<A>>,
    {
        self.deleted.remove(&run.as_ref().run_id);
        self.deref_mut().insert(index, run);
    }

    /// Index of the newest run with retained analyses.
    #[must_use]
    pub fn newest_retained_result_run_index<A>(&self) -> Option<usize>
    where
        R: AsRef<SimulationRun<A>>,
    {
        self.iter()
            .position(|run| !run.as_ref().analyses.is_empty())
    }

    /// Count datasets owned by this prepared plan.
    #[must_use]
    pub fn retained_plan_dataset_count<A>(&self, plan_id: SimulationPlanId) -> usize
    where
        R: AsRef<SimulationRun<A>>,
    {
        self.iter()
            .filter(|run| {
                let run = run.as_ref();
                run.prepared_receipt()
                    .and_then(PreparedRunReceipt::simulation_plan_id)
                    == Some(plan_id)
            })
            .count()
    }

    /// Count golden baselines owned by this prepared plan.
    #[must_use]
    pub fn pinned_plan_run_count<A>(&self, plan_id: SimulationPlanId) -> usize
    where
        R: AsRef<SimulationRun<A>>,
    {
        self.iter()
            .filter(|run| {
                let run = run.as_ref();
                run.retention().is_pinned()
                    && run
                        .prepared_receipt()
                        .and_then(PreparedRunReceipt::simulation_plan_id)
                        == Some(plan_id)
            })
            .count()
    }

    /// Prune the oldest eligible of the runs that belong to no plan, a deck's
    /// and imported ones, always keeping the newest, pinned baselines, and
    /// the runs whose datasets are `held` (the ones a saved result document
    /// reads). The plans' runs are neither counted nor pruned: each plan has
    /// a limit of its own. Returns the runs pruned, oldest first.
    /// Selection repair and dependent-view cleanup belong to the caller.
    pub fn prune_runs<A>(&mut self, limit: usize, held: &HashSet<DatasetId>) -> Vec<R>
    where
        R: AsRef<SimulationRun<A>>,
    {
        let limit = limit.max(1);
        let mut pruned = Vec::new();
        while self.iter().filter(|run| in_no_plan(run.as_ref())).count() > limit {
            // Oldest first among the pruneable, and never index 0: the head of
            // a newest-first history is the run that was just produced.
            let Some(oldest_pruneable) = self
                .iter()
                .rposition(|run| in_no_plan(run.as_ref()) && pruneable(run.as_ref(), held))
                .filter(|index| *index > 0)
            else {
                break;
            };
            let dropped = self.deref_mut().remove(oldest_pruneable);
            self.deleted.insert(dropped.as_ref().run_id);
            pruned.push(dropped);
        }
        pruned
    }

    /// Prune only this plan's oldest eligible datasets, always keeping its
    /// newest run and every run whose dataset is `held`. Returns the runs
    /// pruned, oldest first.
    pub fn prune_plan_runs<A>(
        &mut self,
        plan_id: SimulationPlanId,
        limit: usize,
        held: &HashSet<DatasetId>,
    ) -> Vec<R>
    where
        R: AsRef<SimulationRun<A>>,
    {
        let limit = limit.max(1);
        let mut pruned = Vec::new();
        let of_plan = |run: &SimulationRun<A>| {
            run.prepared_receipt()
                .and_then(PreparedRunReceipt::simulation_plan_id)
                == Some(plan_id)
        };
        // The history lists the newest run first.
        let newest = self.iter().position(|run| of_plan(run.as_ref()));
        while self.retained_plan_dataset_count(plan_id) > limit {
            let Some(index) = self
                .iter()
                .rposition(|run| of_plan(run.as_ref()) && pruneable(run.as_ref(), held))
                .filter(|index| Some(*index) != newest)
            else {
                break;
            };
            let dropped = self.deref_mut().remove(index);
            self.deleted.insert(dropped.as_ref().run_id);
            pruned.push(dropped);
        }
        pruned
    }

    /// Reclassify one stable run identity without pruning it.
    /// Mutable access keeps the same conservative revision invalidation as other edits.
    pub fn set_run_retention<A>(&mut self, run_id: RunId, retention: RunRetention) -> bool
    where
        R: AsRef<SimulationRun<A>> + AsMut<SimulationRun<A>>,
    {
        let Some(run) = self
            .deref_mut()
            .iter_mut()
            .find(|run| run.as_ref().run_id == run_id)
        else {
            return false;
        };
        run.as_mut().set_retention(retention);
        true
    }
}

/// Whether `run` belongs to no simulation plan: a deck's run, or an imported one.
fn in_no_plan<A>(run: &SimulationRun<A>) -> bool {
    run.prepared_receipt()
        .and_then(PreparedRunReceipt::simulation_plan_id)
        .is_none()
}

/// Whether pruning may discard `run`: it is not pinned and no saved result
/// document reads it.
fn pruneable<A>(run: &SimulationRun<A>, held: &HashSet<DatasetId>) -> bool {
    run.retention().is_pruneable() && !held.contains(&run.dataset_id)
}

impl<R> Default for RunHistory<R> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<R> From<Vec<R>> for RunHistory<R> {
    fn from(runs: Vec<R>) -> Self {
        Self {
            runs,
            revision: RunHistoryRevision::default(),
            deleted: HashSet::new(),
        }
    }
}

impl<R> FromIterator<R> for RunHistory<R> {
    fn from_iter<T: IntoIterator<Item = R>>(iter: T) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl<R> Deref for RunHistory<R> {
    type Target = Vec<R>;

    fn deref(&self) -> &Self::Target {
        &self.runs
    }
}

impl<R> DerefMut for RunHistory<R> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // Only a retained revision needs a new identity. Consecutive writes
        // without an intervening reader can reuse this unobserved allocation.
        self.revision.advance();
        &mut self.runs
    }
}

impl<R> IntoIterator for RunHistory<R> {
    type Item = R;
    type IntoIter = std::vec::IntoIter<R>;

    fn into_iter(self) -> Self::IntoIter {
        self.runs.into_iter()
    }
}

impl<'a, R> IntoIterator for &'a RunHistory<R> {
    type Item = &'a R;
    type IntoIter = std::slice::Iter<'a, R>;

    fn into_iter(self) -> Self::IntoIter {
        self.runs.iter()
    }
}

impl<'a, R> IntoIterator for &'a mut RunHistory<R> {
    type Item = &'a mut R;
    type IntoIter = std::slice::IterMut<'a, R>;

    fn into_iter(self) -> Self::IntoIter {
        self.deref_mut().iter_mut()
    }
}
