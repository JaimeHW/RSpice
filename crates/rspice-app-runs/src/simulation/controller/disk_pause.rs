//! A run paused for disk space. Every task of a run writes its results
//! through one guard on their drive, which pauses the run where the drive
//! comes down to the reserve Preferences keep. The run says so where its
//! state shows and in its log, and Resume looks at the drive again.

use super::*;
use rspice_simulation::execution::run_disk::{
    DiskGuard, DiskPause, results_drive_name, results_free_space, resumed_message,
};
use std::sync::Arc;

impl SimulationController {
    /// Give the run starting now one guard on the drive its results go to,
    /// keeping `reserve` bytes free there: every task it starts, on any
    /// runner, pauses at it. A browser writes to no drive.
    pub(super) fn begin_disk_guard(&mut self, reserve: u64) {
        self.disk_guard = (!cfg!(target_arch = "wasm32")).then(|| {
            (
                Arc::new(DiskGuard::new(results_free_space(), reserve)),
                results_drive_name(),
            )
        });
        self.runner.begin_disk_guard(
            self.disk_guard
                .as_ref()
                .map(|(guard, _)| Arc::clone(guard)),
        );
    }

    /// The latest run's pause, while its writers wait for room on its drive.
    fn disk_pause(&self) -> Option<DiskPause> {
        let (guard, drive) = self.disk_guard.as_ref()?;
        Some(DiskPause {
            drive: drive.clone(),
            free_bytes: guard.paused()?,
            reserve_bytes: guard.reserve(),
        })
    }

    /// Resume, asked of the run paused for disk space: it looks at the drive
    /// again and writes on if the drive has room above the reserve; if not,
    /// it stays paused and says again what the drive has.
    pub(super) fn resume_asked(&mut self, model: &mut Model) {
        if !std::mem::take(&mut model.simulation.execution.resume_disk_pause) {
            return;
        }
        let Some((guard, drive)) = &self.disk_guard else {
            return;
        };
        if guard.paused().is_none() {
            return;
        }
        if guard.resume() {
            let line = resumed_message(drive, guard.reserve());
            self.run_line(model, LogSeverity::Info, line);
            model.simulation.execution.disk_paused = None;
        } else if let Some(pause) = self.disk_pause() {
            self.run_line(model, LogSeverity::Warning, pause.message());
            model.simulation.execution.disk_paused = Some(pause);
        }
    }

    /// State the run's pause where its state shows while it runs and is not
    /// stopping (`writing`), and write it in the run's log as the run pauses.
    pub(super) fn publish_disk_pause(&mut self, model: &mut Model, writing: bool) {
        let pause = self.disk_pause().filter(|_| writing);
        if let Some(pause) = &pause
            && model.simulation.execution.disk_paused.is_none()
        {
            self.run_line(model, LogSeverity::Warning, pause.message());
        }
        model.simulation.execution.disk_paused = pause;
    }
}
