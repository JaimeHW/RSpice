//! What a run of the open test keeps, before it runs: the Save panel's size
//! strip, its over-limit line and its Blocks table's counts.
//!
//! The signals are counted off the compiled design ([`SaveCensus`]) under
//! the test's choices and block rules, beside the outputs ticked Save. Each
//! analysis solves its own points (a sweep's, a transient's stop time over
//! its step) at each Run Set point it runs at. The estimate is built when
//! the test, the design or the choices change, and read every frame
//! between.

use std::sync::Arc;

use rspice_simulation::capture_ledger::CaptureLedger;
use rspice_simulation::output_contract::save_census::{SaveCensus, kept_bytes};
use rspice_simulation::output_contract::selection::OccurrenceNets;
use rspice_simulation_contract::output_policy::{OutputSelectionMode, SimulationSavePolicy};
use rspice_simulation_contract::save_blocks::{SaveBlockKeep, SaveBlockRule};

use crate::workbench::app_state::Model;
use rspice_app_runs::simulation::SimulationController;

use super::check::{OutputCheck, output_check};

/// A run's size, as the Save panel shows it.
pub struct SaveEstimate {
    /// The signals a run keeps, the outputs ticked Save among them.
    pub signals: u64,
    /// About how many bytes a run writes.
    pub bytes: u64,
    /// What the outputs alone are known to write before the run: past the
    /// limit, preparation refuses the run.
    pub proven_bytes: u64,
    /// The outputs ticked Save.
    pub outputs_saved: usize,
    /// The design's blocks, root first.
    pub occurrences: Arc<Vec<OccurrenceNets>>,
    /// Each block's signals, alone and with everything inside it.
    pub census: SaveCensus,
}

/// Where a run of this size stands against the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverLimit {
    /// Within it.
    No,
    /// The outputs alone are known to pass it: preparation refuses the run.
    Refused,
    /// About this size, a run is likely to reach it as it writes, where the
    /// store stops it.
    LikelyStopped,
}

impl OverLimit {
    /// The line the Save panel's size strip adds under its sentence.
    #[must_use]
    pub const fn line(self) -> Option<&'static str> {
        match self {
            Self::No => None,
            Self::Refused => {
                Some("That is over the limit, so a run would be refused before it starts.")
            }
            Self::LikelyStopped => {
                Some("A run this size is likely to reach the limit and be stopped there.")
            }
        }
    }
}

impl SaveEstimate {
    /// Where this stands against `limit` bytes.
    #[must_use]
    pub const fn over(&self, limit: u64) -> OverLimit {
        if self.proven_bytes > limit {
            OverLimit::Refused
        } else if self.bytes > limit {
            OverLimit::LikelyStopped
        } else {
            OverLimit::No
        }
    }
}

/// Whether a run keeps signals in the engine beyond its outputs: under "All
/// signals", or for a block kept at every level.
fn engine_keeps_signals(policy: &SimulationSavePolicy, rules: &[SaveBlockRule]) -> bool {
    policy.output_selection_mode == OutputSelectionMode::SaveAll
        || rules
            .iter()
            .any(|rule| rule.keep == SaveBlockKeep::EveryLevel)
}

/// What an estimate was built from.
#[derive(PartialEq)]
struct EstimateKey {
    plan: Option<(
        crate::product::SimulationPlanId,
        crate::product::ObjectRevision,
    )>,
    occurrences: usize,
    policy: SimulationSavePolicy,
    run_set: u64,
}

/// The estimate last built, what it was built from, and the output check it
/// read.
type Held = (EstimateKey, Arc<OutputCheck>, Arc<SaveEstimate>);

thread_local! {
    static HELD: std::cell::RefCell<Option<Held>> = const { std::cell::RefCell::new(None) };
}

/// The open test's estimate, built when what it reads changed and read
/// otherwise; `None` when the test or the design does not resolve.
pub fn save_estimate(
    model: &Model,
    controller: &SimulationController,
) -> Option<Arc<SaveEstimate>> {
    let check = output_check(model, controller).ok()?;
    let occurrences = model.simulation_occurrence_nets().ok()?;
    let key = EstimateKey {
        plan: model.active_plan_revision(),
        occurrences: Arc::as_ptr(&occurrences) as usize,
        policy: model.sim_setup.save_policy,
        run_set: model.sim_setup.run_set.point_count() as u64,
    };
    let held = HELD.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(at, held_check, _)| *at == key && Arc::ptr_eq(held_check, &check))
            .map(|(_, _, estimate)| Arc::clone(estimate))
    });
    if held.is_some() {
        return held;
    }
    let policy = &model.sim_setup.save_policy;
    let rules = &check.payload.save_blocks;
    let (points, workload) = controller.save_points(model)?;
    let census = SaveCensus::new(&occurrences);
    let outputs_saved = check
        .payload
        .saved_outputs
        .iter()
        .filter(|output| output.save)
        .count();
    let signals = census
        .kept_signals(policy, rules, &occurrences)
        .saturating_add(outputs_saved as u64);
    let proven_bytes = CaptureLedger::resolve(
        &check.payload.saved_outputs,
        &check.reports,
        engine_keeps_signals(policy, rules),
        &workload,
    )
    .proven_bytes();
    let estimate = Arc::new(SaveEstimate {
        signals,
        bytes: kept_bytes(signals, policy.precision.value_bytes(), points).max(proven_bytes),
        proven_bytes,
        outputs_saved,
        occurrences,
        census,
    });
    HELD.set(Some((key, check, Arc::clone(&estimate))));
    Some(estimate)
}

#[cfg(test)]
mod tests;
