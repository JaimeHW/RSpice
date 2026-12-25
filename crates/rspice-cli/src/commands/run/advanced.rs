//! Sweeps, RF, and statistical analyses: `.STEP`, `.HB`, `.SP`, Monte Carlo,
//! plus the `--pss-freq`, `--sparam`, and `--corners` command-line modes.
//!
//! The `.HB` and PSS writers live here because both routes — an authored card
//! and a command-line mode — publish the same artifact. The authored periodic
//! family that consumes an `.HB`/`.PSS` carrier is in [`super::periodic`].
//!
//! Two S-parameter paths live here and write different tags. The `.SP` card
//! solves the N ports the deck declares with `PORT` voltage sources (`sp`
//! tag); `--sparam` drives four explicitly named nodes as a two-port over the
//! deck's `.AC` sweep (`sparam` tag). Both write Touchstone when the `-o`
//! extension matches the port count or names generic `.snp`/`.ts` output,
//! and the standard complex tables otherwise.
//!
//! Corner sweeps re-elaborate the deck per corner on `--jobs` workers,
//! tagging each corner's output so workers never collide.

use rspice_core::analysis::s_param;
use rspice_core::execution::SignalSchema;

use super::RunContext;
use crate::cli::{CliError, map_atomic_output_error};
use crate::commands::export_table::ExportTable;
use crate::commands::{publish, truncate};

pub(super) fn ensure_not_cancelled(ctx: &RunContext<'_>) -> Result<(), CliError> {
    if crate::abort::reason().is_some() {
        Err(super::cancellation_cli_error(ctx.args.timeout))
    } else {
        Ok(())
    }
}

pub(super) fn map_advanced_simulation_error(
    ctx: &RunContext<'_>,
    analysis: &str,
    error: rspice_core::SimulationError,
) -> CliError {
    if matches!(error, rspice_core::SimulationError::Aborted) {
        super::cancellation_cli_error(ctx.args.timeout)
    } else {
        // Carry the engine's typed failure rather than its text, so a device
        // the analysis refuses and one that failed to converge leave this
        // process with different statuses.
        CliError::CoreSimulationError {
            source: error,
            analysis: Some(analysis.to_string()),
        }
    }
}

/// Run one authored `.HB` card and retain the carrier it converged on.
///
/// The retained operating point is what an authored `.PAC`, `.PNOISE` or
/// `.ENVELOPE` bound to this instance linearizes around, so the large-signal
/// problem is solved once per card rather than once per dependent analysis.
pub(super) fn run_hb_from_command(
    ctx: &RunContext<'_>,
    card: &rspice_core::netlist::HbCard,
) -> Result<(), CliError> {
    // Every control the solve reads is on the card, and the resolution of the
    // card against the deck's options — the default harmonic order, the
    // multi-tone common basis, the `.OPTIONS HBINT NUMFREQ` collocation rule
    // — belongs to `rspice-core`.
    let config = rspice_core::analysis::HbConfig::from_hb_card(card, &ctx.netlist.options)
        .map_err(|error| CliError::simulation_error_in(error.to_string(), "HB"))?;

    let artifact = ctx.resolve_periodic_analysis("hb")?;
    let hb_result = solve_hb(ctx, config.clone())?;
    if artifact.path.is_some() || super::xyce_files::writes_files(ctx) {
        export_hb(
            ctx,
            artifact.analysis,
            artifact.path.as_deref(),
            config.fundamental_freq,
            &hb_result,
        )?;
    }
    ctx.retain_hb(artifact.analysis, hb_result.operating_point, config);
    Ok(())
}

/// Write the .STEP sweep table: one row per step value, one column per
/// projected operating-point signal, with the stepped quantity
/// as the abscissa.
pub(super) fn export_step_sweep(
    ctx: &RunContext<'_>,
    step_name: &str,
    sweep_vals: Vec<f64>,
    signals: &[crate::commands::run_signals::ScalarSignal],
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    let Some(ref output_path) = ctx.output_path_for("step") else {
        return Ok(());
    };

    match ctx.format {
        crate::cli::OutputFormat::Hdf5 => {
            let mut data = crate::hdf5::Hdf5SimulationData::new();
            data.title = "Step Sweep".to_string();

            let mut sweep = crate::hdf5::Hdf5WaveformSection::new(step_name, sweep_vals.clone());
            for signal in signals {
                sweep.add_typed_signal(
                    signal.display_name.clone(),
                    signal.raw_variable_type(),
                    signal.unit_symbol(),
                    signal.values.clone(),
                );
            }
            data.dc_sweep = Some(sweep);

            crate::hdf5::write_hdf5(output_path, &data)
                .map_err(|err| super::shared::map_hdf5_output_error(output_path, err))?;
        }
        crate::cli::OutputFormat::Raw | crate::cli::OutputFormat::RawAscii |
        crate::cli::OutputFormat::Csv
        | crate::cli::OutputFormat::Tsv
        | crate::cli::OutputFormat::Json
        // A step sweep has no event timeline, so the table writer refuses VCD
        // by name rather than this arm deciding it a second time.
        | crate::cli::OutputFormat::Vcd => {
            super::export::scalar_table(
                "step_sweep",
                "Step Sweep",
                step_name,
                "value",
                sweep_vals,
                signals,
            )
            .write(output_path, ctx.format)?;
        }
    }

    ctx.record_output(output_path.clone());
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  Step results exported to: {}",
            output_path.display()
        ))?;
    }
    Ok(())
}

pub(super) fn run_monte_carlo(
    ctx: &RunContext<'_>,
    num_runs: usize,
    first_trial: usize,
    seed: u64,
    distribution: rspice_core::analysis::Distribution,
    parameter_filter: Option<&[String]>,
    mean_confidence: Option<(
        f64,
        rspice_core::analysis::monte_carlo::MeanConfidenceMethod,
    )>,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Monte Carlo analysis: {} iterations starting at trial {} (seed={})",
            num_runs, first_trial, seed
        ))?;
    }

    let pb = if ctx.quiet || crate::observability::machine_diagnostics() {
        indicatif::ProgressBar::hidden()
    } else {
        // The engine runs all iterations in one call without progress
        // callbacks; show honest elapsed time instead of a frozen bar.
        let pb = indicatif::ProgressBar::new_spinner();
        let style = indicatif::ProgressStyle::default_spinner()
            .template("{spinner:.green} [{elapsed_precise}] {msg}")
            .map_err(|error| CliError::InternalError {
                message: format!("invalid built-in Monte Carlo progress template: {error}"),
            })?;
        pb.set_style(style);
        pb.set_message(format!("Monte Carlo: {} runs (seed {})", num_runs, seed));
        pb.enable_steady_tick(std::time::Duration::from_millis(100));
        pb
    };

    let mut result = if let Some(batch) = &ctx.args.mc_batch {
        batch.run(ctx)?
    } else {
        ctx.engine
            .run_monte_carlo_voltages_with_abort(
                ctx.netlist,
                &rspice_core::engine::MonteCarloRunConfig {
                    first_trial,
                    num_runs,
                    seed,
                    distribution,
                    variation_source:
                        rspice_core::engine::MonteCarloVariationSource::ParameterTolerance,
                    parameter_filter,
                    environment: None,
                },
                &crate::abort::ProcessAbort,
            )
            .map_err(|error| map_advanced_simulation_error(ctx, "Monte Carlo", error))?
    };
    if let Some((level, method)) = mean_confidence {
        result
            .compute_mean_confidence(
                level,
                method,
                ctx.engine.config().resource_limits,
                &crate::abort::ProcessAbort,
            )
            .map_err(|error| map_advanced_simulation_error(ctx, "Monte Carlo confidence", error))?;
    }
    pb.finish_and_clear();
    ensure_not_cancelled(ctx)?;

    if result.num_failures >= num_runs {
        return Err(CliError::simulation_error_in(
            format!("all {} Monte Carlo runs failed to converge", num_runs),
            "Monte Carlo",
        ));
    }
    if result.num_failures > 0 {
        crate::observability::diagnostic(
            "monte_carlo_partial",
            None,
            format_args!(
                "Warning: {}/{} Monte Carlo runs failed to converge; statistics \
                     cover the surviving runs only",
                result.num_failures, num_runs
            ),
        );
    }

    // Deterministic ordering for display and export.
    let mut variables: Vec<&rspice_core::analysis::VariableStatistics> =
        result.variables.values().collect();
    variables.sort_by(|a, b| a.name.cmp(&b.name));

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ Monte Carlo complete: {} runs (seed={})",
            result.num_runs, seed
        ))?;
        if !variables.is_empty() {
            crate::console::line(format_args!(
                "  {:<24} {:>13} {:>13} {:>13} {:>13}",
                "VARIABLE", "MEAN", "STD", "MIN", "MAX"
            ))?;
            for stats in &variables {
                crate::console::line(format_args!(
                    "  {:<24} {:>13.6e} {:>13.6e} {:>13.6e} {:>13.6e}",
                    stats.name, stats.mean, stats.std_dev, stats.min, stats.max
                ))?;
            }
        }
    }

    export_monte_carlo(ctx, &result)?;
    Ok(())
}

/// Publish the complete Monte Carlo report through the conversion projection.
fn export_monte_carlo(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::MonteCarloResult,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    let Some(resolved) = ctx.resolve_output("mc") else {
        return Ok(());
    };
    let analysis_id = resolved.analysis("mc")?;
    let output_path = resolved.path;
    super::payload_report::publish(
        ctx,
        &output_path,
        analysis_id,
        "monte_carlo",
        "Monte Carlo Samples",
        || {
            rspice_core::execution::AnalysisResultDocument::from_monte_carlo_with_units(
                analysis_id,
                result,
                |_| Some(rspice_core::execution::SignalUnit::Volt),
            )
        },
    )?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  Monte Carlo report exported to: {}",
            output_path.display()
        ))?;
    }
    Ok(())
}

/// Run one authored Monte Carlo card.
///
/// Inside a `.STEP` or `.TEMP` sweep the card runs once per coordinate. Giving
/// every coordinate the authored seed would repeat one sample across the
/// sweep, and drawing from a shared stream would make a coordinate's answer
/// depend on how many coordinates ran before it, so the stream is derived from
/// the authored seed and the coordinate's own stable identity by the core rule
/// every surface uses. A deck with no run axis has no coordinate and keeps the
/// authored seed unchanged.
pub(super) fn run_monte_carlo_from_command(
    ctx: &RunContext<'_>,
    mc_cmd: &rspice_core::netlist::MonteCarloCommand,
) -> Result<(), CliError> {
    let authored_seed = ctx.args.seed.or(mc_cmd.seed).unwrap_or(1);
    let seed = ctx.run_coordinate().map_or(authored_seed, |coordinate| {
        rspice_core::execution::monte_carlo_seed_at_coordinate(
            authored_seed,
            coordinate.stable_id(),
        )
    });
    let distribution = match mc_cmd.distribution {
        rspice_core::netlist::MonteCarloDistribution::Gaussian => {
            rspice_core::analysis::Distribution::Gaussian {
                sigma: mc_cmd.relative_spread,
            }
        }
        rspice_core::netlist::MonteCarloDistribution::Uniform => {
            rspice_core::analysis::Distribution::Uniform {
                tolerance: mc_cmd.relative_spread,
            }
        }
        rspice_core::netlist::MonteCarloDistribution::WorstCase => {
            rspice_core::analysis::Distribution::WorstCase {
                tolerance: mc_cmd.relative_spread,
            }
        }
    };
    let parameter_filter = if mc_cmd.params.is_empty() {
        None
    } else {
        Some(mc_cmd.params.as_slice())
    };

    run_monte_carlo(
        ctx,
        mc_cmd.runs,
        mc_cmd.first_trial,
        seed,
        distribution,
        parameter_filter,
        Some((mc_cmd.confidence_pct, mc_cmd.confidence_method.into())),
    )
}

/// The `--pss-freq` route. It supersedes the deck's authored cards outright,
/// so no authored `.PAC`/`.PNOISE` can consume its carrier and the operating
/// point is not retained.
pub(super) fn run_pss(
    ctx: &RunContext<'_>,
    freq: f64,
    harmonics: usize,
    tstab: Option<f64>,
) -> Result<(), CliError> {
    let mut config = rspice_core::analysis::PssConfig::new(freq);
    config.num_harmonics = harmonics;
    if let Some(t) = tstab {
        config.tstab = t;
    }

    let artifact = ctx.resolve_periodic_analysis("pss")?;
    announce_pss(ctx, &config)?;
    let max_iterations = config.max_iterations;
    let pss_result = ctx
        .engine
        .run_pss_with_abort(ctx.netlist, config, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "PSS", error))?;
    ensure_not_cancelled(ctx)?;
    report_pss(
        ctx,
        pss_result.iterations,
        max_iterations,
        pss_result.period,
        &pss_result.result,
    )?;
    if let Some(path) = &artifact.path {
        export_pss(ctx, artifact.analysis, path, &pss_result.result)?;
    }
    Ok(())
}

/// Announce one periodic steady state before the shooting solve starts.
pub(super) fn announce_pss(
    ctx: &RunContext<'_>,
    config: &rspice_core::analysis::PssConfig,
) -> Result<(), CliError> {
    if ctx.quiet {
        return Ok(());
    }
    if config.is_autonomous() {
        crate::console::line(format_args!(
            "Running PSS analysis: autonomous, {} harmonics",
            config.num_harmonics
        ))?;
    } else {
        crate::console::line(format_args!(
            "Running PSS analysis: f₀ = {:.3e} Hz, {} harmonics",
            config.fundamental_freq, config.num_harmonics
        ))?;
    }
    Ok(())
}

/// Report one converged periodic steady state on the console.
///
/// `iterations` is the solve's total over every integration grid it closed
/// the orbit on, while `max_iterations` bounds each grid's solve on its own,
/// so the total may exceed the limit and the line says which is which.
pub(super) fn report_pss(
    ctx: &RunContext<'_>,
    iterations: usize,
    max_iterations: usize,
    period: f64,
    result: &rspice_core::analysis::PssResult,
) -> Result<(), CliError> {
    if ctx.quiet {
        return Ok(());
    }
    let noun = if iterations == 1 {
        "iteration"
    } else {
        "iterations"
    };
    crate::console::line(format_args!(
        "✓ PSS converged: {iterations} Newton {noun} across all integration grids \
         (the maxiter={max_iterations} limit applies to each grid)"
    ))?;
    crate::console::line(format_args!("  Period: {period:.6e} s"))?;
    crate::console::line(format_args!("  Nodes: {}", result.num_nodes()))?;
    if let Some(stability) = pss_stability_sentence(result) {
        crate::console::line(format_args!("  {stability}"))?;
    }

    if ctx.verbose && result.num_nodes() > 0 {
        crate::console::line(format_args!("\n  Harmonic content (node 1):"))?;
        for harmonic in &result.harmonics(1, 5) {
            crate::console::line(format_args!(
                "    H{}: mag={:.6e}, phase={:.2}° (f={:.3e} Hz)",
                harmonic.harmonic_number, harmonic.magnitude, harmonic.phase, harmonic.frequency
            ))?;
        }
    }
    Ok(())
}

/// Whether the steady state holds, in one sentence: the verdict the PSS
/// drew from its multipliers, and the slowest one's rate per period. `None`
/// when the orbit has no state to disturb or no verdict could be drawn.
fn pss_stability_sentence(result: &rspice_core::analysis::PssResult) -> Option<String> {
    let slowest = result
        .floquet_multipliers
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != result.trivial_floquet_multiplier_index)
        .map(|(_, multiplier)| multiplier.norm())
        .max_by(f64::total_cmp)?;
    stability_sentence(result.stability_verdict(), slowest)
}

/// The sentence for `verdict` when the slowest mode's magnitude per period
/// is `slowest`.
fn stability_sentence(
    verdict: rspice_core::analysis::PssStabilityVerdict,
    slowest: f64,
) -> Option<String> {
    use rspice_core::analysis::PssStabilityVerdict;
    let rate = if slowest >= 1.0e-3 {
        format!("{slowest:.4}")
    } else {
        format!("{slowest:.2e}")
    };
    // Periods for the mode to change by e: |λ|^n = e^(±1).
    let periods = (1.0 / slowest.ln()).abs();
    let time = if periods < 1.0 {
        "less than one period".to_string()
    } else {
        format!("about {periods:.0} periods")
    };
    match verdict {
        PssStabilityVerdict::Stable if slowest == 0.0 => Some(
            "The steady state is stable: any disturbance dies out within one period.".to_string(),
        ),
        PssStabilityVerdict::Stable => Some(format!(
            "The steady state is stable: its slowest mode decays by {rate} per period \
             ({time} to fall by e)."
        )),
        PssStabilityVerdict::Unstable => Some(format!(
            "The steady state is unstable: a mode grows by {rate} per period ({time} to \
             grow by e), so the circuit will not stay on this waveform."
        )),
        PssStabilityVerdict::Marginal => Some(format!(
            "The steady state is on the edge of stability: its slowest mode changes by {rate} \
             per period, too close to 1 to call it stable or unstable."
        )),
        PssStabilityVerdict::Indeterminate => None,
    }
}

/// Write one period of the converged steady-state waveforms (time domain),
/// the same table shape as a transient export.
pub(super) fn export_pss(
    ctx: &RunContext<'_>,
    analysis_id: rspice_core::execution::AnalysisInstanceId,
    output_path: &std::path::Path,
    result: &rspice_core::analysis::PssResult,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;

    // The nets' voltages, then the currents the orbit solved, as a periodic
    // AC run's are published: a source's, a Verilog-A port's the deck reads
    // (`X1:d`) and a branch the module names (`X1:br`).
    let mut signals: Vec<crate::commands::run_signals::ScalarSignal> = result
        .listed_waveforms()
        .into_iter()
        .map(|(name, waveform, kind)| {
            let (prefix, kind) = match kind {
                rspice_core::analysis::PssColumnKind::Voltage => {
                    ("V", crate::commands::run_signals::SignalKind::Voltage)
                }
                rspice_core::analysis::PssColumnKind::Current => {
                    ("I", crate::commands::run_signals::SignalKind::Current)
                }
            };
            crate::commands::run_signals::ScalarSignal {
                display_name: format!("{prefix}({name})"),
                raw_name: name.to_owned(),
                kind,
                values: waveform.values.clone(),
                units: None,
                told_apart_by_case: false,
            }
        })
        .collect();
    let module_variables =
        crate::commands::run_signals::period_module_variables(ctx.netlist, result).map_err(
            |source| CliError::CoreSimulationError {
                source,
                analysis: Some("PSS output projection".to_string()),
            },
        )?;
    signals.extend(module_variables);
    // What the deck reads inside a Verilog-A instance over the period, by
    // the names a save reads it by: `X1:gm` and `@X1[gm]`.
    let lookup = result
        .device_traces
        .iter()
        .flat_map(|trace| {
            [
                format!("{}:{}", trace.device, trace.parameter),
                format!("@{}[{}]", trace.device, trace.parameter),
            ]
            .map(|name| (name, trace.values.as_slice()))
        })
        .collect();
    let modules = ctx.engine.module_variable_units();
    let signals = crate::commands::run_signals::scalar_export_signals(
        ctx.netlist,
        &modules,
        rspice_core::execution::AnalysisResultKind::Pss,
        "PSS",
        &result.time,
        &signals,
        lookup,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("PSS output projection".to_string()),
    })?;

    super::document::publish_analysis_result(
        ctx,
        output_path,
        analysis_id,
        super::document::scalar_schema(&signals)?,
        || rspice_core::execution::AnalysisResultDocument::from_pss(analysis_id, result),
        |path, format| {
            match format {
                crate::cli::OutputFormat::Hdf5 => {
                    let mut data = crate::hdf5::Hdf5SimulationData::new();
                    data.title = "Periodic Steady State".to_string();
                    data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                    let mut section =
                        crate::hdf5::Hdf5WaveformSection::new("time", result.time.clone());
                    for signal in &signals {
                        section.add_typed_signal(
                            signal.display_name.clone(),
                            signal.raw_variable_type(),
                            signal.unit_symbol(),
                            signal.values.clone(),
                        );
                    }
                    data.transient = Some(section);
                    crate::hdf5::write_hdf5(path, &data)
                        .map_err(|err| super::shared::map_hdf5_output_error(path, err))?;
                }
                format => {
                    super::export::scalar_table(
                        "pss",
                        "Periodic Steady State",
                        "time",
                        "time",
                        result.time.clone(),
                        &signals,
                    )
                    .write(path, format)?;
                }
            }
            Ok(())
        },
    )?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  PSS waveforms exported to: {}",
            output_path.display()
        ))?;
    }
    Ok(())
}

/// The `--hb-freq` route. It supersedes the deck's authored cards outright, so
/// no authored `.PAC`/`.PNOISE`/`.ENVELOPE` can consume its carrier and the
/// operating point is not retained.
pub(super) fn run_hb(ctx: &RunContext<'_>, freq: f64, harmonics: usize) -> Result<(), CliError> {
    let config = rspice_core::analysis::HbConfig::new(freq).with_harmonics(harmonics);
    let fundamental = config.fundamental_freq;
    let artifact = ctx.resolve_periodic_analysis("hb")?;
    let hb_result = solve_hb(ctx, config)?;
    if artifact.path.is_some() || super::xyce_files::writes_files(ctx) {
        export_hb(
            ctx,
            artifact.analysis,
            artifact.path.as_deref(),
            fundamental,
            &hb_result,
        )?;
    }
    Ok(())
}

/// Solve one harmonic-balance configuration and report it on the console.
fn solve_hb(
    ctx: &RunContext<'_>,
    config: rspice_core::analysis::HbConfig,
) -> Result<rspice_core::engine::HbAnalysisResult, CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running HB analysis: f₀ = {:.3e} Hz, {} harmonics",
            config.fundamental_freq, config.num_harmonics
        ))?;
    }

    let harmonics = config.num_harmonics;
    let hb_result = ctx
        .engine
        .run_hb_with_abort(ctx.netlist, config, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "HB", error))?;
    ensure_not_cancelled(ctx)?;
    if !ctx.quiet {
        crate::console::line(format_args!("✓ HB converged"))?;
        crate::console::line(format_args!("  Nodes: {}", hb_result.result.num_nodes()))?;
        crate::console::line(format_args!(
            "  Harmonics: {}",
            hb_result.result.num_harmonics
        ))?;

        if ctx.verbose && !hb_result.result.spectral_voltages.is_empty() {
            crate::console::line(format_args!("\n  Spectral content (first node):"))?;
            let sv = &hb_result.result.spectral_voltages[0];
            for k in 0..=4.min(harmonics) {
                crate::console::line(format_args!(
                    "    H{}: mag={:.6e}, phase={:.2}°",
                    k,
                    sv.magnitude(k),
                    sv.phase(k).to_degrees()
                ))?;
            }
        }
    }
    Ok(hb_result)
}

/// Write the harmonic-balance spectrum: harmonic frequencies as the scale,
/// one complex column per retained node voltage or MNA branch current, and
/// per device current the deck names. Xyce sidecars and `--hb-two-sided`
/// use conjugate bins. Other exports use one-sided peak phasors.
fn export_hb(
    ctx: &RunContext<'_>,
    analysis_id: rspice_core::execution::AnalysisInstanceId,
    output_path: Option<&std::path::Path>,
    fundamental: f64,
    analysis: &rspice_core::engine::HbAnalysisResult,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    let result = &analysis.result;

    let num_coeffs = result
        .spectral_voltages
        .iter()
        .map(|sv| sv.coefficients.len())
        .chain(
            result
                .mna_branch_currents
                .iter()
                .map(|branch| branch.coefficients.len()),
        )
        .max()
        .unwrap_or(0);
    let frequencies: Vec<f64> = result
        .spectral_voltages
        .iter()
        .map(|sv| &sv.frequencies)
        .chain(
            result
                .mna_branch_currents
                .iter()
                .map(|branch| &branch.frequencies),
        )
        .find(|frequencies| frequencies.len() == num_coeffs)
        .cloned()
        .unwrap_or_else(|| (0..num_coeffs).map(|k| fundamental * k as f64).collect());

    use crate::commands::run_signals::{ComplexSignal, SignalKind};
    // One column per harmonic of the solved grid; a shorter spectrum reads 0
    // past its end.
    let column = |display_name: String,
                  raw_name: &str,
                  kind: SignalKind,
                  coefficients: &[rspice_core::Complex64]| {
        let (real, imag): (Vec<f64>, Vec<f64>) = (0..num_coeffs)
            .map(|harmonic| {
                coefficients
                    .get(harmonic)
                    .map_or((0.0, 0.0), |coefficient| (coefficient.re, coefficient.im))
            })
            .unzip();
        ComplexSignal {
            display_name,
            raw_name: raw_name.to_owned(),
            kind,
            real,
            imag,
            real_only: false,
            units: None,
            told_apart_by_case: false,
        }
    };
    let mut signals = result
        .spectral_voltages
        .iter()
        .map(|sv| {
            column(
                format!("V({})", sv.node_name),
                &sv.node_name,
                SignalKind::Voltage,
                &sv.coefficients,
            )
        })
        .collect::<Vec<_>>();
    signals.extend(result.mna_branch_currents.iter().map(|branch| {
        column(
            format!("I({})", branch.device_name),
            &branch.device_name,
            SignalKind::Current,
            &branch.coefficients,
        )
    }));
    // A deck that names a device's current (`.PRINT HB I(R1)`, `.SAVE I(C1)`)
    // reads it from the spectra the solve derives for every device, as Xyce
    // prints it; with nothing named, the spectrum keeps the node voltages and
    // branch unknowns, as Spectre saves only the currents it is asked for.
    let projection = crate::commands::run_signals::projection(ctx.netlist).map_err(|source| {
        CliError::CoreSimulationError {
            source,
            analysis: Some("HB output projection".to_string()),
        }
    })?;
    if projection.authored() && !projection.keeps_everything() {
        let mut named = signals
            .iter()
            .map(|signal| signal.display_name.to_ascii_uppercase())
            .collect::<std::collections::HashSet<_>>();
        let reactive = result
            .reactive_spectra
            .iter()
            .filter(|spectrum| spectrum.dc_current_is_exact)
            .map(|spectrum| {
                (
                    spectrum.device_name.as_str(),
                    spectrum.current_coefficients.as_slice(),
                )
            });
        // A device's own current, `I(D1)`, or one of its leads, `@M1[ig]`,
        // which `IG(M1)` reads.
        let devices = analysis.device_currents.iter().map(|current| {
            let name = current
                .probe
                .strip_prefix("I(")
                .and_then(|name| name.strip_suffix(')'))
                .unwrap_or(&current.probe);
            (name, current.coefficients.as_slice())
        });
        for (name, coefficients) in reactive.chain(devices) {
            let display_name = if name.starts_with('@') {
                name.to_owned()
            } else {
                format!("I({name})")
            };
            if named.insert(display_name.to_ascii_uppercase()) {
                signals.push(column(
                    display_name,
                    name,
                    SignalKind::Current,
                    coefficients,
                ));
            }
        }
    }
    let (frequencies, signals) = if super::xyce_files::writes_files(ctx) || ctx.args.hb_two_sided {
        two_sided_spectrum(&frequencies, signals)
    } else {
        (frequencies, signals)
    };
    let signals = crate::commands::run_signals::complex_export_signals(
        ctx.netlist,
        &ctx.engine.module_variable_units(),
        rspice_core::execution::AnalysisResultKind::HarmonicBalance,
        "HB",
        &frequencies,
        &signals,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("HB output projection".to_string()),
    })?;
    super::xyce_files::record_print(
        ctx,
        rspice_core::netlist::OutputAnalysisKind::Hb,
        super::xyce_files::Scale::Frequency,
        || {
            Ok(super::export::complex_table(
                "hb",
                "Harmonic Balance Spectrum",
                frequencies.clone(),
                &signals,
            ))
        },
    )?;
    if super::xyce_files::writes_files(ctx)
        && let Some(waveform) = hb_waveform(&frequencies, &signals, fundamental)
    {
        super::xyce_files::record_print(
            ctx,
            rspice_core::netlist::OutputAnalysisKind::Hb,
            super::xyce_files::Scale::Time,
            || Ok(waveform),
        )?;
    }
    let Some(output_path) = output_path else {
        return Ok(());
    };

    super::document::publish_analysis_result(
        ctx,
        output_path,
        analysis_id,
        super::document::complex_schema(&signals)?,
        || {
            rspice_core::execution::AnalysisResultDocument::from_harmonic_balance(
                analysis_id,
                result,
            )
        },
        |path, format| {
            if matches!(format, crate::cli::OutputFormat::Hdf5) {
                let mut data = crate::hdf5::Hdf5SimulationData::new();
                data.title = "Harmonic Balance Spectrum".to_string();
                data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                let mut section = crate::hdf5::Hdf5AcSection::new(frequencies.clone());
                for signal in &signals {
                    section.add_signal(
                        signal.display_name.clone(),
                        signal.unit_symbol(),
                        signal.real.clone(),
                        signal.imag.clone(),
                    );
                }
                data.ac = Some(section);
                crate::hdf5::write_hdf5(path, &data)
                    .map_err(|err| super::shared::map_hdf5_output_error(path, err))
            } else {
                super::export::complex_table(
                    "hb",
                    "Harmonic Balance Spectrum",
                    frequencies.clone(),
                    &signals,
                )
                .write(path, format)
            }
        },
    )?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  HB spectrum exported to: {}",
            output_path.display()
        ))?;
    }
    Ok(())
}

/// The waveform Xyce prints beside a two-sided HB spectrum: one period of
/// the fundamental sampled at as many points as the spectrum has bins,
/// `t_m = m / (f0 M)`, each value `sum_k Re(X_k exp(j 2 pi f_k t_m))` over
/// the bins (IOInterfacePKG/N_IO_OutputterHBTimePrn.C). A value printed as
/// its `Re(..)` and `Im(..)` columns, as a lead current is, is one waveform.
/// A spectrum that is not one tone's harmonics, a printed magnitude, or an
/// expression, which Xyce evaluates on the waveform itself, has none.
fn hb_waveform(
    frequencies: &[f64],
    signals: &[crate::commands::run_signals::ComplexSignal],
    fundamental: f64,
) -> Option<ExportTable> {
    use crate::commands::export_table::{ColumnData, ExportColumn};
    let points = frequencies.len();
    let harmonic = |frequency: f64| {
        let order = frequency / fundamental;
        (order - order.round()).abs() <= 1e-9 * order.abs().max(1.0)
    };
    if points == 0 || fundamental <= 0.0 || !frequencies.iter().copied().all(harmonic) {
        return None;
    }
    // (signal, name, real part, imaginary part) of each printed spectrum.
    let mut spectra: Vec<(_, String, &[f64], &[f64])> = Vec::with_capacity(signals.len());
    let mut remaining = signals.iter();
    while let Some(signal) = remaining.next() {
        if !signal.real_only {
            spectra.push((
                signal,
                signal.display_name.clone(),
                &signal.real,
                &signal.imag,
            ));
            continue;
        }
        let name = signal
            .display_name
            .strip_prefix("Re(")
            .and_then(|name| name.strip_suffix(')'))
            .filter(|name| !name.starts_with('{'))?;
        let imaginary = remaining
            .next()
            .filter(|next| next.real_only && next.display_name == format!("Im({name})"))?;
        spectra.push((signal, name.to_string(), &signal.real, &imaginary.real));
    }
    let times: Vec<f64> = (0..points)
        .map(|point| point as f64 / (fundamental * points as f64))
        .collect();
    let columns = spectra
        .into_iter()
        .map(|(signal, name, real, imag)| ExportColumn {
            unit: signal.unit_symbol(),
            name,
            var_type: signal.raw_variable_type().to_string(),
            data: ColumnData::Real(
                times
                    .iter()
                    .map(|&time| {
                        frequencies
                            .iter()
                            .enumerate()
                            .map(|(bin, &frequency)| {
                                let phase = std::f64::consts::TAU * frequency * time;
                                real.get(bin).copied().unwrap_or(0.0) * phase.cos()
                                    - imag.get(bin).copied().unwrap_or(0.0) * phase.sin()
                            })
                            .sum()
                    })
                    .collect(),
            ),
        })
        .collect();
    Some(ExportTable {
        scale_unit: None,
        analysis: "hb".to_string(),
        plot_name: "Harmonic Balance Waveform".to_string(),
        scale_name: "time".to_string(),
        scale_type: "time".to_string(),
        logarithmic: false,
        scale: times,
        columns,
    })
}

/// The two-sided spectrum Xyce prints for one-sided peak phasors: one row
/// per frequency-domain bin, from the most negative frequency to the most
/// positive (IOInterfacePKG/N_IO_OutputterHBFreqPrn.C:126-152). The DC bin
/// is kept as it is; every other bin is half its peak phasor, and its mirror
/// at the negative frequency is that half's conjugate. A print expression
/// is then evaluated bin by bin over these values, as Xyce evaluates it.
fn two_sided_spectrum(
    frequencies: &[f64],
    signals: Vec<crate::commands::run_signals::ComplexSignal>,
) -> (Vec<f64>, Vec<crate::commands::run_signals::ComplexSignal>) {
    // (frequency, one-sided bin, whether it is the negative mirror)
    let mut bins = Vec::with_capacity(2 * frequencies.len());
    for (index, &frequency) in frequencies.iter().enumerate() {
        bins.push((frequency, index, false));
        if frequency != 0.0 {
            bins.push((-frequency, index, true));
        }
    }
    bins.sort_by(|left, right| left.0.total_cmp(&right.0));
    let axis = bins.iter().map(|&(frequency, ..)| frequency).collect();
    let signals = signals
        .into_iter()
        .map(|signal| {
            let (real, imag) = bins
                .iter()
                .map(|&(frequency, index, mirror)| {
                    let re = signal.real.get(index).copied().unwrap_or(0.0);
                    let im = signal.imag.get(index).copied().unwrap_or(0.0);
                    match (mirror, frequency == 0.0) {
                        (false, true) => (re, im),
                        (false, false) => (0.5 * re, 0.5 * im),
                        (true, _) => (0.5 * re, -0.5 * im),
                    }
                })
                .unzip();
            crate::commands::run_signals::ComplexSignal {
                real,
                imag,
                ..signal
            }
        })
        .collect();
    (axis, signals)
}

/// Run one authored `.SP` card and publish its scattering sweep.
///
/// Port collection, the excitation sweep, the wave-to-scattering conversion
/// and — under `DONOISE` — the port-noise covariance solve and its two-port
/// derivation are all one core operation with one validity policy. This
/// command supplies the artifact destination and the output representation
/// and nothing else; it does not decide what a `.SP` card means.
pub(super) fn run_sparam_from_command(
    ctx: &RunContext<'_>,
    card: &rspice_core::netlist::AnalysisCommand,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    let run = ctx
        .engine
        .run_sp_with_abort(ctx.netlist, card, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "S-Parameters", error))?;
    publish_sparam_run(ctx, &run, "sp")
}

pub(super) fn publish_sparam_run(
    ctx: &RunContext<'_>,
    run: &rspice_core::engine::SParameterRun,
    kind: &str,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;

    let frequencies = run
        .scattering
        .data
        .iter()
        .map(|matrix| matrix.frequency)
        .collect::<Vec<_>>();
    let scattering = scattering_cube(&run.scattering);
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running {}-port S-parameter analysis: {} frequency points",
            run.ports.len(),
            frequencies.len()
        ))?;
        if let Some(first) = scattering
            .first()
            .and_then(|row| row.first())
            .and_then(|series| series.first())
        {
            crate::console::line(format_args!(
                "  @ {:e} Hz: |S_1_1|={:.4}",
                frequencies.first().copied().unwrap_or(0.0),
                first.norm()
            ))?;
        }
    }

    let Some(resolved) = ctx.resolve_output(kind) else {
        return Ok(());
    };
    let analysis_id = resolved.analysis(kind)?;
    let output_path = &resolved.path;
    if let Some(version) =
        crate::commands::touchstone_name::output_version(output_path, run.ports.len())?
    {
        if run.port_noise.is_some() {
            return Err(CliError::InvalidArgument {
                message: format!(
                    "{} cannot retain the full .SP DONOISE covariance and normalization provenance",
                    output_path.display()
                ),
                suggestion: Some(
                    "use JSON, CSV, TSV, raw, or HDF5 output for .SP DONOISE".to_string(),
                ),
            });
        }
        let publication = super::PublishedResult {
            analysis_id: analysis_id.tag(),
            result_kind: None,
            schema: touchstone_schema(run.ports.len())?,
            artifact: output_path.clone(),
            source_sample_presence: None,
        };
        write_touchstone_nport(output_path, &run.ports, &frequencies, &scattering, version)?;
        ctx.record_published(publication);
    } else {
        let (table, schema) = sparameter_export_table(run, frequencies, &scattering, kind)?;
        super::document::publish_table_result(
            ctx,
            output_path,
            analysis_id,
            schema,
            &table,
            || {
                rspice_core::execution::AnalysisResultDocument::from_s_parameters(
                    analysis_id,
                    &run.scattering,
                )
            },
        )?;

        // Port noise is the `.SP` card's second result. It shares the card's
        // analysis identity, exactly as the shared document declares, and is
        // published as its own typed artifact beside the scattering one: the
        // S-parameter payload has no room for a covariance sweep, and folding
        // one into the other would make each document describe two studies.
        // The flat formats keep both in one table, because they have no
        // per-family payload to separate.
        if let Some(noise) = &run.port_noise
            && matches!(ctx.format, crate::cli::OutputFormat::Json)
        {
            // The noise document is a sibling of the scattering one, so it
            // takes that artifact's own path with `port-noise` composed into
            // it. Resolving a second output namespace would give the two
            // documents the same path whenever the deck authors only this
            // card, and the second would overwrite the first.
            let noise_path = super::sibling_output_path(output_path, "port-noise");
            let builder =
                rspice_core::execution::AnalysisResultDocument::from_port_noise(analysis_id, noise)
                    .map_err(|error| super::document::document_error(ctx, analysis_id, error))?;
            let document = super::document::finish(ctx, analysis_id, builder)?;
            let publication = super::document::typed_publication(&noise_path, &document)?;
            super::document::write_document(ctx, &noise_path, &document)?;
            ctx.record_published(publication);
            if !ctx.quiet {
                crate::console::line(format_args!(
                    "  Port noise exported to: {}",
                    noise_path.display()
                ))?;
            }
        }
    }

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  S-parameters exported to: {}",
            output_path.display()
        ))?;
    }
    Ok(())
}

/// The swept scattering matrix in the `[row][column][frequency]` shape the
/// shared Touchstone writer and the flat column projection both take.
fn scattering_cube(result: &s_param::SParameterResult) -> Vec<Vec<Vec<rspice_core::Complex64>>> {
    let count = result.ports.len();
    (0..count)
        .map(|row| {
            (0..count)
                .map(|column| {
                    result
                        .data
                        .iter()
                        .map(|matrix| matrix.get(row + 1, column + 1))
                        .collect()
                })
                .collect()
        })
        .collect()
}

fn sparameter_export_table(
    run: &rspice_core::engine::SParameterRun,
    frequencies: Vec<f64>,
    scattering: &[Vec<Vec<rspice_core::Complex64>>],
    kind: &str,
) -> Result<(ExportTable, SignalSchema), CliError> {
    use crate::commands::export_table::{ColumnData, ExportColumn, stated_unit, unit_type};
    use rspice_core::execution::{
        SignalDescriptor, SignalKind, SignalOwner, SignalShape, SignalUnit, SignalValueType,
    };

    let count = run.ports.len();
    let mut columns = Vec::with_capacity(
        count * count + count + run.port_noise.as_ref().map_or(0, |_| count * count + 6),
    );
    let mut descriptors = Vec::with_capacity(columns.capacity());
    let mut push = |name: String, data: ColumnData, unit: SignalUnit| {
        let value_type = if matches!(data, ColumnData::Complex { .. }) {
            SignalValueType::Complex
        } else {
            SignalValueType::Real
        };
        columns.push(ExportColumn {
            name: name.clone(),
            var_type: unit_type(&unit, "parameter").to_string(),
            unit: stated_unit(&unit),
            data,
        });
        descriptors.push(SignalDescriptor::new(
            &name,
            &name,
            SignalKind::Scalar,
            unit,
            value_type,
            SignalShape::Scalar,
            SignalOwner::Analysis,
        ));
    };
    let complex = |values: &[rspice_core::Complex64]| ColumnData::Complex {
        real: values.iter().map(|value| value.re).collect(),
        imag: values.iter().map(|value| value.im).collect(),
    };
    let legacy_names = kind == "sparam";

    for (row, columns) in scattering.iter().enumerate() {
        for (column, series) in columns.iter().enumerate() {
            let (row, column, series) = if legacy_names {
                (column, row, &scattering[column][row])
            } else {
                (row, column, series)
            };
            let name = if legacy_names {
                format!("S{}{}", row + 1, column + 1)
            } else {
                format!("S_{}_{}", row + 1, column + 1)
            };
            push(name, complex(series), SignalUnit::Dimensionless);
        }
    }

    if let Some(noise) = &run.port_noise {
        for row in 0..count {
            for column in 0..count {
                let series = noise
                    .points
                    .iter()
                    .map(|point| {
                        point
                            .current_correlation
                            .get(row)
                            .and_then(|entries| entries.get(column))
                            .copied()
                            .unwrap_or(rspice_core::Complex64::ZERO)
                    })
                    .collect::<Vec<_>>();
                push(
                    format!("CY_A2_per_Hz_{}_{}", row + 1, column + 1),
                    complex(&series),
                    SignalUnit::Custom("A^2/Hz".to_string()),
                );
            }
        }
        let constant = |value| vec![rspice_core::Complex64::new(value, 0.0); frequencies.len()];
        push(
            "noise_reference_temperature_K".to_string(),
            complex(&constant(noise.reference_temperature_kelvin)),
            SignalUnit::Custom("K".to_string()),
        );
        push(
            "noise_normalization_4kT_J".to_string(),
            complex(&constant(
                4.0 * rspice_core::constants::K_BOLTZMANN * noise.reference_temperature_kelvin,
            )),
            SignalUnit::Custom("J".to_string()),
        );
        if let Some(parameters) = &noise.two_port {
            let real_values = |project: fn(&s_param::TwoPortNoise) -> f64| {
                parameters
                    .iter()
                    .map(|parameter| rspice_core::Complex64::new(project(parameter), 0.0))
                    .collect::<Vec<_>>()
            };
            push(
                "noise_resistance_ohm".to_string(),
                complex(&real_values(|parameter| parameter.noise_resistance)),
                SignalUnit::Ohm,
            );
            push(
                "noise_factor_linear".to_string(),
                complex(&real_values(|parameter| parameter.noise_factor)),
                SignalUnit::Dimensionless,
            );
            if parameters.iter().all(|p| p.has_finite_optimum()) {
                push(
                    "minimum_noise_factor_linear".to_string(),
                    complex(&real_values(|parameter| parameter.minimum_noise_factor)),
                    SignalUnit::Dimensionless,
                );
                let optimum = parameters
                    .iter()
                    .map(|parameter| parameter.optimum_source_reflection)
                    .collect::<Vec<_>>();
                push(
                    "optimum_source_reflection".to_string(),
                    complex(&optimum),
                    SignalUnit::Dimensionless,
                );
            }
        }
    }
    // Append references so established matrix/noise column ordering stays
    // stable. Each coefficient is meaningful only with its port normalization.
    for port in &run.ports {
        push(
            format!("Z0({})", port.number),
            ColumnData::Real(vec![port.z0; frequencies.len()]),
            SignalUnit::Ohm,
        );
    }
    let schema = super::document::distinct_schema(descriptors)?;
    Ok((
        ExportTable {
            scale_unit: Some("Hz".to_string()),
            analysis: kind.to_string(),
            plot_name: "S-Parameters".to_string(),
            scale_name: "frequency".to_string(),
            scale_type: "frequency".to_string(),
            logarithmic: false,
            scale: frequencies,
            columns,
        },
        schema,
    ))
}

/// Touchstone carries one complex series per matrix entry. Reference
/// impedances live in its header, rather than as additional series.
fn touchstone_schema(ports: usize) -> Result<SignalSchema, CliError> {
    use rspice_core::execution::{
        SignalDescriptor, SignalKind, SignalOwner, SignalShape, SignalUnit, SignalValueType,
    };
    super::document::distinct_schema((1..=ports).flat_map(|row| {
        (1..=ports).map(move |column| {
            // Match the shared Touchstone reader's unambiguous matrix names.
            let name = if ports <= 9 {
                format!("S{row}{column}")
            } else {
                format!("S{row}_{column}")
            };
            SignalDescriptor::new(
                &name,
                &name,
                SignalKind::Scalar,
                SignalUnit::Dimensionless,
                SignalValueType::Complex,
                SignalShape::Scalar,
                SignalOwner::Analysis,
            )
        })
    }))
}

/// Write an N-port Touchstone file through the shared core writer.
///
/// Formatting, the option line, and the mixed-reference-impedance refusal all
/// live in `rspice_core`, so a deck exported here and through any other
/// surface produces the same bytes.
fn write_touchstone_nport(
    path: &std::path::Path,
    ports: &[s_param::SParameterPort],
    frequencies: &[f64],
    s: &[Vec<Vec<rspice_core::Complex64>>],
    version: s_param::TouchstoneVersion,
) -> Result<(), CliError> {
    let reference_impedances: Vec<f64> = ports.iter().map(|port| port.z0).collect();
    let comments = vec![format!("{}-port S-parameters", ports.len())];
    let document = s_param::touchstone_with_version(
        &s_param::TouchstoneInput {
            frequencies,
            parameters: s,
            reference_impedances: &reference_impedances,
            comments: &comments,
        },
        s_param::TouchstoneFormat::RealImaginary,
        s_param::TouchstoneFrequencyUnit::Hz,
        version,
    )
    .map_err(|message| CliError::InvalidArgument {
        message,
        suggestion: Some("use .ts, CSV, JSON, or HDF5 output for per-port z0 values".to_string()),
    })?;
    publish::artifact(path, |writer| {
        writer
            .write_all(document.as_bytes())
            .map_err(|error| CliError::output_error(path, error))
    })
    .map_err(|error| map_atomic_output_error(path, error))
}

/// Two-port S-parameter extraction over the deck's `.AC` sweep.
///
/// A source behind Z0 terminates each configured reference plane. The shared SP
/// runner supplies the bias, independent port excitations, completed grid,
/// and scattering matrix; all exports use that same result.
pub(super) fn run_sparam(ctx: &RunContext<'_>, ports_spec: &str, z0: f64) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    if !z0.is_finite() || z0 <= 0.0 {
        return Err(CliError::InvalidArgument {
            message: format!("--sparam-z0 must be a positive impedance, got {z0}"),
            suggestion: Some("e.g. --sparam-z0 50".to_string()),
        });
    }
    let port_nodes: Vec<String> = ports_spec
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if port_nodes.len() != 4 {
        return Err(CliError::InvalidArgument {
            message: format!(
                "--sparam needs four comma-separated port nodes (P1+,P1-,P2+,P2-), got {}",
                port_nodes.len()
            ),
            suggestion: Some("e.g. --sparam \"in,0,out,0\"".to_string()),
        });
    }

    // The deck's .AC card defines the sweep.
    let Some(rspice_core::netlist::AnalysisCommand::Ac {
        variation,
        points,
        start_freq,
        stop_freq,
    }) = ctx
        .netlist
        .analyses
        .iter()
        .find(|a| matches!(a, rspice_core::netlist::AnalysisCommand::Ac { .. }))
        .cloned()
    else {
        return Err(CliError::SimulationError {
            message: "--sparam requires a .AC card in the deck to define the sweep".to_string(),
            analysis: Some("S-Parameters".to_string()),
        });
    };
    let frequencies =
        super::shared::generate_frequency_sweep(variation, points, start_freq, stop_freq)?;

    let mut netlist = ctx.netlist.clone();
    let ports = (0..2)
        .map(|index| s_param::Port {
            number: index + 1,
            node_pos: port_nodes[2 * index].clone(),
            node_neg: port_nodes[2 * index + 1].clone(),
            z0,
        })
        .collect::<Vec<_>>();
    s_param::declare_ports_with_abort(&mut netlist, &ports, &crate::abort::ProcessAbort).map_err(
        |error| match error {
            s_param::PortError::Aborted => super::cancellation_cli_error(ctx.args.timeout),
            other => CliError::InvalidArgument {
                message: other.to_string(),
                suggestion: None,
            },
        },
    )?;
    let run = ctx
        .engine
        .run_sp_over_grid_with_abort(&netlist, &frequencies, false, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "S-Parameters", error))?;
    publish_sparam_run(ctx, &run, "sparam")
}

/// Run one authored `.DCMATCH` card.
///
/// Like `.TF`, this is a single-point analysis: one nominal operating point,
/// one variance sum, no sweep and no axis of its own. The summary quotes the
/// probe, its nominal value, the three sigmas, the total at the multiple the
/// card asked for, and then the ranked contributors — because which instance
/// owns the spread is the question the card was authored to ask.
pub(super) fn run_dc_match_from_command(
    ctx: &RunContext<'_>,
    card: &rspice_core::netlist::DcMatchCard,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!("Running DC mismatch analysis..."))?;
    }
    let result = ctx
        .engine
        .run_dc_match_with_abort(ctx.netlist, card, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "DC Mismatch", error))?;
    ensure_not_cancelled(ctx)?;
    finish_dc_match_result(ctx, &result)
}

pub(super) fn finish_dc_match_result(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::dcmatch::DcMatchResult,
) -> Result<(), CliError> {
    ensure_not_cancelled(ctx)?;
    report_dc_match(ctx, result)?;
    export_dc_match(ctx, result)
}

/// Unit symbol of a `.DCMATCH` probe, read off the probe the result names.
///
/// The shared document decides the same way, so the printed unit and the
/// document's declared unit cannot disagree.
fn dc_match_unit(result: &rspice_core::analysis::dcmatch::DcMatchResult) -> &'static str {
    if result.output.starts_with('I') {
        "A"
    } else {
        "V"
    }
}

/// Print one mismatch result.
///
/// Every quoted key is a scalar the typed document publishes under the same
/// name, so a reader who moves from the terminal to the artifact does not
/// have to translate.
fn report_dc_match(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::dcmatch::DcMatchResult,
) -> Result<(), CliError> {
    if ctx.quiet {
        return Ok(());
    }
    let unit = dc_match_unit(result);
    crate::console::line(format_args!("DC mismatch information:"))?;
    crate::console::line(format_args!("output = {}", result.output))?;
    crate::console::line(format_args!(
        "nominal_value = {:.6e} {unit}",
        result.nominal_value
    ))?;
    crate::console::line(format_args!(
        "sigma_total = {:.6e} {unit}",
        result.sigma_total
    ))?;
    crate::console::line(format_args!(
        "sigma_mismatch = {:.6e} {unit}",
        result.sigma_mismatch
    ))?;
    crate::console::line(format_args!(
        "sigma_process = {:.6e} {unit}",
        result.sigma_process
    ))?;
    crate::console::line(format_args!(
        "quoted_sigma = {:.6e} {unit} ({:.6e} sigma)",
        result.quoted_sigma(),
        result.sigma_multiplier
    ))?;
    // Printed only when the design declared one: a line reading "0, 0" on
    // every uncorrelated deck would say nothing and hide the case that matters.
    if result.applied_correlations_mismatch + result.applied_correlations_process > 0 {
        crate::console::line(format_args!(
            "correlations applied: process {}, mismatch {}",
            result.applied_correlations_process, result.applied_correlations_mismatch
        ))?;
    }
    if result.contributors.is_empty() {
        crate::console::line(format_args!(
            "contributors: none of the {} evaluated pass the card's limits",
            result.evaluated_contributors
        ))?;
        return Ok(());
    }
    crate::console::line(format_args!(
        "contributors ({} listed of {} evaluated, largest variance share first, by magnitude):",
        result.contributors.len(),
        result.evaluated_contributors
    ))?;
    crate::console::line(format_args!(
        "  {:<24} {:<10} {:<10} {:>13} {:>13} {:>13}",
        "INSTANCE", "PARAMETER", "SCOPE", "SHARE", "SENSITIVITY", "CONTRIBUTION"
    ))?;
    for contributor in &result.contributors {
        crate::console::line(format_args!(
            "  {:<24} {:<10} {:<10} {:>13.6e} {:>13.6e} {:>13.6e}",
            truncate(&contributor.instance, 24),
            truncate(&contributor.parameter, 10),
            contributor.scope.tag(),
            contributor.share,
            contributor.sensitivity,
            contributor.contribution
        ))?;
    }
    Ok(())
}

pub(super) fn run_ac_match_from_command(
    ctx: &RunContext<'_>,
    card: &rspice_core::netlist::AcMatchCard,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!("Running AC mismatch analysis..."))?;
    }
    let result = ctx
        .engine
        .run_ac_match_with_abort(ctx.netlist, card, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "AC Mismatch", error))?;
    ensure_not_cancelled(ctx)?;
    report_ac_match(ctx, &result)?;
    export_ac_match(ctx, &result)
}

/// Print one AC mismatch result: the spreads at every frequency, then the
/// ranked contributors with the share each peaks at.
///
/// Every column heading names the signal the typed document publishes, so the
/// terminal and the artifact read the same way.
fn report_ac_match(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::AcMatchResult,
) -> Result<(), CliError> {
    if ctx.quiet {
        return Ok(());
    }
    let unit = if result.output.starts_with('I') {
        "A"
    } else {
        "V"
    };
    crate::console::line(format_args!("AC mismatch information:"))?;
    crate::console::line(format_args!(
        "output = {} ({unit}), quoted at {:.6e} sigma",
        result.output, result.sigma_multiplier
    ))?;
    if result.applied_correlations_mismatch + result.applied_correlations_process > 0 {
        crate::console::line(format_args!(
            "correlations applied: process {}, mismatch {}",
            result.applied_correlations_process, result.applied_correlations_mismatch
        ))?;
    }
    crate::console::line(format_args!(
        "  {:>13} {:>13} {:>15} {:>15} {:>15}",
        "FREQUENCY", "MAGNITUDE", "SIGMA_DEVIATION", "SIGMA_MAGNITUDE", "SIGMA_PHASE"
    ))?;
    // A spread the analysis does not state at a frequency is printed as a
    // dash, never as a zero.
    let optional =
        |value: Option<f64>| value.map_or_else(|| "-".to_owned(), |value| format!("{value:.6e}"));
    for point in &result.points {
        crate::console::line(format_args!(
            "  {:>13.6e} {:>13.6e} {:>15.6e} {:>15} {:>15}",
            point.frequency,
            point.nominal.norm(),
            point.sigma_deviation,
            optional(point.sigma_magnitude),
            optional(point.sigma_phase_degrees)
        ))?;
    }
    if result.contributors.is_empty() {
        crate::console::line(format_args!(
            "contributors: none of the {} evaluated pass the card's limits",
            result.evaluated_contributors
        ))?;
        return Ok(());
    }
    crate::console::line(format_args!(
        "contributors ({} listed of {} evaluated, largest peak variance share first):",
        result.contributors.len(),
        result.evaluated_contributors
    ))?;
    crate::console::line(format_args!(
        "  {:<24} {:<10} {:<10} {:>13} {:>13}",
        "INSTANCE", "PARAMETER", "SCOPE", "PEAK SHARE", "AT FREQUENCY"
    ))?;
    for contributor in &result.contributors {
        // A contributor that never moves the response has no frequency it
        // peaks at.
        let (peak, frequency) = contributor.shares.iter().zip(&result.points).fold(
            (0.0_f64, None),
            |best, (share, point)| {
                if share.abs() > best.0.abs() {
                    (*share, Some(point.frequency))
                } else {
                    best
                }
            },
        );
        crate::console::line(format_args!(
            "  {:<24} {:<10} {:<10} {:>13.6e} {:>13}",
            truncate(&contributor.instance, 24),
            truncate(&contributor.parameter, 10),
            contributor.scope.tag(),
            peak,
            optional(frequency)
        ))?;
    }
    Ok(())
}

/// Write a complete AC mismatch report using the same projection as
/// conversion.
fn export_ac_match(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::AcMatchResult,
) -> Result<(), CliError> {
    let Some(resolved) = ctx.resolve_output("acmatch") else {
        return Ok(());
    };
    let analysis_id = resolved.analysis("acmatch")?;
    super::payload_report::publish(
        ctx,
        &resolved.path,
        analysis_id,
        "acmatch",
        "AC Mismatch",
        || rspice_core::execution::AnalysisResultDocument::from_ac_match(analysis_id, result),
    )?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  AC mismatch exported to: {}",
            resolved.path.display()
        ))?;
    }
    Ok(())
}

/// Write a complete mismatch report using the same projection as conversion.
fn export_dc_match(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::dcmatch::DcMatchResult,
) -> Result<(), CliError> {
    let Some(resolved) = ctx.resolve_output("dcmatch") else {
        return Ok(());
    };
    let analysis_id = resolved.analysis("dcmatch")?;
    super::payload_report::publish(
        ctx,
        &resolved.path,
        analysis_id,
        "dcmatch",
        "DC Mismatch",
        || rspice_core::execution::AnalysisResultDocument::from_dc_match(analysis_id, result),
    )?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  DC mismatch exported to: {}",
            resolved.path.display()
        ))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::stability_sentence;
    use rspice_core::analysis::PssStabilityVerdict;

    /// The discontinuous boost's slowest mode, 0.9914 per period, takes
    /// -1/ln(0.9914) = 115.8 periods to fall by e.
    #[test]
    fn the_stability_sentence_states_the_slowest_modes_rate_and_time() {
        assert_eq!(
            stability_sentence(PssStabilityVerdict::Stable, 0.9914).as_deref(),
            Some(
                "The steady state is stable: its slowest mode decays by 0.9914 per period \
                 (about 116 periods to fall by e)."
            )
        );
        assert_eq!(
            stability_sentence(PssStabilityVerdict::Stable, 2.0e-5).as_deref(),
            Some(
                "The steady state is stable: its slowest mode decays by 2.00e-5 per period \
                 (less than one period to fall by e)."
            )
        );
        assert_eq!(
            stability_sentence(PssStabilityVerdict::Unstable, 1.25).as_deref(),
            Some(
                "The steady state is unstable: a mode grows by 1.2500 per period (about 4 \
                 periods to grow by e), so the circuit will not stay on this waveform."
            )
        );
        assert_eq!(
            stability_sentence(PssStabilityVerdict::Indeterminate, 0.5),
            None
        );
    }
}
