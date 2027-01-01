//! What a run set needs of the machine it runs on.
//!
//! On the reader's own machine a run set is as large as that machine holds,
//! as a sweep is in Spectre and HSPICE, and is never stopped at a fixed
//! count: each of its tasks holds its record, and what its deck changes of
//! the text the run's decks share, in memory until it runs, and the results
//! the run keeps are written to disk. A run set whose tasks need more memory
//! than the machine has installed, or whose results need more disk than is
//! free where results are kept, is refused before anything runs, saying what
//! it needs and what there is; one that needs more than the memory free is
//! the reader's to start. A host that cannot say what
//! it has (the cloud's shared hardware, a browser tab) bounds a run set by
//! the engine's fixed count of runs instead.

use super::PreparedTask;
use super::point_settings::PointSettings;
use crate::capture_ledger::CaptureLedger;
use crate::execution::run_memory::{
    MachineMemory, MemoryUse, MemoryWarning, grouped, memory_words,
};
use crate::preparation::{PreparationError, PreparationStage};
use rspice_simulation_contract::run_set::RunSetMachine;
use rspice_simulation_contract::saved_output::SavedOutput;
use rspice_simulation_contract::setup_state::SimulationSetup;

/// What one task holds in memory beside its point's deck: its record.
const TASK_RECORD_BYTES: u64 = std::mem::size_of::<PreparedTask>() as u64;

/// The disk free where results are kept; a browser tab keeps none of its own.
fn free_disk() -> Option<u64> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::results_store::stores_free_space()
    }
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
}

/// The machine a run set is prepared on, and what the run's results take of
/// its disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunSetRoom {
    /// The memory the machine has, installed and free.
    pub(crate) memory: MachineMemory,
    /// The disk free where results are kept; `None` where it cannot be read.
    pub(crate) free_disk: Option<u64>,
    /// What the run's results take on disk at least: the outputs it saves,
    /// at the points each analysis fixes before it solves.
    pub(crate) results_bytes: u64,
}

impl RunSetRoom {
    /// The room on a machine whose memory is `memory`, for a run whose
    /// results take what `results_bytes` prices; `None` where the host
    /// cannot say what it has.
    pub(crate) fn on(
        memory: Option<MachineMemory>,
        results_bytes: impl FnOnce() -> u64,
    ) -> Option<Self> {
        memory.map(|memory| Self {
            memory,
            free_disk: free_disk(),
            results_bytes: results_bytes(),
        })
    }

    /// The machine this room is on, as the run set's own checks ask it.
    pub(crate) const fn machine(self) -> RunSetMachine {
        RunSetMachine::with_memory(self.memory.installed_bytes, TASK_RECORD_BYTES)
    }

    /// Refuse a run whose results need more disk than is free.
    pub(super) fn check_disk(&self) -> Result<(), PreparationError> {
        match self.free_disk {
            Some(free) if self.results_bytes > free => Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!(
                    "This run's results need at least {} of disk, more than the {} free where \
                     results are kept. Free some space, or take out rows or corners.",
                    memory_words(self.results_bytes),
                    memory_words(free)
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Weigh a run set of `tasks`, whose decks hold `deck_bytes` together,
    /// against the machine's memory: refused when it needs more than is
    /// installed, and the reader's to start when it needs more than is free.
    pub(super) fn check_memory(
        &self,
        tasks: usize,
        deck_bytes: u64,
    ) -> Result<Option<MemoryWarning>, PreparationError> {
        let needed = (tasks as u64)
            .saturating_mul(TASK_RECORD_BYTES)
            .saturating_add(deck_bytes);
        if needed <= self.memory.free_bytes {
            return Ok(None);
        }
        if needed <= self.memory.installed_bytes {
            return Ok(Some(MemoryWarning {
                held: MemoryUse::Tasks(tasks),
                needed_bytes: needed,
                memory: self.memory,
            }));
        }
        Err(PreparationError::new(
            PreparationStage::AnalysisPlan,
            format!(
                "This run's {} tasks need about {} of memory before they start, more than the \
                 {} this computer has. Take out rows or corners, or switch analyses off.",
                grouped(tasks),
                memory_words(needed),
                memory_words(self.memory.installed_bytes)
            ),
        ))
    }
}

/// The machine a run set is held on, where `memory` says what it has: each
/// point runs at least one task, and each task keeps its record in memory
/// until it runs. The Run Set page checks typed values and the declared
/// space against it, as the run does when it is prepared.
#[must_use]
pub fn run_set_machine(memory: Option<MachineMemory>) -> RunSetMachine {
    memory.map_or_else(RunSetMachine::unknown, |memory| {
        RunSetMachine::with_memory(memory.installed_bytes, TASK_RECORD_BYTES)
    })
}

/// What the results of a run of `tasks` take on disk at least: the outputs
/// it saves, priced over the run set at the points each analysis fixes
/// before it solves, as the Save page prices them. Where `settings` gives
/// points other settings, each point is priced at its own.
pub(crate) fn proven_results_bytes(
    outputs: &[SavedOutput],
    tasks: &[PreparedTask],
    settings: &PointSettings,
    setup: &SimulationSetup,
    nominal: &rspice_simulation_contract::run_set::NominalPoint,
) -> u64 {
    let profile = setup.options.ac_sweep_profile();
    let save_all = setup.save_policy.output_selection_mode
        == rspice_simulation_contract::output_policy::OutputSelectionMode::SaveAll;
    settings
        .by_size(tasks, &setup.run_set, nominal, profile)
        .iter()
        .fold(0, |total, points| {
            let reports = outputs
                .iter()
                .map(|output| {
                    crate::output_contract::preflight_saved_output_with_profile(
                        output,
                        tasks
                            .iter()
                            .map(PreparedTask::instance_id)
                            .zip(points.specs.iter().copied()),
                        profile,
                    )
                })
                .collect::<Vec<_>>();
            total.saturating_add(
                CaptureLedger::resolve(outputs, &reports, save_all, &points.workload)
                    .proven_bytes(),
            )
        })
}
