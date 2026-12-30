//! Dispatch for swept and statistical analyses.

use crate::engine_services::{self as svc_runner, ServiceContext};
use crate::error::SimulationError;
use crate::execution_options::SpecExecutionOptions;
use crate::results::{MonteCarloVariableResult, SimulationResult};
use crate::runner::AnalysisExecutionEnvironment;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;

pub(super) fn run_sweep_spec(
    spec: AnalysisSpec,
    options: SpecExecutionOptions,
    netlist: &str,
    environment: Option<AnalysisExecutionEnvironment>,
    context: ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    super::ensure_not_aborted(context.abort)?;
    match spec {
        // The varied subset reaches the engine on the `.MC` card's `PARAMS`
        // list, which this deck already carries, so the specification's copy
        // is read for identity rather than re-applied here.
        AnalysisSpec::MonteCarlo { .. } => run_monte_carlo(&options, netlist, environment, context),
        AnalysisSpec::Parametric => run_parametric(netlist, options, context),
        other => Err(super::misrouted_spec_error("sweep", &other)),
    }
}

fn run_monte_carlo(
    options: &SpecExecutionOptions,
    netlist: &str,
    environment: Option<AnalysisExecutionEnvironment>,
    context: ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    let data = crate::runner::study::monte_carlo::voltages::run(
        netlist,
        options.mc_histogram_bins.unwrap_or(20),
        environment,
        context,
    )?;
    let mut variables = Vec::with_capacity(data.variables.len());
    for variable in data.variables {
        super::ensure_not_aborted(abort)?;
        variables.push(MonteCarloVariableResult {
            mean_confidence: variable.mean_confidence,
            name: variable.name,
            samples: variable.samples,
            mean: variable.mean,
            std_dev: variable.std_dev,
            min: variable.min,
            max: variable.max,
            histogram: variable.histogram,
            bin_edges: variable.bin_edges,
        });
    }

    Ok(SimulationResult::MonteCarlo {
        seed: data.seed,
        runs_requested: data.runs_requested,
        runs_completed: data.runs_completed,
        num_failures: data.num_failures,
        all_converged: data.all_converged,
        variables,
        member_measurements: data.trial_measurements,
        draws: data.draws,
    })
}

/// Step a design parameter through the `.STEP` command the deck declares.
///
/// A temperature step is not this. It declares a PVT axis, expands into one
/// task per temperature before the run is authorized, and has its family
/// assembled from those results — so a temperature contract arriving here means
/// a declaration reached an executor instead of being expanded.
fn run_parametric(
    netlist: &str,
    options: SpecExecutionOptions,
    context: ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    if options.temp.is_some() {
        return Err(SimulationError::InvalidConfig(
            "sweep runner received a temperature step, which is solved one declared point at a time"
                .to_owned(),
        ));
    }
    let base_mode = options.parametric_base.unwrap_or_default();
    let data = svc_runner::run_parametric_analysis(netlist, &base_mode, context)?;
    super::ensure_not_aborted(context.abort)?;
    let sweep_values = data.sweep_values;
    let member_measurements = point_measurements(&sweep_values, &data.series);
    let waveforms = crate::sweeps::waveforms_over(&sweep_values, data.series);

    Ok(SimulationResult::Parametric {
        target: data.target,
        sweep_values,
        waveforms,
        failed_points: data.failed_points,
        member_measurements,
    })
}

/// What each swept point measured, attributed to the point that measured it.
///
/// The runner already solved every point and reduced each to one terminal
/// value per traced quantity; those values arrive here transposed — one series
/// per quantity, one entry per point. Reading them back per point costs nothing
/// beyond the transpose and is the difference between a limit judged against
/// the sweep and a limit judged against whichever point happened to be last.
///
/// A point that did not solve is on no axis and measured nothing, so it has no
/// entry here.
fn point_measurements(
    sweep_values: &[f64],
    series: &[crate::sweeps::SweptSeries],
) -> Vec<rspice_results::family_measurements::FamilyMemberMeasurements> {
    use rspice_results::family_measurements::FamilyMeasurementEvidence;
    use rspice_results::family_measurements::FamilyMemberId;
    use rspice_results::family_measurements::FamilyMemberMeasurements;

    sweep_values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let measurements = series
                .iter()
                .map(|series| FamilyMeasurementEvidence {
                    unit: Some(rspice_core::analysis::MeasurementUnit::Known(
                        series.unit.clone(),
                    )),
                    name: series.name.clone(),
                    value: Some(series.values[index]),
                    passed: true,
                    error: None,
                })
                .collect();
            FamilyMemberMeasurements::new(
                FamilyMemberId::SweepPoint {
                    index,
                    value: *value,
                },
                measurements,
            )
        })
        .collect()
}
