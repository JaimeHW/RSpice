//! Safe operating area checks.
//!
//! Compares simulated device stress against the configured limits,
//! and reports every violation with the instance and the margin.

use super::normalize_voltage_signal_name;
use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted, poll_periodically};
use crate::soa_duration::finalize_soa_durations;
use rspice_core::Value;
use rspice_core::abort_signal::AbortSignal;
#[cfg(test)]
use rspice_core::abort_signal::NoAbort;
use rspice_core::netlist::{Element, ElementKind};
use rspice_results::safety::{
    SoADefinition, SoAEvaluation, SoALimit, SoAManager, SoAParameter, SoAViolation, SoaVoltageBasis,
};
use std::collections::HashMap;

mod model_ratings;
mod observation;
mod probes;
mod reporting;
mod rules;
#[cfg(test)]
mod rules_tests;
mod terminals;
pub use observation::SoaObservationConfig;
pub use rules::SoaRuleConfig;

/// Configuration for SOA analysis.
#[derive(Debug, Clone)]
pub struct SoaRunConfig {
    /// Import authored native model voltage limits before applying scoped rules.
    pub import_model_voltage_ratings: bool,
    pub observation: SoaObservationConfig,
    pub rules: Vec<SoaRuleConfig>,
    /// Transient stop time.
    pub stop_time: Value,
    /// Transient step time.
    pub step_time: Value,
    /// Enable Vgs limit checks.
    pub check_vgs_max: bool,
    /// Maximum allowed Vgs magnitude.
    pub max_vgs: Value,
    /// Enable Vds limit checks.
    pub check_vds_max: bool,
    /// Maximum allowed Vds magnitude.
    pub max_vds: Value,
    /// Enable Vbe limit checks.
    pub check_vbe_max: bool,
    /// Maximum allowed Vbe magnitude.
    pub max_vbe: Value,
    /// Enable Vce limit checks.
    pub check_vce_max: bool,
    /// Maximum allowed Vce magnitude.
    pub max_vce: Value,
}

impl Default for SoaRunConfig {
    fn default() -> Self {
        Self {
            observation: SoaObservationConfig::default(),
            rules: Vec::new(),
            import_model_voltage_ratings: false,
            stop_time: 1e-6,
            step_time: 1e-9,
            check_vgs_max: true,
            max_vgs: 1.8,
            check_vds_max: true,
            max_vds: 3.3,
            check_vbe_max: true,
            max_vbe: 0.9,
            check_vce_max: true,
            max_vce: 5.0,
        }
    }
}

impl SoaRunConfig {
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.observation.validate(self.stop_time)?;
        for rule in &self.rules {
            rule.validate()?;
            if let Some(curve) = &rule.current_envelope {
                curve.validate_window(self.observation.start_time, self.stop_time)?;
            }
        }
        if !self.stop_time.is_finite() || self.stop_time <= 0.0 {
            return Err("SOA stop_time must be finite and > 0".to_string());
        }
        if !self.step_time.is_finite() || self.step_time <= 0.0 {
            return Err("SOA step_time must be finite and > 0".to_string());
        }
        if self.step_time > self.stop_time {
            return Err("SOA step_time must be <= stop_time".to_string());
        }
        if !self.import_model_voltage_ratings
            && self.rules.is_empty()
            && !self.check_vgs_max
            && !self.check_vds_max
            && !self.check_vbe_max
            && !self.check_vce_max
        {
            return Err("SOA requires at least one enabled check".to_string());
        }
        if self.check_vgs_max && (!self.max_vgs.is_finite() || self.max_vgs <= 0.0) {
            return Err("SOA max_vgs must be finite and > 0 when enabled".to_string());
        }
        if self.check_vds_max && (!self.max_vds.is_finite() || self.max_vds <= 0.0) {
            return Err("SOA max_vds must be finite and > 0 when enabled".to_string());
        }
        if self.check_vbe_max && (!self.max_vbe.is_finite() || self.max_vbe <= 0.0) {
            return Err("SOA max_vbe must be finite and > 0 when enabled".to_string());
        }
        if self.check_vce_max && (!self.max_vce.is_finite() || self.max_vce <= 0.0) {
            return Err("SOA max_vce must be finite and > 0 when enabled".to_string());
        }
        Ok(())
    }
}

impl From<rspice_simulation_contract::soa_draft::SoaConfig> for SoaRunConfig {
    fn from(config: rspice_simulation_contract::soa_draft::SoaConfig) -> Self {
        let rspice_simulation_contract::soa_draft::SoaConfig {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        } = config;
        Self {
            import_model_voltage_ratings,
            observation,
            rules,
            stop_time,
            step_time,
            check_vgs_max,
            max_vgs,
            check_vds_max,
            max_vds,
            check_vbe_max,
            max_vbe,
            check_vce_max,
            max_vce,
        }
    }
}

/// The complete sampled stress magnitude behind one evaluated rule.
#[derive(Debug, Clone)]
pub struct SoaStressTrace {
    pub envelope: Option<rspice_results::safety::SoaEnvelopeSamples>,
    pub derating: Option<rspice_results::safety::SoaDeratingSamples>,
    /// Device the rule constrains.
    pub device_id: String,
    /// Stressed parameter.
    pub parameter: SoAParameter,
    /// One magnitude per transient sample, aligned with [`SoaData::time`].
    pub values: Vec<Value>,
    /// Unit the rule is expressed in.
    pub unit: String,
}

/// SOA analysis output.
#[derive(Debug, Clone)]
pub struct SoaData {
    pub reporting: Option<rspice_core::analysis::transient::TransientOutputProjection>,
    pub convergence:
        Option<std::sync::Arc<rspice_results::convergence_quality::TransientConvergenceEvidence>>,
    /// Transient time vector.
    pub time: Vec<Value>,
    /// Cumulative violation count over time.
    pub violation_count: Vec<Value>,
    /// Collected violations.
    pub violations: Vec<SoAViolation>,
    /// Complete worst-point evidence for every evaluated device rule.
    pub evaluations: Vec<SoAEvaluation>,
    /// Retained stress history per rule, in `evaluations` order.
    ///
    /// A rule appears here only when it was sampled at every retained time
    /// point, so a trace can always be drawn against the full time axis.
    pub stress_history: Vec<SoaStressTrace>,
}

/// Execute SOA under the caller's source, cancellation, and resource policy.
pub fn run_soa_analysis_with_context(
    netlist_text: &str,
    config: &SoaRunConfig,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<SoaData> {
    let abort = context.abort;
    ensure_not_aborted(abort)?;
    config.validate().map_err(ServiceRunError::Failure)?;
    let mut netlist = context.parse(netlist_text)?;
    let engine = rspice_core::engine::Engine::new(context.engine_config(&netlist));
    let Some(mut watch) = SoaWatch::resolve(&netlist, config, context.limits, &engine, abort)?
    else {
        return Err(ServiceRunError::Failure(
            "SOA analysis found no semiconductor device with an applicable enabled rule"
                .to_string(),
        ));
    };
    watch.observe(&mut netlist, config, SoaSaves::Own, abort)?;

    // The outer SOA analysis owns reporting. Its internal transient must retain
    // every accepted sample and must not require an authored .TRAN directive.
    let reporting_options = netlist.options.clone();
    netlist.options.output_interval_schedule = None;
    netlist.options.output_time_points.clear();
    let result = engine
        .run_tran_with_startup_mode_and_abort(
            &netlist,
            config.stop_time,
            config
                .observation
                .max_step
                .map_or(config.step_time, |step| step.min(config.step_time)),
            rspice_core::engine::TransientStartupMode::from_uic(
                config.observation.use_initial_conditions,
            ),
            abort,
        )
        .map_err(|error| ServiceRunError::from_core("SOA transient error", error))?;
    // Solver quality describes the full source solve, including startup.
    let convergence = rspice_results::convergence_quality::TransientConvergenceEvidence::capture(
        engine.convergence_quality(),
        &result.time,
        abort,
    )
    .map_err(ServiceRunError::from)?;
    let mut data = watch.evaluate(
        &result,
        config,
        netlist.ground_policy(),
        &reporting_options,
        engine.config().resource_limits,
        abort,
    )?;
    data.convergence = Some(std::sync::Arc::new(convergence));
    Ok(data)
}

/// What an SOA check keeps of the deck's own output selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoaSaves {
    /// The analysis of its own: the check's observations are all it keeps.
    Own,
    /// A check riding on a transient: the transient keeps what it saves.
    Alongside,
}

/// The devices one SOA check judges, resolved against the deck it reads.
///
/// The check is resolved before its transient solves, adds what it reads to
/// that deck, and judges the transient's accepted samples once it has
/// solved, so a transient carrying limits solves once for both.
pub(crate) struct SoaWatch {
    elements: Vec<Element>,
    resolved: Vec<(usize, SoADefinition)>,
    layouts: terminals::TerminalLayouts,
    manager: SoAManager,
    registered_rules: usize,
    current_probes: probes::CurrentProbes,
    /// The probes' nodes and currents, which name no signal of the deck.
    probe_signals: Vec<String>,
}

impl SoaWatch {
    /// Resolve `config`'s rules against the devices of `netlist`'s expanded
    /// hierarchy. `None` when no device in it has a rule that applies.
    pub(crate) fn resolve(
        netlist: &rspice_core::Netlist,
        config: &SoaRunConfig,
        limits: rspice_core::ResourceLimits,
        engine: &rspice_core::engine::Engine,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<Option<Self>> {
        // The solver evaluates the expanded hierarchy. Register and observe those
        // same concrete instances, including devices inside PDK subcircuits.
        let flattened = rspice_core::netlist::flatten_netlist_with_models_config_with_abort(
            netlist,
            rspice_core::netlist::FlattenerConfig {
                max_depth: limits.max_hierarchy_depth,
                max_elements: limits.max_flattened_elements,
                ..Default::default()
            },
            abort,
        )
        .map_err(|error| match error {
            rspice_core::netlist::ParseWithAbortError::Aborted => ServiceRunError::Aborted,
            rspice_core::netlist::ParseWithAbortError::Parse(
                rspice_core::netlist::ParseError::ResourceLimit(error),
            ) => ServiceRunError::ResourceLimit(error),
            rspice_core::netlist::ParseWithAbortError::Parse(error) => {
                ServiceRunError::Failure(format!("SOA hierarchy error: {error}"))
            }
        })?;
        config
            .observation
            .validate_selection(&flattened.elements)
            .map_err(ServiceRunError::Failure)?;
        let (layouts, model_limits) =
            terminals::resolve(netlist, &flattened.elements, config, engine, abort)?;
        let mut manager = SoAManager::with_thresholds(config.observation.thresholds)
            .map_err(ServiceRunError::Failure)?;
        let resolved = rules::resolve(&flattened.elements, config, &layouts, &model_limits, abort)?;
        let registered_rules: usize = resolved
            .iter()
            .map(|(_, definition)| definition.limits.len())
            .sum();
        for (element_index, definition) in &resolved {
            manager
                .register_device(
                    flattened.elements[*element_index].name.clone(),
                    definition.clone(),
                )
                .map_err(ServiceRunError::Failure)?;
        }
        if registered_rules == 0 {
            return Ok(None);
        }
        Ok(Some(Self {
            elements: flattened.elements,
            resolved,
            layouts,
            manager,
            registered_rules,
            current_probes: HashMap::new(),
            probe_signals: Vec::new(),
        }))
    }

    /// Add to `netlist` what the check reads: each checked device's terminal
    /// voltages, the device quantities its rules observe, and a probe on each
    /// terminal whose current a rule limits.
    pub(crate) fn observe(
        &mut self,
        netlist: &mut rspice_core::Netlist,
        config: &SoaRunConfig,
        saves: SoaSaves,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<()> {
        // Checking a device requires its terminal observations. The analysis of
        // its own keeps nothing else; a transient keeps what it saves, and a
        // transient that keeps everything already keeps every terminal.
        let keeps_everything = match saves {
            SoaSaves::Own => {
                netlist.saves.signals.clear();
                false
            }
            SoaSaves::Alongside => netlist.saves.keeps_everything(),
        };
        let authored = netlist.saves.signals.len();
        if !keeps_everything {
            for node in self
                .elements
                .iter()
                .filter(|element| config.observation.includes(element))
                .flat_map(|element| element.nodes.iter())
            {
                if matches!(saves, SoaSaves::Own) || !netlist.saves.retains_voltage_operand(node) {
                    netlist
                        .saves
                        .signals
                        .push(rspice_core::netlist::SaveSignal::Voltage(node.clone()));
                }
            }
        }
        for (index, definition) in &self.resolved {
            for limit in &definition.limits {
                for parameter in [
                    rules::observation_parameter(limit),
                    limit.power_derating.map(|_| "temp"),
                ]
                .into_iter()
                .flatten()
                {
                    let signal = rspice_core::netlist::SaveSignal::DeviceParam {
                        device: self.elements[*index].name.clone(),
                        param: parameter.into(),
                    };
                    if !netlist.saves.signals.contains(&signal) {
                        netlist.saves.signals.push(signal);
                    }
                }
            }
        }
        let (current_probes, probe_signals) = probes::register(
            netlist,
            &self.elements,
            &self.resolved,
            &self.layouts,
            abort,
        )?;
        // A transient that kept everything still does once it names what the
        // check reads.
        if keeps_everything && authored == 0 && !netlist.saves.signals.is_empty() {
            netlist
                .saves
                .signals
                .insert(0, rspice_core::netlist::SaveSignal::All);
        }
        self.probe_signals = probe_signals;
        self.current_probes = current_probes;
        Ok(())
    }

    /// The signals the check's probes add, which a transient's own result
    /// does not show.
    pub(crate) fn probe_signals(&self) -> &[String] {
        &self.probe_signals
    }

    /// Judge every rule over `result`'s accepted samples from the observation
    /// start on.
    pub(crate) fn evaluate(
        self,
        result: &rspice_core::engine::TransientResult,
        config: &SoaRunConfig,
        ground: rspice_core::netlist::GroundPolicy,
        reporting_options: &rspice_core::netlist::SimulationOptions,
        limits: rspice_core::ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<SoaData> {
        let SoaWatch {
            elements,
            resolved,
            layouts,
            mut manager,
            registered_rules,
            current_probes,
            probe_signals: _,
        } = self;
        if result.time.is_empty()
            || result.node_names.len() != result.voltages.len()
            || result.time.iter().enumerate().any(|(index, time)| {
                !time.is_finite() || (index > 0 && *time <= result.time[index - 1])
            })
        {
            return Err(ServiceRunError::Failure(
                "Transient engine returned an empty, non-finite, or non-increasing time axis"
                    .to_owned(),
            ));
        }
        // Stress traces and violation records can outnumber the transient's own
        // outputs. Reserve their worst-case scalar footprint before constructing
        // any per-rule histories, including the axes used by retained waveforms.
        let channels = resolved
            .iter()
            .flat_map(|(_, definition)| &definition.limits)
            .fold(1usize, |count, limit| {
                count.saturating_add(
                    1 + 2 * usize::from(limit.current_envelope.is_some())
                        + 2 * usize::from(limit.power_derating.is_some()),
                )
            });
        let first = result
            .time
            .partition_point(|time| *time < config.observation.start_time);
        let history_budget = reporting::HistoryBudget::reserve(
            result.time.len() - first,
            channels,
            registered_rules,
            limits,
        )?;
        if first == result.time.len() {
            return Err(ServiceRunError::Failure(
                "SOA observation window contains no accepted samples".into(),
            ));
        }
        let mut observations = HashMap::new();
        for (element_index, definition) in &resolved {
            let element = &elements[*element_index];
            let requests = definition
                .limits
                .iter()
                .map(|limit| {
                    (
                        limit.parameter,
                        limit.voltage_basis,
                        rules::observation_parameter(limit),
                    )
                })
                .chain(
                    definition
                        .limits
                        .iter()
                        .any(|limit| limit.power_derating.is_some())
                        .then_some((
                            SoAParameter::Temp,
                            SoaVoltageBasis::ExternalTerminals,
                            Some("temp"),
                        )),
                );
            for (parameter, basis, device_parameter) in requests {
                let key = (*element_index, parameter.base_parameter(), basis);
                if observations.contains_key(&key) {
                    continue;
                }
                let samples = if let Some(source) =
                    current_probes.get(&(*element_index, parameter.base_parameter()))
                {
                    Some(result.try_branch_current_waveform_named(source).ok_or_else(||
                        ServiceRunError::Failure(format!(
                            "SOA requires total terminal current {}({}); the solver returned no trace",
                            parameter.stress_code(), element.name
                        ))
                    )?)
                } else if let Some(parameter) = device_parameter {
                    Some(result.try_device_op_waveform_named(&element.name, parameter)
                        .ok_or_else(|| ServiceRunError::Failure(format!(
                            "SOA requires accepted device observation {}({}); the device returned no trace",
                            parameter, element.name
                        )))?)
                } else {
                    None
                };
                if let Some(samples) = samples {
                    ensure_not_aborted(abort)?;
                    if samples.len() != result.time.len() {
                        return Err(ServiceRunError::Failure(format!(
                            "SOA device observation for '{}' has incomplete sample coverage",
                            element.name
                        )));
                    }
                    let mut values = Vec::with_capacity(samples.len());
                    for (index, sample) in samples.iter().copied().enumerate() {
                        poll_periodically(abort, index)?;
                        if !sample.is_finite() {
                            return Err(ServiceRunError::Failure(format!(
                                "SOA device observation for '{}' contains a non-finite sample",
                                element.name
                            )));
                        }
                        let sample = if parameter == SoAParameter::Temp {
                            let kelvin = rspice_core::constants::celsius_to_kelvin(sample);
                            if !kelvin.is_finite() || kelvin <= 0.0 {
                                return Err(ServiceRunError::Failure(format!(
                                    "SOA temperature for '{}' must be above absolute zero",
                                    element.name
                                )));
                            }
                            kelvin
                        } else {
                            sample
                        };
                        values.push(sample);
                    }
                    observations.insert(key, values);
                }
            }
        }
        let mut seen_names = std::collections::HashSet::with_capacity(result.node_names.len());
        let mut voltages = Vec::with_capacity(result.node_names.len());
        for (name, samples) in result.node_names.iter().zip(&result.voltages) {
            ensure_not_aborted(abort)?;
            let normalized = name.trim().to_ascii_lowercase();
            if normalized.is_empty() || !seen_names.insert(normalized) {
                return Err(ServiceRunError::Failure(
                    "Transient engine returned an empty or duplicate node identity".to_owned(),
                ));
            }
            if samples.is_empty() {
                continue;
            }
            if samples.len() != result.time.len() {
                return Err(ServiceRunError::Failure(format!(
                    "Transient node '{name}' returned an invalid sample vector"
                )));
            }
            if name == "0" || name.eq_ignore_ascii_case("gnd") {
                continue;
            }
            voltages.push((format!("V({name})"), &samples[first..]));
        }
        let window = result.time[first..].to_vec();
        let node_waveforms = build_transient_node_lookup(
            voltages
                .iter()
                .map(|(name, values)| (name.as_str(), *values)),
            window.len(),
            abort,
        )?;
        let mut violation_count = Vec::with_capacity(window.len());

        for (idx, &time) in window.iter().enumerate() {
            poll_periodically(abort, idx)?;
            let mut values: HashMap<String, HashMap<SoAParameter, Value>> = HashMap::new();
            let mut curve_voltages = HashMap::new();

            for (element_index, definition) in &resolved {
                poll_periodically(abort, *element_index)?;
                let element = &elements[*element_index];
                let mut device_values = HashMap::new();
                for limit in &definition.limits {
                    let value = if limit.voltage_basis == SoaVoltageBasis::ExternalTerminals
                        && let Some((positive, reference)) = rules::terminal_pair(
                            limit.parameter,
                            layouts.get(&element.name).copied(),
                        ) {
                        if element.nodes.len() <= positive.max(reference) {
                            return Err(ServiceRunError::Failure(format!(
                                "SOA device '{}' has an incomplete terminal basis",
                                element.name
                            )));
                        }
                        sample_node_waveform(
                            &node_waveforms,
                            ground,
                            &element.nodes[positive],
                            idx,
                        )? - sample_node_waveform(
                            &node_waveforms,
                            ground,
                            &element.nodes[reference],
                            idx,
                        )?
                    } else {
                        observations
                            .get(&(
                                *element_index,
                                limit.parameter.base_parameter(),
                                limit.voltage_basis,
                            ))
                            .and_then(|trace| trace.get(idx + first))
                            .copied()
                            .ok_or_else(|| {
                                ServiceRunError::Failure(format!(
                                    "SOA device rule for '{}' is missing an accepted sample",
                                    element.name
                                ))
                            })?
                    };
                    if !value.is_finite() {
                        return Err(ServiceRunError::Failure(format!(
                            "SOA {}({}) is non-finite",
                            limit.parameter.stress_code(),
                            element.name
                        )));
                    }
                    device_values.insert(limit.parameter, limit.parameter.measured_stress(value));
                }
                for limit in &definition.limits {
                    if limit.current_envelope.is_some() {
                        let parameter =
                            rspice_results::safety::SoaCurrentEnvelope::voltage_parameter(
                                limit.parameter,
                            )
                            .ok_or_else(|| {
                                ServiceRunError::Failure("Invalid SOA curve current".into())
                            })?;
                        let (positive, negative) =
                            rules::terminal_pair(parameter, layouts.get(&element.name).copied())
                                .ok_or_else(|| {
                                    ServiceRunError::Failure(
                                        "SOA current curve has no voltage terminal pair".into(),
                                    )
                                })?;
                        let voltage = sample_node_waveform(
                            &node_waveforms,
                            ground,
                            &element.nodes[positive],
                            idx,
                        )? - sample_node_waveform(
                            &node_waveforms,
                            ground,
                            &element.nodes[negative],
                            idx,
                        )?;
                        curve_voltages
                            .insert((element.name.clone(), limit.parameter), voltage.abs());
                    }
                }
                if definition
                    .limits
                    .iter()
                    .any(|limit| limit.power_derating.is_some())
                {
                    let temperature = observations
                        .get(&(
                            *element_index,
                            SoAParameter::Temp,
                            SoaVoltageBasis::ExternalTerminals,
                        ))
                        .and_then(|trace| trace.get(idx + first))
                        .copied()
                        .ok_or_else(|| {
                            ServiceRunError::Failure(format!(
                                "SOA derating for '{}' is missing an accepted temperature",
                                element.name
                            ))
                        })?;
                    device_values.insert(SoAParameter::Temp, temperature);
                }
                values.insert(element.name.clone(), device_values);
            }

            manager
                .check_point_with_curve_voltages(time, &values, &curve_voltages)
                .map_err(ServiceRunError::Failure)?;
            violation_count.push(manager.violations().len() as Value);
        }

        if finalize_soa_durations(&mut manager, &window, abort)
            .map_err(|error| ServiceRunError::from_core("SOA duration qualification", error))?
        {
            violation_count.fill(0.0);
            for (index, event) in manager.violations().iter().enumerate() {
                poll_periodically(abort, index)?;
                let sample = window
                    .binary_search_by(|value| value.total_cmp(&event.time))
                    .map_err(|_| {
                        ServiceRunError::Failure("SOA event has no exact sampled time".into())
                    })?;
                violation_count[sample] += 1.0;
            }
            for index in 1..violation_count.len() {
                poll_periodically(abort, index)?;
                violation_count[index] += violation_count[index - 1];
            }
        }
        let mut violations = Vec::with_capacity(manager.violations().len());
        for (violation_index, violation) in manager.violations().iter().enumerate() {
            poll_periodically(abort, violation_index)?;
            violations.push(violation.clone());
        }
        let mut evaluations = manager.evaluations().cloned().collect::<Vec<_>>();
        evaluations.sort_by(|left, right| {
            left.device_id
                .cmp(&right.device_id)
                .then_with(|| left.parameter.cmp(&right.parameter))
        });
        if evaluations.len() != registered_rules {
            return Err(ServiceRunError::Failure(format!(
                "SOA evaluated {} rules after registering {registered_rules}",
                evaluations.len()
            )));
        }
        let sample_count = window.len();
        let mut stress_history = Vec::with_capacity(evaluations.len());
        for (evaluation_index, evaluation) in evaluations.iter().enumerate() {
            poll_periodically(abort, evaluation_index)?;
            let values = manager
                .stress_history(&evaluation.device_id, evaluation.parameter)
                .ok_or_else(|| {
                    ServiceRunError::Failure(format!(
                        "SOA is missing stress history for '{}:{:?}'",
                        evaluation.device_id, evaluation.parameter
                    ))
                })?;
            if values.len() != sample_count {
                return Err(ServiceRunError::Failure(format!(
                    "SOA stress history for '{}:{:?}' has {} samples; expected {sample_count}",
                    evaluation.device_id,
                    evaluation.parameter,
                    values.len()
                )));
            }
            let derating = manager
                .derating_history(&evaluation.device_id, evaluation.parameter)
                .cloned();
            if derating.as_ref().is_some_and(|history| {
                history.limits_w.len() != sample_count
                    || history.temperatures_kelvin.len() != sample_count
            }) {
                return Err(ServiceRunError::Failure(
                    "SOA derating history has incomplete sample coverage".into(),
                ));
            }
            stress_history.push(SoaStressTrace {
                envelope: manager
                    .envelope_history(&evaluation.device_id, evaluation.parameter)
                    .cloned(),
                derating,
                device_id: evaluation.device_id.clone(),
                parameter: evaluation.parameter,
                values: values.to_vec(),
                unit: evaluation.unit.clone(),
            });
        }
        ensure_not_aborted(abort)?;
        let reporting = reporting::projection(
            &window,
            reporting_options,
            config.observation.start_time,
            limits,
            history_budget,
            abort,
        )?;
        Ok(SoaData {
            reporting,
            convergence: None,
            time: window,
            violation_count,
            violations,
            evaluations,
            stress_history,
        })
    }
}

fn build_transient_node_lookup<'a>(
    voltages: impl ExactSizeIterator<Item = (&'a str, &'a [Value])>,
    expected_samples: usize,
    abort: &dyn AbortSignal,
) -> ServiceRunResult<HashMap<String, Vec<Value>>> {
    let mut map = HashMap::with_capacity(voltages.len() + 2);
    for (trace_index, (name, values)) in voltages.enumerate() {
        poll_periodically(abort, trace_index)?;
        if values.len() != expected_samples {
            return Err(ServiceRunError::Failure(format!(
                "SOA voltage trace '{}' has {} samples; expected {expected_samples}",
                name,
                values.len()
            )));
        }
        let mut copied_values = Vec::with_capacity(values.len());
        for (sample_index, value) in values.iter().copied().enumerate() {
            poll_periodically(abort, sample_index)?;
            if !value.is_finite() {
                return Err(ServiceRunError::Failure(format!(
                    "SOA voltage trace '{name}' contains a non-finite sample at index {sample_index}"
                )));
            }
            copied_values.push(value);
        }
        let key = normalize_voltage_signal_name(name);
        if map.insert(key.clone(), copied_values).is_some() {
            return Err(ServiceRunError::Failure(format!(
                "SOA solver returned duplicate voltage trace '{key}'"
            )));
        }
    }
    ensure_not_aborted(abort)?;
    Ok(map)
}

/// A terminal's voltage at sample `idx`: zero on node 0 as the deck's dialect
/// names it, the retained trace everywhere else — `GND` included, where the
/// dialect keeps it as a node of its own.
fn sample_node_waveform(
    waveforms: &HashMap<String, Vec<Value>>,
    ground: rspice_core::netlist::GroundPolicy,
    node_name: &str,
    idx: usize,
) -> ServiceRunResult<Value> {
    if ground.is_ground(node_name) {
        return Ok(0.0);
    }
    let key = node_name.trim().to_ascii_uppercase();
    waveforms
        .get(&key)
        .and_then(|values| values.get(idx).copied())
        .ok_or_else(|| {
            ServiceRunError::Failure(format!(
                "SOA solver did not retain required node '{node_name}' sample {idx}"
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::test_entry::ctx;
    use super::*;

    struct AbortOnPoll {
        abort_on: usize,
        polls: AtomicUsize,
    }

    impl AbortOnPoll {
        fn new(abort_on: usize) -> Self {
            Self {
                abort_on,
                polls: AtomicUsize::new(0),
            }
        }
    }

    impl AbortSignal for AbortOnPoll {
        fn is_aborted(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) + 1 >= self.abort_on
        }
    }

    #[test]
    fn soa_honors_early_abort_before_invalid_input() {
        let abort = AbortOnPoll::new(1);
        let result =
            run_soa_analysis_with_context("invalid", &SoaRunConfig::default(), ctx(&abort));

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
    }

    #[test]
    fn soa_reserves_derived_histories_before_the_checker_allocates_them() {
        let deck = "SOA budget\nVg g 0 1\nVd d 0 1\nM1 d g 0 0 NM\n.model NM NMOS LEVEL=1\n.end\n";
        let config = SoaRunConfig {
            stop_time: 1e-6,
            step_time: 1e-7,
            ..Default::default()
        };
        let context = ctx(&NoAbort);
        let full = run_soa_analysis_with_context(deck, &config, context).unwrap();
        assert_eq!(full.stress_history.len(), 2);
        // Two stress columns plus the count column need two scalars apiece
        // for their retained time/value pairs, one common axis, and up to
        // two three-scalar event records per sample: 13 values per point.
        let mut limits = context.limits;
        limits.max_result_values = full.time.len() * 12;
        let error = run_soa_analysis_with_context(
            deck,
            &config,
            super::super::ServiceContext { limits, ..context },
        )
        .unwrap_err();
        let ServiceRunError::ResourceLimit(error) = error else {
            panic!("expected derived history budget refusal, got {error:?}");
        };
        assert_eq!(error.resource, rspice_core::ResourceKind::ResultValues);
        assert_eq!(error.requested, full.time.len() * 13);
        assert_eq!(error.limit, limits.max_result_values);
    }

    #[test]
    fn convergence_soa_retains_the_underlying_transient_quality() {
        let result = run_soa_analysis_with_context(
            "SOA convergence\nVg g 0 1\nVd d 0 1\nM1 d g 0 0 NM\n.model NM NMOS LEVEL=1\n.end\n",
            &SoaRunConfig {
                stop_time: 1e-6,
                step_time: 1e-7,
                ..Default::default()
            },
            ctx(&NoAbort),
        )
        .unwrap();
        let quality = result
            .convergence
            .as_ref()
            .expect("SOA retains solver quality");
        quality.validate().unwrap();
        let basis = quality.transient.time_basis.as_ref().unwrap();
        assert_eq!(basis.sample_count, result.time.len() as u64);
        assert_eq!(basis.start_s, result.time[0]);
        assert_eq!(basis.stop_s, *result.time.last().unwrap());
        assert!(!result.evaluations.is_empty());
    }

    #[test]
    fn soa_evaluates_each_concrete_device_inside_nested_subcircuits() {
        let deck = "Nested SOA\nVd d 0 1.5\nVlow low 0 0.5\nVhigh high 0 2.5\nXlow d low cell\nXhigh d high cell\n.subckt cell drain gate\nXinner drain gate inner\n.ends cell\n.subckt inner d g\nM1 d g 0 0 NM\n.model NM NMOS LEVEL=1\n.ends inner\n.end\n";
        let result = run_soa_analysis_with_context(
            deck,
            &SoaRunConfig {
                stop_time: 1e-8,
                step_time: 1e-9,
                ..Default::default()
            },
            ctx(&NoAbort),
        )
        .unwrap();
        assert_eq!(result.evaluations.len(), 4);
        let mut gates = result
            .evaluations
            .iter()
            .filter(|rule| rule.parameter == SoAParameter::Vgs)
            .collect::<Vec<_>>();
        gates.sort_by(|a, b| a.worst_actual_value.total_cmp(&b.worst_actual_value));
        assert_eq!(gates.len(), 2);
        assert_ne!(gates[0].device_id, gates[1].device_id);
        assert!((gates[0].worst_actual_value - 0.5).abs() < 1e-10);
        assert!((gates[1].worst_actual_value - 2.5).abs() < 1e-10);
        assert_eq!(
            gates[0].verdict,
            rspice_results::safety::SoARuleVerdict::Pass
        );
        assert_eq!(
            gates[1].verdict,
            rspice_results::safety::SoARuleVerdict::Critical
        );
        assert!(
            result
                .evaluations
                .iter()
                .all(|rule| rule.sample_count == result.time.len() as u64)
        );
    }

    #[test]
    fn soa_observation_window_excludes_startup_stress_and_honors_step_bound() {
        let deck = "Window SOA\nVg g 0 PWL(0 3 0.4u 3 0.5u 1 1u 1)\nVd d 0 1\nM1 d g 0 0 NM\n.model NM NMOS LEVEL=1\n.save V(d)\n.end\n";
        let config = SoaRunConfig {
            stop_time: 1e-6,
            step_time: 1e-7,
            ..Default::default()
        };
        let full = run_soa_analysis_with_context(deck, &config, ctx(&NoAbort)).unwrap();
        assert!(
            full.evaluations
                .iter()
                .any(|rule| rule.parameter == SoAParameter::Vgs && rule.worst_actual_value > 2.9)
        );
        let selected = run_soa_analysis_with_context(
            deck,
            &SoaRunConfig {
                observation: SoaObservationConfig {
                    start_time: 0.75e-6,
                    max_step: Some(1e-8),
                    ..Default::default()
                },
                ..config
            },
            ctx(&NoAbort),
        )
        .unwrap();
        assert!(selected.time[0] >= 0.75e-6);
        assert!(
            selected
                .time
                .windows(2)
                .all(|pair| pair[1] - pair[0] <= 1.00001e-8)
        );
        assert!(
            selected
                .evaluations
                .iter()
                .all(|rule| rule.worst_actual_value < 1.01)
        );
        assert_eq!(
            selected
                .convergence
                .as_ref()
                .unwrap()
                .transient
                .time_basis
                .as_ref()
                .unwrap()
                .start_s,
            0.0
        );
    }

    #[test]
    fn soa_device_and_model_filters_select_only_requested_rules_and_reject_typos() {
        let deck = "Scoped SOA\nVg g 0 2.5\nVd d 0 1\nM1 d g 0 0 NM\nM2 d 0 0 0 OTHER\n.model NM NMOS LEVEL=1\n.model OTHER NMOS LEVEL=1\n.end\n";
        for (devices, models) in [
            (vec!["m2".into()], Vec::new()),
            (Vec::new(), vec!["other".into()]),
        ] {
            let config = SoaRunConfig {
                stop_time: 1e-8,
                step_time: 1e-9,
                observation: SoaObservationConfig {
                    devices,
                    models,
                    ..Default::default()
                },
                ..Default::default()
            };
            let result = run_soa_analysis_with_context(deck, &config, ctx(&NoAbort)).unwrap();
            assert_eq!(result.evaluations.len(), 2);
            assert!(
                result
                    .evaluations
                    .iter()
                    .all(|rule| rule.device_id.eq_ignore_ascii_case("M2"))
            );
        }
        let config = SoaRunConfig {
            observation: SoaObservationConfig {
                devices: vec!["M1".into(), "M3".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(
            run_soa_analysis_with_context(deck, &config, ctx(&NoAbort))
                .unwrap_err()
                .to_string()
                .contains("M3")
        );
    }

    #[test]
    fn soa_explicit_initial_conditions_reach_the_transient_startup() {
        let deck = "SOA startup\nVd d 0 1\nR1 g 0 1Meg\nC1 g 0 1u IC=2.5\nM1 d g 0 0 NM\n.model NM NMOS LEVEL=1\n.end\n";
        let gate = |uic| {
            let config = SoaRunConfig {
                stop_time: 1e-8,
                step_time: 1e-9,
                observation: SoaObservationConfig {
                    use_initial_conditions: uic,
                    ..Default::default()
                },
                ..Default::default()
            };
            run_soa_analysis_with_context(deck, &config, ctx(&NoAbort))
                .unwrap()
                .evaluations
                .into_iter()
                .find(|rule| rule.parameter == SoAParameter::Vgs)
                .unwrap()
                .worst_actual_value
        };
        assert!(gate(false) < 1e-10);
        assert!((gate(true) - 2.5).abs() < 1e-6);
    }

    fn traces(
        voltages: &[(String, Vec<Value>)],
    ) -> impl ExactSizeIterator<Item = (&str, &[Value])> {
        voltages
            .iter()
            .map(|(name, values)| (name.as_str(), values.as_slice()))
    }

    #[test]
    fn soa_honors_abort_inside_waveform_sample_conversion() {
        let voltages = vec![("V(out)".to_string(), vec![1.0; 512])];
        let abort = AbortOnPoll::new(3);
        let result = build_transient_node_lookup(traces(&voltages), 512, &abort);

        assert!(matches!(result, Err(ServiceRunError::Aborted)));
        assert!(abort.polls.load(Ordering::Relaxed) >= 3);
    }

    #[test]
    fn soa_rejects_missing_and_short_required_voltage_traces() {
        let abort = NoAbort;
        let short = vec![("V(out)".to_owned(), vec![0.0])];
        assert!(
            build_transient_node_lookup(traces(&short), 2, &abort)
                .expect_err("short trace must fail closed")
                .to_string()
                .contains("expected 2")
        );

        let ngspice = rspice_core::netlist::GroundPolicy::NgspiceGnd;
        let traces = HashMap::from([("OUT".to_owned(), vec![0.0, 1.0])]);
        assert!(
            sample_node_waveform(&traces, ngspice, "missing", 0)
                .expect_err("missing node must fail closed")
                .to_string()
                .contains("required node")
        );
        assert!(
            sample_node_waveform(&traces, ngspice, "out", 2)
                .expect_err("missing sample must fail closed")
                .to_string()
                .contains("sample 2")
        );
    }

    /// A terminal reads zero only on node 0 as the deck's dialect names it.
    /// `GND!` is a node of its own to ngspice, and `GND` is one to Xyce
    /// without `REPLACEGROUND`; both are read off their traces.
    #[test]
    fn a_terminal_reads_zero_only_on_the_dialects_own_ground() {
        use rspice_core::netlist::GroundPolicy;

        let voltages = vec![
            ("V(GND!)".to_owned(), vec![0.5, 0.75]),
            ("V(GND)".to_owned(), vec![0.25, 0.125]),
        ];
        let traces = build_transient_node_lookup(traces(&voltages), 2, &NoAbort).unwrap();
        let sample = |ground, node| sample_node_waveform(&traces, ground, node, 1).unwrap();

        assert_eq!(sample(GroundPolicy::NgspiceGnd, "gnd!"), 0.75);
        assert_eq!(sample(GroundPolicy::NgspiceGnd, "gnd"), 0.0);
        assert_eq!(sample(GroundPolicy::OnlyZero, "GND"), 0.125);
        assert_eq!(sample(GroundPolicy::XyceReplace, "GND!"), 0.0);
        assert_eq!(sample(GroundPolicy::OnlyZero, "0"), 0.0);
    }

    #[test]
    fn soa_requires_an_enabled_rule_applicable_to_the_deck() {
        let netlist = rspice_core::Netlist::parse(
            "soa rule routing\n\
             M1 d g s 0 NM\n\
             .model NM NMOS\n\
             .end\n",
        )
        .expect("MOS deck parses");
        let bjt_only = SoaRunConfig {
            check_vgs_max: false,
            check_vds_max: false,
            check_vbe_max: true,
            check_vce_max: true,
            ..SoaRunConfig::default()
        };
        let count = rules::resolve(
            &netlist.elements,
            &bjt_only,
            &Default::default(),
            &Default::default(),
            &NoAbort,
        )
        .expect("rule registration completes")
        .len();

        assert_eq!(count, 0);
    }
}
