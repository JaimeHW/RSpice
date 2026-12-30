//! PVT family assembly and terminal reduction over exact retained evidence.

use std::collections::HashMap;

use rspice_core::{NoAbort, Value};
use rspice_results::analysis_payload::AnalysisResultPayload;
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::operating_point::OperatingPointValue;
use rspice_results::waveform::RetainedWaveform;

use super::CornerBaseMode;
use super::mapping::{SweptSeries, series_over_points};
use crate::results::{SampledWaveform, SimulationResult};

/// What a temperature family names its axis. The deck-driven parametric runner
/// spells the same target for a `.STEP TEMP`, so a plot cannot tell a
/// temperature step apart by where it came from.
const TEMPERATURE_TARGET: &str = "TEMP";

/// The temperature family a set of solved points adds up to, against the
/// temperatures themselves. `failed_points` names the declared temperatures
/// that are missing from it.
pub fn temperature_family_of_points(
    failed_points: Vec<String>,
    converged: &[(Value, Vec<OperatingPointValue>)],
) -> Result<SimulationResult, String> {
    if converged.is_empty() {
        return Err("Parametric analysis produced no converged sweep points".to_owned());
    }
    let (sweep_values, series) = series_over_points(converged, "temperature", &NoAbort)
        .map_err(|error| error.to_string())?;

    Ok(SimulationResult::Parametric {
        target: TEMPERATURE_TARGET.to_owned(),
        waveforms: waveforms_over(&sweep_values, series),
        sweep_values,
        failed_points,
        // Deliberately none. Every point of this family is its own retained
        // `AnalysisResult` carrying its own `.MEAS` evaluation and its own PVT
        // attribution, so a limit is already answered over all of them by the
        // ordinary worst-of join. Restating those measurements on the reduction
        // would enter each point into the same verdict twice and report a
        // yield over double the trials the run performed.
        member_measurements: Vec::new(),
    })
}

/// The traces of a family over the values its points stand at.
pub fn waveforms_over(
    sweep_values: &[Value],
    series: Vec<SweptSeries>,
) -> HashMap<String, SampledWaveform> {
    series
        .into_iter()
        .map(|series| {
            let waveform = SampledWaveform::new_time_domain_in_unit(
                series.name.clone(),
                sweep_values.to_vec(),
                series.values,
                series.unit,
            );
            (series.name, waveform)
        })
        .collect()
}

/// What one point contributes to its family: the value of each quantity,
/// sorted by the name of its trace so every point agrees on an order.
///
/// An operating point gives its node values and its currents, each in its
/// own unit. Every other base analysis gives its nodes' terminal values: the
/// last swept point, the last transient sample, or the magnitude at the
/// terminal frequency.
pub fn point_quantities<W: AsRef<RetainedWaveform>>(
    analysis: &AnalysisResult<W>,
    base_mode: &CornerBaseMode,
) -> Result<Option<Vec<OperatingPointValue>>, String> {
    let nodes = match base_mode {
        CornerBaseMode::Op | CornerBaseMode::ConfiguredOp(_) => {
            return Ok(analysis.dc_op.as_ref().map(|point| {
                point
                    .node_voltages
                    .iter()
                    .chain(&point.branch_currents)
                    .cloned()
                    .collect()
            }));
        }
        CornerBaseMode::Ac { .. } => terminal_ac_magnitudes(analysis),
        CornerBaseMode::DcSweep { .. } | CornerBaseMode::DcSweepNested { .. } => {
            terminal_dc_node_samples(analysis, base_mode)?
        }
        CornerBaseMode::Transient { .. } | CornerBaseMode::TransientWindow { .. } => {
            terminal_node_samples(analysis)
        }
    };
    Ok((!nodes.is_empty()).then(|| node_quantities(nodes, base_mode)))
}

/// Node values as a family names and measures them, sorted by name.
pub fn node_quantities(
    nodes: Vec<(String, f64)>,
    base_mode: &CornerBaseMode,
) -> Vec<OperatingPointValue> {
    let label = base_mode.metric_label();
    let mut quantities = nodes
        .into_iter()
        .map(|(node, value)| OperatingPointValue {
            name: label.format_trace_name(&node),
            value,
            unit: "V".to_owned(),
        })
        .collect::<Vec<_>>();
    quantities.sort_by(|left, right| left.name.cmp(&right.name));
    quantities
}

fn terminal_dc_node_samples<W: AsRef<RetainedWaveform>>(
    analysis: &AnalysisResult<W>,
    base_mode: &CornerBaseMode,
) -> Result<Vec<(String, f64)>, String> {
    use rspice_results::dc_sweep::{DcSweepFamily, DcTraceView};
    let Some(AnalysisResultPayload::DcSweep { evidence }) = &analysis.result_payload else {
        return Err("DC point is missing exact curve identity and traversal evidence; rerun the point before assembling its family".to_owned());
    };
    match (base_mode, &evidence.family) {
        (CornerBaseMode::DcSweep { source_name, .. }, DcSweepFamily::Single)
            if source_name.eq_ignore_ascii_case(&evidence.source) => {}
        (
            CornerBaseMode::DcSweepNested {
                source_name, outer, ..
            },
            DcSweepFamily::Nested { axes },
        ) if source_name.eq_ignore_ascii_case(&evidence.source)
            && outer.len() == axes.len()
            && outer
                .iter()
                .zip(axes)
                .all(|(declared, solved)| declared.source.eq_ignore_ascii_case(&solved.source)) => {
        }
        _ => return Err("DC point evidence does not match its declared sweep family".to_owned()),
    }
    evidence.validate_retained_traces(analysis.waveforms.iter().map(AsRef::as_ref).map(
        |trace| DcTraceView {
            name: &trace.name,
            unit: trace.unit.as_deref(),
            x: rspice_results::dc_sweep::DcAxis::Retained(&trace.x),
            sample_count: trace.y.len(),
            complex: trace.complex.is_some(),
        },
    ))?;
    let member = evidence.member_count() - 1;
    let by_name = analysis
        .waveforms
        .iter()
        .map(AsRef::as_ref)
        .map(|trace| (trace.name.as_str(), trace))
        .collect::<HashMap<_, _>>();
    let mut values = Vec::new();
    for curve in evidence
        .curve_indices()
        .filter(|curve| curve.member == member)
    {
        let quantity = &evidence.quantities[curve.quantity];
        if !quantity.is_node_voltage() {
            continue;
        }
        let trace_name = evidence.trace_name(quantity, member);
        let trace = by_name[trace_name.as_str()];
        let index = evidence
            .terminal_sample(member, trace.y.len())
            .ok_or_else(|| "DC point has no terminal sample".to_owned())?;
        let value = trace
            .y
            .sample(index)
            .ok_or_else(|| "DC point has no terminal sample".to_owned())?;
        values.push((quantity.name().to_owned(), value));
    }
    Ok(values)
}

fn terminal_node_samples<W: AsRef<RetainedWaveform>>(
    analysis: &AnalysisResult<W>,
) -> Vec<(String, f64)> {
    analysis
        .waveforms
        .iter()
        .map(AsRef::as_ref)
        .filter(|waveform| !is_branch_current(&waveform.name))
        .filter_map(|waveform| {
            waveform
                .y
                .ends()
                .map(|(_, value)| (waveform.name.clone(), value))
        })
        .collect()
}

/// AC contributes the magnitude at the terminal frequency, recomputed from the
/// retained complex samples so it is the same quantity the collapsing executor
/// took from the solver rather than a re-derivation of the display trace.
fn terminal_ac_magnitudes<W: AsRef<RetainedWaveform>>(
    analysis: &AnalysisResult<W>,
) -> Vec<(String, f64)> {
    analysis
        .waveforms
        .iter()
        .map(AsRef::as_ref)
        .filter_map(|waveform| {
            let node = waveform
                .name
                .strip_prefix("|V(")
                .and_then(|inner| inner.strip_suffix(")|"))?;
            let complex = waveform.complex.as_ref()?;
            let (_, real) = complex.real.ends()?;
            let (_, imaginary) = complex.imag.ends()?;
            Some((node.to_owned(), real.hypot(imaginary)))
        })
        .collect()
}

/// A family is one scalar per node, so a branch-current trace beside them is
/// not a node and must not become one.
fn is_branch_current(name: &str) -> bool {
    (name.starts_with("I(") || name.starts_with("i(")) && name.ends_with(')')
}
