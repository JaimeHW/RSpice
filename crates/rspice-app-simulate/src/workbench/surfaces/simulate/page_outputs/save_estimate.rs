//! What a run of the open test keeps, before it runs: the Save panel's size
//! strip, its over-limit line and its Blocks table's counts.
//!
//! The signals are counted off the compiled design ([`SaveCensus`]) under
//! the test's choices and block rules, beside the outputs ticked Save. Each
//! analysis solves its own points (a sweep's, a transient's stop time over
//! its step) at each Run Set point it runs at. Counted at full width, those
//! values are the most a run writes: the results store packs a value that
//! changes little into far less. Once the test has run on the design as it
//! stands, its last run's store says what a kept value came to on disk, and
//! the estimate weighs the values by that instead. The estimate is built
//! when the test, the design, the choices or that run change, and read every
//! frame between.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use rspice_simulation::capture_ledger::CaptureLedger;
use rspice_simulation::output_contract::save_census::{SaveCensus, kept_bytes};
use rspice_simulation::output_contract::selection::OccurrenceNets;
use rspice_simulation_contract::output_policy::{OutputSelectionMode, SimulationSavePolicy};
use rspice_simulation_contract::run_setup::TestSetup;
use rspice_simulation_contract::save_blocks::{SaveBlockKeep, SaveBlockRule};

use crate::workbench::app_state::Model;
use rspice_app_runs::simulation::SimulationController;

use super::check::{OutputCheck, output_check};

/// A run's size, as the Save panel shows it.
pub struct SaveEstimate {
    /// The signals a run keeps, the outputs ticked Save among them.
    pub signals: u64,
    /// How many bytes a run writes: about this, or at most this, as
    /// [`Self::basis`] says.
    pub bytes: u64,
    /// What [`Self::bytes`] was weighed by.
    pub basis: SizeBasis,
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

/// What a run's bytes were weighed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeBasis {
    /// What a kept value came to in the store of the test's last run on the
    /// design as it stands: the bytes are about what a run writes.
    Measured,
    /// Each value at full width, as if the store packed none: the most a
    /// run writes, and often several times what it does.
    UpperBound,
}

impl SizeBasis {
    /// The words before the size in the strip's sentence: "about 7 MiB" or
    /// "up to 7 MiB".
    #[must_use]
    pub const fn qualifier(self) -> &'static str {
        match self {
            Self::Measured => "about ",
            Self::UpperBound => "up to ",
        }
    }
}

/// Where a run of this size stands against a cap set on a run's disk, or,
/// with none, against the room its results drive has above the reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverLimit {
    /// Within it.
    No,
    /// The outputs alone are known to pass the cap: preparation refuses the
    /// run.
    Refused,
    /// Weighed by the last run, a run is likely to reach the cap as it
    /// writes, where the store stops it.
    LikelyStopped,
    /// Only the most a run could write passes the cap: a run may reach it,
    /// or the store may pack it well under.
    MayBeStopped,
    /// Weighed by the last run, a run is likely to bring its drive down to
    /// the reserve, where it pauses.
    LikelyPaused,
    /// Only the most a run could write passes the room above the reserve.
    MayPause,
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
            Self::MayBeStopped => Some("A run this size may reach the limit and be stopped there."),
            Self::LikelyPaused => Some(
                "A run this size is likely to bring the drive down to its reserve and pause there.",
            ),
            Self::MayPause => {
                Some("A run this size may bring the drive down to its reserve and pause there.")
            }
        }
    }

    /// Whether this stands against a cap.
    #[must_use]
    pub const fn over_cap(self) -> bool {
        matches!(
            self,
            Self::Refused | Self::LikelyStopped | Self::MayBeStopped
        )
    }
}

impl SaveEstimate {
    /// Where this stands against the room a run has: a cap, the drive's
    /// room above its reserve, or nothing where the host cannot say.
    #[must_use]
    pub fn against(&self, room: &Room) -> OverLimit {
        match room {
            Room::Cap { bytes, .. } => self.over(*bytes),
            Room::Free {
                free_bytes,
                reserve_bytes,
                ..
            } => self.over_free(free_bytes.saturating_sub(*reserve_bytes)),
            Room::Unknown => OverLimit::No,
        }
    }

    /// Where this stands against `room` bytes free above the drive's
    /// reserve. The run is never refused for it: it pauses at the reserve.
    #[must_use]
    pub const fn over_free(&self, room: u64) -> OverLimit {
        if self.bytes <= room {
            OverLimit::No
        } else {
            match self.basis {
                SizeBasis::Measured => OverLimit::LikelyPaused,
                SizeBasis::UpperBound => OverLimit::MayPause,
            }
        }
    }

    /// Where this stands against a cap of `limit` bytes.
    #[must_use]
    pub const fn over(&self, limit: u64) -> OverLimit {
        if self.proven_bytes > limit {
            OverLimit::Refused
        } else if self.bytes <= limit {
            OverLimit::No
        } else {
            match self.basis {
                SizeBasis::Measured => OverLimit::LikelyStopped,
                SizeBasis::UpperBound => OverLimit::MayBeStopped,
            }
        }
    }
}

/// What a run is measured against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Room {
    /// A cap on one run's disk, and who set it.
    Cap { bytes: u64, place: CapPlace },
    /// No cap: what the results drive has free, and the reserve a run
    /// leaves on it.
    Free {
        drive: String,
        free_bytes: u64,
        reserve_bytes: u64,
    },
    /// No cap, and a host that cannot say what its drive has.
    Unknown,
}

/// Who set the cap a run is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapPlace {
    /// Preferences, on the Simulation page, for every project that sets no
    /// cap of its own.
    Preferences,
    /// The project, in the Save panel's Storage section.
    Project,
    /// The browser, which holds every run to what a page can address.
    Browser,
}

impl CapPlace {
    /// Where the cap is set, in a sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Preferences => "The cap is set in Preferences, on the Simulation page.",
            Self::Project => {
                "This project sets its own cap in the Save panel\u{2019}s Storage section."
            }
            Self::Browser => "A browser keeps at most 4 GiB of one run.",
        }
    }
}

/// What a run of the open project is measured against: the cap it is held
/// to, or, with none, the results drive's free space and reserve.
#[must_use]
pub fn room(
    model: &Model,
    drive: Option<rspice_simulation::execution::run_disk::ResultsDrive>,
) -> Room {
    let retention = model.run_retention();
    if let Some(bytes) = retention.cap(cfg!(target_arch = "wasm32")) {
        let place = if retention.disk_per_run_bytes.is_none() {
            CapPlace::Browser
        } else if model.simulation.retained.disk_per_run_bytes.is_some() {
            CapPlace::Project
        } else {
            CapPlace::Preferences
        };
        return Room::Cap { bytes, place };
    }
    match drive {
        Some(drive) => Room::Free {
            drive: drive.name,
            free_bytes: drive.free_bytes,
            reserve_bytes: model.preferences.disk_reserve_bytes(),
        },
        None => Room::Unknown,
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
    /// The run the bytes are weighed by, by its number.
    earlier: Option<u64>,
}

/// The test's last finished run on the design as it stands, by its number:
/// the run whose store a kept value is weighed by.
fn earlier_run(model: &Model) -> Option<u64> {
    let (test, _) = model.active_plan_revision()?;
    let design = model
        .plan_inspect_design_projection()
        .ok()?
        .design_digest()?;
    model
        .simulation
        .retained
        .runs
        .iter()
        .filter(|run| run.lifecycle.is_terminal())
        .filter(|run| {
            run.setup
                .as_ref()
                .is_some_and(|setup| setup.test == test && setup.design == Some(design))
        })
        .map(|run| run.id)
        .max()
}

/// The bytes a kept value came to in the store of the run numbered `run`,
/// at `value_bytes` a value: what its store files hold over the values its
/// columns hold, the time or frequency axis among them, scaled from the
/// width the run kept its values at. `None` where the run kept nothing in a
/// store this host can measure.
fn bytes_per_value(model: &Model, run: u64, value_bytes: u64) -> Option<f64> {
    let run = model
        .simulation
        .retained
        .runs
        .iter()
        .find(|kept| kept.id == run)?;
    let ran = TestSetup::read(run.setup.as_ref()?).ok()?;
    let ran_value_bytes = ran.document.save_policy.precision.value_bytes();
    let mut columns = HashSet::new();
    let mut stores = BTreeSet::new();
    let mut values = 0u64;
    for wave in run.analyses.iter().flat_map(|analysis| &analysis.waveforms) {
        for samples in [&wave.x, &wave.y] {
            let Some((source, _)) = samples.stored_window() else {
                continue;
            };
            let store = source.store();
            if columns.insert((store.clone(), source.name().to_owned())) {
                values = values.saturating_add(source.rows());
            }
            stores.insert(store);
        }
    }
    let bytes = stores
        .iter()
        .map(|store| std::fs::metadata(store).map(|file| file.len()))
        .sum::<Result<u64, _>>()
        .ok()?;
    (values > 0 && bytes > 0 && ran_value_bytes > 0)
        .then(|| bytes as f64 / values as f64 * value_bytes as f64 / ran_value_bytes as f64)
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
        earlier: earlier_run(model),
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
    let value_bytes = policy.precision.value_bytes();
    // Weighed by the last run where there is one; else every value at full
    // width, the most a run writes. Never under what the outputs alone are
    // known to write, which preparation refuses a run on.
    let measured = key
        .earlier
        .and_then(|run| bytes_per_value(model, run, value_bytes));
    let (bytes, basis) = match measured {
        Some(per_value) => {
            let values = points.iter().fold(0u64, |total, points| {
                total.saturating_add(points.saturating_mul(signals.saturating_add(1)))
            });
            (
                (values as f64 * per_value).round() as u64,
                SizeBasis::Measured,
            )
        }
        None => (
            kept_bytes(signals, value_bytes, points),
            SizeBasis::UpperBound,
        ),
    };
    let estimate = Arc::new(SaveEstimate {
        signals,
        bytes: bytes.max(proven_bytes),
        basis,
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
