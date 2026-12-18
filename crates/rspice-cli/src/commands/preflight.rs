//! Bounded, non-executing request validation shared by `check` and `run`.

use crate::cli::CliError;
use rspice_core::execution::control::{
    ControlError, ControlErrorKind, ControlLimits, ControlProgram,
};
use rspice_core::netlist::{AnalysisCommand, ControlScriptSource, DcSweepSpec, Netlist};
use rspice_core::{ResourceKind, ResourceLimitError, ResourceLimits};
use std::path::Path;

pub(crate) fn control_program(
    script: &ControlScriptSource,
    input: &Path,
    limits: ResourceLimits,
) -> Result<ControlProgram, CliError> {
    ControlProgram::parse_deck_with_abort(
        script.text(),
        ControlLimits {
            max_source_bytes: limits.max_expanded_source_bytes,
            max_source_lines: limits.max_netlist_lines,
            max_loop_values: limits.max_batch_runs,
            ..ControlLimits::default()
        },
        &crate::abort::ProcessAbort,
    )
    .map_err(|error| control_error(error, script, input))
}

pub(crate) fn control_error(
    error: ControlError,
    script: &ControlScriptSource,
    input: &Path,
) -> CliError {
    if error.kind == ControlErrorKind::Aborted {
        return CliError::Interrupted;
    }
    CliError::ControlScriptError {
        origin: script.origin(error.line).cloned().unwrap_or_else(|| {
            rspice_core::netlist::NetlistSourceLocation::in_file(input, error.line)
        }),
        source: error,
    }
}

fn invalid(message: impl std::fmt::Display) -> CliError {
    CliError::InvalidArgument {
        message: message.to_string(),
        suggestion: None,
    }
}

/// A sweep retains at least one value per point, so its point count is
/// checked against the retained-value limit before anything solves.
fn values_limit(requested: usize, limit: usize) -> CliError {
    rspice_core::SimulationError::ResourceLimit(ResourceLimitError {
        resource: ResourceKind::ResultValues,
        requested,
        limit,
    })
    .into()
}

fn frequency(
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start: f64,
    stop: f64,
    limits: ResourceLimits,
) -> Result<(), CliError> {
    use rspice_core::analysis::FrequencyGridError;
    rspice_core::analysis::ac::try_ac_sweep_point_count_bounded_with_abort(
        variation,
        points,
        start,
        stop,
        limits.max_result_values,
        &crate::abort::ProcessAbort,
    )
    .map(|_| ())
    .map_err(|error| match error {
        FrequencyGridError::Aborted => CliError::Interrupted,
        FrequencyGridError::LimitExceeded { requested, limit } => values_limit(requested, limit),
        error => invalid(error),
    })
}

fn dc_points(spec: DcSweepSpec, limits: ResourceLimits) -> Result<usize, CliError> {
    use rspice_core::netlist::SweepPointGenerationError;
    let values = spec
        .points_bounded_with_abort(limits.max_result_values, &crate::abort::ProcessAbort)
        .map_err(|error| match error {
            SweepPointGenerationError::Aborted => CliError::Interrupted,
            SweepPointGenerationError::LimitExceeded { requested, limit } => {
                values_limit(requested, limit)
            }
            error => invalid(error),
        })?;
    if values.is_empty() {
        return Err(invalid("DC sweep must produce at least one finite point"));
    }
    Ok(values.len())
}

pub(crate) fn netlist(
    netlist: &Netlist,
    input: &Path,
    limits: ResourceLimits,
    transient_stop: Option<f64>,
) -> Result<(), CliError> {
    if let Some(script) = netlist.control_script.as_deref() {
        control_program(script, input, limits)?;
        // Declarative cards may be executed by `run`, but a script is also
        // allowed to replace them. Validate the program without executing it.
        return Ok(());
    }
    measurement_analyses(netlist)?;
    for (index, analysis) in netlist.analyses.iter().enumerate() {
        let result = analysis_request(netlist, analysis, limits, transient_stop);
        result.map_err(|error| {
            CliError::reported(
                format!("analysis {}: {error}", index + 1),
                Some(error.details()),
            )
        })?;
    }
    Ok(())
}

/// The analysis whose run evaluates a `.MEAS` card of `kind`, or `None`
/// for a kind no analysis evaluates a measure for.
pub(crate) fn measuring_analysis(kind: &str) -> Option<&'static str> {
    Some(match kind.to_ascii_uppercase().as_str() {
        "OP" => "OP",
        "TRAN" | "TRAN_CONT" | "FFT" => "TRAN",
        "DC" | "DC_CONT" => "DC",
        "AC" | "AC_CONT" => "AC",
        "NOISE" | "NOISE_CONT" => "NOISE",
        _ => return None,
    })
}

/// A `.MEAS` card that reads an analysis no measure can read is refused
/// before anything solves, not reported as a failed measure after the run.
/// The sentence is the whole message: nothing has run to fail.
fn measurement_analyses(netlist: &Netlist) -> Result<(), CliError> {
    let Some(measure) = netlist
        .measurements
        .iter()
        .find(|measure| measuring_analysis(&measure.analysis).is_none())
    else {
        return Ok(());
    };
    let sentence = unread_analysis(&measure.name, &measure.analysis);
    let details = CliError::from(rspice_core::SimulationError::Netlist(sentence.clone())).details();
    Err(CliError::reported(sentence, Some(details)))
}

/// Why the measure `name` is never evaluated: it reads `analysis`, which no
/// measure reads. The preflight refuses with it, and a control script's deck,
/// which skips the preflight, fails the measure with it.
pub(crate) fn unread_analysis(name: &str, analysis: &str) -> String {
    format!(
        "The measure '{name}' reads the {} analysis, but a measure reads only the OP, TRAN, DC, \
         AC and NOISE analyses.",
        analysis.to_ascii_uppercase()
    )
}

fn analysis_request(
    netlist: &Netlist,
    analysis: &AnalysisCommand,
    limits: ResourceLimits,
    transient_stop: Option<f64>,
) -> Result<(), CliError> {
    match analysis {
        AnalysisCommand::AcData { .. } | AnalysisCommand::NoiseData { .. } => {
            rspice_core::Engine::validate_frequency_data_request_with_abort(
                netlist,
                analysis,
                limits,
                &crate::abort::ProcessAbort,
            )
            .map_err(CliError::from)
        }
        AnalysisCommand::Tran {
            step,
            stop,
            start,
            max_step,
            ..
        } => rspice_core::execution::resolve_transient_maximum_step(
            *step,
            transient_stop.unwrap_or(*stop),
            *start,
            *max_step,
        )
        .map(|_| ())
        .map_err(invalid),
        AnalysisCommand::Ac {
            variation,
            points,
            start_freq,
            stop_freq,
        }
        | AnalysisCommand::Noise {
            variation,
            points,
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisCommand::Sp {
            variation,
            points,
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisCommand::Stb {
            variation,
            points,
            start_freq,
            stop_freq,
            ..
        }
        | AnalysisCommand::Disto {
            variation,
            points,
            start_freq,
            stop_freq,
            ..
        } => frequency(*variation, *points, *start_freq, *stop_freq, limits),
        AnalysisCommand::Sensitivity {
            ac_sweep: Some(sweep),
            ..
        } => frequency(
            sweep.variation,
            sweep.points,
            sweep.start_freq,
            sweep.stop_freq,
            limits,
        ),
        AnalysisCommand::Dc {
            start,
            stop,
            step,
            mode,
            sweep2,
            further_sweeps,
            ..
        } => {
            let inner = dc_points(
                DcSweepSpec {
                    start: *start,
                    stop: *stop,
                    step: *step,
                    mode: mode.clone(),
                    restart: false,
                },
                limits,
            )?;
            let outer = sweep2
                .iter()
                .chain(further_sweeps)
                .try_fold(1usize, |count, sweep| {
                    dc_points(sweep.spec(), limits).map(|points| count.saturating_mul(points))
                })?;
            let count = inner.saturating_mul(outer);
            if count > limits.max_result_values {
                Err(values_limit(count, limits.max_result_values))
            } else {
                Ok(())
            }
        }
        AnalysisCommand::Pss(card) => rspice_core::analysis::PssConfig::from(card.as_ref())
            .validate()
            .map_err(invalid),
        AnalysisCommand::Pac(card) => rspice_core::analysis::PacConfig::from(card.as_ref())
            .validate()
            .map_err(invalid),
        AnalysisCommand::Pxf(card) => rspice_core::analysis::PacConfig::from(card.as_ref())
            .validate()
            .map_err(invalid),
        AnalysisCommand::Hb(card) => {
            rspice_core::analysis::HbConfig::from_hb_card(card, &netlist.options)
                .map(|_| ())
                .map_err(invalid)
        }
        AnalysisCommand::Qpss(card) => rspice_core::engine::QpssConfig::from_qpss_card(card)
            .map(|_| ())
            .map_err(CliError::from),
        // The noise keywords are read before the steady state solves.
        AnalysisCommand::Psp(card) => {
            rspice_core::analysis::s_param::PeriodicPortNoiseReference::from_psp_card(card)
                .map(|_| ())
                .map_err(CliError::from)
        }
        // Remaining typed cards validate their scalar contracts while parsing.
        _ => Ok(()),
    }
}

/// Static checking visits all authored commands, including conditional bodies.
/// Substituted arguments are checked during execution after their values exist.
pub(crate) fn check_requests(
    netlist: &Netlist,
    input: &Path,
    limits: ResourceLimits,
) -> Result<Vec<usize>, CliError> {
    use rspice_core::engine::{ControlCircuit, ControlExecutionError};
    let Some(script) = netlist.control_script.as_deref() else {
        return self::netlist(netlist, input, limits, None).map(|()| Vec::new());
    };
    let program = control_program(script, input, limits)?;
    // A `run` with no analysis card left is harmless once the script runs an
    // analysis of its own, as ngspice's `tran` before `run` does.
    let runs_analysis = program
        .authored_commands()
        .any(|command| ControlCircuit::is_analysis_command(&command));
    let mut deferred = Vec::new();
    for command in program.authored_commands() {
        ControlCircuit::validate_command_name(&command)
            .map_err(|error| control_error(error, script, input))?;
        let located = |error: CliError| {
            let location = script.origin(command.line).cloned().unwrap_or_else(|| {
                rspice_core::netlist::NetlistSourceLocation::in_file(input, command.line)
            });
            let mut details = error.details();
            details.line = Some(location.line);
            details.path = location
                .path
                .as_ref()
                .map(|path| path.display().to_string());
            CliError::reported(format!("{location}: {error}"), Some(details))
        };
        if command.name == "run" {
            if command.arguments.contains('$') {
                deferred.push(command.line);
            } else if !command.arguments.is_empty() {
                return Err(located(invalid("run does not accept arguments")));
            }
            let mut count = 0;
            for analysis in &netlist.analyses {
                if matches!(
                    analysis,
                    AnalysisCommand::Four { .. }
                        | AnalysisCommand::Step(_)
                        | AnalysisCommand::Temp { .. }
                ) {
                    continue;
                }
                ControlCircuit::validate_analysis_support(analysis, command.line)
                    .map_err(|error| control_error(error, script, input))?;
                analysis_request(netlist, analysis, limits, None).map_err(located)?;
                count += 1;
            }
            if count == 0 && !runs_analysis {
                return Err(located(invalid(
                    "run has no declarative analysis to execute",
                )));
            }
        } else if ControlCircuit::is_analysis_command(&command) {
            if command.arguments.contains('$') {
                deferred.push(command.line);
                continue;
            }
            let analysis = ControlCircuit::parse_analysis_command(
                &command,
                limits,
                &crate::abort::ProcessAbort,
            )
            .map_err(|error| match error {
                ControlExecutionError::Command(error) => control_error(error, script, input),
                ControlExecutionError::Simulation { source, .. } => located(source.into()),
                ControlExecutionError::Configuration { source, .. } => located(source.into()),
            })?;
            analysis_request(netlist, &analysis, limits, None).map_err(located)?;
        }
    }
    Ok(deferred)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_periodic_scattering_cards_noise_keywords_are_read_before_anything_solves() {
        for card in [".PSP", ".HBSP"] {
            let check = |keywords: &str| {
                let deck = Netlist::parse(&format!(
                    "ports\nR1 a b 50\nP1 a 0 PORT=1 Z0=50 DC 0\nP2 b 0 PORT=2 Z0=50 DC 0\n\
                     .pss fund=1Meg\n.hb 1Meg\n{card} LIN 2 1k 2k{keywords}\n.end\n"
                ))
                .expect("the deck parses");
                netlist(
                    &deck,
                    Path::new("ports.cir"),
                    ResourceLimits::default(),
                    None,
                )
                .map(|_| ())
            };
            assert!(check("").is_ok(), "{card} with no noise");
            assert!(
                check(" DONOISE=YES NOISEIN=1 NOISEOUT=2").is_ok(),
                "{card} with its noise parameters"
            );
            let error = check(" NOISEIN=1 NOISEOUT=2").expect_err(card).to_string();
            assert!(
                error.contains(&format!(
                    "{card}: noise parameters are derived from the noise correlations; set \
                     DONOISE=YES, or remove NOISEIN= and NOISEOUT="
                )),
                "{error}"
            );
        }
    }
}
