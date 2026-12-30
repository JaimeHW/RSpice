//! DC operating point and DC sweep over the engine bridge.

use std::collections::{HashMap, HashSet};

use rspice_core::abort_signal::AbortSignal;
use rspice_core::solver::InstanceUnknown;

use super::{EngineBridge, ensure_not_aborted};
use crate::error::SimulationError;
use crate::results::{DcOpResult, SampledWaveform, SimulationResult};
use rspice_results::dc_sweep::DcNestedAxis;
use rspice_results::dc_sweep::DcSweepDirection;
use rspice_results::dc_sweep::DcSweepEvidence;
use rspice_results::dc_sweep::DcSweepFamily;
use rspice_results::dc_sweep::DcSweepQuantity;
use rspice_results::dc_sweep::DcTraceView;
use rspice_simulation_contract::config::DcSweepConfig;
use rspice_simulation_contract::config::OpConfig;
use rspice_simulation_contract::config::OpInitialGuess;
use rspice_simulation_contract::config::OpNodeInitialization;
use rspice_simulation_contract::config::OpSaveDevice;

/// What the two branches of a retracing sweep are called.
///
/// Curve labels and scalar measurement names distinguish the two branches.
/// Typed DC evidence separately retains traversal for numerical consumers.
const HYSTERESIS_FORWARD: &str = "forward";
const HYSTERESIS_REVERSE: &str = "reverse";

fn map_previous_op_solution(
    previous: &rspice_results::operating_point::OpPreviousState,
    nodes: &[String],
    branches: &[String],
    abort: &dyn AbortSignal,
) -> Result<Vec<f64>, SimulationError> {
    if nodes.len() != previous.node_names.len() || branches.len() != previous.branch_names.len() {
        return Err(SimulationError::InvalidConfig("Compatible-circuit OP reuse requires the same node and branch identities; the MNA dimensions changed".into()));
    }
    let mut mapped = Vec::with_capacity(previous.solution.len());
    for (kind, current, saved, offset) in [
        ("node", nodes, previous.node_names.as_slice(), 0),
        (
            "branch",
            branches,
            previous.branch_names.as_slice(),
            previous.node_names.len(),
        ),
    ] {
        let mut indices = HashMap::with_capacity(saved.len());
        for (index, name) in saved.iter().enumerate() {
            ensure_not_aborted(abort)?;
            indices.insert(name.to_ascii_uppercase(), index + offset);
        }
        for name in current {
            ensure_not_aborted(abort)?;
            let index = indices.get(&name.to_ascii_uppercase()).ok_or_else(|| SimulationError::InvalidConfig(format!("Compatible-circuit OP reuse has no saved {kind} {name:?}; the MNA identities changed")))?;
            mapped.push(previous.solution[*index]);
        }
    }
    Ok(mapped)
}

impl EngineBridge {
    /// Run DC operating point analysis.
    pub(super) fn run_dc_op(
        &self,
        netlist: &rspice_core::Netlist,
        config: &OpConfig,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        config
            .validate_for_execution()
            .map_err(SimulationError::InvalidConfig)?;
        let validated_startup_directives = netlist.startup_directives().len();
        let mut execution_netlist = netlist.clone();
        // A bias file the analysis starts from joins the deck's startup
        // cards, as a `.LOADBIAS` card's would.
        if let Some(load) = &config.bias_files.load {
            crate::preparation::bias_files::start_from(&mut execution_netlist, load, abort)
                .map_err(|error| {
                    if error.is_aborted() {
                        SimulationError::Aborted
                    } else {
                        SimulationError::InvalidConfig(error.to_string())
                    }
                })?;
        }
        if config.node_initialization == OpNodeInitialization::ValidateOnly {
            rspice_core::netlist::validate_startup_directives_with_abort(
                &mut execution_netlist,
                abort,
            )
            .map_err(|error| {
                if error.is_aborted() {
                    SimulationError::Aborted
                } else {
                    SimulationError::InvalidConfig(format!(
                        "startup directive validation failed: {error}"
                    ))
                }
            })?;
        }
        if let (Some(supply), Some(nominal)) = (
            config.run_point.supply_voltage,
            config.run_point.nominal_supply_voltage,
        ) {
            crate::netlist_preparation::apply_voltage_corner(
                &mut execution_netlist,
                supply,
                nominal,
                &config.run_point.supply_source_names,
                abort,
            )
            .map_err(|error| {
                if error.is_aborted() {
                    SimulationError::Aborted
                } else {
                    SimulationError::InvalidConfig(format!(
                        "operating-point PVT supply application failed: {error}"
                    ))
                }
            })?;
        }
        apply_startup_policy(&mut execution_netlist, config);
        let (engine, hdl_output) =
            self.capturing_hdl_output(&configured_op_engine(self, &execution_netlist, config)?)?;
        let previous_solution = if config.initial_guess.uses_previous_state() {
            let previous = config.previous_state.as_ref().ok_or_else(|| {
                SimulationError::InvalidConfig(
                    "previous operating-point state was not bound to this request".into(),
                )
            })?;
            if config.initial_guess == OpInitialGuess::PreviousConverged {
                let source = execution_netlist.source_text.as_deref().ok_or_else(|| {
                    SimulationError::InvalidConfig(
                        "previous operating-point startup requires exact executable source bytes"
                            .into(),
                    )
                })?;
                let effective_source_digest =
                    crate::execution_identity::operating_point_effective_source_digest(
                        source,
                        config.run_point.clone(),
                    );
                if previous.source_content_digest != effective_source_digest {
                    return Err(SimulationError::InvalidConfig("previous operating-point state belongs to a different effective PVT source; select compatible-circuit reuse to use it as a mapped initial guess".into()));
                }
            }
            let circuit = engine
                .build_circuit_with_abort(&execution_netlist, abort)
                .map_err(|error| self.translate_error(error))?;
            let nodes = circuit.node_names_sorted();
            let branches = circuit.branch_names_sorted();
            if config.initial_guess == OpInitialGuess::PreviousConverged {
                if previous.node_names != nodes
                    || previous.branch_names != branches
                    || previous.solution.len() != circuit.matrix_size()
                {
                    return Err(SimulationError::InvalidConfig("previous operating-point state MNA basis does not match the elaborated circuit".into()));
                }
                Some(previous.solution.clone())
            } else {
                // The saved identities remain unchanged in the configuration and
                // result evidence. Only the initial vector is mapped; the core
                // must solve the current circuit afresh, including every study trial.
                Some(map_previous_op_solution(
                    previous, &nodes, &branches, abort,
                )?)
            }
        } else {
            None
        };
        // A design's `$finish`, `$stop` or `$fatal` during the operating
        // point ends the run there; the result's checks name it.
        let model_scope = super::checks::ModelFinishScope::new(abort);
        let run = {
            let abort = model_scope.signal();
            match (config.initial_guess, config.node_initialization) {
                (_, OpNodeInitialization::ForceIcValues) => {
                    engine.run_dc_op_forced_ic_with_report_and_abort(&execution_netlist, abort)
                }
                (OpInitialGuess::PreviousConverged | OpInitialGuess::PreviousCompatible, _) => {
                    match previous_solution.as_deref() {
                        Some(previous) => engine
                            .run_dc_op_with_previous_solution_and_report_and_abort(
                                &execution_netlist,
                                previous,
                                abort,
                            ),
                        None => Err(rspice_core::SimulationError::Circuit(
                            "previous operating-point state was not bound to this request"
                                .to_owned(),
                        )),
                    }
                }
                (OpInitialGuess::ZeroState, _) => {
                    engine.run_dc_op_from_zero_with_report_and_abort(&execution_netlist, abort)
                }
                (OpInitialGuess::Automatic | OpInitialGuess::UserNodeVoltages, _) => {
                    engine.run_dc_op_with_report_and_abort(&execution_netlist, abort)
                }
            }
        };
        let (core_result, device_report) = run.map_err(|e| self.translate_error(e))?;

        let mut result = convert_dc_result(&core_result, abort)?;
        result.configuration = config.clone();
        result.validated_startup_directives = validated_startup_directives;
        ensure_not_aborted(abort)?;
        let measurements = rspice_core::analysis::evaluate_op_measurements_with_abort(
            &execution_netlist,
            &core_result,
            abort,
        )
        .map_err(|error| self.translate_error(error))?;
        result.measurements = super::named_as_written(&execution_netlist, measurements);
        // The device forms read the whole report, whatever this request
        // retains of it.
        result.checks = crate::results::SimulationChecks::new(
            &hdl_output.collector.take(),
            rspice_core::analysis::evaluate_op_assertions(
                &execution_netlist,
                &core_result,
                &device_report,
            ),
        )
        .finished_by(model_scope.finish());
        let device_report = filter_device_report(device_report, config);
        if !device_report.is_empty() {
            result.device_report = Some(device_report);
        }
        Ok(SimulationResult::DcOp(Box::new(result)))
    }

    /// Run DC sweep analysis.
    pub(super) fn run_dc_sweep(
        &self,
        netlist: &rspice_core::Netlist,
        config: &DcSweepConfig,
        abort: &dyn AbortSignal,
    ) -> Result<SimulationResult, SimulationError> {
        ensure_not_aborted(abort)?;
        let (engine, hdl_output) = self.capturing_hdl_output(&self.engine_for_netlist(netlist))?;
        // A design's `$finish`, `$stop` or `$fatal` ends the sweep at its
        // point; the result's checks name it.
        let model_scope = super::checks::ModelFinishScope::new(abort);
        let saved = &DcSweepSaves::of(netlist);
        ensure_not_aborted(abort)?;
        let mut sweep_values = Vec::new();
        let mut waveforms = HashMap::new();
        let mut measurements = Vec::new();
        let mut assertions = Vec::new();
        let mut evidence = DcSweepEvidence {
            source: config.source.clone(),
            unit: engine
                .dc_sweep_unit(netlist, &config.source)
                .map_err(|error| self.translate_error(error))?
                .map(str::to_owned),
            direction: if matches!(
                config.modes.primary,
                rspice_simulation_contract::config::DcAxisMode::List { .. }
            ) {
                DcSweepDirection::AsAuthored
            } else if config.stop < config.start {
                DcSweepDirection::Descending
            } else {
                DcSweepDirection::Ascending
            },
            quantities: Vec::new(),
            family: DcSweepFamily::Single,
            selection: rspice_results::dc_sweep::DcCurveSelection::All,
        };

        if !config.outer.is_empty() {
            let outer = config
                .outer
                .iter()
                .map(rspice_simulation_contract::config::DcOuterSweep::second_sweep)
                .collect::<Vec<_>>();
            let axes = config
                .outer
                .iter()
                .map(|axis| DcNestedAxis {
                    source: axis.source.clone(),
                    values: axis.spec().points(),
                })
                .collect::<Vec<_>>();
            let members = axes
                .iter()
                .map(|axis| axis.values.len())
                .try_fold(1_usize, usize::checked_mul);
            let points_per_member = config.forward_points().len();
            let points = engine
                .run_nested_dc_sweep_spec_keeping_saves_with_report_and_abort(
                    netlist,
                    &config.source,
                    &config.primary_spec(),
                    &outer,
                    model_scope.signal(),
                )
                .map_err(|error| self.translate_error(error))?;
            if members.and_then(|members| points_per_member.checked_mul(members))
                != Some(points.len())
            {
                return Err(SimulationError::SolverError(
                    "Nested DC result does not cover the requested axis grid".into(),
                ));
            }
            // Assertions check every solved point in solve order, across the
            // whole family.
            if !netlist.assertions.is_empty() {
                let solved = points
                    .iter()
                    .map(|point| (point.sweep_value, point.result.clone()))
                    .collect::<Vec<_>>();
                assertions = rspice_core::analysis::evaluate_dc_assertions(netlist, &solved);
            }
            let mut points = points.into_iter();
            ensure_not_aborted(abort)?;
            if axes.iter().any(|axis| axis.values.is_empty()) {
                return Err(SimulationError::InvalidConfig(
                    "Nested DC secondary sweep produced no points".to_string(),
                ));
            }

            evidence.family = DcSweepFamily::Nested { axes };
            for member in 0..evidence.member_count() {
                ensure_not_aborted(abort)?;
                let (sweep_results, reports): (Vec<_>, Vec<_>) = points
                    .by_ref()
                    .take(points_per_member)
                    .map(|point| ((point.sweep_value, point.result), point.device_op_report))
                    .unzip();

                validate_dc_sweep_results(&sweep_results, "nested DC sweep")?;
                ensure_not_aborted(abort)?;
                let mut point_measurements = super::named_as_written(
                    netlist,
                    rspice_core::analysis::evaluate_dc_measurements(netlist, &sweep_results),
                );
                // A measurement names its member as the member's curves do,
                // point included, so an outer list that repeats a value
                // still gives each member's measurement a name of its own.
                for measurement in &mut point_measurements {
                    measurement.name = evidence.member_trace_name(&measurement.name, member);
                }
                measurements.extend(point_measurements);
                ensure_not_aborted(abort)?;

                if sweep_values.is_empty() {
                    sweep_values.reserve(sweep_results.len());
                    for (value, _) in &sweep_results {
                        ensure_not_aborted(abort)?;
                        sweep_values.push(*value);
                    }
                } else if sweep_results
                    .iter()
                    .map(|(value, _)| *value)
                    .ne(sweep_values.iter().copied())
                {
                    return Err(SimulationError::SolverError(
                        "Nested DC solves produced inconsistent primary sweep axes".to_owned(),
                    ));
                }

                let first_result = &sweep_results[0].1;
                let devices = dc_device_values(
                    &netlist.saves,
                    &engine.module_variable_units(),
                    &sweep_results,
                    &reports,
                );
                retain_dc_quantity_basis(&mut evidence, first_result, saved, &devices)?;
                for (node_idx, node_name) in first_result.node_names.iter().enumerate() {
                    ensure_not_aborted(abort)?;
                    let Some((quantity, unit)) =
                        dc_node_quantity(first_result, node_idx, node_name, saved)
                    else {
                        continue;
                    };
                    let mut voltages = Vec::with_capacity(sweep_results.len());
                    for (_, result) in &sweep_results {
                        ensure_not_aborted(abort)?;
                        voltages.push(result.node_voltages[node_idx]);
                    }
                    let trace_name = evidence.trace_name(&quantity, member);
                    waveforms.insert(
                        trace_name.clone(),
                        SampledWaveform::new_time_domain_in_unit(
                            trace_name,
                            sweep_values.clone(),
                            voltages,
                            unit,
                        ),
                    );
                }
                for (branch_idx, branch_name) in first_result.branch_names.iter().enumerate() {
                    ensure_not_aborted(abort)?;
                    if !saved.branch(branch_name) {
                        continue;
                    }
                    let mut currents = Vec::with_capacity(sweep_results.len());
                    for (_, result) in &sweep_results {
                        ensure_not_aborted(abort)?;
                        currents.push(result.branch_currents[branch_idx]);
                    }
                    let trace_name = evidence
                        .trace_name(&DcSweepQuantity::BranchCurrent(branch_name.clone()), member);
                    waveforms.insert(
                        trace_name.clone(),
                        SampledWaveform::new_time_domain_in_unit(
                            trace_name,
                            sweep_values.clone(),
                            currents,
                            "A",
                        ),
                    );
                }
                insert_device_values(&mut waveforms, &evidence, devices, member, &sweep_values);
            }
        } else if config.hysteresis {
            evidence.family = DcSweepFamily::Retraced;
            // One solve, not two. The engine steps an explicit value list in
            // the order given, carrying the previous point's solution and the
            // devices' own state into the next, and never rebuilding the
            // circuit — so the reverse branch genuinely continues from where
            // the forward branch finished. That is the whole content of a
            // hysteresis measurement: two sequential sweeps would each start
            // cold and could not disagree.
            let turnaround = config.retrace_turnaround();
            let spec = rspice_core::netlist::DcSweepSpec::list(config.retrace_points());
            let point_results = engine
                .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                    netlist,
                    &config.source,
                    &spec,
                    None,
                    model_scope.signal(),
                )
                .map_err(|e| self.translate_error(e))?;
            let (sweep_results, reports): (Vec<_>, Vec<_>) = point_results
                .into_iter()
                .map(|point| ((point.sweep_value, point.result), point.device_op_report))
                .unzip();

            validate_dc_sweep_results(&sweep_results, "bidirectional DC sweep")?;
            ensure_not_aborted(abort)?;
            assertions = rspice_core::analysis::evaluate_dc_assertions(netlist, &sweep_results);
            if sweep_results.len() != turnaround * 2 + 1 {
                return Err(SimulationError::SolverError(format!(
                    "bidirectional DC sweep solved {} points for a {}-point retrace",
                    sweep_results.len(),
                    turnaround * 2 + 1
                )));
            }

            // The turnaround belongs to both branches: it is the last forward
            // point and the first reverse one, so each slice includes it and
            // the two traces meet rather than leaving a one-step gap.
            let forward = &sweep_results[..=turnaround];
            let reverse = &sweep_results[turnaround..];

            sweep_values.extend(forward.iter().map(|(value, _)| *value));
            // Both branches are reported against this one ascending axis. The
            // reverse branch is *travelled* the other way, and its samples are
            // re-ordered to match — the direction is what the branch is named
            // for, not something the x column can carry, because every trace in
            // a DC result shares one axis by construction.
            let reverse_axis = reverse
                .iter()
                .rev()
                .map(|(value, _)| *value)
                .collect::<Vec<_>>();
            if reverse_axis != sweep_values {
                return Err(SimulationError::SolverError(
                    "bidirectional DC sweep branches did not visit the same source values"
                        .to_owned(),
                ));
            }

            let modules = engine.module_variable_units();
            for (branch, results, reports) in [
                (HYSTERESIS_FORWARD, forward, &reports[..=turnaround]),
                (HYSTERESIS_REVERSE, reverse, &reports[turnaround..]),
            ] {
                ensure_not_aborted(abort)?;
                let mut branch_measurements = super::named_as_written(
                    netlist,
                    rspice_core::analysis::evaluate_dc_measurements(netlist, results),
                );
                for measurement in &mut branch_measurements {
                    measurement.name = format!("{} [{branch}]", measurement.name);
                }
                measurements.extend(branch_measurements);

                // Forward reads in traversal order; reverse is travelled from
                // the turnaround down, so reading it backwards puts its samples
                // under the ascending axis above.
                let ordered = |extract: &dyn Fn(&rspice_core::SimulationResult) -> f64| {
                    let mut values = results.iter().map(|(_, r)| extract(r)).collect::<Vec<_>>();
                    if branch == HYSTERESIS_REVERSE {
                        values.reverse();
                    }
                    values
                };

                let first_result = &results[0].1;
                // The reverse branch reads backwards, as its nodes do.
                let mut devices = dc_device_values(&netlist.saves, &modules, results, reports);
                if branch == HYSTERESIS_REVERSE {
                    for (_, values) in &mut devices {
                        values.reverse();
                    }
                }
                retain_dc_quantity_basis(&mut evidence, first_result, saved, &devices)?;
                let member = usize::from(branch == HYSTERESIS_REVERSE);
                for (index, node_name) in first_result.node_names.iter().enumerate() {
                    ensure_not_aborted(abort)?;
                    let Some((quantity, unit)) =
                        dc_node_quantity(first_result, index, node_name, saved)
                    else {
                        continue;
                    };
                    let trace_name = evidence.trace_name(&quantity, member);
                    let voltages = ordered(&|result| result.node_voltages[index]);
                    waveforms.insert(
                        trace_name.clone(),
                        SampledWaveform::new_time_domain_in_unit(
                            trace_name,
                            sweep_values.clone(),
                            voltages,
                            unit,
                        ),
                    );
                }
                for (index, branch_name) in first_result.branch_names.iter().enumerate() {
                    ensure_not_aborted(abort)?;
                    if !saved.branch(branch_name) {
                        continue;
                    }
                    let trace_name = evidence
                        .trace_name(&DcSweepQuantity::BranchCurrent(branch_name.clone()), member);
                    let currents = ordered(&|result| result.branch_currents[index]);
                    waveforms.insert(
                        trace_name.clone(),
                        SampledWaveform::new_time_domain_in_unit(
                            trace_name,
                            sweep_values.clone(),
                            currents,
                            "A",
                        ),
                    );
                }
                insert_device_values(&mut waveforms, &evidence, devices, member, &sweep_values);
            }
        } else {
            let sweep_results = engine
                .run_dc_sweep2_spec_keeping_saves_with_report_and_abort(
                    netlist,
                    &config.source,
                    &config.primary_spec(),
                    None,
                    model_scope.signal(),
                )
                .map_err(|e| self.translate_error(e))?;
            let (sweep_results, reports): (Vec<_>, Vec<_>) = sweep_results
                .into_iter()
                .map(|point| ((point.sweep_value, point.result), point.device_op_report))
                .unzip();

            validate_dc_sweep_results(&sweep_results, "DC sweep")?;
            ensure_not_aborted(abort)?;
            measurements = super::named_as_written(
                netlist,
                rspice_core::analysis::evaluate_dc_measurements(netlist, &sweep_results),
            );
            assertions = rspice_core::analysis::evaluate_dc_assertions(netlist, &sweep_results);
            ensure_not_aborted(abort)?;

            sweep_values.reserve(sweep_results.len());
            for (value, _) in &sweep_results {
                ensure_not_aborted(abort)?;
                sweep_values.push(*value);
            }

            let first_result = &sweep_results[0].1;
            let devices = dc_device_values(
                &netlist.saves,
                &engine.module_variable_units(),
                &sweep_results,
                &reports,
            );
            retain_dc_quantity_basis(&mut evidence, first_result, saved, &devices)?;
            for (i, name) in first_result.node_names.iter().enumerate() {
                ensure_not_aborted(abort)?;
                // Ground is a constant zero column; a net only the event
                // domain resolves has no voltage column at all.
                let Some((quantity, unit)) = dc_node_quantity(first_result, i, name, saved) else {
                    continue;
                };
                let mut voltages = Vec::with_capacity(sweep_results.len());
                for (_, result) in &sweep_results {
                    ensure_not_aborted(abort)?;
                    voltages.push(result.node_voltages[i]);
                }

                let trace_name = evidence.trace_name(&quantity, 0);
                waveforms.insert(
                    trace_name.clone(),
                    SampledWaveform::new_time_domain_in_unit(
                        trace_name,
                        sweep_values.clone(),
                        voltages,
                        unit,
                    ),
                );
            }
            for (branch_idx, branch_name) in first_result.branch_names.iter().enumerate() {
                ensure_not_aborted(abort)?;
                if !saved.branch(branch_name) {
                    continue;
                }
                let mut currents = Vec::with_capacity(sweep_results.len());
                for (_, result) in &sweep_results {
                    ensure_not_aborted(abort)?;
                    currents.push(result.branch_currents[branch_idx]);
                }
                let trace_name =
                    evidence.trace_name(&DcSweepQuantity::BranchCurrent(branch_name.clone()), 0);
                waveforms.insert(
                    trace_name.clone(),
                    SampledWaveform::new_time_domain_in_unit(
                        trace_name,
                        sweep_values.clone(),
                        currents,
                        "A",
                    ),
                );
            }
            insert_device_values(&mut waveforms, &evidence, devices, 0, &sweep_values);
        }

        // Plot, interpolation and project storage use ascending axes. The
        // evidence retains traversal so terminal reductions remain exact.
        if evidence.direction == DcSweepDirection::Descending {
            sweep_values.reverse();
            for waveform in waveforms.values_mut() {
                ensure_not_aborted(abort)?;
                waveform.x_values.make_mut().reverse();
                waveform.y_values.make_mut().reverse();
            }
        }
        evidence
            .validate_traces(
                &sweep_values,
                waveforms.values().map(|trace| DcTraceView {
                    name: &trace.name,
                    unit: Some(&trace.y_unit),
                    x: rspice_results::dc_sweep::DcAxis::Retained(&trace.x_values),
                    sample_count: trace.y_values.len(),
                    complex: trace.is_complex || trace.y_imag.is_some(),
                }),
            )
            .map_err(SimulationError::SolverError)?;
        ensure_not_aborted(abort)?;
        Ok(SimulationResult::DcSweep {
            evidence: Some(std::sync::Arc::new(evidence)),
            sweep_var: config.source.clone(),
            sweep_values,
            waveforms,
            measurements,
            checks: crate::results::SimulationChecks::new(&hdl_output.collector.take(), assertions)
                .finished_by(model_scope.finish()),
        })
    }
}

/// What a node slot of a DC solution is published as, with its unit: a net's
/// value, in volts or in its discipline's own units (`K` on a thermal net),
/// or the current of a branch a Verilog-A module names. Ground, a net only the
/// event domain resolves and an unknown a module never named are published as
/// nothing.
fn dc_node_quantity<'a>(
    result: &'a rspice_core::SimulationResult,
    index: usize,
    name: &str,
    saved: &DcSweepSaves<'_>,
) -> Option<(DcSweepQuantity, &'a str)> {
    if index == 0 || result.event_only_node_kind(index).is_some() || !saved.node(name) {
        return None;
    }
    match result.instance_unknown(index) {
        None => Some((
            DcSweepQuantity::NodeVoltage(name.to_owned()),
            result.potential_units(index).unwrap_or("V"),
        )),
        Some(InstanceUnknown::BranchCurrent) => {
            Some((DcSweepQuantity::BranchCurrent(name.to_owned()), "A"))
        }
        Some(InstanceUnknown::Private) => None,
    }
}

/// The quantities a DC sweep publishes: every node voltage and branch current
/// the sweep emits a trace for, each as [`dc_node_quantity`] names it, so the
/// basis covers exactly the curves the trace loops emit.
/// Which node voltages and branch currents a DC sweep keeps: those its deck's
/// save list keeps, or every one when the deck keeps everything or reads the
/// sweep whole after it is solved.
#[derive(Default)]
struct DcSweepSaves<'a>(Option<&'a rspice_core::netlist::SaveSet>);

impl<'a> DcSweepSaves<'a> {
    fn of(netlist: &'a rspice_core::Netlist) -> Self {
        let whole =
            netlist.reads_every_signal_of(rspice_core::netlist::OutputAnalysisKind::Dc, "dc");
        Self((!whole).then_some(&netlist.saves))
    }

    fn node(&self, name: &str) -> bool {
        self.0
            .is_none_or(|saves| saves.retains_voltage_operand(name))
    }

    fn branch(&self, name: &str) -> bool {
        self.0
            .is_none_or(|saves| saves.selects(&format!("I({name})")))
    }
}

fn retain_dc_quantity_basis(
    evidence: &mut DcSweepEvidence,
    result: &rspice_core::SimulationResult,
    saved: &DcSweepSaves<'_>,
    devices: &[(DcSweepQuantity, Vec<f64>)],
) -> Result<(), SimulationError> {
    let quantities = result
        .node_names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| dc_node_quantity(result, index, name, saved))
        .map(|(quantity, _)| quantity)
        .chain(
            result
                .branch_names
                .iter()
                .filter(|name| saved.branch(name))
                .cloned()
                .map(DcSweepQuantity::BranchCurrent),
        )
        .chain(devices.iter().map(|(quantity, _)| quantity.clone()))
        .collect::<Vec<_>>();
    if evidence.quantities.is_empty() {
        evidence.quantities = quantities;
    } else if evidence.quantities != quantities {
        return Err(SimulationError::SolverError(
            "DC sweep members changed the solved quantity basis".to_owned(),
        ));
    }
    Ok(())
}

/// The values devices report at every point of one traversal that the deck keeps, each with
/// its values in traversal order: a module instance's variable under the name a deck reads it
/// by, `X1:vdiff`, in the units its module states, when the deck names it so, as
/// `@X1[vdiff]`, or keeps everything, as a transient keeps it; and a device's operating-point
/// value the deck saves, `@m1[gm]`. A variable is one only where the instance's module
/// declares it, and a value some point lacks is no curve.
fn dc_device_values(
    saves: &rspice_core::netlist::SaveSet,
    modules: &rspice_core::execution::ModuleVariableUnits,
    results: &[(f64, rspice_core::SimulationResult)],
    reports: &[rspice_core::circuit::DeviceOpReport],
) -> Vec<(DcSweepQuantity, Vec<f64>)> {
    let mut values = Vec::new();
    for (name, series) in rspice_core::execution::dc_sweep_observable_series(results) {
        let Some((instance, variable)) = name.rsplit_once(':') else {
            continue;
        };
        // A deck's own spelling of a variable stands beside the declared one
        // in a point's values: it is the same variable, kept once.
        let Some(unit) = modules
            .units_of(instance, variable)
            .filter(|_| modules.declares(instance, variable))
        else {
            continue;
        };
        if saves.selects_raw_name(&name) || saves.selects_device_param(instance, variable) {
            let unit = unit.to_owned();
            values.push((DcSweepQuantity::DeviceValue { name, unit }, series));
        }
    }
    let Some(first) = reports.first() else {
        return values;
    };
    for entry in &first.entries {
        for (parameter, _) in &entry.params {
            // A module's variable is read above, by its own name.
            if !saves.selects_device_param(&entry.name, parameter)
                || modules.units_of(&entry.name, parameter).is_some()
            {
                continue;
            }
            let series = reports
                .iter()
                .map(|report| {
                    let device = report.entries.iter().find(|at| at.name == entry.name)?;
                    device
                        .params
                        .iter()
                        .find(|(name, _)| name == parameter)
                        .map(|(_, value)| *value)
                })
                .collect::<Option<Vec<_>>>();
            if let Some(series) = series {
                let name = format!("@{}[{parameter}]", entry.name);
                let unit = rspice_results::operating_point::report::device_param_unit(
                    entry.device_kind,
                    parameter,
                )
                .to_owned();
                values.push((DcSweepQuantity::DeviceValue { name, unit }, series));
            }
        }
    }
    values
}

/// Each device value of one member as its curve against the sweep's axis.
fn insert_device_values(
    waveforms: &mut HashMap<String, SampledWaveform>,
    evidence: &DcSweepEvidence,
    devices: Vec<(DcSweepQuantity, Vec<f64>)>,
    member: usize,
    axis: &[f64],
) {
    for (quantity, values) in devices {
        let trace_name = evidence.trace_name(&quantity, member);
        waveforms.insert(
            trace_name.clone(),
            SampledWaveform::new_time_domain_in_unit(
                trace_name,
                axis.to_vec(),
                values,
                quantity.unit(),
            ),
        );
    }
}

fn validate_dc_sweep_results(
    results: &[(f64, rspice_core::SimulationResult)],
    context: &str,
) -> Result<(), SimulationError> {
    let Some((_, first)) = results.first() else {
        return Err(SimulationError::SolverError(format!(
            "{context} produced no solved points"
        )));
    };
    if first.node_names.len() != first.node_voltages.len() {
        return Err(SimulationError::SolverError(format!(
            "{context} reference point has {} node names but {} voltages",
            first.node_names.len(),
            first.node_voltages.len()
        )));
    }
    if first.branch_names.len() != first.branch_currents.len() {
        return Err(SimulationError::SolverError(format!(
            "{context} reference point has {} branch names but {} currents",
            first.branch_names.len(),
            first.branch_currents.len()
        )));
    }
    validate_dc_signal_identities(&first.node_names, &first.branch_names, context)?;
    for (point_index, (axis, point)) in results.iter().enumerate() {
        if !axis.is_finite() {
            return Err(SimulationError::SolverError(format!(
                "{context} point {} has a non-finite sweep coordinate",
                point_index + 1
            )));
        }
        if point.node_names != first.node_names || point.branch_names != first.branch_names {
            return Err(SimulationError::SolverError(format!(
                "{context} point {} changed the solved MNA basis",
                point_index + 1
            )));
        }
        if point.node_voltages.len() != first.node_voltages.len()
            || point.branch_currents.len() != first.branch_currents.len()
        {
            return Err(SimulationError::SolverError(format!(
                "{context} point {} returned an inconsistent solution shape",
                point_index + 1
            )));
        }
        if point
            .node_voltages
            .iter()
            .chain(&point.branch_currents)
            .any(|value| !value.is_finite())
        {
            return Err(SimulationError::SolverError(format!(
                "{context} point {} returned a non-finite solution value",
                point_index + 1
            )));
        }
    }
    Ok(())
}

/// The configuration the operating-point engine is constructed from.
///
/// Separated from [`configured_op_engine`] so it can be read without building
/// an engine. It is the only complete statement of what an `.OP` solve
/// resolves to: the deck's `.OPTIONS` are only the second of four layers, and
/// the two that follow — the accuracy tier and the homotopy choice — assign
/// fields the deck may also have stated. A gate or a ledger that stopped at
/// `resolve_simulation_config` would be reporting a policy no solve uses.
pub(crate) fn resolved_op_config(
    base: &rspice_core::SimulationConfig,
    netlist_options: &rspice_core::netlist::SimulationOptions,
    config: &OpConfig,
) -> rspice_core::SimulationConfig {
    let overrides = rspice_core::SimulationConfigOverrides {
        temperature_kelvin: Some(config.temperature_celsius + 273.15),
        ..Default::default()
    };
    let mut resolved =
        rspice_core::resolve_simulation_config(base, Some(netlist_options), &overrides);
    // The accuracy tier applies last, on top of the fully resolved policy, so
    // "only tightens" is measured against what the reader would otherwise get.
    config.accuracy.solver_policy().apply(&mut resolved);
    // And the homotopy control after the tier, because it is the more
    // specific statement about the same aids.
    config.homotopy.apply(&mut resolved);
    resolved
}

fn configured_op_engine(
    bridge: &EngineBridge,
    netlist: &rspice_core::Netlist,
    config: &OpConfig,
) -> Result<rspice_core::Engine, SimulationError> {
    let resolved = resolved_op_config(bridge.engine.config(), &netlist.options, config);
    // Through the bridge's own engine, not `Engine::try_new_with_resolved_config`:
    // the operating point is the one analysis that records which conductor a
    // failed solve named (`engine/core.rs:1309,1335`,
    // `engine/convergence/solve.rs:163,171,877,1330`), and a freshly
    // constructed engine drops that record with the temporary, leaving
    // `translate_error` nothing to attribute.
    bridge
        .engine
        .try_resolved_with_config(resolved)
        .map_err(|error| SimulationError::InvalidConfig(error.to_string()))
}

fn apply_startup_policy(netlist: &mut rspice_core::Netlist, config: &OpConfig) {
    let keep_ic = !matches!(config.initial_guess, OpInitialGuess::ZeroState)
        && !matches!(
            config.node_initialization,
            OpNodeInitialization::IgnoreIcAndNodeset | OpNodeInitialization::ValidateOnly
        );
    let keep_nodesets = config.initial_guess == OpInitialGuess::Automatic
        && config.node_initialization == OpNodeInitialization::UseIcAndNodeset;

    netlist.retain_startup_kinds(keep_ic, keep_nodesets);
}

fn filter_device_report(
    mut report: rspice_core::circuit::DeviceOpReport,
    config: &OpConfig,
) -> rspice_core::circuit::DeviceOpReport {
    if config.save_device_op == OpSaveDevice::Disabled
        || (config.save_device_op == OpSaveDevice::FinalPointOnly && !config.run_point.is_final())
    {
        report.entries.clear();
    }
    report
}

fn convert_dc_result(
    core_result: &rspice_core::SimulationResult,
    abort: &dyn AbortSignal,
) -> Result<DcOpResult, SimulationError> {
    if core_result.node_names.len() != core_result.node_voltages.len() {
        return Err(SimulationError::SolverError(format!(
            "DC operating point returned {} node names but {} voltages",
            core_result.node_names.len(),
            core_result.node_voltages.len()
        )));
    }
    if core_result.branch_names.len() != core_result.branch_currents.len() {
        return Err(SimulationError::SolverError(format!(
            "DC operating point returned {} branch names but {} currents",
            core_result.branch_names.len(),
            core_result.branch_currents.len()
        )));
    }
    if core_result
        .node_names
        .iter()
        .chain(&core_result.branch_names)
        .any(|name| name.trim().is_empty())
    {
        return Err(SimulationError::SolverError(
            "DC operating point returned an unnamed MNA quantity".to_owned(),
        ));
    }
    validate_dc_signal_identities(
        &core_result.node_names,
        &core_result.branch_names,
        "DC operating point",
    )?;
    if core_result
        .node_voltages
        .iter()
        .chain(&core_result.branch_currents)
        .any(|value| !value.is_finite())
    {
        return Err(SimulationError::SolverError(
            "DC operating point returned a non-finite solution value".to_owned(),
        ));
    }
    let mut result = DcOpResult {
        power: core_result.power.as_ref().map(|power| {
            rspice_results::operating_point::PowerBalance {
                dissipated: power.dissipated,
                largest: power.largest.clone(),
                delivered: power.delivered,
                uncounted: power.uncounted,
            }
        }),
        mna_node_names: core_result.node_names.iter().skip(1).cloned().collect(),
        mna_branch_names: core_result.branch_names.clone(),
        mna_solution: core_result
            .node_voltages
            .iter()
            .skip(1)
            .chain(&core_result.branch_currents)
            .copied()
            .collect(),
        ..Default::default()
    };

    // The MNA vectors above are the solver's own evidence and stay whole: the
    // placeholder row an event-only net owns is part of the system that was
    // solved. What the workspace reads as a voltage is this table, and a net
    // only the event domain resolves has none — publishing the placeholder
    // row here is what put 0 V beside a logic net on the schematic, in the
    // operating-point sheet and in every saved project.
    // A Verilog-A instance's own unknowns are no nets either: a branch the
    // module names reads as its current, and one it never named not at all.
    for (i, &voltage) in core_result.node_voltages.iter().enumerate() {
        ensure_not_aborted(abort)?;
        if i > 0 && core_result.event_only_node_kind(i).is_none() {
            let name = core_result.node_names[i].clone();
            match core_result.instance_unknown(i) {
                None => {
                    if let Some(units) = core_result.potential_units(i) {
                        result.node_units.insert(name.clone(), units.to_owned());
                    }
                    result.node_voltages.insert(name, voltage);
                }
                Some(InstanceUnknown::BranchCurrent) => {
                    result.branch_currents.insert(name, voltage);
                }
                Some(InstanceUnknown::Private) => {}
            }
        }
    }

    for (i, &current) in core_result.branch_currents.iter().enumerate() {
        ensure_not_aborted(abort)?;
        let name = core_result.branch_names[i].clone();
        result.branch_currents.insert(name, current);
    }

    Ok(result)
}

fn validate_dc_signal_identities(
    node_names: &[String],
    branch_names: &[String],
    context: &str,
) -> Result<(), SimulationError> {
    if node_names
        .iter()
        .chain(branch_names)
        .any(|name| name.trim().is_empty())
    {
        return Err(SimulationError::SolverError(format!(
            "{context} returned an unnamed signal"
        )));
    }
    let mut identities = HashSet::with_capacity(node_names.len() + branch_names.len());
    if node_names
        .iter()
        .map(|name| format!("v({})", name.trim().to_ascii_lowercase()))
        .chain(
            branch_names
                .iter()
                .map(|name| format!("i({})", name.trim().to_ascii_lowercase())),
        )
        .any(|identity| !identities.insert(identity))
    {
        return Err(SimulationError::SolverError(format!(
            "{context} returned duplicate signal identities"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod operating_point_contract_tests {
    use super::*;
    use rspice_results::operating_point::OpPreviousState;
    use rspice_simulation_contract::config::AnalysisConfig;
    use rspice_simulation_contract::config::OpInitialGuess;
    use rspice_simulation_contract::config::OpNodeInitialization;
    use rspice_simulation_contract::config::OpRunPointContext;
    use rspice_vocabulary::product::ContentDigest;

    const DIVIDER: &str =
        "divider\nV1 in 0 10\nR1 in out 1k\nR2 out 0 1k\n.ic V(out)=2\n.op\n.end\n";

    /// The workspace's operating-point table drops a net only the event
    /// domain resolves, and keeps the MNA evidence whole.
    ///
    /// The two are different facts. `node_voltages` is what the schematic
    /// annotates, the operating-point sheet lists and a saved project keeps,
    /// so publishing the placeholder row there put 0 V beside a logic net on
    /// every one of those surfaces. `mna_solution` is the solver's own
    /// evidence of the system it solved, placeholder row included, and its
    /// length is checked against the name vectors elsewhere — so it stays
    /// dense.
    #[test]
    fn the_operating_point_table_drops_an_event_only_net_and_keeps_the_mna_evidence() {
        let mut core = rspice_core::SimulationResult::new(2, 0);
        core.node_names = vec!["0".to_owned(), "clk".to_owned(), "out".to_owned()];
        core.node_voltages = vec![0.0, 0.0, 1.25];
        core.set_event_only_nodes(vec![
            None,
            Some(rspice_core::analysis::transient::EventOnlyNetKind::Digital),
            None,
        ]);

        let converted = convert_dc_result(&core, &rspice_core::abort_signal::NoAbort)
            .expect("the conversion succeeds");
        assert!(
            !converted.node_voltages.contains_key("clk"),
            "an event-only net has no operating-point voltage, got {:?}",
            converted.node_voltages
        );
        assert_eq!(converted.node_voltages.get("out"), Some(&1.25));
        assert_eq!(
            converted.mna_solution.len(),
            converted.mna_node_names.len() + converted.mna_branch_names.len(),
            "the MNA evidence stays aligned with its own names"
        );
    }

    /// A thermal net's value is a temperature: the table keeps its kelvin,
    /// and an electrical net keeps volts, the units every table assumes.
    #[test]
    fn the_operating_point_table_keeps_a_thermal_nets_kelvin() {
        let mut core = rspice_core::SimulationResult::new(2, 0);
        core.node_names = vec!["0".to_owned(), "out".to_owned(), "t".to_owned()];
        core.node_voltages = vec![0.0, 1.25, 0.4];
        core.set_potential_units(vec![None, None, Some("K".to_owned())]);

        let converted = convert_dc_result(&core, &rspice_core::abort_signal::NoAbort)
            .expect("the conversion succeeds");
        assert_eq!(converted.node_units.get("t").map(String::as_str), Some("K"));
        assert!(!converted.node_units.contains_key("out"));
        assert_eq!(
            dc_node_quantity(&core, 2, "t", &DcSweepSaves::default()).map(|(_, unit)| unit),
            Some("K")
        );
    }

    /// A DC sweep declares only the quantities it emits a curve for: a net
    /// only the event domain resolves has neither, so a mixed deck's sweep
    /// covers its own basis.
    #[test]
    fn the_dc_sweep_basis_leaves_out_an_event_only_net() {
        let mut core = rspice_core::SimulationResult::new(2, 1);
        core.node_names = vec!["0".to_owned(), "clk".to_owned(), "out".to_owned()];
        core.branch_names = vec!["V1".to_owned()];
        core.set_event_only_nodes(vec![
            None,
            Some(rspice_core::analysis::transient::EventOnlyNetKind::Digital),
            None,
        ]);
        let mut evidence = DcSweepEvidence {
            source: "V1".to_owned(),
            unit: Some("V".to_owned()),
            direction: DcSweepDirection::Ascending,
            quantities: Vec::new(),
            family: DcSweepFamily::Single,
            selection: rspice_results::dc_sweep::DcCurveSelection::All,
        };
        retain_dc_quantity_basis(&mut evidence, &core, &DcSweepSaves::default(), &[])
            .expect("the basis is retained");
        assert_eq!(
            evidence.quantities,
            [
                DcSweepQuantity::NodeVoltage("out".to_owned()),
                DcSweepQuantity::BranchCurrent("V1".to_owned()),
            ]
        );
    }

    /// A Verilog-A instance's own unknowns are no nets: a branch the module
    /// names sweeps as a current, and one it never named not at all.
    #[test]
    fn the_dc_sweep_basis_lists_a_module_branch_as_a_current_and_leaves_out_a_private_unknown() {
        let mut core = rspice_core::SimulationResult::new(3, 1);
        core.node_names = vec![
            "0".to_owned(),
            "out".to_owned(),
            "X1:b".to_owned(),
            "X1:__br1".to_owned(),
        ];
        core.branch_names = vec!["V1".to_owned()];
        core.set_instance_unknowns(vec![
            None,
            None,
            Some(InstanceUnknown::BranchCurrent),
            Some(InstanceUnknown::Private),
        ]);
        let mut evidence = DcSweepEvidence {
            source: "V1".to_owned(),
            unit: Some("V".to_owned()),
            direction: DcSweepDirection::Ascending,
            quantities: Vec::new(),
            family: DcSweepFamily::Single,
            selection: rspice_results::dc_sweep::DcCurveSelection::All,
        };
        retain_dc_quantity_basis(&mut evidence, &core, &DcSweepSaves::default(), &[])
            .expect("the basis is retained");
        assert_eq!(
            evidence.quantities,
            [
                DcSweepQuantity::NodeVoltage("out".to_owned()),
                DcSweepQuantity::BranchCurrent("X1:b".to_owned()),
                DcSweepQuantity::BranchCurrent("V1".to_owned()),
            ]
        );
        assert_eq!(
            dc_node_quantity(&core, 2, "X1:b", &DcSweepSaves::default()).map(|(_, unit)| unit),
            Some("A")
        );
    }

    #[test]
    fn force_ic_reaches_the_ui_as_an_exact_hard_constrained_result() {
        let config = OpConfig {
            node_initialization: OpNodeInitialization::ForceIcValues,
            ..OpConfig::default()
        };
        let result = EngineBridge::new()
            .run(&AnalysisConfig::DcOp(config), DIVIDER)
            .expect("forced OP");
        let output_voltage = result.measurement("V(out)").unwrap();
        let SimulationResult::DcOp(result) = result else {
            panic!("OP result")
        };
        assert!((output_voltage - 2.0).abs() <= 1.0e-10);
        assert_eq!(
            result.mna_solution.len(),
            result.mna_node_names.len() + result.mna_branch_names.len()
        );
        assert!(result.branch_currents.contains_key("V1"));
        assert!(!result.branch_currents.contains_key("I(V1)"));
    }

    #[test]
    fn dc_sweep_retains_branch_currents_with_current_units() {
        let deck = "sweep\nVin in 0 0\nR1 in 0 1k\n.dc Vin 0 1 0.5\n.end\n";
        let result = EngineBridge::new()
            .run(
                &AnalysisConfig::DcSweep(DcSweepConfig {
                    source: "Vin".to_owned(),
                    start: 0.0,
                    stop: 1.0,
                    step: 0.5,
                    ..DcSweepConfig::default()
                }),
                deck,
            )
            .expect("DC sweep");
        let SimulationResult::DcSweep {
            sweep_values,
            waveforms,
            ..
        } = result
        else {
            panic!("DC sweep result")
        };

        assert_eq!(sweep_values, vec![0.0, 0.5, 1.0]);
        let current = waveforms
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("I(Vin)"))
            .map(|(_, waveform)| waveform)
            .expect("source branch current is retained");
        assert_eq!(current.y_unit, "A");
        assert_eq!(current.y_values.len(), sweep_values.len());
        assert!(
            current
                .y_values
                .in_memory()
                .unwrap()
                .iter()
                .all(|value| value.is_finite())
        );
    }

    /// A retracing sweep reports each signal twice, named for the direction it
    /// was travelled, over the one ascending axis every DC trace shares.
    ///
    /// The reverse branch is solved from the turnaround downwards, so its
    /// samples arrive in descending source order and are re-ordered to sit
    /// under that axis. This circuit is linear, so the two branches must agree
    /// point for point — which is exactly what catches the re-ordering being
    /// dropped: an un-reversed reverse branch would descend while the axis
    /// ascends, and the comparison below would fail.
    #[test]
    fn a_bidirectional_sweep_reports_both_branches_against_one_axis() {
        let deck = "retrace\nVin in 0 0\nR1 in out 1k\nR2 out 0 1k\n.dc Vin 0 1 0.5\n.end\n";
        let result = EngineBridge::new()
            .run(
                &AnalysisConfig::DcSweep(DcSweepConfig {
                    source: "Vin".to_owned(),
                    start: 0.0,
                    stop: 1.0,
                    step: 0.5,
                    hysteresis: true,
                    modes: Default::default(),
                    ..DcSweepConfig::default()
                }),
                deck,
            )
            .expect("bidirectional DC sweep");
        let SimulationResult::DcSweep {
            sweep_values,
            waveforms,
            ..
        } = result
        else {
            panic!("DC sweep result")
        };

        // One ascending axis, the forward branch's, not the doubled retrace.
        assert_eq!(sweep_values, vec![0.0, 0.5, 1.0]);

        let trace = |name: &str| {
            waveforms
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, waveform)| waveform)
                .unwrap_or_else(|| {
                    panic!(
                        "{name} is missing; result holds {:?}",
                        waveforms.keys().collect::<Vec<_>>()
                    )
                })
        };
        let forward = trace("V(out) [forward]");
        let reverse = trace("V(out) [reverse]");

        // Both branches span the whole axis, so neither is dropped by the
        // shared-axis length check on the way to a plot.
        assert_eq!(forward.y_values.len(), sweep_values.len());
        assert_eq!(reverse.y_values.len(), sweep_values.len());
        for (forward, reverse) in forward
            .y_values
            .in_memory()
            .unwrap()
            .iter()
            .zip(reverse.y_values.in_memory().unwrap())
        {
            assert!(
                (forward - reverse).abs() <= 1.0e-9,
                "a linear divider must retrace exactly: {forward} vs {reverse}"
            );
        }
        // The divider halves its input, so the forward branch rises with the
        // source. This is what makes the branch comparison above load-bearing.
        assert!((forward.y_values.in_memory().unwrap()[0] - 0.0).abs() <= 1.0e-9);
        assert!((forward.y_values.in_memory().unwrap()[2] - 0.5).abs() <= 1.0e-9);

        // Currents are branched the same way, and keep their unit.
        let current = trace("I(Vin) [reverse]");
        assert_eq!(current.y_unit, "A");
        assert_eq!(current.y_values.len(), sweep_values.len());

        // Every retained curve identifies a branch of the retrace.
        assert!(
            !waveforms
                .keys()
                .any(|name| name.eq_ignore_ascii_case("V(out)")),
            "a retracing sweep names its branches rather than leaving a bare trace"
        );
    }

    #[test]
    fn identity_bound_previous_state_round_trips_into_the_core_seed() {
        let bridge = EngineBridge::new();
        let first = bridge
            .run(&AnalysisConfig::dc_op(), DIVIDER)
            .expect("baseline OP");
        let SimulationResult::DcOp(first) = first else {
            panic!("OP result")
        };
        let effective_source_digest =
            crate::execution_identity::operating_point_effective_source_digest(
                DIVIDER,
                OpRunPointContext::default(),
            );
        let config = OpConfig {
            initial_guess: OpInitialGuess::PreviousConverged,
            node_initialization: OpNodeInitialization::IgnoreIcAndNodeset,
            previous_state: Some(OpPreviousState {
                source_content_digest: effective_source_digest,
                producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
                producer_result_digest: ContentDigest::from_bytes([3; 32]),
                node_names: first.mna_node_names.clone(),
                branch_names: first.mna_branch_names.clone(),
                solution: first.mna_solution.clone(),
            }),
            ..OpConfig::default()
        };
        let second = bridge
            .run(&AnalysisConfig::DcOp(config), DIVIDER)
            .expect("previous-state OP");
        let SimulationResult::DcOp(second) = second else {
            panic!("OP result")
        };
        assert_eq!(second.mna_node_names, first.mna_node_names);
        assert_eq!(second.mna_branch_names, first.mna_branch_names);
        assert_eq!(second.mna_solution.len(), first.mna_solution.len());
    }

    #[test]
    fn compatible_previous_op_maps_identities_and_solves_changed_circuit() {
        use rspice_core::abort_signal::{ImmediateAbort, NoAbort};
        let source = "divider\nV1 in 0 10\nV2 spare 0 3\nR1 in out 1k\nR2 out 0 1k\nR3 spare 0 1k\n.op\n.end\n";
        let bridge = EngineBridge::new();
        let SimulationResult::DcOp(first) = bridge.run(&AnalysisConfig::dc_op(), source).unwrap()
        else {
            panic!("OP")
        };
        let mut previous = OpPreviousState {
            source_content_digest:
                crate::execution_identity::operating_point_effective_source_digest(
                    source,
                    OpRunPointContext::default(),
                ),
            producer_snapshot_digest: ContentDigest::from_bytes([2; 32]),
            producer_result_digest: ContentDigest::from_bytes([3; 32]),
            node_names: first.mna_node_names.clone(),
            branch_names: first.mna_branch_names.clone(),
            solution: first.mna_solution.clone(),
        };
        let nodes = previous.node_names.len();
        previous.node_names.reverse();
        previous.branch_names.reverse();
        previous.solution[..nodes].reverse();
        previous.solution[nodes..].reverse();
        for name in previous
            .node_names
            .iter_mut()
            .chain(&mut previous.branch_names)
        {
            *name = name.to_ascii_lowercase();
        }
        assert_eq!(
            map_previous_op_solution(
                &previous,
                &first.mna_node_names,
                &first.mna_branch_names,
                &NoAbort
            )
            .unwrap(),
            first.mna_solution
        );
        assert!(matches!(
            map_previous_op_solution(
                &previous,
                &first.mna_node_names,
                &first.mna_branch_names,
                &ImmediateAbort
            ),
            Err(SimulationError::Aborted)
        ));
        let config = OpConfig {
            initial_guess: OpInitialGuess::PreviousCompatible,
            node_initialization: OpNodeInitialization::IgnoreIcAndNodeset,
            previous_state: Some(previous.clone()),
            ..Default::default()
        };
        let changed_source = source.replace("R1 in out 1k", "R1 in out 3k");
        let SimulationResult::DcOp(second) = bridge
            .run(&AnalysisConfig::DcOp(config.clone()), &changed_source)
            .unwrap()
        else {
            panic!("OP")
        };
        let voltage = |point: &DcOpResult| {
            *point
                .node_voltages
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("out"))
                .unwrap()
                .1
        };
        assert!((voltage(&first) - 5.0).abs() < 1e-7);
        assert!((voltage(&second) - 2.5).abs() < 1e-7);
        assert_eq!(second.configuration.previous_state, Some(previous.clone()));
        let retained = crate::result_conversion::convert(
            SimulationResult::DcOp(second),
            rspice_results::analysis_type::AnalysisType::DcOp,
            "OP",
            || 0.0,
        );
        let Some(rspice_results::analysis_payload::AnalysisResultPayload::OperatingPoint {
            initial_guess,
            previous_state: Some(evidence),
            ..
        }) = retained.result_payload
        else {
            panic!("retained OP lineage")
        };
        assert_eq!(
            initial_guess,
            rspice_results::operating_point::OperatingPointInitialGuessEvidence::PreviousCompatible
        );
        assert_eq!(
            evidence.source_content_digest,
            previous.source_content_digest
        );
        assert_eq!(
            evidence.producer_snapshot_digest,
            previous.producer_snapshot_digest
        );
        assert_eq!(
            evidence.producer_result_digest,
            previous.producer_result_digest
        );
        let strict = OpConfig {
            initial_guess: OpInitialGuess::PreviousConverged,
            ..config.clone()
        };
        assert!(
            bridge
                .run(&AnalysisConfig::DcOp(strict), &changed_source)
                .unwrap_err()
                .to_string()
                .contains("different effective PVT source")
        );
        for (source, diagnostic) in [
            (
                changed_source.replace("V2 spare", "V3 spare"),
                "identities changed",
            ),
            (
                changed_source.replace(".end", "R4 added 0 1k\n.end"),
                "dimensions changed",
            ),
        ] {
            assert!(
                bridge
                    .run(&AnalysisConfig::DcOp(config.clone()), &source)
                    .unwrap_err()
                    .to_string()
                    .contains(diagnostic)
            );
        }
    }

    #[test]
    fn final_point_only_drops_nonfinal_reports_and_keeps_the_final_report() {
        let deck = "diode\nV1 in 0 0.7\nD1 in 0 DTEST\n.model DTEST D\n.op\n.end\n";
        let run = |run_point| {
            let config = OpConfig {
                save_device_op: OpSaveDevice::FinalPointOnly,
                run_point,
                ..OpConfig::default()
            };
            EngineBridge::new()
                .run(&AnalysisConfig::DcOp(config), deck)
                .expect("OP")
        };
        let SimulationResult::DcOp(nonfinal) = run(OpRunPointContext {
            index: 0,
            count: 2,
            ..OpRunPointContext::default()
        }) else {
            panic!("OP result")
        };
        let SimulationResult::DcOp(final_point) = run(OpRunPointContext {
            index: 1,
            count: 2,
            ..OpRunPointContext::default()
        }) else {
            panic!("OP result")
        };
        assert!(nonfinal.device_report.is_none());
        assert!(final_point.device_report.is_some());
    }
}
