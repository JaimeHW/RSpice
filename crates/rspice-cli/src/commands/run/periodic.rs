//! Execution of the periodic large-signal family: `.PSS`, `.PAC`, `.PXF`,
//! `.PNOISE`, `.PSTB` and `.ENVELOPE`.
//!
//! `.PSS` is the carrier: it solves a periodic steady state and retains the
//! exact numerical operating point core exposes beside the result. `.PAC`,
//! `.PXF`, `.PNOISE`, `.PSTB` and `.ENVELOPE` linearize, judge or continue a carrier,
//! and the canonical plan — not source proximity guessed here — says which
//! instance each one belongs to. That binding is read off the plan and the retained
//! state is consumed directly, so a deck with two carriers cannot attach a
//! dependent card to the wrong one, and the large-signal problem is solved
//! once per carrier rather than once per dependent card.
//!
//! Every family publishes the shared typed result document under `-f json`
//! and the authored flat projection otherwise, exactly as the other families
//! do.

use rspice_core::execution::{AnalysisInstanceId, AnalysisResultDocument, AnalysisResultKind};
use rspice_core::netlist::{
    EnvelopeCard, HbxfCard, PacCard, PeriodicSweep, PnoiseCard, PspCard, PspCarrier, PssCard,
    PstbCard, PxfCard,
};

use super::RunContext;
use super::advanced::{ensure_not_cancelled, map_advanced_simulation_error};
use super::context::PeriodicArtifact;
use crate::cli::{CliError, OutputFormat};
use crate::commands::export_table::{ColumnData, ExportColumn, ExportTable};
use crate::commands::run_signals::{ComplexSignal, SignalKind};

/// Run one authored `.PSS` card and retain the carrier it converged on.
pub(super) fn run_pss_card(ctx: &RunContext<'_>, card: &PssCard) -> Result<(), CliError> {
    let config = rspice_core::analysis::PssConfig::from(card);
    let max_iterations = config.max_iterations;
    let artifact = ctx.resolve_periodic_analysis("pss")?;
    super::advanced::announce_pss(ctx, &config)?;
    // The operating-point entry point is what retains the shooting state a
    // dependent `.PAC`/`.PNOISE` consumes; the plain PSS entry point returns
    // the result only and would force a second large-signal solve per card.
    let operating_point = ctx
        .engine
        .run_pss_operating_point_with_abort(ctx.netlist, config, &crate::abort::ProcessAbort)
        .map_err(|error| map_advanced_simulation_error(ctx, "PSS", error))?;
    ensure_not_cancelled(ctx)?;
    let analysis = operating_point.analysis();
    super::advanced::report_pss(
        ctx,
        analysis.iterations,
        max_iterations,
        analysis.period,
        &analysis.result,
    )?;
    if let Some(path) = &artifact.path {
        super::advanced::export_pss(ctx, artifact.analysis, path, &analysis.result)?;
    }
    ctx.retain_pss(artifact.analysis, operating_point);
    Ok(())
}

/// Run one authored `.PAC` card against the carrier the plan bound it to.
pub(super) fn run_pac_card(ctx: &RunContext<'_>, card: &PacCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("pac")?;
    preflight_periodic_sweep(ctx, &card.sweep, "PAC")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "PAC")?;
    let config = rspice_core::analysis::PacConfig::from(card);
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running PAC analysis around {upstream}: {} points, sidebands {}..={}",
            card.sweep.points, card.sideband_min, card.sideband_max
        ))?;
    }

    let result = {
        let periodic = ctx.periodic();
        if let Some(operating_point) = periodic.pss(upstream) {
            ctx.engine.run_pac_from_pss_with_abort(
                ctx.netlist,
                config,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else if let Some((operating_point, _)) = periodic.hb(upstream) {
            ctx.engine.run_pac_from_hb_with_abort(
                ctx.netlist,
                config,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else {
            return Err(missing_carrier(".PAC", artifact.analysis, upstream));
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, "PAC", error))?;
    ensure_not_cancelled(ctx)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ PAC complete: {} frequencies, sidebands {} to {}",
            result.result.frequencies.len(),
            card.sideband_min,
            card.sideband_max
        ))?;
    }
    let Some(path) = &artifact.path else {
        return Ok(());
    };
    export_pac(ctx, &artifact, path, upstream, &result.result)
}

/// Run one authored `.PXF` card against the carrier the plan bound it to.
pub(super) fn run_pxf_card(ctx: &RunContext<'_>, card: &PxfCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("pxf")?;
    preflight_periodic_sweep(ctx, &card.sweep, "PXF")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "PXF")?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running PXF analysis around {upstream}: {} points, sideband {} -> {} on {}",
            card.sweep.points, card.input_sideband, card.output_sideband, card.output_node
        ))?;
    }

    let result = {
        let periodic = ctx.periodic();
        if let Some(operating_point) = periodic.pss(upstream) {
            ctx.engine.run_pxf_card_from_pss_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else if let Some((operating_point, _)) = periodic.hb(upstream) {
            ctx.engine.run_pxf_card_from_hb_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else {
            return Err(missing_carrier(".PXF", artifact.analysis, upstream));
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, "PXF", error))?;
    ensure_not_cancelled(ctx)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ PXF complete: {} transfer points from sideband {} to sideband {}",
            result.points.len(),
            result.input_sideband,
            result.output_sideband
        ))?;
    }
    let Some(path) = &artifact.path else {
        return Ok(());
    };
    export_pxf(ctx, &artifact, path, upstream, card, &result)
}

/// Run one authored every-source `.PXF` card against the carrier the plan
/// bound it to.
pub(super) fn run_hbxf_card(ctx: &RunContext<'_>, card: &HbxfCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("hbxf")?;
    preflight_periodic_sweep(ctx, &card.sweep, "PXF")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "PXF")?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running every-source PXF analysis around {upstream}: {} points",
            card.sweep.points
        ))?;
    }
    let result = {
        let periodic = ctx.periodic();
        if let Some(operating_point) = periodic.pss(upstream) {
            ctx.engine.run_hbxf_card_from_pss_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else if let Some((operating_point, _)) = periodic.hb(upstream) {
            ctx.engine.run_hbxf_card_from_hb_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else {
            return Err(missing_carrier(".PXF", artifact.analysis, upstream));
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, "PXF", error))?;
    ensure_not_cancelled(ctx)?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ PXF complete: {} sources at {} input sidebands into {}",
            result.sources.len(),
            result.sidebands.len(),
            result.output.label()
        ))?;
    }
    if artifact.path.is_none() {
        return Ok(());
    }
    super::quasi_periodic::publish(
        ctx,
        &artifact,
        AnalysisResultDocument::from_hbxf(
            artifact.analysis,
            upstream,
            &result,
            &ctx.engine.config().resource_limits,
        ),
    )
}

/// Run one authored `.PSP` or `.HBSP` card against the carrier the plan
/// bound it to: a `.PSP` around a `.PSS`, an `.HBSP` around an `.HB`.
pub(super) fn run_psp_card(ctx: &RunContext<'_>, card: &PspCard) -> Result<(), CliError> {
    let (tag, directive) = match card.carrier {
        PspCarrier::Shooting => ("psp", "PSP"),
        PspCarrier::HarmonicBalance => ("hbsp", "HBSP"),
    };
    let artifact = ctx.resolve_periodic_analysis(tag)?;
    let upstream = ctx.planned_upstream(artifact.analysis, directive)?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running {directive} analysis around {upstream}: {} points",
            card.sweep.points
        ))?;
    }
    let result = {
        let periodic = ctx.periodic();
        match card.carrier {
            PspCarrier::Shooting => {
                let Some(operating_point) = periodic.pss(upstream) else {
                    return Err(missing_carrier(".PSP", artifact.analysis, upstream));
                };
                ctx.engine.run_psp_card_from_pss_with_abort(
                    ctx.netlist,
                    card,
                    operating_point,
                    &crate::abort::ProcessAbort,
                )
            }
            PspCarrier::HarmonicBalance => {
                let Some((operating_point, _)) = periodic.hb(upstream) else {
                    return Err(missing_carrier(".HBSP", artifact.analysis, upstream));
                };
                ctx.engine.run_hbsp_card_from_hb_with_abort(
                    ctx.netlist,
                    card,
                    operating_point,
                    &crate::abort::ProcessAbort,
                )
            }
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, directive, error))?;
    ensure_not_cancelled(ctx)?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ {directive} complete: {} ports at sidebands {} to {}",
            result.ports.len(),
            result.sideband_min,
            result.sideband_max
        ))?;
    }
    if artifact.path.is_none() {
        return Ok(());
    }
    let build = match card.carrier {
        PspCarrier::Shooting => AnalysisResultDocument::from_psp,
        PspCarrier::HarmonicBalance => AnalysisResultDocument::from_hbsp,
    };
    super::quasi_periodic::publish(
        ctx,
        &artifact,
        build(
            artifact.analysis,
            upstream,
            &result,
            &ctx.engine.config().resource_limits,
            &crate::abort::ProcessAbort,
        ),
    )
}

/// Run one authored `.PSTB` card against the shooting carrier the plan bound
/// it to.
///
/// There is no harmonic-balance branch here, and none is missing: a `.PSTB`
/// reads a monodromy matrix, only a shooting `.PSS` retains one, and the plan
/// refuses the card outright when no `.PSS` precedes it.
pub(super) fn run_pstb_card(ctx: &RunContext<'_>, card: &PstbCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("pstb")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "PSTB")?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running PSTB analysis around {upstream}: loop probe {}",
            card.probe_instance
        ))?;
    }

    let result = {
        let periodic = ctx.periodic();
        if let Some(operating_point) = periodic.pss(upstream) {
            ctx.engine.run_pstb_card_from_pss_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else {
            return Err(missing_carrier(".PSTB", artifact.analysis, upstream));
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, "PSTB", error))?;
    ensure_not_cancelled(ctx)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ PSTB complete: {} Floquet modes at {}, {} unstable",
            result.result.multipliers.len(),
            result.probe_instance,
            result.result.num_unstable
        ))?;
    }
    let Some(path) = &artifact.path else {
        return Ok(());
    };
    export_pstb(ctx, &artifact, path, upstream, card, &result)
}

/// Run one authored `.PNOISE` card against the carrier the plan bound it to.
pub(super) fn run_pnoise_card(ctx: &RunContext<'_>, card: &PnoiseCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("pnoise")?;
    preflight_periodic_sweep(ctx, &card.sweep, "PNoise")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "PNoise")?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running PNOISE analysis around {upstream}: {} offsets on {}",
            card.sweep.points, card.output_node
        ))?;
    }

    let result = {
        let periodic = ctx.periodic();
        if let Some(operating_point) = periodic.pss(upstream) {
            ctx.engine.run_pnoise_card_from_pss_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else if let Some((operating_point, _)) = periodic.hb(upstream) {
            ctx.engine.run_pnoise_card_from_hb_with_abort(
                ctx.netlist,
                card,
                operating_point,
                &crate::abort::ProcessAbort,
            )
        } else {
            return Err(missing_carrier(".PNOISE", artifact.analysis, upstream));
        }
    }
    .map_err(|error| map_advanced_simulation_error(ctx, "PNoise", error))?;
    ensure_not_cancelled(ctx)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ PNOISE complete: {} offsets on {}",
            result.offset_frequencies().len(),
            result.output()
        ))?;
    }
    let Some(path) = &artifact.path else {
        return Ok(());
    };
    export_pnoise(ctx, &artifact, path, upstream, &result)
}

/// Run one authored `.ENVELOPE` card, continuing the carrier the plan bound
/// it to.
///
/// Envelope following continues an exact harmonic-balance carrier, so the
/// configuration retained beside that carrier's operating point is what the
/// continuation uses. A shooting `.PSS` carrier is refused rather than
/// converted into one.
pub(super) fn run_envelope_card(ctx: &RunContext<'_>, card: &EnvelopeCard) -> Result<(), CliError> {
    let artifact = ctx.resolve_periodic_analysis("env")?;
    let upstream = ctx.planned_upstream(artifact.analysis, "Envelope")?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "Running ENVELOPE continuation of {upstream}: {:.3e} s slow time",
            card.duration
        ))?;
    }

    let config = {
        let periodic = ctx.periodic();
        let Some((_, config)) = periodic.hb(upstream) else {
            return Err(CliError::simulation_error_in(
                format!(
                    ".ENVELOPE continues a harmonic-balance carrier; the canonical plan bound {} to {upstream}, which retained no harmonic-balance operating point",
                    artifact.analysis
                ),
                "Envelope",
            ));
        };
        config.clone()
    };
    let result = ctx
        .engine
        .run_envelope_with_abort(
            ctx.netlist,
            config,
            &card.frozen_sources,
            card.duration,
            card.max_step,
            &crate::abort::ProcessAbort,
        )
        .map_err(|error| map_advanced_simulation_error(ctx, "Envelope", error))?;
    ensure_not_cancelled(ctx)?;

    if !ctx.quiet {
        crate::console::line(format_args!(
            "✓ ENVELOPE complete: {} slow-time points",
            result.continued_transient().time.len()
        ))?;
    }
    let Some(path) = &artifact.path else {
        return Ok(());
    };
    export_envelope(ctx, &artifact, path, upstream, &result)
}

//=============================================================================
// Publication
//=============================================================================

/// Publish one periodic AC sweep: one complex column per node and branch, per
/// sideband, over the offset-frequency axis.
fn export_pac(
    ctx: &RunContext<'_>,
    artifact: &PeriodicArtifact,
    path: &std::path::Path,
    upstream: AnalysisInstanceId,
    result: &rspice_core::analysis::PacResult,
) -> Result<(), CliError> {
    let analysis_id = artifact.analysis;
    let sidebands = pac_projected_sidebands(ctx, result)?;
    let table = pac_export_table(
        &result.frequencies,
        result.fundamental_frequency,
        result
            .relative_harmonic
            .is_some()
            .then(|| result.sweep_values()),
        &sidebands,
    );
    let responses = sidebands.iter().flat_map(|entry| {
        entry.signals.iter().map(|signal| {
            let descriptor = crate::commands::run_signals::complex_descriptor(signal)?;
            rspice_core::execution::SignalDescriptor::new(
                format!("{}:sb{}", descriptor.canonical_name(), entry.sideband),
                format!("{}:sb{}", descriptor.display_name(), entry.sideband),
                descriptor.kind(),
                descriptor.unit().clone(),
                descriptor.value_type(),
                descriptor.shape(),
                descriptor.owner().clone(),
            )
        })
    });
    let frequencies = table
        .columns
        .iter()
        .filter(|column| column.var_type == "frequency")
        .map(|column| {
            use rspice_core::execution::{
                SignalDescriptor, SignalKind, SignalOwner, SignalShape, SignalUnit, SignalValueType,
            };
            SignalDescriptor::new(
                &column.name,
                &column.name,
                SignalKind::Scalar,
                SignalUnit::Hertz,
                SignalValueType::Real,
                SignalShape::Scalar,
                SignalOwner::Analysis,
            )
        });
    let schema = super::document::distinct_schema(responses.chain(frequencies))?;

    super::document::publish_table_result(ctx, path, analysis_id, schema, &table, || {
        AnalysisResultDocument::from_pac(analysis_id, result)
            .map(|builder| builder.parent_analysis(upstream))
    })?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  PAC sidebands exported to: {}",
            path.display()
        ))?;
    }
    Ok(())
}

/// One sideband's projected response columns.
struct PacSideband {
    sideband: i32,
    absolute_frequencies: Vec<f64>,
    signals: Vec<ComplexSignal>,
}

/// Each sideband's node and branch responses, run through the deck's authored
/// output contract.
///
/// The projection is applied per sideband against the plain `V(node)`/`I(dev)`
/// spellings, because that is what a `.PRINT`/`.SAVE` card names; the sideband
/// index decorates the exported column afterwards. Composing it into the name
/// first would make every authored probe unresolvable, and leaving it off
/// entirely would publish columns that differ only in a number the artifact no
/// longer records. `.DISTO` composes its product label the same way.
fn pac_projected_sidebands(
    ctx: &RunContext<'_>,
    result: &rspice_core::analysis::PacResult,
) -> Result<Vec<PacSideband>, CliError> {
    let point_count = result.frequencies.len();
    let mut sidebands = Vec::with_capacity(result.sideband_indices().len());
    for sideband in result.sideband_indices() {
        if sideband == 0 && !result.include_dc {
            continue;
        }
        let mut absolute_frequencies = Vec::with_capacity(point_count);
        let mut node_columns = vec![(Vec::new(), Vec::new()); result.node_names.len()];
        let mut branch_columns = vec![(Vec::new(), Vec::new()); result.branch_names.len()];
        for index in 0..point_count {
            let data = result.get_sideband_data(index, sideband).ok_or_else(|| {
                CliError::simulation_error_in(
                    format!("PAC sideband {sideband} is missing at frequency index {index}"),
                    "PAC",
                )
            })?;
            if data.node_voltages.len() != result.node_names.len()
                || data.branch_currents.len() != result.branch_names.len()
            {
                return Err(CliError::simulation_error_in(
                    "a PAC sideband record disagrees with the result schema".to_string(),
                    "PAC",
                ));
            }
            absolute_frequencies.push(data.absolute_frequency);
            // The coupled solve retains unit-drive spectra. Scale before
            // authored output expressions see physical voltages and currents.
            for (column, value) in node_columns.iter_mut().zip(&data.node_voltages) {
                let value = value * result.pac_magnitude;
                column.0.push(value.re);
                column.1.push(value.im);
            }
            for (column, value) in branch_columns.iter_mut().zip(&data.branch_currents) {
                let value = value * result.pac_magnitude;
                column.0.push(value.re);
                column.1.push(value.im);
            }
        }

        let mut signals = Vec::with_capacity(node_columns.len() + branch_columns.len());
        for (name, (real, imag)) in result.node_names.iter().zip(node_columns) {
            signals.push(ComplexSignal {
                display_name: format!("V({name})"),
                raw_name: name.clone(),
                kind: SignalKind::Voltage,
                real,
                imag,
                real_only: false,
            });
        }
        for (name, (real, imag)) in result.branch_names.iter().zip(branch_columns) {
            signals.push(ComplexSignal {
                display_name: format!("I({name})"),
                raw_name: name.clone(),
                kind: SignalKind::Current,
                real,
                imag,
                real_only: false,
            });
        }
        let signals = crate::commands::run_signals::complex_export_signals(
            ctx.netlist,
            AnalysisResultKind::Pac,
            "PAC",
            &result.frequencies,
            &signals,
            &crate::abort::ProcessAbort,
        )
        .map_err(|source| CliError::CoreSimulationError {
            source,
            analysis: Some(format!("PAC sideband {sideband} output projection")),
        })?;
        sidebands.push(PacSideband {
            sideband,
            absolute_frequencies,
            signals,
        });
    }
    Ok(sidebands)
}

/// The flat PAC table: the offset-frequency scale and one complex column per
/// projected signal per sideband, named `<signal>:sb<index>`. A relative
/// sweep adds its own swept values as `relative_frequency`.
fn pac_export_table(
    frequencies: &[f64],
    fundamental: f64,
    relative: Option<&[f64]>,
    sidebands: &[PacSideband],
) -> ExportTable {
    let mut columns = sidebands
        .iter()
        .flat_map(|entry| {
            entry.signals.iter().map(|signal| ExportColumn {
                unit: signal.unit_symbol(),
                name: format!("{}:sb{}", signal.display_name, entry.sideband),
                var_type: signal.raw_variable_type().to_string(),
                data: signal.column_data(),
            })
        })
        .collect::<Vec<_>>();
    // The offset alone cannot locate a nonzero sideband in physical frequency.
    columns.push(ExportColumn {
        unit: Some("Hz".into()),
        name: "fundamental_frequency".into(),
        var_type: "frequency".into(),
        data: ColumnData::Real(vec![fundamental; frequencies.len()]),
    });
    if let Some(relative) = relative {
        columns.push(ExportColumn {
            unit: Some("Hz".into()),
            name: "relative_frequency".into(),
            var_type: "frequency".into(),
            data: ColumnData::Real(relative.to_vec()),
        });
    }
    columns.extend(sidebands.iter().map(|entry| ExportColumn {
        unit: Some("Hz".into()),
        name: format!("frequency(sb{})", entry.sideband),
        var_type: "frequency".into(),
        data: ColumnData::Real(entry.absolute_frequencies.clone()),
    }));
    ExportTable {
        scale_unit: Some("Hz".into()),
        analysis: "pac".to_string(),
        plot_name: "Periodic AC".to_string(),
        scale_name: "offset_frequency".to_string(),
        scale_type: "frequency".to_string(),
        logarithmic: false,
        scale: frequencies.to_vec(),
        columns,
    }
}

/// Publish one periodic transfer function over its offset-frequency axis.
///
/// Publish the complex transfer, its carrier, and the absolute frequency the
/// converted response appears at. Retaining the carrier also identifies the
/// physical input frequency from the offset and input sideband. Each frequency
/// is a real column in a complex table, so it carries a zero imaginary part in
/// the rawfile and HDF5 renderings exactly as a rawfile's own scale does.
fn export_pxf(
    ctx: &RunContext<'_>,
    artifact: &PeriodicArtifact,
    path: &std::path::Path,
    upstream: AnalysisInstanceId,
    card: &PxfCard,
    result: &rspice_core::analysis::pxf::PxfResult,
) -> Result<(), CliError> {
    use rspice_core::execution::{
        SignalDescriptor, SignalKind, SignalOwner, SignalShape, SignalUnit, SignalValueType,
    };

    let analysis_id = artifact.analysis;
    let offsets = result
        .points
        .iter()
        .map(|point| point.freq_in)
        .collect::<Vec<_>>();
    let transfer_name = format!(
        "H(sb{}->sb{})",
        result.input_sideband, result.output_sideband
    );
    let table = ExportTable {
        scale_unit: None,
        analysis: "pxf".to_string(),
        plot_name: "Periodic Transfer Function".to_string(),
        scale_name: "offset_frequency".to_string(),
        scale_type: "frequency".to_string(),
        logarithmic: false,
        scale: offsets.clone(),
        columns: vec![
            ExportColumn {
                unit: None,
                name: transfer_name.clone(),
                var_type: "voltage".to_string(),
                data: ColumnData::Complex {
                    real: result
                        .points
                        .iter()
                        .map(|point| point.transfer.re)
                        .collect(),
                    imag: result
                        .points
                        .iter()
                        .map(|point| point.transfer.im)
                        .collect(),
                },
            },
            ExportColumn {
                unit: None,
                name: "output_frequency".to_string(),
                var_type: "frequency".to_string(),
                data: ColumnData::Real(result.points.iter().map(|point| point.freq_out).collect()),
            },
            ExportColumn {
                unit: Some("Hz".to_string()),
                name: "fundamental_frequency".to_string(),
                var_type: "frequency".to_string(),
                data: ColumnData::Real(vec![result.fundamental_freq; offsets.len()]),
            },
        ],
    };
    let schema = super::document::distinct_schema([
        rspice_core::execution::signal_descriptor(
            &transfer_name,
            &transfer_name,
            rspice_core::execution::SignalKind::Scalar,
            rspice_core::execution::SignalValueType::Complex,
        ),
        rspice_core::execution::signal_descriptor(
            "output_frequency",
            "output_frequency",
            rspice_core::execution::SignalKind::Scalar,
            rspice_core::execution::SignalValueType::Real,
        ),
        SignalDescriptor::new(
            "fundamental_frequency",
            "fundamental_frequency",
            SignalKind::Scalar,
            SignalUnit::Hertz,
            SignalValueType::Real,
            SignalShape::Vector,
            SignalOwner::Analysis,
        ),
    ])?;

    super::document::publish_analysis_result(
        ctx,
        path,
        analysis_id,
        schema,
        || {
            AnalysisResultDocument::from_pxf(analysis_id, card, result)
                .map(|builder| builder.parent_analysis(upstream))
        },
        |path, format| {
            if matches!(format, OutputFormat::Hdf5) {
                let mut data = crate::hdf5::Hdf5SimulationData::new();
                data.title = "Periodic Transfer Function".to_string();
                data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                let mut section = crate::hdf5::Hdf5AcSection::new(offsets.clone());
                for column in &table.columns {
                    let (real, imag, unit) = match &column.data {
                        ColumnData::Complex { real, imag } => (
                            real.clone(),
                            imag.clone(),
                            // Volts out per unit of the drive's own unit, which
                            // the artifact does not record; see `from_pxf`.
                            rspice_core::execution::SignalUnit::Unspecified,
                        ),
                        ColumnData::NullableReal(_) | ColumnData::NullableComplex(_) => {
                            return Err(CliError::InvalidArgument {
                                message: "PXF transfer samples must be defined".into(),
                                suggestion: None,
                            });
                        }
                        ColumnData::Real(values) => (
                            values.clone(),
                            vec![0.0; values.len()],
                            rspice_core::execution::SignalUnit::Hertz,
                        ),
                    };
                    section.add_signal(column.name.clone(), Some(unit.symbol()), real, imag);
                }
                data.ac = Some(section);
                crate::hdf5::write_hdf5(path, &data)
                    .map_err(|error| super::shared::map_hdf5_output_error(path, error))
            } else {
                table.write(path, format)
            }
        },
    )?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  PXF transfer exported to: {}",
            path.display()
        ))?;
    }
    Ok(())
}

/// Publish one Floquet spectrum over its mode-index axis.
///
/// Six real columns, one per curve the spectrum has: the multiplier's
/// magnitude and phase, the margin it implies, the damping and natural
/// frequency of the exponent behind it, and the loop probe's share of its mode
/// shape. The complete spectrum is published.
///
/// RAW and HDF5 keep the independent coordinate as a mode index.
fn export_pstb(
    ctx: &RunContext<'_>,
    artifact: &PeriodicArtifact,
    path: &std::path::Path,
    upstream: AnalysisInstanceId,
    card: &PstbCard,
    stability: &rspice_core::engine::PeriodicStabilityResult,
) -> Result<(), CliError> {
    let analysis_id = artifact.analysis;
    let modes = &stability.result.multipliers;
    let column = |name: &str, values: Vec<f64>| ExportColumn {
        unit: None,
        name: name.to_string(),
        var_type: "stability".to_string(),
        data: ColumnData::Real(values),
    };
    let table = ExportTable {
        scale_unit: None,
        analysis: "pstb".to_string(),
        plot_name: "Floquet Stability".to_string(),
        scale_name: "mode".to_string(),
        scale_type: "index".to_string(),
        logarithmic: false,
        scale: (1..=modes.len()).map(|index| index as f64).collect(),
        columns: vec![
            column(
                "multiplier_magnitude",
                modes.iter().map(|mode| mode.magnitude()).collect(),
            ),
            column(
                "multiplier_phase_deg",
                modes.iter().map(|mode| mode.phase_degrees()).collect(),
            ),
            column(
                "stability_margin_db",
                modes
                    .iter()
                    .map(|mode| mode.stability_margin_db())
                    .collect(),
            ),
            column(
                "mode_damping",
                modes.iter().map(|mode| mode.damping()).collect(),
            ),
            column(
                "mode_frequency_hz",
                modes.iter().map(|mode| mode.natural_frequency()).collect(),
            ),
            column(
                "probe_mode_participation",
                stability.probe_participation.clone(),
            ),
        ],
    };
    let schema = super::document::distinct_schema(table.columns.iter().map(|column| {
        rspice_core::execution::signal_descriptor(
            &column.name,
            &column.name,
            rspice_core::execution::SignalKind::Scalar,
            rspice_core::execution::SignalValueType::Real,
        )
    }))?;

    super::document::publish_table_result(ctx, path, analysis_id, schema, &table, || {
        AnalysisResultDocument::from_pstb(analysis_id, card, stability)
            .map(|builder| builder.parent_analysis(upstream))
    })?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  PSTB spectrum exported to: {}",
            path.display()
        ))?;
    }
    Ok(())
}

/// Publish one periodic-noise sweep over its offset-frequency axis.
fn export_pnoise(
    ctx: &RunContext<'_>,
    artifact: &PeriodicArtifact,
    path: &std::path::Path,
    upstream: AnalysisInstanceId,
    result: &rspice_core::engine::PeriodicNoiseResult,
) -> Result<(), CliError> {
    let analysis_id = artifact.analysis;
    let offsets = result.offset_frequencies();
    let table = ExportTable {
        scale_unit: None,
        analysis: "pnoise".to_string(),
        plot_name: "Periodic Noise".to_string(),
        scale_name: "offset_frequency".to_string(),
        scale_type: "frequency".to_string(),
        logarithmic: false,
        scale: offsets.clone(),
        columns: pnoise_columns(result),
    };
    let schema = super::document::distinct_schema(table.columns.iter().map(|column| {
        rspice_core::execution::signal_descriptor(
            &column.name,
            &column.name,
            rspice_core::execution::SignalKind::Scalar,
            rspice_core::execution::SignalValueType::Real,
        )
    }))?;

    super::document::publish_analysis_result(
        ctx,
        path,
        analysis_id,
        schema,
        || {
            AnalysisResultDocument::from_pnoise(analysis_id, result)
                .map(|builder| builder.parent_analysis(upstream))
        },
        |path, format| {
            if matches!(format, OutputFormat::Hdf5) {
                let mut data = crate::hdf5::Hdf5SimulationData::new();
                data.title = "Periodic Noise".to_string();
                data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                let mut section =
                    crate::hdf5::Hdf5WaveformSection::new("offset_frequency", offsets.clone());
                for column in &table.columns {
                    let ColumnData::Real(values) = &column.data else {
                        return Err(CliError::InternalError {
                            message: "periodic noise published a complex density column"
                                .to_string(),
                        });
                    };
                    section.add_signal(column.name.clone(), values.clone());
                }
                data.noise = Some(section);
                crate::hdf5::write_hdf5(path, &data)
                    .map_err(|error| super::shared::map_hdf5_output_error(path, error))
            } else {
                table.write(path, format)
            }
        },
    )?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  PNOISE spectrum exported to: {}",
            path.display()
        ))?;
    }
    Ok(())
}

/// One spectral phase-noise column the standalone analyzer may or may not
/// have decomposed: its published name and how to read it off a point.
type OptionalPhaseNoiseColumn = (
    &'static str,
    fn(&rspice_core::analysis::pnoise::PhaseNoisePoint) -> Option<f64>,
);

/// The real density columns of one periodic-noise result.
///
/// The three forms measure different physical quantities — an absolute output
/// PSD, a carrier-relative phase-noise density beside the output PSD it puts
/// on the probe, and the standalone analyzer's spectral decomposition — so
/// each publishes the columns it actually has rather than a common shape
/// padded with invented values.
fn pnoise_columns(result: &rspice_core::engine::PeriodicNoiseResult) -> Vec<ExportColumn> {
    use rspice_core::engine::PeriodicNoiseResult;

    let real = |name: &str, values: Vec<f64>| ExportColumn {
        unit: None,
        name: name.to_string(),
        var_type: "noise".to_string(),
        data: ColumnData::Real(values),
    };
    match result {
        PeriodicNoiseResult::Driven { result, .. } => {
            let mut columns = vec![real("output_noise", result.output_noise.clone())];
            if let Some(input_noise) = &result.input_noise {
                columns.push(real("input_referred_noise", input_noise.clone()));
            }
            for (label, density) in &result.contributors {
                columns.push(real(
                    &format!("contribution:{}", label.to_ascii_lowercase()),
                    density.clone(),
                ));
            }
            columns
        }
        PeriodicNoiseResult::Oscillator { result, .. } => {
            vec![
                real("phase_noise", result.phase_noise_dbc.clone()),
                real("output_noise", result.output_noise.clone()),
            ]
        }
        PeriodicNoiseResult::Spectral(result) => {
            let mut columns = vec![real(
                "phase_noise",
                result
                    .spectral_points
                    .iter()
                    .map(|point| point.pn_dbc_hz)
                    .collect(),
            )];
            let optional: [OptionalPhaseNoiseColumn; 3] = [
                ("am_noise", |point| point.am_noise),
                ("upper_sideband_noise", |point| point.upper_sideband),
                ("lower_sideband_noise", |point| point.lower_sideband),
            ];
            for (name, extract) in optional {
                let column = result
                    .spectral_points
                    .iter()
                    .map(extract)
                    .collect::<Vec<_>>();
                // A column no point carries is absent from the artifact, not
                // published as a row of zeros. The typed document is where a
                // partially populated column keeps its per-sample absence.
                if let Some(values) = column.iter().copied().collect::<Option<Vec<_>>>() {
                    columns.push(real(name, values));
                }
            }
            columns
        }
    }
}

/// Publish one envelope-following run: the continued slow-time trajectory,
/// the same table shape as a transient export.
fn export_envelope(
    ctx: &RunContext<'_>,
    artifact: &PeriodicArtifact,
    path: &std::path::Path,
    upstream: AnalysisInstanceId,
    result: &rspice_core::engine::EnvelopeResult,
) -> Result<(), CliError> {
    let analysis_id = artifact.analysis;
    let transient = result.continued_transient();
    let times = transient.time.clone();
    let signals = crate::commands::run_signals::transient_export_signals(
        ctx.netlist,
        transient,
        ctx.engine.config().resource_limits,
        &crate::abort::ProcessAbort,
    )
    .map_err(|source| CliError::CoreSimulationError {
        source,
        analysis: Some("Envelope output projection".to_string()),
    })?;

    super::document::publish_analysis_result(
        ctx,
        path,
        analysis_id,
        super::document::scalar_schema(&signals)?,
        || {
            AnalysisResultDocument::from_envelope(analysis_id, result)
                .map(|builder| builder.parent_analysis(upstream))
        },
        |path, format| {
            if matches!(format, OutputFormat::Hdf5) {
                let mut data = crate::hdf5::Hdf5SimulationData::new();
                data.title = "Envelope Following".to_string();
                data.identity = Some(super::document::hdf5_identity(ctx, analysis_id)?);
                let mut section = crate::hdf5::Hdf5WaveformSection::new("time", times.clone());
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
                    .map_err(|error| super::shared::map_hdf5_output_error(path, error))
            } else {
                crate::commands::export_table::scalar_table(
                    "envelope",
                    "Envelope Following",
                    "time",
                    "time",
                    times.clone(),
                    &signals,
                )
                .write(path, format)
            }
        },
    )?;
    if !ctx.quiet {
        crate::console::line(format_args!(
            "  Envelope trajectory exported to: {}",
            path.display()
        ))?;
    }
    Ok(())
}

//=============================================================================
// Shared refusals
//=============================================================================

/// Reject a sweep whose requested grid cannot fit the retained-value budget
/// (at least one value a point) before the solver allocates anything.
fn preflight_periodic_sweep(
    ctx: &RunContext<'_>,
    sweep: &PeriodicSweep,
    analysis: &str,
) -> Result<(), CliError> {
    let limit = ctx.engine.config().resource_limits.max_result_values;
    if sweep.points > limit {
        return Err(CliError::CoreSimulationError {
            source: rspice_core::SimulationError::ResourceLimit(rspice_core::ResourceLimitError {
                resource: rspice_core::ResourceKind::ResultValues,
                requested: sweep.points,
                limit,
            }),
            analysis: Some(analysis.to_string()),
        });
    }
    Ok(())
}

/// The plan named a carrier this run never retained.
pub(super) fn missing_carrier(
    card: &str,
    analysis: AnalysisInstanceId,
    upstream: AnalysisInstanceId,
) -> CliError {
    CliError::simulation_error_in(
        format!(
            "the canonical plan bound {analysis} to {upstream}, which retained no periodic operating point for {card} to linearize around"
        ),
        card.trim_start_matches('.'),
    )
}
