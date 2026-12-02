//! A run paused for disk space on the command line. Where the drive its
//! results go to comes down to the reserve, the run says so and waits,
//! looking at the drive again every few seconds; it writes on once there is
//! room, and Ctrl+C or the timeout stops it while it waits.

use std::sync::Arc;
use std::time::Duration;

use rspice_core::AbortSignal;
use rspice_results_store::{DiskGuard, FreeSpace, Stopped};
use rspice_simulation::execution::run_disk::{DEFAULT_RESERVE_BYTES, DiskPause, resumed_message};

/// How often a paused run looks at its drive again: soon after a person
/// frees some space.
const RECHECK: Duration = Duration::from_secs(2);

/// The guard on the drive named `drive`, whose free space `free` reads,
/// keeping the reserve a run leaves there.
pub(crate) fn guard(free: FreeSpace, drive: String) -> Arc<DiskGuard> {
    let reserve = DEFAULT_RESERVE_BYTES;
    Arc::new(
        DiskGuard::new(free, reserve)
            .rechecking_every(RECHECK)
            .saying(move |paused| match paused {
                Some(free_bytes) => crate::observability::diagnostic(
                    "results_store_paused",
                    None,
                    DiskPause {
                        drive: drive.clone(),
                        free_bytes,
                        reserve_bytes: reserve,
                    }
                    .command_line_message(),
                ),
                None => crate::observability::diagnostic(
                    "results_store_resumed",
                    None,
                    resumed_message(&drive, reserve),
                ),
            }),
    )
}

/// Whether Ctrl+C or the timeout stopped the run, as a paused writer asks.
pub(crate) fn stopped() -> Stopped {
    Arc::new(|| crate::abort::ProcessAbort.is_aborted())
}
