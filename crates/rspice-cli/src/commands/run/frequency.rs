//! Frequency-domain and small-signal analyses: `.AC` (including `DATA=`
//! table sweeps), `.DISTO`, `.STB`, `.NOISE` (including `DATA=`), `.PZ`,
//! `.TF`, and `.SENS`.
//!
//! `.DISTO` exports the actual sinusoidal peak phasors produced by the core's
//! third-order Volterra solver, together with each product's physical
//! frequency and explicit magnitude normalization to the F1 response. The
//! report-shaped analyses (`.TF`, `.PZ`, `.SENS`) use typed table sections
//! for HDF5 export, retaining their signal quantities and coordinates.

use super::RunContext;
use super::shared::{self, generate_frequency_sweep, map_hdf5_output_error};
use crate::cli::{CliError, OutputFormat};
use crate::commands::run_signals::{ComplexSignal, ac_signals, voltage_display_name};
use crate::hdf5::{
    Hdf5AcSection, Hdf5DistortionSection, Hdf5DistortionSeries, Hdf5DistortionSignal,
    Hdf5SimulationData, Hdf5WaveformSection, write_hdf5,
};
use crate::report::format_spice_exponent;

use super::payload_report as report;
mod state;
mod table;
mod xyce_sensitivity;
pub(super) use state::{StatePublication, run_at_transient_state, shared_state_times};
pub(super) use xyce_sensitivity::{
    is_xyce_sensitivity, run_xyce_sensitivity, xyce_sensitivity_cards_reading,
};

fn map_frequency_error(
    ctx: &RunContext<'_>,
    analysis: &str,
    source: rspice_core::SimulationError,
) -> CliError {
    if matches!(source, rspice_core::SimulationError::Aborted) {
        super::cancellation_cli_error(ctx.args.timeout)
    } else {
        CliError::CoreSimulationError {
            source,
            analysis: Some(analysis.to_string()),
        }
    }
}

/// Run `.TF`: DC small-signal transfer function, input impedance, and
/// output impedance, reported in ngspice's format.
pub(super) fn run_tf_from_command(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    output_is_current: bool,
    input_source: &str,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!("Running DC transfer function analysis..."))?;
    }

    let result = ctx
        .engine
        .run_transfer_function_with_abort(
            ctx.netlist,
            output_node,
            reference_node,
            output_is_current,
            input_source,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| map_frequency_error(ctx, "Transfer Function", source))?;

    finish_tf_result(ctx, &result)
}

/// Run a swept `.TF` (`.tf V(out) dec 20 10 10Meg`): the transfer from
/// every independent source to the one output at each frequency of the band,
/// written as the app's run keeps it, one complex curve per source named as
/// the ratio it is (`V(out)/VIN`) on the frequency axis.
pub(super) fn run_swept_tf_from_command(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    output_is_current: bool,
    sweep: &rspice_core::netlist::TfSweep,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running swept transfer function: {} to {} Hz ({} points)...",
            sweep.start_freq, sweep.stop_freq, sweep.points
        ))?;
    }
    let frequencies = generate_frequency_sweep(
        sweep.variation,
        sweep.points,
        sweep.start_freq,
        sweep.stop_freq,
    )?;
    let result = ctx
        .engine
        .run_swept_transfer_function_with_abort(
            ctx.netlist,
            output_node,
            reference_node,
            output_is_current,
            &frequencies,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| map_frequency_error(ctx, "Transfer Function", source))?;
    finish_swept_tf(ctx, &result, is_logarithmic(sweep.variation))
}

fn finish_swept_tf(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::SweptTransferResult,
    logarithmic: bool,
) -> Result<(), CliError> {
    for source in &result.sources {
        let frequencies = result.frequencies.iter();
        if let Some((frequency, _)) = frequencies
            .zip(&source.transfer)
            .find(|(_, transfer)| !transfer.re.is_finite() || !transfer.im.is_finite())
        {
            if ctx.waive_nonfinite() {
                continue;
            }
            return Err(CliError::SimulationError {
                message: format!(
                    "{} is non-finite at {frequency:e} Hz; the solution is not \
                     physical. Use --allow-nonfinite to export anyway.",
                    result.curve_name(source)
                ),
                analysis: Some("Transfer Function".to_string()),
            });
        }
    }
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Swept transfer function: {} frequency points, {} sources to {}",
            result.frequencies.len(),
            result.sources.len(),
            result.output
        ))?;
    }

    if let Some(output) = ctx.resolve_output("tf") {
        let analysis_id = output.analysis("tf")?;
        use super::export::{ColumnData, ExportColumn, ExportTable};
        let table = ExportTable {
            scale_unit: Some(rspice_core::execution::SignalUnit::Hertz.symbol()),
            analysis: "tf".to_string(),
            plot_name: "Swept Transfer Function".to_string(),
            scale_name: "frequency".to_string(),
            scale_type: "frequency".to_string(),
            logarithmic,
            scale: result.frequencies.clone(),
            columns: result
                .sources
                .iter()
                .map(|source| ExportColumn {
                    unit: Some(source.unit(result.output_is_current).symbol()),
                    name: result.curve_name(source),
                    var_type: "gain".to_string(),
                    data: ColumnData::Complex {
                        real: source.transfer.iter().map(|value| value.re).collect(),
                        imag: source.transfer.iter().map(|value| value.im).collect(),
                    },
                })
                .collect(),
        };
        super::document::publish_table_result(
            ctx,
            &output.path,
            analysis_id,
            table_schema(&table)?,
            &table,
            || {
                rspice_core::execution::AnalysisResultDocument::from_swept_transfer_function(
                    analysis_id,
                    result,
                )
            },
        )?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Swept transfer function exported to: {}",
                output.path.display()
            ))?;
        }
    }
    Ok(())
}

pub(super) fn finish_tf_result(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::TransferFunctionResult,
) -> Result<(), CliError> {
    let current_probe = result
        .output
        .strip_prefix("I(")
        .and_then(|name| name.strip_suffix(')'));

    // ngspice's exact labels, per-form ordering, and C-style %e exponent
    // formatting, so scripts written against ngspice's .TF output parse
    // RSpice's unchanged.
    let probe = result.output.to_lowercase();
    let source = result.input.to_lowercase();
    if !ctx.quiet {
        let gain = format_spice_exponent(result.gain);
        let zin = format_spice_exponent(result.input_impedance);
        let zout = format_spice_exponent(result.output_impedance);
        crate::console::line(format_args!("Transfer function information:"))?;
        crate::console::line(format_args!("transfer_function = {gain}"))?;
        if let Some(output_node) = current_probe {
            crate::console::line(format_args!("{source}#input_impedance = {zin}"))?;
            crate::console::line(format_args!(
                "{}#output_impedance = {zout}",
                output_node.to_lowercase()
            ))?;
        } else {
            crate::console::line(format_args!("output_impedance_at_{probe} = {zout}"))?;
            crate::console::line(format_args!("{source}#input_impedance = {zin}"))?;
        }
    }

    if let Some(output) = ctx.resolve_output("tf") {
        let analysis_id = output.analysis("tf")?;
        use super::export::{ColumnData, ExportColumn, ExportTable};

        let scalar = |name: &str, var_type: &str, unit, value: f64| ExportColumn {
            unit: Some(unit),
            name: name.to_string(),
            var_type: var_type.to_string(),
            data: ColumnData::Real(vec![value]),
        };
        let table = ExportTable {
            scale_unit: Some(rspice_core::execution::SignalUnit::Dimensionless.symbol()),
            analysis: "tf".to_string(),
            plot_name: "DC Transfer Function".to_string(),
            scale_name: "point".to_string(),
            scale_type: "index".to_string(),
            logarithmic: false,
            scale: vec![0.0],
            columns: vec![
                scalar(
                    "transfer_function",
                    crate::commands::export_table::unit_type(&result.gain_unit, "gain"),
                    result.gain_unit.symbol(),
                    result.gain,
                ),
                scalar(
                    &format!("{source}#input_impedance"),
                    "resistance",
                    rspice_core::execution::SignalUnit::Ohm.symbol(),
                    result.input_impedance,
                ),
                scalar(
                    &format!("output_impedance_at_{probe}"),
                    "resistance",
                    rspice_core::execution::SignalUnit::Ohm.symbol(),
                    result.output_impedance,
                ),
            ],
        };
        super::document::publish_table_result(
            ctx,
            &output.path,
            analysis_id,
            // The transfer function exports three named scalars rather than a
            // series, so its typed values live in the document's payload.
            super::document::empty_schema(),
            &table,
            || {
                rspice_core::execution::AnalysisResultDocument::from_transfer_function(
                    analysis_id,
                    result,
                )
            },
        )?;

        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Transfer function exported to: {}",
                output.path.display()
            ))?;
        }
    }

    Ok(())
}

pub(super) fn run_disto(
    ctx: &RunContext<'_>,
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start_freq: f64,
    stop_freq: f64,
    f2_over_f1: Option<f64>,
) -> Result<(), CliError> {
    let mode = if f2_over_f1.is_some() {
        "two-tone intermodulation"
    } else {
        "single-tone harmonic"
    };
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running DISTO {mode} analysis: {start_freq} to {stop_freq} Hz ({points} points)..."
        ))?;
    }

    let frequencies = generate_frequency_sweep(variation, points, start_freq, stop_freq)?;
    let result = ctx
        .engine
        .run_distortion_with_abort(
            ctx.netlist,
            &frequencies,
            f2_over_f1,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| map_frequency_error(ctx, "DISTO", source))?;

    finish_disto_result(ctx, &result, is_logarithmic(variation))
}

/// `logarithmic` is a `DEC` or `OCT` sweep of F1, and `false` when the
/// caller does not know how the frequencies were spaced.
pub(super) fn finish_disto_result(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::DistortionAnalysisResult,
    logarithmic: bool,
) -> Result<(), CliError> {
    let projection = distortion_projection(ctx, result)?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "DISTO Analysis: {} F1 points, products: {}",
            result.points.len(),
            projection
                .series
                .iter()
                .filter(|series| series.is_product)
                .map(|series| series.label.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))?;
        if ctx.verbose {
            crate::console::line(format_args!(
                "  Values are actual sinusoidal peak phasors; every non-F1 ratio is |response|/|F1| for the same signal"
            ))?;
        }
    }

    if let Some(output) = ctx.resolve_output("disto") {
        let analysis_id = output.analysis("disto")?;
        let table = distortion_export_table(projection.clone())?.swept_logarithmically(logarithmic);
        let schema = table_schema(&table)?;
        super::document::publish_analysis_result(
            ctx,
            &output.path,
            analysis_id,
            schema,
            || rspice_core::execution::AnalysisResultDocument::from_distortion(analysis_id, result),
            |path, format| {
                if matches!(format, OutputFormat::Hdf5) {
                    let mut data = Hdf5SimulationData::new();
                    data.title = "Volterra Distortion Analysis".to_string();
                    data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                    data.distortion = Some(distortion_hdf5_section(&projection)?);
                    write_hdf5(path, &data).map_err(|error| map_hdf5_output_error(path, error))
                } else if let Some(raw_format) = raw_format(format) {
                    crate::commands::publish::artifact(path, |writer| {
                        write_distortion_plots(writer, raw_format, &projection, logarithmic)
                            .map_err(|error| CliError::output_error(path, error))
                    })
                    .map_err(|error| crate::cli::map_atomic_output_error(path, error))
                } else {
                    table.write(path, format)
                }
            },
        )?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Volterra distortion products exported to: {}",
                output.path.display()
            ))?;
        }
    }

    Ok(())
}

/// The rawfile ngspice writes for `.SENS`: one "Sensitivity Analysis" plot
/// whose vectors are the output's derivatives, one per parameter, named
/// `v(<parameter>)` for a voltage output and `i(<parameter>)` for a current;
/// one real point for DC, complex over the frequency scale for AC. The
/// derivatives' context (nominal values, normalized and polar forms,
/// availability) stays in the tables and the typed document: an ngspice
/// reader takes every vector of this plot for a sensitivity.
fn write_sensitivity_plot(
    writer: &mut dyn std::io::Write,
    format: rspice_core::io::raw_export::RawFormat,
    output_unit: &rspice_core::execution::SignalUnit,
    frequencies: Option<&[f64]>,
    derivatives: &[(&str, Vec<(f64, f64)>)],
) -> std::io::Result<()> {
    use rspice_core::io::raw_export;
    let (quantity, var_type) = match output_unit {
        rspice_core::execution::SignalUnit::Ampere => ("i", "current"),
        _ => ("v", "voltage"),
    };
    let names = derivatives
        .iter()
        .map(|(vector, _)| format!("{quantity}({vector})"))
        .collect::<Vec<_>>();
    let variables = frequencies
        .map(|_| ("frequency", "frequency"))
        .into_iter()
        .chain(names.iter().map(|name| (name.as_str(), var_type)))
        .collect::<Vec<_>>();
    let scale = usize::from(frequencies.is_some());
    let layout = raw_export::RawPlotLayout {
        title: "Sensitivity Analysis",
        date: "Generated by RSpice",
        plot_name: "Sensitivity Analysis",
        options: &[],
        complex: frequencies.is_some(),
        logarithmic: false,
        variables: &variables,
        points: frequencies.map_or(1, <[f64]>::len),
    };
    raw_export::write_raw_plot(
        writer,
        &layout,
        format,
        raw_export::write_raw_exponent,
        |row, variable| match variable.checked_sub(scale) {
            Some(column) => derivatives[column].1[row],
            None => (frequencies.map_or(0.0, |frequencies| frequencies[row]), 0.0),
        },
    )
}

/// The rawfile ngspice writes for a distortion analysis: one plot per
/// product it reports (the second and third harmonics of one tone, or the
/// f1+f2, f1-f2 and 2f1-f2 intermodulation products of two), each over the
/// F1 sweep with every signal's peak phasor under the signal's own name.
fn write_distortion_plots(
    writer: &mut dyn std::io::Write,
    format: rspice_core::io::raw_export::RawFormat,
    projection: &DistortionProjection,
    logarithmic: bool,
) -> std::io::Result<()> {
    use rspice_core::analysis::DistortionProduct;
    use rspice_core::io::raw_export;
    let plots: &[(DistortionProduct, &str)] = if projection.f2_over_f1.is_some() {
        &[
            (DistortionProduct::Sum, "DISTORTION - IM: f1+f2"),
            (DistortionProduct::Difference, "DISTORTION - IM: f1-f2"),
            (
                DistortionProduct::ThirdOrderDifference,
                "DISTORTION - IM: 2f1-f2",
            ),
        ]
    } else {
        &[
            (
                DistortionProduct::SecondHarmonic,
                "DISTORTION - 2nd harmonic",
            ),
            (
                DistortionProduct::ThirdHarmonic,
                "DISTORTION - 3rd harmonic",
            ),
        ]
    };
    for (product, plot_name) in plots {
        let Some(series) = projection
            .series
            .iter()
            .find(|series| series.label == product.label())
        else {
            continue;
        };
        let variables = std::iter::once(("frequency", "frequency"))
            .chain(
                series
                    .signals
                    .iter()
                    .map(|signal| (signal.display_name.as_str(), signal.raw_variable_type())),
            )
            .collect::<Vec<_>>();
        let layout = raw_export::RawPlotLayout {
            title: plot_name,
            date: "Generated by RSpice",
            plot_name,
            options: &[],
            complex: true,
            logarithmic,
            variables: &variables,
            points: projection.f1_frequencies.len(),
        };
        raw_export::write_raw_plot(
            writer,
            &layout,
            format,
            raw_export::write_raw_exponent,
            |row, variable| match variable.checked_sub(1) {
                None => (projection.f1_frequencies[row], 0.0),
                Some(column) => (
                    series.signals[column].real[row],
                    series.signals[column].imag[row],
                ),
            },
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct DistortionSeries {
    label: String,
    is_product: bool,
    physical_frequencies: Vec<f64>,
    signals: Vec<ComplexSignal>,
}

#[derive(Debug, Clone)]
struct DistortionProjection {
    f2_over_f1: Option<f64>,
    f1_frequencies: Vec<f64>,
    series: Vec<DistortionSeries>,
}

fn distortion_projection(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::DistortionAnalysisResult,
) -> Result<DistortionProjection, CliError> {
    use rspice_core::analysis::{AcResult, DistortionProduct};

    if result.points.is_empty() {
        return Err(distortion_schema_error(
            "the core returned no F1 result points".to_string(),
        ));
    }

    let f1_rows: Vec<AcResult> = result
        .points
        .iter()
        .map(|point| point.fundamental_f1.clone())
        .collect();
    let f1_frequencies: Vec<f64> = f1_rows.iter().map(|row| row.frequency).collect();
    let mut series = vec![distortion_series(ctx, "f1", false, f1_rows)?];

    if result.is_two_tone() {
        let f2_rows = result
            .points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                point.fundamental_f2.clone().ok_or_else(|| {
                    distortion_schema_error(format!(
                        "missing F2 fundamental response at F1 point {index}"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        series.push(distortion_series(ctx, "f2", false, f2_rows)?);
    }

    let product_kinds = DistortionProduct::for_mode(result.is_two_tone());
    for &product in product_kinds {
        let rows = result
            .points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                point
                    .product(product)
                    .map(|value| value.response.clone())
                    .ok_or_else(|| {
                        distortion_schema_error(format!(
                            "missing '{}' response at F1 point {index}",
                            product.label()
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        series.push(distortion_series(ctx, product.label(), true, rows)?);
    }

    let sample_count = f1_frequencies.len();
    if series.iter().any(|value| {
        value.physical_frequencies.len() != sample_count
            || value.signals.iter().any(|signal| {
                signal.real.len() != sample_count || signal.imag.len() != sample_count
            })
    }) {
        return Err(distortion_schema_error(
            "a projected series length does not match the F1 sweep".to_string(),
        ));
    }

    Ok(DistortionProjection {
        f2_over_f1: result.f2_over_f1,
        f1_frequencies,
        series,
    })
}

fn distortion_series(
    ctx: &RunContext<'_>,
    label: &str,
    is_product: bool,
    rows: Vec<rspice_core::analysis::AcResult>,
) -> Result<DistortionSeries, CliError> {
    let physical_frequencies: Vec<f64> = rows.iter().map(|row| row.frequency).collect();
    let signals = ac_signals(&rows).map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some(format!("DISTO {label} output projection")),
    })?;
    let signals = crate::commands::run_signals::complex_export_signals(
        ctx.netlist,
        &ctx.engine.module_variable_units(),
        rspice_core::execution::AnalysisResultKind::Distortion,
        "DISTO",
        &physical_frequencies,
        &signals,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some(format!("DISTO {label} output projection")),
    })?;

    for signal in &signals {
        for (index, (&real, &imag)) in signal.real.iter().zip(&signal.imag).enumerate() {
            if !real.is_finite() || !imag.is_finite() {
                if ctx.waive_nonfinite() {
                    continue;
                }
                return Err(CliError::SimulationError {
                    message: format!(
                        "{label}:{} is non-finite at F1 point {index}; the distortion response is not physical. Use --allow-nonfinite to export anyway.",
                        signal.display_name
                    ),
                    analysis: Some("DISTO".to_string()),
                });
            }
        }
    }

    Ok(DistortionSeries {
        label: label.to_string(),
        is_product,
        physical_frequencies,
        signals,
    })
}

fn distortion_schema_error(message: String) -> CliError {
    CliError::CoreSimulationError {
        source: rspice_core::SimulationError::Circuit(format!(
            "malformed distortion result: {message}"
        )),
        analysis: Some("DISTO output projection".to_string()),
    }
}

fn distortion_export_table(
    projection: DistortionProjection,
) -> Result<super::export::ExportTable, CliError> {
    use super::export::{ColumnData, ExportColumn, ExportTable};

    let f1_signals = projection
        .series
        .first()
        .map(|series| series.signals.clone())
        .unwrap_or_default();
    let mut columns = Vec::new();
    if let Some(ratio) = projection.f2_over_f1 {
        columns.push(ExportColumn {
            unit: None,
            name: "f2_over_f1".to_string(),
            var_type: "ratio".to_string(),
            data: ColumnData::Real(vec![ratio; projection.f1_frequencies.len()]),
        });
    }

    for series in projection.series {
        if series.label != "f1" {
            columns.push(ExportColumn {
                unit: None,
                name: format!("frequency({})", series.label),
                var_type: "frequency".to_string(),
                data: ColumnData::Real(series.physical_frequencies),
            });
        }

        for signal in series.signals {
            let phasor_name = format!("peak({}:{})", series.label, signal.display_name);
            let magnitudes: Vec<f64> = signal
                .real
                .iter()
                .zip(&signal.imag)
                .map(|(&real, &imag)| real.hypot(imag))
                .collect();
            let phases: Vec<f64> = signal
                .real
                .iter()
                .zip(&signal.imag)
                .map(|(&real, &imag)| imag.atan2(real).to_degrees())
                .collect();
            let ratios = if series.label == "f1" {
                None
            } else {
                distortion_magnitude_ratio(&f1_signals, &series.label, &signal, &magnitudes)?
            };
            let var_type = signal.raw_variable_type().to_string();
            columns.push(ExportColumn {
                unit: None,
                name: phasor_name,
                var_type: var_type.clone(),
                data: ColumnData::Complex {
                    real: signal.real,
                    imag: signal.imag,
                },
            });
            columns.push(ExportColumn {
                unit: None,
                name: format!("magnitude({}:{})", series.label, signal.display_name),
                var_type,
                data: ColumnData::Real(magnitudes.clone()),
            });
            columns.push(ExportColumn {
                unit: None,
                name: format!("phase_deg({}:{})", series.label, signal.display_name),
                var_type: "phase".to_string(),
                data: ColumnData::Real(phases),
            });

            if let Some(ratios) = ratios {
                columns.push(ExportColumn {
                    unit: None,
                    name: format!(
                        "magnitude_ratio_to_f1({}:{})",
                        series.label, signal.display_name
                    ),
                    var_type: "ratio".to_string(),
                    data: ColumnData::Real(ratios),
                });
            }
        }
    }

    Ok(ExportTable {
        scale_unit: None,
        analysis: "disto".to_string(),
        plot_name: "Volterra Distortion Analysis".to_string(),
        scale_name: "frequency(f1)".to_string(),
        scale_type: "frequency".to_string(),
        logarithmic: false,
        scale: projection.f1_frequencies,
        columns,
    })
}

fn distortion_hdf5_section(
    projection: &DistortionProjection,
) -> Result<Hdf5DistortionSection, CliError> {
    let f1_signals = projection
        .series
        .first()
        .map(|series| series.signals.as_slice())
        .unwrap_or_default();
    let mut hdf5_series = Vec::with_capacity(projection.series.len());

    for series in &projection.series {
        let mut signals = Vec::with_capacity(series.signals.len());
        for signal in &series.signals {
            let magnitude: Vec<f64> = signal
                .real
                .iter()
                .zip(&signal.imag)
                .map(|(&real, &imag)| real.hypot(imag))
                .collect();
            let phase_degrees = signal
                .real
                .iter()
                .zip(&signal.imag)
                .map(|(&real, &imag)| imag.atan2(real).to_degrees())
                .collect();
            let magnitude_ratio_to_f1 = if series.label == "f1" {
                None
            } else {
                distortion_magnitude_ratio(f1_signals, &series.label, signal, &magnitude)?
            };
            signals.push(Hdf5DistortionSignal {
                name: signal.display_name.clone(),
                var_type: signal.raw_variable_type().to_string(),
                real: signal.real.clone(),
                imag: signal.imag.clone(),
                magnitude,
                phase_degrees,
                magnitude_ratio_to_f1,
            });
        }
        hdf5_series.push(Hdf5DistortionSeries {
            label: series.label.clone(),
            is_product: series.is_product,
            physical_frequency: series.physical_frequencies.clone(),
            signals,
        });
    }

    Ok(Hdf5DistortionSection {
        mode: if projection.f2_over_f1.is_some() {
            "two_tone".to_string()
        } else {
            "harmonic".to_string()
        },
        f2_over_f1: projection.f2_over_f1,
        phasor_convention: "actual_sinusoidal_peak".to_string(),
        ratio_normalization: "magnitude_over_same_signal_f1_magnitude".to_string(),
        f1_frequency: projection.f1_frequencies.clone(),
        series: hdf5_series,
    })
}

/// Each response magnitude over the same signal's F1 magnitude.
///
/// A signal with no fundamental at some point (a supply rail, a quiet branch)
/// has no ratio to it, so it gets no ratio column rather than a zero or an
/// infinity; its product phasors are still exported.
fn distortion_magnitude_ratio(
    f1_signals: &[ComplexSignal],
    series_label: &str,
    signal: &ComplexSignal,
    numerator_magnitudes: &[f64],
) -> Result<Option<Vec<f64>>, CliError> {
    let fundamental = f1_signals
        .iter()
        .find(|fundamental| {
            fundamental.kind == signal.kind
                && fundamental.raw_name.eq_ignore_ascii_case(&signal.raw_name)
        })
        .ok_or_else(|| {
            distortion_schema_error(format!(
                "{series_label} response has signal '{}' but the F1 response does not",
                signal.display_name
            ))
        })?;
    if fundamental.real.len() != numerator_magnitudes.len()
        || fundamental.imag.len() != numerator_magnitudes.len()
    {
        return Err(distortion_schema_error(format!(
            "{series_label} response signal '{}' does not align with its F1 normalization series",
            signal.display_name
        )));
    }

    Ok(numerator_magnitudes
        .iter()
        .zip(fundamental.real.iter().zip(&fundamental.imag))
        .map(|(&numerator, (&real, &imag))| {
            let denominator = real.hypot(imag);
            (denominator > 0.0).then(|| numerator / denominator)
        })
        .collect())
}

pub(super) fn run_ac_data(ctx: &RunContext<'_>, table_name: &str) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running AC DATA analysis from table {table_name}..."
        ))?;
    }

    let result = ctx
        .engine
        .run_ac_table_with_abort(ctx.netlist, table_name, &crate::abort::ProcessAbort)
        .map_err(|source| map_frequency_error(ctx, "AC DATA", source))?;
    finish_ac_table(ctx, &result)
}

pub(super) fn finish_ac_table(
    ctx: &RunContext<'_>,
    table: &rspice_core::engine::FrequencyDataResult<rspice_core::analysis::AcResult>,
) -> Result<(), CliError> {
    finish_ac(ctx, &table.points, Some(table), &[], false)
}

fn ac_noise_grid(
    ctx: &RunContext<'_>,
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start: f64,
    stop: f64,
) -> Result<Vec<f64>, CliError> {
    rspice_core::analysis::ac::AcSweepProfile::for_netlist(ctx.netlist)
        .frequencies(
            variation,
            points,
            start,
            stop,
            ctx.engine.config().resource_limits.max_result_values,
            &crate::abort::ProcessAbort,
        )
        .map_err(shared::frequency_sweep_error)
}

pub(super) fn run_ac(
    ctx: &RunContext<'_>,
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start_freq: f64,
    stop_freq: f64,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running AC analysis: {} to {} Hz ({} points)...",
            start_freq, stop_freq, points
        ))?;
    }

    let frequencies = ac_noise_grid(ctx, variation, points, start_freq, stop_freq)?;
    run_ac_frequencies(ctx, frequencies, is_logarithmic(variation))
}

/// Whether a `DEC`/`OCT`/`LIN` sweep spaces its points logarithmically.
fn is_logarithmic(variation: rspice_core::netlist::FreqVariation) -> bool {
    use rspice_core::netlist::FreqVariation;
    match variation {
        FreqVariation::Dec | FreqVariation::Oct => true,
        FreqVariation::Lin => false,
    }
}

/// Whether an `.AC`, `.NOISE` or `.DISTO` card sweeps its frequencies by
/// decade or octave; `false` for any other card.
pub(super) fn sweeps_logarithmically(command: &rspice_core::netlist::AnalysisCommand) -> bool {
    use rspice_core::netlist::AnalysisCommand;
    match command {
        AnalysisCommand::Ac { variation, .. }
        | AnalysisCommand::Noise { variation, .. }
        | AnalysisCommand::Disto { variation, .. } => is_logarithmic(*variation),
        _ => false,
    }
}

fn run_ac_frequencies(
    ctx: &RunContext<'_>,
    frequencies: Vec<f64>,
    logarithmic: bool,
) -> Result<(), CliError> {
    let (results, operating_point) = ctx
        .engine
        .run_ac_reporting_operating_point_with_abort(
            ctx.netlist,
            &frequencies,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| map_frequency_error(ctx, "AC", source))?;
    finish_ac(ctx, &results, None, &operating_point, logarithmic)
}

pub(super) fn finish_ac_results(
    ctx: &RunContext<'_>,
    results: &[rspice_core::analysis::AcResult],
    logarithmic: bool,
) -> Result<(), CliError> {
    finish_ac(ctx, results, None, &[], logarithmic)
}

/// Finish an AC sweep; `operating_point` holds the `device:param` values of
/// its bias point that a `.PRINT AC` card can print, empty when the run
/// reported none. `logarithmic` is a `DEC` or `OCT` sweep, and `false` when
/// the caller does not know how the frequencies were spaced.
fn finish_ac(
    ctx: &RunContext<'_>,
    results: &[rspice_core::analysis::AcResult],
    coordinates: Option<&rspice_core::engine::FrequencyDataResult<rspice_core::analysis::AcResult>>,
    operating_point: &[(String, f64)],
    logarithmic: bool,
) -> Result<(), CliError> {
    for result in results {
        for (node, voltage) in result.voltages.iter().enumerate() {
            if !voltage.re.is_finite() || !voltage.im.is_finite() {
                let name = result
                    .node_names
                    .get(node)
                    .map(|n| n.as_str())
                    .unwrap_or("node");
                if ctx.waive_nonfinite() {
                    continue;
                }
                return Err(CliError::SimulationError {
                    message: format!(
                        "{name} is non-finite at {:e} Hz; the solution is \
                                 not physical. Use --allow-nonfinite to export anyway.",
                        result.frequency
                    ),
                    analysis: Some("AC".to_string()),
                });
            }
        }
    }

    let measurements = match coordinates {
        Some(table) => rspice_core::analysis::evaluate_ac_table_measurements_with_abort(
            ctx.netlist,
            table,
            &crate::abort::ProcessAbort,
        ),
        None => rspice_core::analysis::evaluate_ac_measurements_with_abort(
            ctx.netlist,
            results,
            &crate::abort::ProcessAbort,
        ),
    }
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("AC measurement projection".to_string()),
    })?;
    ctx.record_measurements("AC", measurements)?;
    let continuous_measurements = match coordinates {
        Some(table) => {
            rspice_core::analysis::evaluate_ac_table_continuous_measurements_with_limits_and_abort(
                ctx.netlist,
                table,
                &ctx.engine.config().resource_limits,
                &crate::abort::ProcessAbort,
            )
        }
        None => rspice_core::analysis::evaluate_ac_continuous_measurements_with_limits_and_abort(
            ctx.netlist,
            results,
            &ctx.engine.config().resource_limits,
            &crate::abort::ProcessAbort,
        ),
    }
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("AC continuous measurement projection".to_string()),
    })?;
    super::shared::record_continuous_measurements(ctx, "AC_CONT", continuous_measurements)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "AC Analysis: {} frequency points",
            results.len()
        ))?;
        if ctx.verbose
            && let (Some(first), Some(last)) = (results.first(), results.last())
        {
            let first_label = first
                .node_names
                .first()
                .map_or_else(|| "V(1)".to_string(), |name| voltage_display_name(name, 1));
            crate::console::line(format_args!(
                "  @ {:e} Hz: |{}| = {:.4}",
                first.frequency,
                first_label,
                first.voltage_magnitude(1)
            ))?;
            crate::console::line(format_args!(
                "  @ {:e} Hz: |{}| = {:.4}",
                last.frequency,
                first_label,
                last.voltage_magnitude(1)
            ))?;
        }
    }

    // Projection is part of executing an authored output contract, not merely
    // serialization. Validate it even when the caller did not request a file
    // so `.SAVE`/`.PRINT` can never be reported as successful while skipped.
    let frequencies: Vec<f64> = results.iter().map(|result| result.frequency).collect();
    let ac_projection_error = |source| CliError::CoreSimulationError {
        source,
        analysis: Some("AC output projection".to_string()),
    };
    let inventory = ac_signals(results).map_err(ac_projection_error)?;
    let signals = crate::commands::run_signals::ac_export_signals(
        ctx.netlist,
        &ctx.engine.module_variable_units(),
        results,
        &frequencies,
        &inventory,
        operating_point,
        &ctx.engine.config().resource_limits,
        &crate::abort::ProcessAbort,
    )
    .map_err(ac_projection_error)?;
    super::xyce_files::record_print(
        ctx,
        rspice_core::netlist::OutputAnalysisKind::Ac,
        super::xyce_files::Scale::Frequency,
        || {
            Ok(
                super::export::complex_table("ac", "AC Analysis", frequencies.clone(), &signals)
                    .swept_logarithmically(logarithmic),
            )
        },
    )?;

    if let Some(output) = ctx.resolve_output("ac") {
        let analysis_id = output.analysis("ac")?;
        super::document::publish_analysis_result(
            ctx,
            &output.path,
            analysis_id,
            super::document::complex_schema(&signals)?,
            || {
                let builder = match coordinates {
                Some(table) => rspice_core::execution::AnalysisResultDocument::from_ac_table_with_limits_and_abort(
                    analysis_id,
                    table,
                    &ctx.engine.config().resource_limits,
                    &crate::abort::ProcessAbort,
                ),
                None => {
                    rspice_core::execution::AnalysisResultDocument::from_ac(analysis_id, results)
                }
            };
                // The document keeps what the deck's `.SAVE` cards keep, as its tables do.
                builder
                    .map(|builder| builder.retain_signals(|name| ctx.netlist.saves.selects(name)))
            },
            |path, format| {
                if let Some(coordinates) = coordinates {
                    table::write(
                        ctx,
                        path,
                        analysis_id,
                        format,
                        super::export::complex_table(
                            "ac",
                            "AC DATA Analysis",
                            frequencies.clone(),
                            &signals,
                        ),
                        &coordinates.columns,
                    )
                } else if matches!(format, OutputFormat::Hdf5) {
                    let mut data = Hdf5SimulationData::new();
                    data.title = "AC Analysis".to_string();
                    data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);

                    let mut ac = Hdf5AcSection::new(frequencies.clone());
                    for signal in &signals {
                        ac.add_signal(
                            signal.display_name.clone(),
                            signal.unit_symbol(),
                            signal.real.clone(),
                            signal.imag.clone(),
                        );
                    }
                    data.ac = Some(ac);

                    write_hdf5(path, &data).map_err(|err| map_hdf5_output_error(path, err))
                } else {
                    super::export::complex_table("ac", "AC Analysis", frequencies.clone(), &signals)
                        .swept_logarithmically(logarithmic)
                        .write(path, format)
                }
            },
        )?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "  AC response exported to: {}",
                output.path.display()
            ))?;
        }
    }
    Ok(())
}

/// Run `.STB`: Tian double-injection loop gain at a designated 0 V probe
/// source, with gain/phase margins extracted from the sweep.
pub(super) fn run_stb(
    ctx: &RunContext<'_>,
    card: &rspice_core::netlist::AnalysisCommand,
) -> Result<(), CliError> {
    use rspice_core::analysis::StbConfig;
    use rspice_core::netlist::AnalysisCommand;

    let AnalysisCommand::Stb {
        start_freq,
        stop_freq,
        probe,
        carrier,
        ..
    } = card
    else {
        return Err(CliError::SimulationError {
            message: "run_stb was given a card that is not .STB".to_string(),
            analysis: Some("STB".to_string()),
        });
    };

    // The card is the whole request: one conversion in the engine crate, so
    // `rspice run` cannot honour a keyword the other surfaces drop.
    let config = StbConfig::try_from(card).map_err(|error| CliError::SimulationError {
        message: format!("invalid .STB card: {error}"),
        analysis: Some("STB".to_string()),
    })?;

    if *carrier != rspice_core::netlist::StbCarrier::OperatingPoint {
        // The loop around a `.HB` or shooting `.PSS` steady state: the plan
        // names which one, and the steady state that card retained is
        // consumed as it is.
        let artifact = ctx.resolve_periodic_analysis("stb")?;
        let upstream = ctx.planned_upstream(artifact.analysis, "STB")?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "Running STB (loop stability) analysis around {upstream}: {start_freq} to \
                 {stop_freq} Hz, probe {probe}..."
            ))?;
        }
        let stb = {
            let periodic = ctx.periodic();
            if *carrier == rspice_core::netlist::StbCarrier::Shooting
                && let Some(operating_point) = periodic.pss(upstream)
            {
                ctx.engine.run_stb_from_pss_with_abort(
                    ctx.netlist,
                    config,
                    operating_point,
                    &crate::abort::ProcessAbort,
                )
            } else if *carrier == rspice_core::netlist::StbCarrier::HarmonicBalance
                && let Some((operating_point, _)) = periodic.hb(upstream)
            {
                ctx.engine.run_stb_from_hb_with_abort(
                    ctx.netlist,
                    config,
                    operating_point,
                    &crate::abort::ProcessAbort,
                )
            } else {
                return Err(super::periodic::missing_carrier(
                    ".STB",
                    artifact.analysis,
                    upstream,
                ));
            }
        }
        .map_err(|source| map_frequency_error(ctx, "STB", source))?;
        let output = artifact.path.map(|path| super::context::ResolvedOutput {
            path,
            analysis: Some(artifact.analysis),
        });
        return publish_stb_result(ctx, &stb, StbFamily::STB, || output, Some(upstream));
    }

    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running STB (loop stability) analysis: {} to {} Hz, probe {}...",
            start_freq, stop_freq, probe
        ))?;
    }
    let stb = ctx
        .engine
        .run_stb_with_abort(ctx.netlist, config, &crate::abort::ProcessAbort)
        .map_err(|source| map_frequency_error(ctx, "STB", source))?;

    finish_stb_result(ctx, &stb)
}

pub(super) fn finish_stb_result(
    ctx: &RunContext<'_>,
    stb: &rspice_core::engine::StbAnalysisResult,
) -> Result<(), CliError> {
    publish_stb_result(ctx, stb, StbFamily::STB, || ctx.resolve_output("stb"), None)
}

/// Report a `.PSTB` loop-gain sweep and publish it where the plan resolved
/// the card's artifact, measured around `upstream`.
pub(super) fn publish_periodic_stb_result(
    ctx: &RunContext<'_>,
    stb: &rspice_core::engine::StbAnalysisResult,
    artifact: super::context::PeriodicArtifact,
    upstream: rspice_core::execution::AnalysisInstanceId,
) -> Result<(), CliError> {
    let output = artifact.path.map(|path| super::context::ResolvedOutput {
        path,
        analysis: Some(artifact.analysis),
    });
    publish_stb_result(ctx, stb, StbFamily::PSTB, || output, Some(upstream))
}

/// The card a loop-gain sweep was authored as: `.STB` or `.PSTB`, which
/// report and publish the same sweep under their own names.
struct StbFamily {
    /// The name the console reports the sweep under.
    label: &'static str,
    /// The artifact's analysis tag.
    tag: &'static str,
    /// The flat table's plot name.
    plot: &'static str,
    document: fn(
        rspice_core::execution::AnalysisInstanceId,
        &rspice_core::analysis::stb::StbResult,
    ) -> Result<
        rspice_core::execution::AnalysisResultDocumentBuilder,
        rspice_core::execution::ResultDocumentError,
    >,
}

impl StbFamily {
    const STB: Self = Self {
        label: "STB",
        tag: "stb",
        plot: "STB Loop Gain",
        document: rspice_core::execution::AnalysisResultDocument::from_stability,
    };
    const PSTB: Self = Self {
        label: "PSTB",
        tag: "pstb",
        plot: "PSTB Loop Gain",
        document: rspice_core::execution::AnalysisResultDocument::from_periodic_stability,
    };
}

/// Report a loop-gain sweep and publish it where `output` resolves, with
/// `parent` as the steady state it was measured around, if any.
fn publish_stb_result(
    ctx: &RunContext<'_>,
    stb: &rspice_core::engine::StbAnalysisResult,
    family: StbFamily,
    output: impl FnOnce() -> Option<super::context::ResolvedOutput>,
    parent: Option<rspice_core::execution::AnalysisInstanceId>,
) -> Result<(), CliError> {
    for (freq, gain) in stb.frequencies.iter().zip(stb.loop_gains.iter()) {
        if !gain.re.is_finite() || !gain.im.is_finite() {
            if ctx.waive_nonfinite() {
                continue;
            }
            return Err(CliError::SimulationError {
                message: format!(
                    "loop gain is non-finite at {freq:e} Hz; the solution is not \
                     physical. Use --allow-nonfinite to export anyway."
                ),
                analysis: Some(family.label.to_string()),
            });
        }
    }

    let margins = &stb.result.margins;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "{} Analysis: {} frequency points, probe {}",
            family.label,
            stb.frequencies.len(),
            stb.probe_name
        ))?;
        if let Some(gain) = margins.dc_gain_db() {
            crate::console::line(format_args!("  DC loop gain: {gain:.2} dB"))?;
        } else {
            crate::console::line(format_args!("  DC loop gain: unavailable"))?;
        }
        if margins.phase_margin.is_none() {
            crate::console::line(format_args!(
                "  No unity-gain crossover found in the swept band; no phase margin to report"
            ))?;
        } else if let Some(margin) = margins.phase_margin {
            crate::console::line(format_args!(
                "  Phase margin: {:.2} deg at {:.4e} Hz (unity-gain crossover)",
                margin.value, margin.frequency
            ))?;
        }
        if let Some(margin) = margins.gain_margin {
            crate::console::line(format_args!(
                "  Gain margin: {:.2} dB at {:.4e} Hz",
                margin.value, margin.frequency
            ))?;
        } else {
            crate::console::line(format_args!(
                "  No negative-real-axis crossover found in the swept band; no gain margin to report"
            ))?;
        }
        if margins.num_crossovers > 1 {
            crate::console::line(format_args!(
                "  Multiple unity-gain crossovers: {}",
                margins.num_crossovers
            ))?;
        }
        for warning in &stb.result.warnings {
            crate::console::line(format_args!("  Warning: {warning}"))?;
        }
    }

    if let Some(output) = output() {
        let analysis_id = output.analysis(family.tag)?;
        use super::export::{ColumnData, ExportColumn, ExportTable};

        let mut table = ExportTable {
            scale_unit: Some("Hz".into()),
            analysis: family.tag.to_string(),
            plot_name: family.plot.to_string(),
            scale_name: "frequency".to_string(),
            scale_type: "frequency".to_string(),
            logarithmic: false,
            scale: stb.frequencies.clone(),
            columns: vec![
                ExportColumn {
                    unit: Some("1".into()),
                    name: "loopgain".to_string(),
                    var_type: "gain".to_string(),
                    data: ColumnData::Complex {
                        real: stb.loop_gains.iter().map(|g| g.re).collect(),
                        imag: stb.loop_gains.iter().map(|g| g.im).collect(),
                    },
                },
                ExportColumn {
                    unit: Some("dB".into()),
                    name: "loopgain_mag_db".to_string(),
                    var_type: "gain".to_string(),
                    data: ColumnData::optional_real(
                        stb.result
                            .bode_points
                            .iter()
                            .map(|point| point.magnitude_db)
                            .collect(),
                    ),
                },
                ExportColumn {
                    unit: Some("deg".into()),
                    name: "loopgain_phase_deg".to_string(),
                    var_type: "phase".to_string(),
                    data: ColumnData::optional_real(
                        stb.result
                            .bode_points
                            .iter()
                            .map(|point| point.phase_deg)
                            .collect(),
                    ),
                },
            ],
        };
        if ctx.format != OutputFormat::Json {
            crate::commands::waveform_io::append_stability_columns(
                &output.path,
                &mut table,
                stb.result.success,
                &stb.result.circuit_poles,
                ctx.engine.config().resource_limits,
            )?;
        }
        let schema = table_schema(&table)?;
        super::document::publish_analysis_result(
            ctx,
            &output.path,
            analysis_id,
            schema,
            || {
                (family.document)(analysis_id, &stb.result).map(|builder| match parent {
                    Some(parent) => builder.parent_analysis(parent),
                    None => builder,
                })
            },
            |path, format| {
                if matches!(format, OutputFormat::Hdf5) {
                    crate::hdf5::write_table(
                        path,
                        &table,
                        Some(super::document::hdf5_identity(ctx, analysis_id)?),
                    )
                } else {
                    table.write(path, format)
                }
            },
        )?;
        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Loop gain exported to: {}",
                output.path.display()
            ))?;
        }
    }

    Ok(())
}

/// The schema of a flat artifact assembled column by column rather than from
/// a projected signal list: each column keeps its exported name and value type.
fn table_schema(
    table: &super::export::ExportTable,
) -> Result<rspice_core::execution::SignalSchema, CliError> {
    super::document::distinct_schema(table.columns.iter().map(|column| {
        rspice_core::execution::signal_descriptor(
            &column.name,
            &column.name,
            rspice_core::execution::SignalKind::Scalar,
            if matches!(column.data, super::export::ColumnData::Complex { .. }) {
                rspice_core::execution::SignalValueType::Complex
            } else {
                rspice_core::execution::SignalValueType::Real
            },
        )
    }))
}

pub(super) fn run_noise(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    input_source: &str,
    variation: rspice_core::netlist::FreqVariation,
    points: usize,
    start_freq: f64,
    stop_freq: f64,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Noise analysis on {} from {} to {} Hz ({} points)...",
            output_node, start_freq, stop_freq, points
        ))?;
    }

    let input_source_exists = ctx.netlist.elements.iter().any(|element| {
        element.name.eq_ignore_ascii_case(input_source)
            && matches!(
                element.kind,
                rspice_core::netlist::ElementKind::VoltageSource(_)
                    | rspice_core::netlist::ElementKind::CurrentSource(_)
            )
    });
    if !input_source_exists {
        return Err(CliError::SimulationError {
            message: format!(
                "Invalid .NOISE input source '{}': expected an independent V or I source name",
                input_source
            ),
            analysis: Some("Noise".to_string()),
        });
    }

    let frequencies = ac_noise_grid(ctx, variation, points, start_freq, stop_freq)?;
    // Flat noise exports carry only spectra and, for RAW, band totals.
    // A typed document, an authored projection or the console's ranked
    // table can require full AC vectors and per-mechanism attribution.
    let totals_only = ctx.quiet
        && ctx.args.no_store
        && ctx.format != OutputFormat::Json
        && ctx.netlist.output_requests.is_empty()
        && ctx.netlist.saves.is_empty()
        && ctx.netlist.measurements.is_empty()
        && ctx.netlist.control_script.is_none();
    let needs_band =
        frequencies.len() > 1 && ctx.output.is_some() && raw_format(ctx.format).is_some();
    let (results, operating_point, band) = if totals_only && !needs_band {
        let points = ctx
            .engine
            .run_noise_spectra_named_with_input_source_and_abort(
                ctx.netlist,
                output_node,
                reference_node,
                input_source,
                &frequencies,
                ctx.engine.config().temperature,
                &crate::abort::ProcessAbort,
            )
            .map_err(|source| map_frequency_error(ctx, "Noise", source))?;
        (points, Vec::new(), None)
    } else if totals_only {
        let totals = ctx
            .engine
            .run_noise_totals_named_with_input_source_and_abort(
                ctx.netlist,
                output_node,
                reference_node,
                input_source,
                &frequencies,
                ctx.engine.config().temperature,
                &crate::abort::ProcessAbort,
            )
            .map_err(|source| map_frequency_error(ctx, "Noise", source))?;
        (totals.points, Vec::new(), Some(totals.spice_band_totals))
    } else {
        let (results, operating_point) = ctx
            .engine
            .run_noise_named_reporting_operating_point_with_abort(
                ctx.netlist,
                output_node,
                reference_node,
                input_source,
                &frequencies,
                ctx.engine.config().temperature,
                &crate::abort::ProcessAbort,
            )
            .map_err(|source| map_frequency_error(ctx, "Noise", source))?;
        (results, operating_point, None)
    };
    finish_noise_projected(
        ctx,
        output_node,
        reference_node,
        input_source,
        &results,
        true,
        None,
        &operating_point,
        is_logarithmic(variation),
        band,
    )
}

pub(super) fn run_noise_data(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    input_source: &str,
    table_name: &str,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Noise DATA analysis from table {table_name}..."
        ))?;
    }
    let result = ctx
        .engine
        .run_noise_table_named_with_input_source_and_abort(
            ctx.netlist,
            output_node,
            reference_node,
            input_source,
            table_name,
            ctx.engine.config().temperature,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| map_frequency_error(ctx, "Noise DATA", source))?;
    finish_noise_table(ctx, output_node, reference_node, input_source, &result)
}

pub(super) fn finish_noise_table(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    input_source: &str,
    table: &rspice_core::engine::FrequencyDataResult<rspice_core::analysis::NoiseResult>,
) -> Result<(), CliError> {
    finish_noise_projected(
        ctx,
        output_node,
        reference_node,
        input_source,
        &table.points,
        table.supports_band_integration(),
        Some(table),
        &[],
        false,
        None,
    )
}

pub(super) fn finish_noise_results(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    input_source: &str,
    results: &[rspice_core::analysis::NoiseResult],
    integrate: bool,
    logarithmic: bool,
) -> Result<(), CliError> {
    finish_noise_projected(
        ctx,
        output_node,
        reference_node,
        input_source,
        results,
        integrate,
        None,
        &[],
        logarithmic,
        None,
    )
}

/// Finish a noise sweep; `operating_point` holds the `device:param` values
/// of its bias point that a `.PRINT NOISE` card can print, empty when the
/// run reported none. `logarithmic` is a `DEC` or `OCT` sweep, and `false`
/// when the caller does not know how the frequencies were spaced.
fn finish_noise_projected(
    ctx: &RunContext<'_>,
    output_node: &str,
    reference_node: Option<&str>,
    input_source: &str,
    results: &[rspice_core::analysis::NoiseResult],
    integrate: bool,
    coordinates: Option<
        &rspice_core::engine::FrequencyDataResult<rspice_core::analysis::NoiseResult>,
    >,
    operating_point: &[(String, f64)],
    logarithmic: bool,
    precomputed_totals: Option<(f64, f64)>,
) -> Result<(), CliError> {
    use rspice_core::analysis::noise::NoiseInputQuantity;
    let has_input = results.iter().all(|r| r.input_referral_available());
    if !has_input {
        crate::console::line(format_args!(
            "  Input-referred noise unavailable at a transfer null. Exporting output noise only."
        ))?;
    } else if !ctx.quiet && results.iter().any(|r| r.input_referral_capped()) {
        crate::console::line(format_args!(
            "  Input referral uses the compatibility gain floor at one or more frequencies."
        ))?;
    }
    for result in results {
        if !result.output_noise_rms().is_finite()
            || (result.input_referral_available() && !result.input_referred_rms().is_finite())
        {
            if ctx.waive_nonfinite() {
                continue;
            }
            return Err(CliError::SimulationError {
                message: format!(
                    "noise spectrum is non-finite at {:e} Hz; the solution \
                     is not physical. Use --allow-nonfinite to export anyway.",
                    result.frequency
                ),
                analysis: Some("Noise".to_string()),
            });
        }
    }

    let band = rspice_core::analysis::IntegratedNoise::from_slice(results);
    let integrate = integrate && (coordinates.is_some() || band.spans_band());
    let measurements = match coordinates {
        Some(table) => rspice_core::analysis::evaluate_noise_table_measurements_with_abort(
            ctx.netlist,
            table,
            &crate::abort::ProcessAbort,
        ),
        None => rspice_core::analysis::evaluate_noise_measurements_with_abort(
            ctx.netlist,
            results,
            &crate::abort::ProcessAbort,
        ),
    }
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("Noise measurement projection".to_string()),
    })?;
    ctx.record_measurements("NOISE", measurements)?;
    let continuous_measurements = match coordinates {
        Some(table) => rspice_core::analysis::evaluate_noise_table_continuous_measurements_with_limits_and_abort(
            ctx.netlist, table, &ctx.engine.config().resource_limits, &crate::abort::ProcessAbort,
        ),
        None => rspice_core::analysis::evaluate_noise_continuous_measurements_with_limits_and_abort(
            ctx.netlist, results, &ctx.engine.config().resource_limits, &crate::abort::ProcessAbort,
        ),
    }
        .map_err(|source| CliError::CoreSimulationError {
            source,
            analysis: Some("NOISE continuous measurement projection".to_string()),
        })?;
    super::shared::record_continuous_measurements(ctx, "NOISE_CONT", continuous_measurements)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "Noise Analysis: {} frequency points",
            results.len()
        ))?;
        if let Some(reference) = reference_node {
            crate::console::line(format_args!(
                "  Output node: V({},{})",
                output_node, reference
            ))?;
        } else {
            crate::console::line(format_args!("  Output node: V({})", output_node))?;
        }
        crate::console::line(format_args!("  Input source: {}", input_source))?;
        if let (Some(first), Some(last)) = (results.first(), results.last()) {
            for point in [first, last] {
                crate::console::line(format_args!(
                    "  @ {:e} Hz: output_noise={:.6e} V/sqrt(Hz)",
                    point.frequency,
                    point.output_noise_rms()
                ))?;
                if point.input_referral_available() {
                    crate::console::line(format_args!(
                        "  @ {:e} Hz: input_referred={:.6e} {}",
                        point.frequency,
                        point.input_referred_rms(),
                        point
                            .input_quantity
                            .unwrap_or(NoiseInputQuantity::Voltage)
                            .amplitude_density_unit()
                    ))?;
                }
            }
        }

        if integrate {
            print_noise_contribution_summary(&band, ctx.verbose)?;
        } else if coordinates.is_some() {
            crate::console::line(format_args!(
                "  Total-noise integration unavailable: DATA requires at least two strictly increasing frequencies with every other coordinate constant"
            ))?;
        }
    }

    // A `.PRINT NOISE` card prints its own columns. Projecting it is part of
    // executing the deck, so an operand the sweep cannot supply fails even
    // when no file was requested.
    let printed = crate::commands::run_signals::noise_print_signals(
        ctx.netlist,
        &ctx.engine.module_variable_units(),
        results,
        operating_point,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("NOISE output projection".to_string()),
    })?;

    if let Some(signals) = &printed {
        super::xyce_files::record_print(
            ctx,
            rspice_core::netlist::OutputAnalysisKind::Noise,
            super::xyce_files::Scale::Frequency,
            || {
                Ok(super::export::complex_table(
                    "noise",
                    "Noise Spectral Density Curves",
                    results.iter().map(|result| result.frequency).collect(),
                    signals,
                ))
            },
        )?;
    }

    if let Some(output) = ctx.resolve_output("noise") {
        let analysis_id = output.analysis("noise")?;
        let noise_frequencies: Vec<f64> = results.iter().map(|result| result.frequency).collect();
        // ngspice-46 emits the onoise/inoise vectors in
        // root-spectral-density units (V/sqrt(Hz)) unless the legacy
        // `sqrnoise` control variable is set; exported tables carry
        // the modern convention so they diff cleanly against it.
        let onoise: Vec<f64> = results
            .iter()
            .map(|result| result.output_noise_rms())
            .collect();
        let inoise: Vec<f64> = results
            .iter()
            .map(|result| result.input_referred_rms())
            .collect();

        use super::export::{ColumnData, ExportColumn, ExportTable};
        let input_quantity = results
            .first()
            .and_then(|p| p.input_quantity)
            .unwrap_or(NoiseInputQuantity::Voltage);
        let input_type = if input_quantity == NoiseInputQuantity::Current {
            "current"
        } else {
            "voltage"
        };
        let output_unit = NoiseInputQuantity::Voltage.amplitude_density_unit();
        let input_unit = input_quantity.amplitude_density_unit();
        let totals = (integrate && raw_format(ctx.format).is_some()).then(|| {
            let (output, input) = precomputed_totals.unwrap_or_else(|| band.spice_band_totals());
            (output, has_input.then_some(input))
        });

        let mut table = match &printed {
            Some(signals) => super::export::complex_table(
                "noise",
                "Noise Spectral Density Curves",
                noise_frequencies.clone(),
                signals,
            )
            .swept_logarithmically(logarithmic),
            None => ExportTable {
                scale_unit: None,
                analysis: "noise".to_string(),
                plot_name: "Noise Spectral Density Curves".to_string(),
                scale_name: "frequency".to_string(),
                scale_type: "frequency".to_string(),
                logarithmic,
                scale: noise_frequencies.clone(),
                columns: vec![
                    ExportColumn {
                        unit: Some(output_unit.into()),
                        name: "onoise_spectrum".to_string(),
                        var_type: "voltage".to_string(),
                        data: ColumnData::Real(onoise.clone()),
                    },
                    ExportColumn {
                        unit: Some(input_unit.into()),
                        name: "inoise_spectrum".to_string(),
                        var_type: input_type.into(),
                        data: ColumnData::Real(inoise.clone()),
                    },
                ],
            },
        };
        if !has_input && printed.is_none() {
            table.columns.truncate(1);
        }
        let schema = table_schema(&table)?;
        super::document::publish_analysis_result(
            ctx,
            &output.path,
            analysis_id,
            schema,
            || {
                let builder = match coordinates {
                Some(table) => rspice_core::execution::AnalysisResultDocument::from_noise_table_with_limits_and_abort(
                    analysis_id,
                    table,
                    &ctx.engine.config().resource_limits,
                    &crate::abort::ProcessAbort,
                ),
                None => {
                    rspice_core::execution::AnalysisResultDocument::from_noise(analysis_id, results)
                }
            };
                // The document keeps what the deck's `.SAVE` cards keep, as its tables do.
                builder
                    .map(|builder| builder.retain_signals(|name| ctx.netlist.saves.selects(name)))
            },
            |path, format| {
                if let Some(coordinates) = coordinates {
                    table::write(ctx, path, analysis_id, format, table, &coordinates.columns)
                } else if matches!(format, OutputFormat::Hdf5) {
                    let mut data = Hdf5SimulationData::new();
                    data.title = "Noise Analysis".to_string();
                    data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);

                    let mut noise =
                        Hdf5WaveformSection::new("frequency", noise_frequencies.clone());
                    noise.add_typed_signal(
                        "onoise_spectrum",
                        "voltage",
                        Some(output_unit.into()),
                        onoise.clone(),
                    );
                    if has_input {
                        noise.add_typed_signal(
                            "inoise_spectrum",
                            input_type,
                            Some(input_unit.into()),
                            inoise.clone(),
                        );
                    }
                    data.noise = Some(noise);

                    write_hdf5(path, &data).map_err(|err| map_hdf5_output_error(path, err))
                } else if let (Some(totals), Some(raw_format)) = (totals, raw_format(format)) {
                    crate::commands::publish::artifact(path, |writer| {
                        table.write_to(writer, path, format)?;
                        write_integrated_noise_plot(writer, raw_format, totals, input_quantity)
                            .map_err(|error| CliError::output_error(path, error))
                    })
                    .map_err(|error| crate::cli::map_atomic_output_error(path, error))
                } else {
                    table.write(path, format)
                }
            },
        )?;

        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Noise spectra exported to: {}",
                output.path.display()
            ))?;
        }
    }
    Ok(())
}

fn raw_format(format: OutputFormat) -> Option<rspice_core::io::raw_export::RawFormat> {
    match format {
        OutputFormat::Raw => Some(rspice_core::io::raw_export::RawFormat::Binary),
        OutputFormat::RawAscii => Some(rspice_core::io::raw_export::RawFormat::Ascii),
        OutputFormat::Csv
        | OutputFormat::Tsv
        | OutputFormat::Json
        | OutputFormat::Hdf5
        | OutputFormat::Vcd => None,
    }
}

/// The plot ngspice writes after the noise spectrum: the band-integrated
/// output and input-referred noise in RMS, one point, named as ngspice's
/// rawfile spells them.
fn write_integrated_noise_plot(
    writer: &mut dyn std::io::Write,
    format: rspice_core::io::raw_export::RawFormat,
    (output, input): (f64, Option<f64>),
    input_quantity: rspice_core::analysis::noise::NoiseInputQuantity,
) -> std::io::Result<()> {
    use rspice_core::analysis::noise::NoiseInputQuantity;
    use rspice_core::io::raw_export;
    let input_variable = match input_quantity {
        NoiseInputQuantity::Voltage => ("v(inoise_total)", "voltage"),
        NoiseInputQuantity::Current => ("i(inoise_total)", "current"),
    };
    let variables = [("v(onoise_total)", "voltage"), input_variable];
    let values = [output, input.unwrap_or_default()];
    let layout = raw_export::RawPlotLayout {
        title: INTEGRATED_NOISE_PLOT,
        date: "Generated by RSpice",
        plot_name: INTEGRATED_NOISE_PLOT,
        options: &[],
        complex: false,
        logarithmic: false,
        variables: &variables[..1 + usize::from(input.is_some())],
        points: 1,
    };
    raw_export::write_raw_plot(
        writer,
        &layout,
        format,
        raw_export::write_raw_exponent,
        |_, variable| (values[variable], 0.0),
    )
}

const INTEGRATED_NOISE_PLOT: &str = "Integrated Noise";

/// Print the ranked, band-integrated noise-contributor table.
///
/// Compact (top 10) by default; `verbose` lifts the cap. Rows carry the
/// device, mechanism, integrated output power, and share of the total so
/// the dominant contributor is visible at a glance.
fn print_noise_contribution_summary(
    band: &rspice_core::analysis::IntegratedNoise<&[rspice_core::analysis::NoiseResult]>,
    verbose: bool,
) -> Result<(), CliError> {
    let (summary, rms) = band.contribution_summary_with_total();
    if summary.is_empty() {
        return Ok(());
    }

    const COMPACT_ROW_CAP: usize = 10;
    let cap = if verbose { usize::MAX } else { COMPACT_ROW_CAP };

    crate::console::line(format_args!(
        "  Noise Contributors (band-integrated, ranked):"
    ))?;
    crate::console::line(format_args!(
        "    {:<20} {:<8} {:<9} {:>14} {:>8}",
        "DEVICE", "SOURCE", "TYPE", "POWER (V^2)", "SHARE"
    ))?;
    for contribution in summary.iter().take(cap) {
        // The mechanism tells a device's sources apart: a diode's RS and RSW
        // are both thermal, its ID and IDSW both shot. A Verilog-A source
        // shows its module's label even when that is its type's name.
        let label = contribution.noise_type.label();
        let source = if contribution.mechanism_declared {
            contribution.mechanism.as_str()
        } else {
            "-"
        };
        crate::console::line(format_args!(
            "    {:<20} {:<8} {:<9} {:>14.4e} {:>7.2}%",
            contribution.device_name,
            source,
            label,
            contribution.integrated_power,
            contribution.percentage
        ))?;
    }
    if summary.len() > cap {
        crate::console::line(format_args!(
            "    ... ({} more contributors; rerun with --verbose for all)",
            summary.len() - cap
        ))?;
    }
    crate::console::line(format_args!(
        "  Total integrated output noise: {:.6e} V rms",
        rms
    ))?;
    Ok(())
}

pub(super) fn run_pz(
    ctx: &RunContext<'_>,
    input_node: usize,
    output_node: usize,
    input_is_current: bool,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Pole-Zero analysis: input=node {} ({}), output=node {}",
            input_node,
            if input_is_current {
                "current"
            } else {
                "voltage"
            },
            output_node
        ))?;
    }

    match ctx.engine.run_pz_ports_with_abort(
        ctx.netlist,
        input_node,
        None,
        output_node,
        None,
        input_is_current,
        true,
        true,
        &crate::abort::ProcessAbort,
    ) {
        Ok(result) => {
            report_pz(ctx, &result)?;
            Ok(())
        }
        Err(source) => Err(map_frequency_error(ctx, "Pole-Zero", source)),
    }
}

/// Print the pole/zero summary and export the complete retained transfer.
///
/// Flat output shares the typed-document projection used by conversion, keeping
/// gains and qualification beside the single-point `pole(N)`/`zero(N)` columns.
pub(super) fn report_pz(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::PoleZeroResult,
) -> Result<(), CliError> {
    let poles = result.poles.as_slice();
    let zeros = result.zeros.as_slice();
    if !ctx.quiet {
        crate::console::line(format_args!("✓ Pole-Zero analysis complete"))?;
        crate::console::line(format_args!("  Poles: {}", poles.len()))?;
        crate::console::line(format_args!("  Zeros: {}", zeros.len()))?;

        if ctx.verbose {
            crate::console::line(format_args!("\n  Poles:"))?;
            for (i, pole) in poles.iter().enumerate() {
                let freq = pole.im / (2.0 * std::f64::consts::PI);
                let q = if pole.re.abs() > 1e-15 {
                    -pole.im / (2.0 * pole.re)
                } else {
                    f64::INFINITY
                };
                crate::console::line(format_args!(
                    "    P{}: {:.3e} + j{:.3e}  (f={:.3e} Hz, Q={:.2})",
                    i,
                    pole.re,
                    pole.im,
                    freq.abs(),
                    q
                ))?;
            }
            crate::console::line(format_args!("\n  Zeros:"))?;
            for (i, zero) in zeros.iter().enumerate() {
                crate::console::line(format_args!(
                    "    Z{}: {:.3e} + j{:.3e}",
                    i, zero.re, zero.im
                ))?;
            }
        }
    }

    if let Some(output) = ctx.resolve_output("pz") {
        let analysis_id = output.analysis("pz")?;
        report::publish(
            ctx,
            &output.path,
            analysis_id,
            "pz",
            "Pole-Zero Analysis",
            || rspice_core::execution::AnalysisResultDocument::from_pole_zero(analysis_id, result),
        )?;

        if !ctx.quiet {
            crate::console::line(format_args!(
                "  Poles/zeros exported to: {}",
                output.path.display()
            ))?;
        }
    }

    Ok(())
}

pub(super) fn run_pz_from_command(
    ctx: &RunContext<'_>,
    input_pos: &str,
    input_neg: &str,
    output_pos: &str,
    output_neg: &str,
    transfer_type: rspice_core::netlist::PoleZeroTransferType,
    analysis_type: rspice_core::netlist::PoleZeroAnalysisType,
) -> Result<(), CliError> {
    let resolver = shared::NodeResolver::from_netlist(ctx.engine, ctx.netlist, ctx.args.timeout)?;

    let resolve = |node: &str| {
        resolver
            .resolve_node(node)
            .ok_or_else(|| CliError::SimulationError {
                message: format!("Invalid .PZ node reference '{}'", node),
                analysis: Some("Pole-Zero".to_string()),
            })
    };

    let in_pos = resolve(input_pos)?;
    let in_neg = resolve(input_neg)?;
    let out_pos = resolve(output_pos)?;
    let out_neg = resolve(output_neg)?;

    let input_is_current = matches!(
        transfer_type,
        rspice_core::netlist::PoleZeroTransferType::Current
    );
    let (compute_poles, compute_zeros) = match analysis_type {
        rspice_core::netlist::PoleZeroAnalysisType::PoleZero => (true, true),
        rspice_core::netlist::PoleZeroAnalysisType::PolesOnly => (true, false),
        rspice_core::netlist::PoleZeroAnalysisType::ZerosOnly => (false, true),
    };

    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Pole-Zero analysis from netlist command: in=({},{}) out=({},{}) transfer={:?} mode={:?}",
            in_pos, in_neg, out_pos, out_neg, transfer_type, analysis_type
        ))?;
    }

    match ctx.engine.run_pz_ports_with_abort(
        ctx.netlist,
        in_pos,
        Some(in_neg),
        out_pos,
        Some(out_neg),
        input_is_current,
        compute_poles,
        compute_zeros,
        &crate::abort::ProcessAbort,
    ) {
        Ok(result) => {
            report_pz(ctx, &result)?;
            Ok(())
        }
        Err(source) => Err(map_frequency_error(ctx, "Pole-Zero", source)),
    }
}

pub(super) fn run_sensitivity(
    ctx: &RunContext<'_>,
    output_name: &str,
    param_name: &str,
    param_value: Option<f64>,
) -> Result<(), CliError> {
    let param_value = param_value
        .or_else(|| ctx.netlist.params.get(param_name))
        .ok_or_else(|| CliError::InvalidArgument {
            message: format!("undefined sensitivity parameter '{param_name}'"),
            suggestion: Some("define the parameter in the deck or with -D NAME=VALUE".into()),
        })?;
    let (nominal_deck, _) =
        rspice_core::Engine::create_perturbed_netlist_multi_with_limits_and_abort(
            ctx.netlist,
            &[(param_name.to_string(), param_value)],
            ctx.engine.config().resource_limits,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| map_frequency_error(ctx, "Sensitivity nominal point", error))?;
    let resolver = shared::NodeResolver::from_netlist(ctx.engine, &nominal_deck, ctx.args.timeout)?;
    let output_node =
        resolver
            .resolve_node(output_name)
            .ok_or_else(|| CliError::InvalidArgument {
                message: format!(
                    "unknown node '{output_name}' for --sens-output at the nominal parameter value"
                ),
                suggestion: None,
            })?;
    let nominal = ctx
        .engine
        .run_dc_op_with_abort(&nominal_deck, &crate::abort::ProcessAbort)
        .map_err(|error| map_frequency_error(ctx, "Sensitivity nominal point", error))?;
    let output_value = nominal
        .try_voltage(output_node)
        .ok_or_else(|| CliError::InternalError {
            message: format!("sensitivity nominal point has no voltage for node '{output_name}'"),
        })?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running Sensitivity analysis: ∂V({})/∂{} at {}={:.6e}",
            output_name, param_name, param_name, param_value
        ))?;
    }

    match ctx.engine.run_sensitivity_with_abort(
        &nominal_deck,
        output_node,
        param_name,
        param_value,
        None,
        &crate::abort::ProcessAbort,
    ) {
        Ok(sensitivity) => {
            if !ctx.quiet {
                crate::console::line(format_args!("✓ Sensitivity analysis complete"))?;
                crate::console::line(format_args!(
                    "  ∂V({})/∂{} = {:.6e} V/unit",
                    output_name, param_name, sensitivity
                ))?;

                if ctx.verbose {
                    use rspice_core::analysis::sensitivity::SensitivityValue;
                    match SensitivityValue::normalized(param_value, sensitivity, output_value) {
                        SensitivityValue::Available(value) => crate::console::line(format_args!(
                            "  Normalized: {value:.6e}% change per 1% parameter variation"
                        ))?,
                        SensitivityValue::Unavailable { unavailable } => crate::console::line(
                            format_args!("  Normalized: unavailable ({})", unavailable.as_str()),
                        )?,
                    }
                }
            }

            export_parameter_sensitivity(
                ctx,
                output_value,
                output_name,
                param_name,
                param_value,
                sensitivity,
            )?;
            Ok(())
        }
        Err(source) => Err(map_frequency_error(ctx, "Sensitivity", source)),
    }
}

pub(super) fn run_sensitivity_from_command(
    ctx: &RunContext<'_>,
    command: &rspice_core::netlist::AnalysisCommand,
) -> Result<(), CliError> {
    if !ctx.quiet {
        crate::console::line(format_args!("Running Sensitivity analysis"))?;
    }
    let result = ctx
        .engine
        .run_sensitivity_from_card_with_abort(ctx.netlist, command, &crate::abort::ProcessAbort)
        .map_err(|source| map_frequency_error(ctx, "Sensitivity", source))?;
    finish_sensitivity_result(ctx, &result)
}

pub(super) fn finish_sensitivity_result(
    ctx: &RunContext<'_>,
    result: &rspice_core::engine::SensitivityCardResult,
) -> Result<(), CliError> {
    match result {
        rspice_core::engine::SensitivityCardResult::Ac(result) => {
            let output_label = &result.output;
            let output_unit = result.output_unit.symbol();
            let freqs = &result.frequencies;
            for trace in &result.sensitivities {
                let combined = &trace.magnitude;

                if !ctx.quiet {
                    let first = combined
                        .first()
                        .map(|value| format!("{value:.6e}"))
                        .unwrap_or_else(|| "not retained".to_owned());
                    let last = combined
                        .last()
                        .map(|value| format!("{value:.6e}"))
                        .unwrap_or_else(|| "not retained".to_owned());
                    crate::console::line(format_args!(
                        "  d|{}|/d{}: {} {} per native parameter unit @ {:e} Hz, {} @ {:e} Hz",
                        output_label,
                        trace.vector_name,
                        first,
                        output_unit,
                        freqs.first().copied().unwrap_or(0.0),
                        last,
                        freqs.last().copied().unwrap_or(0.0)
                    ))?;
                }

                if ctx.verbose && !ctx.quiet {
                    let (peak, available) = combined.iter().filter_map(|value| value.value()).fold(
                        (None::<f64>, 0usize),
                        |(peak, count), value| {
                            (
                                Some(peak.map_or(value.abs(), |peak| peak.max(value.abs()))),
                                count + 1,
                            )
                        },
                    );
                    let peak = peak
                        .map(|value| format!("{value:.6e}"))
                        .unwrap_or_else(|| "unavailable".to_owned());
                    crate::console::line(format_args!(
                        "    peak |d|{}|/d{}| = {} {} per native parameter unit ({} of {} points available)",
                        output_label,
                        trace.vector_name,
                        peak,
                        output_unit,
                        available,
                        combined.len()
                    ))?;
                }
            }

            if let Some(resolved) = ctx.resolve_output("sens") {
                let analysis_id = resolved.analysis("sens")?;
                let derivatives = result
                    .sensitivities
                    .iter()
                    .map(|entry| {
                        let samples = entry.absolute.iter().map(|value| (value.re, value.im));
                        (entry.vector_name.as_str(), samples.collect())
                    })
                    .collect::<Vec<_>>();
                report::publish_with_rawfile(
                    ctx,
                    &resolved.path,
                    analysis_id,
                    "sens_ac",
                    "AC Sensitivity",
                    || {
                        rspice_core::execution::AnalysisResultDocument::from_ac_sensitivity(
                            analysis_id,
                            result,
                        )
                    },
                    Some(&|writer, format| {
                        write_sensitivity_plot(
                            writer,
                            format,
                            &result.output_unit,
                            Some(&result.frequencies),
                            &derivatives,
                        )
                    }),
                )?;

                if !ctx.quiet {
                    crate::console::line(format_args!(
                        "  Sensitivities exported to: {}",
                        resolved.path.display()
                    ))?;
                }
            }
        }
        rspice_core::engine::SensitivityCardResult::Dc(result) => {
            let output_label = &result.output;
            let output_unit = result.output_unit.symbol();
            let mut sensitivities = result.sensitivities.iter().collect::<Vec<_>>();
            sensitivities.sort_by(|a, b| {
                b.absolute
                    .abs()
                    .partial_cmp(&a.absolute.abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            });

            if !ctx.quiet {
                crate::console::line(format_args!("✓ Sensitivity analysis complete"))?;
                for sensitivity in &sensitivities {
                    crate::console::line(format_args!(
                        "  ∂{}/∂{} = {:.6e} {} per native parameter unit (normalized: {:.6e})",
                        output_label,
                        sensitivity.vector_name,
                        sensitivity.absolute,
                        output_unit,
                        sensitivity.normalized
                    ))?;
                }
            }

            export_dc_sensitivity_result(ctx, result)?;
        }
    }
    Ok(())
}

/// Write the single derivative the `--sens-*` command-line probe computed.
///
/// The probe differentiates the output with respect to one netlist parameter
/// rather than one device instance parameter, which is what the shared payload
/// declares as a parameter sensitivity: the parameter's own nominal value, the
/// absolute derivative, and the normalized derivative against the operating
/// point used to compute the derivative.
fn export_parameter_sensitivity(
    ctx: &RunContext<'_>,
    output_value: f64,
    output_name: &str,
    param_name: &str,
    param_value: f64,
    absolute: f64,
) -> Result<(), CliError> {
    let output_label = format!("V({output_name})");
    let Some(resolved) = ctx.resolve_output("sens") else {
        return Ok(());
    };

    let analysis_id = resolved.analysis("sens")?;
    report::publish(
        ctx,
        &resolved.path,
        analysis_id,
        "sens",
        "DC Sensitivity",
        || {
            rspice_core::execution::AnalysisResultDocument::from_parameter_sensitivity(
                analysis_id,
                &output_label,
                output_value,
                rspice_core::execution::SignalUnit::Volt,
                param_name,
                param_value,
                absolute,
            )
        },
    )?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  Sensitivities exported to: {}",
            resolved.path.display()
        ))?;
    }
    Ok(())
}

/// Write a complete `.SENS` result.
fn export_dc_sensitivity_result(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::SensitivityResult,
) -> Result<(), CliError> {
    let Some(resolved) = ctx.resolve_output("sens") else {
        return Ok(());
    };

    let analysis_id = resolved.analysis("sens")?;
    let derivatives = result
        .sensitivities
        .iter()
        .map(|entry| (entry.vector_name.as_str(), vec![(entry.absolute, 0.0)]))
        .collect::<Vec<_>>();
    report::publish_with_rawfile(
        ctx,
        &resolved.path,
        analysis_id,
        "sens",
        "DC Sensitivity",
        || rspice_core::execution::AnalysisResultDocument::from_sensitivity(analysis_id, result),
        Some(&|writer, format| {
            write_sensitivity_plot(writer, format, &result.output_unit, None, &derivatives)
        }),
    )?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "  Sensitivities exported to: {}",
            resolved.path.display()
        ))?;
    }
    Ok(())
}
