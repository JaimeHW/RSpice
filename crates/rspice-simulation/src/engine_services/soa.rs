//! Safe operating area checks.
//!
//! Compares simulated device stress against the configured limits,
//! and reports every violation with the instance and the margin.

use crate::error::{ServiceRunError, ServiceRunResult, ensure_not_aborted, poll_periodically};
use rspice_core::Value;
use rspice_core::abort_signal::AbortSignal;
#[cfg(test)]
use rspice_core::abort_signal::NoAbort;
use rspice_core::engine::TransientResult;
use rspice_core::netlist::{Element, ElementKind, GroundPolicy};
use rspice_results::safety::{
    SoADefinition, SoAEvaluation, SoALimit, SoAParameter, SoaCurrentEnvelope, SoaLimitTrace,
    SoaVoltageBasis, evaluate_soa_limit,
};
use rspice_results::soa_evidence::{SoaDeviceKind, SoaUnchecked};
use std::collections::HashMap;

mod model_ratings;
mod observation;
mod probes;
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

/// The accepted samples of a check's own transient and its verdicts.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct SoaRun {
    /// The transient's accepted times from the observation start on.
    pub time: Vec<Value>,
    /// Every evaluated device rule, by device then parameter.
    pub evaluations: Vec<SoAEvaluation>,
}

/// Check `config` over a transient of its own window, as a transient carrying
/// the limits does: the engine's evaluation, reached without a run.
#[cfg(test)]
pub(crate) fn run_soa_analysis_with_context(
    netlist_text: &str,
    config: &SoaRunConfig,
    context: super::ServiceContext<'_>,
) -> ServiceRunResult<SoaRun> {
    let abort = context.abort;
    ensure_not_aborted(abort)?;
    config.validate().map_err(ServiceRunError::Failure)?;
    let mut netlist = context.parse(netlist_text)?;
    let engine = rspice_core::engine::Engine::new(context.engine_config(&netlist));
    let mut watch = SoaWatch::resolve(&netlist, config, context.limits, &engine, abort)?;
    if watch.checks_nothing() {
        return Err(ServiceRunError::Failure(
            "SOA analysis found no semiconductor device with an applicable enabled rule"
                .to_string(),
        ));
    }
    watch.observe(&mut netlist, config, abort)?;

    // The check reads every accepted sample, and its transient needs no
    // authored .TRAN directive.
    netlist.options.output_interval_schedule = None;
    netlist.options.output_time_points.clear();
    let result = engine.run_tran_with_startup_mode_and_abort(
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
    )?;
    let first = result
        .time
        .partition_point(|time| *time < config.observation.start_time);
    Ok(SoaRun {
        time: result.time[first..].to_vec(),
        evaluations: watch.evaluate(&result, config, netlist.ground_policy(), abort)?,
    })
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
    current_probes: probes::CurrentProbes,
    /// The probes' nodes and currents, which name no signal of the deck.
    probe_signals: Vec<String>,
}

impl SoaWatch {
    /// Resolve `config`'s rules against the devices of `netlist`'s expanded
    /// hierarchy.
    pub(crate) fn resolve(
        netlist: &rspice_core::Netlist,
        config: &SoaRunConfig,
        limits: rspice_core::ResourceLimits,
        engine: &rspice_core::engine::Engine,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<Self> {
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
        config
            .observation
            .thresholds
            .validate()
            .map_err(ServiceRunError::Failure)?;
        let resolved = rules::resolve(&flattened.elements, config, &layouts, &model_limits, abort)?;
        let mut checked = std::collections::HashSet::with_capacity(resolved.len());
        for (element_index, definition) in &resolved {
            let device = &flattened.elements[*element_index].name;
            definition
                .validate(device)
                .map_err(ServiceRunError::Failure)?;
            if !checked.insert(device) {
                return Err(ServiceRunError::Failure(format!(
                    "SOA device '{device}' was registered twice"
                )));
            }
        }
        Ok(Self {
            elements: flattened.elements,
            resolved,
            layouts,
            current_probes: HashMap::new(),
            probe_signals: Vec::new(),
        })
    }

    /// Whether no device of the deck has a rule that applies, so that the
    /// check reads nothing of the transient.
    pub(crate) fn checks_nothing(&self) -> bool {
        self.resolved.is_empty()
    }

    /// The devices of the selection no rule applies to, by kind: diodes and
    /// transistors, and the instances of Verilog modules, which no rule can
    /// judge. A module all but one of whose pins are on nets that `result`
    /// solved as events carries no voltage to limit.
    pub(crate) fn unchecked(
        &self,
        result: &TransientResult,
        config: &SoaRunConfig,
        ground: GroundPolicy,
    ) -> Vec<SoaUnchecked> {
        let checked: std::collections::HashSet<usize> =
            self.resolved.iter().map(|(index, _)| *index).collect();
        let events: std::collections::HashSet<String> = result
            .node_names
            .iter()
            .zip(&result.event_only_nodes)
            .filter(|(_, kind)| kind.is_some())
            .map(|(name, _)| node_key(name))
            .collect();
        let selected =
            !config.observation.devices.is_empty() || !config.observation.models.is_empty();
        let mut by_kind = std::collections::BTreeMap::<SoaDeviceKind, Vec<String>>::new();
        for (index, element) in self.elements.iter().enumerate() {
            let kind = match &element.kind {
                ElementKind::Subcircuit { subckt_name, .. } => {
                    let carries_voltage = element
                        .nodes
                        .iter()
                        .filter(|node| ground.is_ground(node) || !events.contains(&node_key(node)))
                        .count()
                        > 1;
                    if selected || !carries_voltage {
                        continue;
                    }
                    SoaDeviceKind::VerilogModule(subckt_name.clone())
                }
                _ if checked.contains(&index) || !config.observation.includes(element) => continue,
                ElementKind::Diode { .. } => SoaDeviceKind::Diode,
                ElementKind::Bjt { .. } => SoaDeviceKind::BipolarTransistor,
                ElementKind::Mosfet { .. } => SoaDeviceKind::Mosfet,
                ElementKind::Jfet { .. } => SoaDeviceKind::Jfet,
                ElementKind::Mesfet { .. } => SoaDeviceKind::Mesfet,
                _ => continue,
            };
            by_kind.entry(kind).or_default().push(element.name.clone());
        }
        by_kind
            .into_iter()
            .map(|(kind, devices)| SoaUnchecked { kind, devices })
            .collect()
    }

    /// Add to `netlist` what the check reads: each checked device's terminal
    /// voltages, the device quantities its rules observe, and a probe on each
    /// terminal whose current a rule limits.
    pub(crate) fn observe(
        &mut self,
        netlist: &mut rspice_core::Netlist,
        config: &SoaRunConfig,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<()> {
        // Checking a device requires its terminal observations. The transient
        // keeps what it saves, and one that keeps everything already keeps
        // every terminal.
        let keeps_everything = netlist.saves.keeps_everything();
        let authored = netlist.saves.signals.len();
        if !keeps_everything {
            for node in self
                .elements
                .iter()
                .filter(|element| config.observation.includes(element))
                .flat_map(|element| element.nodes.iter())
            {
                if !netlist.saves.retains_voltage_operand(node) {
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
    /// start on: one rule at a time over the waveforms as the transient keeps
    /// them, so the check holds the samples of one rule, however many devices
    /// it reads.
    pub(crate) fn evaluate(
        &self,
        result: &TransientResult,
        config: &SoaRunConfig,
        ground: GroundPolicy,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<Vec<SoAEvaluation>> {
        let traces = Traces::of(result, config.observation.start_time, ground, abort)?;
        let mut evaluations = Vec::new();
        // One rule's stress over the window, and what limits it there where
        // the limit moves, used again by the next.
        let mut stress = Vec::with_capacity(traces.time.len());
        let mut allowed = Vec::new();
        for (element_index, definition) in &self.resolved {
            let device = &self.elements[*element_index];
            let layout = self.layouts.get(&device.name).copied();
            let temperature = definition
                .limits
                .iter()
                .any(|limit| limit.power_derating.is_some())
                .then(|| traces.temperature(device))
                .transpose()?;
            for limit in &definition.limits {
                ensure_not_aborted(abort)?;
                let probe = self
                    .current_probes
                    .get(&(*element_index, limit.parameter.base_parameter()));
                let measured = traces.measured(device, limit, layout, probe)?;
                stress.clear();
                for index in 0..traces.time.len() {
                    poll_periodically(abort, index)?;
                    let value = measured.at(index);
                    if !value.is_finite() {
                        return Err(ServiceRunError::Failure(format!(
                            "SOA {}({}) is non-finite",
                            limit.parameter.stress_code(),
                            device.name
                        )));
                    }
                    stress.push(limit.parameter.measured_stress(value));
                }
                let limits = if limit.varies() {
                    let voltage = limit
                        .current_envelope
                        .as_ref()
                        .map(|_| traces.curve_voltage(device, limit.parameter, layout))
                        .transpose()?;
                    allowed.clear();
                    for index in 0..traces.time.len() {
                        poll_periodically(abort, index)?;
                        allowed.push(
                            limit
                                .at(
                                    temperature.map(|trace| kelvin(trace[index])),
                                    voltage.as_ref().map(|voltage| voltage.at(index).abs()),
                                )
                                .map_err(|error| {
                                    ServiceRunError::Failure(format!("{}: {error}", device.name))
                                })?,
                        );
                    }
                    SoaLimitTrace::Samples(&allowed)
                } else {
                    SoaLimitTrace::Constant(limit.max_value)
                };
                evaluations.push(
                    evaluate_soa_limit(
                        &device.name,
                        limit,
                        config.observation.thresholds,
                        (traces.time, &stress, limits),
                        || abort.is_aborted(),
                    )
                    .map_err(rspice_core::SimulationError::from)?,
                );
            }
        }
        evaluations.sort_by(|left, right| {
            left.device_id
                .cmp(&right.device_id)
                .then_with(|| left.parameter.cmp(&right.parameter))
        });
        ensure_not_aborted(abort)?;
        Ok(evaluations)
    }
}

/// A device's temperature, in the kelvins its limits are written in.
fn kelvin(celsius: Value) -> Value {
    rspice_core::constants::celsius_to_kelvin(celsius)
}

/// What one rule reads at each sample: a trace as the solver keeps it, a
/// temperature, or the voltage from one node to another, where a terminal on
/// ground reads zero.
enum Measured<'a> {
    Trace(&'a [Value]),
    Temperature(&'a [Value]),
    Across(Option<&'a [Value]>, Option<&'a [Value]>),
}

impl Measured<'_> {
    fn at(&self, index: usize) -> Value {
        let on = |trace: &Option<&[Value]>| trace.map_or(0.0, |trace| trace[index]);
        match self {
            Self::Trace(trace) => trace[index],
            Self::Temperature(trace) => kelvin(trace[index]),
            Self::Across(positive, reference) => on(positive) - on(reference),
        }
    }
}

/// A transient's waveforms from the observation start on, borrowed from its
/// result.
struct Traces<'a> {
    result: &'a TransientResult,
    /// The first accepted sample of the window.
    first: usize,
    time: &'a [Value],
    nodes: Nodes<'a>,
}

impl<'a> Traces<'a> {
    fn of(
        result: &'a TransientResult,
        start: Value,
        ground: GroundPolicy,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<Self> {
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
        let first = result.time.partition_point(|time| *time < start);
        if first == result.time.len() {
            return Err(ServiceRunError::Failure(
                "SOA observation window contains no accepted samples".into(),
            ));
        }
        Ok(Self {
            result,
            first,
            time: &result.time[first..],
            nodes: Nodes::of(
                (&result.node_names, &result.voltages),
                (result.time.len(), first),
                ground,
                abort,
            )?,
        })
    }

    /// What `limit` reads of `device`: the voltage between its authored
    /// terminals, its terminal's current by the `probe` on it, or what the
    /// device itself reports.
    fn measured(
        &self,
        device: &Element,
        limit: &SoALimit,
        layout: Option<terminals::TerminalLayout>,
        probe: Option<&String>,
    ) -> ServiceRunResult<Measured<'a>> {
        if limit.voltage_basis == SoaVoltageBasis::ExternalTerminals
            && let Some(terminals) = rules::terminal_pair(limit.parameter, layout)
        {
            return self.across(device, terminals);
        }
        if let Some(source) = probe {
            let trace = self.result.try_branch_current_waveform_named(source);
            let trace = trace.ok_or_else(|| {
                ServiceRunError::Failure(format!(
                    "SOA requires total terminal current {}({}); the solver returned no trace",
                    limit.parameter.stress_code(),
                    device.name
                ))
            })?;
            return Ok(Measured::Trace(self.window(device, trace)?));
        }
        let reported = rules::observation_parameter(limit).ok_or_else(|| {
            ServiceRunError::Failure(format!(
                "SOA device rule for '{}' is missing an accepted sample",
                device.name
            ))
        })?;
        Ok(if limit.parameter.base_parameter() == SoAParameter::Temp {
            Measured::Temperature(self.temperature(device)?)
        } else {
            Measured::Trace(self.of_device(device, reported)?)
        })
    }

    /// The temperature `device` runs at, in degrees Celsius.
    fn temperature(&self, device: &Element) -> ServiceRunResult<&'a [Value]> {
        let trace = self.of_device(device, "temp")?;
        if trace.iter().any(|celsius| {
            let kelvin = kelvin(*celsius);
            !kelvin.is_finite() || kelvin <= 0.0
        }) {
            return Err(ServiceRunError::Failure(format!(
                "SOA temperature for '{}' must be above absolute zero",
                device.name
            )));
        }
        Ok(trace)
    }

    /// The voltage the current curve of `parameter` is over.
    fn curve_voltage(
        &self,
        device: &Element,
        parameter: SoAParameter,
        layout: Option<terminals::TerminalLayout>,
    ) -> ServiceRunResult<Measured<'a>> {
        let terminals = SoaCurrentEnvelope::voltage_parameter(parameter)
            .and_then(|voltage| rules::terminal_pair(voltage, layout))
            .ok_or_else(|| {
                ServiceRunError::Failure("SOA current curve has no voltage terminal pair".into())
            })?;
        self.across(device, terminals)
    }

    /// The voltage from the terminal `positive` of `device` to `reference`.
    fn across(
        &self,
        device: &Element,
        (positive, reference): (usize, usize),
    ) -> ServiceRunResult<Measured<'a>> {
        let on = |terminal: usize| {
            let node = device.nodes.get(terminal).ok_or_else(|| {
                ServiceRunError::Failure(format!(
                    "SOA device '{}' has an incomplete terminal basis",
                    device.name
                ))
            })?;
            self.nodes.voltage(node)
        };
        Ok(Measured::Across(on(positive)?, on(reference)?))
    }

    /// What `device` reports of `parameter`.
    fn of_device(&self, device: &Element, parameter: &str) -> ServiceRunResult<&'a [Value]> {
        let trace = self
            .result
            .try_device_op_waveform_named(&device.name, parameter)
            .ok_or_else(|| {
                ServiceRunError::Failure(format!(
                    "SOA requires accepted device observation {parameter}({}); the device \
                     returned no trace",
                    device.name
                ))
            })?;
        self.window(device, trace)
    }

    fn window(&self, device: &Element, trace: &'a [Value]) -> ServiceRunResult<&'a [Value]> {
        if trace.len() == self.result.time.len() {
            Ok(&trace[self.first..])
        } else {
            Err(ServiceRunError::Failure(format!(
                "SOA device observation for '{}' has incomplete sample coverage",
                device.name
            )))
        }
    }
}

/// The node voltages a transient keeps, from the observation start on.
struct Nodes<'a> {
    /// Each node's trace by its name in capitals, empty where it is not kept.
    by_name: HashMap<String, &'a [Value]>,
    ground: GroundPolicy,
}

impl<'a> Nodes<'a> {
    /// The nodes `names` and their `voltages`, each of `samples` samples,
    /// from the sample `first` on.
    fn of(
        (names, voltages): (&[String], &'a [Vec<Value>]),
        (samples, first): (usize, usize),
        ground: GroundPolicy,
        abort: &dyn AbortSignal,
    ) -> ServiceRunResult<Self> {
        let mut by_name = HashMap::with_capacity(names.len());
        for (index, (name, trace)) in names.iter().zip(voltages).enumerate() {
            poll_periodically(abort, index)?;
            let kept = if trace.is_empty() {
                &[]
            } else if trace.len() == samples {
                &trace[first..]
            } else {
                return Err(ServiceRunError::Failure(format!(
                    "Transient node '{name}' returned an invalid sample vector"
                )));
            };
            let key = node_key(name);
            if key.is_empty() || by_name.insert(key, kept).is_some() {
                return Err(ServiceRunError::Failure(
                    "Transient engine returned an empty or duplicate node identity".to_owned(),
                ));
            }
        }
        Ok(Self { by_name, ground })
    }

    /// The voltage of `node`: none on node 0 as the deck's dialect names it,
    /// the trace kept of it everywhere else, `GND` included where the dialect
    /// keeps that as a node of its own.
    fn voltage(&self, node: &str) -> ServiceRunResult<Option<&'a [Value]>> {
        if self.ground.is_ground(node) {
            return Ok(None);
        }
        self.by_name
            .get(&node_key(node))
            .copied()
            .filter(|trace| !trace.is_empty())
            .map(Some)
            .ok_or_else(|| {
                ServiceRunError::Failure(format!(
                    "SOA solver did not retain required node '{node}'"
                ))
            })
    }
}

fn node_key(name: &str) -> String {
    name.trim().to_ascii_uppercase()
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

    /// The voltage a transient of two samples keeps of `node`, whose nodes
    /// hold `voltages`.
    fn voltage(
        voltages: &[(&str, &[Value])],
        ground: GroundPolicy,
        node: &str,
    ) -> ServiceRunResult<Option<Vec<Value>>> {
        let names: Vec<_> = voltages
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        let traces: Vec<_> = voltages.iter().map(|(_, trace)| trace.to_vec()).collect();
        let nodes = Nodes::of((&names, &traces), (2, 0), ground, &NoAbort)?;
        Ok(nodes.voltage(node)?.map(<[Value]>::to_vec))
    }

    #[test]
    fn soa_rejects_missing_and_short_required_voltage_traces() {
        let read = |voltages: &[(&str, &[Value])], node| {
            voltage(voltages, GroundPolicy::NgspiceGnd, node).map_err(|error| error.to_string())
        };
        let kept: [(&str, &[Value]); 2] = [("out", &[0.0, 1.0]), ("unsaved", &[])];
        assert_eq!(read(&kept, "OUT"), Ok(Some(vec![0.0, 1.0])));
        for (voltages, node, why) in [
            (&[("out", &[0.0][..])][..], "out", "invalid sample vector"),
            (
                &[("out", &[0.0, 1.0][..]), ("OUT", &[0.0, 1.0][..])][..],
                "out",
                "duplicate node",
            ),
            (&kept[..], "missing", "did not retain required node"),
            (&kept[..], "unsaved", "did not retain required node"),
        ] {
            let refused = read(voltages, node).expect_err(why);
            assert!(refused.contains(why), "{refused}");
        }
    }

    /// A terminal reads zero only on node 0 as the deck's dialect names it.
    /// `GND!` is a node of its own to ngspice, and `GND` is one to Xyce
    /// without `REPLACEGROUND`; both are read off their traces.
    #[test]
    fn a_terminal_reads_zero_only_on_the_dialects_own_ground() {
        let voltages: [(&str, &[Value]); 2] = [("GND!", &[0.5, 0.75]), ("GND", &[0.25, 0.125])];
        let read = |ground, node| voltage(&voltages, ground, node).unwrap();

        assert_eq!(
            read(GroundPolicy::NgspiceGnd, "gnd!"),
            Some(vec![0.5, 0.75])
        );
        assert_eq!(read(GroundPolicy::NgspiceGnd, "gnd"), None);
        assert_eq!(read(GroundPolicy::OnlyZero, "GND"), Some(vec![0.25, 0.125]));
        assert_eq!(read(GroundPolicy::XyceReplace, "GND!"), None);
        assert_eq!(read(GroundPolicy::OnlyZero, "0"), None);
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
