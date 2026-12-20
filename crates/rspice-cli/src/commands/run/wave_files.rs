//! The files a deck's `.WAVE` cards write: each a PCM `.wav` file of the transient's signals,
//! sampled as the run accepted its points.
//!
//! A file lands in the deck's folder; a card whose file leaves that folder is refused before
//! the run solves anything. The files are written once the whole run has finished, each
//! through a temporary file renamed into place, so a run that fails or is stopped leaves no
//! file half written. A `.STEP` whose steps name one file leaves the last step's, as LTspice
//! does; a card whose name is an expression of the stepped parameter writes one file a step.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use rspice_core::analysis::transient::TransientResult;

use super::RunContext;
use crate::cli::{CliError, RunArgs};

/// One file a transient wrote, and where that transient stands in the run, so the latest one
/// is written.
struct Recorded {
    file: String,
    order: (usize, u64),
    bytes: Vec<u8>,
}

fn log() -> MutexGuard<'static, Vec<Recorded>> {
    static LOG: OnceLock<Mutex<Vec<Recorded>>> = OnceLock::new();
    LOG.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// While it lives, the run's recorded files do; a run that fails before it writes them leaves
/// no file behind.
pub(super) struct Recording;

impl Drop for Recording {
    fn drop(&mut self) {
        log().clear();
    }
}

/// Refuse a card whose file would land outside the deck's folder, or on a file the run reads or
/// writes, before the run solves anything.
pub(super) fn check_destinations(
    netlist: &rspice_core::Netlist,
    args: &RunArgs,
) -> Result<(), CliError> {
    for card in &netlist.wave_files {
        let destination =
            match super::control::deck_directory_destination(card.file.as_str(), args)? {
                Ok(destination) => destination,
                Err((destination, directory)) => {
                    return Err(CliError::InvalidArgument {
                        message: format!(
                            "{}: .WAVE {} resolves to {}, outside the deck's folder {}",
                            card.origin,
                            card.file,
                            destination.display(),
                            directory.display()
                        ),
                        suggestion: Some(
                            "name a file inside the deck's folder, such as a bare file name"
                                .to_owned(),
                        ),
                    });
                }
            };
        if let Some(registry) = crate::commands::publish::destinations::current() {
            registry.reserve(
                &destination,
                crate::commands::publish::destinations::Role::WAVE,
            )?;
        }
    }
    Ok(())
}

/// Keep the files a transient wrote until the run has finished.
pub(super) fn record(ctx: &RunContext<'_>, result: &TransientResult) {
    if result.wave_files.is_empty() {
        return;
    }
    static ORDER: AtomicU64 = AtomicU64::new(0);
    let step = ctx
        .run_coordinate()
        .map_or(0, rspice_core::execution::RunCoordinate::ordinal);
    let mut log = log();
    for file in &result.wave_files {
        log.push(Recorded {
            file: file.file.as_str().to_owned(),
            order: (step, ORDER.fetch_add(1, Ordering::Relaxed)),
            bytes: file.bytes.clone(),
        });
    }
}

/// Write the latest version of each file, one line naming each; returns the files written.
pub(super) fn publish(args: &RunArgs, quiet: bool) -> Result<Vec<PathBuf>, CliError> {
    let recorded = std::mem::take(&mut *log());
    let mut latest: Vec<Recorded> = Vec::new();
    for file in recorded {
        match latest.iter_mut().find(|known| known.file == file.file) {
            Some(known) if known.order < file.order => *known = file,
            Some(_) => {}
            None => latest.push(file),
        }
    }
    let mut written = Vec::with_capacity(latest.len());
    for file in latest {
        let destination = match super::control::deck_directory_destination(&file.file, args)? {
            Ok(destination) => destination,
            // Refused before the run; a file that cannot land is never written.
            Err(_) => continue,
        };
        super::publish::deck_output(
            &destination,
            crate::commands::publish::destinations::Role::WAVE,
            &file.bytes,
        )?;
        if !quiet {
            crate::console::line(format_args!("wrote {}", destination.display()))?;
        }
        written.push(destination);
    }
    Ok(written)
}
