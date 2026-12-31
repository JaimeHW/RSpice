//! Digital-only execution uses the same testbench host, console, verdict
//! and atomic report set as an HDL model embedded in a deck.

mod sources;

use super::publish::{
    self,
    destinations::{self, Role},
};
use crate::{
    abort::{self, AbortReason},
    checks::RunChecks,
    cli::{CliError, Config, ReportFormat, hdl::HdlRunArgs, map_atomic_output_error},
    console::{HdlConsole, HdlOutput},
    report::{JUnitReporter, SimulationReport, TapReporter},
};
use rspice_core::{
    config::{HdlOutputRecord, HdlOutputSink, HdlStream},
    xspice::verilog::{
        DigitalRunError, HdlTestbenchEnd, HdlTestbenchOptions, HdlTestbenchReport, SourceLanguage,
        TestbenchControl, run_digital_testbench_observed,
    },
};
use rspice_output::{AtomicArtifactFile, StagedArtifact};
use std::{
    cell::Cell,
    io::{self, BufWriter, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Debug)]
struct Bench<'a> {
    console: HdlConsole,
    vcd: Option<Trace<'a>>,
}

#[derive(Debug)]
struct Trace<'a> {
    output: &'a HdlOutput,
    path: &'a Path,
    writer: Mutex<BufWriter<AtomicArtifactFile>>,
}

impl HdlOutputSink for Bench<'_> {
    fn emit(&self, record: &HdlOutputRecord) {
        if let HdlStream::File { handle: 0, .. } = record.stream
            && let Some(trace) = &self.vcd
        {
            let mut writer = trace
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = writer.write_all(record.text.as_bytes()) {
                trace
                    .output
                    .failed(CliError::output_error(trace.path, error));
            }
        } else {
            self.console.emit(record);
        }
    }
}

impl<'a> Bench<'a> {
    fn new(args: &'a HdlRunArgs, output: &'a Arc<HdlOutput>) -> Result<Self, CliError> {
        let vcd = args
            .vcd
            .as_ref()
            .map(|path| {
                AtomicArtifactFile::prepare(path)
                    .map(|file| Trace {
                        path,
                        output,
                        writer: Mutex::new(BufWriter::new(file)),
                    })
                    .map_err(|e| CliError::output_error(path, e.into_io_error()))
            })
            .transpose()?;
        let stdout = args.summary.as_deref().is_some_and(super::is_stdin);
        Ok(Self {
            console: HdlConsole::new(output.clone(), stdout),
            vcd,
        })
    }

    fn stage_trace(self) -> Result<(), CliError> {
        let Some(Trace { path, writer, .. }) = self.vcd else {
            return Ok(());
        };
        let prepared = writer
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .into_inner()
            .map_err(|e| e.into_error())
            .and_then(|file| file.prepare_for_commit().map_err(|e| e.into_io_error()))
            .map_err(|e| CliError::output_error(path, e))?;
        publish::adopt_report(StagedArtifact::from_prepared(prepared))
    }
}

fn valid(args: &HdlRunArgs) -> Result<(), CliError> {
    let invalid = |message: &str| CliError::InvalidArgument {
        message: message.into(),
        suggestion: None,
    };
    if [args.vcd.as_deref(), args.report_file.as_deref()]
        .into_iter()
        .flatten()
        .any(super::is_stdin)
    {
        return Err(invalid("only --summary accepts '-' for HDL output"));
    }
    for directory in args.include_dirs.iter().chain(args.hdl_run_dir.iter()) {
        if !directory.is_dir() {
            return Err(invalid(&format!(
                "{} is not a directory",
                directory.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn execute(args: HdlRunArgs, config: &Config, quiet: bool) -> Result<(), CliError> {
    valid(&args)?;
    abort::install_interrupt_handler();
    let _timeout = args.timeout.map(abort::arm_timeout).transpose()?;
    let start = Instant::now();
    let reports: Vec<_> = [
        (Role::WAVE, args.vcd.as_deref()),
        (Role::REPORT, args.report_file.as_deref()),
        (
            Role::SUMMARY,
            args.summary.as_deref().filter(|p| !super::is_stdin(p)),
        ),
    ]
    .into_iter()
    .filter_map(|(role, path)| path.map(|p| (role, p)))
    .collect();
    let (destinations, scope) = destinations::begin(&[], &reports)?;
    for input in config.source_paths() {
        destinations.protect(input)?;
    }
    let limits = config.resources.limits();
    let provider = super::compile_va::source_provider(limits)
        .with_path_guard(|path| destinations::protect(path).map_err(io::Error::other));
    let sources = sources::load(&args.inputs.files, &provider, limits);
    destinations.finish()?;
    // Relative roots name a relocatable unit. Its headers must not embed
    // the current checkout in `__FILE__ or diagnostic source locations.
    let provider = if sources
        .as_ref()
        .is_ok_and(|roots| roots.iter().all(|(path, _)| path.is_relative()))
    {
        provider
            .with_logical_root(Path::new("."))
            .map_err(|source| CliError::InputReadError {
                path: ".".into(),
                source,
            })?
    } else {
        provider
    };
    let inputs_ready = Cell::new(false);
    let mut include_dirs = super::input::hdl_include_paths(&args.include_dirs, config)?;
    if let Ok(sources) = &sources {
        include_dirs.extend(sources::include_roots(sources, config.isolated));
    }
    let output = Arc::new(HdlOutput::new(None, args.hdl_output_bytes));
    let bench = Bench::new(&args, &output)?;
    let options = HdlTestbenchOptions {
        verilog_mode: true,
        source_language: args.systemverilog.then_some(SourceLanguage::SystemVerilog),
        write_files: true,
        top_module: Some(args.top.clone()),
        include_dirs,
        plusargs: args.inputs.plusargs.clone(),
        seed: args.seed,
        delay_select: args.hdl_delay_select.core(),
        timing_checks: args.hdl_timing_checks,
        path_delays: args.hdl_path_delays,
        run_directory: args.hdl_run_dir.clone(),
        unrestricted_io: args.hdl_unrestricted_io,
        ..Default::default()
    };
    // Floating-point seconds cannot distinguish a long fractional tail
    // from the next event, or consecutive large tick counts. Floor the
    // authored decimal directly on the elaborated design's grid.
    let end_tick = |precision: i8| {
        let Some(end) = &args.end_time else {
            return Ok(u64::MAX);
        };
        match end.grid_position(i64::from(precision)) {
            None | Some((u64::MAX, false)) => Err(
                rspice_core::xspice::event_scheduler::SchedulerError::SecondsNotRepresentable {
                    seconds: end.value(),
                },
            ),
            Some((tick, _)) => Ok(tick),
        }
    };
    let control = TestbenchControl {
        provider: Some(&provider),
        output: Some(&bench),
        capture_vcd: args.vcd.is_some(),
        cancelled: Some(&|| abort::reason().is_some() || output.delivery_failed()),
        defines: &args.defines,
        end_tick: Some(&end_tick),
        inputs_ready: Some(&|| inputs_ready.set(true)),
        check_write: Some(|path| {
            destinations::current()
                .map_or(Ok(()), |registry| registry.reserve(path, Role::HDL_FILE))
                .map_err(|e| e.to_string())
        }),
        ..Default::default()
    };
    let (sources, result) = match sources {
        Ok(sources) => {
            let result = match run_digital_testbench_observed(&sources, &options, control) {
                // A lost consumer stops even a free-running bench. Leave the
                // I/O error to publication so a real HDL failure on the
                // same event can still be reported alongside it.
                Err(DigitalRunError::Scheduler(
                    rspice_core::xspice::event_scheduler::SchedulerError::Aborted,
                )) if output.delivery_failed() => Ok(None),
                Err(error) => Err(digital_error(error, &args, &sources[0].0)),
                Ok(report) => Ok(Some(report)),
            };
            (sources, result)
        }
        Err(error) => (Vec::new(), Err(error)),
    };
    let aborted = abort::finish();
    // A report must never overwrite an HDL source, including an include
    // whose contents triggered an error during preprocessing.
    destinations.finish()?;
    drop(scope);
    let (completed, mut failure) = match (aborted, result) {
        (Some(AbortReason::Interrupt), _) => (None, Some(CliError::Interrupted)),
        (Some(AbortReason::Timeout), _) => (
            None,
            Some(CliError::TimedOut {
                seconds: args.timeout.unwrap_or_default(),
            }),
        ),
        (None, Err(error @ CliError::InvalidArgument { .. })) => return Err(error),
        (None, Err(error)) => (None, Some(error)),
        (None, Ok(report)) => (report, None),
    };
    let error = failure.as_ref().map(ToString::to_string);
    let checks = RunChecks::digital(&bench.console, error.clone());
    let mut report = SimulationReport {
        checks,
        accepted: false,
        passed: false,
        name: args.top.clone(),
        netlist: sources
            .first()
            .map(|(path, _)| path.display().to_string())
            .unwrap_or_default(),
        error,
        error_details: failure.as_ref().map(CliError::details),
        duration_secs: start.elapsed().as_secs_f64(),
        measurements: Vec::new(),
        backends: None,
    };
    report.finalize(false);
    if failure.is_none() && !report.accepted {
        failure = Some(CliError::VerificationFailed {
            message: report.failure_summary(),
        });
    }
    let publish = || {
        output.check_delivery()?;
        if let Some(text) = output.truncation() {
            crate::observability::diagnostic("hdl_output_truncated", None, text);
        }
        // On incomplete preprocessing, even a seemingly unrelated path
        // may be an unread include. Preserve every file, including any
        // previous receipt. The current invocation can still use stdout.
        if !inputs_ready.get() && !reports.is_empty() {
            crate::observability::diagnostic(
                "hdl_reports_skipped",
                None,
                "No HDL files published because input loading or preprocessing did not finish. Use --summary - for the current failure.",
            );
        }
        let transaction = publish::begin()?;
        if completed.is_some() {
            bench.stage_trace()?;
        }
        if let Some(path) = &args.report_file
            && inputs_ready.get()
        {
            let reports = std::slice::from_ref(&report);
            match args.report_format {
                Some(ReportFormat::Tap) => TapReporter::write(reports, path)?,
                _ => JUnitReporter::write(reports, path)?,
            }
        }
        let mut stdout = None;
        if let Some(path) = &args.summary
            && (inputs_ready.get() || super::is_stdin(path))
        {
            let json = summary(
                &args,
                &sources,
                &report,
                completed.as_ref(),
                &output,
                aborted,
            );
            if super::is_stdin(path) {
                stdout = Some(json);
            } else {
                publish::set_manifest(path, |writer| {
                    serde_json::to_writer_pretty(&mut *writer, &json)
                        .map_err(|error| CliError::output_json_error(path, error))?;
                    writeln!(writer).map_err(|error| CliError::output_error(path, error))
                })
                .map_err(|e| map_atomic_output_error(path, e))?;
            }
        }
        transaction.commit_reports(|| {
            if let Some(doc) = stdout {
                crate::console::json(&doc, true)?;
            } else if !quiet && report.accepted {
                crate::console::line(format_args!(
                    "Testbench {} completed in {:.3}s.",
                    args.top, report.duration_secs
                ))?;
            }
            Ok(())
        })
    };
    if let Err(error) = publish() {
        return Err(CliError::publication_failure(failure, error, &[]));
    }
    failure.map_or(Ok(()), Err)
}

fn digital_error(error: DigitalRunError, args: &HdlRunArgs, source: &Path) -> CliError {
    match error {
        DigitalRunError::Scheduler(
            rspice_core::xspice::event_scheduler::SchedulerError::SecondsNotRepresentable {
                ..
            },
        ) if args.end_time.is_some() => CliError::InvalidArgument {
            message: "--end-time is outside the selected design's tick range".into(),
            suggestion: None,
        },
        DigitalRunError::SourceLimit { limit, path } => {
            super::compile_va::source_limit(path.unwrap_or_else(|| source.to_owned()), limit)
        }
        DigitalRunError::Compile { .. }
        | DigitalRunError::NoDigitalContent { .. }
        | DigitalRunError::MixedSignalModule { .. } => CliError::HdlInput {
            message: error.to_string(),
        },
        _ => CliError::simulation_error_in(error.to_string(), "hdl"),
    }
}

fn summary(
    args: &HdlRunArgs,
    sources: &sources::Sources,
    report: &SimulationReport,
    completed: Option<&HdlTestbenchReport>,
    output: &HdlOutput,
    aborted: Option<AbortReason>,
) -> serde_json::Value {
    let status = match aborted {
        Some(AbortReason::Interrupt) => "interrupted",
        Some(AbortReason::Timeout) => "timed_out",
        None if report.accepted => "passed",
        None => "failed",
    };
    let end = completed.map(|run| match run.end {
        HdlTestbenchEnd::Finished => "finish",
        HdlTestbenchEnd::Stopped => "stop",
        HdlTestbenchEnd::Fatal => "fatal",
        HdlTestbenchEnd::Quiescent => "quiescent",
        HdlTestbenchEnd::TickCeiling => "end_time",
    });
    let mut summary = crate::observability::envelope(
        "rspice.hdl.summary",
        serde_json::json!({
            "top":args.top,
            "sources":sources.iter().map(|(path,_)|path).collect::<Vec<_>>(),
            "seed":args.seed,
            "timing":{
                "end_seconds":args.end_time.as_ref().map(|time|time.value()),
                "delay_select":format!("{:?}",args.hdl_delay_select).to_ascii_lowercase(),
                "timing_checks":args.hdl_timing_checks,"path_delays":args.hdl_path_delays,
            },
            "end":end,"end_tick":completed.map(|r|r.end_tick),
            "end_seconds":completed.map(|r|r.end_seconds),
            "finish_level":completed.and_then(|r|r.finish_level),
            "vcd":args.vcd.as_deref().filter(|_|completed.is_some()),
            "duration_secs":report.duration_secs,"status":status,
            "passed":report.passed,"accepted":report.accepted,
            "error":report.error,"error_details":report.error_details,
            "analyses":report.checks.analyses,
            "hdl_failures":report.checks.hdl_failures,
            "hdl_output":output.stats(),"omitted_hdl":report.checks.omitted_hdl,
            "hdl_diagnostics":report.checks.hdl.iter().filter_map(|(source,record)|crate::checks::hdl_json(&report.name,source,record)).collect::<Vec<_>>(),
        }),
    );
    if let Some(run) = completed.filter(|run| !run.properties.is_empty()) {
        summary["properties"] = serde_json::json!(run.properties);
    }
    summary
}
