//! What a run says.
//!
//! A run writes two lines in the session's log, both anchored to it: one when
//! it starts, naming its analyses, and one when it ends, saying how. A deck's
//! run writes what it measured before that one, as SPICE programs do. Every
//! other line it writes goes in its own log, which the run owns: a header,
//! each analysis's figures, its warnings and failures, and a summary that is
//! the same text as the session's end line.

use super::*;
use crate::diagnostics::{LogAnchor, LogSeverity, LogSource};
use rspice_app_state::state::notices::NoticeSubject;
use rspice_results::family_metadata::AnalysisResultFamilyMetadata;
use rspice_simulation::runner::RowsLeftOut;
use rspice_vocabulary::run_log::RunLogLine;

fn now_ms() -> u64 {
    crate::time_compat::checked_unix_time_ms().unwrap_or_default()
}

/// Write one of the run's own lines into its log, and say where it is there.
///
/// A line whose run is gone goes to the session's log instead, so what it
/// says is not lost with the run; it then has no place in the run's log.
pub(super) fn write_run_line(
    model: &mut Model,
    run_sequence: Option<u64>,
    severity: LogSeverity,
    message: impl Into<String>,
) -> Option<usize> {
    write_line_of(model, run_sequence, severity, message.into(), None)
}

/// Write one of the run's own lines as [`write_run_line`] does; all the lines
/// of one `finding` are counted once.
fn write_line_of(
    model: &mut Model,
    run_sequence: Option<u64>,
    severity: LogSeverity,
    message: String,
    finding: Option<String>,
) -> Option<usize> {
    match run_sequence
        .and_then(|run_sequence| model.simulation.retained.run_by_sequence_mut(run_sequence))
    {
        Some(run) => {
            // The run's own lines are never withheld.
            let position = run.log.lines().len();
            let line = RunLogLine {
                unix_ms: now_ms(),
                severity,
                source: LogSource::Run,
                message,
            };
            run.log.push_called(line, None, finding);
            Some(position)
        }
        None => {
            model.record(severity, LogSource::Run, message);
            None
        }
    }
}

impl SimulationController {
    /// Write one of the active run's own lines into its log.
    pub(super) fn run_line(
        &self,
        model: &mut Model,
        severity: LogSeverity,
        message: impl Into<String>,
    ) {
        write_run_line(model, self.current_run_id, severity, message);
    }

    /// Write a warning into the active run's log that states `finding`, which
    /// the log counts once however many of its lines state it.
    pub(super) fn run_finding(&self, model: &mut Model, message: String, finding: String) {
        write_line_of(
            model,
            self.current_run_id,
            LogSeverity::Warning,
            message,
            Some(finding),
        );
    }

    /// Write one of the active run's own lines into its log, and say where
    /// it is there, for a finding the line states.
    pub(super) fn placed_run_line(
        &self,
        model: &mut Model,
        severity: LogSeverity,
        message: impl Into<String>,
    ) -> Option<usize> {
        write_run_line(model, self.current_run_id, severity, message)
    }

    /// The failure a failed run's end line quotes: the first error the run
    /// wrote about itself. Never that end line, which is written last and
    /// says only that the run failed.
    pub fn run_failure(
        run_sequence: u64,
        log: &rspice_vocabulary::run_log::RunLog,
    ) -> Option<&str> {
        let end_line = format!("Run {run_sequence} failed after ");
        log.lines()
            .iter()
            .find(|line| {
                line.source == LogSource::Run
                    && line.severity == LogSeverity::Error
                    && !line.message.starts_with(&end_line)
            })
            .map(|line| line.message.as_str())
    }
}

/// Open a run's log with its header and say in the session's log that it
/// started.
///
/// The header is `Run 3 · RSpice 0.1.0 (1a2b3c4d5) · inv_tb · 2026-10-16
/// 14:03:12 · desktop`. A field the run does not know is left out rather than
/// written as a placeholder.
pub(super) fn announce_run_start(
    state: &mut impl RunHost,
    run_sequence: u64,
    design: Option<&str>,
    analyses: &[&str],
) {
    let Some(run) = state
        .model()
        .simulation
        .retained
        .run_by_sequence(run_sequence)
    else {
        return;
    };
    // Watched from here, so a run that ends before a frame has seen it
    // running is still announced when it ends.
    let run_id = run.run_id;
    let test = run
        .prepared_receipt()
        .and_then(|receipt| receipt.simulation_plan_id());
    let netlisted = run
        .prepared_receipt()
        .and_then(|receipt| receipt.configuration())
        .map(|configuration| netlisted_under(state.model(), configuration));
    let mut header = vec![format!("Run {}", run.id), product_version()];
    header.extend(
        design
            .filter(|design| !design.is_empty())
            .map(str::to_owned),
    );
    header.extend(local_start_time(run.timestamp));
    header.extend(
        run.execution_target
            .map(|target| platform(target).to_owned()),
    );
    write_run_line(
        state.model_mut(),
        Some(run_sequence),
        LogSeverity::Info,
        header.join(" \u{b7} "),
    );
    let mut started = format!("Run {run_sequence} started: {}", analyses.join(", "));
    if let Some(netlisted) = netlisted {
        started.push_str(" · ");
        started.push_str(&netlisted);
    }
    state.model_mut().record_anchored(
        LogSeverity::Info,
        LogSource::Run,
        started,
        LogAnchor::ResultRun { run_sequence },
    );
    // What kept an earlier press from starting this test keeps it no longer.
    if let Some(test) = test {
        state
            .model_mut()
            .withdraw_notices(NoticeSubject::TestRefused(test));
    }
    state.runs_mut().run_watch.run_started(run_id);
}

/// The configuration a design's run netlisted under and the views it tried, as a design tool's
/// log names them: "configuration Mixed-signal · view list schematic, veriloga".
fn netlisted_under(
    model: &Model,
    configuration: &rspice_results::run_receipt::RunConfiguration,
) -> String {
    let views = configuration
        .id
        .and_then(|id| model.workspace.content.configuration_sets.find(id))
        .map(|set| set.executable_view_policy().join(", "))
        .filter(|views| !views.is_empty());
    match views {
        Some(views) => format!("configuration {} · view list {views}", configuration.name),
        None if configuration.id.is_none() => {
            format!("configuration {} · built-in view list", configuration.name)
        }
        None => format!("configuration {}", configuration.name),
    }
}

/// How many points of a sweep failed and what the first failed on: "1 of 6
/// points failed, the first at N = 1: ...". `None` where none did.
fn failed_points_words(failed: &[&str], points: usize) -> Option<String> {
    let first = failed.first()?;
    Some(format!(
        "{} of {} points failed, the first at {first}",
        grouped(failed.len() as u64),
        grouped(points as u64),
    ))
}

/// What a result lost of the points, trials or corners it was asked for.
pub(super) fn failed_members(result: &crate::simulation::SimulationResult) -> Option<String> {
    use crate::simulation::SimulationResult;
    let (failed, members, name) = match result {
        SimulationResult::Parametric {
            sweep_values,
            failed_points,
            ..
        } => {
            let failed: Vec<&str> = failed_points.iter().map(String::as_str).collect();
            return failed_points_words(&failed, sweep_values.len() + failed.len());
        }
        SimulationResult::MonteCarlo {
            num_failures,
            runs_requested,
            ..
        } => (*num_failures, *runs_requested, "trials"),
        SimulationResult::Corner {
            num_failures,
            corner_labels,
            ..
        } => (*num_failures, corner_labels.len(), "corners"),
        _ => return None,
    };
    (failed > 0).then(|| {
        format!(
            "{} of {} {name} failed",
            grouped(failed as u64),
            grouped(members as u64)
        )
    })
}

/// The points the sweeps of a run lost, over all its analyses.
fn failed_points(run: &crate::state::SimulationRun) -> Option<String> {
    let mut failed = Vec::new();
    let mut points = 0;
    for analysis in &run.analyses {
        if let Some(AnalysisResultFamilyMetadata::Parametric {
            sweep_values,
            failed_points,
            ..
        }) = &analysis.family_metadata
        {
            points += sweep_values.len() + failed_points.len();
            failed.extend(failed_points.iter().map(String::as_str));
        }
    }
    failed_points_words(&failed, points)
}

/// Close a run's log with its summary and write the same line in the
/// session's log.
///
/// Called once the run's lifecycle is terminal, which is when its elapsed
/// time is sealed. The counts are the log's own Error and Warning findings,
/// as Problems counts them, taken before the summary is added.
pub(super) fn announce_run_end(model: &mut Model, run_sequence: u64) {
    // A table file may have been written again while the run was reading it.
    model.start_looking_at_table_files();
    let Some(run) = model.simulation.retained.run_by_sequence_mut(run_sequence) else {
        return;
    };
    let unix_ms = now_ms();
    run.log.seal(unix_ms);
    let id = run.id;
    let elapsed = crate::quantity::format_elapsed(run.elapsed_time);
    let counts = || {
        let errors = run.log.findings(LogSeverity::Error);
        let warnings = run.log.findings(LogSeverity::Warning);
        let mut counts = format!(
            "{} {}, {} {}",
            grouped(errors as u64),
            if errors == 1 { "error" } else { "errors" },
            grouped(warnings as u64),
            if warnings == 1 { "warning" } else { "warnings" },
        );
        let suppressed = run.log.suppressed_warnings();
        if suppressed > 0 {
            counts.push_str(&format!(" ({} suppressed)", grouped(suppressed as u64)));
        }
        counts
    };
    let (severity, summary) = match run.lifecycle {
        SimulationRunLifecycle::Aborted => (
            LogSeverity::Warning,
            format!("Run {id} was cancelled after {elapsed}"),
        ),
        SimulationRunLifecycle::Completed => {
            let completed = format!("Run {id} completed in {elapsed}: {}", counts());
            match failed_points(run) {
                Some(failed) => (LogSeverity::Warning, format!("{completed}. {failed}")),
                None => (LogSeverity::Info, completed),
            }
        }
        // An interrupted run did not complete, whatever it finished first.
        SimulationRunLifecycle::Failed if run.analyses.iter().any(|analysis| analysis.success) => (
            LogSeverity::Error,
            format!("Run {id} completed with errors in {elapsed}: {}", counts()),
        ),
        _ => {
            let failure = SimulationController::run_failure(id, &run.log).map(str::to_owned);
            (
                LogSeverity::Error,
                match failure {
                    Some(failure) => format!("Run {id} failed after {elapsed}: {failure}"),
                    None => format!("Run {id} failed after {elapsed}"),
                },
            )
        }
    };
    let measured = measured_table(run).map(|table| (LogSeverity::Info, table));
    let lines = measured.into_iter().chain([(severity, summary)]);
    for (severity, message) in lines.collect::<Vec<_>>() {
        if let Some(run) = model.simulation.retained.run_by_sequence_mut(run_sequence) {
            run.log.push(RunLogLine {
                unix_ms,
                severity,
                source: LogSource::Run,
                message: message.clone(),
            });
        }
        model.record_anchored(
            severity,
            LogSource::Run,
            message,
            LogAnchor::ResultRun { run_sequence },
        );
    }
}

/// What a deck's run measured, a line a measurement under a heading, the
/// values in a column. `None` for a run of anything else, whose outputs its
/// test lists, and for one that measured nothing.
fn measured_table(run: &crate::state::SimulationRun) -> Option<String> {
    let of_a_deck = run.prepared_receipt().is_some_and(|receipt| {
        receipt.source_domain() == crate::state::AnalysisResultSourceDomain::ManualDeck
    });
    let measured = of_a_deck
        .then(|| rspice_results::point_readings::measured(run))
        .filter(|measured| !measured.is_empty())?;
    let width = measured
        .iter()
        .map(|measured| measured.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut table = format!("Run {} measured:", run.id);
    for measured in &measured {
        table.push_str(&format!(
            "\n  {:<width$}  {}",
            measured.name,
            measured.outcome()
        ));
    }
    Some(table)
}

/// One line for an analysis that completed: its name, its wall time and,
/// for a transient solve, what the solver did.
///
/// `Transient: 1.32 s, 1,204 steps accepted, 37 rejected, 5,512 Newton
/// iterations`. Only what the result's convergence report holds for that
/// kind of analysis is stated; an analysis without one states its time.
pub(super) fn analysis_figures(
    label: &str,
    elapsed: Option<std::time::Duration>,
    result: &crate::simulation::SimulationResult,
) -> String {
    use crate::simulation::SimulationResult;

    let mut figures = Vec::new();
    figures.extend(elapsed.map(|elapsed| crate::quantity::format_elapsed(elapsed.as_secs_f64())));
    // A transient-derived spectrum or FFT carries its source transient's
    // report; those steps were not this analysis's, so only a transient
    // solve states them.
    if let SimulationResult::Transient {
        convergence: Some(convergence),
        ..
    } = result
    {
        let report = &convergence.transient;
        match report.time_basis.as_ref() {
            Some(basis) => {
                figures.push(format!("{} steps accepted", grouped(basis.sample_count)));
                figures.push(format!("{} rejected", grouped(report.timestep_reductions)));
            }
            None => figures.push(format!(
                "{} steps rejected",
                grouped(report.timestep_reductions)
            )),
        }
        figures.push(format!(
            "{} Newton iterations",
            grouped(report.total_iterations)
        ));
    }
    if figures.is_empty() {
        format!("{label}: completed")
    } else {
        format!("{label}: {}", figures.join(", "))
    }
}

/// The product and version the About dialog shows, with its build when the
/// build knows it.
pub(super) fn product_version() -> String {
    let build = rspice_app_services::build_identity::BuildIdentity::source_hash();
    if build == "unknown" {
        concat!("RSpice ", env!("CARGO_PKG_VERSION")).to_owned()
    } else {
        format!("RSpice {} ({build})", env!("CARGO_PKG_VERSION"))
    }
}

/// When the run started, on the reader's clock: `2026-10-16 14:03:12`.
/// `None` when the run's clock did not know.
fn local_start_time(unix_seconds: f64) -> Option<String> {
    if !(unix_seconds.is_finite() && unix_seconds > 0.0) {
        return None;
    }
    let local = crate::time_compat::local_date_time((unix_seconds * 1_000.0) as u64)?;
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute(),
        local.second()
    ))
}

fn platform(target: crate::state::ExecutionTarget) -> &'static str {
    match target {
        crate::state::ExecutionTarget::LocalDesktop => "desktop",
        crate::state::ExecutionTarget::BrowserWorker => "browser",
        crate::state::ExecutionTarget::NativeMobile => "tablet",
    }
}

/// A time as "289.2 ps": four significant digits, as readouts show, then a space, the prefix and
/// the unit.
fn seconds(value: f64) -> String {
    let decade = if value == 0.0 {
        0
    } else {
        value.abs().log10().floor() as i32
    };
    let whole_digits = decade.rem_euclid(3) + 1;
    let text = rspice_vocabulary::quantity::engineering::format_engineering_display_with(
        value,
        rspice_vocabulary::quantity::engineering::EngineeringPrecision::UpTo(
            (4 - whole_digits).clamp(0, 3) as u8,
        ),
    );
    let prefix = text.find(char::is_alphabetic).unwrap_or(text.len());
    format!("{} {}s", &text[..prefix], &text[prefix..])
}

/// What the waveforms of a run that ended early leave out: its browser held them in memory, and
/// had no room for the rest.
pub(super) fn rows_left_out_words(left_out: &RowsLeftOut) -> String {
    let points = match left_out.rows {
        1 => "point".to_owned(),
        rows => format!("{} points", grouped(rows)),
    };
    format!(
        "The waveforms end at {}. The browser had no memory for the {points} the run solved after that, up to {}.",
        seconds(left_out.kept_to_s),
        seconds(left_out.solved_to_s),
    )
}

/// What the running task is doing, in the reader's words, as the engine names the stage it has
/// reached: "Flattening", "Preparing 1,048,576 devices", "DC operating point", "Transient
/// t = 5.2 ns of 10 ns · 52%". `None` once the task has ended, and before it has begun.
pub(super) fn phase_words(status: &SimulationStatus) -> Option<String> {
    Some(match status {
        SimulationStatus::Idle
        | SimulationStatus::Completed { .. }
        | SimulationStatus::Aborted { .. } => return None,
        SimulationStatus::Parsing => "Reading the deck".to_owned(),
        SimulationStatus::Building => "Building the circuit".to_owned(),
        SimulationStatus::Flattening => "Flattening".to_owned(),
        SimulationStatus::Preparing { devices } => format!(
            "Preparing {} device{}",
            grouped(*devices as u64),
            if *devices == 1 { "" } else { "s" }
        ),
        SimulationStatus::DcOperatingPoint => "DC operating point".to_owned(),
        SimulationStatus::DcSweep { source, progress } => {
            let sweep = match source.as_str() {
                "STEP" => "Parametric sweep".to_owned(),
                "TEMP" => "Temperature sweep".to_owned(),
                "CORNER" => "Corners".to_owned(),
                source => format!("DC sweep of {source}"),
            };
            format!("{sweep} · {}%", share_done(*progress))
        }
        SimulationStatus::Transient { time, stop_time } => match status.progress() {
            Some(fraction) => format!(
                "Transient t = {} of {} · {}%",
                seconds(*time),
                seconds(*stop_time),
                share_done(fraction)
            ),
            None => "Transient".to_owned(),
        },
        SimulationStatus::AcAnalysis { solved } => with_share("AC analysis", *solved),
        SimulationStatus::NoiseAnalysis { solved } => with_share("Noise analysis", *solved),
        SimulationStatus::MonteCarlo { trials: 0, .. } => "Monte Carlo".to_owned(),
        SimulationStatus::MonteCarlo { done, trials } => with_share(
            &format!(
                "Monte Carlo, trial {} of {}",
                grouped((done + 1).min(*trials) as u64),
                grouped(*trials as u64)
            ),
            status.progress(),
        ),
        SimulationStatus::PoleZero => "Pole-zero analysis".to_owned(),
        SimulationStatus::Sensitivity => "Sensitivity analysis".to_owned(),
        SimulationStatus::PostProcessing => "Post-processing".to_owned(),
        SimulationStatus::Finishing => "Gathering results".to_owned(),
    })
}

/// A share done in whole percent, as the status bar rounds it.
fn share_done(share: f32) -> u8 {
    crate::simulation::status::simulation_progress_percent(f64::from(share))
}

/// `words`, with the share done of what they name where there is one.
fn with_share(words: &str, share: Option<f32>) -> String {
    match share {
        Some(share) => format!("{words} \u{b7} {}%", share_done(share)),
        None => words.to_owned(),
    }
}

/// A count with its thousands grouped: `5,512`.
pub(super) fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index != 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::controller::test_host::RunTestHost;

    #[test]
    fn a_run_names_its_stage_with_its_device_count_grouped_and_its_time() {
        assert_eq!(
            phase_words(&SimulationStatus::Preparing { devices: 1_048_576 }).as_deref(),
            Some("Preparing 1,048,576 devices")
        );
        assert_eq!(
            phase_words(&SimulationStatus::MonteCarlo {
                done: 1_249,
                trials: 5_000
            })
            .as_deref(),
            Some("Monte Carlo, trial 1,250 of 5,000 \u{b7} 25%")
        );
        for (solved, words) in [
            (Some(0.42), "AC analysis \u{b7} 42%"),
            (None, "AC analysis"),
        ] {
            assert_eq!(
                phase_words(&SimulationStatus::AcAnalysis { solved }).as_deref(),
                Some(words)
            );
        }
        assert_eq!(
            phase_words(&SimulationStatus::Transient {
                time: 5.2e-9,
                stop_time: 10e-9
            })
            .as_deref(),
            Some("Transient t = 5.2 ns of 10 ns · 52%")
        );
        assert_eq!(
            phase_words(&SimulationStatus::Transient {
                time: 289.203e-12,
                stop_time: 10e-9
            })
            .as_deref(),
            Some("Transient t = 289.2 ps of 10 ns · 3%")
        );
        assert_eq!(phase_words(&SimulationStatus::Idle), None);
    }

    /// A browser run that outgrew the page's memory says where its
    /// waveforms end and what they leave out.
    #[test]
    fn a_run_says_what_the_browser_had_no_memory_for() {
        let left_out = |rows| {
            rows_left_out_words(&RowsLeftOut {
                kept_to_s: 1.2e-3,
                rows,
                solved_to_s: 3.0e-3,
            })
        };
        assert_eq!(
            left_out(1_234_567),
            "The waveforms end at 1.2 ms. The browser had no memory for the 1,234,567 points the run solved after that, up to 3 ms."
        );
        assert_eq!(
            left_out(1),
            "The waveforms end at 1.2 ms. The browser had no memory for the point the run solved after that, up to 3 ms."
        );
    }

    #[test]
    fn counts_group_their_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1_204), "1,204");
        assert_eq!(grouped(1_000_000), "1,000,000");
    }

    #[test]
    fn an_interrupted_run_failed_though_an_analysis_completed_first() {
        let mut state = RunTestHost::default();
        let run_sequence = state.model.simulation.start_run().id;
        let run = state
            .model
            .simulation
            .retained
            .run_by_sequence_mut(run_sequence)
            .expect("the run is retained");
        run.mark_running().expect("the run starts");
        run.analyses.push(crate::state::AnalysisResult::new(
            1,
            crate::state::AnalysisType::DcOp,
            "DC Operating Point",
        ));
        run.finish_lifecycle(SimulationRunLifecycle::Interrupted)
            .expect("the run is interrupted");
        let interruption = "Interrupted: the design it was running was closed or replaced";
        write_run_line(
            &mut state.model,
            Some(run_sequence),
            LogSeverity::Error,
            interruption,
        );

        announce_run_end(&mut state.model, run_sequence);

        let summary = state
            .model
            .log_buffer
            .entries()
            .last()
            .expect("the session's end line")
            .message
            .clone();
        assert!(
            summary.starts_with(&format!("Run {run_sequence} failed after "))
                && summary.ends_with(&format!(": {interruption}")),
            "{summary}"
        );
    }

    #[test]
    fn an_analysis_without_a_convergence_report_states_its_time() {
        let result = crate::simulation::SimulationResult::Ac {
            convergence: None,
            frequencies: Vec::new(),
            waveforms: Default::default(),
            measurements: Vec::new(),
            reference_impedances_ohm: None,
            noise_reference_temperature_kelvin: None,
        };
        assert_eq!(
            analysis_figures("AC", Some(std::time::Duration::from_millis(210)), &result),
            "AC: 0.210 s"
        );
    }
}
