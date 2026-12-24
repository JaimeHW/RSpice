//! The `run` command: execute one deck and publish what it produced.
//!
//! This file is the entry point and the whole-run orchestration -- argument
//! handling, the multi-run `.ALTER`/`.DATA`/corner plan, the report files, and
//! the exit status. The work it orchestrates lives beside it:
//!
//! - [`deck`] turns arguments and a source file into something runnable, and
//!   refuses what this frontend has no route for, before any solver work;
//! - [`context`] is the per-run state a card's runner reads, and the
//!   dispatcher that turns each authored card into a call;
//! - [`naming`] decides where every artifact goes and which canonical identity
//!   it publishes under;
//! - [`axis`] executes a `.STEP`/`.TEMP`/`.DATA` coordinate set as one
//!   transaction;
//! - [`basic`], [`frequency`], [`advanced`] and [`periodic`] run the analysis
//!   families, and [`document`], [`fft_document`], [`fourier_document`] and
//!   [`restart`] publish what they produce.

#![allow(clippy::too_many_arguments)]

mod advanced;
mod axis;
mod basic;
mod bias_files;
pub(crate) mod campaign;
mod context;
mod control;
mod corners;
pub(crate) use corners::with_corner_library;
mod deck;
mod document;
mod efficiency;
mod fft_document;
mod fourier_document;
mod frequency;
pub(crate) mod mc_batch;
mod naming;
mod payload_report;
mod periodic;
mod planning;
mod quasi_periodic;
mod receipt;
mod restart;
mod shared;
pub(crate) use shared::measurement_unit;
pub(super) mod sources;
mod stored_transient;
mod transient_json;
mod wave_files;
pub(crate) use stored_transient::{Column, ColumnStop, RowCursor, measure_stored, plan_columns};
mod xyce_files;

pub(crate) use crate::commands::export_table as export;
pub(crate) use document::PublishedResult;
pub(crate) use fft_document::{FftBundle, decode_fft_raw_plot};
pub(crate) use naming::canonical_analysis_identities;

use axis::{
    canonical_coordinate_description, map_deck_plan_error, map_materialized_run_error, run_deck,
};
use context::{
    ArtifactCoordinate, PlannedAnalysisIdentities, RunContext, RunIdentity, run_requested_mode,
};
use deck::{
    DeckPreflight, analyses_in_execution_order, build_observed_engine, load_netlist_from_source,
    materialize_addresistors_artifact, parse_format_name, parse_options_for_run, preflight_deck,
    step_analysis_signature, validate_pss_flag_conflict, validate_run_numeric_args,
    validate_step_frontend_compatibility,
};
use naming::{
    axis_set_manifest_path, compose_run_label, conditional_step_schema_path, resolve_output_path,
    sanitize_run_tag, sibling_output_path, tag_output_path, xyce_addresistors_artifact_path,
};

use crate::report::{
    CsvMeasReporter, JUnitReporter, JsonMeasReporter, MeasurementReport, ReportValueBudget,
    SimulationReport, TapReporter,
};

use crate::cli::{
    CliError, Config, MeasFormat, OutputFormat, PzTransferMode, RunArgs, map_atomic_output_error,
};
use crate::commands::publish;
use rspice_core::execution::{
    AnalysisInstanceId, AxisAssignment, AxisKind, DeckPlan, DeckPlanError, DeckPlanMaterializer,
    MaterializedAnalysis, MaterializedCoordinate, MaterializedRunError, PlannedPostProcess,
    PostProcessSource, RunAxisValue, RunCoordinate, StepAxisTarget,
};
use rspice_core::netlist::AnalysisCommand;
use rspice_core::{
    ConvergencePreset, Engine, Netlist, SimulationConfig, SimulationConfigOverrides,
    resolve_simulation_config,
};
use std::path::PathBuf;
use std::time::Instant;

/// Require an existing parent below the selected root. Check the resolved
/// parent as well as rejecting traversal and absolute paths in the card.
fn export_destination(directory: &std::path::Path, name: &str) -> std::io::Result<PathBuf> {
    use std::path::Component;
    let relative = rspice_core::netlist::source_path_literal_to_host_path(name);
    let outside = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path outside the selected output directory",
        )
    };
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        || name.contains(':')
    {
        return Err(outside());
    }
    let root = directory.canonicalize()?;
    let parent = root
        .join(relative.parent().ok_or_else(outside)?)
        .canonicalize()?;
    if !parent.starts_with(&root) {
        return Err(outside());
    }
    let path = parent.join(relative.file_name().ok_or_else(outside)?);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => Err(outside()),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(path),
    }
}

fn deck_destination(args: &RunArgs, name: &str) -> Result<PathBuf, CliError> {
    let directory = args
        .deck_output_dir
        .as_deref()
        .ok_or_else(|| CliError::InvalidArgument {
            message: format!(
                "The deck requests output to '{name}' without a selected output directory"
            ),
            suggestion: Some("Use --deck-output-dir DIR to authorize deck-directed output.".into()),
        })?;
    export_destination(directory, name).map_err(|error| CliError::InvalidArgument {
        message: format!(
            "Cannot write deck output '{name}' in {}: {error}",
            directory.display()
        ),
        suggestion: Some("Use a relative file name under the selected output directory.".into()),
    })
}

pub(super) fn cancellation_cli_error(timeout_seconds: Option<f64>) -> CliError {
    match crate::abort::reason() {
        Some(crate::abort::AbortReason::Interrupt) => CliError::Interrupted,
        Some(crate::abort::AbortReason::Timeout) => CliError::TimedOut {
            seconds: timeout_seconds.unwrap_or(0.0),
        },
        None => CliError::InternalError {
            message: "operation was cancelled without a recorded process abort reason".to_string(),
        },
    }
}

fn map_cancellable_parse_error(
    error: rspice_core::netlist::ParseWithAbortError,
    timeout_seconds: Option<f64>,
) -> CliError {
    match error {
        rspice_core::netlist::ParseWithAbortError::Aborted => {
            cancellation_cli_error(timeout_seconds)
        }
        rspice_core::netlist::ParseWithAbortError::Parse(error) => {
            crate::commands::map_parse_error(error)
        }
    }
}

fn map_multi_run_error(
    error: rspice_core::netlist::multi_run::MultiRunError,
    timeout_seconds: Option<f64>,
) -> CliError {
    if error.is_aborted() {
        return cancellation_cli_error(timeout_seconds);
    }
    if let Some(limit) = error.resource_limit_error() {
        return rspice_core::SimulationError::ResourceLimit(limit).into();
    }
    CliError::ParseError {
        message: error.to_string(),
        line: None,
        suggestion: Some("fix the .DATA table or its DATA=<name> reference".to_string()),
    }
}

struct DeckOutcome {
    reports: Vec<SimulationReport>,
    outputs: Vec<PathBuf>,
}

fn stdout_table(args: &RunArgs) -> bool {
    args.output.as_deref().is_some_and(|p| p.as_os_str() == "-")
}

fn stdout_payload(args: &RunArgs) -> bool {
    stdout_table(args)
        || args
            .summary
            .as_deref()
            .is_some_and(|p| p.as_os_str() == "-")
}

fn stream_error(message: &str) -> CliError {
    CliError::InvalidArgument {
        message: message.into(),
        suggestion: Some(
            "use -o - -f csv for one table, or name separate output files (./- for a literal dash)"
                .into(),
        ),
    }
}

fn validate_streams(args: &RunArgs, config: &Config) -> Result<(), CliError> {
    for (flag, path) in [
        ("--report-file", &args.report_file),
        ("--meas-file", &args.meas_file),
    ] {
        if path.as_ref().is_some_and(|p| p.as_os_str() == "-") {
            return Err(stream_error(&format!(
                "{flag} requires a file and cannot share stdout"
            )));
        }
    }
    if !stdout_table(args) {
        return Ok(());
    }
    if args.summary.as_ref().is_some_and(|p| p.as_os_str() == "-") {
        return Err(stream_error(
            "-o - and --summary - cannot both write stdout",
        ));
    }
    let format = match args.format {
        Some(format) => format,
        None => parse_format_name(&config.output.format)?,
    };
    if !matches!(format, OutputFormat::Csv | OutputFormat::Tsv) {
        return Err(stream_error(
            "-o - supports only CSV and TSV text tables on stdout",
        ));
    }
    if args.corners.is_some() {
        return Err(stream_error("-o - cannot stream a corner set to stdout"));
    }
    Ok(())
}

pub fn execute(
    mut args: RunArgs,
    config: &Config,
    verbose: bool,
    quiet: bool,
) -> Result<(), CliError> {
    if args.dry_run && args.summary.is_none() {
        args.summary = Some("-".into());
    }
    let mut timings = args.timings.clone().filter(|_| !args.dry_run).map(|path| {
        let collector = crate::timings::RunTimings::new();
        args.phase_timings = Some(std::sync::Arc::clone(&collector));
        (collector, path, args.input.clone())
    });
    // One record of the files the run's analyses write, for every engine it
    // builds: each analysis card, sweep coordinate and Monte Carlo trial.
    args.hdl_run_files = Some(Default::default());
    validate_streams(&args, config)?;
    let quiet = quiet || stdout_payload(&args);
    // A pipe has no sibling directory for a persistent transient store.
    args.no_store |= stdout_table(&args);
    let verbose = verbose && !quiet;
    let from_stdin = crate::commands::is_stdin(&args.input);
    if let Some(dir) = &args.deck_output_dir
        && !dir.is_dir()
    {
        return Err(CliError::InvalidArgument {
            message: format!(
                "--deck-output-dir requires an existing directory, got {}",
                dir.display()
            ),
            suggestion: None,
        });
    }
    if let Some(dir) = &args.xyce_output_dir
        && (from_stdin || !dir.is_dir())
    {
        return Err(CliError::InvalidArgument {
            message:
                "--xyce-output-dir requires a named input file and an existing output directory"
                    .into(),
            suggestion: Some("Create the destination directory before running the deck.".into()),
        });
    }
    if !from_stdin && !args.input.exists() {
        return Err(CliError::InputNotFound {
            path: args.input.clone(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "File not found"),
        });
    }

    if args.campaign.is_none() {
        crate::abort::install_interrupt_handler();
    }
    validate_run_numeric_args(&args)?;
    if args.expand_buses {
        // Refused before the deck is even read: a flag that names the VCD
        // grammar and was given with `-f csv` is a mistake about what is
        // being written, and finding that out after the simulation is not
        // better than finding it out now.
        let format = match args.format {
            Some(format) => format,
            None => parse_format_name(&config.output.format)?,
        };
        crate::commands::vcd_io::expand_buses_needs_vcd("--expand-buses", format)?;
    }
    if !args.dry_run
        && !stdout_table(&args)
        && args.output.as_ref().is_some_and(|path| path.is_relative())
        && let Some(dir) = config.output.output_directory.as_ref()
    {
        std::fs::create_dir_all(dir).map_err(|e| CliError::OutputError {
            path: dir.clone(),
            source: e,
        })?;
    }
    let resolved_output =
        resolve_output_path(args.output.clone(), config)?.filter(|_| !stdout_table(&args));
    let declared: Vec<_> = [
        (
            publish::destinations::Role::RESULT,
            resolved_output.as_deref(),
        ),
        (
            publish::destinations::Role::CHECKPOINT,
            args.checkpoint.as_deref(),
        ),
        (
            publish::destinations::Role::CHECKPOINT,
            args.mc_checkpoint.as_deref(),
        ),
    ]
    .into_iter()
    .filter_map(|(role, path)| path.map(|path| (role, path)))
    .collect();
    // Even a conditional HDL message can create a transcript. Reserve it
    // before any analysis publishes its first output.
    let transcript = resolved_output
        .as_deref()
        .map(|path| path.with_extension("hdl.log"));
    args.hdl_output = std::sync::Arc::new(crate::console::HdlOutput::new(
        transcript.clone(),
        args.hdl_output_bytes,
    ));
    let report_paths: Vec<_> = [
        (
            publish::destinations::Role::TRANSCRIPT,
            transcript.as_deref(),
        ),
        (
            publish::destinations::Role::TIMINGS,
            args.timings
                .as_deref()
                .filter(|path| path.as_os_str() != "-"),
        ),
        (
            publish::destinations::Role::REPORT,
            args.report_file.as_deref(),
        ),
        (
            publish::destinations::Role::MEASUREMENTS,
            args.meas_file.as_deref(),
        ),
        (
            publish::destinations::Role::SUMMARY,
            args.summary
                .as_deref()
                .filter(|path| path.as_os_str() != "-"),
        ),
    ]
    .into_iter()
    .filter_map(|(role, path)| path.map(|path| (role, path)))
    .collect();
    let (destinations, destination_scope) = publish::destinations::begin(&declared, &report_paths)?;
    // A checkpoint is an input to this attempt, not to the population. Its
    // exact bytes are hashed when decoded, separately from the source graph.
    for input in &args.mc_resume {
        destinations.protect_checkpoint(input, args.mc_checkpoint.as_deref())?;
    }
    if args.summary.is_some() || args.mc_checkpoint.is_some() {
        destinations.begin_inventory(&report_paths)?;
    }
    if stdout_table(&args) {
        destinations.reserve_stdout()?;
    }
    destinations.protect_inputs(config, &args.input)?;
    let mut write_timings = |sources_known| {
        timings.take().map_or(Ok(()), |(collector, path, input)| {
            collector.write(&path, "run", &input, sources_known)
        })
    };
    let result = execute_with_destinations(
        args,
        config,
        verbose,
        quiet,
        destinations.clone(),
        destination_scope,
        &mut write_timings,
    );
    // Publication can wrap a collision in an I/O or simulation error. Keep its
    // argument-error category even when execution exits before writing reports.
    destinations.finish()?;
    if let Err(error) = write_timings(false) {
        crate::observability::diagnostic("timings_unavailable", None, error);
    }
    result
}

fn execute_with_destinations(
    mut args: RunArgs,
    config: &Config,
    verbose: bool,
    quiet: bool,
    destinations: std::sync::Arc<publish::destinations::Destinations>,
    destination_scope: publish::destinations::DestinationScope,
    write_timings: &mut impl FnMut(bool) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let from_stdin = crate::commands::is_stdin(&args.input);
    // Held for the whole cancellable region. Dropping it on any exit path
    // closes the completion latch, so a deadline that expires after the run
    // is already over cannot announce a cancellation that never happened.
    let _timeout = args.timeout.map(crate::abort::arm_timeout).transpose()?;
    // A run that was killed (rather than cancelled) cannot clean up after
    // itself, so its staging files stay in the output directory. Reclaim the
    // ones whose writer is gone before this run starts staging its own.
    if !args.dry_run
        && !stdout_table(&args)
        && let Some(output) = resolve_output_path(args.output.clone(), config)?
    {
        let directory = output
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), std::path::Path::to_path_buf);
        publish::recover_stale_artifacts(&directory, quiet);
    }

    let resource_limits = config.resources.limits();
    mc_batch::check_range(&args, resource_limits)?;
    let parse_options = parse_options_for_run(&args, resource_limits);
    log::info!("Loading netlist: {}", args.input.display());
    let timings = args.phase_timings.as_deref();
    let expand_started = timings.map(|_| Instant::now());
    let source = if from_stdin {
        crate::commands::read_stdin_source_with_limits_and_abort(
            resource_limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| map_cancellable_parse_error(error, args.timeout))?
    } else {
        Netlist::read_source_with_options_and_abort(
            &args.input,
            parse_options,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| map_cancellable_parse_error(error, args.timeout))?
    };

    // HSPICE `.ALTER` / `.DATA` constructs expand into several concrete
    // runs; a plain deck passes through as a single unlabeled run.
    let mut plan = rspice_core::netlist::multi_run::try_expand_multi_run_with_limits_and_abort(
        &source,
        resource_limits,
        &crate::abort::ProcessAbort,
    )
    .map_err(|error| map_multi_run_error(error, args.timeout))?;
    if let (Some(timings), Some(started)) = (timings, expand_started) {
        timings.add(crate::timings::Phase::Expand, started.elapsed());
    }
    naming::disambiguate_run_labels(&mut plan);
    let multi_run = plan.len() > 1;
    if stdout_table(&args) && (multi_run || plan.iter().any(|d| d.label.is_some())) {
        return Err(stream_error(
            "-o - cannot stream multiple deck variants to stdout",
        ));
    }
    let mut inventory =
        (args.summary.is_some() || args.mc_checkpoint.is_some()).then(receipt::Collector::default);
    if multi_run && args.mc_checkpoint.is_some() {
        return Err(mc_batch::unsupported());
    }
    let mut prepared = Vec::with_capacity(plan.len());
    let mut concrete_runs = 0usize;
    for deck in &plan {
        let parsed = crate::timings::time(timings, crate::timings::Phase::Parse, || {
            planning::PreparedDeck::prepare(&deck.source, &args, config)
        })?;
        let prepared_deck =
            crate::timings::time(timings, crate::timings::Phase::Preflight, || {
                parsed.preflight(
                    &args,
                    config,
                    multi_run || args.corners.is_some(),
                    deck.label.as_deref(),
                    inventory.as_mut(),
                )
            })?;
        concrete_runs = concrete_runs.saturating_add(prepared_deck.runs());
        prepared.push(prepared_deck);
        if concrete_runs > resource_limits.max_batch_runs {
            return Err(CliError::ResourceLimit {
                path: args.input.clone(),
                source: rspice_core::ResourceLimitError {
                    resource: rspice_core::ResourceKind::BatchRuns,
                    requested: concrete_runs,
                    limit: resource_limits.max_batch_runs,
                },
            });
        }
    }
    let workers = effective_jobs(args.jobs, plan.len(), config.resources.max_parallel_workers)?;
    let mut receipt = inventory
        .map(|collector| {
            collector.finish(
                &args,
                config,
                workers,
                concrete_runs,
                &source,
                destinations.take_inventory()?,
            )
        })
        .transpose()?;
    if let Some(path) = &args.mc_checkpoint {
        let ([planning::PreflightedDeck::Single(netlist, _)], Some(plan)) =
            (prepared.as_slice(), receipt.as_mut())
        else {
            return Err(mc_batch::unsupported());
        };
        let batch =
            mc_batch::Batch::prepare(&args, path, netlist, config, plan.evaluation_identity())?;
        plan.bind_batch(&batch);
        args.mc_batch = Some(std::sync::Arc::new(batch));
    }
    if args.dry_run {
        destinations.finish()?;
        drop(destination_scope);
        return receipt::publish(&args, receipt);
    }
    if let (Some(member), Some(plan)) = (&args.campaign, &receipt)
        && member.restore(plan.digest, config)?
    {
        return destinations.finish();
    }

    if multi_run && !quiet {
        crate::console::line(format_args!(
            "Multi-run deck: {} runs (.alter/.data expansion)",
            plan.len()
        ))?;
    }

    let start_time = Instant::now();
    // The Xyce dialect's tables staged from a run's store go with a run that fails.
    let _recording = xyce_files::Recording;
    // So are the operating points a deck's `.SAVEBIAS` cards picked.
    let _bias_files = bias_files::Recording;
    // So are the files a deck's `.WAVE` cards wrote.
    let _wave_files = wave_files::Recording;
    let mut reports = Vec::with_capacity(plan.len());
    let report_budget = ReportValueBudget::new(resource_limits.max_result_values);
    let mut outputs: Vec<PathBuf> = Vec::new();
    // Both the message and the typed details a failing report published, so
    // the plan-level exit status keeps the category a single-deck run would
    // have produced.
    let mut first_error: Option<(String, Option<crate::cli::ErrorDetails>)> = None;

    if workers > 1 {
        // Parallel multi-run execution: every run is independent (own
        // parse, own engine, tagged output files). Per-run console
        // output is silenced — interleaved analysis chatter from N
        // workers is noise — and replaced by ordered status lines.
        if !quiet {
            crate::console::line(format_args!(
                "Running {} runs on {workers} workers",
                plan.len()
            ))?;
        }
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(workers)
            .build()
            .map_err(|e| CliError::InternalError {
                message: format!("failed to build the multi-run worker pool: {e}"),
            })?;
        let outcomes: Vec<Result<DeckOutcome, CliError>> = pool.install(|| {
            use rayon::prelude::*;
            plan.par_iter()
                .zip(&prepared)
                .map(|(deck, prepared)| {
                    let _destination_scope = publish::destinations::enter(destinations.clone());
                    // The outer pool owns the process worker budget.
                    let mut child_args = args.clone();
                    child_args.jobs = 1;
                    // A Verilog-A loop on this worker polls the process's
                    // interrupt and timeout too.
                    let outcome =
                        rspice_core::engine::with_loop_abort(&crate::abort::ProcessAbort, || {
                            prepared.run(&child_args, config, false, true, deck.label.as_deref())
                        })?;
                    report_budget.admit_reports(&outcome.reports)?;
                    Ok(outcome)
                })
                .collect()
        });
        for (deck, outcome) in plan.iter().zip(outcomes) {
            let label = deck.label.as_deref().unwrap_or("base");
            let outcome = match outcome {
                Ok(outcome) => outcome,
                // A run the deadline or an interrupt stopped still owes the
                // summary and reports their verdict; the abort handling below
                // records it.
                Err(_) if crate::abort::reason().is_some() => continue,
                Err(error) => return Err(error),
            };
            if !quiet {
                if outcome.reports.iter().all(|report| report.accepted) {
                    let duration: f64 = outcome
                        .reports
                        .iter()
                        .map(|report| report.duration_secs)
                        .sum();
                    crate::console::line(format_args!("  ✓ {label} ({duration:.3}s)"))?;
                } else {
                    let failure = outcome
                        .reports
                        .iter()
                        .find(|report| !report.accepted)
                        .ok_or_else(|| CliError::InternalError {
                            message: format!(
                                "multi-run aggregate for '{label}' reported failure without a failed child report"
                            ),
                        })?;
                    crate::console::line(format_args!(
                        "  ✗ {label}: {}",
                        failure.failure_summary()
                    ))?;
                }
            }
            if first_error.is_none() {
                first_error = first_reported_failure(&outcome.reports);
            }
            reports.extend(outcome.reports);
            outputs.extend(outcome.outputs);
        }
    } else {
        for (deck, prepared) in plan.iter().zip(&prepared) {
            if multi_run && !quiet {
                crate::console::line(format_args!(
                    "\n=== run: {} ===",
                    deck.label.as_deref().unwrap_or("base")
                ))?;
            }
            let outcome = match prepared.run(&args, config, verbose, quiet, deck.label.as_deref()) {
                Ok(outcome) => outcome,
                // A run the deadline or an interrupt stopped wherever it was
                // — even before its first analysis reported — still owes the
                // summary and reports their verdict; the abort handling below
                // records it. Later runs of the plan are not started.
                Err(_) if crate::abort::reason().is_some() => break,
                Err(error) => return Err(error),
            };
            report_budget.admit_reports(&outcome.reports)?;
            if first_error.is_none() {
                first_error = first_reported_failure(&outcome.reports);
            }
            reports.extend(outcome.reports);
            outputs.extend(outcome.outputs);
        }
    }

    let duration = start_time.elapsed().as_secs_f64();
    let abort_reason = if args.campaign.is_some() {
        crate::abort::reason()
    } else {
        crate::abort::finish()
    };
    if let Some(reason) = abort_reason {
        ensure_cancellation_report(&mut reports, &args.input, args.timeout, reason);
    } else if first_error.is_none() && reports.iter().all(|r| r.accepted) {
        if args.xyce_output_dir.is_some() {
            outputs.extend(xyce_files::publish(&args, config, quiet)?);
        }
        outputs.extend(bias_files::publish(&args, quiet)?);
        outputs.extend(wave_files::publish(&args, quiet)?);
    }
    // A result that collided with a reserved report must never be overwritten
    // by that report while unwinding the failed invocation.
    destinations.finish()?;
    drop(destination_scope);

    outputs.dedup();
    if let Some(plan) = &mut receipt {
        plan.artifacts = destinations.published_digests(&outputs);
    }
    let rejection = reports.iter().find(|report| !report.accepted);
    // Cancellation wins over the per-analysis errors it caused. Preserve
    // the solver's first error and any subsequent publication error.
    let failure = match abort_reason {
        Some(crate::abort::AbortReason::Interrupt) => Some(CliError::Interrupted),
        Some(crate::abort::AbortReason::Timeout) => Some(CliError::TimedOut {
            seconds: args.timeout.unwrap_or(0.0),
        }),
        None => match first_error {
            Some((message, details)) => Some(CliError::reported(message, details)),
            None if reports.is_empty() || rejection.is_some() => {
                Some(CliError::VerificationFailed {
                    message: rejection.map_or_else(
                        || "no completed run".to_owned(),
                        SimulationReport::failure_summary,
                    ),
                })
            }
            None => None,
        },
    };

    if stdout_table(&args) && failure.is_none() && !destinations.wrote_stdout() {
        return Err(stream_error("no table was delivered to stdout"));
    }
    let publication = publish_run_reports(
        &args,
        receipt,
        config,
        &mut reports,
        &outputs,
        workers,
        duration,
        verbose,
        quiet,
        failure.as_ref(),
        abort_reason,
        write_timings,
    );
    if let Err(error) = publication {
        let stores = stored_transient::stores_left();
        outputs.extend(stores.into_iter().map(|store| store.path));
        return Err(CliError::publication_failure(failure, error, &outputs));
    }
    failure.map_or(Ok(()), Err)
}

/// Merge staged parts in plan order. The common one-run, one-file case
/// joins the existing file directly without reading the transcript back.
fn stage_transcript(
    output: &crate::console::HdlOutput,
    reports: &mut [SimulationReport],
) -> Result<(), CliError> {
    let truncation = output.truncation();
    if let Some(text) = &truncation {
        crate::observability::diagnostic("hdl_output_truncated", None, text);
    }
    let Some(log) = output.transcript.as_deref() else {
        return Ok(());
    };
    if truncation.is_none() {
        if reports.iter().all(|r| r.checks.transcript.is_empty()) {
            return Ok(());
        }
        if let [report] = reports
            && report.checks.transcript.len() == 1
            && let Some(part) = report.checks.transcript.pop()
        {
            match std::sync::Arc::try_unwrap(part) {
                Ok(part) => return publish::adopt_report(part),
                Err(part) => report.checks.transcript.push(part),
            }
        }
    }
    publish::artifact(log, |writer| {
        let error = |e| CliError::output_error(log, e);
        for report in reports.iter() {
            if reports.len() > 1 && !report.checks.transcript.is_empty() {
                writeln!(writer, "=== {} ===", report.name).map_err(error)?;
            }
            for part in &report.checks.transcript {
                part.copy_to(writer).map_err(error)?;
            }
        }
        if let Some(text) = truncation {
            writeln!(writer, "\n=== {text} ===").map_err(error)?;
        }
        Ok(())
    })
    .map_err(|error| map_atomic_output_error(log, error))
}

/// Files in this transaction are invocation-level evidence. Results, stores
/// and checkpoints can already be independently complete. Stage all reports
/// before committing the summary, then deliver the console receipt last.
fn publish_run_reports(
    args: &RunArgs,
    receipt: Option<receipt::Plan>,
    config: &Config,
    reports: &mut [SimulationReport],
    outputs: &[PathBuf],
    workers: usize,
    duration: f64,
    verbose: bool,
    quiet: bool,
    failure: Option<&CliError>,
    abort_reason: Option<crate::abort::AbortReason>,
    write_timings: &mut impl FnMut(bool) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let transaction = publish::begin()?;
    write_timings(true)?;
    args.hdl_output.check_delivery()?;
    stage_transcript(&args.hdl_output, reports)?;
    let resource_limits = config.resources.limits();
    let assertions = reports
        .iter()
        .flat_map(|r| &r.checks.assertions)
        .collect::<Vec<_>>();
    let passed = failure.is_none();
    write_report_files(reports, args)?;
    let mut stdout_summary = None;
    if let Some(ref summary_path) = args.summary {
        stdout_summary = stage_run_summary(
            summary_path,
            args,
            reports,
            outputs,
            &assertions,
            duration,
            passed,
            abort_reason,
            resource_limits,
            receipt::worker_count(args, workers, resource_limits)?,
            receipt,
        )?;
    }

    transaction.commit_reports(|| {
        if let Some(json) = stdout_summary {
            return crate::console::json(&json, true);
        }
        if verbose {
            for (kind, path) in [
                ("Verification", args.report_file.as_ref()),
                ("Measurement", args.meas_file.as_ref()),
            ] {
                if let Some(path) = path {
                    crate::console::line(format_args!(
                        "{kind} report written to: {}",
                        path.display()
                    ))?;
                }
            }
        }
        if !quiet && (passed || matches!(failure, Some(CliError::VerificationFailed { .. }))) {
            crate::checks::print_rows(&assertions)?;
            if passed {
                crate::console::line(format_args!("\nSimulation complete in {duration:.3}s."))?;
            } else {
                crate::console::line(format_args!("\nVerification failed after {duration:.3}s."))?;
            }
        }
        Ok(())
    })
}

/// Ensure every machine-readable report family carries the same cancellation
/// verdict as the process exit and JSON summary. Completed coordinate reports
/// remain available, while a distinct failed record prevents partial work
/// from being misclassified as a passing CI run.
fn ensure_cancellation_report(
    reports: &mut Vec<SimulationReport>,
    input: &std::path::Path,
    timeout_seconds: Option<f64>,
    reason: crate::abort::AbortReason,
) {
    let error = match reason {
        crate::abort::AbortReason::Interrupt => CliError::Interrupted,
        crate::abort::AbortReason::Timeout => CliError::TimedOut {
            seconds: timeout_seconds.unwrap_or(0.0),
        },
    };
    let error_message = error.to_string();
    let process_details = error.details();
    let run_status_measurement = || MeasurementReport {
        source: None,
        unit: None,
        name: "__rspice_run_status__".to_string(),
        value: None,
        raw_value: None,
        expected: None,
        tolerance: None,
        failure_limit: None,
        failure_limit_exceeded: false,
        passed: false,
        error: Some(error_message.clone()),
        record_index: None,
        event_axis: None,
        trigger_axis: None,
        target_axis: None,
        aggregate_policy: None,
    };
    let mut recorded = false;
    for report in reports.iter_mut().filter(|report| {
        report
            .error_details
            .as_ref()
            .is_some_and(|details| matches!(details.category, "cancellation" | "timeout"))
    }) {
        recorded = true;
        report.passed = false;
        report.accepted = false;
        // Core inner loops may return a reason-free Aborted. Preserve the
        // analysis/coordinate context while making every stopped run agree
        // with the process's first recorded reason, including parallel runs.
        if let Some(details) = report.error_details.as_mut()
            && details.category != process_details.category
        {
            details.code = process_details.code;
            details.category = process_details.category;
            details.retryable = process_details.retryable;
            report.error = Some(error_message.clone());
        }
        if !report
            .measurements
            .iter()
            .any(|measurement| measurement.name == "__rspice_run_status__")
        {
            report.measurements.push(run_status_measurement());
        }
    }
    if recorded {
        return;
    }

    let base_name = input
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| *stem != "-")
        .unwrap_or("stdin");
    let label = match reason {
        crate::abort::AbortReason::Interrupt => "interrupted",
        crate::abort::AbortReason::Timeout => "timed-out",
    };
    reports.push(SimulationReport {
        checks: Default::default(),
        accepted: false,
        backends: None,
        name: format!("{base_name} [{label}]"),
        netlist: input.display().to_string(),
        passed: false,
        duration_secs: 0.0,
        error: Some(error_message.clone()),
        error_details: Some(error.details()),
        // A CSV of measurements alone has no report-level
        // failures. A reserved run-status record keeps cancellation visible
        // and failed in those formats as well as JUnit/TAP and summaries.
        measurements: vec![run_status_measurement()],
    });
}

/// The JSON run summary's schema. Version 2 added `assertions` and
/// `hdl_diagnostics`; version 3 added each run's `backends`; version 4 dropped
/// `resource_limits.max_analysis_points`; version 5 added `stores`, the results
/// stores the runs left beside their outputs, each with where the run stopped
/// when its storage filled (`stopped`); version 6 added
/// `error_details.bytes`, the size of an allocation the machine refused.
/// Version 7 makes every run's verdict cover all its checks and separates
/// raw evidence from policy acceptance.
const RUN_SUMMARY_SCHEMA_VERSION: u32 = 7;

/// Write the one-artifact JSON contract for automation: tool identity,
/// per-run status with every measurement, the deck's checks (`.ASSERT`
/// reports and HDL severity-task records), and the overall verdict that the
/// exit code will reflect. `-` writes to stdout.
fn stage_run_summary(
    path: &std::path::Path,
    args: &RunArgs,
    reports: &[SimulationReport],
    outputs: &[PathBuf],
    assertions: &[&crate::checks::RunAssertion],
    duration: f64,
    passed: bool,
    abort_reason: Option<crate::abort::AbortReason>,
    resource_limits: rspice_core::ResourceLimits,
    workers: usize,
    receipt: Option<receipt::Plan>,
) -> Result<Option<serde_json::Value>, CliError> {
    let status = match abort_reason {
        Some(crate::abort::AbortReason::Interrupt) => "interrupted",
        Some(crate::abort::AbortReason::Timeout) => "timed_out",
        None if passed => "passed",
        None => "failed",
    };
    let passed_runs = reports.iter().filter(|report| report.passed).count();
    let warnings = args.warnings.entries();
    let measurement_count = reports
        .iter()
        .map(|report| report.measurements.len())
        .sum::<usize>();
    let passed_measurements = reports
        .iter()
        .flat_map(|report| &report.measurements)
        .filter(|measurement| measurement.passed)
        .count();
    let mut json = serde_json::json!({
        "schema": "rspice.run.summary",
        "schema_version": RUN_SUMMARY_SCHEMA_VERSION,
        "tool": {
            "name": "rspice",
            "version": env!("CARGO_PKG_VERSION"),
            "target": env!("RSPICE_BUILD_TARGET"),
            "profile": env!("RSPICE_BUILD_PROFILE"),
            "commit": env!("RSPICE_BUILD_COMMIT"),
        },
        "run_id": crate::observability::run_id(),
        "netlist": args.input.display().to_string(),
        "status": status,
        "duration_secs": duration,
        "passed": passed,
        "accepted": passed,
        "raw_passed": passed && reports.iter().all(|report| report.passed),
        "waivers": {
            "allow_failed_meas": {
                "enabled": args.allow_failed_meas,
                "measurements": reports.iter().map(|r| r.waived_measurements(args.allow_failed_meas)).sum::<usize>(),
            },
            "allow_nonfinite": {
                "enabled": args.allow_nonfinite,
                "analyses": reports.iter().map(|r| r.checks.nonfinite).sum::<usize>(),
            },
        },
        "execution": {
            "requested_jobs": args.jobs,
            "workers": workers,
            "parallel": workers > 1,
        },
        "counts": {
            "runs": reports.len(),
            "warnings": warnings.len(),
            "passed_runs": passed_runs,
            "accepted_runs": reports.iter().filter(|r| r.accepted).count(),
            "hdl_failures": reports.iter().map(|r| u64::from(r.checks.hdl_failures)).sum::<u64>(),
            "failed_efficiency": reports.iter().flat_map(|r| &r.checks.efficiency).filter(|e| e.error.is_some()).count(),
            "missing": reports.iter().map(|r| r.checks.missing.len() + r.measurements.iter().filter(|m| m.unevaluated()).count()).sum::<usize>(),
            "failed_runs": reports.len().saturating_sub(passed_runs),
            "measurements": measurement_count,
            "measured": reports.iter().flat_map(|r| &r.measurements).filter(|m|m.classification() == "measured").count(),
            "verified": reports.iter().flat_map(|r| &r.measurements).filter(|m|m.classification() == "verified").count(),
            "passed_measurements": passed_measurements,
            "failed_measurements": measurement_count.saturating_sub(passed_measurements),
            "assertions": assertions.len(),
            "failed_assertions": assertions
                .iter()
                .filter(|entry| crate::checks::fails(&entry.report))
                .count(),
            "outputs": outputs.len(),
        },
        "resource_limits": resource_limits_summary(resource_limits),
        "warnings": warnings,
        "outputs": outputs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "stores": stored_transient::stores_left().iter().map(|store| {
            serde_json::json!({
                "path": store.path.display().to_string(),
                "rows": store.rows,
                "events": store.events,
                "bytes": store.bytes,
                "digest": store.digest,
                "stopped": store.stopped.as_ref().map(|stopped| serde_json::json!({
                    "reason": stopped.reason,
                    "at_x": stopped.at_x,
                    "rows_kept": stopped.rows_kept,
                    "bytes_kept": stopped.bytes_kept,
                })),
            })
        }).collect::<Vec<_>>(),
        "aborted": abort_reason.map(|reason| match reason {
            crate::abort::AbortReason::Interrupt => "interrupt",
            crate::abort::AbortReason::Timeout => "timeout",
        }),
        "runs": reports.iter().map(|report| {
            serde_json::json!({
                "name": report.name,
                "coordinate": report.checks.coordinate,
                "analyses": report.checks.analyses,
                "missing": report.missing_checks(),
                "efficiency": report.checks.efficiency,
                "hdl_failures": report.checks.hdl_failures,
                "omitted_hdl": report.checks.omitted_hdl,
                "accepted": report.accepted,
                "waived_measurements": report.waived_measurements(args.allow_failed_meas),
                "waived_nonfinite_analyses": report.checks.nonfinite,
                "passed": report.passed,
                "error": report.error,
                "error_details": report.error_details,
                "duration_secs": report.duration_secs,
                "measurements": report.measurements.iter().map(MeasurementReport::output).collect::<Vec<_>>(),
                "backends": report.backends,
            })
        }).collect::<Vec<_>>(),
        "assertions": assertions.iter().copied().map(crate::checks::assertion_json).collect::<Vec<_>>(),
        "hdl_output": args.hdl_output.stats(),
        "hdl_diagnostics": reports.iter().flat_map(|r| r.checks.hdl.iter()
            .filter_map(|(source, record)| crate::checks::hdl_json(&r.name, source, record)))
            .collect::<Vec<_>>(),
    });

    if let Some(member) = &args.campaign {
        json["job_id"] = serde_json::json!(member.id);
    }
    if let Some(batch) = &args.mc_batch {
        json["monte_carlo_progress"] = batch.progress();
    }
    if let Some(receipt) = receipt {
        receipt.attach(&mut json);
    }
    stage_json(path, json)
}

fn stage_json(
    path: &std::path::Path,
    json: serde_json::Value,
) -> Result<Option<serde_json::Value>, CliError> {
    if path.as_os_str() == "-" {
        return Ok(Some(json));
    }

    publish::set_manifest(path, |writer| {
        serde_json::to_writer_pretty(&mut *writer, &json)
            .map_err(|error| CliError::output_json_error(path, error))?;
        writeln!(writer).map_err(|error| CliError::output_error(path, error))
    })
    .map_err(|error| map_atomic_output_error(path, error))?;
    Ok(None)
}

fn resource_limits_summary(limits: rspice_core::ResourceLimits) -> serde_json::Value {
    serde_json::json!({
        "max_netlist_bytes": limits.max_netlist_bytes,
        "max_netlist_lines": limits.max_netlist_lines,
        "max_expanded_source_bytes": limits.max_expanded_source_bytes,
        "max_dependency_source_bytes": limits.max_dependency_source_bytes,
        "max_external_data_bytes": limits.max_external_data_bytes,
        "max_external_data_values": limits.max_external_data_values,
        "max_shared_cache_bytes": limits.max_shared_cache_bytes,
        "max_include_depth": limits.max_include_depth,
        "max_hierarchy_depth": limits.max_hierarchy_depth,
        "max_flattened_elements": limits.max_flattened_elements,
        "max_circuit_nodes": limits.max_circuit_nodes,
        "max_matrix_unknowns": limits.max_matrix_unknowns,
        "max_result_values": limits.max_result_values,
        "max_parallel_workers": limits.max_parallel_workers,
        "max_batch_runs": limits.max_batch_runs,
    })
}

fn requested_mode_name(args: &RunArgs) -> Option<&'static str> {
    if args.monte_carlo.is_some() {
        Some("--monte-carlo")
    } else if args.pss_freq.is_some() {
        Some("--pss-freq")
    } else if args.hb_freq.is_some() {
        Some("--hb-freq")
    } else if args.pz_input.is_some() || args.pz_output.is_some() {
        Some("--pz-input/--pz-output")
    } else if args.sens_output.is_some() || args.sens_param.is_some() {
        Some("--sens-output/--sens-param")
    } else if args.sparam.is_some() {
        Some("--sparam")
    } else if args.corners.is_some() {
        Some("--corners")
    } else {
        None
    }
}

/// What one concrete deck run produced: its report, the artifacts it staged,
/// and the typed contract each of those artifacts published under.
struct ConcreteDeckOutcome {
    report: SimulationReport,
    outputs: Vec<PathBuf>,
    published: Vec<PublishedResult>,
    /// The structural fingerprint the run published under or was asked to
    /// name, if it has one.
    topology: Option<rspice_core::execution::TopologyFingerprint>,
}

/// Run one concrete deck (all of its analyses) and assemble its report.
/// Multi-run failures don't abort the remaining runs — HSPICE semantics —
/// so errors land in the report instead of bubbling, except for setup
/// and output errors (bad arguments or unpublished result artifacts).
///
/// The run records which code ran it, on every thread it builds a circuit
/// on; each result document it writes names that code, and so do its report
/// and a line of its console output.
fn run_concrete_deck(
    netlist: &Netlist,
    prepared: Option<&rspice_core::execution::PreparedOperatingPoint>,
    args: &RunArgs,
    config: &Config,
    verbose: bool,
    quiet: bool,
    run_label: Option<&str>,
    identity: RunIdentity<'_>,
) -> Result<ConcreteDeckOutcome, CliError> {
    let recorder = rspice_core::backends::BackendRecorder::new();
    let mut outcome = {
        let _recording = recorder.install();
        run_recorded_deck(
            netlist, prepared, args, config, verbose, quiet, run_label, identity,
        )?
    };
    outcome.report.finalize(args.allow_failed_meas);
    outcome.report.backends = recorder.snapshot();
    print_backends(outcome.report.backends.as_ref(), quiet)?;
    Ok(outcome)
}

/// `Backends: analog: native JIT; digital: none`, once per run that built a
/// circuit.
fn print_backends(
    backends: Option<&rspice_core::backends::ExecutionBackends>,
    quiet: bool,
) -> Result<(), CliError> {
    match backends {
        Some(backends) if !quiet => crate::console::line(format_args!("Backends: {backends}")),
        _ => Ok(()),
    }
}

fn run_recorded_deck(
    netlist: &Netlist,
    prepared: Option<&rspice_core::execution::PreparedOperatingPoint>,
    args: &RunArgs,
    config: &Config,
    verbose: bool,
    quiet: bool,
    run_label: Option<&str>,
    identity: RunIdentity<'_>,
) -> Result<ConcreteDeckOutcome, CliError> {
    if netlist.control_script.is_some() {
        return control::run(netlist, args, config, verbose, quiet, run_label, identity);
    }
    if verbose {
        crate::console::line(format_args!("Title: {}", netlist.title))?;
        crate::console::line(format_args!("Elements: {}", netlist.elements.len()))?;
        crate::console::line(format_args!("Analyses: {}", netlist.analyses.len()))?;
    }

    let (observed, hdl_console) = build_observed_engine(args, config, netlist, quiet)?;
    let engine = prepared.map_or(&observed, |point| point.engine());
    let unnamed = identity.topology.is_none();
    let name_topology = identity.name_topology;
    let mut ctx = RunContext::new(
        engine, netlist, args, config, verbose, quiet, run_label, identity,
    )?;
    ctx.prepared_op = prepared;
    xyce_files::record_coordinate(&ctx);
    // Typed and HDF5 results, and a coordinate set's manifest, name the
    // topology of the circuit the analyses build. Keeping that build's
    // topology means naming it does not elaborate the deck a second time.
    let built_topology = (unnamed
        && (name_topology || matches!(ctx.format, OutputFormat::Json | OutputFormat::Hdf5)))
    .then(|| engine.retain_built_topology(netlist));

    let base_name = args
        .input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|stem| *stem != "-")
        .unwrap_or("stdin")
        .to_string();
    let name = match run_label {
        Some(label) => format!("{base_name} [{label}]"),
        None => base_name,
    };

    let start_time = Instant::now();
    let mut simulation_error: Option<String> = None;
    let mut simulation_error_details: Option<crate::cli::ErrorDetails> = None;
    let analyses = analyses_in_execution_order(netlist).collect::<Vec<_>>();
    ctx.plan_checks(&analyses);
    if let Some(mode) = requested_mode_name(args).filter(|mode| *mode != "--corners") {
        ctx.checks.borrow_mut().supersede(mode);
    }
    let requested_mode = match run_requested_mode(&ctx) {
        Ok(outcome) => outcome.ran(),
        Err(error) => {
            if is_run_setup_or_output_error(&error) {
                return Err(error);
            }
            simulation_error_details = Some(error.details());
            simulation_error = Some(simulation_error_message(&error));
            // The requested mode supersedes the deck even when it fails.
            // Retain the failure for reporting without falling back to cards.
            true
        }
    };

    if requested_mode {
        ctx.finish_checks(simulation_error.clone());
        ctx.checks.borrow_mut().capture_hdl(&hdl_console);
    } else {
        let mut ran_analysis = false;
        for (idx, analysis) in analyses.iter().copied().enumerate() {
            // A `$fatal` ends the run: the analyses after it are not started.
            if hdl_console.fatals() > 0 {
                if !quiet {
                    crate::console::line(format_args!(
                        "The design reported $fatal, so the deck's remaining {} not run.",
                        match analyses.len() - idx {
                            1 => "analysis was".to_owned(),
                            left => format!("{left} analyses were"),
                        }
                    ))?;
                }
                break;
            }
            if verbose {
                crate::console::line(format_args!(
                    "\nRunning analysis {}/{}: {:?}",
                    idx + 1,
                    netlist.analyses.len(),
                    analysis
                ))?;
            }

            ran_analysis = true;
            let ran = crate::timings::analysis(
                args.phase_timings.as_deref(),
                naming::analysis_output_tag(analysis).unwrap_or("other"),
                || ctx.run_analysis(analysis),
            );
            ctx.finish_checks(ran.as_ref().err().map(simulation_error_message));
            ctx.checks.borrow_mut().capture_hdl(&hdl_console);
            if let Err(e) = ran {
                if is_run_setup_or_output_error(&e) {
                    return Err(e);
                }
                simulation_error_details = Some(e.details());
                simulation_error = Some(simulation_error_message(&e));
                break;
            }
        }

        if !ran_analysis && simulation_error.is_none() {
            if !quiet {
                crate::console::line(format_args!(
                    "No analysis commands - running default DC OP..."
                ))?;
            }
            let ran = crate::timings::analysis(args.phase_timings.as_deref(), "op", || {
                basic::run_dc_op(&ctx)
            });
            ctx.finish_checks(ran.as_ref().err().map(simulation_error_message));
            ctx.checks.borrow_mut().capture_hdl(&hdl_console);
            if let Err(e) = ran {
                if is_run_setup_or_output_error(&e) {
                    return Err(e);
                }
                simulation_error_details = Some(e.details());
                simulation_error = Some(simulation_error_message(&e));
            }
        }
    }

    ctx.checks.borrow_mut().finish_hdl(&hdl_console);
    let fatal = hdl_console.fatals() > 0;
    if fatal {
        // Only this design's early stop is an HDL verification failure.
        // Retain unrelated simulation errors, including a sibling's failures.
        if simulation_error_details
            .as_ref()
            .is_some_and(|details| details.category == "model_control")
        {
            simulation_error = None;
            simulation_error_details = None;
        }
    }
    let stopped = if fatal {
        Some("design reported $fatal")
    } else {
        simulation_error.as_deref()
    };
    ctx.checks.borrow_mut().close(stopped);
    if fatal {
        ctx.release_unrun_namespaces();
    }
    ctx.record_unevaluated_measurements()?;
    if simulation_error.is_none() {
        if requested_mode {
            // A command-line mode supersedes the authored cards, so their
            // planned identities stay unconsumed. Deferred namespace errors
            // still need to be reported.
            if let Some(message) = ctx.planned_namespace_error.borrow_mut().take() {
                return Err(CliError::InternalError { message });
            }
        } else {
            ctx.ensure_planned_namespaces_consumed()?;
        }
    }

    // Named from the circuit the analyses built, while the build they kept
    // is still held; a failed run publishes nothing that needs the name.
    let topology = if name_topology && simulation_error.is_none() {
        ctx.topology_fingerprint()?
    } else {
        *ctx.topology.borrow()
    };
    drop(built_topology);
    let duration = start_time.elapsed().as_secs_f64();
    let measurements = ctx.measurements.into_inner();

    Ok(ConcreteDeckOutcome {
        report: SimulationReport {
            checks: ctx.checks.into_inner(),
            accepted: false,
            backends: None,
            name,
            netlist: args.input.display().to_string(),
            passed: false,
            duration_secs: duration,
            error: simulation_error,
            error_details: simulation_error_details,
            measurements,
        },
        published: ctx.published.into_inner(),
        outputs: ctx.outputs.into_inner(),
        topology,
    })
}

/// Failure text for the run report: simulation errors carry their bare
/// message (re-wrapping at exit would otherwise print
/// "Simulation failed: Simulation failed: ..."), a limit the run went past
/// said as the desktop app says it.
fn simulation_error_message(e: &CliError) -> String {
    match e {
        CliError::SimulationError { message, .. } => message.clone(),
        CliError::CoreSimulationError { source, .. } => {
            crate::cli::refusal::simulation_words(source)
        }
        other => other.to_string(),
    }
}

/// The first recorded failure in a plan's reports, with the typed details it
/// published.
///
/// The message alone used to be all that survived, which turned every deck
/// failure — a capability refusal, a convergence failure, an exceeded budget —
/// into one undifferentiated simulation error at the process boundary.
fn first_reported_failure(
    reports: &[SimulationReport],
) -> Option<(String, Option<crate::cli::ErrorDetails>)> {
    reports.iter().find_map(|report| {
        report
            .error
            .clone()
            .map(|message| (message, report.error_details.clone()))
    })
}

fn is_run_setup_or_output_error(error: &CliError) -> bool {
    matches!(
        error,
        CliError::InvalidArgument { .. }
            | CliError::OutputError { .. }
            | CliError::OutputSerializationError { .. }
    ) || matches!(
        error.category(),
        // A failed publication is an output failure however it was typed:
        // demoting it into a run report would report a successful simulation
        // whose results never reached the disk.
        crate::cli::FailureCategory::Engine(rspice_core::SimulationErrorCategory::OutputCommit)
    )
}

/// Write the CI/CD report artifacts covering every run.
fn write_report_files(reports: &[SimulationReport], args: &RunArgs) -> Result<(), CliError> {
    if let Some(ref report_file) = args.report_file {
        match args.report_format {
            Some(crate::cli::ReportFormat::Junit) | None => {
                JUnitReporter::write(reports, report_file)?
            }
            Some(crate::cli::ReportFormat::Tap) => TapReporter::write(reports, report_file)?,
        }
    }
    if let Some(ref meas_file) = args.meas_file {
        match args.meas_format {
            Some(MeasFormat::Csv) => CsvMeasReporter::write(reports, meas_file)?,
            Some(MeasFormat::Json) | None => JsonMeasReporter::write(reports, meas_file)?,
        }
    }
    Ok(())
}

/// Worker count for a multi-run plan: `--jobs 0` = all available cores up to
/// the configured worker budget, never more workers than runs, and single-run
/// plans stay serial. Explicit requests that would exceed the budget fail
/// instead of silently changing operator intent.
fn effective_jobs(
    requested: usize,
    runs: usize,
    max_parallel_workers: usize,
) -> Result<usize, CliError> {
    if max_parallel_workers == 0 {
        return Err(rspice_core::SimulationConfigError::ResourceLimit(
            rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::ParallelWorkers,
                requested: 1,
                limit: 0,
            },
        )
        .into());
    }
    if runs <= 1 {
        return Ok(1);
    }
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    if requested == 0 {
        return Ok(cores.min(runs).min(max_parallel_workers).max(1));
    }

    let workers = requested.min(runs).max(1);
    if workers > max_parallel_workers {
        return Err(rspice_core::SimulationConfigError::ResourceLimit(
            rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::ParallelWorkers,
                requested: workers,
                limit: max_parallel_workers,
            },
        )
        .into());
    }
    Ok(workers)
}

#[cfg(test)]
mod step_cancellation_report_tests {
    use super::*;

    fn passing_report() -> SimulationReport {
        SimulationReport {
            checks: Default::default(),
            accepted: false,
            backends: None,
            name: "deck [step-000001]".to_string(),
            netlist: "deck.cir".to_string(),
            passed: true,
            duration_secs: 0.1,
            error: None,
            error_details: None,
            measurements: Vec::new(),
        }
    }

    #[test]
    fn timeout_appends_one_failed_typed_ci_report_after_partial_success() {
        let mut reports = vec![passing_report()];
        ensure_cancellation_report(
            &mut reports,
            std::path::Path::new("deck.cir"),
            Some(2.5),
            crate::abort::AbortReason::Timeout,
        );
        assert_eq!(reports.len(), 2);
        assert!(reports[0].passed);
        assert!(!reports[1].passed);
        assert_eq!(reports[1].name, "deck [timed-out]");
        assert!(
            reports[1]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("2.5s"))
        );
        assert_eq!(
            reports[1]
                .error_details
                .as_ref()
                .map(|details| (details.code, details.category)),
            Some(("timed_out", "timeout"))
        );
        assert_eq!(reports[1].measurements.len(), 1);
        assert_eq!(reports[1].measurements[0].name, "__rspice_run_status__");
        assert!(!reports[1].measurements[0].passed);
    }

    #[test]
    fn a_deadline_normalizes_all_cancelled_coordinates_without_duplicate_reports() {
        let mut reports = vec![passing_report()];
        for (coordinate, error) in [
            ("run-000002", CliError::Interrupted),
            ("run-000003", CliError::TimedOut { seconds: 2.5 }),
        ] {
            let mut report = passing_report();
            report.passed = false;
            report.accepted = false;
            report.error = Some(error.to_string());
            let mut details = error.details();
            details.analysis_id = Some("tran-001".into());
            details.coordinate_id = Some(coordinate.into());
            report.error_details = Some(details);
            reports.push(report);
        }
        for _ in 0..2 {
            ensure_cancellation_report(
                &mut reports,
                std::path::Path::new("deck.cir"),
                Some(2.5),
                crate::abort::AbortReason::Timeout,
            );
        }
        assert_eq!(reports.len(), 3);
        assert!(reports[0].passed);
        assert!(reports[0].measurements.is_empty());
        for (report, coordinate) in reports[1..].iter().zip(["run-000002", "run-000003"]) {
            let details = report.error_details.as_ref().unwrap();
            assert_eq!((details.code, details.category), ("timed_out", "timeout"));
            assert_eq!(details.analysis_id.as_deref(), Some("tran-001"));
            assert_eq!(details.coordinate_id.as_deref(), Some(coordinate));
            assert_eq!(
                report.error.as_deref(),
                Some("Simulation timed out after 2.5s")
            );
            assert!(!report.passed);
            assert_eq!(report.measurements.len(), 1);
            assert!(!report.measurements[0].passed);
        }
    }

    #[test]
    fn existing_typed_cancellation_report_is_not_duplicated() {
        let interrupted = CliError::Interrupted;
        let mut reports = vec![SimulationReport {
            checks: Default::default(),
            accepted: false,
            backends: None,
            name: "deck [step-000002]".to_string(),
            netlist: "deck.cir".to_string(),
            passed: false,
            duration_secs: 0.2,
            error: Some(interrupted.to_string()),
            error_details: Some(interrupted.details()),
            measurements: Vec::new(),
        }];
        ensure_cancellation_report(
            &mut reports,
            std::path::Path::new("deck.cir"),
            None,
            crate::abort::AbortReason::Interrupt,
        );
        ensure_cancellation_report(
            &mut reports,
            std::path::Path::new("deck.cir"),
            None,
            crate::abort::AbortReason::Interrupt,
        );
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].measurements.len(), 1);
        assert_eq!(reports[0].measurements[0].name, "__rspice_run_status__");
        assert!(!reports[0].measurements[0].passed);
        assert_eq!(
            reports[0]
                .error_details
                .as_ref()
                .map(|details| (details.code, details.category)),
            Some(("interrupted", "cancellation"))
        );

        let suffix = format!("{}_{}", std::process::id(), reports.len());
        let json_path = std::env::temp_dir().join(format!("rspice_cancel_{suffix}.json"));
        let csv_path = std::env::temp_dir().join(format!("rspice_cancel_{suffix}.csv"));
        JsonMeasReporter::write(&reports, &json_path).expect("write cancellation JSON");
        CsvMeasReporter::write(&reports, &csv_path).expect("write cancellation CSV");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&json_path).expect("read cancellation JSON"))
                .expect("parse cancellation JSON");
        assert_eq!(json["failed"], 1);
        let csv = std::fs::read_to_string(&csv_path).expect("read cancellation CSV");
        assert!(csv.contains("__rspice_run_status__"), "{csv}");
        assert!(csv.contains(",false,Simulation interrupted,"), "{csv}");
        let _ = std::fs::remove_file(json_path);
        let _ = std::fs::remove_file(csv_path);
    }
}
