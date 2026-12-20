//! The authored `.OPTIONS RESTART` / Xyce `-r` segmented transient path.
//!
//! A restart schedule names its state files by logical name inside a
//! namespace directory the deck's own path establishes. Every name is checked
//! to be a single portable component before it is joined, so an authored deck
//! can never write outside that namespace, and the read and write paths are
//! resolved separately: a resumed run reads a file it did not create.

use super::RunContext;
use crate::cli::CliError;
use rspice_core::AbortSignal;
use std::path::{Component, Path, PathBuf};

mod inputs;
pub(super) use inputs::{CheckpointNamespace, protect_planned_inputs};

pub(super) fn protect_input(path: &Path, renewal: Option<&Path>) -> Result<(), CliError> {
    if let Some(destinations) = crate::commands::publish::destinations::current() {
        destinations.protect_checkpoint(path, renewal)?;
        if let Ok(canonical) = path.canonicalize() {
            destinations.protect_checkpoint(&canonical, renewal)?;
        }
    }
    Ok(())
}

/// Run an authored restart into a results store: a JOB run writes its checkpoints as it goes,
/// and a FILE run resumes one, appending to the store of the run that wrote it when that store
/// is beside its output.
pub(super) fn run_authored_restart(
    ctx: &RunContext<'_>,
    restart: &rspice_core::netlist::XyceRestartOptions,
    (tstop, tstep, max_step): (f64, f64, f64),
    startup_mode: rspice_core::engine::TransientStartupMode,
    progress: &indicatif::ProgressBar,
) -> Result<super::stored_transient::StoredTransient, CliError> {
    validate_supported_restart_options(restart)?;
    let abort = crate::abort::ProgressAbort::new(progress);

    match (restart.job.as_deref(), restart.file.as_deref()) {
        (Some(_), Some(_)) => Err(restart_cli_error(
            ".OPTIONS RESTART cannot specify both JOB and FILE in one run",
        )),
        (Some(job), None) => {
            let interval = restart.initial_interval.ok_or_else(|| {
                restart_cli_error(
                    ".OPTIONS RESTART JOB requires a positive INITIAL_INTERVAL checkpoint cadence",
                )
            })?;
            let parent = restart_namespace_parent(&ctx.args.input)?;
            validate_restart_logical_name(job, "JOB")?;
            let checkpoint_limit = ctx.engine.config().resource_limits.max_result_values;
            // Construction validates the complete nominal namespace before
            // the expensive simulation. Xyce may intentionally skip nominal
            // files when one accepted step crosses several cadence points.
            let plan = rspice_core::engine::XyceRestartJobPlan::new(
                job,
                interval,
                &restart.intervals,
                tstop,
                restart.pack,
                checkpoint_limit,
            )
            .map_err(|error| restart_cli_error(error.to_string()))?;
            // Steps may cross more than one scheduled time. Reserve the
            // whole nominal namespace, including any files later skipped.
            if let Some(registry) = crate::commands::publish::destinations::current() {
                for &time in plan.nominal_times() {
                    if abort.is_aborted() {
                        return Err(super::cancellation_cli_error(ctx.args.timeout));
                    }
                    if let Some(name) = plan.logical_name(time) {
                        let name = ctx.restart_logical_name(&name)?;
                        registry.reserve(
                            &parent.join(name),
                            crate::commands::publish::destinations::Role::CHECKPOINT,
                        )?;
                    }
                }
            }
            let span = super::stored_transient::StoreSpan {
                start: 0.0,
                tstop,
                tstep,
                max_step,
            };
            let (stored, checkpoints) =
                super::stored_transient::run_with(ctx, span, None, |sink| {
                    ctx.engine
                        .run_tran_checkpoint_schedule_into_sink_with_startup_mode_and_abort(
                            ctx.netlist,
                            (tstop, max_step),
                            startup_mode,
                            plan.nominal_times(),
                            &abort,
                            sink,
                        )
                })?;
            match publish_restart_checkpoints(ctx, &plan, &parent, &checkpoints, &abort) {
                Ok(()) => Ok(stored),
                Err(error) => {
                    // The run's store goes with the run it could not finish publishing.
                    let _ = stored.rows.publish(None, false);
                    Err(error)
                }
            }
        }
        (None, Some(file)) => {
            if restart.initial_interval.is_some() || !restart.intervals.is_empty() {
                return Err(restart_cli_error(
                    ".OPTIONS RESTART FILE cannot also specify a checkpoint interval schedule; use a separate JOB run to write checkpoints",
                ));
            }
            let parent = restart_namespace_parent(&ctx.args.input)?;
            let file = ctx.restart_logical_name(file)?;
            let path = safe_restart_read_path(&parent, &file)?;
            protect_input(&path, None)?;
            let checkpoint_limit = ctx.engine.config().resource_limits.max_external_data_bytes;
            let checkpoint = rspice_core::engine::TransientCheckpoint::load_with_limit_and_abort(
                &path,
                checkpoint_limit,
                checkpoint_limit,
                &abort,
            )
            .map_err(|source| CliError::CoreSimulationError {
                source,
                analysis: Some(format!(
                    ".OPTIONS RESTART checkpoint load ({})",
                    path.display()
                )),
            })?;
            let span = super::stored_transient::StoreSpan {
                start: checkpoint.time,
                tstop,
                tstep,
                max_step,
            };
            super::stored_transient::run_with(ctx, span, Some(&checkpoint), |sink| {
                ctx.engine.run_tran_restart_resume_into_sink_with_abort(
                    ctx.netlist,
                    &checkpoint,
                    (tstop, max_step),
                    &abort,
                    sink,
                )
            })
            .map(|(stored, _)| stored)
        }
        (None, None) => Err(restart_cli_error(
            ".OPTIONS RESTART requires either JOB for checkpoint output or FILE for restart input",
        )),
    }
}

/// Write each checkpoint a JOB run took under the logical name its nominal time gives it.
fn publish_restart_checkpoints(
    ctx: &RunContext<'_>,
    plan: &rspice_core::engine::XyceRestartJobPlan,
    parent: &Path,
    checkpoints: &[rspice_core::engine::ScheduledTransientCheckpoint],
    abort: &dyn rspice_core::AbortSignal,
) -> Result<(), CliError> {
    let mut previous_nominal = None;
    for scheduled in checkpoints {
        let nominal_time = scheduled.nominal_time;
        if plan
            .nominal_times()
            .binary_search_by(|time| time.total_cmp(&nominal_time))
            .is_err()
            || previous_nominal.is_some_and(|previous| nominal_time <= previous)
        {
            return Err(CliError::InternalError {
                message: format!(
                    "transient restart scheduler returned unexpected nominal time {nominal_time:.17e}s"
                ),
            });
        }
        previous_nominal = Some(nominal_time);
        let name = plan
            .logical_name(nominal_time)
            .ok_or_else(|| CliError::InternalError {
                message: format!(
                    "transient restart scheduler returned unnamed nominal time {nominal_time:.17e}s"
                ),
            })?;
        let name = ctx.restart_logical_name(&name)?;
        let path = safe_restart_write_path(parent, &name)?;
        publish_checkpoint(ctx, &scheduled.checkpoint, &path, plan.encoding(), abort)?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Restart checkpoint saved (nominal t={nominal_time:.6e}s, accepted t={:.6e}s): {}",
                scheduled.checkpoint.time,
                path.display()
            ))?;
        }
    }
    Ok(())
}

fn validate_supported_restart_options(
    restart: &rspice_core::netlist::XyceRestartOptions,
) -> Result<(), CliError> {
    if restart.print_timeint_options.is_some() {
        return Err(restart_cli_error(
            ".OPTIONS RESTART PRINT_TIMEINT_OPTIONS is not supported; RSpice validates the saved integration configuration instead of importing Xyce time-integrator options",
        ));
    }
    if restart.start_time.is_some() {
        return Err(restart_cli_error(
            ".OPTIONS RESTART START_TIME filename inference is not supported; specify the exact checkpoint logical name with FILE",
        ));
    }
    Ok(())
}

fn restart_namespace_parent(input: &Path) -> Result<PathBuf, CliError> {
    let parent = input
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::canonicalize(parent).map_err(|error| {
        restart_cli_error(format!(
            "cannot resolve the input deck directory {} for .OPTIONS RESTART: {error}",
            parent.display()
        ))
    })
}

fn validate_restart_logical_name(name: &str, option: &str) -> Result<(), CliError> {
    validate_logical_name(name, &format!(".OPTIONS RESTART {option}"))
}

/// Check that `name`, which `subject` spells, is one portable file in the
/// input deck's directory.
fn validate_logical_name(name: &str, subject: &str) -> Result<(), CliError> {
    if name.is_empty() || name.trim() != name || name == "." || name == ".." {
        return Err(restart_cli_error(format!(
            "{subject} must be a non-empty logical filename without surrounding whitespace"
        )));
    }
    if name.contains(['/', '\\'])
        || name
            .chars()
            .any(|character| character.is_control() || "<>:\"|?*".contains(character))
        || name.ends_with(['.', ' '])
    {
        return Err(restart_cli_error(format!(
            "{subject} must be one portable filename, without separators or reserved filename characters"
        )));
    }
    let path = Path::new(name);
    if path.is_absolute()
        || !matches!(
            path.components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
    {
        return Err(restart_cli_error(format!(
            "{subject} must name exactly one file in the input deck directory"
        )));
    }
    let device_stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(['.', ' '])
        .to_ascii_uppercase();
    let reserved = matches!(device_stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            device_stem.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        );
    if reserved {
        return Err(restart_cli_error(format!(
            "{subject} uses reserved device filename '{name}'"
        )));
    }
    Ok(())
}

fn safe_restart_write_path(parent: &Path, name: &str) -> Result<PathBuf, CliError> {
    validate_restart_logical_name(name, "JOB output")?;
    let path = parent.join(name);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(restart_cli_error(format!(
            "refusing to replace .OPTIONS RESTART symlink {}",
            path.display()
        ))),
        Ok(metadata) if metadata.is_dir() => Err(restart_cli_error(format!(
            ".OPTIONS RESTART destination {} is a directory",
            path.display()
        ))),
        Ok(_) => Ok(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path),
        Err(error) => Err(restart_cli_error(format!(
            "cannot inspect .OPTIONS RESTART destination {}: {error}",
            path.display()
        ))),
    }
}

fn safe_restart_read_path(parent: &Path, name: &str) -> Result<PathBuf, CliError> {
    safe_read_path(parent, name, ".OPTIONS RESTART FILE")
}

/// The checkpoint file `name`, which `subject` spells, reads: a regular file
/// in the input deck's directory, reached without a link.
fn safe_read_path(parent: &Path, name: &str, subject: &str) -> Result<PathBuf, CliError> {
    validate_logical_name(name, subject)?;
    let path = parent.join(name);
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
        restart_cli_error(format!(
            "cannot inspect {subject} {}: {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(restart_cli_error(format!(
            "{subject} must be a regular, non-symlink file in the input deck directory: {}",
            path.display()
        )));
    }
    let resolved = std::fs::canonicalize(&path).map_err(|error| {
        restart_cli_error(format!(
            "cannot resolve {subject} {}: {error}",
            path.display()
        ))
    })?;
    if resolved.parent() != Some(parent) {
        return Err(restart_cli_error(format!(
            "{subject} escapes the input deck directory: {}",
            path.display()
        )));
    }
    Ok(resolved)
}

/// Load the checkpoint a small-signal card's `CHECKPOINT=` names.
///
/// The name follows `.OPTIONS RESTART FILE=`: one portable file in the input
/// deck's directory, in the namespace a restart file of the deck's first
/// transient is read from, and protected as an input of this run.
pub(super) fn load_state_checkpoint(
    ctx: &RunContext<'_>,
    name: &str,
) -> Result<rspice_core::engine::TransientCheckpoint, CliError> {
    let parent = restart_namespace_parent(&ctx.args.input)?;
    let path = safe_read_path(&parent, &ctx.state_checkpoint_name(name), "CHECKPOINT=")?;
    protect_input(&path, None)?;
    let limit = ctx.engine.config().resource_limits.max_external_data_bytes;
    rspice_core::engine::TransientCheckpoint::load_with_limit_and_abort(
        &path,
        limit,
        limit,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some(format!("CHECKPOINT= load ({})", path.display())),
    })
}

pub(super) fn restart_cli_error(message: impl Into<String>) -> CliError {
    CliError::SimulationError {
        message: message.into(),
        analysis: Some("Transient restart".to_string()),
    }
}

pub(super) fn map_restart_simulation_error(
    ctx: &RunContext<'_>,
    error: rspice_core::SimulationError,
) -> CliError {
    if matches!(error, rspice_core::SimulationError::Aborted) {
        super::cancellation_cli_error(ctx.args.timeout)
    } else {
        CliError::CoreSimulationError {
            source: error,
            analysis: Some("Transient restart".to_string()),
        }
    }
}

/// Checkpoints participate in the same artifact transaction as their results.
/// Encoding retains the core's resumability and cancellation admission.
pub(super) fn publish_checkpoint(
    ctx: &RunContext<'_>,
    checkpoint: &rspice_core::engine::TransientCheckpoint,
    path: &Path,
    encoding: rspice_core::engine::TransientCheckpointEncoding,
    abort: &dyn rspice_core::AbortSignal,
) -> Result<(), CliError> {
    let bytes = checkpoint
        .to_persistable_bytes_with_abort(encoding, abort)
        .map_err(|error| map_restart_simulation_error(ctx, error))?;
    crate::commands::publish::checkpoint(path, |writer| {
        if abort.is_aborted() {
            return Err(super::cancellation_cli_error(ctx.args.timeout));
        }
        writer
            .write_all(&bytes)
            .map_err(|error| CliError::output_error(path, error))
    })
    .map_err(|error| crate::cli::map_atomic_output_error(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_logical_names_are_single_portable_components() {
        for name in [
            "trans_test2e-08",
            "éé",
            "🦀",
            "x電",
            "éé.chk",
            "COM10",
            "LPT0",
        ] {
            validate_restart_logical_name(name, "FILE").unwrap();
        }
        for unsafe_name in [
            "",
            ".",
            "..",
            "../state",
            "sub/state",
            "sub\\state",
            "C:state",
            "CON",
            "aux.chk",
            "Com1",
            "lpt9.chk",
        ] {
            assert!(validate_restart_logical_name(unsafe_name, "FILE").is_err());
        }
    }
}
