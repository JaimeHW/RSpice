//! Dispatch for device-level analyses.

use std::collections::HashMap;

use super::insert_scalar_waveform;
use crate::engine_services as svc_runner;
use crate::error::SimulationError;
use crate::results::SimulationResult;
use rspice_simulation_contract::analysis_spec::AnalysisSpec;
use rspice_simulation_contract::analysis_spec::OptimizationAlgorithm;
use rspice_simulation_contract::analysis_spec::OptimizationGoal;

pub(super) fn run_device_spec(
    spec: AnalysisSpec,
    netlist: &str,
    environment: Option<crate::runner::AnalysisExecutionEnvironment>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    super::ensure_not_aborted(abort)?;
    match spec {
        AnalysisSpec::Optimization { .. } => run_optimization(spec, netlist, environment, context),
        // Dispatched by the whole specification rather than destructured
        // here: the card is written by the one writer the Analyses page also
        // displays, so the run cannot ask for a study the page did not state.
        ref dc_mismatch @ AnalysisSpec::DcMismatch { .. } => {
            run_dc_mismatch(netlist, dc_mismatch, context)
        }
        ref ac_mismatch @ AnalysisSpec::AcMismatch { .. } => {
            run_ac_mismatch(netlist, ac_mismatch, context)
        }
        other => Err(super::misrouted_spec_error("device", &other)),
    }
}

/// Solve one AC mismatch study and retain it as typed evidence.
fn run_ac_mismatch(
    netlist: &str,
    spec: &AnalysisSpec,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    let card_line = crate::analysis_preparation::build_ac_mismatch_command(spec)
        .map_err(SimulationError::InvalidConfig)?;
    let data = super::run_abort_aware_service(abort, || {
        svc_runner::run_ac_mismatch_analysis_with_context(netlist, &card_line, context)
    })?;
    super::ensure_not_aborted(abort)?;
    let evidence =
        rspice_results::ac_mismatch::AcMismatchEvidence::from_engine(&data.result, &data.card)
            .map_err(SimulationError::InvalidConfig)?;
    Ok(SimulationResult::AcMismatch {
        evidence: std::sync::Arc::new(evidence),
    })
}

/// Solve one DC mismatch spread and retain it as typed evidence.
fn run_dc_mismatch(
    netlist: &str,
    spec: &AnalysisSpec,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    let AnalysisSpec::DcMismatch {
        normalized_contributions,
        ..
    } = spec
    else {
        return Err(super::misrouted_spec_error("device", spec));
    };
    let card_line = crate::analysis_preparation::build_dc_mismatch_command(spec)
        .map_err(SimulationError::InvalidConfig)?;
    let data = super::run_abort_aware_service(abort, || {
        svc_runner::run_dc_mismatch_analysis_with_context(netlist, &card_line, context)
    })?;
    super::ensure_not_aborted(abort)?;

    let result = &data.result;
    let count = |value: usize| -> Result<u64, SimulationError> {
        u64::try_from(value).map_err(|_| {
            SimulationError::InvalidConfig(
                "the DC mismatch report counted more contributors than can be retained".to_owned(),
            )
        })
    };
    // The unit follows the probe the engine echoed back, which is the rule
    // the core result document uses for the same scalars.
    let output_unit = if result.output.starts_with("I(") {
        "A"
    } else {
        "V"
    };
    let evidence = rspice_results::dc_mismatch::DcMismatchEvidence {
        output: result.output.clone(),
        output_unit: output_unit.to_owned(),
        nominal_value: result.nominal_value,
        sigma_multiplier: result.sigma_multiplier,
        sigma_total: result.sigma_total,
        sigma_mismatch: result.sigma_mismatch,
        sigma_process: result.sigma_process,
        include_mismatch: data.card.mismatch,
        include_process: data.card.process,
        contributor_limit: count(data.card.contributor_limit)?,
        threshold: data.card.threshold,
        normalized_contributions: *normalized_contributions,
        applied_correlations_mismatch: count(result.applied_correlations_mismatch)?,
        applied_correlations_process: count(result.applied_correlations_process)?,
        evaluated_contributors: count(result.evaluated_contributors)?,
        contributors: result
            .contributors
            .iter()
            .map(
                |row| rspice_results::dc_mismatch::DcMismatchContributorEvidence {
                    instance: row.instance.clone(),
                    parameter: row.parameter.clone(),
                    scope: match row.scope {
                        rspice_core::analysis::dcmatch::DcMatchScope::Mismatch => {
                            rspice_results::dc_mismatch::DcMismatchScopeEvidence::Mismatch
                        }
                        rspice_core::analysis::dcmatch::DcMatchScope::Process => {
                            rspice_results::dc_mismatch::DcMismatchScopeEvidence::Process
                        }
                    },
                    sigma_parameter: row.sigma_parameter,
                    sensitivity: row.sensitivity,
                    contribution: row.contribution,
                    share: row.share,
                },
            )
            .collect(),
    };
    evidence
        .validate()
        .map_err(SimulationError::InvalidConfig)?;
    Ok(SimulationResult::DcMismatch {
        evidence: std::sync::Arc::new(evidence),
    })
}

fn run_optimization(
    spec: AnalysisSpec,
    netlist: &str,
    environment: Option<crate::runner::AnalysisExecutionEnvironment>,
    context: svc_runner::ServiceContext<'_>,
) -> Result<SimulationResult, SimulationError> {
    let abort = context.abort;
    let AnalysisSpec::Optimization {
        search,
        variables,
        objective_unit,
        objective_expression,
        objective_node,
        objective_ref,
        goal,
        target,
        algorithm,
        max_iterations,
        cost_tolerance,
        fd_step,
        initial_step,
        min_step,
    } = spec
    else {
        return Err(super::misrouted_spec_error("optimization", &spec));
    };
    let mut configured_variables = Vec::with_capacity(variables.len());
    for variable in variables {
        super::ensure_not_aborted(abort)?;
        configured_variables.push(variable);
    }
    let cfg = svc_runner::OptimizationRunConfig {
        search,
        variables: configured_variables,
        objective_unit,
        objective_expression,
        objective_node,
        objective_ref,
        goal: match goal {
            OptimizationGoal::Minimize => svc_runner::OptimizationGoalMode::Minimize,
            OptimizationGoal::Maximize => svc_runner::OptimizationGoalMode::Maximize,
            OptimizationGoal::Target => svc_runner::OptimizationGoalMode::Target,
        },
        target,
        algorithm: match algorithm {
            OptimizationAlgorithm::GradientDescent => {
                svc_runner::OptimizationAlgorithmMode::GradientDescent
            }
            OptimizationAlgorithm::PatternSearch => {
                svc_runner::OptimizationAlgorithmMode::PatternSearch
            }
            OptimizationAlgorithm::SimulatedAnnealing => {
                svc_runner::OptimizationAlgorithmMode::SimulatedAnnealing
            }
        },
        max_iterations,
        cost_tolerance,
        fd_step,
        initial_step,
        min_step,
    };

    let environment = environment.map(|point| rspice_core::engine::MonteCarloEnvironment {
        temperature_celsius: point.temperature_celsius,
        supply_voltage: point.supply_voltage,
        nominal_supply_voltage: point.nominal_supply_voltage,
        supply_source_names: point.supply_source_names,
    });
    let data = super::run_abort_aware_service(abort, || {
        svc_runner::run_optimization_analysis_with_context(
            netlist,
            &cfg,
            environment.as_ref(),
            context,
        )
    })?;

    let result_values = data
        .variable_traces
        .values()
        .fold(
            data.iterations
                .len()
                .saturating_mul(2)
                .saturating_add(data.costs.len()),
            |count, values| {
                count
                    .saturating_add(data.iterations.len())
                    .saturating_add(values.len())
            },
        )
        .saturating_add(data.goal_traces.iter().fold(0usize, |count, trace| {
            count
                .saturating_add(data.iterations.len())
                .saturating_add(trace.values.len())
        }))
        .saturating_add(data.best_variables.len())
        .saturating_add(1)
        .saturating_add(data.best_objectives.len().saturating_mul(5))
        .saturating_add(data.best_constraints.len().saturating_mul(6));
    if result_values > context.limits.max_result_values {
        return Err(SimulationError::ResourceLimit {
            resource: "result_values".into(),
            requested: result_values,
            limit: context.limits.max_result_values,
        });
    }

    let mut waveforms = HashMap::new();
    super::ensure_not_aborted(abort)?;
    insert_scalar_waveform(
        &mut waveforms,
        "OPT_COST".to_string(),
        data.iterations.clone(),
        data.costs.clone(),
        "cost",
    );
    for (name, values) in &data.variable_traces {
        super::ensure_not_aborted(abort)?;
        insert_scalar_waveform(
            &mut waveforms,
            format!("OPT_{}", name),
            data.iterations.clone(),
            values.clone(),
            "value",
        );
    }
    // Each goal's measured history, beside the variables it answers to. Two
    // goals on one measurement keep both histories apart.
    let mut goal_names = std::collections::HashSet::new();
    for trace in &data.goal_traces {
        super::ensure_not_aborted(abort)?;
        let mut name = trace.measurement.clone();
        let mut repeat = 1;
        while !goal_names.insert(name.clone()) {
            repeat += 1;
            name = format!("{} ({repeat})", trace.measurement);
        }
        insert_scalar_waveform(
            &mut waveforms,
            format!(
                "{}{name}",
                rspice_results::optimization::history::GOAL_PREFIX
            ),
            data.iterations.clone(),
            trace.values.clone(),
            &trace.unit,
        );
    }

    Ok(SimulationResult::Optimization {
        iterations: data.iterations,
        waveforms,
        best_cost: data.best_cost,
        best_variables: data.best_variables,
        best_objectives: data.best_objectives,
        best_constraints: data.best_constraints,
        converged: data.converged,
    })
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn optimization_admits_all_published_history_columns_before_copying() {
        let spec: AnalysisSpec = serde_json::from_value(serde_json::json!({"Optimization": {
            "variables": [{"name": "R", "min": 1.0, "max": 2.0, "initial": 1.5}],
            "objective_node": "out", "objective_ref": "0", "goal": "Target",
            "target": 0.5, "algorithm": "PatternSearch", "max_iterations": 4,
            "cost_tolerance": 1e-6, "fd_step": 1e-3, "initial_step": 0.25, "min_step": 1e-6
        }}))
        .unwrap();
        let deck =
            "Optimization projection\n.param R=1.5\nV1 in 0 1\nR1 in out {R}\nR2 out 0 1\n.end\n";
        let mut limits = rspice_core::ResourceLimits::default();
        let run = |limits| {
            run_device_spec(
                spec.clone(),
                deck,
                None,
                svc_runner::ServiceContext {
                    source_path: None,
                    limits,
                    abort: &rspice_core::NoAbort,
                    hdl: None,
                    step_point: None,
                },
            )
        };
        let SimulationResult::Optimization { iterations, .. } = run(limits).unwrap() else {
            panic!("optimization result")
        };
        let retained = iterations.len() * 5 + 2;
        // The optimizer reserves fifteen history values. The completed plot
        // also owns its axes and best-point scalars; the core DC solve fits.
        assert!(retained > 15);
        limits.max_result_values = 15;
        let error = run(limits).unwrap_err();
        assert!(
            matches!(&error, SimulationError::ResourceLimit { resource, requested, limit: 15 }
            if resource == "result_values" && *requested == retained),
            "{error:?}, retained={retained}"
        );
    }
}
