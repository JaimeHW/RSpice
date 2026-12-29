//! Shared .MEAS evaluation harness over simulation results.
//!
//! Builds the signal-name table the [`MeasureEngine`] expects and evaluates
//! a netlist's measurement statements against
//! transient or DC-sweep data. Every frontend consumes this module so
//! measurement semantics cannot drift between them.
//!
//! Signal naming: voltages are reachable as `V(name)`, `name`, `V(id)`, and
//! `id` in any case; branch currents as `I(name)`; the analysis axis as
//! `TIME` (the swept value plays that role for DC sweeps, so
//! `FIND TIME WHEN V(out)=...` addresses the sweep variable).

// Plan rule 2: no authored-input panic. Every index, name and shape this layer
// reads comes from a deck, so an unchecked access here is a crash a user can
// author. A proven invariant keeps its `expect` under a function-scope allow
// that names the test constructing the boundary case; everything else returns
// a typed error. Clippy's in-test allowances (crates/rspice-core/clippy.toml)
// keep the denial off the tests' own preconditions.
#![deny(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unreachable,
    clippy::unwrap_used
)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::measure::events::EventOperands;

pub(crate) mod digital;
mod parameters;
pub(crate) use parameters::MeasureParameterSeries;
pub(crate) use parameters::MeasureParameters;

mod continuous;
pub use continuous::*;

mod impulse_measure;
pub(crate) mod impulse_observation;

mod printed;
pub(crate) use printed::{insert_printed_measure_traces, printed_noise_measure_traces};

/// Whether the first adjacent pair that differs is ascending.
///
/// `slice::windows(2)` yields exactly two samples, and matching on that shape
/// keeps the pair's arity checked by the compiler.
fn first_ordered_pair(pair: &[Value]) -> Option<bool> {
    match pair {
        [first, second] if first != second => Some(second > first),
        _ => None,
    }
}

use super::error::SimulationError;
use super::measure::stream::StreamedStatements;
use super::measure::{
    AcceptedRowAtMatch, Accumulation, ContinuousMeasureResult, DelayConditionTracker, EdgeType,
    ErrorFunctionNorm, LegacyFracDelayTracker, MeasureConditionDirection, MeasureData,
    MeasureEngine, MeasureOperand, MeasureResult, MeasureStatement, MeasureType, MeasureWindow,
    OUTGOING_PREFIX, TrigSpec, TriggerEvent, WhenCondition, WindowedIntegral,
    accepted_row_at_match, accepted_row_secant_slope, canonical_measure_signal_name, outgoing_name,
};
use super::transient::{TransientDeviceOpTrace, TransientResult};
use crate::Value;
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::analysis::{AcResult, NoiseContributionKind, NoiseContributionProbe};
use crate::netlist::expr::{
    ComplexValue, Expr as NetExpr, ExpressionEvaluationError, OutputExpression,
    OutputExpressionError, PreparedExpression, is_real,
};
use crate::netlist::{
    InterfaceNodeAliases, Netlist, NetlistSourceLocation, OutputAnalysisKind, OutputDirectiveKind,
    OutputNodeNamespace, OutputOperandKind, OutputRequest, SaveSignal, canonical_symbol,
    collect_output_node_namespace_with_limits_and_abort,
    collect_requested_interface_node_aliases_with_abort, is_current_output_accessor,
    is_current_projection_accessor, is_device_lead_current_accessor,
};
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use crate::solver::SimulationResult;

/// Insert `key` plus its lower/upper-case spellings.
fn insert_case_variants<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    key: &str,
    waveform: &'a [Value],
) {
    if key.is_empty() {
        return;
    }
    signals.insert(key.to_string(), waveform);
    let lower = key.to_ascii_lowercase();
    if lower != key {
        signals.insert(lower, waveform);
    }
    let upper = key.to_ascii_uppercase();
    if upper != key {
        signals.insert(upper, waveform);
    }
}

/// Insert `device:param` and `@device[param]` for `key` if it is a device
/// value's spelling, with the device in each case and the parameter exactly
/// as named, over any other column's case variant: a module may declare `gm`
/// and `GM`, and each is read by its own spelling whatever case the instance
/// is written in.
fn insert_exact_parameter_spellings<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    key: &str,
    waveform: &'a [Value],
) {
    let Some((device, parameter)) = crate::naming::device_value_name(key) else {
        return;
    };
    for device in [
        device.to_owned(),
        device.to_ascii_lowercase(),
        device.to_ascii_uppercase(),
    ] {
        signals.insert(format!("{device}:{parameter}"), waveform);
        signals.insert(format!("@{device}[{parameter}]"), waveform);
    }
}

/// Insert `P(raw)` in every case combination of prefix and name.
fn insert_wrapped_variants<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    prefix: char,
    raw: &str,
    waveform: &'a [Value],
) {
    if raw.is_empty() {
        return;
    }
    let upper_prefix = prefix.to_ascii_uppercase();
    let lower_prefix = prefix.to_ascii_lowercase();
    for key in [
        format!("{upper_prefix}({raw})"),
        format!("{upper_prefix}({})", raw.to_ascii_lowercase()),
        format!("{upper_prefix}({})", raw.to_ascii_uppercase()),
        format!("{lower_prefix}({raw})"),
        format!("{lower_prefix}({})", raw.to_ascii_lowercase()),
        format!("{lower_prefix}({})", raw.to_ascii_uppercase()),
    ] {
        signals.insert(key, waveform);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MeasurementSignalDomain {
    Real,
    Complex,
}

impl MeasurementSignalDomain {
    fn for_analysis(analysis: OutputAnalysisKind) -> Result<Self, String> {
        match analysis {
            OutputAnalysisKind::Tran | OutputAnalysisKind::Dc | OutputAnalysisKind::Sens => {
                Ok(Self::Real)
            }
            OutputAnalysisKind::Ac | OutputAnalysisKind::Hb | OutputAnalysisKind::Noise => {
                Ok(Self::Complex)
            }
            other => Err(format!(
                "interface-node measurement projection does not support {other:?} analysis"
            )),
        }
    }

    fn supports_voltage_accessor(self, accessor: &str) -> bool {
        match self {
            Self::Real => accessor == "V",
            Self::Complex => matches!(accessor, "V" | "VM" | "VR" | "VI" | "VP" | "VDB"),
        }
    }
}

/// Measurement-referenced subcircuit aliases plus accessor-specific ground
/// storage. Xyce materializes only requested aliases; retaining that policy
/// avoids multiplying every result table by every unused interface port.
struct InterfaceNodeAliasProjection {
    aliases: InterfaceNodeAliases,
    magnetic: HashMap<String, crate::netlist::MagneticOutput>,
    requested_accessors: HashMap<String, HashMap<String, HashSet<String>>>,
    domain: MeasurementSignalDomain,
    ground_zero: Option<Vec<Value>>,
    ground_decibels: Option<Vec<Value>>,
}

enum InterfaceNodeAliasProjectionError {
    Aborted,
    Detail(String),
}

impl InterfaceNodeAliasProjection {
    fn new(
        netlist: &Netlist,
        analysis: OutputAnalysisKind,
        point_count: usize,
    ) -> Result<Self, String> {
        match Self::new_with_abort(netlist, analysis, point_count, &NoAbort) {
            Ok(projection) => Ok(projection),
            Err(InterfaceNodeAliasProjectionError::Detail(detail)) => Err(detail),
            Err(InterfaceNodeAliasProjectionError::Aborted) => Err(
                "interface-alias projection reported cancellation without an abort source"
                    .to_string(),
            ),
        }
    }

    fn new_with_abort(
        netlist: &Netlist,
        analysis: OutputAnalysisKind,
        point_count: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Self, InterfaceNodeAliasProjectionError> {
        if abort.is_aborted() {
            return Err(InterfaceNodeAliasProjectionError::Aborted);
        }
        let domain = MeasurementSignalDomain::for_analysis(analysis)
            .map_err(InterfaceNodeAliasProjectionError::Detail)?;
        let mut requested_accessors = HashMap::<String, HashMap<String, HashSet<String>>>::new();
        for (request_index, request) in
            netlist
                .output_requests
                .iter()
                .enumerate()
                .filter(|(_, request)| {
                    request.analysis.is_none_or(|owned| owned == analysis)
                        && matches!(
                            request.directive,
                            crate::netlist::OutputDirectiveKind::Measure
                                | crate::netlist::OutputDirectiveKind::Print
                                | crate::netlist::OutputDirectiveKind::Plot
                        )
                })
        {
            if request_index.is_multiple_of(64) && abort.is_aborted() {
                return Err(InterfaceNodeAliasProjectionError::Aborted);
            }
            for (dependency_index, dependency) in request.dependencies.iter().enumerate() {
                if dependency_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(InterfaceNodeAliasProjectionError::Aborted);
                }
                // N(symbol) looks up a node before a device parameter. Provide
                // the same physical voltage for hierarchical interface pins.
                let accessor = if dependency.operator.eq_ignore_ascii_case("N") {
                    "V".to_owned()
                } else {
                    dependency.operator.to_ascii_uppercase()
                };
                if dependency.kind == crate::netlist::OutputSymbolKind::Node
                    && domain.supports_voltage_accessor(&accessor)
                {
                    requested_accessors
                        .entry(canonical_symbol(
                            netlist.ground_policy().canonical_node(&dependency.symbol),
                        ))
                        .or_default()
                        .entry(accessor)
                        .or_default()
                        .insert(dependency.symbol.clone());
                }
            }
        }
        let requested_aliases = requested_accessors
            .keys()
            .filter(|alias| alias.as_str() != "0")
            .cloned()
            .collect::<HashSet<_>>();
        let alias_error = |error| match error {
            crate::netlist::ParseWithAbortError::Aborted => {
                InterfaceNodeAliasProjectionError::Aborted
            }
            crate::netlist::ParseWithAbortError::Parse(error) => {
                InterfaceNodeAliasProjectionError::Detail(format!(
                    "failed to collect interface-node aliases: {error}"
                ))
            }
        };
        let aliases =
            collect_requested_interface_node_aliases_with_abort(netlist, &requested_aliases, abort)
                .map_err(alias_error)?;
        let magnetic = if analysis == OutputAnalysisKind::Tran {
            crate::netlist::magnetic_outputs_with_abort(netlist, abort).map_err(alias_error)?
        } else {
            HashMap::new()
        };
        let direct_ground_accessors = requested_accessors.get("0");
        let mut needs_ground_zero = direct_ground_accessors
            .is_some_and(|accessors| accessors.keys().any(|accessor| accessor != "VDB"));
        let mut needs_ground_decibels =
            direct_ground_accessors.is_some_and(|accessors| accessors.contains_key("VDB"));
        for (alias, _) in aliases.iter().filter(|(_, target)| *target == "0") {
            let Some(accessors) = requested_accessors.get(alias) else {
                continue;
            };
            needs_ground_zero |= accessors.keys().any(|accessor| accessor != "VDB");
            needs_ground_decibels |= accessors.contains_key("VDB");
        }
        let allocate_ground = |value: Value| {
            let mut waveform = Vec::with_capacity(point_count);
            for index in 0..point_count {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(InterfaceNodeAliasProjectionError::Aborted);
                }
                waveform.push(value);
            }
            Ok(waveform)
        };
        Ok(Self {
            aliases,
            magnetic,
            requested_accessors,
            domain,
            ground_zero: needs_ground_zero
                .then(|| allocate_ground(0.0))
                .transpose()?,
            ground_decibels: needs_ground_decibels
                .then(|| allocate_ground(Value::NEG_INFINITY))
                .transpose()?,
        })
    }

    fn ground_waveform(&self, accessor: &str) -> Option<&[Value]> {
        if !self.domain.supports_voltage_accessor(accessor) {
            return None;
        }
        if accessor == "VDB" {
            self.ground_decibels.as_deref()
        } else {
            self.ground_zero.as_deref()
        }
    }

    /// Add only referenced voltage spellings supported by the active analysis.
    /// Existing physical signals win over aliases, matching Xyce's
    /// solution-node-first lookup. Both hierarchy separators are emitted so
    /// authored Xyce `:` paths address RSpice's canonical `.` flattening.
    fn augment<'a>(&'a self, signals: &mut HashMap<String, &'a [Value]>) -> Result<(), String> {
        match self.augment_with_abort(signals, &NoAbort) {
            Ok(()) => Ok(()),
            Err(InterfaceNodeAliasProjectionError::Detail(detail)) => Err(detail),
            Err(InterfaceNodeAliasProjectionError::Aborted) => Err(
                "interface-alias augmentation reported cancellation without an abort source"
                    .to_string(),
            ),
        }
    }

    fn augment_with_abort<'a>(
        &'a self,
        signals: &mut HashMap<String, &'a [Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<(), InterfaceNodeAliasProjectionError> {
        if abort.is_aborted() {
            return Err(InterfaceNodeAliasProjectionError::Aborted);
        }
        let physical_signals = CanonicalMeasureSignalIndex::new(signals);

        for (index, (alias, vector)) in self.magnetic.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(InterfaceNodeAliasProjectionError::Aborted);
            }
            let probe = format!("N({alias})");
            let lookup = |key: &str| {
                physical_signals
                    .get(key)
                    .map_err(InterfaceNodeAliasProjectionError::Detail)
            };
            if lookup(&format!("V({alias})"))?.is_some() || lookup(&probe)?.is_some() {
                continue;
            }
            let underlying = match vector {
                crate::netlist::MagneticOutput::Winding(branch) => format!("I({branch})"),
                crate::netlist::MagneticOutput::Core(device, parameter) => {
                    format!("@{device}[{parameter}]")
                }
            };
            if let Some(waveform) = lookup(&underlying)? {
                insert_case_variants(signals, &probe, waveform);
            }
        }

        if let Some(accessors) = self.requested_accessors.get("0") {
            for (index, (accessor, authored_nodes)) in accessors.iter().enumerate() {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(InterfaceNodeAliasProjectionError::Aborted);
                }
                if let Some(waveform) = self.ground_waveform(accessor) {
                    insert_interface_alias_spellings(
                        signals,
                        "0",
                        Some(accessor.as_str()),
                        authored_nodes,
                        waveform,
                    );
                    if accessor == "V" && self.domain == MeasurementSignalDomain::Real {
                        insert_interface_alias_spellings(
                            signals,
                            "0",
                            None,
                            authored_nodes,
                            waveform,
                        );
                    }
                }
            }
        }

        for (alias_index, (alias, target)) in self.aliases.iter().enumerate() {
            if alias_index.is_multiple_of(64) && abort.is_aborted() {
                return Err(InterfaceNodeAliasProjectionError::Aborted);
            }
            let Some(accessors) = self.requested_accessors.get(alias) else {
                continue;
            };
            for (accessor_index, (accessor, authored_aliases)) in accessors.iter().enumerate() {
                if accessor_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(InterfaceNodeAliasProjectionError::Aborted);
                }
                let alias_probe = format!("{accessor}({alias})");
                let target_waveform = if target == "0" {
                    self.ground_waveform(accessor)
                } else {
                    let target_probe = format!("{accessor}({target})");
                    physical_signals
                        .get(&target_probe)
                        .map_err(InterfaceNodeAliasProjectionError::Detail)?
                };
                let physical = physical_signals
                    .get(&alias_probe)
                    .map_err(InterfaceNodeAliasProjectionError::Detail)?;
                if physical.is_none()
                    && accessor == "V"
                    && target_waveform.is_some()
                    && let Some(&outgoing) = signals.get(&outgoing_name(&format!("V({target})")))
                {
                    signals.insert(outgoing_name(&alias_probe), outgoing);
                    signals.insert(outgoing_name(alias), outgoing);
                }
                let waveform = physical.or(target_waveform);
                if let Some(waveform) = waveform {
                    insert_interface_alias_spellings(
                        signals,
                        alias,
                        Some(accessor.as_str()),
                        authored_aliases,
                        waveform,
                    );
                }

                // Real-domain TRAN/DC differential voltages resolve their
                // nodes from bare names. AC/NOISE maps deliberately omit those
                // names because their scalar V() accessor is a projection.
                if accessor == "V" && self.domain == MeasurementSignalDomain::Real {
                    let target_waveform = if target == "0" {
                        self.ground_zero.as_deref()
                    } else {
                        physical_signals
                            .get(target)
                            .map_err(InterfaceNodeAliasProjectionError::Detail)?
                    };
                    let waveform = physical_signals
                        .get(alias)
                        .map_err(InterfaceNodeAliasProjectionError::Detail)?
                        .or(target_waveform);
                    if let Some(waveform) = waveform {
                        insert_interface_alias_spellings(
                            signals,
                            alias,
                            None,
                            authored_aliases,
                            waveform,
                        );
                    }
                }
            }
        }
        if abort.is_aborted() {
            Err(InterfaceNodeAliasProjectionError::Aborted)
        } else {
            Ok(())
        }
    }
}

struct IndexedMeasureSignal<'a> {
    waveform: &'a [Value],
    first_name: String,
    conflicting_name: Option<String>,
    /// Every other name that normalizes here, where the names are not all of
    /// one waveform, so a request spelled exactly as one of them reads it: a
    /// module's `GM` and its internal node `gm`.
    others: Vec<(String, &'a [Value])>,
}

/// Canonical, ambiguity-aware snapshot of a measurement signal table.
///
/// Case, hierarchy separators, and insignificant whitespace normalize once.
/// Distinct physical columns that collapse to one key are retained as a typed
/// lookup failure instead of depending on `HashMap` iteration order.
pub(crate) struct CanonicalMeasureSignalIndex<'a> {
    parameters: Option<&'a MeasureParameterSeries>,
    signals: HashMap<String, IndexedMeasureSignal<'a>>,
    /// The unit of a phase a live operator derives, `VP(a,b)` or `IP(x)`.
    phase_unit: PhaseUnit,
}

impl<'a> CanonicalMeasureSignalIndex<'a> {
    pub(crate) fn new(signals: &HashMap<String, &'a [Value]>) -> Self {
        let mut index = Self {
            parameters: None,
            signals: HashMap::with_capacity(signals.len()),
            phase_unit: PhaseUnit::Degrees,
        };
        for (name, waveform) in signals {
            index.insert(name, waveform);
        }
        index.keep_shared_spellings(signals);
        index
    }

    fn new_with_abort(
        signals: &HashMap<String, &'a [Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<Self, SimulationError> {
        let mut index = Self {
            parameters: None,
            signals: HashMap::new(),
            phase_unit: PhaseUnit::Degrees,
        };
        for (work, (name, waveform)) in signals.iter().enumerate() {
            super::measure::continuous::poll(abort, work)?;
            index.insert(name, waveform);
        }
        index.keep_shared_spellings(signals);
        Ok(index)
    }

    fn with_parameters(mut self, parameters: Option<&'a MeasureParameterSeries>) -> Self {
        self.parameters = parameters;
        self
    }

    fn with_phase_unit(mut self, phase_unit: PhaseUnit) -> Self {
        self.phase_unit = phase_unit;
        self
    }

    fn parameter(&self, name: &str, row: usize) -> Result<Option<ComplexValue>, String> {
        self.parameters
            .map_or(Ok(None), |parameters| parameters.resolve(name, row))
    }

    fn insert(&mut self, name: &str, waveform: &'a [Value]) {
        let canonical = canonical_measure_signal_name(name);
        self.signals
            .entry(canonical)
            .and_modify(|existing| {
                if existing.waveform.len() != waveform.len()
                    || !std::ptr::eq(existing.waveform.as_ptr(), waveform.as_ptr())
                {
                    existing
                        .conflicting_name
                        .get_or_insert_with(|| name.to_string());
                }
            })
            .or_insert_with(|| IndexedMeasureSignal {
                waveform,
                first_name: name.to_string(),
                conflicting_name: None,
                others: Vec::new(),
            });
    }

    /// Keep each spelling of a name that several signals normalize to: which
    /// of them a request means is a matter of its exact spelling.
    fn keep_shared_spellings(&mut self, signals: &HashMap<String, &'a [Value]>) {
        if self
            .signals
            .values()
            .all(|indexed| indexed.conflicting_name.is_none())
        {
            return;
        }
        for (name, waveform) in signals {
            if let Some(indexed) = self.signals.get_mut(&canonical_measure_signal_name(name))
                && indexed.conflicting_name.is_some()
                && indexed.first_name != *name
            {
                indexed.others.push((name.clone(), waveform));
            }
        }
    }

    fn get(&self, requested: &str) -> Result<Option<&'a [Value]>, String> {
        let canonical = canonical_measure_signal_name(requested);
        self.get_canonical(requested, &canonical)
    }

    fn get_canonical(
        &self,
        requested: &str,
        canonical: &str,
    ) -> Result<Option<&'a [Value]>, String> {
        let Some(indexed) = self.signals.get(canonical) else {
            return match super::measure::branch_current_parameter(requested) {
                Some(device) => self.get(&format!("I({device})")),
                None => Ok(None),
            };
        };
        if let Some(conflicting_name) = &indexed.conflicting_name {
            // Spelled exactly as one of the names, it is that one.
            if indexed.first_name == requested {
                return Ok(Some(indexed.waveform));
            }
            if let Some((_, waveform)) = indexed.others.iter().find(|(name, _)| name == requested) {
                return Ok(Some(waveform));
            }
            // Spelled as one of them but for the case of the device, whose
            // name has none, then but for any case, keeping its separator:
            // `X1:gm` is the variable `X1:GM`, not the node `X1.gm`.
            let one_of = |same: fn(&str, &str) -> bool| {
                let mut alike = std::iter::once((&indexed.first_name, indexed.waveform))
                    .chain(
                        indexed
                            .others
                            .iter()
                            .map(|(name, waveform)| (name, *waveform)),
                    )
                    .filter(|(name, _)| same(name, requested))
                    .map(|(_, waveform)| waveform);
                let first = alike.next()?;
                alike
                    .all(|other| std::ptr::eq(other.as_ptr(), first.as_ptr()))
                    .then_some(first)
            };
            if let Some(waveform) = one_of(crate::naming::same_device_value)
                .or_else(|| one_of(str::eq_ignore_ascii_case))
            {
                return Ok(Some(waveform));
            }
            return Err(format!(
                "measurement signal '{requested}' is ambiguous: '{}' and '{}' normalize to '{canonical}'",
                indexed.first_name, conflicting_name
            ));
        }
        Ok(Some(indexed.waveform))
    }
}

fn insert_interface_alias_spellings<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    canonical_alias: &str,
    accessor: Option<&str>,
    authored_aliases: &HashSet<String>,
    waveform: &'a [Value],
) {
    let colon_alias = canonical_alias.replace('.', ":");
    for alias in std::iter::once(canonical_alias)
        .chain(std::iter::once(colon_alias.as_str()))
        .chain(authored_aliases.iter().map(String::as_str))
    {
        let key = accessor
            .map(|accessor| format!("{accessor}({alias})"))
            .unwrap_or_else(|| alias.to_string());
        insert_case_variants(signals, &key, waveform);
    }
}

fn insert_device_op_trace_spellings<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    trace: &'a TransientDeviceOpTrace,
) {
    let operator = trace.parameter.to_ascii_uppercase();
    insert_case_variants(
        signals,
        &format!("@{}[{}]", trace.device_name, trace.parameter),
        trace.values.as_slice(),
    );
    insert_case_variants(
        signals,
        &format!("{}:{}", trace.device_name, trace.parameter),
        trace.values.as_slice(),
    );
    if is_device_lead_current_accessor(&operator) {
        insert_case_variants(
            signals,
            &format!("{operator}({})", trace.device_name),
            trace.values.as_slice(),
        );
    }
    // Xyce's lead power, which it also spells W().
    if operator == "P" {
        for accessor in ["P", "W"] {
            insert_case_variants(
                signals,
                &format!("{accessor}({})", trace.device_name),
                trace.values.as_slice(),
            );
        }
    }
}

/// Build the measurement signal table for a transient result.
pub fn transient_signal_map(result: &TransientResult) -> HashMap<String, &[Value]> {
    let mut signals: HashMap<String, &[Value]> = HashMap::new();

    // The time axis itself, so `FIND TIME WHEN V(out)=...` works.
    insert_case_variants(&mut signals, "Time", result.time.as_slice());

    let authoritative_node_names = result
        .node_names
        .iter()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    // An event-only net contributes no voltage spelling at all. Inserting its
    // empty column would make `V(q)` resolve to a signal with no samples,
    // which fails later with a row complaint instead of saying what is wrong.
    let event_only = result.event_only_node_mask();
    for (index, waveform) in result.voltages.iter().enumerate() {
        if event_only.get(index).copied().unwrap_or(false) {
            continue;
        }
        // A column the run did not retain carries no samples, so it is no
        // spelling either: a converter's private event endpoint keeps an
        // empty column and, unless `.ESAVE` lists it, no trace that would
        // mark it event-only. Inserting it would fail the whole table's
        // length check, and every card with it, over a name no card asked for.
        if !result.time.is_empty() && waveform.is_empty() {
            continue;
        }
        let fallback = (index + 1).to_string();
        let raw = if let Some(name) = result.node_names.get(index).filter(|name| !name.is_empty()) {
            name.clone()
        } else {
            // An ordinal is a last-resort name only when result metadata is
            // absent. It must never replace an authoritative numeric SPICE
            // node that happens to occupy a different solver position.
            if authoritative_node_names.contains(&fallback.to_ascii_lowercase()) {
                continue;
            }
            fallback
        };

        insert_wrapped_variants(&mut signals, 'V', &raw, waveform.as_slice());
        insert_case_variants(&mut signals, &raw, waveform.as_slice());
        // A Verilog-A instance's named branch current is one of its
        // unknowns, kept where a node's voltage is under `X1:br`, which no
        // node is named: `I(X1:br)` reads it too.
        if raw.contains(':') {
            insert_wrapped_variants(&mut signals, 'I', &raw, waveform.as_slice());
        }
    }

    // A metered Verilog-A terminal's label (`x1:iout`) is a branch of the
    // result, and the meter reports its current under the same name
    // (`@x1[iout]`). Where the run did not keep the branch's samples, the
    // report of that name is the branch's current.
    let reported: HashMap<String, &[Value]> = result
        .device_op_traces
        .iter()
        .filter(|trace| !trace.values.is_empty())
        .map(|trace| {
            (
                format!("{}:{}", trace.device_name, trace.parameter).to_ascii_lowercase(),
                trace.values.as_slice(),
            )
        })
        .collect();
    for (index, waveform) in result.branch_currents.iter().enumerate() {
        if let Some(name) = result.branch_names.get(index).filter(|n| !n.is_empty()) {
            let values = if waveform.is_empty() && name.contains(':') {
                reported
                    .get(&name.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(waveform.as_slice())
            } else {
                waveform.as_slice()
            };
            insert_wrapped_variants(&mut signals, 'I', name, values);
        }
    }

    // Xyce's exactly two-character I* operators include device-lead currents
    // (ID/IG/IS/IB, IC/IB/IE, and hierarchical variants). RSpice
    // records those canonical device outputs in the typed operating-point
    // trace namespace rather than pretending that every lead is an MNA branch.
    for trace in &result.device_op_traces {
        insert_device_op_trace_spellings(&mut signals, trace);
    }
    for trace in &result.store_traces {
        if trace.limit_probe().is_none() {
            insert_case_variants(&mut signals, &trace.name, trace.values.as_slice());
        }
    }
    // Last, so no other trace's case variant shadows a parameter's own name.
    for trace in &result.device_op_traces {
        insert_exact_parameter_spellings(
            &mut signals,
            &format!("{}:{}", trace.device_name, trace.parameter),
            trace.values.as_slice(),
        );
    }

    signals
}

/// The transient signal table a `.MEASURE` reads: only the columns the run
/// retained. A builder-inserted converter's branch
/// (`i(__rspice_auto_real_to_v_2#out)`) keeps an empty column, and the
/// table's length check would fail every card over a name no card asked for.
/// An output column still sees such a branch: `N(x1:iinp)` is a current
/// because the result names `x1:iinp`, a label of the meter `x1:inp`, as a
/// branch, retained or not.
pub(crate) fn retained_transient_signal_map(result: &TransientResult) -> HashMap<String, &[Value]> {
    let mut signals = transient_signal_map(result);
    if !result.time.is_empty() {
        signals.retain(|_, values| !values.is_empty());
    }
    signals
}

/// The finite columns an integral, average or RMS can read across a jump.
/// Use the same bound expression as the evaluator so a bare node inside
/// arithmetic or a function is not mistaken for part of a probe name.
pub(crate) fn transient_integrand_reads(
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<HashSet<String>, SimulationError> {
    let mut reads = HashSet::new();
    for m in &netlist.measurements {
        if !m.analysis.eq_ignore_ascii_case("TRAN") {
            continue;
        }
        let signal = match &m.measure_type {
            MeasureType::Integ { signal, .. }
            | MeasureType::Avg { signal, .. }
            | MeasureType::Rms { signal, .. } => signal,
            _ => continue,
        };
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let Some(body) = signal.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
            reads.insert(canonical_measure_signal_name(signal));
            continue;
        };
        // Evaluation reports invalid expressions on their own statement.
        let Ok(expression) = netlist.params.parse_output_operand(body) else {
            continue;
        };
        let prepared =
            match LivePreparedExpression::compile_with_abort(&expression, &netlist.params, abort) {
                Ok(prepared) => prepared,
                Err(LivePreparedExpressionCompileError::Aborted) => {
                    return Err(SimulationError::Aborted);
                }
                Err(LivePreparedExpressionCompileError::Detail(_)) => continue,
            };
        reads.extend(
            prepared
                .probes
                .into_values()
                .map(|probe| probe.canonical_signal),
        );
        reads.extend(
            prepared
                .parameters
                .into_values()
                .filter(|read| !read.is_axis_symbol)
                .map(|read| read.canonical_signal),
        );
    }
    Ok(reads)
}

fn insert_current_limits<'a>(
    result: &'a TransientResult,
    signals: &mut HashMap<String, &'a [Value]>,
) {
    for trace in &result.store_traces {
        if let Some(probe) = trace.limit_probe()
            && trace.values.len() == result.time.len()
        {
            signals.insert(outgoing_name(probe), &trace.values);
            if let Some(node) = probe.strip_prefix("V(").and_then(|p| p.strip_suffix(')')) {
                signals.insert(outgoing_name(node), &trace.values);
            } else if let Some(device) = probe.strip_prefix("I(").and_then(|p| p.strip_suffix(')'))
            {
                for name in [format!("@{device}[I]"), format!("{device}:I")] {
                    signals.insert(outgoing_name(&name), &trace.values);
                }
            } else if let Some(device) = probe.strip_prefix("P(").and_then(|p| p.strip_suffix(')'))
            {
                // The incoming power column is also a device parameter.
                for name in [
                    format!("W({device})"),
                    format!("@{device}[P]"),
                    format!("{device}:P"),
                ] {
                    signals.insert(outgoing_name(&name), &trace.values);
                }
            }
        }
    }
}

/// One continuous Xyce `PARAM`/`EQN` measurement evaluated at every
/// transient result point.
#[derive(Debug, Clone, PartialEq)]
pub struct EquationMeasureTrace {
    pub name: String,
    pub values: Vec<Value>,
    /// Per-row IEEE numeric validity, always aligned one-to-one with `values`.
    /// Xyce exposes an undefined live measure as a raw NaN and can overwrite
    /// it at a later accepted point; retaining that value and an explicit
    /// validity bit preserves both behaviors.
    pub valid: Vec<bool>,
    /// Whether at least one point landed inside the measure's time window.
    pub initialized: bool,
}

struct LiveMeasureProgram<'a> {
    statement: &'a MeasureStatement,
    canonical_name: String,
    state: Option<LiveMeasureState>,
    current: Value,
    initialized: bool,
    values: Vec<Value>,
    valid: Vec<bool>,
    store_trace: bool,
    requires_live_evaluation: bool,
    observation: Option<impulse_measure::Integral<'a>>,
    singular: Option<impulse_measure::Boundary>,
    primitive_sources: Vec<usize>,
    strict_failures: bool,
    failure: Option<String>,
}

/// Mutable view of live scalar results at one accepted analysis point.
/// Reading a FileError result is observable in Xyce: the first actual getter
/// read freezes its prefix aggregate. Keeping that operation here lets lazy
/// expression evaluation trigger it at the selected branch, rather than from
/// a conservative dependency pre-pass.
struct LiveMeasureReadContext<'program, 'netlist> {
    programs: &'program mut [LiveMeasureProgram<'netlist>],
    current_values: &'program mut HashMap<String, Value>,
    program_indices: &'program HashMap<String, usize>,
    row: usize,
    axis: &'program [Value],
    query_axis: Option<Value>,
    primitive_window: Option<(Value, Value)>,
    boundary: Option<impulse_measure::Boundary>,
    abort: &'program dyn AbortSignal,
    cancelled: bool,
}

/// One row of the series a live measurement is being advanced over.
#[derive(Clone, Copy)]
struct LiveMeasureRow {
    row: usize,
    axis_value: Value,
    starts_segment: bool,
}

/// The window a live condition is only allowed to fire inside.
#[derive(Clone, Copy)]
struct LiveConditionWindow {
    lower: Value,
    upper: Value,
    exclusive_lower: Option<Value>,
}

/// One row of the series a live selection is being advanced over, with the
/// axis bounds and direction it is judged against.
#[derive(Clone, Copy)]
struct LiveSelectionRow {
    row: usize,
    axis_value: Value,
    ascending: bool,
    axis_minimum: Value,
    axis_maximum: Value,
    starts_segment: bool,
}

impl LiveMeasureReadContext<'_, '_> {
    fn read_measure(&mut self, canonical_name: &str) -> Result<Option<Value>, String> {
        if let Some(&index) = self.program_indices.get(canonical_name) {
            let sources = &self
                .programs
                .get(index)
                .ok_or("invalid current primitive consumer index")?
                .primitive_sources;
            for &source in sources {
                let Some(observation) = &self
                    .programs
                    .get(source)
                    .ok_or("invalid current primitive source index")?
                    .observation
                else {
                    continue;
                };
                let boundary = if let Some(time) = self.query_axis {
                    observation.boundary_at(time, self.abort)
                } else if let Some((lower, upper)) = self.primitive_window {
                    observation.first_boundary_in_window(lower, upper, self.abort)
                } else {
                    continue;
                }
                .map_err(|error| error.to_string())?;
                if let Some(boundary) = boundary {
                    self.boundary = Some(boundary);
                    return Err(if self.primitive_window.is_some() {
                        format!(
                            "measurement '{canonical_name}' contains current impulse primitives inside the requested interval; generalized interval-operator composition is not yet implemented ({boundary})"
                        )
                    } else {
                        format!("measurement '{canonical_name}' is unavailable: {boundary}")
                    });
                }
            }
        }
        if let Some(&program_index) = self.program_indices.get(canonical_name)
            && let Some(program) = self.programs.get_mut(program_index)
        {
            if program.strict_failures
                && let Some(error) = &program.failure
            {
                return Err(format!(
                    "measurement '{}' is unavailable: {error}",
                    program.statement.name
                ));
            }
            let boundary = if let (Some(time), Some(observation)) =
                (self.query_axis, program.observation.as_ref())
            {
                // FIND/DERIV at a regular point use the primitive's regular
                // part for interpolation. Test the actual requested point,
                // including an event between accepted rows.
                observation
                    .boundary_at(time, self.abort)
                    .map_err(|error| error.to_string())?
            } else {
                program.singular
            };
            if let Some(boundary) = boundary {
                self.boundary = Some(boundary);
                return Err(format!(
                    "measurement '{}' is unavailable: {boundary}",
                    program.statement.name
                ));
            }
            if freeze_live_file_error(program, self.row, self.axis) {
                let (name, current) = (program.canonical_name.clone(), program.current);
                if let Some(slot) = self.current_values.get_mut(&name) {
                    *slot = current;
                }
            }
            if program.strict_failures
                && let Some(error) = &program.failure
            {
                return Err(format!(
                    "measurement '{}' is unavailable: {error}",
                    program.statement.name
                ));
            }
        }
        Ok(self.current_values.get(canonical_name).copied())
    }
}

#[derive(Debug)]
struct LiveMeasureOperand {
    authored: String,
    canonical_authored: String,
    canonical_signal: String,
    is_axis_symbol: bool,
    expression: Option<Box<LivePreparedExpression>>,
    raw_operator: Option<Box<LiveRawOutputOperator>>,
    alternate_signal: Option<String>,
    dependencies: Vec<String>,
}

#[derive(Debug)]
struct LivePreparedExpression {
    evaluator: PreparedExpression,
    probes: HashMap<String, LiveRawOutputOperator>,
    parameters: HashMap<String, LiveExpressionParameter>,
}

#[derive(Debug)]
struct LiveExpressionParameter {
    canonical_measure: String,
    canonical_signal: String,
    is_axis_symbol: bool,
    context_value: Option<ComplexValue>,
}

enum LivePreparedExpressionCompileError {
    Aborted,
    Detail(String),
}

impl LivePreparedExpression {
    fn compile(
        expression: &NetExpr,
        params: &crate::netlist::ParamContext,
    ) -> Result<Self, String> {
        match Self::compile_with_abort(expression, params, &NoAbort) {
            Ok(expression) => Ok(expression),
            Err(LivePreparedExpressionCompileError::Detail(detail)) => Err(detail),
            Err(LivePreparedExpressionCompileError::Aborted) => Err(
                "live expression compilation reported cancellation without an abort source"
                    .to_string(),
            ),
        }
    }

    fn compile_with_abort(
        expression: &NetExpr,
        params: &crate::netlist::ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<Self, LivePreparedExpressionCompileError> {
        Self::compile_using(params, abort, false, |bindings| {
            PreparedExpression::compile_with_bindings(expression, params, &HashSet::new(), bindings)
        })
    }

    /// Compile an output expression's call graph, each function body once.
    fn compile_output_with_abort(
        output: &OutputExpression,
        params: &crate::netlist::ParamContext,
        abort: &dyn AbortSignal,
    ) -> Result<Self, LivePreparedExpressionCompileError> {
        Self::compile_using(params, abort, true, |bindings| {
            PreparedExpression::compile_output(
                output.root(),
                output,
                params,
                &HashSet::new(),
                bindings,
            )
        })
    }

    /// Compile with each probe accessor bound to a typed external read, an
    /// output card's `D(node)` among them where `digital` is set.
    fn compile_using(
        params: &crate::netlist::ParamContext,
        abort: &dyn AbortSignal,
        digital: bool,
        compile: impl FnOnce(
            &mut dyn FnMut(&NetExpr) -> Result<Option<String>, crate::netlist::expr::ExprError>,
        ) -> Result<PreparedExpression, crate::netlist::expr::ExprError>,
    ) -> Result<Self, LivePreparedExpressionCompileError> {
        let mut probes = HashMap::new();
        let mut compilation_aborted = false;
        let evaluator = compile(&mut |node| {
            if abort.is_aborted() {
                compilation_aborted = true;
                return Err(crate::netlist::expr::ExprError::InvalidArgument(
                    "expression compilation aborted".to_owned(),
                ));
            }
            // Bind V(a)-V(b) as a pair too. DC observations can carry
            // a drop smaller than one ULP of either operand. Preserve
            // single-ended semantics for AC magnitudes and other data.
            if let NetExpr::BinOp {
                op: crate::netlist::expr::BinOpKind::Sub,
                left,
                right,
            } = node
                && let (Some(a), Some(b)) =
                    (single_voltage(left, params), single_voltage(right, params))
            {
                let key = format!("\0RSPICE_LIVE_PROBE_{}", probes.len());
                let mut probe = LiveRawOutputOperator::compile(&format!("V({a},{b})"))
                    .map_err(crate::netlist::expr::ExprError::InvalidArgument)?;
                if let Some(voltage) = &mut probe.voltage {
                    voltage.subtract_singles = true;
                }
                probes.insert(key.clone(), probe);
                return Ok(Some(key));
            }
            let NetExpr::FnCall { name, args } = node else {
                return Ok(None);
            };
            let digital = digital && name.eq_ignore_ascii_case("D");
            if params.has_function(name)
                || !(digital
                    || is_equation_probe_accessor(name)
                    || is_equation_noise_accessor(name)
                    || is_equation_generic_output_accessor(name))
            {
                return Ok(None);
            }
            let prefix = name.to_ascii_uppercase();
            let arguments = args
                .iter()
                .map(|argument| {
                    equation_probe_argument(Some(argument)).ok_or_else(|| {
                        crate::netlist::expr::ExprError::InvalidArgument(format!(
                            "{prefix}() in measurement has an invalid argument"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let authored = format!("{prefix}({})", arguments.join(","));
            // Parsed identifiers cannot contain NUL. The compiler stores
            // this as a typed external node, separate from formal arguments.
            let key = format!("\0RSPICE_LIVE_PROBE_{}", probes.len());
            let probe = if digital {
                LiveRawOutputOperator::column(&authored)
            } else {
                LiveRawOutputOperator::compile(&authored)
                    .map_err(crate::netlist::expr::ExprError::InvalidArgument)?
            };
            probes.insert(key.clone(), probe);
            Ok(Some(key))
        });
        if compilation_aborted || abort.is_aborted() {
            return Err(LivePreparedExpressionCompileError::Aborted);
        }
        let evaluator = evaluator.map_err(|error| {
            LivePreparedExpressionCompileError::Detail(format!(
                "failed to prepare live expression: {error}"
            ))
        })?;
        let mut parameters = HashMap::new();
        evaluator.visit_runtime_parameters(|name| {
            if abort.is_aborted() {
                compilation_aborted = true;
                return;
            }
            if !probes.contains_key(name) {
                let canonical_measure = name.to_ascii_uppercase();
                parameters
                    .entry(name.to_string())
                    .or_insert_with(|| LiveExpressionParameter {
                        context_value: params.get_complex(name),
                        is_axis_symbol: matches!(
                            canonical_measure.as_str(),
                            "TIME" | "FREQ" | "FREQUENCY" | "HERTZ"
                        ),
                        canonical_signal: canonical_measure_signal_name(name),
                        canonical_measure,
                    });
            }
        });
        if compilation_aborted || abort.is_aborted() {
            return Err(LivePreparedExpressionCompileError::Aborted);
        }
        Ok(Self {
            evaluator,
            probes,
            parameters,
        })
    }

    fn value(
        &mut self,
        row: usize,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
    ) -> Result<ComplexValue, String> {
        self.value_with(row, signals, params, reads.abort, &mut |name| {
            reads.read_measure(name)
        })
        .map_err(|error| match error {
            ExpressionEvaluationError::Aborted => {
                reads.cancelled = true;
                "expression evaluation aborted".to_owned()
            }
            ExpressionEvaluationError::Expression(error) => error.to_string(),
        })
    }

    fn value_with(
        &mut self,
        row: usize,
        signals: &CanonicalMeasureSignalIndex<'_>,
        params: &crate::netlist::ParamContext,
        abort: &dyn AbortSignal,
        read_measure: &mut impl FnMut(&str) -> Result<Option<Value>, String>,
    ) -> Result<ComplexValue, ExpressionEvaluationError> {
        let probes = &self.probes;
        let parameters = &self.parameters;
        self.evaluator.evaluate_with_abort(
            params,
            &mut |name| {
                if let Some(probe) = probes.get(name) {
                    return probe
                        .value(row, signals)
                        .map(|value| Some(ComplexValue::from(value)))
                        .map_err(crate::netlist::expr::ExprError::InvalidArgument);
                }
                let Some(parameter) = parameters.get(name) else {
                    return Ok(None);
                };
                if !parameter.is_axis_symbol
                    && let Some(value) = read_measure(&parameter.canonical_measure)
                        .map_err(crate::netlist::expr::ExprError::InvalidArgument)?
                {
                    return Ok(Some(ComplexValue::from(value)));
                }
                if let Some(value) = lookup_equation_signal_canonical_optional(
                    signals,
                    name,
                    &parameter.canonical_signal,
                    row,
                )
                .map_err(crate::netlist::expr::ExprError::InvalidArgument)?
                {
                    return Ok(Some(ComplexValue::from(value)));
                }
                if parameter.is_axis_symbol
                    && let Some(value) = read_measure(&parameter.canonical_measure)
                        .map_err(crate::netlist::expr::ExprError::InvalidArgument)?
                {
                    return Ok(Some(ComplexValue::from(value)));
                }
                Ok(signals
                    .parameter(name, row)
                    .map_err(crate::netlist::expr::ExprError::InvalidArgument)?
                    .or(parameter.context_value))
            },
            abort,
        )
    }
}

impl LiveMeasureOperand {
    fn compile(authored: &str, params: &crate::netlist::ParamContext) -> Result<Self, String> {
        let parsed_expression = authored
            .strip_prefix('{')
            .and_then(|value| value.strip_suffix('}'))
            .map(|body| params.parse_output_operand(body))
            .transpose()
            .map_err(|error| format!("invalid measurement expression '{authored}': {error}"))?;
        let canonical_authored = authored.to_ascii_uppercase();
        let canonical_signal = canonical_measure_signal_name(authored);
        let is_axis_symbol = matches!(
            canonical_authored.as_str(),
            "TIME" | "FREQ" | "FREQUENCY" | "HERTZ"
        );
        let mut dependencies = vec![canonical_authored.clone()];
        let expression = if let Some(expression) = parsed_expression {
            let prepared = LivePreparedExpression::compile(&expression, params)?;
            dependencies.extend(
                prepared
                    .parameters
                    .values()
                    .map(|parameter| parameter.canonical_measure.clone()),
            );
            Some(Box::new(prepared))
        } else {
            None
        };
        if expression.is_some() {
            dependencies.retain(|name| name != &canonical_authored);
        }
        dependencies.sort();
        dependencies.dedup();
        Ok(Self {
            authored: authored.to_string(),
            canonical_authored,
            canonical_signal,
            is_axis_symbol,
            expression,
            raw_operator: LiveRawOutputOperator::compile(authored).ok().map(Box::new),
            alternate_signal: match crate::netlist::parse_save_probe(authored) {
                Some(SaveSignal::DeviceParam { device, param }) => Some(
                    canonical_measure_signal_name(&format!("@{device}[{param}]")),
                ),
                _ => None,
            },
            dependencies,
        })
    }

    fn value(
        &mut self,
        row: usize,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
    ) -> Result<Value, String> {
        if !self.is_axis_symbol
            && let Some(value) = reads.read_measure(&self.canonical_authored)?
        {
            return Ok(value);
        }
        if let Some(value) = lookup_equation_signal_canonical_optional(
            signals,
            &self.authored,
            &self.canonical_signal,
            row,
        )? {
            return Ok(value);
        }
        if self.is_axis_symbol
            && let Some(value) = reads.read_measure(&self.canonical_authored)?
        {
            return Ok(value);
        }
        if let Some(operator) = &self.raw_operator
            && !operator.internal_candidates.is_empty()
        {
            return operator.value(row, signals);
        }
        if let Some(alias) = &self.alternate_signal
            && let Some(value) =
                lookup_equation_signal_canonical_optional(signals, &self.authored, alias, row)?
        {
            return Ok(value);
        }
        if let Some(operator) = &self.raw_operator {
            return operator.value(row, signals);
        }
        let Some(expression) = &mut self.expression else {
            return Err(format!("Signal '{}' not found", self.authored));
        };
        let value = expression.value(row, signals, reads, params)?;
        Ok(crate::netlist::expr::normalize_xyce_expression_component(
            value.re,
        ))
    }
}

enum LiveExtremum {
    Minimum,
    Maximum,
    PeakToPeak,
}

enum LiveMeasureState {
    Equation {
        source: LiveEquationSource,
        dependencies: Vec<String>,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
    },
    Extremum {
        signal: LiveMeasureOperand,
        lower: Value,
        upper: Value,
        kind: LiveExtremum,
        crossing: Option<crate::analysis::measure::RiseFallCrossTracker>,
        interpolate_ends: bool,
        previous: Option<(Value, Value)>,
        range: Option<(Value, Value)>,
    },
    OnOff {
        statistic: crate::netlist::measure::OnOffStatistic,
        signal: LiveMeasureOperand,
        from: Option<Value>,
        to: Option<Value>,
        td: Option<Value>,
        on: Value,
        off: Value,
        minval: Value,
        accumulator: crate::analysis::measure::OnOffAccumulator,
    },
    IntegralStatistic {
        signal: LiveMeasureOperand,
        lower: Value,
        upper: Value,
        mode: Accumulation,
        direction: Value,
        window: WindowedIntegral,
        previous: Option<(Value, Value)>,
    },
    ErrorFunction {
        measured: LiveMeasureOperand,
        comparison: LiveMeasureOperand,
        norm: ErrorFunctionNorm,
        lower: Value,
        upper: Value,
        minval: Value,
        ymin: Value,
        ymax: Value,
        sum: Value,
        count: usize,
    },
    Point {
        signal: Option<LiveMeasureOperand>,
        at: Option<Value>,
        condition: Option<Box<LiveCondition>>,
        lower: Value,
        upper: Value,
        minval: Value,
        kind: LivePointKind,
        previous_signal: Option<(Value, Value)>,
        negative_results: VecDeque<LivePointCandidate>,
        complete: bool,
    },
    Delay(Box<LiveDelayState>),
    FileError {
        signal: LiveMeasureOperand,
        samples: Vec<Value>,
        frozen: bool,
    },
    Param {
        source: LiveEquationSource,
        dependencies: Vec<String>,
    },
    /// A value only the finished run has, as FOUR's: Xyce computes it once
    /// the transient ends, so a trace of it reads the default throughout
    /// (Xyce's own MEASURE/FourierTest.cir.prn prints 0 at every step).
    FinishedRun,
}

enum LiveEquationSource {
    Expression(LivePreparedExpression),
    RawReference {
        authored: String,
        canonical_measure: String,
        canonical_signal: String,
    },
    RawOutputOperator(LiveRawOutputOperator),
}

#[derive(Debug)]
struct LiveRawOutputOperator {
    authored: String,
    canonical_signal: String,
    voltage: Option<LiveVoltageOutputOperator>,
    current: Option<LiveCurrentOutputOperator>,
    /// What `N(X1:gm)` may name, each as spelled and in canonical form.
    internal_candidates: Vec<(String, String)>,
}

#[derive(Debug)]
struct LiveVoltageOutputOperator {
    subtract_singles: bool,
    prefix: String,
    arguments: Vec<LiveVoltageNode>,
}

#[derive(Debug)]
struct LiveVoltageNode {
    authored: String,
    voltage: String,
    real: String,
    imaginary: String,
}

#[derive(Debug)]
struct LiveCurrentOutputOperator {
    prefix: String,
    authored: String,
    canonical_signal: String,
}

impl LiveRawOutputOperator {
    /// The signal `authored` names as it stands.
    fn column(authored: &str) -> Self {
        Self {
            authored: authored.to_string(),
            canonical_signal: canonical_measure_signal_name(authored),
            voltage: None,
            current: None,
            internal_candidates: Vec::new(),
        }
    }

    fn compile(authored: &str) -> Result<Self, String> {
        let (name, arguments) = split_equation_output_operator(authored)
            .ok_or_else(|| format!("invalid raw equation output operator '{authored}'"))?;
        let prefix = name.to_ascii_uppercase();
        let valid = matches!(prefix.as_str(), "N" | "P" | "W" | "DNO" | "DNI")
            || is_current_output_accessor(&prefix)
            || is_equation_voltage_accessor(&prefix)
            || is_equation_rf_accessor(&prefix);
        if !valid {
            return Err(format!(
                "unsupported raw equation output operator '{authored}'"
            ));
        }
        let voltage = if is_equation_voltage_accessor(&prefix) {
            if !(1..=2).contains(&arguments.len()) {
                return Err(format!(
                    "{prefix}() in continuous measure requires one or two arguments"
                ));
            }
            Some(LiveVoltageOutputOperator {
                subtract_singles: false,
                prefix: prefix.clone(),
                arguments: arguments
                    .iter()
                    .cloned()
                    .map(|authored| LiveVoltageNode {
                        voltage: canonical_measure_signal_name(&format!("V({authored})")),
                        real: canonical_measure_signal_name(&format!("VR({authored})")),
                        imaginary: canonical_measure_signal_name(&format!("VI({authored})")),
                        authored,
                    })
                    .collect(),
            })
        } else {
            None
        };
        let mut internal_candidates = Vec::new();
        if prefix == "N" {
            let [symbol] = arguments.as_slice() else {
                return Err("N() in continuous measure requires exactly one argument".to_string());
            };
            // Preserve the same node-first lookup for an expression probe as
            // for a direct output request, then try the device parameter.
            let mut candidate = |spelled: String| {
                let canonical = canonical_measure_signal_name(&spelled);
                internal_candidates.push((spelled, canonical));
            };
            candidate(format!("V({symbol})"));
            candidate(symbol.clone());
            if let Some((device, parameter)) = symbol.rsplit_once(':') {
                candidate(format!("@{device}[{parameter}]"));
            }
        }
        let current = if is_current_projection_accessor(&prefix) {
            let [device] = arguments.as_slice() else {
                return Err(format!(
                    "{prefix}() in continuous measure requires exactly one argument"
                ));
            };
            let authored = format!("I({device})");
            Some(LiveCurrentOutputOperator {
                prefix,
                canonical_signal: canonical_measure_signal_name(&authored),
                authored,
            })
        } else {
            None
        };
        Ok(Self {
            authored: authored.to_string(),
            canonical_signal: canonical_measure_signal_name(authored),
            voltage,
            current,
            internal_candidates,
        })
    }

    fn value(
        &self,
        row: usize,
        signals: &CanonicalMeasureSignalIndex<'_>,
    ) -> Result<Value, String> {
        if let Some(voltage) = &self.voltage
            && voltage.subtract_singles
            && let [p, n] = voltage.arguments.as_slice()
        {
            let single = |node: &LiveVoltageNode| {
                if node.authored == "0" {
                    return Ok(0.0);
                }
                lookup_equation_signal_canonical_optional(
                    signals,
                    &node.authored,
                    &node.voltage,
                    row,
                )?
                .ok_or_else(|| {
                    format!(
                        "continuous measure signal 'V({})' is unavailable at row {row}",
                        node.authored
                    )
                })
            };
            let (a, b) = (single(p)?, single(n)?);
            if crate::circuit::DcVoltageDrops::needs_resolution(a, b)
                && let Some(value) = lookup_equation_signal_canonical_optional(
                    signals,
                    &self.authored,
                    &self.canonical_signal,
                    row,
                )?
                && crate::circuit::DcVoltageDrops::improves(a, b, value)
                && signals.get_canonical(&p.authored, &p.imaginary)?.is_none()
                && signals.get_canonical(&n.authored, &n.imaginary)?.is_none()
            {
                return Ok(value);
            }
            return Ok(a - b);
        }
        // N(...) must consult the node before a preformatted alias that may
        // also have been populated from an identically named device output.
        if let Some((spelled, voltage)) = self.internal_candidates.first()
            && let Some(value) =
                lookup_equation_signal_canonical_optional(signals, spelled, voltage, row)?
        {
            return Ok(value);
        }
        if let Some(value) = lookup_equation_signal_canonical_optional(
            signals,
            &self.authored,
            &self.canonical_signal,
            row,
        )? {
            return Ok(value);
        }
        for (spelled, candidate) in &self.internal_candidates {
            if let Some(value) =
                lookup_equation_signal_canonical_optional(signals, spelled, candidate, row)?
            {
                return Ok(value);
            }
        }
        if let Some(current) = &self.current
            && let Some(value) = lookup_equation_signal_canonical_optional(
                signals,
                &current.authored,
                &current.canonical_signal,
                row,
            )?
        {
            let magnitude = value.abs();
            return Ok(match current.prefix.as_str() {
                "I" | "IR" => value,
                "II" => 0.0,
                "IM" => magnitude,
                "IP" => signals.phase_unit.express(0.0_f64.atan2(value)),
                "IDB" => 20.0 * magnitude.log10(),
                other => {
                    return Err(format!(
                        "continuous measure current accessor '{other}' is not supported"
                    ));
                }
            });
        }
        let Some(voltage) = &self.voltage else {
            return Err(format!(
                "continuous measure signal '{}' is unavailable at row {row}",
                self.authored
            ));
        };
        let node_component = |component: &str, node: &LiveVoltageNode| -> Result<Value, String> {
            if node.authored == "0" {
                return Ok(0.0);
            }
            let canonical = match component {
                "V" => &node.voltage,
                "VR" => &node.real,
                "VI" => &node.imaginary,
                other => {
                    return Err(format!(
                        "continuous measure voltage component '{other}' is not supported"
                    ));
                }
            };
            if let Some(value) =
                lookup_equation_signal_canonical_optional(signals, &node.authored, canonical, row)?
            {
                return Ok(value);
            }
            if component == "VR"
                && let Some(value) = lookup_equation_signal_canonical_optional(
                    signals,
                    &node.authored,
                    &node.voltage,
                    row,
                )?
            {
                return Ok(value);
            }
            Err(format!(
                "continuous measure signal '{component}({})' is unavailable at row {row}",
                node.authored
            ))
        };
        let unavailable = || {
            format!(
                "continuous measure signal '{}' is unavailable at row {row}",
                self.authored
            )
        };
        let (positive, negative) = match voltage.arguments.as_slice() {
            [only] => {
                return if voltage.prefix == "V" {
                    node_component("V", only)
                } else {
                    Err(unavailable())
                };
            }
            [positive, negative, ..] => (positive, negative),
            [] => return Err(unavailable()),
        };
        match voltage.prefix.as_str() {
            "V" | "VR" => Ok(node_component("VR", positive)? - node_component("VR", negative)?),
            "VI" => Ok(node_component("VI", positive)? - node_component("VI", negative)?),
            "VM" | "VP" | "VDB" => {
                let real = node_component("VR", positive)? - node_component("VR", negative)?;
                let imaginary = node_component("VI", positive)? - node_component("VI", negative)?;
                let magnitude = real.hypot(imaginary);
                Ok(match voltage.prefix.as_str() {
                    "VM" => magnitude,
                    "VP" => signals.phase_unit.express(imaginary.atan2(real)),
                    "VDB" => 20.0 * magnitude.log10(),
                    other => {
                        return Err(format!(
                            "continuous measure voltage accessor '{other}' is not supported"
                        ));
                    }
                })
            }
            other => Err(format!(
                "continuous measure voltage accessor '{other}' is not supported"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum LivePointKind {
    When,
    Find,
    Derivative,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LivePointCandidate {
    Defined(Value),
    Undefined,
}

impl LivePointCandidate {
    fn numeric_value(&self) -> Value {
        match self {
            Self::Defined(value) => *value,
            Self::Undefined => Value::NAN,
        }
    }
}

struct LiveCondition {
    left: LiveMeasureOperand,
    right: LiveConditionOperand,
    edge: EdgeType,
    number: isize,
    minval: Value,
    match_count: usize,
    negative_events: VecDeque<LiveConditionEvent>,
    previous: Option<(Value, Value, Value)>,
}

#[derive(Debug, Default, Clone, Copy)]
struct LiveConditionUpdate {
    current: Option<LiveConditionEvent>,
    selected: Option<LiveConditionEvent>,
}

#[derive(Debug, Clone, Copy)]
struct LiveConditionEvent {
    fraction: Value,
    axis: Value,
    current_within_minval: bool,
}

enum LiveConditionOperand {
    Constant(Value),
    Waveform(LiveMeasureOperand),
}

struct LiveDelayClause {
    at: Option<Value>,
    condition: Option<LiveDelayCondition>,
    td: Option<Value>,
    from: Option<Value>,
    to: Option<Value>,
    selected: Option<Value>,
    negative_events: VecDeque<Value>,
    minval: Value,
    legacy: bool,
}

struct LiveDelayState {
    trigger: LiveDelayClause,
    target: LiveDelayClause,
    frac_tracker: Option<LegacyFracDelayTracker>,
    axis_ascending: bool,
    axis_minimum: Value,
    axis_maximum: Value,
}

struct LiveDelayCondition {
    left: LiveMeasureOperand,
    right: LiveConditionOperand,
    tracker: DelayConditionTracker,
    number: isize,
}

/// Evaluate Xyce continuous equation measurements over a transient result.
///
/// Equations run in netlist statement order at each point. Consequently a
/// reference to an earlier equation observes its value from the current point,
/// while a forward reference observes that equation's previous/default value.
pub fn evaluate_tran_equation_measurements(
    netlist: &Netlist,
    result: &TransientResult,
) -> Result<Vec<EquationMeasureTrace>, String> {
    let alias_projection =
        InterfaceNodeAliasProjection::new(netlist, OutputAnalysisKind::Tran, result.time.len())?;
    let mut signals = retained_transient_signal_map(result);
    insert_current_limits(result, &mut signals);
    alias_projection.augment(&mut signals)?;
    let outgoing = outgoing_expressions(
        netlist,
        &measurements_for_analysis(netlist, "TRAN"),
        &result.time,
        &signals,
        &ResourceLimits::default(),
        &NoAbort,
    )
    .map_err(|error| error.to_string())?;
    for (name, waveform) in &outgoing {
        signals.insert(outgoing_name(name), waveform);
    }
    let evaluation = evaluate_equation_measurements_with_observations(
        netlist,
        "TRAN",
        &result.time,
        &signals,
        -1.0,
        None,
        Some(result),
        None,
        &HashSet::new(),
        &NoAbort,
    )
    .map_err(|error| match error {
        EquationMeasurementEvaluationError::Aborted => {
            "current measurement evaluation aborted".to_string()
        }
        EquationMeasurementEvaluationError::Detail(error) => private_endpoint_miss(&error, result)
            .or_else(|| event_only_signal_miss(&error, result))
            .unwrap_or(error),
    })?;
    for statement in measurements_for_analysis(netlist, "TRAN") {
        if matches!(statement.measure_type, MeasureType::Equation { .. })
            && let Some(failed) = evaluation
                .overrides
                .get(&statement.name.to_ascii_uppercase())
            && let Some(error) = &failed.error
        {
            return Err(error.clone());
        }
    }
    Ok(retain_equation_traces(netlist, "TRAN", evaluation.traces))
}

/// Evaluate Xyce continuous equation measurements over a DC sweep.
///
/// The swept value is the equation axis. Xyce initializes DC equations to
/// zero when no explicit `DEFAULT_VAL` is present and accepts window bounds
/// in either order. As with transient equations, statements execute in
/// netlist order at each sweep point and retain their last in-window value.
pub fn evaluate_dc_equation_measurements(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
) -> Result<Vec<EquationMeasureTrace>, String> {
    let Some(series) = DcSweepSeries::from_sweep(sweep).map_err(|error| error.to_string())? else {
        return Ok(Vec::new());
    };
    let alias_projection =
        InterfaceNodeAliasProjection::new(netlist, OutputAnalysisKind::Dc, series.axis().len())?;
    let mut signals = series.signal_map();
    alias_projection.augment(&mut signals)?;
    evaluate_equation_measurements(
        netlist,
        "DC",
        series.axis(),
        &signals,
        0.0,
        Some(dc_primary_sweep_is_ascending(netlist, series.axis())),
    )
    .map(|traces| retain_equation_traces(netlist, "DC", traces))
}

/// Physical type of one ordered scalar output column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputColumnKind {
    Voltage,
    Current,
    /// A digital node's level: 0, 1, or 0.5 where it is unknown.
    Digital,
    Scalar,
}

/// One fully evaluated source-authored output column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct OutputColumn {
    name: String,
    kind: OutputColumnKind,
    values: Vec<Value>,
}

impl OutputColumn {
    /// Decompose an evaluated column so output projection can describe it
    /// without reparsing the authored spelling.
    pub(crate) fn into_parts(self) -> (String, OutputColumnKind, Vec<Value>) {
        (self.name, self.kind, self.values)
    }
}

/// Typed failure at the ordered output-projection boundary.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OutputProjectionError {
    #[error("output projection aborted")]
    Aborted,
    #[error(transparent)]
    ResourceLimit(#[from] ResourceLimitError),
    #[error(
        "{analysis:?} output operand {operand_index} '{operand}' at {origin} failed{row_suffix}: {detail}",
        row_suffix = row.map(|row| format!(" at row {row}")).unwrap_or_default()
    )]
    Operand {
        analysis: OutputAnalysisKind,
        origin: NetlistSourceLocation,
        operand_index: usize,
        operand: String,
        row: Option<usize>,
        detail: String,
    },
}

/// Ordered output cards that select one analysis family.
///
/// `.PLOT` carries the same operand grammar and analysis qualifier as
/// `.PRINT`, so both are evaluated by this one resolver. Treating `.PLOT` as
/// a second, weaker path is exactly how an authored column goes missing when
/// a deck mixes the two cards.
fn matching_print_requests(netlist: &Netlist, analysis: OutputAnalysisKind) -> Vec<&OutputRequest> {
    netlist
        .output_requests
        .iter()
        .filter(|request| {
            matches!(
                request.directive,
                OutputDirectiveKind::Print | OutputDirectiveKind::Plot
            ) && request.analysis.is_none_or(|owned| owned == analysis)
        })
        .collect()
}

struct RealOutputProjectionPlan {
    column_count: usize,
    wildcard_voltage_nodes: Vec<WildcardVoltageNode>,
    expand_complete_voltage_wildcard: bool,
}

struct WildcardVoltageNode {
    lookup_name: String,
    display_name: String,
}

/// The Xyce `V()` wildcard an output operand names, if it is one.
///
/// Xyce expands any `V()` operand that holds a `*` or `?` against the
/// circuit's external node names, `*` matching any run of characters and
/// `?` exactly one (N_IO_OutputMgr.C:2960-2969, getVWildcardList;
/// makeRegexFromString, N_IO_WildcardSupport.C:41-68). A pattern that
/// matches no node yields no column.
fn voltage_wildcard(kind: &OutputOperandKind) -> Option<&str> {
    match kind {
        OutputOperandKind::Probe(SaveSignal::Voltage(node)) if node.contains(['*', '?']) => {
            Some(node)
        }
        _ => None,
    }
}

/// The wildcard nodes `pattern` selects, in the result's node order.
fn wildcard_voltage_matches<'a>(
    pattern: &str,
    nodes: &'a [WildcardVoltageNode],
) -> impl Iterator<Item = &'a WildcardVoltageNode> {
    let pattern = canonical_symbol(pattern);
    nodes
        .iter()
        .filter(move |node| pattern == "*" || xyce_wildcard_matches(&pattern, &node.display_name))
}

/// Whether `candidate` matches a Xyce output wildcard, where `*` stands for
/// any run of characters and `?` for exactly one (N_IO_WildcardSupport.C:66-68).
fn xyce_wildcard_matches(pattern: &str, candidate: &str) -> bool {
    let candidate = candidate.chars().collect::<Vec<_>>();
    // `reachable[i]` is true when the pattern read so far can end just
    // before `candidate[i]`; the trailing slot is the full match.
    let mut reachable = vec![false; candidate.len() + 1];
    if let Some(first) = reachable.first_mut() {
        *first = true;
    }
    for token in pattern.chars() {
        let mut next = vec![false; candidate.len() + 1];
        if token == '*' {
            let mut active = false;
            for (slot, reached) in next.iter_mut().zip(&reachable) {
                active |= *reached;
                *slot = active;
            }
        } else {
            for ((reached, expected), slot) in reachable
                .iter()
                .zip(&candidate)
                .zip(next.iter_mut().skip(1))
            {
                if *reached && (token == '?' || token == *expected) {
                    *slot = true;
                }
            }
        }
        reachable = next;
    }
    reachable.last().copied().unwrap_or(false)
}

/// What a real output projection knows about the result's node namespace.
///
/// The three travel together because `V(*)` needs all of them at once: the
/// names in MNA order, the count it must agree with, and which of those names
/// the result carries as logic rather than as a voltage. An analysis with no
/// event domain leaves `event_only` empty.
#[derive(Clone, Copy)]
struct RealOutputNodeMetadata<'a> {
    names: &'a [String],
    voltage_count: usize,
    event_only: &'a [bool],
}

fn ordered_wildcard_voltage_nodes(
    metadata: RealOutputNodeMetadata<'_>,
    netlist: &Netlist,
    namespace: &OutputNodeNamespace,
) -> Result<Vec<WildcardVoltageNode>, String> {
    let RealOutputNodeMetadata {
        names,
        voltage_count,
        event_only,
    } = metadata;
    if names.len() != voltage_count {
        return Err(format!(
            "V(*) requires complete node-name metadata, but the result has {} name(s) for {voltage_count} voltage vector(s)",
            names.len()
        ));
    }

    let mut seen = HashSet::new();
    let mut nodes = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        if name.trim().is_empty() {
            return Err("V(*) encountered an unnamed circuit node".to_string());
        }
        if netlist.ground_policy().is_ground(name) {
            continue;
        }
        // A wildcard asks for whatever the run has and asserts nothing about
        // any one net, so a net only the event domain resolves is skipped here
        // exactly as a net outside the public namespace is. Only a named
        // operand is refused.
        if event_only.get(index).copied().unwrap_or(false) {
            continue;
        }
        let canonical = canonical_symbol(name);
        if !namespace.external().contains(&canonical) {
            continue;
        }
        if !seen.insert(canonical.clone()) {
            return Err(format!(
                "V(*) encountered duplicate case-insensitive circuit node name '{name}'"
            ));
        }
        nodes.push(WildcardVoltageNode {
            lookup_name: name.clone(),
            display_name: if namespace.authored_top_level().contains(&canonical) {
                canonical
            } else {
                canonical.replace('.', ":")
            },
        });
    }
    Ok(nodes)
}

fn preflight_real_output_requests(
    requests: &[&OutputRequest],
    analysis: OutputAnalysisKind,
    point_count: usize,
    node_metadata: Option<RealOutputNodeMetadata<'_>>,
    netlist: &Netlist,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<RealOutputProjectionPlan, OutputProjectionError> {
    if abort.is_aborted() {
        return Err(OutputProjectionError::Aborted);
    }
    // Xyce defines direct PRINT voltage wildcards. Ngspice's `all`/`allv`
    // selectors and Spectre SAVE globs are different languages and remain
    // owned by their existing frontend paths.
    let expand_complete_voltage_wildcard =
        netlist.params.expression_dialect() == crate::config::ExpressionDialect::Xyce;
    let mut wildcard_voltage_nodes = None;
    let mut column_count = 0usize;
    for request in requests {
        if request.operands.len() != request.operand_kinds().len() {
            return Err(output_request_error(
                request,
                analysis,
                request.operands.len().min(request.operand_kinds().len()),
                None,
                format!(
                    "authored operand count {} does not match typed operand count {}",
                    request.operands.len(),
                    request.operand_kinds().len()
                ),
            ));
        }
        for (operand_index, kind) in request.operand_kinds().iter().enumerate() {
            let OutputOperandKind::Probe(_) = kind else {
                column_count = column_count.saturating_add(1);
                continue;
            };
            if expand_complete_voltage_wildcard && let Some(pattern) = voltage_wildcard(kind) {
                if wildcard_voltage_nodes.is_none() {
                    let Some(metadata) = node_metadata else {
                        return Err(output_request_error(
                            request,
                            analysis,
                            operand_index,
                            None,
                            "V(*) requires circuit node metadata".to_string(),
                        ));
                    };
                    let namespace = match collect_output_node_namespace_with_limits_and_abort(
                        netlist, limits, abort,
                    ) {
                        Ok(namespace) => namespace,
                        Err(crate::netlist::ParseWithAbortError::Aborted) => {
                            return Err(OutputProjectionError::Aborted);
                        }
                        Err(crate::netlist::ParseWithAbortError::Parse(error)) => {
                            return Err(output_request_error(
                                request,
                                analysis,
                                operand_index,
                                None,
                                format!(
                                    "V(*) external-node namespace could not be elaborated: {error}"
                                ),
                            ));
                        }
                    };
                    wildcard_voltage_nodes = Some(
                        ordered_wildcard_voltage_nodes(metadata, netlist, &namespace).map_err(
                            |detail| {
                                output_request_error(request, analysis, operand_index, None, detail)
                            },
                        )?,
                    );
                }
                column_count = column_count.saturating_add(
                    wildcard_voltage_nodes
                        .as_deref()
                        .map_or(0, |nodes| wildcard_voltage_matches(pattern, nodes).count()),
                );
            } else {
                column_count = column_count.saturating_add(1);
            }
        }
    }
    let requested_values = point_count.saturating_mul(column_count.saturating_add(1));
    ResourceLimitError::ensure(
        ResourceKind::ResultValues,
        requested_values,
        limits.max_result_values,
    )?;
    Ok(RealOutputProjectionPlan {
        column_count,
        wildcard_voltage_nodes: wildcard_voltage_nodes.unwrap_or_default(),
        expand_complete_voltage_wildcard,
    })
}

/// Evaluate source-authored real `.PRINT TRAN` requests in exact card and
/// operand order with cancellation and result-allocation enforcement.
fn evaluate_tran_output_columns_with_abort(
    netlist: &Netlist,
    result: &TransientResult,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<OutputColumn>, OutputProjectionError> {
    let authored = matching_print_requests(netlist, OutputAnalysisKind::Tran);
    let Some(&first_request) = authored.first() else {
        return Ok(Vec::new());
    };
    let named = digital::name_wildcards(&authored, netlist, result, limits, abort)?;
    let requests = named.iter().map(|request| &**request).collect::<Vec<_>>();
    let levels = digital::columns(&requests, netlist, result, abort)?;
    let event_only = result.event_only_node_mask();
    let projection = preflight_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        result.time.len(),
        Some(RealOutputNodeMetadata {
            names: &result.node_names,
            voltage_count: result.voltages.len(),
            event_only: &event_only,
        }),
        netlist,
        limits,
        abort,
    )?;
    let alias_projection = InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Tran,
        result.time.len(),
        abort,
    )
    .map_err(|error| match error {
        InterfaceNodeAliasProjectionError::Aborted => OutputProjectionError::Aborted,
        InterfaceNodeAliasProjectionError::Detail(detail) => {
            output_request_error(first_request, OutputAnalysisKind::Tran, 0, None, detail)
        }
    })?;
    let printed = if printed::prints_measures(netlist, "TRAN") {
        let mut measure_signals = retained_transient_signal_map(result);
        insert_current_limits(result, &mut measure_signals);
        alias_projection
            .augment(&mut measure_signals)
            .map_err(|detail| {
                output_request_error(first_request, OutputAnalysisKind::Tran, 0, None, detail)
            })?;
        let outgoing = outgoing_expressions(
            netlist,
            &measurements_for_analysis(netlist, "TRAN"),
            &result.time,
            &measure_signals,
            &limits,
            abort,
        )
        .map_err(|error| match error {
            SimulationError::Aborted => OutputProjectionError::Aborted,
            SimulationError::ResourceLimit(limit) => OutputProjectionError::ResourceLimit(limit),
            error => output_request_error(
                first_request,
                OutputAnalysisKind::Tran,
                0,
                None,
                error.to_string(),
            ),
        })?;
        for (name, waveform) in &outgoing {
            measure_signals.insert(outgoing_name(name), waveform);
        }
        printed::printed_real_measure_traces(
            netlist,
            OutputAnalysisKind::Tran,
            &result.time,
            &measure_signals,
            Some(result),
            |measured, _| {
                evaluate_tran_continuous_measurements_with_limits_and_abort(
                    measured, result, &limits, abort,
                )
            },
            abort,
        )?
    } else {
        Vec::new()
    };
    let mut signals = transient_signal_map(result);
    alias_projection.augment(&mut signals).map_err(|detail| {
        output_request_error(first_request, OutputAnalysisKind::Tran, 0, None, detail)
    })?;
    insert_printed_measure_traces(&mut signals, &printed);
    for (name, values) in &levels {
        signals.insert(name.clone(), values);
    }
    evaluate_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        &result.time,
        &signals,
        &netlist.params,
        &projection,
        abort,
    )
}

/// One evaluated output column as a frontend receives it: the request's
/// authored name, its physical type (`voltage`, `current`, `digital` or
/// `parameter`), and
/// the value at each point of the analysis axis.
pub(crate) type FrontendOutputColumn = (String, &'static str, Vec<Value>);

/// Evaluate ordered real `.PRINT TRAN` columns for frontend export.
///
/// Each tuple is `(authored_name, physical_type, values)`, where
/// `physical_type` is one of `voltage`, `current`, `digital`, or `parameter`.
pub fn evaluate_tran_output_requests_with_abort(
    netlist: &Netlist,
    result: &TransientResult,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<FrontendOutputColumn>, SimulationError> {
    evaluate_tran_output_columns_with_abort(netlist, result, limits, abort)
        .map(frontend_output_columns)
        .map_err(frontend_output_error)
}

/// Resolve and evaluate every operand on one source-authored `.FOUR` card.
///
/// Fourier post-processing deliberately reuses the ordered transient output
/// resolver. Differential voltages, branch/device currents, hierarchy
/// aliases, expressions, allocation limits, and cancellation therefore have
/// exactly the same semantics as other transient output requests.
pub fn evaluate_tran_four_output_requests_with_abort(
    netlist: &Netlist,
    result: &TransientResult,
    four_index: usize,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<FrontendOutputColumn>, SimulationError> {
    let request = netlist
        .output_requests
        .iter()
        .filter(|request| request.directive == OutputDirectiveKind::Four)
        .nth(four_index)
        .ok_or_else(|| {
            SimulationError::Netlist(format!(
                ".FOUR request {} has no typed output request",
                four_index + 1
            ))
        })?;
    let requests = [request];
    let event_only = result.event_only_node_mask();
    let projection = preflight_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        result.time.len(),
        Some(RealOutputNodeMetadata {
            names: &result.node_names,
            voltage_count: result.voltages.len(),
            event_only: &event_only,
        }),
        netlist,
        limits,
        abort,
    )
    .map_err(frontend_output_error)?;
    if projection.column_count == 0 {
        return Err(SimulationError::Netlist(format!(
            ".FOUR request {} has no output operands",
            four_index + 1
        )));
    }
    let alias_projection = InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Tran,
        result.time.len(),
        abort,
    )
    .map_err(|error| match error {
        InterfaceNodeAliasProjectionError::Aborted => SimulationError::Aborted,
        InterfaceNodeAliasProjectionError::Detail(detail) => SimulationError::Netlist(format!(
            ".FOUR request {} alias resolution failed: {detail}",
            four_index + 1
        )),
    })?;
    let mut signals = transient_signal_map(result);
    alias_projection.augment(&mut signals).map_err(|detail| {
        SimulationError::Netlist(format!(
            ".FOUR request {} alias resolution failed: {detail}",
            four_index + 1
        ))
    })?;
    evaluate_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        &result.time,
        &signals,
        &netlist.params,
        &projection,
        abort,
    )
    .map(frontend_output_columns)
    .map_err(frontend_output_error)
}

/// Whether a row of one source-authored `.FOUR` card's operands reads rows
/// other than its own: a time integral (`sdt`), written in an operand or in a
/// user function one calls, carries its sum from row to row, so
/// [`evaluate_tran_four_output_requests_with_abort`] over a span of a run's
/// rows gives other values there than over the whole run. An operand whose
/// user functions cannot be expanded counts as reading other rows.
pub fn tran_four_operands_read_other_rows(netlist: &Netlist, four_index: usize) -> bool {
    card_operands_read_other_rows(netlist, OutputDirectiveKind::Four, four_index)
}

/// Whether a row of one `.FFT` card's operand reads rows other than its own, as
/// [`tran_four_operands_read_other_rows`] says of a `.FOUR` card's: then
/// [`evaluate_tran_fft_output_with_abort`] over a span of a run's rows gives other values there
/// than over the whole run.
pub(crate) fn tran_fft_operand_reads_other_rows(netlist: &Netlist, fft_index: usize) -> bool {
    card_operands_read_other_rows(netlist, OutputDirectiveKind::Fft, fft_index)
}

fn card_operands_read_other_rows(
    netlist: &Netlist,
    directive: OutputDirectiveKind,
    index: usize,
) -> bool {
    let Some(request) = netlist
        .output_requests
        .iter()
        .filter(|request| request.directive == directive)
        .nth(index)
    else {
        return true;
    };
    request.operand_kinds().iter().any(|kind| match kind {
        OutputOperandKind::Expression { body } => {
            expression_reads_other_rows(body, &netlist.params)
        }
        _ => false,
    })
}

/// Resolve a direct `D(node)` print column to its event trace, so output
/// schedules can read held levels using the same aliases as the print card.
#[doc(hidden)]
pub fn tran_print_digital_trace_index(
    netlist: &Netlist,
    result: &TransientResult,
    operand: &str,
) -> Option<usize> {
    let operand = operand.trim();
    let body = match operand.as_bytes() {
        [b'{', .., b'}'] | [b'\'', .., b'\''] | [b'"', .., b'"'] => &operand[1..operand.len() - 1],
        _ => operand,
    };
    let crate::netlist::DigitalOutput::Node(name) = digital::operand(body, &netlist.params)? else {
        return None;
    };
    let trace =
        crate::analysis::measure::events::digital_output_trace(name, netlist, result).ok()?;
    result
        .digital_traces
        .iter()
        .position(|candidate| std::ptr::eq(trace, candidate))
}

/// Whether a row of the deck's `.PRINT TRAN` and `.PLOT TRAN` columns reads
/// rows other than its own: an operand that carries a time integral (`sdt`)
/// from row to row, written in an expression or in a user function one calls,
/// or a measure printed by name, whose running value is measured over the run
/// up to the row. [`evaluate_tran_output_requests_with_abort`] over a span of
/// a run's rows gives other values there than over the whole run. An operand
/// whose user functions cannot be expanded counts as reading other rows.
pub fn tran_print_operands_read_other_rows(netlist: &Netlist) -> bool {
    printed::prints_measures(netlist, "TRAN")
        || matching_print_requests(netlist, OutputAnalysisKind::Tran)
            .iter()
            .any(|request| {
                request.operand_kinds().iter().any(|kind| match kind {
                    OutputOperandKind::Expression { body } => {
                        expression_reads_other_rows(body, &netlist.params)
                    }
                    _ => false,
                })
            })
}

/// Whether an output expression, in its own tree or in a body of a function
/// it calls, reads rows other than the one it is evaluated at: an `SDT`
/// carries its integral from row to row.
fn expression_reads_other_rows(body: &str, params: &crate::netlist::ParamContext) -> bool {
    if digital::operand(body, params).is_some() {
        return false;
    }
    OutputExpression::parse(body, params, &NoAbort).map_or(true, |output| {
        output.any_node(
            |node| matches!(node, NetExpr::FnCall { name, .. } if name.eq_ignore_ascii_case("SDT")),
        )
    })
}

/// Resolve and evaluate one typed `.FFT` operand over the accepted transient
/// history. The source request is used rather than reparsing the probe so
/// hierarchy aliases, lead-current accessors, expressions, user functions,
/// cancellation, and allocation limits exactly match ordered output cards.
pub(crate) fn evaluate_tran_fft_output_with_abort(
    netlist: &Netlist,
    result: &TransientResult,
    fft_index: usize,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<(String, &'static str, Vec<Value>), SimulationError> {
    let request = netlist
        .output_requests
        .iter()
        .filter(|request| request.directive == OutputDirectiveKind::Fft)
        .nth(fft_index)
        .ok_or_else(|| {
            SimulationError::Netlist(format!(
                ".FFT request {} has no typed output operand",
                fft_index + 1
            ))
        })?;
    let requests = [request];
    let event_only = result.event_only_node_mask();
    let projection = preflight_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        result.time.len(),
        Some(RealOutputNodeMetadata {
            names: &result.node_names,
            voltage_count: result.voltages.len(),
            event_only: &event_only,
        }),
        netlist,
        limits,
        abort,
    )
    .map_err(frontend_output_error)?;
    if projection.column_count != 1 {
        return Err(SimulationError::Netlist(format!(
            ".FFT request {} resolved to {} output columns; exactly one is required",
            fft_index + 1,
            projection.column_count
        )));
    }
    let alias_projection = InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Tran,
        result.time.len(),
        abort,
    )
    .map_err(|error| match error {
        InterfaceNodeAliasProjectionError::Aborted => SimulationError::Aborted,
        InterfaceNodeAliasProjectionError::Detail(detail) => SimulationError::Netlist(format!(
            ".FFT request {} alias resolution failed: {detail}",
            fft_index + 1
        )),
    })?;
    let mut signals = transient_signal_map(result);
    alias_projection.augment(&mut signals).map_err(|detail| {
        SimulationError::Netlist(format!(
            ".FFT request {} alias resolution failed: {detail}",
            fft_index + 1
        ))
    })?;
    let mut columns = evaluate_real_output_requests(
        &requests,
        OutputAnalysisKind::Tran,
        &result.time,
        &signals,
        &netlist.params,
        &projection,
        abort,
    )
    .map_err(frontend_output_error)?;
    let column = columns.pop().ok_or_else(|| {
        SimulationError::Netlist(format!(
            ".FFT request {} produced no output column",
            fft_index + 1
        ))
    })?;
    let physical_type = match column.kind {
        OutputColumnKind::Voltage => "voltage",
        OutputColumnKind::Current => "current",
        OutputColumnKind::Digital => "digital",
        OutputColumnKind::Scalar => "parameter",
    };
    Ok((column.name, physical_type, column.values))
}

#[cfg(test)]
pub(crate) fn evaluate_tran_output_requests(
    netlist: &Netlist,
    result: &TransientResult,
) -> Result<Vec<OutputColumn>, OutputProjectionError> {
    evaluate_tran_output_columns_with_abort(netlist, result, ResourceLimits::default(), &NoAbort)
}

/// Evaluate source-authored real `.PRINT DC` requests in exact card and
/// operand order. DC columns are rebuilt by canonical name at every point;
/// result-shape changes can therefore never be silently zero-filled.
///
/// `.PRINT SENS` reads the same operating points, one per `.SENS` row, but
/// only a card that names SENS prints there: Xyce has no unqualified card.
fn evaluate_dc_output_columns_with_abort(
    netlist: &Netlist,
    sweep: &[impl DcRow],
    grid: Option<&crate::engine::DcSweepResult>,
    analysis: OutputAnalysisKind,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<OutputColumn>, OutputProjectionError> {
    let requests = match analysis {
        OutputAnalysisKind::Sens => netlist
            .output_requests
            .iter()
            .filter(|request| {
                matches!(
                    request.directive,
                    OutputDirectiveKind::Print | OutputDirectiveKind::Plot
                ) && request.analysis == Some(OutputAnalysisKind::Sens)
            })
            .collect(),
        _ => matching_print_requests(netlist, analysis),
    };
    let Some(&first_request) = requests.first() else {
        return Ok(Vec::new());
    };
    // A DC point's namespace excludes an event-only net exactly as a
    // transient's does. The mask is carried on the point rather than derived
    // from an empty column, because `node_voltages` is dense, and it is
    // aligned with `node_names` — ground included at index 0 — which is the
    // alignment the wildcard expansion reads it under.
    let event_only = sweep
        .first()
        .map(DcRow::row)
        .map_or_else(Vec::new, |(_, result)| {
            result
                .event_only_nodes()
                .iter()
                .map(Option::is_some)
                .collect()
        });
    let node_metadata = sweep
        .first()
        .map(DcRow::row)
        .map(|(_, result)| RealOutputNodeMetadata {
            names: result.node_names.as_slice(),
            voltage_count: result.node_voltages.len(),
            event_only: &event_only,
        });
    let projection = preflight_real_output_requests(
        &requests,
        analysis,
        sweep.len(),
        node_metadata,
        netlist,
        limits,
        abort,
    )?;
    let series =
        DcOutputSeries::from_sweep_with_abort(sweep, limits, abort).map_err(
            |error| match error {
                DcOutputSeriesBuildError::Aborted => OutputProjectionError::Aborted,
                DcOutputSeriesBuildError::ResourceLimit(error) => {
                    OutputProjectionError::ResourceLimit(error)
                }
                DcOutputSeriesBuildError::Detail(detail) => {
                    output_request_error(first_request, analysis, 0, None, detail)
                }
            },
        )?;
    let alias_projection =
        InterfaceNodeAliasProjection::new_with_abort(netlist, analysis, series.axis.len(), abort)
            .map_err(|error| match error {
            InterfaceNodeAliasProjectionError::Aborted => OutputProjectionError::Aborted,
            InterfaceNodeAliasProjectionError::Detail(detail) => {
                output_request_error(first_request, analysis, 0, None, detail)
            }
        })?;
    let measure_error = |detail| output_request_error(first_request, analysis, 0, None, detail);
    let printed = match (analysis == OutputAnalysisKind::Dc
        && printed::prints_measures(netlist, "DC"))
    .then(|| DcSweepSeries::from_sweep_with_abort(sweep, abort))
    .transpose()
    .map_err(|error| measure_error(error.to_string()))?
    .flatten()
    {
        Some(measure_series) => {
            let mut measure_signals = measure_series.signal_map();
            alias_projection
                .augment(&mut measure_signals)
                .map_err(measure_error)?;
            for (name, values) in grid.into_iter().flat_map(|grid| &grid.bindings) {
                insert_case_variants(&mut measure_signals, name, values);
            }
            printed::printed_real_measure_traces(
                netlist,
                analysis,
                measure_series.axis(),
                &measure_signals,
                None,
                |measured, rows| {
                    continuous::dc_continuous(
                        measured,
                        sweep,
                        &[],
                        grid,
                        &limits,
                        Some(rows),
                        abort,
                    )
                },
                abort,
            )?
        }
        None => Vec::new(),
    };
    let sweep_variables = DcSweepVariables::of(netlist, series.axis.len());
    let mut signals = series.signal_map();
    alias_projection
        .augment(&mut signals)
        .map_err(|detail| output_request_error(first_request, analysis, 0, None, detail))?;
    for (name, values) in grid.into_iter().flat_map(|grid| &grid.bindings) {
        insert_case_variants(&mut signals, name, values);
    }
    insert_printed_measure_traces(&mut signals, &printed);
    sweep_variables.insert(
        &mut signals,
        &series.axis,
        node_metadata.map(|nodes| nodes.names).unwrap_or_default(),
    );
    evaluate_real_output_requests(
        &requests,
        analysis,
        &series.axis,
        &signals,
        &netlist.params,
        &projection,
        abort,
    )
}

/// A deck's `.DC` sweep variables as named series. Xyce reads a swept
/// device, source or parameter by its bare name, in `.PRINT DC R1` and in
/// expressions such as `{P*2}` alike: the inner variable is the axis value at
/// each row and each outer variable of a nested sweep is its own value.
/// Only a deck's single `.DC` names its sweeps unambiguously.
struct DcSweepVariables {
    inner: Option<String>,
    outer: Vec<(String, Vec<Value>)>,
}

impl DcSweepVariables {
    fn of(netlist: &Netlist, point_count: usize) -> Self {
        let mut sweeps = netlist
            .analyses
            .iter()
            .filter_map(|analysis| match analysis {
                crate::netlist::AnalysisCommand::Dc {
                    source,
                    start,
                    stop,
                    step,
                    mode,
                    sweep2,
                    further_sweeps,
                    ..
                } => Some((source, start, stop, step, mode, sweep2, further_sweeps)),
                _ => None,
            });
        let (Some((source, start, stop, step, mode, sweep2, further_sweeps)), None) =
            (sweeps.next(), sweeps.next())
        else {
            return Self {
                inner: None,
                outer: Vec::new(),
            };
        };
        let inner = crate::netlist::DcSweepSpec {
            start: *start,
            stop: *stop,
            step: *step,
            mode: mode.clone(),
            restart: false,
        }
        .points()
        .len();
        let levels = sweep2
            .iter()
            .chain(further_sweeps)
            .map(|sweep| (sweep.source.trim().to_string(), sweep.spec().points()))
            .collect::<Vec<_>>();
        let grid = levels
            .iter()
            .try_fold(inner, |count, (_, points)| count.checked_mul(points.len()));
        // Each outer source holds each value for one full sweep of every
        // source inside it.
        let outer = if inner > 0 && grid == Some(point_count) {
            let mut held = inner;
            levels
                .into_iter()
                .map(|(name, points)| {
                    let values = points
                        .iter()
                        .flat_map(|&value| std::iter::repeat_n(value, held))
                        .cycle()
                        .take(point_count)
                        .collect();
                    held *= points.len();
                    (name, values)
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            inner: Some(source.trim().to_string()),
            outer,
        }
    }

    /// Name each sweep variable in `signals` unless a node or a signal
    /// already has that name, which keeps its meaning.
    fn insert<'a>(
        &'a self,
        signals: &mut HashMap<String, &'a [Value]>,
        axis: &'a [Value],
        node_names: &[String],
    ) {
        let variables = self
            .inner
            .as_deref()
            .map(|name| (name, axis))
            .into_iter()
            .chain(
                self.outer
                    .iter()
                    .map(|(name, values)| (name.as_str(), values.as_slice())),
            );
        for (name, values) in variables {
            let named = node_names
                .iter()
                .any(|node| node.eq_ignore_ascii_case(name))
                || [
                    name.to_string(),
                    name.to_ascii_lowercase(),
                    name.to_ascii_uppercase(),
                ]
                .iter()
                .any(|spelling| signals.contains_key(spelling));
            if !named {
                insert_case_variants(signals, name, values);
            }
        }
    }
}

impl crate::engine::DcSweepResult {
    pub(crate) fn output_columns_with_abort(
        &self,
        netlist: &Netlist,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<FrontendOutputColumn>, SimulationError> {
        evaluate_dc_output_columns_with_abort(
            netlist,
            &self.points,
            Some(self),
            OutputAnalysisKind::Dc,
            limits,
            abort,
        )
        .map(frontend_output_columns)
        .map_err(frontend_output_error)
    }
}

/// Evaluate ordered real `.PRINT DC` columns for frontend export.
///
/// Each tuple is `(authored_name, physical_type, values)`, where DC rows are
/// resolved by canonical signal name rather than result-vector position.
pub fn evaluate_dc_output_requests_with_abort(
    netlist: &Netlist,
    sweep: &[impl DcRow],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<FrontendOutputColumn>, SimulationError> {
    evaluate_dc_output_columns_with_abort(
        netlist,
        sweep,
        None,
        OutputAnalysisKind::Dc,
        limits,
        abort,
    )
    .map(frontend_output_columns)
    .map_err(frontend_output_error)
}

/// Evaluate ordered real `.PRINT SENS` columns at the operating points of a
/// Xyce `.SENS` study, one row per point.
pub(crate) fn evaluate_sens_output_requests_with_abort(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<FrontendOutputColumn>, SimulationError> {
    evaluate_dc_output_columns_with_abort(
        netlist,
        sweep,
        None,
        OutputAnalysisKind::Sens,
        limits,
        abort,
    )
    .map(frontend_output_columns)
    .map_err(frontend_output_error)
}

#[cfg(test)]
pub(crate) fn evaluate_dc_output_requests(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
) -> Result<Vec<OutputColumn>, OutputProjectionError> {
    evaluate_dc_output_columns_with_abort(
        netlist,
        sweep,
        None,
        OutputAnalysisKind::Dc,
        ResourceLimits::default(),
        &NoAbort,
    )
}

fn frontend_output_columns(columns: Vec<OutputColumn>) -> Vec<FrontendOutputColumn> {
    columns
        .into_iter()
        .map(|column| {
            let physical_type = match column.kind {
                OutputColumnKind::Voltage => "voltage",
                OutputColumnKind::Current => "current",
                OutputColumnKind::Digital => "digital",
                OutputColumnKind::Scalar => "parameter",
            };
            (column.name, physical_type, column.values)
        })
        .collect()
}

fn frontend_output_error(error: OutputProjectionError) -> SimulationError {
    match error {
        OutputProjectionError::Aborted => SimulationError::Aborted,
        OutputProjectionError::ResourceLimit(error) => SimulationError::ResourceLimit(error),
        error @ OutputProjectionError::Operand { .. } => {
            SimulationError::Netlist(error.to_string())
        }
    }
}

/// The refusal an authored voltage operand naming an event-only net gets,
/// rendered in the same card-and-operand shape as every other operand failure.
///
/// The namespace build is the one place that can refuse this before a run
/// starts, and it reports through `SimulationError`, so the error is rendered
/// to a string here rather than returned as a projection error: the shape is
/// what makes the card and the operand visible, and the sentence is the
/// engine's single wording for the refusal.
///
/// The operand index is the authored operand's own position when the card
/// spells it exactly, and otherwise the position of the first authored operand
/// that mentions the symbol — an expression operand such as `{V(clk)*2}` is
/// not spelled `V(clk)`, and reporting it as operand 0 would point at the
/// wrong one.
pub(crate) fn event_only_voltage_operand_refusal(
    request: &OutputRequest,
    analysis: OutputAnalysisKind,
    operand: String,
    node: &str,
    kind: crate::analysis::transient::EventOnlyNetKind,
) -> String {
    let trimmed = operand.trim();
    let operand_index = request
        .operands
        .iter()
        .position(|authored| authored.trim().eq_ignore_ascii_case(trimmed))
        .or_else(|| {
            let wanted = trimmed.to_ascii_lowercase();
            request
                .operands
                .iter()
                .position(|authored| authored.to_ascii_lowercase().contains(&wanted))
        })
        .unwrap_or(0);
    // Which result class the reader will be holding when they take the advice.
    // A transient run's own result carries the event trace and spells the
    // accessor plainly; a solved DC point carries none, so its sentence names
    // a transient run's accessor and says whose it is. Getting this from the
    // analysis rather than from the caller keeps the two namespace builds from
    // drifting — a refusal that recommends a method the object in hand does not
    // have is the defect this whole sentence exists to stop making.
    let surface = match analysis {
        OutputAnalysisKind::Tran => crate::analysis::transient::EventTraceSurface::Result,
        // No other namespace build refuses this today. A solved point is also
        // the honest answer for any that later does: it is true of every class
        // except the transient result itself.
        _ => crate::analysis::transient::EventTraceSurface::SolvedPoint,
    };
    OutputProjectionError::Operand {
        analysis,
        origin: request.origin.clone(),
        operand_index,
        operand,
        row: None,
        detail: crate::analysis::transient::event_only_voltage_refusal(node, kind, surface),
    }
    .to_string()
}

fn output_request_error(
    request: &OutputRequest,
    analysis: OutputAnalysisKind,
    operand_index: usize,
    row: Option<usize>,
    detail: String,
) -> OutputProjectionError {
    OutputProjectionError::Operand {
        analysis,
        origin: request.origin.clone(),
        operand_index,
        operand: request
            .operands
            .get(operand_index)
            .cloned()
            .unwrap_or_default(),
        row,
        detail,
    }
}

fn output_column_kind(signal: &SaveSignal) -> OutputColumnKind {
    match signal {
        SaveSignal::Voltage(_) | SaveSignal::VoltageDiff(_, _) => OutputColumnKind::Voltage,
        SaveSignal::Current(_) => OutputColumnKind::Current,
        SaveSignal::DeviceParam { param, .. } if impulse_observation::current_parameter(param) => {
            OutputColumnKind::Current
        }
        SaveSignal::DeviceParam { .. } => OutputColumnKind::Scalar,
        SaveSignal::Raw(name) if name.contains(':') || name.starts_with('@') => {
            OutputColumnKind::Scalar
        }
        SaveSignal::Raw(_) => OutputColumnKind::Voltage,
        SaveSignal::All => OutputColumnKind::Scalar,
    }
}

fn n_probe_voltage_name(authored: &str) -> Option<String> {
    let (operator, arguments) = split_equation_output_operator(authored)?;
    if !operator.eq_ignore_ascii_case("N") {
        return None;
    }
    let [node] = arguments.as_slice() else {
        return None;
    };
    Some(canonical_measure_signal_name(&format!("V({node})")))
}

fn resolved_output_column_kind(
    authored: &str,
    signal: &SaveSignal,
    signals: &CanonicalMeasureSignalIndex<'_>,
) -> OutputColumnKind {
    // N(...) is node-first: a literal node such as marker:IC must not
    // acquire amperes from the suffix of its name.
    if let Some(voltage) = n_probe_voltage_name(authored) {
        if signals.get(&voltage).is_ok_and(|value| value.is_some()) {
            return OutputColumnKind::Voltage;
        }
        if signals.get(authored).is_ok_and(|value| value.is_some()) {
            if voltage.ends_with("_BRANCH)") {
                return OutputColumnKind::Current;
            }
            if voltage.contains("MIN!") {
                return OutputColumnKind::Scalar;
            }
        }
    }
    if names_solved_branch(signal, signals) {
        return OutputColumnKind::Current;
    }
    // A bare name is ngspice's shorthand for a node voltage, but a DC sweep
    // variable read by its bare name is not a voltage.
    if let SaveSignal::Raw(name) = signal
        && !name.contains(':')
        && !name.starts_with('@')
        && signals
            .get(&format!("V({})", name.trim()))
            .is_ok_and(|value| value.is_none())
        && signals.get(name.trim()).is_ok_and(|value| value.is_some())
    {
        return OutputColumnKind::Scalar;
    }
    output_column_kind(signal)
}

/// Whether a device-parameter probe names a branch the result solved.
///
/// A metered Verilog-A terminal's label `x1:iout` names the branch of its
/// zero-volt meter `x1:out`, so `@x1[iout]`, `N(x1:iout)` and `x1:iout` are that branch's
/// current whatever the length of the port's name; Xyce's two-letter rule for
/// a device lead current only covers a one-letter port. A plain `a:b` that is
/// also a node stays the node, as `N(...)` does.
fn names_solved_branch(signal: &SaveSignal, signals: &CanonicalMeasureSignalIndex<'_>) -> bool {
    let branch = match signal {
        SaveSignal::DeviceParam { device, param } => format!("{}:{}", device.trim(), param.trim()),
        SaveSignal::Raw(name)
            if name.contains(':')
                && !name.starts_with('@')
                && signals
                    .get(&format!("V({})", name.trim()))
                    .is_ok_and(|value| value.is_none()) =>
        {
            name.trim().to_string()
        }
        _ => return false,
    };
    signals
        .get(&format!("I({branch})"))
        .is_ok_and(|value| value.is_some())
}

fn expression_output_column_kind(
    expression: &NetExpr,
    signals: &CanonicalMeasureSignalIndex<'_>,
) -> OutputColumnKind {
    if let NetExpr::Param(name) = expression
        && let Some(signal @ SaveSignal::DeviceParam { .. }) =
            crate::netlist::parse_save_probe(name)
    {
        return resolved_output_column_kind(name, &signal, signals);
    }
    let NetExpr::FnCall { name, args } = expression else {
        return OutputColumnKind::Scalar;
    };
    let operator = name.to_ascii_uppercase();
    if operator != "IF" && is_current_output_accessor(&operator) {
        OutputColumnKind::Current
    } else if matches!(operator.as_str(), "V" | "VR" | "VI" | "VM" | "VP" | "VDB") {
        OutputColumnKind::Voltage
    } else if operator == "N"
        && args.len() == 1
        && let Some(argument) = equation_probe_argument(args.first())
        && let Some(signal @ SaveSignal::DeviceParam { .. }) =
            crate::netlist::parse_save_probe(&format!("N({argument})"))
    {
        resolved_output_column_kind(&format!("N({argument})"), &signal, signals)
    } else {
        OutputColumnKind::Scalar
    }
}

fn evaluate_real_output_requests(
    requests: &[&OutputRequest],
    analysis: OutputAnalysisKind,
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    params: &crate::netlist::ParamContext,
    projection: &RealOutputProjectionPlan,
    abort: &dyn AbortSignal,
) -> Result<Vec<OutputColumn>, OutputProjectionError> {
    if abort.is_aborted() {
        return Err(OutputProjectionError::Aborted);
    }

    let signal_index = CanonicalMeasureSignalIndex::new(signals);
    let mut columns = Vec::with_capacity(projection.column_count);
    for request in requests {
        for (operand_index, (authored, kind)) in request
            .operands
            .iter()
            .zip(request.operand_kinds())
            .enumerate()
        {
            if abort.is_aborted() {
                return Err(OutputProjectionError::Aborted);
            }
            if projection.expand_complete_voltage_wildcard
                && let Some(pattern) = voltage_wildcard(kind)
            {
                for node in wildcard_voltage_matches(pattern, &projection.wildcard_voltage_nodes) {
                    if abort.is_aborted() {
                        return Err(OutputProjectionError::Aborted);
                    }
                    let expanded_name = format!("V({})", node.display_name);
                    let expanded_kind =
                        OutputOperandKind::Probe(SaveSignal::Voltage(node.lookup_name.clone()));
                    let evaluated = evaluate_output_operand(
                        &expanded_name,
                        &expanded_kind,
                        axis,
                        &signal_index,
                        params,
                        abort,
                    )
                    .map_err(|error| match error {
                        OutputOperandEvaluationError::Aborted => OutputProjectionError::Aborted,
                        OutputOperandEvaluationError::Detail { row, detail } => {
                            output_request_error(request, analysis, operand_index, row, detail)
                        }
                    })?;
                    columns.push(evaluated);
                }
                continue;
            }
            let evaluated =
                evaluate_output_operand(authored, kind, axis, &signal_index, params, abort)
                    .map_err(|error| match error {
                        OutputOperandEvaluationError::Aborted => OutputProjectionError::Aborted,
                        OutputOperandEvaluationError::Detail { row, detail } => {
                            output_request_error(request, analysis, operand_index, row, detail)
                        }
                    })?;
            columns.push(evaluated);
        }
    }
    if abort.is_aborted() {
        return Err(OutputProjectionError::Aborted);
    }
    Ok(columns)
}

pub(crate) enum OutputOperandEvaluationError {
    Aborted,
    Detail { row: Option<usize>, detail: String },
}

impl From<(Option<usize>, String)> for OutputOperandEvaluationError {
    fn from((row, detail): (Option<usize>, String)) -> Self {
        Self::Detail { row, detail }
    }
}

pub(crate) fn evaluate_output_operand(
    authored: &str,
    kind: &OutputOperandKind,
    axis: &[Value],
    signal_index: &CanonicalMeasureSignalIndex<'_>,
    params: &crate::netlist::ParamContext,
    abort: &dyn AbortSignal,
) -> Result<OutputColumn, OutputOperandEvaluationError> {
    match kind {
        OutputOperandKind::Probe(signal) => {
            if matches!(signal, SaveSignal::All) {
                return Err((
                    None,
                    "the ALL selector cannot be represented as one scalar output column"
                        .to_string(),
                )
                    .into());
            }
            let direct =
                match direct_output_values(authored, signal, signal_index, axis.len(), abort) {
                    Ok(direct) => direct,
                    // Xyce prints a .GLOBAL_PARAM by its bare name. A signal of
                    // that name wins, so a swept parameter reads its sweep value.
                    Err(error) => {
                        if let OutputOperandEvaluationError::Detail { .. } = error
                            && let SaveSignal::Raw(name) = signal
                            && params.has_any_parameter_binding(name.trim())
                        {
                            return evaluate_output_operand(
                                authored,
                                &OutputOperandKind::Expression {
                                    body: name.trim().to_string(),
                                },
                                axis,
                                signal_index,
                                params,
                                abort,
                            );
                        }
                        return Err(error);
                    }
                };
            let values = match direct {
                DirectOutputValues::Borrowed(direct) => {
                    let mut values = Vec::with_capacity(axis.len());
                    for (row, value) in direct.iter().copied().enumerate() {
                        if row.is_multiple_of(64) && abort.is_aborted() {
                            return Err(OutputOperandEvaluationError::Aborted);
                        }
                        values.push(value);
                    }
                    values
                }
                DirectOutputValues::Owned(values) => values,
            };
            if abort.is_aborted() {
                return Err(OutputOperandEvaluationError::Aborted);
            }
            Ok(OutputColumn {
                name: authored.to_string(),
                kind: resolved_output_column_kind(authored, signal, signal_index),
                values,
            })
        }
        OutputOperandKind::Expression { body } => {
            if abort.is_aborted() {
                return Err(OutputOperandEvaluationError::Aborted);
            }
            // The name may be one no expression can spell: `D(X1.q)`, `D(q[3])`.
            if let Some(crate::netlist::DigitalOutput::Node(node)) = digital::operand(body, params)
            {
                let name = crate::netlist::digital_output_name(node);
                let values = signal_index
                    .get(&name)
                    .map_err(|detail| (None, detail))?
                    .ok_or_else(|| (None, format!("signal '{name}' is unavailable")))?;
                return Ok(OutputColumn {
                    name: authored.to_string(),
                    kind: OutputColumnKind::Digital,
                    values: values.to_vec(),
                });
            }
            // The expression and the bodies of the functions it calls, each
            // read once; Xyce reads `{X1:R1:R}` as one device-parameter name.
            let output =
                OutputExpression::parse(body, params, abort).map_err(|error| match error {
                    OutputExpressionError::Aborted => OutputOperandEvaluationError::Aborted,
                    OutputExpressionError::Parse(error) => {
                        (None, format!("failed to parse expression: {error}")).into()
                    }
                    OutputExpressionError::Semantic(detail) => (None, detail).into(),
                })?;
            let column_kind = expression_output_column_kind(output.head(), signal_index);
            let mut prepared = LivePreparedExpression::compile_output_with_abort(
                &output, params, abort,
            )
            .map_err(|error| match error {
                LivePreparedExpressionCompileError::Aborted => {
                    OutputOperandEvaluationError::Aborted
                }
                LivePreparedExpressionCompileError::Detail(detail) => (None, detail).into(),
            })?;
            let mut values = Vec::with_capacity(axis.len());
            let mut programs = Vec::new();
            let mut current_values = HashMap::new();
            let program_indices = HashMap::new();
            for row in 0..axis.len() {
                if row.is_multiple_of(64) && abort.is_aborted() {
                    return Err(OutputOperandEvaluationError::Aborted);
                }
                let mut reads = LiveMeasureReadContext {
                    programs: &mut programs,
                    current_values: &mut current_values,
                    program_indices: &program_indices,
                    row,
                    axis,
                    query_axis: None,
                    primitive_window: None,
                    boundary: None,
                    abort,
                    cancelled: false,
                };
                let value = prepared.value(row, signal_index, &mut reads, params);
                if reads.cancelled {
                    return Err(OutputOperandEvaluationError::Aborted);
                }
                let value = value.map_err(|detail| (Some(row), detail))?;
                values.push(crate::netlist::expr::normalize_xyce_expression_component(
                    value.re,
                ));
            }
            Ok(OutputColumn {
                name: authored.to_string(),
                kind: column_kind,
                values,
            })
        }
    }
}

enum DirectOutputValues<'a> {
    Borrowed(&'a [Value]),
    Owned(Vec<Value>),
}

fn direct_output_values<'a>(
    authored: &str,
    signal: &SaveSignal,
    signals: &CanonicalMeasureSignalIndex<'a>,
    point_count: usize,
    abort: &dyn AbortSignal,
) -> Result<DirectOutputValues<'a>, OutputOperandEvaluationError> {
    let lookup = |name: &str| {
        signals
            .get(name)
            .map_err(|detail| (None, detail))
            .and_then(|values| {
                values
                    .map(|values| {
                        if values.len() != point_count {
                            Err((
                                None,
                                format!(
                                    "signal '{name}' has {} value(s), expected {point_count}",
                                    values.len()
                                ),
                            ))
                        } else {
                            Ok(DirectOutputValues::Borrowed(values))
                        }
                    })
                    .transpose()
            })
    };
    if let Some(voltage) = n_probe_voltage_name(authored)
        && let Some(values) = lookup(&voltage)?
    {
        return Ok(values);
    }
    if let Some(values) = lookup(authored)? {
        return Ok(values);
    }
    if let SaveSignal::DeviceParam { device, param } = signal {
        for candidate in [
            format!("@{device}[{param}]"),
            format!("{device}:{param}"),
            format!("N({device}:{param})"),
        ] {
            if let Some(values) = lookup(&candidate)? {
                return Ok(values);
            }
        }
    }
    if let SaveSignal::Raw(raw) = signal {
        if let Some(values) = lookup(raw)? {
            return Ok(values);
        }
        let voltage = format!("V({raw})");
        if let Some(values) = lookup(&voltage)? {
            return Ok(values);
        }
    }
    // The three raw probe forms; anything else falls through to the resolvers
    // below rather than being asserted away.
    let raw_probe = match signal {
        SaveSignal::Voltage(node) => Some(format!("V({node})")),
        SaveSignal::VoltageDiff(positive, negative) => Some(format!("V({positive},{negative})")),
        SaveSignal::Current(device) => Some(format!("I({device})")),
        SaveSignal::Raw(raw) if split_equation_output_operator(raw).is_some() => Some(raw.clone()),
        _ => None,
    };
    if let Some(canonical_probe) = raw_probe {
        let operator =
            LiveRawOutputOperator::compile(&canonical_probe).map_err(|detail| (None, detail))?;
        let mut values = Vec::with_capacity(point_count);
        for row in 0..point_count {
            if row.is_multiple_of(64) && abort.is_aborted() {
                return Err(OutputOperandEvaluationError::Aborted);
            }
            values.push(
                operator
                    .value(row, signals)
                    .map_err(|detail| (Some(row), detail))?,
            );
        }
        return Ok(DirectOutputValues::Owned(values));
    }
    Err((None, format!("signal '{authored}' is unavailable")).into())
}

struct DcOutputSeries {
    axis: Vec<Value>,
    columns: Vec<(String, Vec<Value>)>,
    /// Other spellings of a column, merged into it because every row gave
    /// them its values: each still reads it by its own exact name.
    aliases: Vec<(String, usize)>,
}

enum DcOutputSeriesBuildError {
    Aborted,
    ResourceLimit(ResourceLimitError),
    Detail(String),
}

impl From<ResourceLimitError> for DcOutputSeriesBuildError {
    fn from(error: ResourceLimitError) -> Self {
        Self::ResourceLimit(error)
    }
}

impl DcOutputSeries {
    fn from_sweep_with_abort(
        sweep: &[impl DcRow],
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, DcOutputSeriesBuildError> {
        if abort.is_aborted() {
            return Err(DcOutputSeriesBuildError::Aborted);
        }
        if sweep.is_empty() {
            return Err(DcOutputSeriesBuildError::Detail(
                "DC output projection requires at least one sweep point".to_string(),
            ));
        }
        struct Slot {
            name: String,
            values: Vec<Option<Value>>,
        }
        let point_count = sweep.len();
        // Slots are keyed by name as published. Two names that differ only
        // in case or separator are one signal when every row gives them the
        // same value, and are merged below; otherwise they are two, as a
        // module's `gm` and `GM` are.
        let mut slots = HashMap::<String, Slot>::new();
        let mut order = Vec::<String>::new();
        for (row, (_sweep_value, result)) in sweep.iter().map(DcRow::row).enumerate() {
            if row.is_multiple_of(64) && abort.is_aborted() {
                return Err(DcOutputSeriesBuildError::Aborted);
            }
            if result.node_names.len() != result.node_voltages.len() {
                return Err(DcOutputSeriesBuildError::Detail(format!(
                    "DC row {row} has {} node name(s) and {} voltage value(s)",
                    result.node_names.len(),
                    result.node_voltages.len()
                )));
            }
            if result.branch_names.len() != result.branch_currents.len() {
                return Err(DcOutputSeriesBuildError::Detail(format!(
                    "DC row {row} has {} branch name(s) and {} current value(s)",
                    result.branch_names.len(),
                    result.branch_currents.len()
                )));
            }
            let mut row_values = Vec::<(String, Value)>::new();
            for (item_index, (name, value)) in result
                .node_names
                .iter()
                .zip(&result.node_voltages)
                .enumerate()
            {
                if item_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(DcOutputSeriesBuildError::Aborted);
                }
                // An event-only net contributes no voltage spelling at all.
                // Its slot holds the placeholder row's number, so publishing
                // it as a column would publish 0 V for a net that carries
                // events — the defect this skip exists to stop.
                if result.event_only_node_kind(item_index).is_some() {
                    continue;
                }
                if !name.is_empty() {
                    row_values.push((format!("V({name})"), *value));
                    row_values.push((name.clone(), *value));
                }
            }
            for (item_index, (name, value)) in result
                .branch_names
                .iter()
                .zip(&result.branch_currents)
                .enumerate()
            {
                if item_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(DcOutputSeriesBuildError::Aborted);
                }
                if !name.is_empty() {
                    row_values.push((format!("I({name})"), *value));
                }
            }
            for (item_index, observable) in result.dc_observables.iter().enumerate() {
                if item_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(DcOutputSeriesBuildError::Aborted);
                }
                row_values.push(observable.clone());
            }
            for (item_index, (name, value)) in row_values.into_iter().enumerate() {
                if item_index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(DcOutputSeriesBuildError::Aborted);
                }
                if !slots.contains_key(&name) {
                    let retained_values = point_count.saturating_mul(slots.len().saturating_add(2));
                    ResourceLimitError::ensure(
                        ResourceKind::ResultValues,
                        retained_values,
                        limits.max_result_values,
                    )?;
                    order.push(name.clone());
                }
                let slot = slots.entry(name.clone()).or_insert_with(|| Slot {
                    name: name.clone(),
                    values: vec![None; point_count],
                });
                let Some(cell) = slot.values.get_mut(row) else {
                    return Err(DcOutputSeriesBuildError::Detail(format!(
                        "DC row {row} is outside the {point_count}-point sweep"
                    )));
                };
                if let Some(existing) = *cell
                    && existing.to_bits() != value.to_bits()
                {
                    return Err(DcOutputSeriesBuildError::Detail(format!(
                        "DC row {row} gives the signal '{name}' two different values"
                    )));
                }
                *cell = Some(value);
            }
        }
        if abort.is_aborted() {
            return Err(DcOutputSeriesBuildError::Aborted);
        }
        // One slot per signal: a spelling whose values match, at every row,
        // a slot of the same canonical name is that slot.
        let same = |a: &[Option<Value>], b: &[Option<Value>]| {
            a.iter()
                .zip(b)
                .all(|(a, b)| a.map(Value::to_bits) == b.map(Value::to_bits))
        };
        let mut by_canonical = HashMap::<String, Vec<usize>>::new();
        let mut merged = Vec::<Slot>::with_capacity(order.len());
        let mut merged_aliases = Vec::<(String, usize)>::new();
        for (index, name) in order.into_iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(DcOutputSeriesBuildError::Aborted);
            }
            let Some(slot) = slots.remove(&name) else {
                continue;
            };
            let peers = by_canonical
                .entry(canonical_measure_signal_name(&name))
                .or_default();
            if let Some(&peer) = peers.iter().find(|&&peer| {
                merged
                    .get(peer)
                    .is_some_and(|kept| same(&kept.values, &slot.values))
            }) {
                merged_aliases.push((name, peer));
                continue;
            }
            peers.push(merged.len());
            merged.push(slot);
        }
        let mut columns = Vec::with_capacity(merged.len());
        let mut column_of = vec![None; merged.len()];
        for (slot_index, slot) in merged.into_iter().enumerate() {
            if slot_index.is_multiple_of(64) && abort.is_aborted() {
                return Err(DcOutputSeriesBuildError::Aborted);
            }
            let mut values = Vec::with_capacity(point_count);
            let mut complete = true;
            for (row, value) in slot.values.into_iter().enumerate() {
                if row.is_multiple_of(64) && abort.is_aborted() {
                    return Err(DcOutputSeriesBuildError::Aborted);
                }
                // A resolved differential is sparse. Rows without a
                // correction can read the original pair of node values.
                let value = value.or_else(|| {
                    if slot.name.starts_with("V(") {
                        sweep.get(row)?.row().1.try_dc_observable_named(&slot.name)
                    } else {
                        None
                    }
                });
                let Some(value) = value else {
                    complete = false;
                    break;
                };
                values.push(value);
            }
            if complete {
                if let Some(column) = column_of.get_mut(slot_index) {
                    *column = Some(columns.len());
                }
                columns.push((slot.name, values));
            }
        }
        let aliases = merged_aliases
            .into_iter()
            .filter_map(|(name, slot)| {
                column_of
                    .get(slot)
                    .copied()
                    .flatten()
                    .map(|column| (name, column))
            })
            .collect();
        let mut axis = Vec::with_capacity(point_count);
        for (row, (value, _)) in sweep.iter().map(DcRow::row).enumerate() {
            if row.is_multiple_of(64) && abort.is_aborted() {
                return Err(DcOutputSeriesBuildError::Aborted);
            }
            axis.push(*value);
        }
        Ok(Self {
            axis,
            columns,
            aliases,
        })
    }

    fn signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals = HashMap::new();
        insert_case_variants(&mut signals, "Time", &self.axis);
        for (name, values) in &self.columns {
            insert_case_variants(&mut signals, name, values);
        }
        for (name, values) in &self.columns {
            if let Some(alias) = dc_lead_current_alias(name)
                && !signals.contains_key(&alias)
            {
                insert_case_variants(&mut signals, &alias, values);
            }
        }
        // Last, so no other column's case variant shadows a name as
        // published.
        let aliases = self
            .aliases
            .iter()
            .filter_map(|(name, column)| Some((name, &self.columns.get(*column)?.1)));
        for (name, values) in self
            .columns
            .iter()
            .map(|(name, values)| (name, values))
            .chain(aliases)
        {
            signals.insert(name.clone(), values);
            insert_exact_parameter_spellings(&mut signals, name, values);
        }
        signals
    }
}

/// The value of every measure a Xyce `.PRINT AC` card names, at each
/// frequency of the sweep, for the AC output projection.
///
/// Xyce prints such a measure as a real column beside the probes, as its
/// running maximum `MX` beside `VR(2)`. Other dialects name no measures on a
/// print card, so their decks get no traces.
pub fn evaluate_ac_printed_measures_with_limits_and_abort(
    netlist: &Netlist,
    sweep: &[AcResult],
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<EquationMeasureTrace>, SimulationError> {
    printed::printed_ac_measure_traces(netlist, sweep, limits, abort)
}

/// Evaluate Xyce continuous equation measurements over an AC sweep.
///
/// AC equation probes follow Xyce's scalar accessor semantics: bare `V()`
/// and `I()` project the real component, while `VM`/`IM`, `VR`/`IR`,
/// `VI`/`II`, `VP`/`IP`, and `VDB`/`IDB` select magnitude, real part,
/// imaginary part, phase, and decibels respectively, the phase in the deck's
/// unit ([`PhaseUnit::of`]). `FREQ` and `HERTZ` both denote the current sweep
/// frequency.
pub fn evaluate_ac_equation_measurements(
    netlist: &Netlist,
    sweep: &[AcResult],
) -> Result<Vec<EquationMeasureTrace>, String> {
    let Some(series) =
        AcSweepSeries::from_sweep_with_abort(sweep, PhaseUnit::of(netlist), &NoAbort)
            .map_err(|error| error.to_string())?
    else {
        return Ok(Vec::new());
    };
    let alias_projection =
        InterfaceNodeAliasProjection::new(netlist, OutputAnalysisKind::Ac, series.axis().len())?;
    let mut signals = series.equation_signal_map();
    alias_projection.augment(&mut signals)?;
    evaluate_equation_measurements(netlist, "AC", series.axis(), &signals, -1.0, None)
        .map(|traces| retain_equation_traces(netlist, "AC", traces))
}

/// Evaluate Xyce continuous equation measurements over a NOISE sweep.
///
/// NOISE uses the same complex probe projections as AC. Bare `V()` and `I()`
/// accessors select the real component in equations, while the explicitly
/// qualified accessors select magnitude, real, imaginary, phase, or decibels.
/// `FREQ` and `HERTZ` both denote the current sweep frequency. As in Xyce,
/// equations start at -1 unless a local or global `DEFAULT_VAL` overrides it.
pub fn evaluate_noise_equation_measurements(
    netlist: &Netlist,
    sweep: &[crate::analysis::NoiseResult],
) -> Result<Vec<EquationMeasureTrace>, String> {
    let Some(series) =
        NoiseSweepSeries::from_sweep_with_abort(sweep, PhaseUnit::of(netlist), &NoAbort)
            .map_err(|error| error.to_string())?
    else {
        return Ok(Vec::new());
    };
    let alias_projection =
        InterfaceNodeAliasProjection::new(netlist, OutputAnalysisKind::Noise, series.axis().len())?;
    let mut signals = series.equation_signal_map();
    alias_projection.augment(&mut signals)?;
    evaluate_equation_measurements(netlist, "NOISE", series.axis(), &signals, -1.0, None)
        .map(|traces| retain_equation_traces(netlist, "NOISE", traces))
}

fn retain_equation_traces(
    netlist: &Netlist,
    analysis: &str,
    traces: Vec<EquationMeasureTrace>,
) -> Vec<EquationMeasureTrace> {
    traces
        .into_iter()
        .filter(|trace| {
            netlist.measurements.iter().any(|statement| {
                statement.analysis.eq_ignore_ascii_case(analysis)
                    && statement.name.eq_ignore_ascii_case(&trace.name)
                    && matches!(statement.measure_type, MeasureType::Equation { .. })
            })
        })
        .collect()
}

fn dc_primary_sweep_is_ascending(netlist: &Netlist, axis: &[Value]) -> bool {
    netlist
        .analyses
        .iter()
        .find_map(|analysis| {
            let crate::netlist::AnalysisCommand::Dc {
                start,
                stop,
                step,
                mode,
                ..
            } = analysis
            else {
                return None;
            };
            Some(match mode {
                crate::netlist::DcSweepMode::Linear if *step != 0.0 => *step > 0.0,
                crate::netlist::DcSweepMode::List(values) => values
                    .windows(2)
                    .find_map(first_ordered_pair)
                    .unwrap_or(true),
                crate::netlist::DcSweepMode::Linear
                | crate::netlist::DcSweepMode::Decade { .. }
                | crate::netlist::DcSweepMode::Octave { .. } => *stop >= *start,
            })
        })
        .or_else(|| axis.windows(2).find_map(first_ordered_pair))
        .unwrap_or(true)
}

/// Shared continuous-equation evaluator for analyses with a real-valued
/// axis and real signal waveforms.
fn evaluate_equation_measurements(
    netlist: &Netlist,
    analysis: &str,
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    implicit_default: Value,
    dc_sweep_ascending: Option<bool>,
) -> Result<Vec<EquationMeasureTrace>, String> {
    match evaluate_equation_measurements_with_abort(
        netlist,
        analysis,
        axis,
        signals,
        implicit_default,
        dc_sweep_ascending,
        &NoAbort,
    ) {
        Ok(traces) => Ok(traces),
        Err(EquationMeasurementEvaluationError::Detail(detail)) => Err(detail),
        Err(EquationMeasurementEvaluationError::Aborted) => Err(
            "equation measurement evaluation reported cancellation without an abort source"
                .to_string(),
        ),
    }
}

enum EquationMeasurementEvaluationError {
    Aborted,
    Detail(String),
}

fn evaluate_equation_measurements_with_abort(
    netlist: &Netlist,
    analysis: &str,
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    implicit_default: Value,
    dc_sweep_ascending: Option<bool>,
    abort: &dyn AbortSignal,
) -> Result<Vec<EquationMeasureTrace>, EquationMeasurementEvaluationError> {
    evaluate_equation_measurements_with_observations(
        netlist,
        analysis,
        axis,
        signals,
        implicit_default,
        dc_sweep_ascending,
        None,
        None,
        &HashSet::new(),
        abort,
    )
    .map(|evaluation| evaluation.traces)
}

#[derive(Default)]
struct LiveMeasurementEvaluation {
    traces: Vec<EquationMeasureTrace>,
    overrides: HashMap<String, MeasureResult>,
}

/// What the live route of [`evaluate_equation_measurements_with_observations`] makes of a
/// transient's `.MEASURE TRAN` statements when `result` carries impulses, as it decides before
/// reading a row: the failures it gives in place of their sampled results, by statement name.
/// `None` when it reads a statement row by row instead, so its result is the live route's: the
/// statement observes an impulse in its window, is a continuous equation, reads another
/// statement's result, or another statement reads its result. Only the axis, the impulse traces
/// and the result's names are read of `result`.
pub(crate) fn tran_impulse_failures(
    netlist: &Netlist,
    result: &TransientResult,
    abort: &dyn AbortSignal,
) -> Result<Option<HashMap<String, MeasureResult>>, SimulationError> {
    let mut programs = Vec::new();
    for statement in netlist
        .measurements
        .iter()
        .filter(|statement| statement.analysis.eq_ignore_ascii_case("TRAN"))
    {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        if matches!(statement.measure_type, MeasureType::Equation { .. }) {
            return Ok(None);
        }
        let (state, mut failure) = match compile_live_measure_state(
            statement,
            "TRAN",
            &result.time,
            None,
            netlist.options.measure_use_lttm(),
            &netlist.params,
        ) {
            Ok(state) => (Some(state), None),
            Err(error) => (None, Some(error)),
        };
        if let Some(state) = &state {
            match impulse_measure::compile(netlist, result, statement, state, abort) {
                Ok(Some(_)) => return Ok(None),
                Ok(None) => {}
                Err(impulse_observation::ImpulseObservationError::Aborted) => {
                    return Err(SimulationError::Aborted);
                }
                Err(error) => failure = Some(error.to_string()),
            }
        }
        let dependencies = state
            .as_ref()
            .map(LiveMeasureState::all_dependencies)
            .unwrap_or_default();
        programs.push((
            statement,
            statement.name.to_ascii_uppercase(),
            failure,
            dependencies,
        ));
    }
    let names = programs
        .iter()
        .map(|(_, name, ..)| name.as_str())
        .collect::<HashSet<_>>();
    if programs.iter().any(|(.., dependencies)| {
        dependencies
            .iter()
            .any(|dependency| names.contains(dependency.as_str()))
    }) {
        return Ok(None);
    }
    let mut failures = HashMap::new();
    for (statement, name, failure, _) in programs {
        if let Some(error) = failure {
            failures.insert(name, MeasureResult::failed_for_statement(statement, &error));
        }
    }
    Ok(Some(failures))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_equation_measurements_with_observations(
    netlist: &Netlist,
    analysis: &str,
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    implicit_default: Value,
    dc_sweep_ascending: Option<bool>,
    current_result: Option<&TransientResult>,
    parameters: Option<&MeasureParameterSeries>,
    printed: &HashSet<String>,
    abort: &dyn AbortSignal,
) -> Result<LiveMeasurementEvaluation, EquationMeasurementEvaluationError> {
    if abort.is_aborted() {
        return Err(EquationMeasurementEvaluationError::Aborted);
    }
    let current_result = current_result
        .filter(|result| result.current_impulses.is_some() || result.voltage_impulses.is_some());
    let mut programs = Vec::new();
    for statement in netlist
        .measurements
        .iter()
        .filter(|statement| statement.analysis.eq_ignore_ascii_case(analysis))
    {
        if abort.is_aborted() {
            return Err(EquationMeasurementEvaluationError::Aborted);
        }
        let equation = matches!(statement.measure_type, MeasureType::Equation { .. });
        let (state, mut failure) = match compile_live_measure_state(
            statement,
            analysis,
            axis,
            dc_sweep_ascending,
            netlist.options.measure_use_lttm(),
            &netlist.params,
        ) {
            Ok(state) => (Some(state), None),
            Err(error) if current_result.is_some() => (None, Some(error)),
            Err(error) => return Err(EquationMeasurementEvaluationError::Detail(error)),
        };
        let observation = if let (Some(result), Some(state)) = (current_result, state.as_ref()) {
            match impulse_measure::compile(netlist, result, statement, state, abort) {
                Ok(observation) => observation,
                Err(impulse_observation::ImpulseObservationError::Aborted) => {
                    return Err(EquationMeasurementEvaluationError::Aborted);
                }
                Err(error) => {
                    failure = Some(error.to_string());
                    None
                }
            }
        } else {
            None
        };
        programs.push(LiveMeasureProgram {
            statement,
            canonical_name: statement.name.to_ascii_uppercase(),
            state,
            current: netlist
                .options
                .measure_default_value
                .or(statement.default_value)
                .unwrap_or(if equation { implicit_default } else { 0.0 }),
            initialized: false,
            values: Vec::new(),
            valid: Vec::new(),
            store_trace: false,
            requires_live_evaluation: observation.is_some(),
            observation,
            singular: None,
            primitive_sources: Vec::new(),
            strict_failures: current_result.is_some(),
            failure,
        });
    }
    if programs.is_empty() {
        return Ok(LiveMeasurementEvaluation::default());
    }
    let all_dependencies = programs
        .iter()
        .map(|program| {
            program
                .state
                .as_ref()
                .map(LiveMeasureState::all_dependencies)
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    let referenced_measure_names = all_dependencies
        .iter()
        .flatten()
        .cloned()
        .collect::<HashSet<_>>();
    for (index, program) in programs.iter_mut().enumerate() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(EquationMeasurementEvaluationError::Aborted);
        }
        program.store_trace =
            matches!(program.statement.measure_type, MeasureType::Equation { .. })
                || referenced_measure_names.contains(&program.canonical_name)
                || printed.contains(&program.canonical_name);
        if program.store_trace {
            program.values.reserve(axis.len());
            program.valid.reserve(axis.len());
        }
    }
    let mut current_values = programs
        .iter()
        .map(|program| (program.canonical_name.clone(), program.current))
        .collect::<HashMap<_, _>>();
    let program_indices = programs
        .iter()
        .enumerate()
        .map(|(index, program)| (program.canonical_name.clone(), index))
        .collect::<HashMap<_, _>>();
    let file_error_programs = programs
        .iter()
        .map(|program| matches!(program.state, Some(LiveMeasureState::FileError { .. })))
        .collect::<Vec<_>>();
    if current_result.is_some() {
        impulse_measure::bind_consumers(
            &mut programs,
            &all_dependencies,
            &program_indices,
            &netlist.params,
            abort,
        )?;
    }
    for (index, (program, dependencies)) in programs.iter_mut().zip(&all_dependencies).enumerate() {
        if index.is_multiple_of(64) && abort.is_aborted() {
            return Err(EquationMeasurementEvaluationError::Aborted);
        }
        program.requires_live_evaluation |= dependencies.iter().any(|dependency| {
            program_indices
                .get(dependency)
                .is_some_and(|&dependency_index| {
                    program.strict_failures
                        || file_error_programs
                            .get(dependency_index)
                            .copied()
                            .unwrap_or(false)
                })
        });
    }
    let signal_index = CanonicalMeasureSignalIndex::new(signals)
        .with_parameters(parameters)
        .with_phase_unit(PhaseUnit::of(netlist));

    let outgoing = programs
        .iter()
        .map(|program| {
            let LiveMeasureState::IntegralStatistic { signal, .. } = program.state.as_ref()? else {
                return None;
            };
            signal_index
                .get(&outgoing_name(&signal.authored))
                .ok()
                .flatten()
        })
        .collect::<Vec<_>>();

    let segment_starts = if analysis.eq_ignore_ascii_case("DC") {
        dc_primary_segment_starts(netlist, axis.len())
    } else {
        Vec::new()
    };
    for (row, &axis_value) in axis.iter().enumerate() {
        if row.is_multiple_of(64) && abort.is_aborted() {
            return Err(EquationMeasurementEvaluationError::Aborted);
        }
        let starts_segment = segment_starts.binary_search(&row).is_ok();
        for (program_index, outgoing_signal) in outgoing.iter().copied().enumerate() {
            let Some(program) = programs.get_mut(program_index) else {
                break;
            };
            if !program.store_trace && !program.requires_live_evaluation {
                continue;
            }
            let has_failed = program.failure.is_some();
            let is_equation =
                matches!(program.statement.measure_type, MeasureType::Equation { .. });
            let Some(mut state) = program.state.take() else {
                continue;
            };
            let mut observation = program.observation.take();
            // Impulses accrue on (previous, current] only from the first
            // sample inside the window: the state keeps an outside sample to
            // clip the edge interval, but that sample seeds no impulse.
            let previous_axis = match &state {
                LiveMeasureState::IntegralStatistic {
                    previous,
                    lower,
                    upper,
                    ..
                } => previous.map(|(axis, _)| axis).filter(|&axis| {
                    !starts_segment && live_axis_in_window(axis, *lower, *upper, 1.0e-12)
                }),
                _ => None,
            };
            let query_axis = match &state {
                LiveMeasureState::Point { at, .. } => *at,
                _ => None,
            };
            let mut boundary_read = None;
            let update = if has_failed {
                Ok(None)
            } else {
                let mut reads = LiveMeasureReadContext {
                    programs: &mut programs,
                    current_values: &mut current_values,
                    program_indices: &program_indices,
                    row,
                    axis,
                    query_axis,
                    primitive_window: impulse_measure::scalar_window(&state, axis),
                    boundary: None,
                    abort,
                    cancelled: false,
                };
                let update = state.update(
                    row,
                    axis_value,
                    axis,
                    starts_segment,
                    &signal_index,
                    &mut reads,
                    &netlist.params,
                    dc_sweep_ascending,
                );
                if reads.cancelled {
                    return Err(EquationMeasurementEvaluationError::Aborted);
                }
                boundary_read = reads.boundary;
                update
            };
            // The interval just integrated ended on the incoming value.
            // The next one leaves the very same time on its outgoing value.
            if let Some(&right) = outgoing_signal.and_then(|values| values.get(row))
                && let LiveMeasureState::IntegralStatistic {
                    previous: Some((_, value)),
                    ..
                } = &mut state
            {
                *value = right;
            }
            if abort.is_aborted() {
                return Err(EquationMeasurementEvaluationError::Aborted);
            }
            let update = match (&mut observation, update) {
                (Some(observation), Ok(value)) => {
                    match observation.advance(&state, previous_axis, axis_value, value, abort) {
                        Ok(value) => Ok(value),
                        Err(impulse_observation::ImpulseObservationError::Aborted) => {
                            return Err(EquationMeasurementEvaluationError::Aborted);
                        }
                        Err(error) => Err(error.to_string()),
                    }
                }
                (_, update) => update,
            };
            let Some(program) = programs.get_mut(program_index) else {
                break;
            };
            program.observation = observation;
            let observation_boundary = program
                .observation
                .as_ref()
                .and_then(|value| value.boundary);
            let recoverable_boundary = matches!(
                state,
                LiveMeasureState::Equation { .. } | LiveMeasureState::Param { .. }
            ) || query_axis.is_some_and(|at| axis_value < at);
            if boundary_read.is_some()
                && let LiveMeasureState::Point {
                    previous_signal, ..
                } = &mut state
            {
                // Do not interpolate a later request across a sample whose
                // scalar value was unavailable through a derived expression.
                *previous_signal = None;
            }
            program.state = Some(state);
            match update {
                Ok(Some(value)) => {
                    program.current = value;
                    program.initialized = true;
                    program.singular = observation_boundary;
                }
                Ok(None) => {}
                Err(_) if recoverable_boundary && boundary_read.is_some() => {
                    program.singular = boundary_read;
                    program.initialized = true;
                }
                Err(error) if is_equation && !program.strict_failures => {
                    return Err(EquationMeasurementEvaluationError::Detail(format!(
                        "continuous measure '{}' evaluation failed at row {row}: {error}",
                        program.statement.name
                    )));
                }
                Err(error) => program.failure = Some(error),
            }
            if let Some(slot) = current_values.get_mut(&program.canonical_name) {
                *slot = program.current;
            }
            if program.store_trace {
                program.values.push(if program.singular.is_some() {
                    Value::NAN
                } else {
                    program.current
                });
                program.valid.push(
                    !program.current.is_nan()
                        && program.singular.is_none()
                        && (!program.strict_failures || program.failure.is_none()),
                );
            }
        }
    }

    if abort.is_aborted() {
        return Err(EquationMeasurementEvaluationError::Aborted);
    }
    let mut evaluation = LiveMeasurementEvaluation::default();
    for program in programs {
        if program.strict_failures {
            if let Some(error) = &program.failure {
                evaluation.overrides.insert(
                    program.canonical_name,
                    MeasureResult::failed_for_statement(program.statement, error),
                );
            } else if let Some(boundary) = program.singular {
                evaluation.overrides.insert(
                    program.canonical_name,
                    MeasureResult::failed_for_statement(program.statement, &boundary.to_string()),
                );
            } else if program.initialized
                && program.requires_live_evaluation
                && let Some(LiveMeasureState::Point {
                    at: Some(at),
                    complete: true,
                    ..
                }) = &program.state
            {
                // The offline scalar trace deliberately contains NaN at a
                // singular primitive. The live point query has separately
                // checked its requested time and interpolated the regular
                // part, so retain that result and its authored axis metadata.
                let mut result = MeasureResult::success(&program.statement.name, program.current);
                result.event_axis = Some(*at);
                evaluation.overrides.insert(
                    program.canonical_name,
                    result.check_contract(program.statement),
                );
            } else if program.initialized
                && (program.observation.is_some()
                    || matches!(program.statement.measure_type, MeasureType::Param { .. }))
            {
                evaluation.overrides.insert(
                    program.canonical_name,
                    MeasureResult::success(&program.statement.name, program.current)
                        .check_contract(program.statement),
                );
            }
        }
        if program.store_trace {
            evaluation.traces.push(EquationMeasureTrace {
                name: program.statement.name.clone(),
                values: program.values,
                valid: program.valid,
                initialized: program.initialized,
            });
        }
    }
    Ok(evaluation)
}

fn compile_live_equation_source(
    expression: &crate::netlist::measure::MeasureExpression,
    statement_name: &str,
    params: &crate::netlist::ParamContext,
) -> Result<(LiveEquationSource, Vec<String>), String> {
    let mut dependencies = Vec::new();
    let source = match expression.kind() {
        crate::netlist::measure::MeasureExpressionKind::Expression => {
            let parsed = params
                .parse_output_operand(&expression.text)
                .map_err(|error| {
                    format!("failed to parse continuous measure '{statement_name}': {error}")
                })?;
            let prepared = LivePreparedExpression::compile(&parsed, params)?;
            dependencies.extend(
                prepared
                    .parameters
                    .values()
                    .map(|parameter| parameter.canonical_measure.clone()),
            );
            LiveEquationSource::Expression(prepared)
        }
        crate::netlist::measure::MeasureExpressionKind::RawReference => {
            let canonical_measure = expression.text.to_ascii_uppercase();
            dependencies.push(canonical_measure.clone());
            LiveEquationSource::RawReference {
                authored: expression.text.clone(),
                canonical_measure,
                canonical_signal: canonical_measure_signal_name(&expression.text),
            }
        }
        crate::netlist::measure::MeasureExpressionKind::RawOutputOperator => {
            LiveEquationSource::RawOutputOperator(LiveRawOutputOperator::compile(&expression.text)?)
        }
    };
    dependencies.sort();
    dependencies.dedup();
    Ok((source, dependencies))
}

fn compile_live_measure_state(
    statement: &MeasureStatement,
    analysis: &str,
    axis: &[Value],
    dc_sweep_ascending: Option<bool>,
    use_legacy_tran_trig_targ: bool,
    params: &crate::netlist::ParamContext,
) -> Result<LiveMeasureState, String> {
    let delayed = |from: Option<Value>, td: Option<Value>| {
        crate::analysis::measure::delayed_window_start(from, td, axis)
    };
    let bounds = |from: Option<Value>, to: Option<Value>| {
        if analysis.eq_ignore_ascii_case("DC")
            && let (Some(from), Some(to)) = (from, to)
        {
            (from.min(to), from.max(to))
        } else {
            live_measurement_window_bounds(axis, from, to)
        }
    };
    let point_bounds = |from, to, td| {
        let (mut lower, upper) = bounds(from, to);
        if analysis.eq_ignore_ascii_case("TRAN")
            && let Some(td) = td
        {
            lower = lower.max(td);
        }
        (lower, upper)
    };
    Ok(match &statement.measure_type {
        MeasureType::Equation {
            expression,
            from,
            to,
            td,
        } => {
            let (source, dependencies) =
                compile_live_equation_source(expression, &statement.name, params)?;
            let (from, to) = if dc_sweep_ascending.is_some() {
                match (*from, *to) {
                    (Some(from), Some(to)) if from > to => (Some(to), Some(from)),
                    bounds => bounds,
                }
            } else {
                (*from, *to)
            };
            LiveMeasureState::Equation {
                source,
                dependencies,
                from,
                to,
                td: *td,
            }
        }
        MeasureType::Min {
            signal,
            from,
            to,
            td,
            crossing,
            rfc_level,
            ..
        }
        | MeasureType::Max {
            signal,
            from,
            to,
            td,
            crossing,
            rfc_level,
            ..
        }
        | MeasureType::PeakToPeak {
            signal,
            from,
            to,
            td,
            crossing,
            rfc_level,
        } => {
            let (lower, upper) = bounds(delayed(*from, *td), *to);
            let crossing =
                crate::analysis::measure::RiseFallCrossTracker::of(*crossing, *rfc_level);
            // As in the final measurement, an RFC selector operates on accepted
            // samples only. Never cut a window across a nested DC rollover.
            let interpolate_ends = statement.interpolate_extrema_window_ends
                && crossing.is_none()
                && lower <= upper
                && (lower.is_finite() || upper.is_finite())
                && (axis.is_sorted() || axis.is_sorted_by(|a, b| a >= b));
            LiveMeasureState::Extremum {
                signal: LiveMeasureOperand::compile(signal, params)?,
                lower,
                upper,
                kind: match statement.measure_type {
                    MeasureType::Min { .. } => LiveExtremum::Minimum,
                    MeasureType::Max { .. } => LiveExtremum::Maximum,
                    _ => LiveExtremum::PeakToPeak,
                },
                crossing,
                interpolate_ends,
                previous: None,
                range: None,
            }
        }
        MeasureType::Fourier { .. } | MeasureType::FftMetric { .. } => {
            LiveMeasureState::FinishedRun
        }
        MeasureType::OnOff {
            statistic,
            signal,
            from,
            to,
            td,
            on,
            off,
            minval,
        } => LiveMeasureState::OnOff {
            statistic: *statistic,
            signal: LiveMeasureOperand::compile(signal, params)?,
            from: *from,
            to: *to,
            td: *td,
            on: *on,
            off: *off,
            minval: *minval,
            accumulator: crate::analysis::measure::OnOffAccumulator::default(),
        },
        MeasureType::Avg {
            signal,
            from,
            to,
            td,
        }
        | MeasureType::Rms {
            signal,
            from,
            to,
            td,
        } => {
            let (lower, upper) = bounds(delayed(*from, *td), *to);
            LiveMeasureState::IntegralStatistic {
                signal: LiveMeasureOperand::compile(signal, params)?,
                lower,
                upper,
                mode: if matches!(statement.measure_type, MeasureType::Avg { .. }) {
                    Accumulation::Average
                } else {
                    Accumulation::RootMeanSquare
                },
                direction: 1.0,
                window: WindowedIntegral::default(),
                previous: None,
            }
        }
        MeasureType::Integ {
            signal,
            from,
            to,
            td,
        } => {
            let sweep_direction = axis
                .first()
                .zip(axis.last())
                .map_or(1.0, |(first, last)| Value::signum(last - first));
            let (lower, upper, direction) = match (delayed(*from, *td), *to) {
                (Some(from), Some(to)) => (from.min(to), from.max(to), Value::signum(to - from)),
                (Some(from), None) if sweep_direction >= 0.0 => {
                    (from, Value::INFINITY, sweep_direction)
                }
                (Some(from), None) => (Value::NEG_INFINITY, from, sweep_direction),
                (None, Some(to)) if sweep_direction >= 0.0 => {
                    (Value::NEG_INFINITY, to, sweep_direction)
                }
                (None, Some(to)) => (to, Value::INFINITY, sweep_direction),
                (None, None) => (Value::NEG_INFINITY, Value::INFINITY, sweep_direction),
            };
            LiveMeasureState::IntegralStatistic {
                signal: LiveMeasureOperand::compile(signal, params)?,
                lower,
                upper,
                mode: Accumulation::Integral,
                direction,
                window: WindowedIntegral::default(),
                previous: None,
            }
        }
        MeasureType::ErrorFunction {
            measured,
            comparison,
            norm,
            from,
            to,
            minval,
            ymin,
            ymax,
            ..
        } => {
            let (lower, upper) = if analysis.eq_ignore_ascii_case("DC") {
                match (*from, *to) {
                    (Some(from), Some(to)) => (from.min(to), from.max(to)),
                    _ => bounds(*from, *to),
                }
            } else {
                bounds(*from, *to)
            };
            LiveMeasureState::ErrorFunction {
                measured: LiveMeasureOperand::compile(measured, params)?,
                comparison: LiveMeasureOperand::compile(comparison, params)?,
                norm: *norm,
                lower,
                upper,
                minval: *minval,
                ymin: *ymin,
                ymax: *ymax,
                sum: 0.0,
                count: 0,
            }
        }
        MeasureType::Find {
            signal,
            at,
            when,
            from,
            to,
            td,
            minval,
        }
        | MeasureType::Derivative {
            signal,
            at,
            when,
            from,
            to,
            td,
            minval,
        } => {
            let (lower, upper) = point_bounds(*from, *to, *td);
            LiveMeasureState::Point {
                signal: Some(LiveMeasureOperand::compile(signal, params)?),
                at: *at,
                condition: when
                    .as_ref()
                    .map(|condition| LiveCondition::compile(condition, *minval, params))
                    .transpose()?
                    .map(Box::new),
                lower,
                upper,
                minval: *minval,
                kind: if matches!(statement.measure_type, MeasureType::Find { .. }) {
                    LivePointKind::Find
                } else {
                    LivePointKind::Derivative
                },
                previous_signal: None,
                negative_results: VecDeque::new(),
                complete: false,
            }
        }
        MeasureType::When {
            condition,
            from,
            to,
            td,
            minval,
        } => {
            let (lower, upper) = point_bounds(*from, *to, *td);
            LiveMeasureState::Point {
                signal: None,
                at: None,
                condition: Some(Box::new(LiveCondition::compile(
                    condition, *minval, params,
                )?)),
                lower,
                upper,
                minval: *minval,
                kind: LivePointKind::When,
                previous_signal: None,
                negative_results: VecDeque::new(),
                complete: false,
            }
        }
        MeasureType::Delay {
            trig,
            targ,
            from,
            to,
            minval,
        } => {
            let legacy = analysis.eq_ignore_ascii_case("TRAN")
                && (use_legacy_tran_trig_targ
                    || trig.frac_max.is_some()
                    || targ.frac_max.is_some());
            if !legacy && (trig.frac_max.is_some() || targ.frac_max.is_some()) {
                return Err(format!(
                    "FRAC_MAX is supported only by scalar TRAN TRIG/TARG for measure {}",
                    statement.name
                ));
            }
            let axis_ascending = axis.windows(2).find_map(first_ordered_pair).unwrap_or(true);
            let axis_minimum = axis.iter().copied().fold(Value::INFINITY, Value::min);
            let axis_maximum = axis.iter().copied().fold(Value::NEG_INFINITY, Value::max);
            if legacy && matches!(&targ.event, TriggerEvent::At(_)) {
                return Err(format!(
                    "AT keyword not allowed in legacy TARG block for measure {}",
                    statement.name
                ));
            }
            let legacy_td = targ.td.or(trig.td);
            let trigger_td = if legacy { legacy_td } else { trig.td };
            let target_td = if legacy {
                legacy_td
            } else {
                targ.td.or(trig.td)
            };
            LiveMeasureState::Delay(Box::new(LiveDelayState {
                frac_tracker: (legacy && (trig.frac_max.is_some() || targ.frac_max.is_some()))
                    .then(|| LegacyFracDelayTracker::new(trig, targ, *minval)),
                trigger: LiveDelayClause::compile(
                    trig, trigger_td, *from, *to, *minval, legacy, params,
                )?,
                target: LiveDelayClause::compile(
                    targ, target_td, *from, *to, *minval, legacy, params,
                )?,
                axis_ascending,
                axis_minimum,
                axis_maximum,
            }))
        }
        MeasureType::FileError { signal, .. } => LiveMeasureState::FileError {
            signal: LiveMeasureOperand::compile(signal, params)?,
            samples: Vec::new(),
            frozen: false,
        },
        MeasureType::Param { expression } => {
            let (source, dependencies) =
                compile_live_equation_source(expression, &statement.name, params)?;
            LiveMeasureState::Param {
                source,
                dependencies,
            }
        }
    })
}

fn live_measurement_window_bounds(
    axis: &[Value],
    from: Option<Value>,
    to: Option<Value>,
) -> (Value, Value) {
    let ascending = axis.windows(2).find_map(first_ordered_pair).unwrap_or(true);
    match (from, to) {
        (Some(from), Some(to)) => (from, to),
        (Some(from), None) if ascending => (from, Value::INFINITY),
        (Some(from), None) => (Value::NEG_INFINITY, from),
        (None, Some(to)) if ascending => (Value::NEG_INFINITY, to),
        (None, Some(to)) => (to, Value::INFINITY),
        (None, None) => (Value::NEG_INFINITY, Value::INFINITY),
    }
}

fn freeze_live_file_error(
    program: &mut LiveMeasureProgram<'_>,
    read_row: usize,
    axis: &[Value],
) -> bool {
    let (signal_name, sample_count) = match program.state.as_mut() {
        Some(LiveMeasureState::FileError {
            signal,
            samples,
            frozen,
            ..
        }) if !*frozen => {
            *frozen = true;
            (signal.authored.clone(), samples.len())
        }
        _ => return false,
    };
    if sample_count == 0 {
        // Xyce's ERROR getter caches the authored/default result even when a
        // forward reference reads it before the statement has accepted its
        // first point. Later updates do not change that cached scalar.
        program.initialized = true;
        return true;
    }
    let Some(LiveMeasureState::FileError { samples, .. }) = &program.state else {
        // The same borrow read `FileError` a moment ago; if it is gone the
        // getter has nothing to freeze.
        return true;
    };
    let mut signals = HashMap::new();
    signals.insert(signal_name, samples.as_slice());
    match MeasureEngine::evaluate_file_error_prefix_raw(
        program.statement,
        MeasureData {
            axis: axis.get(..sample_count).unwrap_or(axis),
            signals: &signals,
            segment_starts: &[],
        },
    ) {
        Ok(value) => {
            program.current = value;
            program.initialized = true;
            if program.store_trace
                && program.values.len() == read_row + 1
                && let Some(stored) = program.values.get_mut(read_row)
            {
                *stored = value;
                if let Some(valid) = program.valid.get_mut(read_row) {
                    *valid = !value.is_nan();
                }
            }
        }
        Err(error) => program.failure = Some(error),
    }
    true
}

impl LiveCondition {
    fn compile(
        condition: &WhenCondition,
        minval: Value,
        params: &crate::netlist::ParamContext,
    ) -> Result<Self, String> {
        Ok(Self {
            left: LiveMeasureOperand::compile(&condition.left, params)?,
            right: match &condition.right {
                MeasureOperand::Constant(value) => LiveConditionOperand::Constant(*value),
                MeasureOperand::Waveform(name) => {
                    LiveConditionOperand::Waveform(LiveMeasureOperand::compile(name, params)?)
                }
                MeasureOperand::Result(name) => {
                    return Err(super::measure::unresolved_result_operand(name));
                }
            },
            edge: condition.occurrence.edge,
            number: condition.occurrence.number,
            minval,
            match_count: 0,
            negative_events: VecDeque::new(),
            previous: None,
        })
    }

    fn update(
        &mut self,
        sample: LiveMeasureRow,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
        window: LiveConditionWindow,
    ) -> Result<LiveConditionUpdate, String> {
        let LiveConditionWindow {
            lower,
            upper,
            exclusive_lower,
        } = window;
        let LiveMeasureRow {
            row,
            axis_value,
            starts_segment,
        } = sample;
        if starts_segment {
            self.previous = None;
        }
        let left = self.left.value(row, signals, reads, params)?;
        let right = match &mut self.right {
            LiveConditionOperand::Constant(value) => *value,
            LiveConditionOperand::Waveform(operand) => {
                operand.value(row, signals, reads, params)?
            }
        };
        let previous = self.previous.replace((axis_value, left, right));
        let Some((previous_axis, previous_left, previous_right)) = previous else {
            return Ok(LiveConditionUpdate::default());
        };
        let Some(crossing) = super::measure::measure_condition_crossing(
            previous_left,
            left,
            previous_right,
            right,
            self.minval,
        ) else {
            return Ok(LiveConditionUpdate::default());
        };
        let event_axis =
            super::measure::interpolate_extended_real(previous_axis, axis_value, crossing.fraction);
        if !super::measure::point_event_axis_in_window(event_axis, lower, upper, self.minval)
            || exclusive_lower.is_some_and(|lower| event_axis <= lower)
        {
            return Ok(LiveConditionUpdate::default());
        }
        self.match_count += match self.edge {
            EdgeType::Cross => 1,
            EdgeType::Rise => usize::from(crossing.direction == MeasureConditionDirection::Rise),
            EdgeType::Fall => usize::from(crossing.direction != MeasureConditionDirection::Rise),
        };
        let edge_matches = match self.edge {
            EdgeType::Rise => crossing.direction == MeasureConditionDirection::Rise,
            EdgeType::Fall => crossing.direction == MeasureConditionDirection::Fall,
            EdgeType::Cross => true,
        };
        if !edge_matches {
            return Ok(LiveConditionUpdate::default());
        }
        let current = LiveConditionEvent {
            fraction: crossing.fraction,
            axis: event_axis,
            current_within_minval: crossing.current_within_minval,
        };
        let selected = if self.number >= 0 {
            (self.match_count >= self.number as usize).then_some(current)
        } else if self.number < 0 {
            let Some(distance) = self.number.checked_abs().map(|distance| distance as usize) else {
                return Ok(LiveConditionUpdate {
                    current: Some(current),
                    selected: None,
                });
            };
            self.negative_events.push_back(current);
            if self.negative_events.len() > distance {
                self.negative_events.pop_front();
            }
            (self.negative_events.len() == distance)
                .then(|| self.negative_events.front().copied())
                .flatten()
        } else {
            None
        };
        Ok(LiveConditionUpdate {
            current: Some(current),
            selected,
        })
    }

    fn reset_segment(&mut self) {
        self.previous = None;
    }

    fn dependencies(&self, names: &mut Vec<String>) {
        names.extend(self.left.dependencies.iter().cloned());
        if let LiveConditionOperand::Waveform(right) = &self.right {
            names.extend(right.dependencies.iter().cloned());
        }
    }
}

impl LiveDelayClause {
    fn compile(
        clause: &TrigSpec,
        effective_td: Option<Value>,
        from: Option<Value>,
        to: Option<Value>,
        minval: Value,
        legacy: bool,
        params: &crate::netlist::ParamContext,
    ) -> Result<Self, String> {
        Ok(match &clause.event {
            TriggerEvent::At(at) => Self {
                at: Some(*at),
                condition: None,
                td: effective_td,
                from,
                to,
                selected: None,
                negative_events: VecDeque::new(),
                minval,
                legacy,
            },
            TriggerEvent::When(condition) => Self {
                at: None,
                condition: Some(LiveDelayCondition {
                    left: LiveMeasureOperand::compile(&condition.left, params)?,
                    right: match &condition.right {
                        MeasureOperand::Constant(value) => LiveConditionOperand::Constant(*value),
                        MeasureOperand::Waveform(name) => LiveConditionOperand::Waveform(
                            LiveMeasureOperand::compile(name, params)?,
                        ),
                        MeasureOperand::Result(name) => {
                            return Err(super::measure::unresolved_result_operand(name));
                        }
                    },
                    tracker: if legacy {
                        DelayConditionTracker::new_legacy(
                            condition.occurrence.edge,
                            condition.occurrence.number,
                            clause.occurrence_explicit,
                            minval,
                        )
                    } else {
                        DelayConditionTracker::new(
                            condition.occurrence.edge,
                            condition.occurrence.number,
                            clause.occurrence_explicit,
                            minval,
                        )
                    },
                    number: condition.occurrence.number,
                }),
                td: effective_td,
                from,
                to,
                selected: None,
                negative_events: VecDeque::new(),
                minval,
                legacy,
            },
        })
    }

    fn update(
        &mut self,
        sample: LiveSelectionRow,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
        after: Option<Value>,
        allow_selection: bool,
    ) -> Result<(), String> {
        let LiveSelectionRow {
            row,
            axis_value,
            ascending,
            axis_minimum,
            axis_maximum,
            starts_segment,
        } = sample;
        if starts_segment && let Some(condition) = &mut self.condition {
            condition.tracker.reset_segment();
        }
        if self.selected.is_some()
            && (self.at.is_some()
                || self
                    .condition
                    .as_ref()
                    .is_some_and(|condition| condition.number >= 0))
        {
            return Ok(());
        }
        if let Some(target) = self.at {
            if self.selected.is_none()
                && target.is_finite()
                && if self.legacy {
                    super::measure::legacy_delay_accepts_sample(
                        axis_value,
                        self.td,
                        MeasureWindow {
                            from: self.from,
                            to: self.to,
                            td: None,
                            minval: self.minval,
                        },
                    ) && axis_value >= target
                } else {
                    live_delay_at_is_reached(
                        axis_value,
                        target,
                        ascending,
                        axis_minimum,
                        axis_maximum,
                        self.minval,
                    )
                }
            {
                self.selected = Some(if self.legacy { axis_value } else { target });
            }
            return Ok(());
        }
        let Some(condition) = &mut self.condition else {
            return Ok(());
        };
        if self.legacy
            && !super::measure::legacy_delay_accepts_sample(
                axis_value,
                self.td,
                MeasureWindow {
                    from: self.from,
                    to: self.to,
                    td: None,
                    minval: condition.tracker.minval(),
                },
            )
        {
            return Ok(());
        }
        let left = condition.left.value(row, signals, reads, params)?;
        let right = match &mut condition.right {
            LiveConditionOperand::Constant(value) => *value,
            LiveConditionOperand::Waveform(operand) => {
                operand.value(row, signals, reads, params)?
            }
        };
        if let Some(event_axis) = condition.tracker.update_with_td(
            axis_value,
            left,
            right,
            (!self.legacy).then_some(self.td).flatten(),
        ) && allow_selection
            && after.is_none_or(|trigger| axis_value > trigger)
        {
            if condition.number < 0 && !self.legacy {
                let distance = condition.number.unsigned_abs();
                self.negative_events.push_back(event_axis);
                if self.negative_events.len() > distance {
                    self.negative_events.pop_front();
                }
                self.selected = (self.negative_events.len() == distance)
                    .then(|| self.negative_events.front().copied())
                    .flatten();
            } else {
                // RiseFallDelay treats every negative count as LAST and
                // overwrites the selected result on each matching window.
                self.selected = Some(event_axis);
            }
        }
        Ok(())
    }

    fn sample(
        &mut self,
        row: usize,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
    ) -> Result<(Value, Value), String> {
        let Some(condition) = &mut self.condition else {
            return Ok((0.0, 0.0));
        };
        let value = condition.left.value(row, signals, reads, params)?;
        let target = match &mut condition.right {
            LiveConditionOperand::Constant(value) => *value,
            LiveConditionOperand::Waveform(operand) => {
                operand.value(row, signals, reads, params)?
            }
        };
        Ok((value, target))
    }

    fn dependencies(&self, names: &mut Vec<String>) {
        if self.selected.is_some()
            && self
                .condition
                .as_ref()
                .is_some_and(|condition| condition.number >= 0)
        {
            return;
        }
        if let Some(condition) = &self.condition {
            names.extend(condition.left.dependencies.iter().cloned());
            if let LiveConditionOperand::Waveform(right) = &condition.right {
                names.extend(right.dependencies.iter().cloned());
            }
        }
    }
}

impl LiveMeasureState {
    fn all_dependencies(&self) -> Vec<String> {
        let mut names = Vec::new();
        match self {
            Self::Equation { dependencies, .. } | Self::Param { dependencies, .. } => {
                names.extend(dependencies.iter().cloned());
            }
            Self::Extremum { signal, .. }
            | Self::OnOff { signal, .. }
            | Self::IntegralStatistic { signal, .. }
            | Self::FileError { signal, .. } => {
                names.extend(signal.dependencies.iter().cloned());
            }
            Self::ErrorFunction {
                measured,
                comparison,
                ..
            } => {
                names.extend(measured.dependencies.iter().cloned());
                names.extend(comparison.dependencies.iter().cloned());
            }
            Self::Point {
                signal, condition, ..
            } => {
                if let Some(signal) = signal {
                    names.extend(signal.dependencies.iter().cloned());
                }
                if let Some(condition) = condition {
                    condition.dependencies(&mut names);
                }
            }
            Self::Delay(state) => {
                state.trigger.dependencies(&mut names);
                state.target.dependencies(&mut names);
            }
            Self::FinishedRun => {}
        }
        names.sort();
        names.dedup();
        names
    }

    #[allow(clippy::too_many_arguments)]
    fn update(
        &mut self,
        row: usize,
        axis_value: Value,
        axis: &[Value],
        starts_segment: bool,
        signals: &CanonicalMeasureSignalIndex<'_>,
        reads: &mut LiveMeasureReadContext<'_, '_>,
        params: &crate::netlist::ParamContext,
        dc_sweep_ascending: Option<bool>,
    ) -> Result<Option<Value>, String> {
        match self {
            Self::Equation {
                source,
                from,
                to,
                td,
                ..
            } => {
                if !equation_axis_is_in_window(axis_value, *from, *to, *td, dc_sweep_ascending) {
                    return Ok(None);
                }
                // Raw references and raw circuit operators are deliberately
                // not reparsed as expressions. Besides preserving IEEE values,
                // this supports Xyce's legacy `I(YDEVICE BRANCH)` spelling.
                let value = match source {
                    LiveEquationSource::Expression(expression) => {
                        let value = expression.value(row, signals, reads, params)?;
                        crate::netlist::expr::normalize_xyce_expression_component(value.re)
                    }
                    LiveEquationSource::RawReference {
                        authored,
                        canonical_measure,
                        canonical_signal,
                    } => lookup_compiled_raw_equation_reference(
                        authored,
                        canonical_measure,
                        canonical_signal,
                        row,
                        signals,
                        reads,
                    )?,
                    LiveEquationSource::RawOutputOperator(operator) => {
                        operator.value(row, signals)?
                    }
                };
                Ok(Some(value))
            }
            Self::Extremum {
                signal,
                lower,
                upper,
                kind,
                crossing,
                interpolate_ends,
                previous,
                range,
            } => {
                let inside = live_axis_in_window(axis_value, *lower, *upper, 1.0e-12);
                if !inside && !*interpolate_ends {
                    return Ok(None);
                }
                let value = match signal.value(row, signals, reads, params) {
                    Ok(value) => value,
                    Err(_) if !inside => {
                        *previous = None;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                };
                if let Some(tracker) = crossing {
                    match tracker.step(value) {
                        None => return Ok(None),
                        Some(true) => *range = None,
                        Some(false) => {}
                    }
                }
                // A window can lie wholly between two accepted rows. Publish
                // its interpolated endpoints as soon as the pair is known.
                let mut contributed = false;
                let mut include = |v| {
                    let (lo, hi) = range.get_or_insert((v, v));
                    if v < *lo {
                        *lo = v;
                    }
                    if v > *hi {
                        *hi = v;
                    }
                    contributed = true;
                };
                if inside {
                    include(value);
                }
                if *interpolate_ends
                    && let Some((x0, y0)) = previous.replace((axis_value, value))
                    && !starts_segment
                {
                    for bound in [*lower, *upper] {
                        if x0.min(axis_value) < bound && bound < x0.max(axis_value) {
                            include(super::measure::interpolate_sample(
                                x0, y0, axis_value, value, bound,
                            ));
                        }
                    }
                }
                // OUTPUT=SV/FREQ/TIME projects the terminal result only.
                Ok(range.filter(|_| contributed).map(|(lo, hi)| match kind {
                    LiveExtremum::Minimum => lo,
                    LiveExtremum::Maximum => hi,
                    LiveExtremum::PeakToPeak => hi - lo,
                }))
            }
            Self::OnOff {
                statistic,
                signal,
                from,
                to,
                td,
                on,
                off,
                minval,
                accumulator,
            } => {
                if !crate::analysis::measure::xyce_window_accepts(
                    axis_value, *from, *to, *td, *minval,
                ) {
                    return Ok(None);
                }
                let value = signal.value(row, signals, reads, params)?;
                accumulator.push(axis_value, value, *on, *off, *minval);
                Ok(accumulator.result(*statistic))
            }
            Self::IntegralStatistic {
                signal,
                lower,
                upper,
                mode,
                direction,
                window,
                previous,
            } => {
                // The same intervals the final measurement integrates: a pair
                // straddling a sweep-segment start is not part of the
                // waveform, and a window edge between samples cuts its
                // interval, so a sample outside the window still bounds one.
                if starts_segment {
                    *previous = None;
                }
                let in_window = live_axis_in_window(axis_value, *lower, *upper, 1.0e-12);
                let value = match signal.value(row, signals, reads, params) {
                    Ok(value) => value,
                    Err(_) if !in_window => {
                        *previous = None;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                };
                let contributed = previous.is_some_and(|last| {
                    window.add_clipped(*mode, last, (axis_value, value), *lower, *upper)
                });
                *previous = Some((axis_value, value));
                if !in_window && !contributed {
                    return Ok(None);
                }
                Ok(window.value(*mode, *direction))
            }
            Self::ErrorFunction {
                measured,
                comparison,
                norm,
                lower,
                upper,
                minval,
                ymin,
                ymax,
                sum,
                count,
            } => {
                if !minval.is_finite() || !ymin.is_finite() || !ymax.is_finite() {
                    return Err("ERR limits must be finite".to_string());
                }
                if !live_axis_in_window(axis_value, *lower, *upper, *minval) {
                    return Ok(None);
                }
                let measured_value = measured.value(row, signals, reads, params)?;
                let comparison_value = comparison.value(row, signals, reads, params)?;
                let magnitude = measured_value.abs();
                if !(magnitude >= *ymin - ymin.abs() * 1.0e-12
                    && magnitude <= *ymax + ymax.abs() * 1.0e-12)
                {
                    // Xyce marks ERR initialized before applying YMIN/YMAX.
                    // With no qualifying rows its raw getter is 0/0 (NaN);
                    // once an aggregate exists, a skipped row retains it.
                    return Ok((*count == 0).then_some(Value::NAN));
                }
                let denominator = magnitude.max(*minval);
                let relative_error = (measured_value - comparison_value) / denominator;
                *sum += match norm {
                    ErrorFunctionNorm::RootMeanSquare => relative_error * relative_error,
                    ErrorFunctionNorm::MeanAbsolute => relative_error.abs(),
                };
                *count += 1;
                let mean = *sum / *count as Value;
                Ok(Some(match norm {
                    ErrorFunctionNorm::RootMeanSquare => mean.sqrt(),
                    ErrorFunctionNorm::MeanAbsolute => mean,
                }))
            }
            Self::Point {
                signal,
                at,
                condition,
                lower,
                upper,
                minval,
                kind,
                previous_signal,
                negative_results,
                complete,
            } => {
                if *complete {
                    return Ok(None);
                }
                if starts_segment {
                    if let Some(condition) = condition {
                        condition.reset_segment();
                    }
                    *previous_signal = None;
                }
                let current_signal = signal
                    .as_mut()
                    .map(|signal| signal.value(row, signals, reads, params))
                    .transpose()?;
                let prior_signal = *previous_signal;
                *previous_signal = current_signal.map(|value| (axis_value, value));
                if let Some(target) = at {
                    if !live_axis_in_window(*target, *lower, *upper, *minval) {
                        return Ok(None);
                    }
                    if matches!(kind, LivePointKind::Derivative) && row == 0 {
                        return Ok(None);
                    }
                    let Some(current_signal) = current_signal else {
                        return Ok(None);
                    };
                    let Some(relation) = accepted_row_at_match(
                        prior_signal.map(|(axis, _)| axis),
                        axis_value,
                        *target,
                        *minval,
                    ) else {
                        return Ok(None);
                    };
                    let candidate = match (*kind, relation) {
                        (LivePointKind::Find, AcceptedRowAtMatch::Current) => {
                            LivePointCandidate::Defined(current_signal)
                        }
                        (LivePointKind::Find, AcceptedRowAtMatch::PreviousSegment { fraction }) => {
                            let Some((_, previous_signal)) = prior_signal else {
                                return Ok(None);
                            };
                            let value = super::measure::interpolate_extended_real(
                                previous_signal,
                                current_signal,
                                fraction,
                            );
                            if value.is_nan() {
                                LivePointCandidate::Undefined
                            } else {
                                LivePointCandidate::Defined(value)
                            }
                        }
                        (LivePointKind::Derivative, _) => {
                            let (previous_axis, previous_signal) =
                                prior_signal.unwrap_or((axis_value, current_signal));
                            LivePointCandidate::Defined(accepted_row_secant_slope(
                                previous_axis,
                                previous_signal,
                                axis_value,
                                current_signal,
                            ))
                        }
                        // `LivePointKind::When` never reaches an `AT`
                        // resolution: the WHEN arm returns above.
                        (LivePointKind::When, _) => LivePointCandidate::Undefined,
                    };
                    *complete = true;
                    return Ok(Some(candidate.numeric_value()));
                }
                let Some(condition) = condition else {
                    return Ok(None);
                };
                let update = condition.update(
                    LiveMeasureRow {
                        row,
                        axis_value,
                        starts_segment,
                    },
                    signals,
                    reads,
                    params,
                    LiveConditionWindow {
                        lower: *lower,
                        upper: *upper,
                        exclusive_lower: None,
                    },
                )?;
                if matches!(kind, LivePointKind::When) {
                    let Some(event) = update.selected else {
                        return Ok(None);
                    };
                    if condition.number >= 0 {
                        *complete = true;
                    }
                    return Ok(Some(event.axis));
                }

                let resolve = |event: LiveConditionEvent| {
                    let Some((previous_axis, previous_value)) = prior_signal else {
                        return Err("Point event has no prior source sample".to_string());
                    };
                    let Some(current_value) = current_signal else {
                        return Err("Point event has no current source sample".to_string());
                    };
                    match kind {
                        LivePointKind::Find => {
                            let value = if event.current_within_minval {
                                current_value
                            } else {
                                super::measure::interpolate_extended_real(
                                    previous_value,
                                    current_value,
                                    event.fraction,
                                )
                            };
                            if value.is_nan() {
                                Ok(LivePointCandidate::Undefined)
                            } else {
                                Ok(LivePointCandidate::Defined(value))
                            }
                        }
                        LivePointKind::Derivative => {
                            Ok(LivePointCandidate::Defined(accepted_row_secant_slope(
                                previous_axis,
                                previous_value,
                                axis_value,
                                current_value,
                            )))
                        }
                        // Handled by the WHEN arm above.
                        LivePointKind::When => Ok(LivePointCandidate::Undefined),
                    }
                };

                if condition.number >= 0 {
                    let Some(event) = update.selected else {
                        return Ok(None);
                    };
                    let candidate = resolve(event)?;
                    *complete = true;
                    return Ok(Some(candidate.numeric_value()));
                }
                if condition.number < 0 {
                    let Some(distance) = condition
                        .number
                        .checked_abs()
                        .map(|distance| distance as usize)
                    else {
                        return Ok(None);
                    };
                    if let Some(event) = update.current {
                        negative_results.push_back(resolve(event)?);
                        if negative_results.len() > distance {
                            negative_results.pop_front();
                        }
                    }
                    if update.selected.is_some() {
                        // Xyce's negative-RFC FIFO stores the raw candidate,
                        // including NaN, and remains active. Undefined is a
                        // recoverable numeric state, not a structural failure:
                        // later events can age it out of this bounded queue.
                        return Ok(negative_results
                            .front()
                            .map(LivePointCandidate::numeric_value));
                    }
                }
                Ok(None)
            }
            Self::Delay(state) => {
                let LiveDelayState {
                    trigger,
                    target,
                    frac_tracker,
                    axis_ascending,
                    axis_minimum,
                    axis_maximum,
                } = state.as_mut();
                if let Some(frac_tracker) = frac_tracker {
                    if !super::measure::legacy_delay_accepts_sample(
                        axis_value,
                        trigger.td,
                        MeasureWindow {
                            from: trigger.from,
                            to: trigger.to,
                            td: None,
                            minval: trigger.minval,
                        },
                    ) {
                        return Ok(None);
                    }
                    let (trigger_value, trigger_target) =
                        trigger.sample(row, signals, reads, params)?;
                    let (target_value, target_target) =
                        target.sample(row, signals, reads, params)?;
                    let pair = frac_tracker.update(
                        axis_value,
                        trigger_value,
                        trigger_target,
                        target_value,
                        target_target,
                    );
                    trigger.selected = pair.map(|(trigger, _)| trigger);
                    target.selected = pair.map(|(_, target)| target);
                    return Ok(pair.map(|(trigger, target)| target - trigger));
                }
                trigger.update(
                    LiveSelectionRow {
                        row,
                        axis_value,
                        ascending: *axis_ascending,
                        axis_minimum: *axis_minimum,
                        axis_maximum: *axis_maximum,
                        starts_segment,
                    },
                    signals,
                    reads,
                    params,
                    None,
                    true,
                )?;
                let trigger_axis = trigger.selected;
                let target_after = target.legacy.then_some(trigger_axis).flatten();
                target.update(
                    LiveSelectionRow {
                        row,
                        axis_value,
                        ascending: *axis_ascending,
                        axis_minimum: *axis_minimum,
                        axis_maximum: *axis_maximum,
                        starts_segment,
                    },
                    signals,
                    reads,
                    params,
                    target_after,
                    !target.legacy || trigger_axis.is_some(),
                )?;
                Ok(trigger
                    .selected
                    .zip(target.selected)
                    .map(|(trigger, target)| target - trigger))
            }
            Self::FinishedRun => Ok(None),
            Self::FileError {
                signal,
                samples,
                frozen,
                ..
            } => {
                if !*frozen {
                    samples.push(signal.value(row, signals, reads, params)?);
                }
                Ok(None)
            }
            Self::Param { source, .. } => {
                if row + 1 != axis.len() {
                    return Ok(None);
                }
                let value = match source {
                    LiveEquationSource::Expression(expression) => {
                        let value = expression.value(row, signals, reads, params)?;
                        if params.expression_dialect() != crate::config::ExpressionDialect::Xyce
                            && (!is_real(value) || value.re.is_nan())
                        {
                            return Err(
                                "PARAM expression produced a non-real or NaN value".to_string()
                            );
                        }
                        if params.expression_dialect() == crate::config::ExpressionDialect::Xyce {
                            crate::netlist::expr::normalize_xyce_expression_component(value.re)
                        } else {
                            value.re
                        }
                    }
                    LiveEquationSource::RawReference {
                        authored,
                        canonical_measure,
                        canonical_signal,
                    } => lookup_compiled_raw_equation_reference(
                        authored,
                        canonical_measure,
                        canonical_signal,
                        row,
                        signals,
                        reads,
                    )?,
                    LiveEquationSource::RawOutputOperator(operator) => {
                        operator.value(row, signals)?
                    }
                };
                Ok(Some(value))
            }
        }
    }
}

fn live_axis_in_window(axis: Value, lower: Value, upper: Value, tolerance: Value) -> bool {
    let lower_tolerance = if lower.is_finite() {
        (lower * tolerance).abs()
    } else {
        0.0
    };
    let upper_tolerance = if upper.is_finite() {
        (upper * tolerance).abs()
    } else {
        0.0
    };
    axis >= lower - lower_tolerance && axis <= upper + upper_tolerance
}

fn live_delay_at_is_reached(
    current_axis: Value,
    target: Value,
    ascending: bool,
    axis_minimum: Value,
    axis_maximum: Value,
    minval: Value,
) -> bool {
    if target < axis_minimum || target > axis_maximum {
        return false;
    }
    if ascending {
        current_axis - minval >= target
    } else {
        current_axis - minval <= target
    }
}

fn equation_axis_is_in_window(
    axis_value: Value,
    from: Option<Value>,
    to: Option<Value>,
    td: Option<Value>,
    dc_sweep_ascending: Option<bool>,
) -> bool {
    const XYCE_MEASURE_WINDOW_TOLERANCE: Value = 1.0e-12;
    let at_or_above =
        |bound: Value| axis_value >= bound - bound.abs() * XYCE_MEASURE_WINDOW_TOLERANCE;
    let at_or_below =
        |bound: Value| axis_value <= bound + bound.abs() * XYCE_MEASURE_WINDOW_TOLERANCE;

    if let Some(ascending) = dc_sweep_ascending {
        return match (from, to) {
            (Some(from), Some(to)) => at_or_above(from.min(to)) && at_or_below(from.max(to)),
            (Some(from), None) if ascending => at_or_above(from),
            (Some(from), None) => at_or_below(from),
            (None, Some(to)) if ascending => at_or_below(to),
            (None, Some(to)) => at_or_above(to),
            (None, None) => true,
        };
    }

    td.is_none_or(at_or_above) && from.is_none_or(at_or_above) && to.is_none_or(at_or_below)
}

fn lookup_compiled_raw_equation_reference(
    authored: &str,
    canonical_measure: &str,
    canonical_signal: &str,
    row: usize,
    signals: &CanonicalMeasureSignalIndex<'_>,
    reads: &mut LiveMeasureReadContext<'_, '_>,
) -> Result<Value, String> {
    if let Some(value) = reads.read_measure(canonical_measure)? {
        return Ok(value);
    }
    lookup_equation_signal_canonical_optional(signals, authored, canonical_signal, row)?
        .ok_or_else(|| format!("raw equation reference '{authored}' is unavailable at row {row}"))
}

fn split_equation_output_operator(operator: &str) -> Option<(&str, Vec<String>)> {
    let (name, arguments) = operator.split_once('(')?;
    let arguments = arguments.strip_suffix(')')?;
    if name.is_empty() || arguments.is_empty() {
        return None;
    }
    let arguments = arguments
        .split(',')
        .map(str::trim)
        .map(str::to_string)
        .collect::<Vec<_>>();
    arguments
        .iter()
        .all(|argument| !argument.is_empty())
        .then_some((name, arguments))
}

fn is_equation_voltage_accessor(name: &str) -> bool {
    matches!(name, "V" | "VR" | "VI" | "VM" | "VP" | "VDB")
}

fn is_equation_probe_accessor(name: &str) -> bool {
    matches!(
        name.to_ascii_uppercase().as_str(),
        "V" | "VM" | "VR" | "VI" | "VP" | "VDB" | "I" | "IM" | "IR" | "II" | "IP" | "IDB"
    )
}

fn is_equation_noise_accessor(name: &str) -> bool {
    matches!(name.to_ascii_uppercase().as_str(), "DNO" | "DNI")
}

fn is_equation_generic_output_accessor(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    !is_equation_probe_accessor(&upper)
        && !is_equation_noise_accessor(&upper)
        && upper != "IF"
        && (matches!(upper.as_str(), "N" | "P" | "W")
            || is_current_output_accessor(&upper)
            || is_equation_rf_accessor(&upper))
}

fn is_equation_rf_accessor(name: &str) -> bool {
    let Some((family, suffix)) = name.split_at_checked(1) else {
        return false;
    };
    matches!(family, "S" | "Y" | "Z") && matches!(suffix, "" | "R" | "I" | "M" | "P" | "DB")
}

fn single_voltage(expr: &NetExpr, params: &crate::netlist::ParamContext) -> Option<String> {
    let NetExpr::FnCall { name, args } = expr else {
        return None;
    };
    if !name.eq_ignore_ascii_case("V") || args.len() != 1 || params.has_function(name) {
        return None;
    }
    equation_probe_argument(args.first())
}

fn equation_probe_argument(argument: Option<&NetExpr>) -> Option<String> {
    match argument? {
        NetExpr::Param(name) => Some(name.clone()),
        NetExpr::Number(value) if value.is_finite() && value.fract() == 0.0 => {
            Some(format!("{value:.0}"))
        }
        _ => None,
    }
}

fn lookup_equation_signal_canonical_optional(
    signals: &CanonicalMeasureSignalIndex<'_>,
    authored_name: &str,
    canonical_name: &str,
    row: usize,
) -> Result<Option<Value>, String> {
    Ok(signals
        .get_canonical(authored_name, canonical_name)?
        .and_then(|values| values.get(row).copied()))
}

fn dc_sweep_coordinate(row: usize, value: Value) -> String {
    format!("sweep point {row} ({value:.16e})")
}

fn frequency_sweep_coordinate(row: usize, frequency: Value) -> String {
    format!("frequency point {row} ({frequency:.16e} Hz)")
}

fn result_schema_mismatch(
    analysis: &str,
    coordinate: String,
    signal_family: &str,
    expected_names: &[String],
    actual_names: &[String],
    expected_value_count: usize,
    actual_value_count: usize,
) -> SimulationError {
    SimulationError::result_schema_mismatch(
        analysis,
        Some(coordinate),
        signal_family,
        expected_names.to_vec(),
        actual_names.to_vec(),
        expected_value_count,
        actual_value_count,
    )
}

fn validate_named_result_schema(
    analysis: &str,
    coordinate: String,
    signal_family: &str,
    expected_names: &[String],
    actual_names: &[String],
    actual_value_count: usize,
) -> Result<(), SimulationError> {
    let expected_value_count = expected_names.len();
    if actual_names == expected_names && actual_value_count == expected_value_count {
        return Ok(());
    }
    Err(result_schema_mismatch(
        analysis,
        coordinate,
        signal_family,
        expected_names,
        actual_names,
        expected_value_count,
        actual_value_count,
    ))
}

/// Only materialize parameters actually read by a DC waveform or check.
/// The solver appends the value from its accepted deck, so no evaluation,
/// temperature replay or random draws need to be repeated after solving.
pub(crate) fn dc_check_bindings(
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, Vec<Value>)>, SimulationError> {
    use crate::netlist::{AssertAnalysis, AssertCheck};
    let mut names = std::collections::BTreeSet::new();
    let mut collect = |prepared: LivePreparedExpression| {
        names.extend(
            prepared
                .parameters
                .into_iter()
                .filter(|(name, _)| netlist.params.get(name).is_some())
                .map(|(_, param)| param.canonical_measure),
        );
    };
    for request in matching_print_requests(netlist, OutputAnalysisKind::Dc) {
        for (index, operand) in request.operand_kinds().iter().enumerate() {
            super::measure::continuous::poll(abort, index)?;
            let text = match operand {
                OutputOperandKind::Probe(SaveSignal::Raw(name)) => name,
                OutputOperandKind::Expression { body } => body,
                OutputOperandKind::Probe(_) => continue,
            };
            if let Ok(output) = OutputExpression::parse(text, &netlist.params, abort)
                && let Ok(prepared) = LivePreparedExpression::compile_output_with_abort(
                    &output,
                    &netlist.params,
                    abort,
                )
            {
                collect(prepared);
            }
        }
    }
    let mut visit = |text: &str| {
        let expression = text
            .strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .unwrap_or(text);
        // Use the same compiler as waveform evaluation. It visits a nested
        // .FUNC once, retaining free parameters but never its formal arguments
        // or node names in V()/I() calls. Invalid operands are reported by
        // the ordinary check evaluator.
        if let Ok(node) = netlist.params.parse_output_operand(expression)
            && let Ok(prepared) =
                LivePreparedExpression::compile_with_abort(&node, &netlist.params, abort)
        {
            collect(prepared);
        }
    };
    for (index, statement) in netlist.measurements.iter().enumerate() {
        super::measure::continuous::poll(abort, index)?;
        if statement.analysis.eq_ignore_ascii_case("DC")
            || statement.analysis.eq_ignore_ascii_case("DC_CONT")
        {
            visit_waveforms(statement, &mut visit);
            if let MeasureType::Equation { expression, .. } = &statement.measure_type {
                visit(&expression.text);
            }
        }
    }
    for (index, statement) in super::assertions::applicable(netlist, AssertAnalysis::Dc)
        .into_iter()
        .enumerate()
    {
        super::measure::continuous::poll(abort, index)?;
        match &statement.check {
            AssertCheck::Expression { expression, .. } => visit(expression),
            AssertCheck::Condition { condition } => visit(condition),
            _ => {}
        }
    }
    super::measure::continuous::poll(abort, 0)?;
    Ok(names.into_iter().map(|name| (name, Vec::new())).collect())
}

/// A DC row can be read directly from a solved grid or a legacy pair.
pub trait DcRow {
    fn row(&self) -> (&Value, &SimulationResult);
}
impl DcRow for (Value, &SimulationResult) {
    fn row(&self) -> (&Value, &SimulationResult) {
        (&self.0, self.1)
    }
}
impl DcRow for (Value, SimulationResult) {
    fn row(&self) -> (&Value, &SimulationResult) {
        (&self.0, &self.1)
    }
}
impl DcRow for crate::engine::DcSweepPointResult {
    fn row(&self) -> (&Value, &SimulationResult) {
        (&self.sweep_value, &self.result)
    }
}

fn validate_dc_sweep_schema(
    sweep: &[impl DcRow],
    first: &SimulationResult,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    for (row, (value, result)) in sweep.iter().map(DcRow::row).enumerate() {
        if row.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let coordinate = dc_sweep_coordinate(row, *value);
        validate_named_result_schema(
            "DC",
            coordinate.clone(),
            "node voltages",
            &first.node_names,
            &result.node_names,
            result.node_voltages.len(),
        )?;
        validate_named_result_schema(
            "DC",
            coordinate,
            "branch currents",
            &first.branch_names,
            &result.branch_names,
            result.branch_currents.len(),
        )?;
    }
    Ok(())
}

fn validate_ac_sweep_schema(
    sweep: &[AcResult],
    first: &AcResult,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    for (row, point) in sweep.iter().enumerate() {
        if row.is_multiple_of(64) && abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let coordinate = frequency_sweep_coordinate(row, point.frequency);
        validate_named_result_schema(
            "AC",
            coordinate.clone(),
            "node voltages",
            &first.node_names,
            &point.node_names,
            point.voltages.len(),
        )?;
        validate_named_result_schema(
            "AC",
            coordinate,
            "branch currents",
            &first.branch_names,
            &point.branch_names,
            point.currents.len(),
        )?;
    }
    Ok(())
}

fn validate_noise_sweep_schema(
    sweep: &[crate::analysis::NoiseResult],
    first: &crate::analysis::NoiseResult,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    for (row, point) in sweep.iter().enumerate() {
        super::measure::continuous::poll(abort, row)?;
        let coordinate = frequency_sweep_coordinate(row, point.frequency);
        validate_named_result_schema(
            "NOISE",
            coordinate.clone(),
            "node voltages",
            &first.node_names,
            &point.node_names,
            point.voltages.len(),
        )?;
        validate_named_result_schema(
            "NOISE",
            coordinate,
            "branch currents",
            &first.branch_names,
            &point.branch_names,
            point.currents.len(),
        )?;
    }
    Ok(())
}

fn noise_identity_name(identity: &crate::analysis::NoiseSourceIdentity) -> String {
    match &identity.mechanism {
        Some(mechanism) => format!("{}:{mechanism}", identity.device),
        None => identity.device.clone(),
    }
}

fn noise_catalog_names(point: &crate::analysis::NoiseResult) -> Vec<String> {
    point
        .contribution_catalog
        .iter()
        .map(noise_identity_name)
        .collect()
}

/// Owned per-signal series extracted from a DC sweep, from which a
/// measurement signal table can be borrowed.
pub struct DcSweepSeries {
    axis: Vec<Value>,
    /// (raw name, prefix, series)
    storage: Vec<(String, char, Vec<Value>)>,
    /// (complete SPICE probe name, series)
    observables: Vec<(String, Vec<Value>)>,
}

impl DcSweepSeries {
    /// Collect node-voltage and branch-current series across the sweep.
    /// Returns `Ok(None)` for an empty sweep. Every accepted point must retain
    /// the same named result schema; malformed or topology-dependent rows fail
    /// explicitly instead of being padded with plausible zero values.
    pub fn from_sweep(
        sweep: &[(Value, SimulationResult)],
    ) -> Result<Option<Self>, SimulationError> {
        Self::from_sweep_with_abort(sweep, &NoAbort)
    }

    pub(crate) fn from_sweep_with_abort(
        sweep: &[impl DcRow],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let Some((_, first)) = sweep.first().map(DcRow::row) else {
            return Ok(None);
        };
        validate_dc_sweep_schema(sweep, first, abort)?;
        let mut axis = Vec::with_capacity(sweep.len());
        for (index, (value, _)) in sweep.iter().map(DcRow::row).enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            axis.push(*value);
        }

        let mut storage: Vec<(String, char, Vec<Value>)> = Vec::new();
        for node in 1..first.node_voltages.len() {
            if node.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            // A net only the event domain resolves has no measurable voltage,
            // so it gets no entry here: a `.MEASURE DC ... V(q)` misses, and
            // the miss is rewritten into the one refusal sentence rather than
            // answered with the placeholder row's zero.
            if first.event_only_node_kind(node).is_some() {
                continue;
            }
            let mut series = Vec::with_capacity(sweep.len());
            for (row, (sweep_value, result)) in sweep.iter().map(DcRow::row).enumerate() {
                if row.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let value = result.node_voltages.get(node).copied().ok_or_else(|| {
                    result_schema_mismatch(
                        "DC",
                        dc_sweep_coordinate(row, *sweep_value),
                        "node voltages",
                        &first.node_names,
                        &result.node_names,
                        first.node_voltages.len(),
                        result.node_voltages.len(),
                    )
                })?;
                series.push(value);
            }
            let fallback = node.to_string();
            let raw = first
                .node_names
                .get(node)
                .filter(|name| !name.is_empty())
                .cloned()
                .unwrap_or(fallback);
            // A numeric node name is still a canonical SPICE name, not the
            // solver's internal node index. Adding index aliases for named
            // nodes can overwrite real V(1), V(2), ... waveforms when solver
            // ordering differs from numeric-name ordering.
            storage.push((raw, 'V', series));
        }
        for (branch, name) in first.branch_names.iter().enumerate() {
            if branch.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if name.is_empty() {
                continue;
            }
            let mut series = Vec::with_capacity(sweep.len());
            for (row, (sweep_value, result)) in sweep.iter().map(DcRow::row).enumerate() {
                if row.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let value = result.branch_currents.get(branch).copied().ok_or_else(|| {
                    result_schema_mismatch(
                        "DC",
                        dc_sweep_coordinate(row, *sweep_value),
                        "branch currents",
                        &first.branch_names,
                        &result.branch_names,
                        first.branch_currents.len(),
                        result.branch_currents.len(),
                    )
                })?;
                series.push(value);
            }
            storage.push((name.clone(), 'I', series));
        }

        // Parameter sweeps can rebuild the circuit at every point and may
        // change the lowering topology (for example, a resistor can cross the
        // threshold between nodal and explicit-branch forms). Form a union
        // before requiring a complete waveform so a name first introduced
        // after row zero is not silently omitted.
        let mut observable_names = Vec::<&str>::new();
        let mut known_names = HashSet::<&str>::new();
        for (row, (_sweep_value, result)) in sweep.iter().map(DcRow::row).enumerate() {
            if row.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            for (index, (name, _)) in result.dc_observables.iter().enumerate() {
                if index.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                if known_names.insert(name) {
                    observable_names.push(name);
                }
            }
        }
        let mut observables = Vec::<(String, Vec<Value>)>::new();
        let mut alike = HashMap::<String, Vec<usize>>::new();
        for (index, name) in observable_names.into_iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let mut values = Vec::with_capacity(sweep.len());
            let mut complete = true;
            for (row, (_sweep_value, result)) in sweep.iter().map(DcRow::row).enumerate() {
                if row.is_multiple_of(64) && abort.is_aborted() {
                    return Err(SimulationError::Aborted);
                }
                let Some(value) = result.try_dc_observable_named(name) else {
                    complete = false;
                    break;
                };
                values.push(value);
            }
            if !complete {
                continue;
            }
            // Two names alike but for case are one signal a deck spells two
            // ways, unless a module declares both and gives each its values.
            let alike = alike.entry(name.to_ascii_lowercase()).or_default();
            let same_values = |&known: &usize| {
                observables.get(known).is_some_and(|(_, known)| {
                    let known = known.iter().map(|value| value.to_bits());
                    known.eq(values.iter().map(|value| value.to_bits()))
                })
            };
            if !alike.iter().any(same_values) {
                alike.push(observables.len());
                observables.push((name.to_owned(), values));
            }
        }

        Ok(Some(Self {
            axis,
            storage,
            observables,
        }))
    }

    /// The swept values, used as the measurement abscissa.
    pub fn axis(&self) -> &[Value] {
        &self.axis
    }

    /// Borrowed signal table over the collected series.
    pub fn signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        // The sweep axis, so `FIND TIME WHEN ...` addresses the swept value.
        insert_case_variants(&mut signals, "Time", self.axis.as_slice());
        for (raw, prefix, series) in &self.storage {
            insert_wrapped_variants(&mut signals, *prefix, raw, series.as_slice());
            if *prefix == 'V' {
                insert_case_variants(&mut signals, raw, series.as_slice());
            }
        }
        for (name, series) in &self.observables {
            insert_case_variants(&mut signals, name, series.as_slice());
        }
        for (name, series) in &self.observables {
            if let Some(alias) = dc_lead_current_alias(name)
                && !signals.contains_key(&alias)
            {
                insert_case_variants(&mut signals, &alias, series.as_slice());
            }
        }
        // Of two variables alike but for case, each is read by its own name.
        let mut alike = HashMap::<String, usize>::new();
        for (name, _) in &self.observables {
            *alike.entry(name.to_ascii_lowercase()).or_default() += 1;
        }
        for (name, series) in &self.observables {
            let sharing = alike.get(&name.to_ascii_lowercase());
            if sharing.is_some_and(|names| *names > 1) {
                insert_exact_parameter_spellings(&mut signals, name, series.as_slice());
            }
        }
        signals
    }
}

/// Xyce's lead-current spelling, such as `IB(Q1)`, of a DC operating-point
/// observable such as `Q1:IB`.
///
/// A transient run records these leads as device traces and spells them both
/// ways (`insert_device_op_trace_spellings`); a DC sweep reads the same values
/// from each point's device report. Only the leads Xyce gives a BJT, MOSFET,
/// JFET or MESFET qualify, so a parameter that merely shares a spelling (a
/// capacitor's `IC`) never answers a lead-current operand.
fn dc_lead_current_alias(name: &str) -> Option<String> {
    let (device, parameter) = name.rsplit_once(':')?;
    let operator = parameter.to_ascii_uppercase();
    let lead = operator.strip_prefix('I')?;
    let letter = device
        .rsplit([':', '.'])
        .next()?
        .chars()
        .next()?
        .to_ascii_uppercase();
    let leads = match letter {
        'Q' => "BCES",
        'M' => "DGSB",
        'J' | 'Z' => "DGS",
        _ => return None,
    };
    (lead.len() == 1 && leads.contains(lead)).then(|| format!("{operator}({device})"))
}

/// The unit of a printed or measured phase (`VP(x)`, `IP(x)`, `ph(v(x))`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum PhaseUnit {
    #[default]
    Degrees,
    Radians,
}

impl PhaseUnit {
    /// The unit a deck's phase is in: ngspice's `vp()`/`ph()` give radians
    /// (cmath1.c `cx_ph`, with `cx_degrees` off unless a script sets
    /// `units=degrees`), and its `.meas` reads those vectors; Xyce's `VP()`
    /// gives degrees in output and measures unless
    /// `.OPTIONS OUTPUT PHASE_OUTPUT_RADIANS` asks for radians
    /// (N_IO_OpBuilders.C:704).
    pub(crate) fn of(netlist: &Netlist) -> Self {
        if netlist.parse_dialect() == crate::config::SpiceDialect::Ngspice
            || netlist.options.output_phase_radians == Some(true)
        {
            Self::Radians
        } else {
            Self::Degrees
        }
    }

    /// A phase of `radians` expressed in this unit.
    pub(crate) fn express(self, radians: Value) -> Value {
        match self {
            Self::Degrees => radians.to_degrees(),
            Self::Radians => radians,
        }
    }
}

/// Owned derived real projections of named complex signals.
///
/// AC and NOISE share Xyce's projection names and scalar-accessor semantics,
/// so the projections are materialized by one implementation. Keeping this
/// storage owned also makes every slice in the borrowed measurement map stable
/// for the duration of evaluation.
#[derive(Default)]
struct ComplexProjectionSeries {
    storage: Vec<(String, Vec<Value>)>,
    /// The unit of the `VP`/`IP` projections.
    phase_unit: PhaseUnit,
}

impl ComplexProjectionSeries {
    fn push_with_abort(
        &mut self,
        prefix: char,
        raw: &str,
        values: &[crate::Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<(), SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let mut magnitude = Vec::with_capacity(values.len());
        let mut db = Vec::with_capacity(values.len());
        let mut phase = Vec::with_capacity(values.len());
        let mut real = Vec::with_capacity(values.len());
        let mut imag = Vec::with_capacity(values.len());
        for (index, value) in values.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let norm = value.norm();
            magnitude.push(norm);
            db.push(20.0 * norm.log10());
            phase.push(self.phase_unit.express(value.arg()));
            real.push(value.re);
            imag.push(value.im);
        }

        self.storage
            .push((format!("{prefix}({raw})"), magnitude.clone()));
        self.storage.push((format!("{prefix}M({raw})"), magnitude));
        self.storage.push((format!("{prefix}DB({raw})"), db));
        self.storage.push((format!("{prefix}P({raw})"), phase));
        self.storage.push((format!("{prefix}R({raw})"), real));
        self.storage.push((format!("{prefix}I({raw})"), imag));
        if abort.is_aborted() {
            Err(SimulationError::Aborted)
        } else {
            Ok(())
        }
    }

    fn insert_all<'a>(&'a self, signals: &mut HashMap<String, &'a [Value]>) {
        for (key, series) in &self.storage {
            insert_case_variants(signals, key, series.as_slice());
        }
    }

    fn insert_scalar_aliases<'a>(&'a self, signals: &mut HashMap<String, &'a [Value]>) {
        for (key, series) in &self.storage {
            let upper = key.to_ascii_uppercase();
            let unqualified = if upper.starts_with("VR(") {
                Some(format!("V{}", &key[2..]))
            } else if upper.starts_with("IR(") {
                Some(format!("I{}", &key[2..]))
            } else {
                None
            };
            if let Some(unqualified) = unqualified {
                insert_case_variants(signals, &unqualified, series.as_slice());
            }
        }
    }
}

fn insert_frequency_axis_variants<'a>(
    signals: &mut HashMap<String, &'a [Value]>,
    axis: &'a [Value],
) {
    insert_case_variants(signals, "Time", axis);
    insert_case_variants(signals, "Frequency", axis);
    insert_case_variants(signals, "Freq", axis);
    insert_case_variants(signals, "Hertz", axis);
}

/// Owned per-signal series derived from an AC sweep, from which a
/// measurement signal table can be borrowed.
///
/// AC quantities are complex; measurements address the standard derived
/// real series. For a node `x`: `V(x)`/`VM(x)` magnitude, `VDB(x)`
/// 20·log10 magnitude, `VP(x)` phase (in degrees from [`Self::from_sweep`]),
/// `VR(x)`/`VI(x)` real and imaginary parts; branch currents use the `I`
/// prefix the same way. The
/// frequency axis is reachable as `TIME` (the measurement abscissa),
/// `FREQUENCY`, and `FREQ`.
pub struct AcSweepSeries {
    axis: Vec<Value>,
    projections: ComplexProjectionSeries,
    /// The currents named inside an instance (`X1:p`, a Verilog-A terminal's;
    /// `X1:ip`, its label; `X1:br`, a branch the module names), which a
    /// measure also reads bare and as `@X1[ip]`, as a transient's.
    instance_currents: Vec<String>,
}

impl AcSweepSeries {
    /// Collect the derived real series across the sweep. Returns `Ok(None)`
    /// for an empty sweep and a typed schema error for malformed rows.
    pub fn from_sweep(sweep: &[AcResult]) -> Result<Option<Self>, SimulationError> {
        Self::from_sweep_with_abort(sweep, PhaseUnit::Degrees, &NoAbort)
    }

    fn from_sweep_with_abort(
        sweep: &[AcResult],
        phase_unit: PhaseUnit,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, SimulationError> {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let Some(first) = sweep.first() else {
            return Ok(None);
        };
        validate_ac_sweep_schema(sweep, first, abort)?;
        let mut axis = Vec::with_capacity(sweep.len());
        for (index, point) in sweep.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            axis.push(point.frequency);
        }

        let mut projections = ComplexProjectionSeries {
            phase_unit,
            ..ComplexProjectionSeries::default()
        };

        for (index, name) in first.node_names.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            let raw = if name.is_empty() {
                (index + 1).to_string()
            } else {
                name.clone()
            };
            let values = sweep
                .iter()
                .enumerate()
                .map(|(row, point)| {
                    point.voltages.get(index).copied().ok_or_else(|| {
                        result_schema_mismatch(
                            "AC",
                            frequency_sweep_coordinate(row, point.frequency),
                            "node voltages",
                            &first.node_names,
                            &point.node_names,
                            first.voltages.len(),
                            point.voltages.len(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            projections.push_with_abort('V', &raw, &values, abort)?;
        }
        for (index, name) in first.branch_names.iter().enumerate() {
            if index.is_multiple_of(64) && abort.is_aborted() {
                return Err(SimulationError::Aborted);
            }
            if name.is_empty() {
                continue;
            }
            let values: Vec<crate::Complex64> = sweep
                .iter()
                .enumerate()
                .map(|(row, point)| {
                    point.currents.get(index).copied().ok_or_else(|| {
                        result_schema_mismatch(
                            "AC",
                            frequency_sweep_coordinate(row, point.frequency),
                            "branch currents",
                            &first.branch_names,
                            &point.branch_names,
                            first.currents.len(),
                            point.currents.len(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            projections.push_with_abort('I', name, &values, abort)?;
        }
        let instance_currents = first
            .branch_names
            .iter()
            .filter(|name| {
                !name.contains(['(', ')', '[', ']'])
                    && name
                        .rsplit_once(':')
                        .is_some_and(|(device, inner)| !device.is_empty() && !inner.is_empty())
            })
            .cloned()
            .collect();

        Ok(Some(Self {
            axis,
            projections,
            instance_currents,
        }))
    }

    /// The sweep frequencies, used as the measurement abscissa.
    pub fn axis(&self) -> &[Value] {
        &self.axis
    }

    /// Borrowed signal table over the collected series.
    pub fn signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        insert_frequency_axis_variants(&mut signals, self.axis.as_slice());
        self.projections.insert_all(&mut signals);
        self.insert_instance_current_spellings(&mut signals);
        signals
    }

    /// Signal table used by continuous AC equation measures.
    ///
    /// Xyce scalar AC measures and equation expressions define unqualified
    /// `V()`/`I()` accessors as the real projection. This view overlays those
    /// aliases without changing the explicit magnitude series in `VM()`/`IM()`.
    pub(crate) fn equation_signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals = self.signal_map();
        self.projections.insert_scalar_aliases(&mut signals);
        self.insert_instance_current_spellings(&mut signals);
        signals
    }

    /// A current named inside an instance is read bare and as a device
    /// value too, `X1:ip` and `@X1[ip]`, as its `I(X1:ip)` reads it in this
    /// table: no other series of the sweep is spelled either way.
    fn insert_instance_current_spellings(&self, signals: &mut HashMap<String, &[Value]>) {
        for name in &self.instance_currents {
            let Some(&series) = signals.get(&format!("I({name})")) else {
                continue;
            };
            let Some((device, inner)) = name.rsplit_once(':') else {
                continue;
            };
            insert_case_variants(signals, name, series);
            insert_case_variants(signals, &format!("@{device}[{inner}]"), series);
        }
    }
}

/// Owned series derived from a noise sweep: output and input-referred
/// spectral densities addressable as `ONOISE`/`INOISE` (also with the
/// `_SPECTRUM` suffix, matching the exported column names), with the
/// frequency axis as `TIME`/`FREQUENCY`/`FREQ`.
pub struct NoiseSweepSeries {
    axis: Vec<Value>,
    onoise: Vec<Value>,
    inoise: Vec<Value>,
    projections: ComplexProjectionSeries,
    contributions: Vec<(String, Vec<Value>)>,
}

impl NoiseSweepSeries {
    /// Collect spectral-density series across the sweep. Returns `Ok(None)`
    /// for an empty sweep and fails explicitly if the device contribution
    /// catalog changes between accepted frequency points.
    pub fn from_sweep(
        sweep: &[crate::analysis::NoiseResult],
    ) -> Result<Option<Self>, SimulationError> {
        Self::from_sweep_with_abort(sweep, PhaseUnit::Degrees, &NoAbort)
    }

    pub(crate) fn from_sweep_with_abort(
        sweep: &[crate::analysis::NoiseResult],
        phase_unit: PhaseUnit,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, SimulationError> {
        super::measure::continuous::poll(abort, 0)?;
        let Some(first) = sweep.first() else {
            return Ok(None);
        };
        validate_noise_sweep_schema(sweep, first, abort)?;
        let catalog_key = |identity: &crate::analysis::NoiseSourceIdentity| {
            (
                identity.device.to_ascii_uppercase(),
                identity
                    .mechanism
                    .as_ref()
                    .map(|mechanism| mechanism.to_ascii_uppercase()),
            )
        };
        let sorted_catalog = |point: &crate::analysis::NoiseResult| {
            let mut catalog = point
                .contribution_catalog
                .iter()
                .map(catalog_key)
                .collect::<Vec<_>>();
            catalog.sort_unstable();
            catalog
        };
        let expected_catalog = sorted_catalog(first);
        for (row, point) in sweep.iter().enumerate().skip(1) {
            super::measure::continuous::poll(abort, row)?;
            let actual_catalog = sorted_catalog(point);
            if actual_catalog != expected_catalog {
                let expected_names = noise_catalog_names(first);
                let actual_names = noise_catalog_names(point);
                return Err(result_schema_mismatch(
                    "NOISE",
                    frequency_sweep_coordinate(row, point.frequency),
                    "noise contribution catalog",
                    &expected_names,
                    &actual_names,
                    expected_names.len(),
                    actual_names.len(),
                ));
            }
        }

        let mut projections = ComplexProjectionSeries {
            phase_unit,
            ..ComplexProjectionSeries::default()
        };
        for (index, name) in first.node_names.iter().enumerate() {
            super::measure::continuous::poll(abort, index)?;
            let raw = if name.is_empty() {
                (index + 1).to_string()
            } else {
                name.clone()
            };
            projections.push_with_abort(
                'V',
                &raw,
                &sweep
                    .iter()
                    .enumerate()
                    .map(|(row, point)| {
                        super::measure::continuous::poll(abort, row)?;
                        point.voltages.get(index).copied().ok_or_else(|| {
                            result_schema_mismatch(
                                "NOISE",
                                frequency_sweep_coordinate(row, point.frequency),
                                "node voltages",
                                &first.node_names,
                                &point.node_names,
                                first.voltages.len(),
                                point.voltages.len(),
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                abort,
            )?;
        }
        for (index, name) in first.branch_names.iter().enumerate() {
            super::measure::continuous::poll(abort, index)?;
            if name.is_empty() {
                continue;
            }
            projections.push_with_abort(
                'I',
                name,
                &sweep
                    .iter()
                    .enumerate()
                    .map(|(row, point)| {
                        super::measure::continuous::poll(abort, row)?;
                        point.currents.get(index).copied().ok_or_else(|| {
                            result_schema_mismatch(
                                "NOISE",
                                frequency_sweep_coordinate(row, point.frequency),
                                "branch currents",
                                &first.branch_names,
                                &point.branch_names,
                                first.currents.len(),
                                point.currents.len(),
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                abort,
            )?;
        }
        let mut contribution_probes = Vec::new();
        let mut seen_devices = HashSet::new();
        let mut seen_mechanisms = HashSet::new();
        for (index, identity) in first.contribution_catalog.iter().enumerate() {
            super::measure::continuous::poll(abort, index)?;
            let device_key = identity.device.to_ascii_uppercase();
            if seen_devices.insert(device_key) {
                contribution_probes.push((identity.device.clone(), None));
            }
            if let Some(mechanism) = &identity.mechanism {
                let key = (
                    identity.device.to_ascii_uppercase(),
                    mechanism.to_ascii_uppercase(),
                );
                if seen_mechanisms.insert(key) {
                    contribution_probes.push((identity.device.clone(), Some(mechanism.clone())));
                }
            }
        }
        let has_input = sweep.iter().all(|point| point.input_referral_available());
        let mut contributions = Vec::with_capacity(contribution_probes.len() * 2);
        for (device, mechanism) in contribution_probes {
            super::measure::continuous::poll(abort, 0)?;
            for (prefix, kind) in [
                ("DNO", NoiseContributionKind::Output),
                ("DNI", NoiseContributionKind::Input),
            ] {
                if kind == NoiseContributionKind::Input && !has_input {
                    continue;
                }
                let probe = NoiseContributionProbe {
                    kind,
                    device: device.clone(),
                    mechanism: mechanism.clone(),
                };
                let name = match &mechanism {
                    Some(mechanism) => format!("{prefix}({device},{mechanism})"),
                    None => format!("{prefix}({device})"),
                };
                let values = sweep
                    .iter()
                    .enumerate()
                    .map(|(row, point)| {
                        super::measure::continuous::poll(abort, row)?;
                        point.contribution(&probe).map_err(|_| {
                            let actual_names = point
                                .contributions
                                .iter()
                                .map(|contribution| noise_identity_name(&contribution.identity))
                                .collect::<Vec<_>>();
                            result_schema_mismatch(
                                "NOISE",
                                frequency_sweep_coordinate(row, point.frequency),
                                "noise contributions",
                                &noise_catalog_names(point),
                                &actual_names,
                                point.contribution_catalog.len(),
                                point.contributions.len(),
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                contributions.push((name, values));
            }
        }

        let mut axis = Vec::with_capacity(sweep.len());
        let mut onoise = Vec::with_capacity(sweep.len());
        let mut inoise = Vec::with_capacity(sweep.len());
        for (row, point) in sweep.iter().enumerate() {
            super::measure::continuous::poll(abort, row)?;
            axis.push(point.frequency);
            // Preserve power spectral density; RMS conversion is opt-in.
            onoise.push(point.output_noise_density);
            if has_input {
                inoise.push(point.input_referred_density);
            }
        }
        Ok(Some(Self {
            axis,
            onoise,
            inoise,
            projections,
            contributions,
        }))
    }

    /// The sweep frequencies, used as the measurement abscissa.
    pub fn axis(&self) -> &[Value] {
        &self.axis
    }

    /// Borrowed signal table over the collected series.
    pub fn signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals: HashMap<String, &[Value]> = HashMap::new();
        insert_frequency_axis_variants(&mut signals, self.axis.as_slice());
        self.projections.insert_all(&mut signals);
        for key in ["Onoise", "Onoise_Spectrum"] {
            insert_case_variants(&mut signals, key, self.onoise.as_slice());
        }
        for key in ["Inoise", "Inoise_Spectrum"] {
            if !self.inoise.is_empty() {
                insert_case_variants(&mut signals, key, self.inoise.as_slice());
            }
        }
        for (name, waveform) in &self.contributions {
            insert_case_variants(&mut signals, name, waveform.as_slice());
        }
        signals
    }

    /// Signal table used by continuous NOISE equation measures. Bare complex
    /// probes are overlaid with their real-component projection.
    pub(crate) fn equation_signal_map(&self) -> HashMap<String, &[Value]> {
        let mut signals = self.signal_map();
        self.projections.insert_scalar_aliases(&mut signals);
        signals
    }
}

/// Evaluate the netlist's NOISE .MEAS statements against a sweep.
///
/// Returns an empty vector when the netlist has no NOISE measurements; an
/// empty sweep fails every statement explicitly rather than skipping it.
pub fn evaluate_noise_measurements(
    netlist: &Netlist,
    sweep: &[crate::analysis::NoiseResult],
) -> Vec<MeasureResult> {
    match evaluate_noise_measurements_with_abort(netlist, sweep, &NoAbort) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "NOISE");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

/// Evaluate scalar NOISE measurements with cooperative cancellation.
pub fn evaluate_noise_measurements_with_abort(
    netlist: &Netlist,
    sweep: &[crate::analysis::NoiseResult],
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_noise_measurements_with_parameters(netlist, sweep, None, abort)
}

/// Evaluate scalar NOISE table measurements with the resolved row parameters.
pub fn evaluate_noise_table_measurements_with_abort(
    netlist: &Netlist,
    table: &super::frequency_data::FrequencyDataResult<crate::analysis::NoiseResult>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_noise_measurements_with_parameters(
        netlist,
        &table.points,
        Some(&table.parameters),
        abort,
    )
}

fn evaluate_noise_measurements_with_parameters(
    netlist: &Netlist,
    sweep: &[crate::analysis::NoiseResult],
    parameters: Option<&MeasureParameterSeries>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let statements = measurements_for_analysis(netlist, "NOISE");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let series = match NoiseSweepSeries::from_sweep_with_abort(sweep, PhaseUnit::of(netlist), abort)
    {
        Ok(Some(series)) => series,
        Ok(None) => {
            return Ok(failed_measurements(
                &statements,
                "noise sweep produced no points",
            ));
        }
        Err(error) => return Err(error),
    };
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let alias_projection = match InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Noise,
        series.axis().len(),
        abort,
    ) {
        Ok(projection) => projection,
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    };
    let mut signals = series.equation_signal_map();
    match alias_projection.augment_with_abort(&mut signals, abort) {
        Ok(()) => {}
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    }
    // NOISE equations participate in the accepted-point stream just like AC
    // equations. A later WHEN/FIND-WHEN statement must see the equation's
    // current value as a waveform, rather than only its final scalar result.
    let equation_traces = match evaluate_equation_measurements_with_observations(
        netlist,
        "NOISE",
        series.axis(),
        &signals,
        -1.0,
        None,
        None,
        parameters,
        &HashSet::new(),
        abort,
    ) {
        Ok(evaluation) => Ok(evaluation.traces),
        Err(EquationMeasurementEvaluationError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(EquationMeasurementEvaluationError::Detail(error)) => Err(error),
    };
    let policy = MeasureEvaluationPolicy {
        global_default: netlist.options.measure_default_value,
        equation_default: -1.0,
        use_legacy_tran_trig_targ: false,
        events: None,
        streamed: None,
    };
    let mut results = match &equation_traces {
        Ok(traces) => evaluate_statements_with_equation_traces(
            &statements,
            series.axis(),
            &signals,
            MeasureParameters {
                base: &netlist.params,
                rows: parameters,
                phase_unit: PhaseUnit::of(netlist),
            },
            &[],
            traces,
            policy,
            abort,
        ),
        Err(_) => evaluate_statements(
            &statements,
            series.axis(),
            &signals,
            MeasureParameters {
                base: &netlist.params,
                rows: parameters,
                phase_unit: PhaseUnit::of(netlist),
            },
            policy,
            abort,
        ),
    }?;
    overlay_continuous_equation_results(&statements, &mut results, equation_traces, "NOISE");
    super::measure_units::annotate_native(
        netlist,
        "NOISE",
        &mut results,
        signals.keys(),
        sweep.first().and_then(|point| point.input_quantity),
    );
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(results)
    }
}

/// The netlist's measurement statements for one analysis kind
/// (`"TRAN"`, `"DC"`, `"AC"`, ...).
pub(crate) fn measurements_for_analysis<'a>(
    netlist: &'a Netlist,
    analysis: &str,
) -> Vec<&'a MeasureStatement> {
    netlist
        .measurements
        .iter()
        .filter(|m| m.analysis.eq_ignore_ascii_case(analysis))
        .collect()
}

fn failed_measurements(statements: &[&MeasureStatement], reason: &str) -> Vec<MeasureResult> {
    statements
        .iter()
        .map(|statement| MeasureResult::failed_for_statement(statement, reason))
        .collect()
}

fn failed_continuous_measurements(
    statements: &[&MeasureStatement],
    reason: &str,
) -> Vec<ContinuousMeasureResult> {
    statements
        .iter()
        .map(|statement| ContinuousMeasureResult {
            name: statement.name.clone(),
            records: Vec::new(),
            failure: Some(reason.to_string()),
            failure_metadata: None,
        })
        .collect()
}

fn evaluate_statements(
    statements: &[&MeasureStatement],
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    params: MeasureParameters<'_>,
    policy: MeasureEvaluationPolicy<'_>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_statements_with_segment_starts(statements, axis, signals, params, &[], policy, abort)
}

fn evaluate_statements_with_segment_starts(
    statements: &[&MeasureStatement],
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    params: MeasureParameters<'_>,
    segment_starts: &[usize],
    policy: MeasureEvaluationPolicy<'_>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    let derived = materialize_measure_expression_signals_with_limits_and_abort(
        statements,
        axis,
        signals,
        params,
        &ResourceLimits::unlimited(),
        abort,
    )?;
    let mut augmented_signals = signals.clone();
    for (name, waveform) in &derived {
        augmented_signals.insert(name.clone(), waveform.as_slice());
    }
    let mut engine = MeasureEngine::new();
    engine.set_use_legacy_tran_trig_targ(policy.use_legacy_tran_trig_targ);
    engine.set_event_operands(policy.events.cloned());
    engine.set_streamed(policy.streamed.cloned());
    for statement in statements {
        engine.add((*statement).clone());
    }
    engine.evaluate_with_segment_starts_and_context(
        MeasureData {
            axis,
            signals: &augmented_signals,
            segment_starts,
        },
        params,
        abort,
    )
}

/// How a batch of `.measure` statements is evaluated: the fallback the whole
/// run supplies, the fallback an equation measurement supplies, and whether
/// the legacy transient TRIG/TARG reading applies.
#[derive(Clone, Copy)]
struct MeasureEvaluationPolicy<'a> {
    global_default: Option<Value>,
    equation_default: Value,
    use_legacy_tran_trig_targ: bool,
    /// A transient run's `D()`/`E()` operands; `None` for every other run.
    events: Option<&'a Arc<EventOperands>>,
    /// A streamed transient evaluation's plan or results (see [`super::measure::stream`]).
    streamed: Option<&'a Arc<StreamedStatements>>,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_statements_with_equation_traces(
    statements: &[&MeasureStatement],
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    params: MeasureParameters<'_>,
    segment_starts: &[usize],
    traces: &[EquationMeasureTrace],
    policy: MeasureEvaluationPolicy<'_>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    let MeasureEvaluationPolicy {
        global_default,
        equation_default,
        use_legacy_tran_trig_targ,
        events,
        streamed,
    } = policy;
    let statement_dependencies = statements
        .iter()
        .map(|statement| statement_live_dependencies(statement, params.base))
        .collect::<Vec<_>>();
    let equation_positions = traces
        .iter()
        .map(|trace| {
            statements
                .iter()
                .position(|statement| statement.name.eq_ignore_ascii_case(&trace.name))
        })
        .collect::<Vec<_>>();
    let previous_values = traces
        .iter()
        .zip(&equation_positions)
        .map(|(trace, position)| {
            let statement = position.and_then(|position| statements.get(position).copied());
            let local_default = statement.and_then(|statement| statement.default_value);
            let implicit_default = statement.map_or(equation_default, |statement| {
                if matches!(statement.measure_type, MeasureType::Equation { .. }) {
                    equation_default
                } else {
                    0.0
                }
            });
            let default = global_default.or(local_default).unwrap_or(implicit_default);
            std::iter::once(default)
                .chain(
                    trace
                        .values
                        .iter()
                        .copied()
                        .take(axis.len().saturating_sub(1)),
                )
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    // Xyce updates every measurement sequentially at each accepted point. A
    // later consumer sees the producer's current-point value; a forward
    // consumer sees its previous-point value (or DEFAULT_VAL at row zero).
    //
    // A statement that reads no equation trace and derives no signal of its
    // own evaluates against `signals` itself; only the others own a copy, so
    // a deck of many measures over a large circuit does not copy and
    // re-index every waveform once per statement.
    let mut own_maps = statements
        .iter()
        .enumerate()
        .map(|(statement_index, _)| {
            let mut map: Option<HashMap<String, &[Value]>> = None;
            for (trace_index, trace) in traces.iter().enumerate() {
                if !statement_dependencies
                    .get(statement_index)
                    .is_some_and(|names| names.contains(&trace.name.to_ascii_uppercase()))
                {
                    continue;
                }
                let after_equation = equation_positions
                    .get(trace_index)
                    .copied()
                    .flatten()
                    .is_some_and(|equation_index| statement_index > equation_index);
                let values = if after_equation {
                    trace.values.as_slice()
                } else if let Some(previous) = previous_values.get(trace_index) {
                    previous.as_slice()
                } else {
                    continue;
                };
                insert_case_variants(
                    map.get_or_insert_with(|| signals.clone()),
                    &trace.name,
                    values,
                );
            }
            map
        })
        .collect::<Vec<_>>();

    let shared_index = measure_expression_signal_index(signals, params, abort)?;
    let expression_signals = statements
        .iter()
        .zip(&own_maps)
        .map(|(statement, map)| match map {
            Some(map) => materialize_measure_expression_signals_with_limits_and_abort(
                &[*statement],
                axis,
                map,
                params,
                &ResourceLimits::unlimited(),
                abort,
            ),
            None => materialize_measure_expression_signals_from_index(
                &[*statement],
                axis,
                &shared_index,
                params,
                &ResourceLimits::unlimited(),
                abort,
            ),
        })
        .collect::<Result<Vec<_>, _>>()?;
    drop(shared_index);
    for (map, derived) in own_maps.iter_mut().zip(&expression_signals) {
        if derived.is_empty() {
            continue;
        }
        let map = map.get_or_insert_with(|| signals.clone());
        for (name, waveform) in derived {
            map.insert(name.clone(), waveform.as_slice());
        }
    }
    let signal_maps = own_maps
        .iter()
        .map(|map| map.as_ref().unwrap_or(signals))
        .collect::<Vec<_>>();

    let mut engine = MeasureEngine::new();
    engine.set_use_legacy_tran_trig_targ(use_legacy_tran_trig_targ);
    engine.set_event_operands(events.cloned());
    engine.set_streamed(streamed.cloned());
    for statement in statements {
        engine.add((*statement).clone());
    }
    engine.evaluate_with_segment_starts_and_signal_maps_and_context(
        axis,
        &signal_maps,
        segment_starts,
        params,
        abort,
    )
}

pub(crate) fn statement_live_dependencies(
    statement: &MeasureStatement,
    params: &crate::netlist::ParamContext,
) -> HashSet<String> {
    let mut names = Vec::new();
    match &statement.measure_type {
        MeasureType::Delay { trig, targ, .. } => {
            for clause in [trig, targ] {
                if let TriggerEvent::When(when) = &clause.event {
                    add_live_condition_dependencies(when, &mut names, params);
                }
            }
        }
        MeasureType::Find { signal, when, .. } | MeasureType::Derivative { signal, when, .. } => {
            add_live_operand_dependencies(signal, &mut names, params);
            if let Some(when) = when {
                add_live_condition_dependencies(when, &mut names, params);
            }
        }
        MeasureType::When {
            condition: when, ..
        } => add_live_condition_dependencies(when, &mut names, params),
        MeasureType::Param { expression } | MeasureType::Equation { expression, .. } => {
            if let Ok((_, dependencies)) =
                compile_live_equation_source(expression, &statement.name, params)
            {
                names.extend(dependencies);
            }
        }
        MeasureType::ErrorFunction {
            measured,
            comparison,
            ..
        } => {
            add_live_operand_dependencies(measured, &mut names, params);
            add_live_operand_dependencies(comparison, &mut names, params);
        }
        MeasureType::FileError { signal, .. }
        | MeasureType::Min { signal, .. }
        | MeasureType::Max { signal, .. }
        | MeasureType::PeakToPeak { signal, .. }
        | MeasureType::Avg { signal, .. }
        | MeasureType::Rms { signal, .. }
        | MeasureType::Integ { signal, .. }
        | MeasureType::OnOff { signal, .. }
        | MeasureType::Fourier { signal, .. }
        | MeasureType::FftMetric { signal, .. } => {
            add_live_operand_dependencies(signal, &mut names, params)
        }
    }
    names.into_iter().collect()
}

fn add_live_operand_dependencies(
    authored: &str,
    names: &mut Vec<String>,
    params: &crate::netlist::ParamContext,
) {
    if let Ok(operand) = LiveMeasureOperand::compile(authored, params) {
        names.extend(operand.dependencies);
    } else {
        names.push(authored.to_ascii_uppercase());
    }
}

fn add_live_condition_dependencies(
    condition: &WhenCondition,
    names: &mut Vec<String>,
    params: &crate::netlist::ParamContext,
) {
    add_live_operand_dependencies(&condition.left, names, params);
    if let MeasureOperand::Waveform(right) = &condition.right {
        add_live_operand_dependencies(right, names, params);
    }
}

fn overlay_continuous_equation_results(
    statements: &[&MeasureStatement],
    results: &mut [MeasureResult],
    traces: Result<Vec<EquationMeasureTrace>, String>,
    analysis: &str,
) {
    match traces {
        Ok(traces) => {
            for (statement, result) in statements.iter().zip(results) {
                let equation = matches!(statement.measure_type, MeasureType::Equation { .. });
                let cached_file_error =
                    matches!(statement.measure_type, MeasureType::FileError { .. })
                        && traces.iter().any(|trace| {
                            trace.name.eq_ignore_ascii_case(&statement.name) && trace.initialized
                        });
                if !equation && !cached_file_error {
                    continue;
                }
                let Some(trace) = traces
                    .iter()
                    .find(|trace| trace.name.eq_ignore_ascii_case(&statement.name))
                else {
                    *result = MeasureResult::failed_for_statement(
                        statement,
                        &format!("continuous {analysis} equation trace was not produced"),
                    );
                    continue;
                };
                *result = if trace.initialized {
                    trace
                        .values
                        .last()
                        .copied()
                        .map(|value| MeasureResult::success(&statement.name, value))
                        .unwrap_or_else(|| {
                            MeasureResult::failed(
                                &statement.name,
                                &format!("continuous {analysis} equation trace is empty"),
                            )
                        })
                } else if equation {
                    MeasureResult::failed(
                        &statement.name,
                        &format!("continuous {analysis} equation window was never active"),
                    )
                } else {
                    continue;
                }
                .check_contract(statement);
            }
        }
        Err(err) => {
            for (statement, result) in statements.iter().zip(results) {
                if matches!(statement.measure_type, MeasureType::Equation { .. }) {
                    *result = MeasureResult::failed_for_statement(
                        statement,
                        &format!("continuous {analysis} equation evaluation failed: {err}"),
                    );
                }
            }
        }
    }
}

fn materialize_measure_expression_signals_with_limits_and_abort(
    statements: &[&MeasureStatement],
    axis: &[Value],
    signals: &HashMap<String, &[Value]>,
    params: MeasureParameters<'_>,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, Vec<Value>)>, SimulationError> {
    let signal_index = measure_expression_signal_index(signals, params, abort)?;
    materialize_measure_expression_signals_from_index(
        statements,
        axis,
        &signal_index,
        params,
        limits,
        abort,
    )
}

/// The lookup an authored measurement expression evaluates against.
fn measure_expression_signal_index<'a>(
    signals: &HashMap<String, &'a [Value]>,
    params: MeasureParameters<'a>,
    abort: &dyn AbortSignal,
) -> Result<CanonicalMeasureSignalIndex<'a>, SimulationError> {
    Ok(CanonicalMeasureSignalIndex::new_with_abort(signals, abort)?
        .with_parameters(params.rows)
        .with_phase_unit(params.phase_unit))
}

fn visit_waveforms(statement: &MeasureStatement, mut add: impl FnMut(&str)) {
    match &statement.measure_type {
        MeasureType::Delay { trig, targ, .. } => {
            for clause in [trig, targ] {
                if let TriggerEvent::When(condition) = &clause.event {
                    add(&condition.left);
                    if let MeasureOperand::Waveform(right) = &condition.right {
                        add(right);
                    }
                }
            }
        }
        MeasureType::Find { signal, when, .. } | MeasureType::Derivative { signal, when, .. } => {
            add(signal);
            if let Some(when) = when {
                add(&when.left);
                if let MeasureOperand::Waveform(right) = &when.right {
                    add(right);
                }
            }
        }
        MeasureType::When { condition, .. } => {
            add(&condition.left);
            if let MeasureOperand::Waveform(right) = &condition.right {
                add(right);
            }
        }
        MeasureType::ErrorFunction {
            measured,
            comparison,
            ..
        } => {
            add(measured);
            add(comparison);
        }
        MeasureType::FileError { signal, .. }
        | MeasureType::Min { signal, .. }
        | MeasureType::Max { signal, .. }
        | MeasureType::PeakToPeak { signal, .. }
        | MeasureType::Avg { signal, .. }
        | MeasureType::Rms { signal, .. }
        | MeasureType::Integ { signal, .. }
        | MeasureType::OnOff { signal, .. }
        | MeasureType::Fourier { signal, .. }
        | MeasureType::FftMetric { signal, .. } => add(signal),
        MeasureType::Param { .. } | MeasureType::Equation { .. } => {}
    }
}

fn materialize_measure_expression_signals_from_index(
    statements: &[&MeasureStatement],
    axis: &[Value],
    signal_index: &CanonicalMeasureSignalIndex<'_>,
    params: MeasureParameters<'_>,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, Vec<Value>)>, SimulationError> {
    let mut names = Vec::new();
    let mut add = |name: &str| {
        let expression = name.starts_with('{') && name.ends_with('}');
        let missing_probe = (name.starts_with('@')
            || split_equation_output_operator(name).is_some())
            && matches!(signal_index.get(name), Ok(None));
        if (expression || missing_probe) && !names.iter().any(|candidate| candidate == name) {
            names.push(name.to_string());
        }
    };
    for (index, statement) in statements.iter().enumerate() {
        super::measure::continuous::poll(abort, index)?;
        visit_waveforms(statement, &mut add);
    }

    let mut derived = Vec::new();
    let mut values = 0usize;
    for name in names {
        super::measure::continuous::poll(abort, 0)?;
        let requested = values.saturating_add(axis.len());
        ResourceLimitError::ensure(
            ResourceKind::ResultValues,
            requested,
            limits.max_result_values,
        )?;
        if !(name.starts_with('{') && name.ends_with('}')) {
            let Some(probe) = crate::netlist::parse_save_probe(&name).or_else(|| {
                // A simple N(node) has no device or parameter separator.
                n_probe_voltage_name(&name).map(|_| SaveSignal::Raw(name.clone()))
            }) else {
                continue;
            };
            match evaluate_output_operand(
                &name,
                &OutputOperandKind::Probe(probe),
                axis,
                signal_index,
                params.base,
                abort,
            ) {
                Ok(column) => {
                    derived.push((name, column.values));
                    values = requested;
                }
                Err(OutputOperandEvaluationError::Aborted) => return Err(SimulationError::Aborted),
                Err(OutputOperandEvaluationError::Detail { .. }) => {}
            }
            continue;
        }
        let Some(expression) = name.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
            continue;
        };
        let Ok(expression) = params.base.parse_output_operand(expression) else {
            continue;
        };
        let mut expression =
            match LivePreparedExpression::compile_with_abort(&expression, params.base, abort) {
                Ok(expression) => expression,
                Err(LivePreparedExpressionCompileError::Aborted) => {
                    return Err(SimulationError::Aborted);
                }
                Err(LivePreparedExpressionCompileError::Detail(_)) => continue,
            };
        let mut waveform = Vec::new();
        waveform.try_reserve_exact(axis.len()).map_err(|source| {
            SimulationError::reserve_failed(
                &waveform,
                axis.len(),
                "measurement expression waveform",
                source,
            )
        })?;
        for row in 0..axis.len() {
            super::measure::continuous::poll(abort, row)?;
            match expression.value_with(row, signal_index, params.base, abort, &mut |_| Ok(None)) {
                // Authored measurement expressions normalize non-finite root
                // components before the scalar measurement engine consumes them.
                Ok(value) => waveform.push(
                    crate::netlist::expr::normalize_xyce_expression_component(value.re),
                ),
                Err(ExpressionEvaluationError::Aborted) => return Err(SimulationError::Aborted),
                Err(ExpressionEvaluationError::Expression(_)) => break,
            }
        }
        if waveform.len() == axis.len() {
            derived.push((name, waveform));
            values = requested;
        }
    }
    Ok(derived)
}

fn materialize_differential_voltage_signals(
    statements: &[&MeasureStatement],
    point_count: usize,
    signals: &HashMap<String, &[Value]>,
) -> Result<Vec<(String, Vec<Value>)>, String> {
    let mut names = Vec::new();
    let mut seen_names = HashSet::new();
    let mut add = |name: &str| {
        let trimmed = name.trim();
        if differential_voltage_nodes(trimmed).is_some()
            && seen_names.insert(canonical_measure_signal_name(trimmed))
        {
            names.push(trimmed.to_string());
        }
    };
    for statement in statements {
        visit_waveforms(statement, &mut add);
    }
    if names.is_empty() {
        return Ok(Vec::new());
    }

    let signal_index = CanonicalMeasureSignalIndex::new(signals);
    let mut materialized = Vec::with_capacity(names.len());
    for name in names {
        let Some((positive, negative)) = differential_voltage_nodes(&name) else {
            continue;
        };
        if let Some(values) = signal_index.get(&name)?
            && values.len() == point_count
        {
            materialized.push((name, values.to_vec()));
            continue;
        }
        let Some(positive) = measurement_node_waveform(positive, point_count, &signal_index)?
        else {
            continue;
        };
        let Some(negative) = measurement_node_waveform(negative, point_count, &signal_index)?
        else {
            continue;
        };
        let waveform = positive
            .zip(negative)
            .map(|(positive, negative)| positive - negative)
            .collect();
        materialized.push((name, waveform));
    }
    Ok(materialized)
}

fn differential_voltage_nodes(signal: &str) -> Option<(&str, &str)> {
    let (operator, arguments) = signal.split_once('(')?;
    if !operator.eq_ignore_ascii_case("V") {
        return None;
    }
    let arguments = arguments.strip_suffix(')')?;
    let (positive, negative) = arguments.split_once(',')?;
    let positive = positive.trim();
    let negative = negative.trim();
    (!positive.is_empty() && !negative.is_empty()).then_some((positive, negative))
}

fn measurement_node_waveform<'a>(
    node: &str,
    point_count: usize,
    signals: &CanonicalMeasureSignalIndex<'a>,
) -> Result<Option<impl Iterator<Item = Value> + 'a>, String> {
    // Both sides can span a long transient. Borrow the original samples
    // and represent ground by an implicit zero instead of a third column.
    let (values, zeros) = if node == "0" {
        (&[][..], point_count)
    } else {
        let Some(waveform) = signals.get(node)? else {
            return Ok(None);
        };
        if waveform.len() != point_count {
            return Err(format!(
                "measurement node '{node}' has {} points, expected {point_count}",
                waveform.len()
            ));
        }
        (waveform, 0)
    };
    Ok(Some(
        values
            .iter()
            .copied()
            .chain(std::iter::repeat_n(0.0, zeros)),
    ))
}

/// Evaluate the netlist's transient .MEAS statements against a result.
///
/// Returns an empty vector when the netlist has no transient measurements.
pub fn evaluate_tran_measurements(
    netlist: &Netlist,
    result: &TransientResult,
) -> Vec<MeasureResult> {
    match evaluate_tran_measurements_with_abort(netlist, result, &NoAbort) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "TRAN");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

/// Evaluate scalar transient measurements with cooperative cancellation.
pub fn evaluate_tran_measurements_with_abort(
    netlist: &Netlist,
    result: &TransientResult,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_tran_measurements_with_limits_and_abort(
        netlist,
        result,
        &ResourceLimits::default(),
        abort,
    )
}

/// As [`evaluate_tran_measurements_with_abort`], with the run's budget for
/// auxiliary outgoing expression waveforms.
pub fn evaluate_tran_measurements_with_limits_and_abort(
    netlist: &Netlist,
    result: &TransientResult,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_tran_measurements_directed(netlist, result, None, limits, abort)
}

/// [`evaluate_tran_measurements_with_abort`], with the statements of a streamed evaluation
/// planned or read from its pass instead of evaluated over `result`'s waveforms.
pub(crate) fn evaluate_tran_measurements_directed(
    netlist: &Netlist,
    result: &TransientResult,
    streamed: Option<&Arc<StreamedStatements>>,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let signals = retained_transient_signal_map(result);
    let mut measurements = evaluate_tran_measurements_with_signals_directed(
        netlist,
        &result.time,
        &signals,
        Some(result),
        streamed,
        limits,
        abort,
    )?;
    for measurement in &mut measurements {
        let refusal = measurement.error.as_deref().and_then(|error| {
            // An unrecorded private endpoint is event-only too; the refusal
            // that names its deck net is the one that says what to measure.
            private_endpoint_miss(error, result).or_else(|| event_only_signal_miss(error, result))
        });
        if let Some(refusal) = refusal {
            measurement.error = Some(refusal);
        }
    }
    Ok(measurements)
}

/// Evaluate `.MEASURE FFT` statements over the spectra of a transient's
/// `.FFT` cards.
pub fn evaluate_fft_measurements_with_abort(
    netlist: &Netlist,
    spectra: &[super::transient::TransientFftResult],
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    let statements = measurements_for_analysis(netlist, "FFT");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let mut engine = MeasureEngine::new();
    for statement in statements {
        engine.add(statement.clone());
    }
    engine.evaluate_spectra(
        spectra,
        MeasureParameters {
            base: &netlist.params,
            rows: None,
            phase_unit: PhaseUnit::of(netlist),
        },
        abort,
    )
}

/// Rewrite a measurement's "signal not found" into the private-endpoint
/// refusal when the missing name is a converter's event endpoint the run did
/// not record (`V(x1.q__event_0)` without an `.ESAVE` naming it).
fn private_endpoint_miss(error: &str, result: &TransientResult) -> Option<String> {
    let rest = error
        .strip_prefix("Signal '")
        .or_else(|| error.strip_prefix("When signal '"))?;
    let name = rest.strip_suffix("' not found")?.trim();
    let bare = name
        .get(2..)
        .filter(|_| {
            name.get(..2)
                .is_some_and(|accessor| accessor.eq_ignore_ascii_case("V("))
        })
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(name);
    super::measure::events::private_endpoint_refusal(bare, result)
}

/// Rewrite a measurement's "signal not found" into the event-only refusal when
/// the missing name is a net the result carries as events.
///
/// A bare `.MEASURE TRAN t FIND q WHEN ...` names `q` without an accessor, so
/// it is not among the card's typed dependencies and the pre-run refusal never
/// sees it; the miss surfaces here instead, from a signal table that
/// deliberately holds no entry for the net. "Signal 'q' not found" is then the
/// wrong diagnosis — the net is not missing, its voltage is — so the one
/// sentence replaces it, including for the `V(q)` spelling that reaches the
/// resolver through an equation rather than a dependency.
fn event_only_signal_miss(error: &str, result: &TransientResult) -> Option<String> {
    let rest = error.strip_prefix("Signal '")?;
    let name = rest.strip_suffix("' not found")?;
    let bare = name
        .trim()
        .strip_prefix("V(")
        .or_else(|| name.trim().strip_prefix("v("))
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(name.trim());
    result.event_only_node_kind(bare).map(|kind| {
        crate::analysis::transient::event_only_voltage_refusal(
            bare,
            kind,
            crate::analysis::transient::EventTraceSurface::Result,
        )
    })
}

/// [`event_only_signal_miss`] for a DC sweep or a single solved point.
///
/// The same spelling reaches the same dead end here — `.MEASURE DC ... FIND q`
/// names a net whose entry the signal table deliberately does not hold — and
/// the same sentence replaces "not found", naming the carrier a transient run
/// publishes it through.
fn dc_event_only_signal_miss(error: &str, sweep: &[impl DcRow]) -> Option<String> {
    let rest = error.strip_prefix("Signal '")?;
    let name = rest.strip_suffix("' not found")?;
    let bare = name
        .trim()
        .strip_prefix("V(")
        .or_else(|| name.trim().strip_prefix("v("))
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(name.trim());
    let (_, first) = sweep.first().map(DcRow::row)?;
    let node = first.node_index_named(bare)?;
    let kind = first.event_only_node_kind(node)?;
    Some(crate::analysis::transient::event_only_voltage_refusal(
        bare,
        kind,
        crate::analysis::transient::EventTraceSurface::SolvedPoint,
    ))
}

/// Re-evaluate the netlist's transient `.MEAS` statements over a serialized
/// point stream, such as a PRN or CSV file read by a `-remeasure` workflow.
///
/// The caller owns column parsing and supplies each serialized variable under
/// its authored header name. The independent axis is authoritative: `TIME`
/// spellings in `signals` are replaced with `time`. Signal lookup retains the
/// same case-insensitive, hierarchy-aware, ambiguity-checking semantics used
/// for native transient results.
pub fn evaluate_tran_remeasurements(
    netlist: &Netlist,
    time: &[Value],
    signals: &HashMap<String, &[Value]>,
) -> Vec<MeasureResult> {
    let mut signals = signals.clone();
    insert_case_variants(&mut signals, "Time", time);
    if let Err(error) = augment_remeasure_voltage_spellings(&mut signals) {
        let statements = measurements_for_analysis(netlist, "TRAN");
        return failed_measurements(&statements, &error);
    }
    evaluate_tran_measurements_with_signals(netlist, time, &signals)
}

/// Xyce registers a serialized `V(node)` column as solution symbol `node`.
/// Retain both spellings so measurements resolve identically whether a replay
/// producer wrote the wrapped probe or the underlying solution name. Distinct
/// columns that describe the same voltage fail closed instead of depending on
/// input-column or hash iteration order.
fn augment_remeasure_voltage_spellings(
    signals: &mut HashMap<String, &[Value]>,
) -> Result<(), String> {
    let index = CanonicalMeasureSignalIndex::new(signals);
    let aliases = signals
        .iter()
        .filter_map(|(name, waveform)| {
            remeasure_voltage_alias(name).map(|alias| (alias, *waveform))
        })
        .collect::<Vec<_>>();

    for (alias, waveform) in aliases {
        if let Some(existing) = index.get(&alias)?
            && (existing.len() != waveform.len()
                || !std::ptr::eq(existing.as_ptr(), waveform.as_ptr()))
        {
            return Err(format!(
                "serialized voltage column '{alias}' conflicts with an equivalent column"
            ));
        }
        insert_case_variants(signals, &alias, waveform);
    }
    Ok(())
}

fn remeasure_voltage_alias(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("TIME") {
        return None;
    }

    if name.len() >= 4
        && let Some(inner) = name
            .strip_prefix(['v', 'V'])
            .and_then(|rest| rest.strip_prefix('('))
            .and_then(|rest| rest.strip_suffix(')'))
    {
        let node = inner.trim();
        if !node.is_empty() && !node.contains(',') {
            return Some(node.to_string());
        }
        return None;
    }

    (!name.contains(['(', ')', '{', '}', ','])).then(|| format!("V({name})"))
}

fn evaluate_tran_measurements_with_signals(
    netlist: &Netlist,
    time: &[Value],
    source_signals: &HashMap<String, &[Value]>,
) -> Vec<MeasureResult> {
    match evaluate_tran_measurements_with_signals_and_abort(
        netlist,
        time,
        source_signals,
        None,
        &NoAbort,
    ) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "TRAN");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

pub(crate) fn evaluate_tran_measurements_with_signals_and_abort(
    netlist: &Netlist,
    time: &[Value],
    source_signals: &HashMap<String, &[Value]>,
    current_result: Option<&TransientResult>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_tran_measurements_with_signals_directed(
        netlist,
        time,
        source_signals,
        current_result,
        None,
        &ResourceLimits::default(),
        abort,
    )
}

/// Evaluate a compound measurement operand on the outgoing side of an
/// accepted event as well. The ordinary signal table remains incoming for
/// point, extrema and crossing measurements.
fn outgoing_expressions(
    netlist: &Netlist,
    statements: &[&MeasureStatement],
    time: &[Value],
    signals: &HashMap<String, &[Value]>,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<(String, Vec<Value>)>, SimulationError> {
    if !signals.keys().any(|name| name.starts_with(OUTGOING_PREFIX)) {
        return Ok(Vec::new());
    }
    let expressions = statements
        .iter()
        .copied()
        .filter(|statement| match &statement.measure_type {
            MeasureType::Integ { signal, .. }
            | MeasureType::Avg { signal, .. }
            | MeasureType::Rms { signal, .. } => {
                // IM/IR and the other projections must be applied to the
                // outgoing current, just as they are in a braced expression.
                signal.starts_with('{')
                    || differential_voltage_nodes(signal).is_some()
                    || signal.split_once('(').is_some_and(|(prefix, _)| {
                        let prefix = prefix.trim();
                        prefix.eq_ignore_ascii_case("N")
                            || (prefix.len() > 1 && is_equation_probe_accessor(prefix))
                    })
            }
            _ => false,
        })
        .collect::<Vec<_>>();
    if expressions.is_empty() {
        return Ok(Vec::new());
    }
    let mut right = signals.clone();
    for (name, column) in &mut right {
        if name.starts_with(OUTGOING_PREFIX) {
            continue;
        }
        let key = outgoing_name(name);
        if let Some(outgoing) = signals.get(&key).or_else(|| {
            // Capture plans use canonical paths. Prefer an exact device
            // parameter spelling before trying its flattened node name.
            if name.contains(':') {
                signals.get(&outgoing_name(&canonical_measure_signal_name(name)))
            } else {
                None
            }
        }) {
            *column = *outgoing;
        }
    }
    let mut materialized = materialize_measure_expression_signals_with_limits_and_abort(
        &expressions,
        time,
        &right,
        (&netlist.params).into(),
        limits,
        abort,
    )?;
    if expressions.iter().any(|m| match &m.measure_type {
        MeasureType::Integ { signal, .. }
        | MeasureType::Avg { signal, .. }
        | MeasureType::Rms { signal, .. } => differential_voltage_nodes(signal).is_some(),
        _ => false,
    }) {
        materialized.extend(
            materialize_differential_voltage_signals(&expressions, time.len(), &right)
                .map_err(SimulationError::Circuit)?,
        );
    }
    Ok(materialized)
}

fn evaluate_tran_measurements_with_signals_directed(
    netlist: &Netlist,
    time: &[Value],
    source_signals: &HashMap<String, &[Value]>,
    current_result: Option<&TransientResult>,
    streamed: Option<&Arc<StreamedStatements>>,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let statements = measurements_for_analysis(netlist, "TRAN");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let alias_projection = match InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Tran,
        time.len(),
        abort,
    ) {
        Ok(projection) => projection,
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    };
    // Reborrow caller-owned slices into a map whose lifetime is scoped to this
    // evaluation. Alias and differential projections own local waveforms, so
    // pinning the map to the caller's longer lifetime would make inserting
    // those safe local borrows impossible.
    let mut signals = source_signals
        .iter()
        .map(|(name, waveform)| (name.clone(), &**waveform))
        .collect::<HashMap<String, &[Value]>>();
    if let Some(result) = current_result {
        insert_current_limits(result, &mut signals);
    }
    match alias_projection.augment_with_abort(&mut signals, abort) {
        Ok(()) => {}
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    }
    let differential_signals =
        match materialize_differential_voltage_signals(&statements, time.len(), &signals) {
            Ok(signals) => signals,
            Err(error) => return Ok(failed_measurements(&statements, &error)),
        };
    // Derive outgoing operands before publishing incoming V(p,n) aliases.
    // Otherwise both direct probes and expressions can reuse the incoming
    // subtraction on the far side of a discontinuity.
    let outgoing = outgoing_expressions(netlist, &statements, time, &signals, limits, abort)?;
    for (name, waveform) in &differential_signals {
        insert_case_variants(&mut signals, name, waveform);
    }
    for (name, waveform) in &outgoing {
        signals.insert(outgoing_name(name), waveform.as_slice());
    }
    let mut current_overrides = HashMap::new();
    let impulse_failures = match streamed.map(|streamed| &**streamed) {
        Some(StreamedStatements::Results {
            impulse_failures, ..
        }) => impulse_failures.as_ref(),
        _ => None,
    };
    let live_traces = if let Some(failures) = impulse_failures {
        // A streamed run's impulses were read over its whole axis: the live route would have
        // read no row, kept no trace and given these failures (see [`tran_impulse_failures`]).
        current_overrides = failures.clone();
        Ok(Vec::new())
    } else {
        match evaluate_equation_measurements_with_observations(
            netlist,
            "TRAN",
            time,
            &signals,
            -1.0,
            None,
            current_result,
            None,
            &HashSet::new(),
            abort,
        ) {
            Ok(evaluation) => {
                current_overrides = evaluation.overrides;
                Ok(evaluation.traces)
            }
            Err(EquationMeasurementEvaluationError::Aborted) => {
                return Err(SimulationError::Aborted);
            }
            Err(EquationMeasurementEvaluationError::Detail(error)) => Err(error),
        }
    };
    // A card's `D()`/`E()` operands read the run's event traces as step
    // functions; the sampled table above holds no event column.
    let events = current_result.and_then(|result| EventOperands::new(netlist, &statements, result));
    let policy = MeasureEvaluationPolicy {
        global_default: netlist.options.measure_default_value,
        equation_default: -1.0,
        use_legacy_tran_trig_targ: netlist.options.measure_use_lttm(),
        events: events.as_ref(),
        streamed,
    };
    let mut results = match &live_traces {
        Ok(traces) => evaluate_statements_with_equation_traces(
            &statements,
            time,
            &signals,
            (&netlist.params).into(),
            &[],
            traces,
            policy,
            abort,
        ),
        Err(_) => evaluate_statements(
            &statements,
            time,
            &signals,
            (&netlist.params).into(),
            policy,
            abort,
        ),
    }?;
    overlay_continuous_equation_results(&statements, &mut results, live_traces, "TRAN");
    for result in &mut results {
        if let Some(replacement) = current_overrides.remove(&result.name.to_ascii_uppercase()) {
            *result = replacement;
        }
    }
    // An expression reads sampled points, where an event net has no column.
    if let Some(current) = current_result {
        for (statement, result) in statements.iter().zip(&mut results) {
            if let Some(refusal) =
                super::measure::events::expression_refusal(netlist, statement, current)
            {
                *result = MeasureResult::failed_for_statement(statement, &refusal);
            }
        }
    }
    super::measure_units::annotate_native(netlist, "TRAN", &mut results, signals.keys(), None);
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(results)
    }
}

/// Evaluate the netlist's DC .MEAS statements against a sweep.
///
/// Returns an empty vector when the netlist has no DC measurements; an empty
/// sweep fails every statement explicitly rather than skipping it.
pub fn evaluate_dc_measurements(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
) -> Vec<MeasureResult> {
    match evaluate_dc_measurements_with_abort(netlist, sweep, &NoAbort) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "DC");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

/// Evaluate scalar DC measurements with cooperative cancellation.
pub fn evaluate_dc_measurements_with_abort(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_dc_measurements_with_parameter_contexts_and_abort(netlist, sweep, &[], abort)
}

/// Evaluate DC measurements with an optional parameter context for every
/// accepted point. This preserves `.DC DATA` semantics when table columns
/// change parameters (and dependent parameters) from row to row.
pub fn evaluate_dc_measurements_with_parameter_contexts(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
    point_params: &[crate::netlist::ParamContext],
) -> Vec<MeasureResult> {
    match evaluate_dc_measurements_with_parameter_contexts_and_abort(
        netlist,
        sweep,
        point_params,
        &NoAbort,
    ) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "DC");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

/// Evaluate DC measurements with point-local parameter contexts and
/// cooperative cancellation.
pub fn evaluate_dc_measurements_with_parameter_contexts_and_abort(
    netlist: &Netlist,
    sweep: &[(Value, SimulationResult)],
    point_params: &[crate::netlist::ParamContext],
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    dc_measurements(netlist, sweep, point_params, None, abort)
}

impl crate::engine::DcSweepResult {
    /// Evaluate the deck's DC checks against the bindings of the accepted grid.
    pub fn measurements_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<MeasureResult>, SimulationError> {
        dc_measurements(netlist, &self.points, &[], Some(self), abort)
    }
}

fn dc_segments(
    grid: Option<&crate::engine::DcSweepResult>,
    netlist: &Netlist,
    count: usize,
) -> Vec<usize> {
    match grid
        .and_then(|grid| grid.axes.last())
        .map(|axis| axis.values.len())
    {
        Some(n) if n > 0 => (n..count).step_by(n).collect(),
        _ => dc_primary_segment_starts(netlist, count),
    }
}

fn dc_measurements(
    netlist: &Netlist,
    sweep: &[impl DcRow],
    point_params: &[crate::netlist::ParamContext],
    grid: Option<&crate::engine::DcSweepResult>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let statements = measurements_for_analysis(netlist, "DC");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let normalized_statements = statements
        .into_iter()
        .cloned()
        .map(normalize_dc_measurement_window)
        .collect::<Vec<_>>();
    let statements = normalized_statements.iter().collect::<Vec<_>>();
    let Some(series) = DcSweepSeries::from_sweep_with_abort(sweep, abort)? else {
        return Ok(failed_measurements(
            &statements,
            "DC sweep produced no points",
        ));
    };
    let alias_projection = match InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Dc,
        series.axis().len(),
        abort,
    ) {
        Ok(projection) => projection,
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    };
    let sweep_variables = DcSweepVariables::of(netlist, series.axis().len());
    let mut signals = series.signal_map();
    match alias_projection.augment_with_abort(&mut signals, abort) {
        Ok(()) => {}
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    }
    sweep_variables.insert(
        &mut signals,
        series.axis(),
        sweep
            .first()
            .map(DcRow::row)
            .map(|(_, point)| point.node_names.as_slice())
            .unwrap_or_default(),
    );
    let parameter_series = if point_params.is_empty() {
        Vec::new()
    } else if point_params.len() != series.axis().len() {
        return Ok(failed_measurements(
            &statements,
            "DC point-parameter context count does not match sweep length",
        ));
    } else {
        dc_parameter_context_series(point_params)
    };
    for (name, waveform) in parameter_series
        .iter()
        .chain(grid.into_iter().flat_map(|grid| &grid.bindings))
    {
        insert_case_variants(&mut signals, name, waveform);
    }
    let differential_signals = match materialize_differential_voltage_signals(
        &statements,
        series.axis().len(),
        &signals,
    ) {
        Ok(signals) => signals,
        Err(error) => return Ok(failed_measurements(&statements, &error)),
    };
    for (name, waveform) in &differential_signals {
        insert_case_variants(&mut signals, name, waveform);
    }
    // Continuous equation measures are live waveforms, not merely final
    // scalars. Their visibility at each statement depends on netlist order.
    let equation_traces = match evaluate_equation_measurements_with_abort(
        netlist,
        "DC",
        series.axis(),
        &signals,
        0.0,
        Some(dc_primary_sweep_is_ascending(netlist, series.axis())),
        abort,
    ) {
        Ok(traces) => Ok(traces),
        Err(EquationMeasurementEvaluationError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(EquationMeasurementEvaluationError::Detail(error)) => Err(error),
    };
    let segment_starts = dc_segments(grid, netlist, series.axis().len());
    let policy = MeasureEvaluationPolicy {
        global_default: netlist.options.measure_default_value,
        equation_default: 0.0,
        use_legacy_tran_trig_targ: false,
        events: None,
        streamed: None,
    };
    let mut results = match &equation_traces {
        Ok(traces) => evaluate_statements_with_equation_traces(
            &statements,
            series.axis(),
            &signals,
            (&netlist.params).into(),
            &segment_starts,
            traces,
            policy,
            abort,
        ),
        Err(_) => evaluate_statements_with_segment_starts(
            &statements,
            series.axis(),
            &signals,
            (&netlist.params).into(),
            &segment_starts,
            policy,
            abort,
        ),
    }?;
    overlay_continuous_equation_results(&statements, &mut results, equation_traces, "DC");
    super::measure_units::annotate_native(netlist, "DC", &mut results, signals.keys(), None);
    for measurement in &mut results {
        let refusal = measurement
            .error
            .as_deref()
            .and_then(|error| dc_event_only_signal_miss(error, sweep));
        if let Some(refusal) = refusal {
            measurement.error = Some(refusal);
        }
    }
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(results)
    }
}

fn dc_parameter_context_series(
    point_params: &[crate::netlist::ParamContext],
) -> Vec<(String, Vec<Value>)> {
    let mut names = std::collections::BTreeSet::new();
    for context in point_params {
        names.extend(
            context
                .numeric_parameters()
                .into_iter()
                .map(|(name, _)| name),
        );
    }
    names
        .into_iter()
        .filter_map(|name| {
            point_params
                .iter()
                .map(|context| context.get(&name))
                .collect::<Option<Vec<_>>>()
                .map(|values| (name, values))
        })
        .collect()
}

fn dc_primary_segment_starts(netlist: &Netlist, point_count: usize) -> Vec<usize> {
    let primary_point_counts = netlist.analyses.iter().filter_map(|analysis| {
        let crate::netlist::AnalysisCommand::Dc {
            start,
            stop,
            step,
            mode,
            sweep2: Some(sweep2),
            further_sweeps,
            ..
        } = analysis
        else {
            return None;
        };
        let primary_points = crate::netlist::DcSweepSpec {
            start: *start,
            stop: *stop,
            step: *step,
            mode: mode.clone(),
            restart: false,
        }
        .points()
        .len();
        // Every outer source together: the first source restarts once per
        // point of their grid.
        let secondary_points = std::iter::once(sweep2)
            .chain(further_sweeps)
            .try_fold(1usize, |count, sweep| {
                count.checked_mul(sweep.spec().points().len())
            })?;
        (primary_points > 0
            && secondary_points > 0
            && primary_points.checked_mul(secondary_points) == Some(point_count))
        .then_some(primary_points)
    });
    let mut matching_primary_points = primary_point_counts.collect::<Vec<_>>();
    matching_primary_points.sort_unstable();
    matching_primary_points.dedup();
    let [primary_points] = matching_primary_points.as_slice() else {
        return Vec::new();
    };
    (*primary_points..point_count)
        .step_by(*primary_points)
        .collect()
}

fn normalize_dc_measurement_window(mut statement: MeasureStatement) -> MeasureStatement {
    let bounds = match &mut statement.measure_type {
        MeasureType::Equation { from, to, .. }
        | MeasureType::Min { from, to, .. }
        | MeasureType::Max { from, to, .. }
        | MeasureType::PeakToPeak { from, to, .. }
        | MeasureType::Avg { from, to, .. }
        | MeasureType::Rms { from, to, .. }
        | MeasureType::Find { from, to, .. }
        | MeasureType::Derivative { from, to, .. }
        | MeasureType::When { from, to, .. }
        | MeasureType::ErrorFunction { from, to, .. } => Some((from, to)),
        MeasureType::Delay { .. }
        | MeasureType::FileError { .. }
        | MeasureType::Param { .. }
        | MeasureType::Integ { .. }
        | MeasureType::OnOff { .. }
        | MeasureType::Fourier { .. }
        | MeasureType::FftMetric { .. } => None,
    };
    if let Some((Some(from), Some(to))) = bounds
        && *from > *to
    {
        std::mem::swap(from, to);
    }
    statement
}

/// Evaluate the netlist's AC .MEAS statements against a sweep.
///
/// Returns an empty vector when the netlist has no AC measurements; an
/// empty sweep fails every statement explicitly rather than skipping it.
/// Xyce scalar AC semantics project bare `V(x)`/`I(x)` to the real component;
/// `VM`/`IM`, `VDB`/`IDB`, `VP`/`IP` (degrees), `VR`/`IR`, and `VI`/`II`
/// select the explicit derived quantities. The frequency axis is available as
/// `TIME`/`FREQUENCY`/`FREQ`/`HERTZ`.
pub fn evaluate_ac_measurements(netlist: &Netlist, sweep: &[AcResult]) -> Vec<MeasureResult> {
    match evaluate_ac_measurements_with_abort(netlist, sweep, &NoAbort) {
        Ok(results) => results,
        Err(error) => {
            let statements = measurements_for_analysis(netlist, "AC");
            failed_measurements(&statements, &error.to_string())
        }
    }
}

/// Evaluate scalar AC measurements with cooperative cancellation.
pub fn evaluate_ac_measurements_with_abort(
    netlist: &Netlist,
    sweep: &[AcResult],
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_ac_measurements_with_parameters(netlist, sweep, None, abort)
}

/// Evaluate scalar AC table measurements with the resolved row parameters.
pub fn evaluate_ac_table_measurements_with_abort(
    netlist: &Netlist,
    table: &super::frequency_data::FrequencyDataResult<AcResult>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    evaluate_ac_measurements_with_parameters(netlist, &table.points, Some(&table.parameters), abort)
}

fn evaluate_ac_measurements_with_parameters(
    netlist: &Netlist,
    sweep: &[AcResult],
    parameters: Option<&MeasureParameterSeries>,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let statements = measurements_for_analysis(netlist, "AC");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let Some(series) = AcSweepSeries::from_sweep_with_abort(sweep, PhaseUnit::of(netlist), abort)?
    else {
        return Ok(failed_measurements(
            &statements,
            "AC sweep produced no points",
        ));
    };
    let alias_projection = match InterfaceNodeAliasProjection::new_with_abort(
        netlist,
        OutputAnalysisKind::Ac,
        series.axis().len(),
        abort,
    ) {
        Ok(projection) => projection,
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    };
    let mut signals = series.equation_signal_map();
    match alias_projection.augment_with_abort(&mut signals, abort) {
        Ok(()) => {}
        Err(InterfaceNodeAliasProjectionError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(InterfaceNodeAliasProjectionError::Detail(error)) => {
            return Ok(failed_measurements(&statements, &error));
        }
    }
    // Continuous equation measures participate in the accepted-point stream.
    // A later WHEN/FIND-WHEN statement therefore observes the equation's
    // current value as a waveform, not only its final scalar result.
    let equation_traces = match evaluate_equation_measurements_with_observations(
        netlist,
        "AC",
        series.axis(),
        &signals,
        -1.0,
        None,
        None,
        parameters,
        &HashSet::new(),
        abort,
    ) {
        Ok(evaluation) => Ok(evaluation.traces),
        Err(EquationMeasurementEvaluationError::Aborted) => {
            return Err(SimulationError::Aborted);
        }
        Err(EquationMeasurementEvaluationError::Detail(error)) => Err(error),
    };
    let policy = MeasureEvaluationPolicy {
        global_default: netlist.options.measure_default_value,
        equation_default: -1.0,
        use_legacy_tran_trig_targ: false,
        events: None,
        streamed: None,
    };
    let mut results = match &equation_traces {
        Ok(traces) => evaluate_statements_with_equation_traces(
            &statements,
            series.axis(),
            &signals,
            MeasureParameters {
                base: &netlist.params,
                rows: parameters,
                phase_unit: PhaseUnit::of(netlist),
            },
            &[],
            traces,
            policy,
            abort,
        ),
        Err(_) => evaluate_statements(
            &statements,
            series.axis(),
            &signals,
            MeasureParameters {
                base: &netlist.params,
                rows: parameters,
                phase_unit: PhaseUnit::of(netlist),
            },
            policy,
            abort,
        ),
    }?;
    overlay_continuous_equation_results(&statements, &mut results, equation_traces, "AC");
    super::measure_units::annotate_native(netlist, "AC", &mut results, signals.keys(), None);
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(results)
    }
}

/// Evaluate `.MEAS OP` statements on the operating point. LTspice and
/// QSPICE read the operating point as a one-point analysis: a FIND or DERIV
/// with no AT or WHEN reads that point, and a PARAM reads the results before
/// it.
pub fn evaluate_op_measurements_with_abort(
    netlist: &Netlist,
    operating_point: &SimulationResult,
    abort: &dyn AbortSignal,
) -> Result<Vec<MeasureResult>, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let statements = measurements_for_analysis(netlist, "OP");
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let point = [(0.0, operating_point.clone())];
    let Some(series) = DcSweepSeries::from_sweep_with_abort(&point, abort)? else {
        return Ok(failed_measurements(
            &statements,
            "the operating point produced no solution",
        ));
    };
    let at_the_point = statements
        .iter()
        .map(|statement| {
            let mut statement = (*statement).clone();
            if let MeasureType::Find { at, when, .. } | MeasureType::Derivative { at, when, .. } =
                &mut statement.measure_type
                && at.is_none()
                && when.is_none()
            {
                *at = Some(0.0);
            }
            statement
        })
        .collect::<Vec<_>>();
    let statements = at_the_point.iter().collect::<Vec<_>>();
    let mut signals = series.signal_map();
    let differential_signals =
        match materialize_differential_voltage_signals(&statements, 1, &signals) {
            Ok(signals) => signals,
            Err(error) => return Ok(failed_measurements(&statements, &error)),
        };
    for (name, waveform) in &differential_signals {
        insert_case_variants(&mut signals, name, waveform);
    }
    let policy = MeasureEvaluationPolicy {
        global_default: netlist.options.measure_default_value,
        equation_default: 0.0,
        use_legacy_tran_trig_targ: false,
        events: None,
        streamed: None,
    };
    let mut results = evaluate_statements(
        &statements,
        series.axis(),
        &signals,
        (&netlist.params).into(),
        policy,
        abort,
    )?;
    super::measure_units::annotate_native(netlist, "OP", &mut results, signals.keys(), None);
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(results)
    }
}

/// Explicit not-evaluated entries for measurements whose analysis did not
/// run (or is not supported by the caller), so automation fails loudly
/// instead of silently skipping checks.
pub fn unevaluated_measurements(
    netlist: &Netlist,
    analysis: &str,
    reason: &str,
) -> Vec<MeasureResult> {
    measurements_for_analysis(netlist, analysis)
        .iter()
        .map(|m| MeasureResult::failed_for_statement(m, reason))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xyce_netlist(source: &str) -> Netlist {
        Netlist::parse_with_options(
            source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce test netlist parses")
    }

    #[test]
    fn finite_ramp_live_equations_and_print_use_the_same_one_sided_integral() {
        let deck = xyce_netlist(
            "* compound current\n.options rspice_dialect=xyce\nV1 in 0 PWL(0 0 1u 0 1.001u 1 5u 1)\n\
             R1 in 0 1k\nC1 in 0 1n\n.tran 0.1u 5u\n\
             .meas tran charge INTEG I(C1)\n.meas tran qexpr INTEG {2*I(C1)}\n\
             .meas tran qread EQN {qexpr}\n.print tran charge qexpr qread\n.end",
        );
        let result = crate::Engine::default()
            .run_tran(&deck, 5e-6, 1e-7)
            .unwrap();
        let equations = evaluate_tran_equation_measurements(&deck, &result).unwrap();
        let printed = evaluate_tran_output_requests_with_abort(
            &deck,
            &result,
            ResourceLimits::default(),
            &NoAbort,
        )
        .unwrap();
        assert_eq!(equations.len(), 1);
        assert_eq!(printed.len(), 3);
        assert_eq!(printed[1].2, equations[0].values);
        assert_eq!(printed[2].2, equations[0].values);
        assert!((equations[0].values.last().unwrap() - 2e-9).abs() < 1e-14);
        for (&charge, &doubled) in printed[0].2.iter().zip(&printed[1].2) {
            assert!((2.0 * charge - doubled).abs() < 1e-14);
        }
    }

    #[test]
    fn continuous_adapters_preserve_preexisting_cancellation() {
        use crate::abort_signal::CountingAbort;
        let netlist = Netlist::parse("* cancellation\n.MEAS TRAN_CONT a FIND TIME AT=1\n.MEAS DC_CONT b FIND TIME AT=1\n.MEAS AC_CONT c FIND TIME AT=1\n.MEAS NOISE_CONT d FIND TIME AT=1\n.END\n").unwrap();
        let limits = ResourceLimits::default();
        assert!(matches!(
            evaluate_tran_continuous_measurements_with_limits_and_abort(
                &netlist,
                &tran_result(),
                &limits,
                &CountingAbort::new(0)
            ),
            Err(SimulationError::Aborted)
        ));
        assert!(matches!(
            evaluate_dc_continuous_measurements_with_limits_and_abort(
                &netlist,
                &[],
                &limits,
                &CountingAbort::new(0)
            ),
            Err(SimulationError::Aborted)
        ));
        assert!(matches!(
            evaluate_ac_continuous_measurements_with_limits_and_abort(
                &netlist,
                &[],
                &limits,
                &CountingAbort::new(0)
            ),
            Err(SimulationError::Aborted)
        ));
        assert!(matches!(
            evaluate_noise_continuous_measurements_with_limits_and_abort(
                &netlist,
                &[],
                &limits,
                &CountingAbort::new(0)
            ),
            Err(SimulationError::Aborted)
        ));
    }

    #[test]
    fn continuous_expression_preparation_is_bounded_and_cancellable() {
        use crate::abort_signal::CountingAbort;
        let netlist = Netlist::parse(
            "* derived waveform\n.MEAS TRAN_CONT doubled FIND {V(out)*2} AT=5000\n.END\n",
        )
        .unwrap();
        let axis: Vec<_> = (0..10_001).map(|row| row as Value).collect();
        let result = tran_waveform(axis.clone(), axis);
        let mut limits = ResourceLimits::default().with(|limits| limits.max_result_values = 10_000);
        assert!(
            matches!(evaluate_tran_continuous_measurements_with_limits_and_abort(&netlist, &result, &limits, &NoAbort), Err(SimulationError::ResourceLimit(error)) if error.resource == ResourceKind::ResultValues && error.requested == 10_001)
        );
        limits.max_result_values = 10_001;
        let evaluated = evaluate_tran_continuous_measurements_with_limits_and_abort(
            &netlist, &result, &limits, &NoAbort,
        )
        .unwrap();
        assert_eq!(evaluated[0].records[0].value, 10_000.0);

        let signals = transient_signal_map(&result);
        let statements = measurements_for_analysis(&netlist, "TRAN_CONT");
        let abort = CountingAbort::new(8);
        assert!(matches!(
            materialize_measure_expression_signals_with_limits_and_abort(
                &statements,
                &result.time,
                &signals,
                (&netlist.params).into(),
                &limits,
                &abort
            ),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.count(), 9);
        assert_eq!(abort.polls_after_abort(), 0);
    }

    #[test]
    fn continuous_ac_and_noise_projection_limits_precede_series_allocation() {
        use crate::abort_signal::CountingAbort;
        let netlist = Netlist::parse("* sweep projection\n.MEAS AC_CONT a FIND TIME AT=1.5\n.MEAS NOISE_CONT n FIND TIME AT=1.5\n.END\n").unwrap();
        let mut limits = ResourceLimits::default().with(|limits| limits.max_result_values = 13);
        let point = |frequency| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".into()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(1.0, 0.0)],
            currents: Vec::new(),
        };
        let sweep = [point(1.0), point(2.0)];
        assert!(
            matches!(evaluate_ac_continuous_measurements_with_limits_and_abort(&netlist, &sweep, &limits, &NoAbort), Err(SimulationError::ResourceLimit(error)) if error.requested == 14)
        );
        limits.max_result_values = 14;
        assert_eq!(
            evaluate_ac_continuous_measurements_with_limits_and_abort(
                &netlist, &sweep, &limits, &NoAbort
            )
            .unwrap()[0]
                .records[0]
                .value,
            1.5
        );

        let noise = noise_point(
            1.0,
            crate::Complex64::new(1.0, 0.0),
            crate::Complex64::new(0.0, 0.0),
        );
        assert!(matches!(
            evaluate_noise_continuous_measurements_with_limits_and_abort(
                &netlist,
                &[noise.clone(), noise.clone()],
                &limits,
                &NoAbort
            ),
            Err(SimulationError::ResourceLimit(_))
        ));
        let sweep = vec![noise; 10_001];
        let abort = CountingAbort::new(2);
        assert!(matches!(
            NoiseSweepSeries::from_sweep_with_abort(&sweep, PhaseUnit::Degrees, &abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(abort.count(), 3);
        assert_eq!(abort.polls_after_abort(), 0);
    }

    #[test]
    fn unevaluated_scalar_measurement_retains_authored_contract_metadata() {
        let netlist = xyce_netlist(
            "unevaluated measurement contract\n\
             V1 out 0 1\n\
             .tran 1n 2n\n\
             .measure tran sample MAX V(out) GOAL=3 FAILVALUE=5\n\
             .end\n",
        );

        let results = unevaluated_measurements(&netlist, "TRAN", "analysis did not run");

        assert_eq!(results.len(), 1);
        let result = &results[0];
        assert!(!result.passed);
        assert_eq!(result.value, None);
        assert_eq!(result.raw_value, None);
        assert_eq!(result.expected, Some(3.0));
        assert_eq!(result.tolerance, Some(0.03));
        assert_eq!(result.failure_limit, Some(5.0));
        assert!(!result.failure_limit_exceeded);
        assert_eq!(result.error.as_deref(), Some("analysis did not run"));
    }

    #[test]
    fn harmonic_balance_measurement_signal_domain_is_complex() {
        assert_eq!(
            MeasurementSignalDomain::for_analysis(OutputAnalysisKind::Hb),
            Ok(MeasurementSignalDomain::Complex)
        );
    }

    #[test]
    fn standard_scalar_measurement_projections_propagate_typed_abort() {
        let netlist = Netlist::parse(
            "measurement cancellation\n\
             V1 out 0 0\n\
             .TRAN 1 2\n\
             .AC LIN 2 1 2\n\
             .NOISE V(out) V1 LIN 2 1 2\n\
             .MEASURE TRAN mt MAX V(out)\n\
             .MEASURE DC md MAX V(out)\n\
             .MEASURE AC ma MAX VM(out)\n\
             .MEASURE NOISE mn MAX ONOISE\n\
             .END\n",
        )
        .expect("measurement cancellation deck parses");

        let tran_abort = crate::abort_signal::CountingAbort::new(0);
        assert!(matches!(
            evaluate_tran_measurements_with_abort(&netlist, &tran_result(), &tran_abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(tran_abort.count(), 1);

        let dc_abort = crate::abort_signal::CountingAbort::new(0);
        assert!(matches!(
            evaluate_dc_measurements_with_abort(&netlist, &[], &dc_abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(dc_abort.count(), 1);

        let ac_abort = crate::abort_signal::CountingAbort::new(0);
        assert!(matches!(
            evaluate_ac_measurements_with_abort(&netlist, &[], &ac_abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(ac_abort.count(), 1);

        let noise_abort = crate::abort_signal::CountingAbort::new(0);
        assert!(matches!(
            evaluate_noise_measurements_with_abort(&netlist, &[], &noise_abort),
            Err(SimulationError::Aborted)
        ));
        assert_eq!(noise_abort.count(), 1);
    }

    #[test]
    fn transient_equation_projection_polls_abort_at_bounded_row_intervals() {
        let netlist = Netlist::parse(
            "long measurement projection\n\
             V1 out 0 0\n\
             .TRAN 1 4095\n\
             .MEASURE TRAN tracked EQN {V(out)}\n\
             .END\n",
        )
        .expect("long measurement projection deck parses");
        let point_count = 4096;
        let result = tran_waveform(
            (0..point_count).map(|index| index as Value).collect(),
            (0..point_count)
                .map(|index| (index as Value).sin())
                .collect(),
        );
        let abort = crate::abort_signal::CountingAbort::new(20);
        let error = evaluate_tran_measurements_with_abort(&netlist, &result, &abort)
            .expect_err("equation projection must honor cancellation");
        assert!(matches!(error, SimulationError::Aborted));
        assert!(
            abort.count() <= 22,
            "measurement projection polled {} times after its deterministic threshold",
            abort.count()
        );
    }

    fn tran_result() -> TransientResult {
        TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0],
            step_sizes: vec![0.0; 4],
            voltages: vec![vec![0.0, 1.0, 2.0, 3.0]],
            branch_currents: vec![vec![0.0, -1.0, -2.0, -3.0]],
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: vec!["v1".to_string()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        }
    }

    fn tran_waveform(time: Vec<Value>, voltage: Vec<Value>) -> TransientResult {
        assert_eq!(time.len(), voltage.len());
        TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            step_sizes: vec![0.0; time.len()],
            time,
            voltages: vec![voltage],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        }
    }

    #[test]
    fn transient_map_exposes_time_voltage_and_current() {
        let result = tran_result();
        let signals = transient_signal_map(&result);
        assert!(signals.contains_key("TIME"));
        assert!(signals.contains_key("V(out)"));
        assert!(signals.contains_key("v(OUT)"));
        assert!(signals.contains_key("I(v1)"));
        assert_eq!(signals["TIME"], result.time.as_slice());
    }

    #[test]
    fn transient_output_operands_preserve_authored_order_and_expressions() {
        let netlist = Netlist::parse(
            "transient output operands\n\
             V1 out 0 0\n\
             R1 out 0 1k\n\
             .TRAN 1 3\n\
             .PRINT TRAN I ( V1 ) V ( out , 0 ) IR(V1) {V(out)-I(V1)} V(out)\n\
             .END\n",
        )
        .expect("transient output deck parses");
        let projected = evaluate_tran_output_requests(&netlist, &tran_result())
            .expect("transient operands evaluate");
        assert_eq!(
            projected
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            [
                "I ( V1 )",
                "V ( out , 0 )",
                "IR(V1)",
                "{V(out)-I(V1)}",
                "V(out)"
            ]
        );
        assert_eq!(projected[0].kind, OutputColumnKind::Current);
        assert_eq!(projected[1].kind, OutputColumnKind::Voltage);
        assert_eq!(projected[2].kind, OutputColumnKind::Current);
        assert_eq!(projected[3].kind, OutputColumnKind::Scalar);
        assert_eq!(projected[0].values, vec![0.0, -1.0, -2.0, -3.0]);
        assert_eq!(projected[1].values, vec![0.0, 1.0, 2.0, 3.0]);
        assert_eq!(projected[2].values, projected[0].values);
        assert_eq!(projected[3].values, vec![0.0, 2.0, 4.0, 6.0]);
        assert_eq!(projected[4].values, projected[1].values);
    }

    #[test]
    fn complete_voltage_wildcard_expands_in_node_order_and_preserves_explicit_probes() {
        let netlist = xyce_netlist(
            "complete voltage wildcard\n\
             V1 Zed 0 0\n\
             R1 Zed alpha 1k\n\
             R2 alpha Top.Dot 1k\n\
             R3 Top.Dot 0 1k\n\
             X1 alpha CELL\n\
             .SUBCKT CELL in\n\
             R4 in Inner 1k\n\
             R5 Inner 0 1k\n\
             .ENDS CELL\n\
             .TRAN 1 3\n\
             .PRINT TRAN V(alpha) V(*) V(Zed)\n\
             .END\n",
        );
        let mut result = tran_result();
        result.num_nodes = 5;
        result.node_names = vec![
            "Zed".into(),
            "alpha".into(),
            "M1.__dint".into(),
            "Top.Dot".into(),
            "X1.Inner".into(),
        ];
        result.voltages = vec![
            vec![0.0, 1.0, 2.0, 3.0],
            vec![10.0, 11.0, 12.0, 13.0],
            vec![30.0, 31.0, 32.0, 33.0],
            vec![20.0, 21.0, 22.0, 23.0],
            vec![40.0, 41.0, 42.0, 43.0],
        ];

        let projected = evaluate_tran_output_requests(&netlist, &result)
            .expect("V(*) expands to ordinary voltage columns");
        assert_eq!(
            projected
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            [
                "V(alpha)",
                "V(ZED)",
                "V(ALPHA)",
                "V(TOP.DOT)",
                "V(X1:INNER)",
                "V(Zed)"
            ]
        );
        assert!(
            projected
                .iter()
                .all(|column| column.kind == OutputColumnKind::Voltage)
        );
        assert_eq!(projected[0].values, result.voltages[1]);
        assert_eq!(projected[1].values, result.voltages[0]);
        assert_eq!(projected[2].values, result.voltages[1]);
        assert_eq!(projected[3].values, result.voltages[3]);
        assert_eq!(projected[4].values, result.voltages[4]);
        assert_eq!(projected[5].values, result.voltages[0]);
    }

    #[test]
    fn xyce_complete_voltage_wildcard_counts_columns_and_keeps_differential_patterns_closed() {
        let netlist = xyce_netlist(
            "bounded voltage wildcard\n\
             V1 a 0 0\n\
             R1 a b 1k\n\
             R2 b 0 1k\n\
             .TRAN 1 3\n\
             .PRINT TRAN V(*)\n\
             .END\n",
        );
        let mut result = tran_result();
        result.num_nodes = 2;
        result.node_names = vec!["a".into(), "b".into()];
        result.voltages = vec![vec![0.0; 4], vec![1.0; 4]];
        let limits = ResourceLimits::default().with(|limits| limits.max_result_values = 11);
        let error = evaluate_tran_output_requests_with_abort(&netlist, &result, limits, &NoAbort)
            .expect_err("axis plus two expanded columns require twelve values");
        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::ResultValues,
                requested: 12,
                limit: 11,
            })
        ));

        let differential = xyce_netlist(
            "differential voltage wildcard\nV1 a 0 0\n.TRAN 1 3\n.PRINT TRAN V(*,a)\n.END\n",
        );
        let error = evaluate_tran_output_requests(&differential, &result)
            .expect_err("a differential wildcard must remain fail-closed at projection");
        assert!(matches!(
            error,
            OutputProjectionError::Operand {
                analysis: OutputAnalysisKind::Tran,
                operand_index: 0,
                detail,
                ..
            } if detail.contains("unavailable")
        ));

        let ngspice =
            Netlist::parse("ngspice literal star\nV1 a 0 0\n.TRAN 1 3\n.PRINT TRAN V(*)\n.END\n")
                .expect("ngspice literal-star deck parses");
        let error = evaluate_tran_output_requests(&ngspice, &result)
            .expect_err("Xyce V(*) expansion must not leak into ngspice mode");
        assert!(matches!(
            error,
            OutputProjectionError::Operand { detail, .. } if detail.contains("unavailable")
        ));

        let empty_result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: result.time.clone(),
            step_sizes: result.step_sizes.clone(),
            voltages: Vec::new(),
            branch_currents: Vec::new(),
            num_nodes: 0,
            node_names: Vec::new(),
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        assert!(
            evaluate_tran_output_requests(&netlist, &empty_result)
                .expect("Xyce empty wildcard expansion succeeds")
                .is_empty(),
            "an empty Xyce wildcard expansion must omit columns"
        );
    }

    #[test]
    fn dc_print_reads_bjt_lead_currents_from_the_device_report() {
        // Xyce prints IB(Q1) and IC(Q1) in a DC sweep; each point's device
        // report carries them as Q1:ib and Q1:ic.
        let netlist = xyce_netlist(
            "DC lead currents\n\
             V1 c 0 1\n\
             V2 b 0 0.7\n\
             Q1 c b 0 qmod\n\
             .model qmod npn\n\
             .DC V1 0 1 1\n\
             .PRINT DC IB(Q1) IC(Q1)\n\
             .END\n",
        );
        let point = |ib: Value, ic: Value| {
            let mut result = SimulationResult::new(2, 0);
            result.node_names = vec!["0".to_string(), "c".to_string(), "b".to_string()];
            result.node_voltages = vec![0.0, 1.0, 0.7];
            result.push_dc_observable("Q1:ib".to_string(), ib);
            result.push_dc_observable("Q1:ic".to_string(), ic);
            result
        };
        let sweep = vec![(0.0, point(1.0e-6, 1.0e-4)), (1.0, point(2.0e-6, 2.0e-4))];
        let projected = evaluate_dc_output_requests(&netlist, &sweep)
            .expect("DC lead currents resolve from the device report");
        assert_eq!(projected[0].values, vec![1.0e-6, 2.0e-6]);
        assert_eq!(projected[1].values, vec![1.0e-4, 2.0e-4]);
    }

    #[test]
    fn dc_complete_voltage_wildcard_excludes_ground_and_uses_first_row_node_order() {
        let netlist = xyce_netlist(
            "DC voltage wildcard\n\
             V1 Zed 0 0\n\
             R1 Zed alpha 1k\n\
             R2 alpha 0 1k\n\
             .DC V1 0 1 1\n\
             .PRINT DC V(*)\n\
             .END\n",
        );
        let point = |names: Vec<&str>, values: Vec<Value>| {
            let mut result = SimulationResult::new(2, 0);
            result.node_names = names.into_iter().map(str::to_string).collect();
            result.node_voltages = values;
            result
        };
        let sweep = vec![
            (0.0, point(vec!["0", "Zed", "alpha"], vec![0.0, 1.0, 2.0])),
            (1.0, point(vec!["0", "alpha", "Zed"], vec![0.0, 20.0, 10.0])),
        ];
        let projected = evaluate_dc_output_requests(&netlist, &sweep)
            .expect("DC V(*) expands and aligns later rows by name");
        assert_eq!(
            projected
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["V(ZED)", "V(ALPHA)"]
        );
        assert_eq!(projected[0].values, vec![1.0, 10.0]);
        assert_eq!(projected[1].values, vec![2.0, 20.0]);
    }

    #[test]
    fn xyce_voltage_patterns_expand_across_hierarchy_in_node_order() {
        // Xyce 7.10 prints V(X*4?) as V(X1:4A) V(X1:4B) V(X2:4A) V(X2:4B), in
        // its own set order, and V(*B) as the two 4B nodes: `*` spans the
        // subcircuit separator and `?` matches one character.
        let netlist = xyce_netlist(
            "voltage patterns\n\
             V1 1 0 1\n\
             R1 1 0 1k\n\
             X1 1 sub\n\
             X2 1 sub\n\
             .SUBCKT sub a\n\
             R1 a 4a 1k\n\
             R2 4a 4b 1k\n\
             R3 4b 0 1k\n\
             .ENDS\n\
             .DC V1 1 1 1\n\
             .PRINT DC V(1) V(X*4?) V(*B) V(Q*)\n\
             .END\n",
        );
        let mut point = SimulationResult::new(5, 0);
        point.node_names = ["0", "1", "x1.4a", "x1.4b", "x2.4a", "x2.4b"]
            .map(str::to_string)
            .to_vec();
        point.node_voltages = vec![0.0, 1.0, 0.5, 0.25, 0.75, 0.375];
        let projected = evaluate_dc_output_requests(&netlist, &[(1.0, point)])
            .expect("Xyce voltage patterns expand");
        assert_eq!(
            projected
                .iter()
                .map(|column| (column.name.as_str(), column.values[0]))
                .collect::<Vec<_>>(),
            [
                ("V(1)", 1.0),
                ("V(X1:4A)", 0.5),
                ("V(X1:4B)", 0.25),
                ("V(X2:4A)", 0.75),
                ("V(X2:4B)", 0.375),
                ("V(X1:4B)", 0.25),
                ("V(X2:4B)", 0.375),
            ]
        );
    }

    #[test]
    fn dc_bare_names_print_the_swept_device_and_a_global_parameter() {
        // Xyce 7.10 prints `R1` as the sweep value (1, 2) and `G` as 3.
        let netlist = xyce_netlist(
            "DC bare names\n\
             .GLOBAL_PARAM G=3\n\
             V1 1 0 1\n\
             R1 1 2 1\n\
             R2 2 0 1\n\
             .DC R1 1 2 1\n\
             .PRINT DC R1 G V(2)\n\
             .END\n",
        );
        let point = |v2: Value| {
            let mut result = SimulationResult::new(2, 0);
            result.node_names = ["0", "1", "2"].map(str::to_string).to_vec();
            result.node_voltages = vec![0.0, 1.0, v2];
            result
        };
        let sweep = vec![(1.0, point(0.5)), (2.0, point(1.0 / 3.0))];
        let projected = evaluate_dc_output_requests(&netlist, &sweep)
            .expect("bare sweep and parameter names resolve");
        assert_eq!(
            projected
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["R1", "G", "V(2)"]
        );
        assert_eq!(projected[0].values, vec![1.0, 2.0]);
        assert_eq!(projected[1].values, vec![3.0, 3.0]);
    }

    #[test]
    fn dc_bare_swept_parameters_print_their_sweep_values_not_their_defaults() {
        // Xyce 7.10 prints P as 1, 2 (inner) and Q as 7, 7, 8, 8 (outer),
        // not the .PARAM defaults.
        let netlist = xyce_netlist(
            "DC swept parameters\n\
             .PARAM P=5 Q=6\n\
             V1 1 0 1\n\
             R1 1 0 {P+Q}\n\
             .DC P 1 2 1 Q 7 8 1\n\
             .PRINT DC P Q\n\
             .END\n",
        );
        let point = || {
            let mut result = SimulationResult::new(2, 0);
            result.node_names = ["0", "1"].map(str::to_string).to_vec();
            result.node_voltages = vec![0.0, 1.0];
            result
        };
        let sweep = vec![
            (1.0, point()),
            (2.0, point()),
            (1.0, point()),
            (2.0, point()),
        ];
        let projected =
            evaluate_dc_output_requests(&netlist, &sweep).expect("the swept parameters resolve");
        assert_eq!(projected[0].name, "P");
        assert_eq!(projected[0].values, vec![1.0, 2.0, 1.0, 2.0]);
        assert_eq!(projected[1].values, vec![7.0, 7.0, 8.0, 8.0]);
    }

    #[test]
    fn dc_outputs_read_a_swept_parameter_at_each_point_not_its_default() {
        // Xyce 7.10 prints {P*2} as 2, 4 and measures 4 for each: P is 2 at
        // the last point. Reading the .PARAM default gave 10.
        let netlist = xyce_netlist(
            "DC swept parameter measures\n\
             .PARAM P=5\n\
             V1 1 0 1\n\
             R1 1 0 {P}\n\
             .DC P 1 2 1\n\
             .MEAS DC FOUND FIND {P*2} AT=2\n\
             .MEAS DC LARGEST MAX {P*2}\n\
             .MEAS DC LAST PARAM {P*2}\n\
             .PRINT DC P {P*2} V(1)\n\
             .END\n",
        );
        let point = || {
            let mut result = SimulationResult::new(2, 0);
            result.node_names = ["0", "1"].map(str::to_string).to_vec();
            result.node_voltages = vec![0.0, 1.0];
            result
        };
        let sweep = [(1.0, point()), (2.0, point())];
        let projected = evaluate_dc_output_requests(&netlist, &sweep).expect("{P*2} evaluates");
        assert_eq!(projected[0].values, vec![1.0, 2.0]);
        assert_eq!(projected[1].values, vec![2.0, 4.0]);
        // The sweep variable is not a voltage; V(1) still is.
        assert_eq!(projected[0].kind, OutputColumnKind::Scalar);
        assert_eq!(projected[2].kind, OutputColumnKind::Voltage);
        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(
            results
                .iter()
                .map(|result| (result.name.as_str(), result.value))
                .collect::<Vec<_>>(),
            [
                ("FOUND", Some(4.0)),
                ("LARGEST", Some(4.0)),
                ("LAST", Some(4.0))
            ]
        );
    }

    #[test]
    fn extremum_window_ends_follow_the_dialect() {
        // LTspice and QSPICE give 1.5, ngspice-46 and Xyce 7.10 give 1.
        let deck = "window end\n\
                    V1 1 0 1\n\
                    R1 1 0 1\n\
                    .DC V1 1 2 1\n\
                    .MEAS DC LARGEST MAX V(1) FROM=1 TO=1.5\n\
                    .END\n";
        let point = |volts: Value| {
            let mut result = SimulationResult::new(1, 0);
            result.node_names = ["0", "1"].map(str::to_string).to_vec();
            result.node_voltages = vec![0.0, volts];
            result
        };
        let sweep = [(1.0, point(1.0)), (2.0, point(2.0))];
        let largest = |dialect: crate::config::SpiceDialect, declaration: &str| {
            let source = deck.replace(
                ".END",
                &format!(".OPTIONS RSPICE_DIALECT={declaration}\n.END"),
            );
            let netlist = Netlist::parse_with_options(
                &source,
                crate::netlist::NetlistParseOptions {
                    spice_dialect: Some(dialect),
                    ..Default::default()
                },
            )
            .expect("window deck parses");
            let replay = netlist
                .replay_root_source_with_parameter_overrides_and_abort(
                    &source,
                    Default::default(),
                    &[],
                    &crate::NoAbort,
                )
                .unwrap();
            let measured = evaluate_dc_measurements(&netlist, &sweep)[0].value;
            assert_eq!(evaluate_dc_measurements(&replay, &sweep)[0].value, measured);
            measured
        };
        use crate::config::SpiceDialect;
        assert_eq!(largest(SpiceDialect::BestAvailable, "xyce"), Some(1.5));
        assert_eq!(largest(SpiceDialect::Ngspice, "rspice"), Some(1.0));
        assert_eq!(largest(SpiceDialect::Xyce, "rspice"), Some(1.0));
    }

    #[test]
    fn dc_output_operands_include_named_device_observables() {
        let netlist = Netlist::parse(
            "DC output operands\n\
             V1 out 0 0\n\
             R1 out 0 1k\n\
             .DC V1 0 1 1\n\
             .PRINT DC R1:R I(V1) {V(out)/I(V1)}\n\
             .END\n",
        )
        .expect("DC output deck parses");
        let point = |voltage: Value, current: Value, resistance: Value| {
            let mut result = SimulationResult::new(1, 1);
            result.node_names = vec!["0".to_string(), "out".to_string()];
            result.node_voltages = vec![0.0, voltage];
            result.branch_names = vec!["V1".to_string()];
            result.branch_currents = vec![current];
            result.push_dc_observable("R1:R".to_string(), resistance);
            result
        };
        let sweep = vec![
            (0.0, point(0.0, -1.0, 1_000.0)),
            (1.0, point(1.0, -2.0, 2_000.0)),
        ];
        let projected =
            evaluate_dc_output_requests(&netlist, &sweep).expect("DC operands evaluate");
        assert_eq!(projected[0].values, vec![1_000.0, 2_000.0]);
        assert_eq!(projected[1].values, vec![-1.0, -2.0]);
        assert_eq!(projected[2].values, vec![0.0, -0.5]);
    }

    #[test]
    fn ordered_output_projection_enforces_abort_and_result_limits() {
        let netlist = Netlist::parse(
            "bounded output projection\n\
             V1 out 0 0\n\
             .TRAN 1 3\n\
             .PRINT TRAN V(out) {V(out)*2}\n\
             .END\n",
        )
        .expect("bounded output deck parses");
        let limits = ResourceLimits::default().with(|limits| limits.max_result_values = 11);
        let error =
            evaluate_tran_output_requests_with_abort(&netlist, &tran_result(), limits, &NoAbort)
                .expect_err("axis plus two columns require twelve values");
        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::ResultValues,
                requested: 12,
                limit: 11,
            })
        ));

        let error = evaluate_tran_output_requests_with_abort(
            &netlist,
            &tran_result(),
            ResourceLimits::default(),
            &crate::abort_signal::ImmediateAbort,
        )
        .expect_err("pre-aborted projection must stop");
        assert!(matches!(error, SimulationError::Aborted));

        let counting_abort = crate::abort_signal::CountingAbort::new(3);
        let error = evaluate_tran_output_requests_with_abort(
            &netlist,
            &tran_result(),
            ResourceLimits::default(),
            &counting_abort,
        )
        .expect_err("interface-alias setup must poll cancellation");
        assert!(matches!(error, SimulationError::Aborted));
        assert!(counting_abort.count() >= 4);

        let mut misaligned = netlist.clone();
        misaligned.output_requests[0]
            .operands
            .push("V(out)".to_string());
        let error = evaluate_tran_output_requests(&misaligned, &tran_result())
            .expect_err("public AST edits cannot desynchronize typed output metadata");
        assert!(matches!(
            error,
            OutputProjectionError::Operand { detail, .. }
                if detail.contains("does not match typed operand count")
        ));
    }

    #[test]
    fn dc_output_projection_bounds_and_cancels_series_materialization() {
        let netlist = Netlist::parse(
            "bounded DC projection\n\
             V1 out 0 0\n\
             R1 out 0 1k\n\
             .DC V1 0 3 1\n\
             .PRINT DC V(out)\n\
             .END\n",
        )
        .expect("bounded DC deck parses");
        let point = |value: Value| {
            let mut result = SimulationResult::new(2, 1);
            result.node_names = vec!["0".into(), "out".into(), "extra".into()];
            result.node_voltages = vec![0.0, value, value * 2.0];
            result.branch_names = vec!["V1".into()];
            result.branch_currents = vec![-value];
            result
        };
        let sweep = (0..4)
            .map(|value| (Value::from(value), point(Value::from(value))))
            .collect::<Vec<_>>();

        let limits = ResourceLimits::default().with(|limits| limits.max_result_values = 8);
        let error = evaluate_dc_output_requests_with_abort(&netlist, &sweep, limits, &NoAbort)
            .expect_err("intermediate DC projection storage must share the result-value budget");
        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::ResultValues,
                requested: 12,
                limit: 8,
            })
        ));

        let counting_abort = crate::abort_signal::CountingAbort::new(4);
        let error = evaluate_dc_output_requests_with_abort(
            &netlist,
            &sweep,
            ResourceLimits::default(),
            &counting_abort,
        )
        .expect_err("DC series materialization must poll cancellation");
        assert!(matches!(error, SimulationError::Aborted));
        assert!(counting_abort.count() >= 5);
    }

    #[test]
    fn an_output_expression_reads_each_argument_once_per_call() {
        // `TWICE` reads its formal twice, so writing twenty-four nested calls
        // out doubles the expression twenty-four times, past the expansion
        // budget. Called by reference, each call reads its argument once.
        let nested = (0..24).fold("V(out)".to_owned(), |inner, _| format!("TWICE({inner})"));
        let netlist = Netlist::parse(&format!(
            "nested output calls\n\
             V1 out 0 0\n\
             R1 out 0 1k\n\
             .FUNC TWICE(X) {{X+X}}\n\
             .DC V1 0 1 1\n\
             .PRINT DC {{{nested}}}\n\
             .END\n"
        ))
        .expect("nested calls validate without being written out");
        let point = |value: Value| {
            let mut result = SimulationResult::new(2, 1);
            result.node_names = vec!["0".into(), "out".into()];
            result.node_voltages = vec![0.0, value];
            result.branch_names = vec!["V1".into()];
            result.branch_currents = vec![-value];
            result
        };
        let sweep = vec![(0.0, point(0.0)), (1.5, point(1.5))];
        let columns = evaluate_dc_output_requests_with_abort(
            &netlist,
            &sweep,
            ResourceLimits::default(),
            &NoAbort,
        )
        .expect("the nested column evaluates");
        let (_, _, values) = columns.last().expect("the nested column is printed");
        assert_eq!(values, &[0.0, 1.5 * 2.0_f64.powi(24)]);
    }

    #[test]
    fn dc_probes_and_expressions_keep_differential_voltages_across_a_sweep() {
        for (drive, lo, hi, common, expected) in [
            ("V2", 0., 1e18, 0., [1., 1., 1.]),
            ("V1", -2., 2., 1e18, [-2., 0., 2.]),
        ] {
            let step = (hi - lo) / 2.;
            let netlist = Netlist::parse(&format!(
                "floating DC\nV1 c d 1\nV2 d 0 {common}\nR1 c d 1\n.DC {drive} {lo} {hi} {step}\n\
                 .PRINT DC V(c,d) {{V(d,c)}} {{V(c)-V(d)}} I(V1)\n\
                 .MEAS DC lowest MIN V(c,d)\n.MEAS DC highest MAX {{V(c)-V(d)}}\n.end\n"
            ))
            .unwrap();
            let sweep = crate::Engine::default()
                .run_dc_sweep(&netlist, drive, lo, hi, step)
                .unwrap();
            let columns = evaluate_dc_output_requests(&netlist, &sweep).unwrap();
            let opposite = expected.map(|v| -v);
            for (column, values) in columns.iter().zip([expected, opposite, expected, opposite]) {
                assert_eq!(column.values, values, "{}", column.name);
            }
            assert_eq!(columns.len(), 4);
            let measured = evaluate_dc_measurements(&netlist, &sweep);
            assert_eq!(measured[0].value, Some(expected[0]));
            assert_eq!(measured[1].value, Some(expected[2]));
        }
    }

    #[test]
    fn dc_output_projection_resolves_each_row_by_canonical_name() {
        let netlist = Netlist::parse(
            "name-aligned DC output\n\
             V1 a 0 0\n\
             R1 a b 1k\n\
             R2 b 0 1k\n\
             .DC V1 0 1 1\n\
             .PRINT DC V(a) V(b)\n\
             .END\n",
        )
        .expect("name-aligned output deck parses");
        let mut first = SimulationResult::new(2, 0);
        first.node_names = vec!["0".into(), "a".into(), "b".into()];
        first.node_voltages = vec![0.0, 1.0, 2.0];
        let mut second = SimulationResult::new(2, 0);
        second.node_names = vec!["0".into(), "b".into(), "a".into()];
        second.node_voltages = vec![0.0, 20.0, 10.0];
        let projected =
            evaluate_dc_output_requests(&netlist, &[(0.0, first.clone()), (1.0, second)])
                .expect("reordered rows project by name");
        assert_eq!(projected[0].values, vec![1.0, 10.0]);
        assert_eq!(projected[1].values, vec![2.0, 20.0]);

        let mut missing = first;
        missing.node_names = vec!["0".into(), "b".into()];
        missing.node_voltages = vec![0.0, 20.0];
        let error = evaluate_dc_output_requests(&netlist, &[(0.0, missing)])
            .expect_err("missing requested node must fail closed");
        assert!(matches!(
            error,
            OutputProjectionError::Operand {
                analysis: OutputAnalysisKind::Dc,
                operand_index: 0,
                ..
            }
        ));
    }

    #[test]
    fn transient_remeasurement_uses_the_serialized_point_stream() {
        let netlist = Netlist::parse(
            "serialized transient measurement\n\
             .MEASURE TRAN ERR1MV1.5 ERR1 V(1) V(2) MINVAL=1.5\n\
             .END\n",
        )
        .expect("remeasure deck parses");
        let time = (0..=10)
            .map(|index| index as Value * 0.1)
            .collect::<Vec<_>>();
        let first = time.iter().map(|time| 5.0 * time).collect::<Vec<_>>();
        let second = time.iter().map(|time| 3.75 * time).collect::<Vec<_>>();
        let authored_time = vec![99.0; time.len()];
        let signals = HashMap::from([
            ("TIME".to_string(), authored_time.as_slice()),
            ("V(1)".to_string(), first.as_slice()),
            ("V(2)".to_string(), second.as_slice()),
        ]);

        let results = evaluate_tran_remeasurements(&netlist, &time, &signals);
        assert_eq!(results.len(), 1);
        assert!(results[0].passed, "{:?}", results[0].error);
        let value = results[0].value.expect("serialized ERR1 result");
        assert!(
            (value - 2.312_406e-1).abs() <= 5.0e-8,
            "serialized ERR1 mismatch: {:.12e}",
            value
        );

        let bare_signals = HashMap::from([
            ("1".to_string(), first.as_slice()),
            ("2".to_string(), second.as_slice()),
        ]);
        let bare_results = evaluate_tran_remeasurements(&netlist, &time, &bare_signals);
        assert!(bare_results[0].passed, "{:?}", bare_results[0].error);
        assert_eq!(bare_results[0].value, results[0].value);
    }

    #[test]
    fn transient_remeasurement_rejects_conflicting_voltage_spellings() {
        let netlist = Netlist::parse(
            "conflicting serialized columns\n\
             .MEASURE TRAN VMAX MAX V(out)\n\
             .END\n",
        )
        .expect("remeasure deck parses");
        let time = [0.0, 1.0];
        let bare = [1.0, 2.0];
        let wrapped = [3.0, 4.0];
        let signals = HashMap::from([
            ("out".to_string(), bare.as_slice()),
            ("V(out)".to_string(), wrapped.as_slice()),
        ]);

        let results = evaluate_tran_remeasurements(&netlist, &time, &signals);
        assert_eq!(results.len(), 1);
        assert!(!results[0].passed);
        assert!(
            results[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("conflicts")),
            "{:?}",
            results[0].error
        );
    }

    #[test]
    fn transient_map_keeps_numeric_node_names_authoritative_over_solver_ordinals() {
        let mut result = tran_result();
        result.voltages = vec![
            vec![1.0, 1.1, 1.2, 1.3],
            vec![3.0, 3.1, 3.2, 3.3],
            vec![4.0, 4.1, 4.2, 4.3],
        ];
        result.node_names = vec!["1".to_string(), "3".to_string(), "4".to_string()];
        result.num_nodes = 3;

        let signals = transient_signal_map(&result);
        assert_eq!(signals["V(1)"], result.voltages[0].as_slice());
        assert_eq!(signals["V(3)"], result.voltages[1].as_slice());
        assert_eq!(signals["V(4)"], result.voltages[2].as_slice());
        assert!(
            !signals.contains_key("V(2)"),
            "solver position two is not an authored node alias"
        );
    }

    #[test]
    fn transient_map_uses_ordinals_only_for_missing_collision_free_metadata() {
        let mut missing = tran_result();
        missing.node_names.clear();
        let signals = transient_signal_map(&missing);
        assert_eq!(signals["V(1)"], missing.voltages[0].as_slice());

        let mut partial = tran_result();
        partial.voltages = vec![vec![9.0; 4], vec![1.0; 4]];
        partial.node_names = vec![String::new(), "1".to_string()];
        partial.num_nodes = 2;
        let signals = transient_signal_map(&partial);
        assert_eq!(
            signals["V(1)"],
            partial.voltages[1].as_slice(),
            "a missing-name fallback must not shadow authoritative numeric node 1"
        );
    }

    #[test]
    fn transient_measurements_keep_sparse_numeric_nodes_distinct() {
        let netlist = Netlist::parse(
            "* sparse numeric transient measurement names\n\
             V1 1 0 0\n\
             V3 3 0 0\n\
             V4 4 0 0\n\
             .tran 1 3\n\
             .measure tran crossing WHEN V(3)=V(4)\n\
             .measure tran difference MAX {V(3)-V(4)}\n\
             .end\n",
        )
        .expect("sparse numeric measurements parse");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0],
            step_sizes: vec![0.0; 4],
            voltages: vec![
                vec![0.0; 4],
                vec![0.0, 0.25, 0.5, 0.75],
                vec![1.0, 0.75, 0.5, 0.25],
            ],
            branch_currents: Vec::new(),
            num_nodes: 3,
            node_names: vec!["1".to_string(), "3".to_string(), "4".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 2);
        assert!(measurements.iter().all(|measurement| measurement.passed));
        assert_eq!(measurements[0].value, Some(2.0));
        assert_eq!(measurements[1].value, Some(0.5));
    }

    #[test]
    fn transient_measurements_resolve_direct_expression_and_nested_interface_aliases() {
        let netlist = Netlist::parse(
            "BUG 1962 interface measurements\n\
             V1 1 0 0\n\
             X1 1 2 CELL1\n\
             X2 1 4 CELL2\n\
             X3 1 5 OUTER\n\
             .SUBCKT CELL1 A C\n\
             R1 A B 1\n\
             R2 B C 1\n\
             .ENDS\n\
             .SUBCKT CELL2 D F\n\
             R1 D E 1\n\
             R2 E F 1\n\
             .ENDS\n\
             .SUBCKT OUTER G J\n\
             R1 G H 1\n\
             X1 H I CELL1\n\
             R2 I J 1\n\
             .ENDS\n\
             .TRAN 1 1\n\
             .MEASURE TRAN maxExp MAX {V(X1:a)*V(X1:c)}\n\
             .MEASURE TRAN maxNonExp MAX V(X2:d)\n\
             .MEASURE TRAN maxRecursive MAX {V(X3:X1.a)}\n\
             .MEASURE TRAN liveAlias EQN {V(X3.X1:a)+1}\n\
             .MEASURE TRAN_CONT aliasCrossing WHEN V(X3:X1.a)=0.4\n\
             .END\n",
        )
        .expect("hierarchical measurement deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0],
            step_sizes: vec![0.0; 2],
            voltages: vec![vec![0.0, 1.0], vec![0.0, 1.0 / 3.0], vec![0.0, 0.8]],
            branch_currents: Vec::new(),
            num_nodes: 3,
            node_names: vec!["1".to_string(), "2".to_string(), "X3.H".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 4);
        assert!(
            measurements.iter().all(|measurement| measurement.passed),
            "{measurements:?}"
        );
        assert_eq!(measurements[0].value, Some(1.0 / 3.0));
        assert_eq!(measurements[1].value, Some(1.0));
        assert_eq!(measurements[2].value, Some(0.8));
        assert_eq!(measurements[3].value, Some(1.8));

        let continuous = evaluate_tran_continuous_measurements(&netlist, &result);
        assert_eq!(continuous.len(), 1);
        assert_eq!(continuous[0].failure, None);
        assert_eq!(continuous[0].records[0].event_axis, Some(0.5));
    }

    #[test]
    fn live_legacy_frac_max_revises_results_and_global_window_gates_histories() {
        let frac_netlist = Netlist::parse(
            "live frac max\n\
             V1 1 0 0\n\
             .tran 1 4\n\
             .measure tran dynamic TRIG V(1) FRAC_MAX=0.5 TARG V(1) FRAC_MAX=0.75\n\
             .measure tran echoed EQN {dynamic}\n\
             .end\n",
        )
        .expect("FRAC_MAX deck parses");
        let frac_result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0, 4.0],
            step_sizes: vec![0.0; 5],
            voltages: vec![vec![0.0, 1.0, 2.0, 1.0, 0.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["1".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let results = evaluate_tran_measurements(&frac_netlist, &frac_result);
        assert_eq!(results[0].value, Some(0.5));
        assert_eq!(results[1].value, Some(0.5));

        let window_netlist = Netlist::parse(
            "legacy global delay window\n\
             V1 1 0 0\n\
             V2 2 0 0\n\
             .options measure use_lttm=1\n\
             .tran 1 5\n\
             .measure tran windowed TRIG V(1)=0 RISE=1 FROM=2 TARG V(2)=0 RISE=1 TO=5\n\
             .measure tran echoed EQN {windowed}\n\
             .end\n",
        )
        .expect("legacy global window deck parses");
        let window_result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            step_sizes: vec![0.0; 6],
            voltages: vec![
                vec![-1.0, 1.0, 1.0, -1.0, 1.0, 1.0],
                vec![-1.0, -1.0, -1.0, 1.0, -1.0, 1.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["1".to_string(), "2".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let results = evaluate_tran_measurements(&window_netlist, &window_result);
        assert_eq!(results[0].value, Some(0.0));
        assert_eq!(results[1].value, Some(0.0));
    }

    #[test]
    fn live_err_distinguishes_inactive_windows_from_ieee_aggregates() {
        let netlist = Netlist::parse(
            "live ERR IEEE results\n\
             V1 measured 0 0\n\
             V2 zero 0 0\n\
             V3 one 0 0\n\
             .tran 1 1\n\
             .measure tran filtered ERR V(measured) V(zero) MINVAL=0 YMIN=1 YMAX=2\n\
             .measure tran filtered_live EQN filtered\n\
             .measure tran inactive ERR V(measured) V(zero) FROM=3 TO=4 MINVAL=0 YMIN=0 YMAX=1\n\
             .measure tran inactive_live EQN inactive\n\
             .measure tran zero_zero ERR V(measured) V(zero) MINVAL=0 YMIN=0 YMAX=1\n\
             .measure tran zero_zero_live EQN zero_zero\n\
             .measure tran nonzero_zero ERR V(measured) V(one) MINVAL=0 YMIN=0 YMAX=1\n\
             .measure tran nonzero_zero_live EQN nonzero_zero\n\
             .end\n",
        )
        .expect("live ERR IEEE deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0],
            step_sizes: vec![0.0; 2],
            voltages: vec![vec![0.0; 2], vec![0.0; 2], vec![1.0; 2]],
            branch_currents: Vec::new(),
            num_nodes: 3,
            node_names: vec![
                "measured".to_string(),
                "zero".to_string(),
                "one".to_string(),
            ],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };
        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("live ERR IEEE traces evaluate");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named live ERR trace")
        };
        assert!(trace("filtered").initialized);
        assert!(trace("filtered").values.iter().all(|value| value.is_nan()));
        assert!(!trace("inactive").initialized);
        assert!(trace("zero_zero").initialized);
        assert!(trace("zero_zero").values.iter().all(|value| value.is_nan()));
        assert!(trace("nonzero_zero").initialized);
        assert_eq!(trace("nonzero_zero").values, vec![Value::INFINITY; 2]);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        let terminal = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named terminal ERR result")
        };
        assert!(terminal("filtered").value.is_some_and(Value::is_nan));
        assert!(!terminal("inactive").passed && terminal("inactive").value.is_none());
        assert!(terminal("zero_zero").value.is_some_and(Value::is_nan));
        assert_eq!(terminal("nonzero_zero").value, Some(Value::INFINITY));
    }

    #[test]
    fn ground_wired_interface_aliases_support_real_voltage_operands() {
        let netlist = Netlist::parse(
            "ground interface aliases\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .TRAN 1 1\n\
             .MEASURE TRAN literalGround MAX V(0)\n\
             .MEASURE TRAN direct MAX V(X1:B)\n\
             .MEASURE TRAN expression MAX {V(X1:B)+1}\n\
             .MEASURE TRAN differential MAX V(X1:A,X1:B)\n\
             .END\n",
        )
        .expect("ground alias deck parses");
        let mut result = tran_result();
        result.time = vec![0.0, 1.0];
        result.step_sizes = vec![0.0; 2];
        result.voltages = vec![vec![0.0, 2.0]];
        result.node_names = vec!["1".to_string()];
        result.num_nodes = 1;
        result.branch_currents.clear();
        result.branch_names.clear();

        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(
            measurements
                .iter()
                .map(|measurement| measurement.value)
                .collect::<Vec<_>>(),
            vec![Some(0.0), Some(0.0), Some(1.0), Some(2.0)]
        );
        assert!(
            measurements.iter().all(|measurement| measurement.passed),
            "{measurements:?}"
        );
    }

    #[test]
    fn physical_node_wins_interface_alias_collision() {
        let netlist = Netlist::parse(
            "physical node precedence\n\
             VREAL X1.A 0 0\n\
             X1 1 0 CELL\n\
             X2 X1.A 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .TRAN 1 1\n\
             .MEASURE TRAN directCollision MAX V(X1:A)\n\
             .MEASURE TRAN targetCollision MAX V(X2:A)\n\
             .END\n",
        )
        .expect("collision deck parses");
        let mut result = tran_result();
        result.time = vec![0.0, 1.0];
        result.step_sizes = vec![0.0; 2];
        result.voltages = vec![vec![0.0, 1.0], vec![0.0, 9.0]];
        result.node_names = vec!["1".to_string(), "X1.A".to_string()];
        result.num_nodes = 2;
        result.branch_currents.clear();
        result.branch_names.clear();

        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 2);
        assert_eq!(measurements[0].value, Some(9.0));
        assert_eq!(measurements[1].value, Some(9.0));
        assert!(
            measurements.iter().all(|measurement| measurement.passed),
            "{measurements:?}"
        );
    }

    #[test]
    fn canonical_signal_index_keeps_separators_and_reports_case_ambiguity() {
        let first = [1.0, 2.0];
        let second = [3.0, 4.0];
        // Two columns whose names differ in separator: a request keeping one
        // separator reads that column, whatever its case.
        let signals = HashMap::from([
            ("V(X1.A)".to_string(), first.as_slice()),
            ("v(x1:a)".to_string(), second.as_slice()),
        ]);
        let index = CanonicalMeasureSignalIndex::new(&signals);
        assert_eq!(index.get("V(X1:A)"), Ok(Some(second.as_slice())));
        assert_eq!(index.get("v(x1.a)"), Ok(Some(first.as_slice())));

        // Two that differ only in case leave a third spelling ambiguous.
        let signals = HashMap::from([
            ("V(X1.A)".to_string(), first.as_slice()),
            ("V(x1.a)".to_string(), second.as_slice()),
        ]);
        let error = CanonicalMeasureSignalIndex::new(&signals)
            .get("V(X1.a)")
            .expect_err("distinct canonical columns are ambiguous");

        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("V(X1.A)"), "{error}");
        assert!(error.contains("V(x1.a)"), "{error}");
    }

    #[test]
    fn interface_projection_is_requested_and_analysis_scoped() {
        let netlist = Netlist::parse(
            "scoped interface projection\n\
             X1 1 0 CELL\n\
             X2 2 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .TRAN 1 1\n\
             .AC LIN 2 1 2\n\
             .MEASURE TRAN used MAX V(X1:A)\n\
             .MEASURE AC other MAX V(X2:A)\n\
             .END\n",
        )
        .expect("multi-analysis projection deck parses");
        let first = [1.0, 2.0];
        let second = [3.0, 4.0];
        let mut signals = HashMap::from([
            ("V(1)".to_string(), first.as_slice()),
            ("1".to_string(), first.as_slice()),
            ("V(2)".to_string(), second.as_slice()),
            ("2".to_string(), second.as_slice()),
        ]);
        let projection =
            InterfaceNodeAliasProjection::new(&netlist, OutputAnalysisKind::Tran, first.len())
                .expect("TRAN projection builds");

        projection
            .augment(&mut signals)
            .expect("selected TRAN alias projects");

        assert_eq!(signals["V(X1:A)"], first);
        assert!(!signals.contains_key("V(X1:B)"));
        assert!(!signals.contains_key("V(X2:A)"));
    }

    #[test]
    fn transient_measurement_alias_collection_fails_recursive_hierarchy_without_recursing() {
        let netlist = Netlist::parse(
            "recursive measurement aliases\n\
             X1 1 0 LOOP\n\
             .SUBCKT LOOP A B\n\
             XSELF A B LOOP\n\
             .ENDS\n\
             .TRAN 1 1\n\
             .MEASURE TRAN maximum MAX V(X1:XSELF:A)\n\
             .END\n",
        )
        .expect("syntactic parser retains recursive hierarchy");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0],
            step_sizes: vec![0.0; 2],
            voltages: vec![vec![0.0, 1.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["1".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let measurements = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(measurements.len(), 1);
        assert!(!measurements[0].passed);
        assert!(
            measurements[0]
                .error
                .as_deref()
                .is_some_and(|error| error.contains("Recursive subcircuit instantiation")),
            "{measurements:?}"
        );
    }

    #[test]
    fn dc_interface_aliases_reach_direct_expression_equation_and_continuous_paths() {
        let netlist = Netlist::parse(
            "DC interface measurement paths\n\
             V1 1 0 0\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .DC V1 0 1 1\n\
             .MEASURE DC direct MAX V(X1:A)\n\
             .MEASURE DC expression MAX {V(X1:A)*2}\n\
             .MEASURE DC equation EQN {V(X1:A)+1}\n\
             .MEASURE DC ground MAX V(0)\n\
             .MEASURE DC_CONT crossing WHEN V(X1:A)=1.5\n\
             .END\n",
        )
        .expect("DC interface deck parses");
        let sweep = [1.0, 2.0]
            .into_iter()
            .enumerate()
            .map(|(axis, voltage)| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, voltage];
                point.node_names = vec!["0".to_string(), "1".to_string()];
                (axis as Value, point)
            })
            .collect::<Vec<_>>();

        let scalar = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(
            scalar.iter().map(|result| result.value).collect::<Vec<_>>(),
            vec![Some(2.0), Some(4.0), Some(3.0), Some(0.0)]
        );
        assert!(scalar.iter().all(|result| result.passed), "{scalar:?}");

        let continuous = evaluate_dc_continuous_measurements(&netlist, &sweep);
        assert_eq!(continuous.len(), 1);
        assert_eq!(continuous[0].failure, None);
        assert_eq!(continuous[0].records[0].event_axis, Some(0.5));
    }

    #[test]
    fn transient_equation_scalar_results_match_final_trace_values() {
        let netlist = Netlist::parse(
            "* continuous transient equations\n\
             V1 out 0 0\n\
             .tran 1 3\n\
             .meas tran bounded EQN {V(out)+1} FROM=1 TO=2\n\
             .meas tran invalid EQN {V(out)} FROM=4 TO=5 DEFAULT_VAL=-9\n\
             .end\n",
        )
        .expect("transient equations parse");

        let results = evaluate_tran_measurements(&netlist, &tran_result());
        assert_eq!(results[0].value, Some(3.0));
        assert!(results[0].passed);
        assert_eq!(results[1].value, None);
        assert!(!results[1].passed);
    }

    #[test]
    fn transient_equations_observe_live_scalar_measures_in_declaration_order() {
        let netlist = Netlist::parse(
            "* declaration-ordered live scalar visibility\n\
             V1 out 0 0\n\
             .tran 0.5 1\n\
             .measure tran before EQN peak\n\
             .measure tran peak MAX V(out) DEFAULT_VAL=-7\n\
             .measure tran after EQN peak\n\
             .end\n",
        )
        .expect("ordered live-measure deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 0.5, 1.0],
            step_sizes: vec![0.0; 3],
            voltages: vec![vec![0.0, 2.0, 1.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["out".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("equation traces evaluate");
        assert_eq!(traces.len(), 2, "public API returns equation traces only");
        assert_eq!(traces[0].name, "BEFORE");
        assert_eq!(traces[0].values, vec![-7.0, 0.0, 2.0]);
        assert_eq!(traces[1].name, "AFTER");
        assert_eq!(traces[1].values, vec![0.0, 2.0, 2.0]);

        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(
            results
                .iter()
                .map(|result| result.value)
                .collect::<Vec<_>>(),
            vec![Some(2.0), Some(2.0), Some(2.0)]
        );
        assert!(results.iter().all(|result| result.passed), "{results:?}");
    }

    #[test]
    fn transient_point_measures_consume_prior_equation_traces() {
        let netlist = Netlist::parse(
            "* transient equation consumers\n\
             V1 out 0 0\n\
             .tran 1 3\n\
             .measure tran before_crossing WHEN shifted=1.5\n\
             .measure tran before_sample FIND V(out) WHEN shifted=1.5\n\
             .measure tran shifted EQN V(out)\n\
             .measure tran after_crossing WHEN shifted=1.5\n\
             .measure tran after_sample FIND V(out) WHEN shifted=1.5\n\
             .end\n",
        )
        .expect("transient equation-consumer deck parses");

        let results = evaluate_tran_measurements(&netlist, &tran_result());
        assert_eq!(
            results
                .iter()
                .map(|result| result.value)
                .collect::<Vec<_>>(),
            vec![Some(2.5), Some(2.5), Some(3.0), Some(1.5), Some(1.5)]
        );
        assert!(results.iter().all(|result| result.passed), "{results:?}");
    }

    #[test]
    fn delay_occurrences_are_counted_after_effective_td() {
        let netlist = Netlist::parse(
            "* delay TD occurrence ordering\n\
             V1 out 0 0\n\
             .tran 1 5\n\
             .measure tran trig_delay TRIG V(out)=0.5 TD=1.5 RISE=1 TARG AT=4\n\
             .measure tran targ_delay TRIG AT=0 TARG V(out)=0.5 TD=1.5 RISE=1\n\
             .end\n",
        )
        .expect("delay TD deck parses");
        let result = tran_waveform(
            vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            vec![0.0, 1.0, 0.0, 1.0, 0.0, 0.0],
        );

        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(results[0].value, Some(1.5));
        assert_eq!(results[1].value, Some(2.5));
        assert!(results.iter().all(|result| result.passed), "{results:?}");
    }

    #[test]
    fn delay_at_live_reach_matches_directional_minval_contract() {
        let netlist = Netlist::parse(
            "* delay AT accepted-point reach\n\
             V1 out 0 0\n\
             .tran 1 1\n\
             .measure tran endpoint TRIG AT=0 TARG AT=1 DEFAULT_VAL=-7\n\
             .measure tran endpoint_live EQN endpoint\n\
             .measure tran interior TRIG AT=0 TARG AT=0.5 DEFAULT_VAL=-7\n\
             .measure tran interior_live EQN interior\n\
             .end\n",
        )
        .expect("delay AT reach deck parses");
        let result = tran_waveform(vec![0.0, 1.0], vec![0.0, 0.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("delay AT live traces evaluate");
        assert_eq!(traces[0].values, vec![-7.0, -7.0]);
        assert_eq!(traces[1].values, vec![-7.0, 0.5]);
        let results = evaluate_tran_measurements(&netlist, &result);
        assert!(!results[0].passed, "exact final endpoint is not overshot");
        assert_eq!(results[2].value, Some(0.5));
    }

    #[test]
    fn find_at_first_sample_publishes_before_derivative() {
        let netlist = Netlist::parse(
            "* first-sample point publication\n\
             V1 out 0 0\n\
             .tran 1 1\n\
             .measure tran found FIND V(out) AT=0 DEFAULT_VAL=-7\n\
             .measure tran found_live EQN found\n\
             .measure tran slope DERIV V(out) AT=0 DEFAULT_VAL=-9\n\
             .measure tran slope_live EQN slope\n\
             .end\n",
        )
        .expect("first-sample point deck parses");
        let result = tran_waveform(vec![0.0, 1.0], vec![2.0, 5.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("first-sample equation traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        assert_eq!(trace("found_live"), &vec![2.0, 2.0]);
        assert_eq!(trace("slope_live"), &vec![-9.0, 3.0]);

        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(results[0].value, Some(2.0));
        assert_eq!(results[2].value, Some(3.0));
    }

    #[test]
    fn point_measurements_resolve_coordinates_across_time_scales_and_adapters() {
        use crate::config::SpiceDialect;
        for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
            for unit in ["f", "p", "n", "m", ""] {
                let scale = match unit {
                    "f" => 1e-15,
                    "p" => 1e-12,
                    "n" => 1e-9,
                    "m" => 1e-3,
                    _ => 1.0,
                };
                let netlist = Netlist::parse_with_options(
                    &format!(
                        "* linear ramp\nV1 out 0 0\n.tran 1{unit} 10{unit}\n\
                    .meas tran early FIND V(out) AT=0.5{unit} DEFAULT_VAL=-7\n\
                    .meas tran live EQN early\n\
                    .meas tran mid FIND V(out) AT=5{unit}\n\
                    .meas tran tail FIND V(out) AT=10{unit}\n\
                    .meas tran past FIND V(out) AT=10.25{unit}\n\
                    .meas tran_cont mid_cont FIND V(out) AT=5{unit}\n\
                    .meas tran_cont slope DERIV V(out) AT=5{unit}\n.end\n"
                    ),
                    crate::netlist::NetlistParseOptions {
                        spice_dialect: Some(dialect),
                        ..Default::default()
                    },
                )
                .unwrap();
                let result = tran_waveform(
                    vec![0., 4.5 * scale, 9.5 * scale, 10. * scale],
                    vec![0., 0.45, 0.95, 1.],
                );
                let scalar = evaluate_tran_measurements(&netlist, &result);
                for (m, expected) in scalar.iter().zip([0.05, 0.05, 0.5, 1.]) {
                    assert!((m.value.unwrap() - expected).abs() < 1e-12, "{m:?}");
                }
                assert!(!scalar[4].passed, "{:?}", scalar[4]);
                let live = evaluate_tran_equation_measurements(&netlist, &result).unwrap();
                assert_eq!(live[0].values[0], -7.);
                assert!((live[0].values[1] - 0.05).abs() < 1e-12);
                let continuous = evaluate_tran_continuous_measurements(&netlist, &result);
                assert!((continuous[0].records[0].value - 0.5).abs() < 1e-12);
                assert!((continuous[1].records[0].value * scale - 0.1).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn find_at_uses_authored_minval_in_scalar_continuous_and_live_paths() {
        let netlist = Netlist::parse_with_options(
            "* FIND AT accepted-row MINVAL parity\n\
             V1 out 0 0\n\
             .tran 1 1\n\
             .measure tran default_near FIND V(out) AT=5e-13 DEFAULT_VAL=-7\n\
             .measure tran default_live EQN default_near\n\
             .measure tran small FIND V(out) AT=5e-13 MINVAL=1e-14 DEFAULT_VAL=-7\n\
             .measure tran small_live EQN small\n\
             .measure tran_cont small_cont FIND V(out) AT=5e-13 MINVAL=1e-14\n\
             .end\n",
            crate::netlist::NetlistParseOptions {
                spice_dialect: Some(crate::config::SpiceDialect::Xyce),
                ..Default::default()
            },
        )
        .expect("FIND AT MINVAL parity deck parses");
        let result = tran_waveform(vec![0.0, 1.0], vec![0.0, 1.0e12]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("FIND AT MINVAL live traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        assert_eq!(trace("default_live"), &vec![0.0, 0.0]);
        assert_eq!(trace("small_live"), &vec![-7.0, 0.5]);

        let scalar = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(scalar[0].value, Some(0.0));
        assert_eq!(scalar[1].value, Some(0.0));
        assert_eq!(scalar[2].value, Some(0.5));
        assert_eq!(scalar[3].value, Some(0.5));

        let continuous = evaluate_tran_continuous_measurements(&netlist, &result);
        assert_eq!(continuous.len(), 1);
        assert_eq!(continuous[0].records[0].value, 0.5);
        assert_eq!(continuous[0].records[0].event_axis, Some(5.0e-13));
    }

    #[test]
    fn find_and_derivative_at_share_accepted_rows_across_all_tran_adapters() {
        let netlist = Netlist::parse(
            "* FIND and DERIV accepted-row parity\n\
             V1 out 0 0\n\
             .tran 1 2\n\
             .measure tran found FIND V(out) AT=1.05 MINVAL=0.1 DEFAULT_VAL=-7\n\
             .measure tran found_live EQN found\n\
             .measure tran slope DERIV V(out) AT=1.05 MINVAL=0.1 DEFAULT_VAL=-7\n\
             .measure tran slope_live EQN slope\n\
             .measure tran_cont found_cont FIND V(out) AT=1.05 MINVAL=0.1\n\
             .measure tran_cont slope_cont DERIV V(out) AT=1.05 MINVAL=0.1\n\
             .end\n",
        )
        .expect("FIND and DERIV accepted-row parity deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0], vec![0.0, 10.0, 40.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("FIND and DERIV accepted-row live traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        assert_eq!(trace("found_live"), &vec![-7.0, 10.0, 10.0]);
        assert_eq!(trace("slope_live"), &vec![-7.0, 10.0, 10.0]);

        let scalar = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(scalar[0].value, Some(10.0));
        assert_eq!(scalar[1].value, Some(10.0));
        assert_eq!(scalar[2].value, Some(10.0));
        assert_eq!(scalar[3].value, Some(10.0));

        let continuous = evaluate_tran_continuous_measurements(&netlist, &result);
        assert_eq!(continuous.len(), 2);
        assert_eq!(continuous[0].records[0].value, 10.0);
        assert_eq!(continuous[1].records[0].value, 10.0);
    }

    #[test]
    fn live_getters_preserve_extrema_and_first_statistic_semantics() {
        let netlist = Netlist::parse(
            "* live getter details\n\
             V1 out 0 0\n\
             .options measure default_val=-11\n\
             .tran 1 2\n\
             .measure tran maximum MAX V(out) OUTPUT=TIME DEFAULT_VAL=-7\n\
             .measure tran maximum_live EQN maximum\n\
             .measure tran average AVG V(out) DEFAULT_VAL=-7\n\
             .measure tran average_live EQN average\n\
             .measure tran rms_value RMS V(out) DEFAULT_VAL=-7\n\
             .measure tran rms_live EQN rms_value\n\
             .measure tran integral_value INTEG V(out) DEFAULT_VAL=-7\n\
             .measure tran integral_live EQN integral_value\n\
             .end\n",
        )
        .expect("live getter detail deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0], vec![2.0, 4.0, 3.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("live getter traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        assert_eq!(trace("maximum_live"), &vec![2.0, 4.0, 4.0]);
        assert_eq!(trace("average_live"), &vec![-11.0, 3.0, 3.25]);
        assert_eq!(trace("rms_live")[0], -11.0);
        assert!((trace("rms_live")[1] - 10.0_f64.sqrt()).abs() < 1.0e-12);
        assert!((trace("rms_live")[2] - 11.25_f64.sqrt()).abs() < 1.0e-12);
        assert_eq!(trace("integral_live"), &vec![0.0, 3.0, 6.5]);

        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(results[0].value, Some(1.0), "terminal OUTPUT=TIME");
        assert_eq!(results[1].value, Some(4.0), "live MAX getter is VALUE");
    }

    #[test]
    fn last_event_updates_live_value_with_bounded_history() {
        let netlist = Netlist::parse(
            "* LAST event live state\n\
             V1 out 0 0\n\
             .tran 1 4\n\
             .measure tran latest WHEN V(out)=0.5 RISE=LAST DEFAULT_VAL=-7\n\
             .measure tran latest_live EQN latest\n\
             .end\n",
        )
        .expect("LAST event deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0, 3.0, 4.0], vec![0.0, 1.0, 0.0, 1.0, 0.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("LAST event traces evaluate");
        assert_eq!(traces[0].values, vec![-7.0, 0.5, 0.5, 2.5, 2.5]);
        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(results[0].value, Some(2.5));
        assert_eq!(results[1].value, Some(2.5));

        let axis = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0];
        let waveform = [0.0, 1.0, 0.0, 1.0, 0.0, 1.0];
        let signals = HashMap::from([("V(out)".to_string(), waveform.as_slice())]);
        let signal_index = CanonicalMeasureSignalIndex::new(&signals);
        let params = crate::netlist::ParamContext::new();
        let mut selector = LiveCondition::compile(
            &WhenCondition {
                left: "V(out)".to_string(),
                right: MeasureOperand::Constant(0.5),
                occurrence: crate::netlist::measure::EventOccurrence {
                    edge: EdgeType::Rise,
                    number: -2,
                },
            },
            1.0e-12,
            &params,
        )
        .expect("bounded selector compiles");
        let mut programs = Vec::<LiveMeasureProgram<'_>>::new();
        let mut current_values = HashMap::new();
        let program_indices = HashMap::new();
        let mut selected = None;
        for (row, axis_value) in axis.iter().copied().enumerate() {
            let mut reads = LiveMeasureReadContext {
                programs: &mut programs,
                current_values: &mut current_values,
                program_indices: &program_indices,
                row,
                axis: &axis,
                query_axis: None,
                primitive_window: None,
                boundary: None,
                abort: &NoAbort,
                cancelled: false,
            };
            if let Some(event) = selector
                .update(
                    LiveMeasureRow {
                        row,
                        axis_value,
                        starts_segment: false,
                    },
                    &signal_index,
                    &mut reads,
                    &params,
                    LiveConditionWindow {
                        lower: Value::NEG_INFINITY,
                        upper: Value::INFINITY,
                        exclusive_lower: None,
                    },
                )
                .expect("bounded selector updates")
                .selected
            {
                selected = Some(event);
            }
            assert!(selector.negative_events.len() <= 2);
        }
        assert_eq!(selected.map(|event| event.axis), Some(2.5));
    }

    #[test]
    fn find_last_recovers_after_an_undefined_candidate_and_preserves_raw_nan() {
        let netlist = Netlist::parse(
            "* FIND LAST recoverable undefined candidate\n\
             V1 out 0 0\n\
             V2 cond 0 0\n\
             .tran 1 3\n\
             .measure tran latest FIND V(out) WHEN V(cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran observer EQN latest DEFAULT_VAL=-8\n\
             .measure tran latest_live EQN latest FROM=3 DEFAULT_VAL=-9\n\
             .measure tran param_value PARAM='latest'\n\
             .measure tran param_live EQN param_value FROM=3 DEFAULT_VAL=-10\n\
             .measure tran independent EQN 42\n\
             .end\n",
        )
        .expect("FIND LAST recovery deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0],
            step_sizes: vec![0.0; 4],
            voltages: vec![
                vec![Value::INFINITY, Value::NEG_INFINITY, 0.0, 2.0],
                vec![-1.0, 1.0, -1.0, 1.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["out".to_string(), "cond".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("FIND LAST live traces recover");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named live trace")
        };
        let latest = trace("latest");
        assert_eq!(latest.values[0], -7.0);
        assert!(latest.values[1].is_nan());
        assert_eq!(latest.values[2], Value::NEG_INFINITY);
        assert_eq!(latest.values[3], 1.0);
        assert_eq!(latest.valid, vec![true, false, true, true]);
        let observer = trace("observer");
        assert_eq!(observer.values[0], -7.0);
        assert!(observer.values[1].is_nan());
        assert_eq!(observer.values[2], Value::NEG_INFINITY);
        assert_eq!(observer.values[3], 1.0);
        assert_eq!(observer.valid, vec![true, false, true, true]);
        assert_eq!(trace("latest_live").values, vec![-9.0, -9.0, -9.0, 1.0]);
        let param = trace("param_value");
        assert_eq!(param.values[0..3], [0.0, 0.0, 0.0]);
        assert_eq!(param.values[3], 1.0);
        assert_eq!(param.valid, vec![true; 4]);
        assert_eq!(trace("param_live").values, vec![-10.0, -10.0, -10.0, 1.0]);
        assert_eq!(trace("independent").values, vec![42.0; 4]);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(terminal[0].value, Some(1.0));
        assert_eq!(terminal[1].value, Some(1.0));
        assert_eq!(terminal[2].value, Some(1.0));
        assert_eq!(terminal[3].value, Some(1.0));
        assert_eq!(terminal[4].value, Some(1.0));
        assert_eq!(terminal[5].value, Some(42.0));
        assert!(terminal.iter().all(|result| result.passed));
    }

    #[test]
    fn braced_measure_operands_normalize_raw_nonfinite_getters_before_consumption() {
        let netlist = Netlist::parse(
            "* Xyce ExpressionOp root normalization\n\
             V1 out 0 0\n\
             V2 cond 0 0\n\
             V3 ref 0 0\n\
             .tran 1 3\n\
             .measure tran latest FIND V(out) WHEN V(cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran raw_eq EQN latest\n\
             .measure tran braced_eq EQN {latest}\n\
             .measure tran physical_expr EQN {V(out)}\n\
             .measure tran raw_max MAX latest FROM=1\n\
             .measure tran raw_max_live EQN raw_max\n\
             .measure tran braced_max MAX {latest} FROM=1\n\
             .measure tran braced_max_live EQN braced_max\n\
             .measure tran raw_pp PP latest FROM=1\n\
             .measure tran raw_pp_live EQN raw_pp\n\
             .measure tran braced_pp PP {latest} FROM=1\n\
             .measure tran braced_pp_live EQN braced_pp\n\
             .measure tran raw_measured ERR latest V(ref) FROM=1 YMIN=0 YMAX=1e100\n\
             .measure tran raw_measured_live EQN raw_measured\n\
             .measure tran braced_measured ERR {latest} V(ref) FROM=1 YMIN=0 YMAX=1e100\n\
             .measure tran braced_measured_live EQN braced_measured\n\
             .measure tran raw_comparison ERR V(ref) latest FROM=1 YMIN=0 YMAX=1e100\n\
             .measure tran raw_comparison_live EQN raw_comparison\n\
             .measure tran braced_comparison ERR V(ref) {latest} FROM=1 YMIN=0 YMAX=1e100\n\
             .measure tran braced_comparison_live EQN braced_comparison\n\
             .measure tran independent EQN 42\n\
             .end\n",
        )
        .expect("raw-vs-braced consumer deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0],
            step_sizes: vec![0.0; 4],
            voltages: vec![
                vec![Value::INFINITY, Value::NEG_INFINITY, 0.0, 2.0],
                vec![-1.0, 1.0, -1.0, 1.0],
                vec![1.0; 4],
            ],
            branch_currents: Vec::new(),
            num_nodes: 3,
            node_names: vec!["out".to_string(), "cond".to_string(), "ref".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("raw-vs-braced consumers evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named raw-vs-braced trace")
                .values
        };
        assert!(trace("raw_eq")[1].is_nan());
        assert_eq!(trace("raw_eq")[2], Value::NEG_INFINITY);
        assert_eq!(trace("braced_eq"), &vec![-7.0, 1.0e50, -1.0e50, 1.0]);
        assert_eq!(trace("physical_expr"), &vec![1.0e50, -1.0e50, 0.0, 2.0]);

        assert!(
            trace("raw_max_live")[1..]
                .iter()
                .all(|value| value.is_nan())
        );
        assert_eq!(trace("braced_max_live"), &vec![0.0, 1.0e50, 1.0e50, 1.0e50]);
        assert!(trace("raw_pp_live")[1..].iter().all(|value| value.is_nan()));
        assert_eq!(trace("braced_pp_live"), &vec![0.0, 0.0, 2.0e50, 2.0e50]);

        assert!(trace("raw_measured_live")[1].is_nan());
        assert!(trace("raw_measured_live")[2].is_nan());
        assert_eq!(trace("raw_measured_live")[3], 0.0);
        let expected_braced_error = (2.0_f64 / 3.0).sqrt();
        assert_eq!(trace("braced_measured_live")[1], 1.0);
        assert_eq!(trace("braced_measured_live")[2], 1.0);
        assert!((trace("braced_measured_live")[3] - expected_braced_error).abs() < 1.0e-12);
        assert!(
            trace("raw_comparison_live")[1..]
                .iter()
                .all(|value| value.is_nan())
        );
        assert!(
            (trace("braced_comparison_live")[3] / 1.0e50 - expected_braced_error).abs() < 1.0e-12
        );
        assert_eq!(trace("independent"), &vec![42.0; 4]);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        let terminal = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named raw-vs-braced terminal result")
        };
        assert!(terminal("raw_max").value.is_some_and(Value::is_nan));
        assert!(terminal("raw_pp").value.is_some_and(Value::is_nan));
        assert!(terminal("raw_comparison").value.is_some_and(Value::is_nan));
        assert_eq!(terminal("braced_max").value, Some(1.0e50));
        assert_eq!(terminal("braced_pp").value, Some(2.0e50));
        assert_eq!(terminal("independent").value, Some(42.0));
    }

    #[test]
    fn raw_nan_when_events_count_snap_find_and_preserve_terminal_invariants() {
        let netlist = Netlist::parse(
            "* raw NaN WHEN event provenance\n\
             V1 source 0 0\n\
             V2 producer_cond 0 0\n\
             V3 sample 0 0\n\
             .tran 1 5\n\
             .measure tran latest FIND V(source) WHEN V(producer_cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran raw_when WHEN latest=0 CROSS=1\n\
             .measure tran raw_when_live EQN raw_when\n\
             .measure tran braced_when WHEN {latest}=0 CROSS=1\n\
             .measure tran braced_when_live EQN braced_when\n\
             .measure tran snapped FIND V(sample) WHEN latest=0 CROSS=1\n\
             .measure tran snapped_live EQN snapped\n\
             .measure tran raw_derivative DERIV V(sample) WHEN latest=0 CROSS=1\n\
             .measure tran raw_derivative_live EQN raw_derivative\n\
             .measure tran second_cross WHEN latest=0 CROSS=2\n\
             .measure tran second_cross_live EQN second_cross\n\
             .measure tran first_fall WHEN latest=0 FALL=1\n\
             .measure tran first_fall_live EQN first_fall\n\
             .end\n",
        )
        .expect("raw NaN WHEN deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            step_sizes: vec![0.0; 6],
            voltages: vec![
                vec![Value::INFINITY, Value::NEG_INFINITY, 0.0, 2.0, 0.0, -2.0],
                vec![-1.0, 1.0, 0.0, 1.0, -1.0, 1.0],
                vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 3,
            node_names: vec![
                "source".to_string(),
                "producer_cond".to_string(),
                "sample".to_string(),
            ],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("raw NaN WHEN traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named raw NaN WHEN trace")
                .values
        };
        assert!(
            trace("raw_when_live")[2..]
                .iter()
                .all(|value| value.is_nan())
        );
        assert!(
            trace("braced_when_live")[1..]
                .iter()
                .all(|value| (*value - 7.0e-50).abs() < 1.0e-62)
        );
        assert_eq!(trace("snapped_live")[2..], [30.0; 4]);
        assert_eq!(trace("raw_derivative_live")[2..], [10.0; 4]);
        assert_eq!(trace("second_cross_live")[5], 4.5);
        assert_eq!(trace("first_fall_live")[5], 4.5);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        let terminal = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named raw NaN WHEN result")
        };
        assert!(terminal("raw_when").value.is_some_and(Value::is_nan));
        assert_eq!(terminal("raw_derivative").value, Some(10.0));
        assert!(
            terminal("raw_derivative")
                .event_axis
                .is_some_and(Value::is_nan)
        );
        assert!(
            (terminal("braced_when").value.expect("braced WHEN value") - 7.0e-50).abs() < 1.0e-62
        );
        assert_eq!(terminal("snapped").value, Some(30.0));
        assert_eq!(terminal("second_cross").value, Some(4.5));
        assert_eq!(terminal("first_fall").value, Some(4.5));
    }

    #[test]
    fn modern_trig_targ_delay_retains_raw_nan_history_in_explicit_rfc_window() {
        let netlist = Netlist::parse(
            "* Xyce TrigTarg raw NaN history\n\
             V1 source 0 0\n\
             V2 producer_cond 0 0\n\
             .tran 1 5\n\
             .measure tran latest FIND V(source) WHEN V(producer_cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran raw_delay TRIG latest=0 TARG AT=4.5\n\
             .measure tran raw_delay_live EQN raw_delay\n\
             .measure tran explicit_delay TRIG latest=0 CROSS=1 TARG AT=4.5\n\
             .measure tran explicit_delay_live EQN explicit_delay\n\
             .measure tran braced_delay TRIG {latest}=0 TARG AT=4.5\n\
             .measure tran braced_delay_live EQN braced_delay\n\
             .end\n",
        )
        .expect("raw delay history deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            step_sizes: vec![0.0; 6],
            voltages: vec![
                vec![Value::INFINITY, Value::NEG_INFINITY, 0.0, 2.0, 0.0, -2.0],
                vec![-1.0, 1.0, 0.0, 1.0, -1.0, 1.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["source".to_string(), "producer_cond".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("raw delay history traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named raw delay trace")
                .values
        };
        assert!(trace("raw_delay_live")[5].is_nan());
        assert!(trace("explicit_delay_live")[5].is_nan());
        let expected_braced = 4.5 - 7.0e-50;
        assert_eq!(trace("braced_delay_live")[5], expected_braced);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        let terminal = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named raw delay result")
        };
        assert!(terminal("raw_delay").value.is_some_and(Value::is_nan));
        assert!(terminal("explicit_delay").value.is_some_and(Value::is_nan));
        assert_eq!(terminal("braced_delay").value, Some(expected_braced));
    }

    #[test]
    fn final_undefined_last_candidate_retains_nan_and_isolates_independent_results() {
        let netlist = Netlist::parse(
            "* terminal undefined LAST candidate isolation\n\
             V1 out 0 0\n\
             V2 cond 0 0\n\
             .tran 1 3\n\
             .measure tran latest FIND V(out) WHEN V(cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran observer EQN latest\n\
             .measure tran independent EQN 42\n\
             .end\n",
        )
        .expect("terminal undefined LAST deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0],
            step_sizes: vec![0.0; 4],
            voltages: vec![
                vec![0.0, 2.0, Value::INFINITY, Value::NEG_INFINITY],
                vec![-1.0, 1.0, -1.0, 1.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["out".to_string(), "cond".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("terminal undefined LAST traces evaluate");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named live trace")
        };
        assert!(trace("latest").values[3].is_nan());
        assert!(trace("observer").values[3].is_nan());
        assert!(!trace("latest").valid[3]);
        assert!(!trace("observer").valid[3]);
        assert_eq!(trace("independent").values, vec![42.0; 4]);
        assert_eq!(trace("independent").valid, vec![true; 4]);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        assert!(terminal[0].value.is_some_and(Value::is_nan));
        assert_eq!(terminal[0].event_axis, Some(2.5));
        assert!(terminal[0].error.is_none());
        assert!(terminal[0].passed);
        assert!(terminal[1].value.is_some_and(Value::is_nan));
        assert!(terminal[1].error.is_none());
        assert!(terminal[1].passed);
        assert_eq!(terminal[2].value, Some(42.0));
        assert!(terminal[2].error.is_none());
        assert!(terminal[2].passed);
    }

    #[test]
    fn derivative_negative_two_ages_out_undefined_candidate_and_recovers() {
        let netlist = Netlist::parse(
            "* DERIV -2 recoverable undefined candidate\n\
             V1 out 0 0\n\
             V2 cond 0 0\n\
             .tran 1 5\n\
             .measure tran previous_slope DERIV V(out) WHEN V(cond)=0 CROSS=-2 DEFAULT_VAL=-7\n\
             .measure tran slope_live EQN previous_slope FROM=4 DEFAULT_VAL=-9\n\
             .end\n",
        )
        .expect("DERIV -2 recovery deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0],
            step_sizes: vec![0.0; 6],
            voltages: vec![
                vec![Value::INFINITY, Value::INFINITY, 0.0, 1.0, 3.0, 6.0],
                vec![-1.0, 1.0, -1.0, 1.0, -1.0, 1.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["out".to_string(), "cond".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("DERIV -2 live traces recover");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named live trace")
        };
        let slope = trace("previous_slope");
        assert_eq!(slope.values[0..2], [-7.0, -7.0]);
        assert!(slope.values[2].is_nan());
        assert_eq!(slope.values[3], Value::NEG_INFINITY);
        assert_eq!(slope.values[4..], [1.0, 2.0]);
        assert_eq!(slope.valid, vec![true, true, false, true, true, true]);
        assert_eq!(
            trace("slope_live").values,
            vec![-9.0, -9.0, -9.0, -9.0, 1.0, 2.0]
        );

        let terminal = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(terminal[0].value, Some(2.0));
        assert_eq!(terminal[1].value, Some(2.0));
        assert!(terminal.iter().all(|result| result.passed));
    }

    #[test]
    fn point_state_remains_bounded_over_a_large_accepted_point_stream() {
        let point_count = 10_001;
        let axis = (0..point_count).map(|row| row as Value).collect::<Vec<_>>();
        let waveform = (0..point_count)
            .map(|row| if row % 2 == 0 { 0.0 } else { 1.0 })
            .collect::<Vec<_>>();
        let condition = |number| WhenCondition {
            left: "V(out)".to_string(),
            right: MeasureOperand::Constant(0.5),
            occurrence: crate::netlist::measure::EventOccurrence {
                edge: EdgeType::Cross,
                number,
            },
        };
        let statement = |name: &str, measure_type| MeasureStatement {
            default_value: Some(-7.0),
            fail_value: None,
            print_policy: crate::netlist::measure::MeasurePrintPolicy::All,
            interpolate_extrema_window_ends: false,
            name: name.to_string(),
            measure_type,
            analysis: "TRAN".to_string(),
            goal: None,
            tolerance: None,
        };
        let find = statement(
            "latest",
            MeasureType::Find {
                signal: "V(out)".to_string(),
                at: None,
                when: Some(condition(-1)),
                from: None,
                to: None,
                td: None,
                minval: 1.0e-12,
            },
        );
        let derivative = statement(
            "previous_slope",
            MeasureType::Derivative {
                signal: "V(out)".to_string(),
                at: None,
                when: Some(condition(-2)),
                from: None,
                to: None,
                td: None,
                minval: 1.0e-12,
            },
        );
        let params = crate::netlist::ParamContext::new();
        let mut find_state = compile_live_measure_state(&find, "TRAN", &axis, None, false, &params)
            .expect("large FIND state compiles");
        let mut derivative_state =
            compile_live_measure_state(&derivative, "TRAN", &axis, None, false, &params)
                .expect("large DERIV state compiles");
        let signals = HashMap::from([("V(out)".to_string(), waveform.as_slice())]);
        let signal_index = CanonicalMeasureSignalIndex::new(&signals);
        let mut programs = Vec::<LiveMeasureProgram<'_>>::new();
        let mut current_values = HashMap::new();
        let program_indices = HashMap::new();
        let mut latest_find = None;
        let mut latest_derivative = None;
        for (row, axis_value) in axis.iter().copied().enumerate() {
            let mut reads = LiveMeasureReadContext {
                programs: &mut programs,
                current_values: &mut current_values,
                program_indices: &program_indices,
                row,
                axis: &axis,
                query_axis: None,
                primitive_window: None,
                boundary: None,
                abort: &NoAbort,
                cancelled: false,
            };
            if let Some(value) = find_state
                .update(
                    row,
                    axis_value,
                    &axis,
                    false,
                    &signal_index,
                    &mut reads,
                    &params,
                    None,
                )
                .expect("large FIND state updates")
            {
                latest_find = Some(value);
            }
            let mut reads = LiveMeasureReadContext {
                programs: &mut programs,
                current_values: &mut current_values,
                program_indices: &program_indices,
                row,
                axis: &axis,
                query_axis: None,
                primitive_window: None,
                boundary: None,
                abort: &NoAbort,
                cancelled: false,
            };
            if let Some(value) = derivative_state
                .update(
                    row,
                    axis_value,
                    &axis,
                    false,
                    &signal_index,
                    &mut reads,
                    &params,
                    None,
                )
                .expect("large DERIV state updates")
            {
                latest_derivative = Some(value);
            }
        }
        assert_eq!(latest_find, Some(0.5));
        assert_eq!(latest_derivative, Some(1.0));

        let assert_point_bound = |state: &LiveMeasureState, distance: usize| match state {
            LiveMeasureState::Point {
                previous_signal,
                negative_results,
                condition: Some(condition),
                ..
            } => {
                assert!(previous_signal.is_some());
                assert!(negative_results.len() <= distance);
                assert!(condition.negative_events.len() <= distance);
            }
            _ => panic!("expected conditional Point state"),
        };
        assert_point_bound(&find_state, 1);
        assert_point_bound(&derivative_state, 2);

        let file_error = statement(
            "unused_file_error",
            MeasureType::FileError {
                signal: "V(out)".to_string(),
                file: "virtual://measure/not-read.prn".into(),
                norm: crate::netlist::measure::FileErrorNorm::L2,
                independent_column: Some(1),
                dependent_column: 2,
            },
        );
        match compile_live_measure_state(&file_error, "TRAN", &axis, None, false, &params)
            .expect("unreferenced FileError state compiles")
        {
            LiveMeasureState::FileError { samples, .. } => {
                assert!(samples.is_empty());
                assert_eq!(samples.capacity(), 0);
            }
            _ => panic!("expected FileError state"),
        }

        let mut netlist = Netlist::parse(
            "large selective live state\n\
             V1 out 0 0\n\
             .tran 1 10000\n\
             .measure tran equation EQN V(out)\n\
             .end\n",
        )
        .expect("large selective-state deck parses");
        netlist
            .measurements
            .splice(0..0, [find.clone(), file_error.clone()]);
        let internal =
            evaluate_equation_measurements(&netlist, "TRAN", &axis, &signals, -1.0, None)
                .expect("large selective live state evaluates");
        assert_eq!(internal.len(), 1);
        assert_eq!(internal[0].name, "EQUATION");
        assert_eq!(internal[0].values.len(), point_count);
    }

    #[test]
    fn file_error_freezes_only_on_a_real_measure_dependency_read() {
        let file = "virtual://measure/live-file-error.prn";
        let _ = crate::xspice::unregister_data_file(file);
        crate::xspice::register_data_file(
            file,
            "Index TIME REF\n0 0 0\n1 1 0\n2 2 0\nEnd of Xyce(TM) Simulation\n",
        )
        .expect("register live ERROR comparison table");
        let netlist = Netlist::parse(&format!(
            "live ERROR dependency reads\n\
             V1 out 0 0\n\
             .tran 1 2\n\
             .measure tran OUT ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran voltage EQN V(out)\n\
             .measure tran backward EQN OUT FROM=2 TO=2\n\
             .measure tran forward EQN LATER FROM=2 TO=2\n\
             .measure tran LATER ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran gated ERR OUT V(out) FROM=2 TO=2 MINVAL=1e-12\n\
             .measure tran gated_live EQN gated FROM=2 TO=2\n\
             .end\n"
        ))
        .expect("live ERROR dependency deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0], vec![0.0, 1.0, 4.0]);

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("live ERROR traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        assert_eq!(trace("voltage"), &vec![0.0, 1.0, 4.0]);
        assert!((trace("backward")[2] - 17.0_f64.sqrt()).abs() < 1.0e-12);
        assert!(
            (trace("forward")[2] - 2.0_f64.sqrt()).abs() < 1.0e-12,
            "{traces:?}"
        );
        let expected_error = (17.0_f64.sqrt() - 4.0).abs() / 17.0_f64.sqrt();
        assert!((trace("gated_live")[2] - expected_error).abs() < 1.0e-12);

        let results = evaluate_tran_measurements(&netlist, &result);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named result")
        };
        assert!(
            (result("OUT").value.unwrap() - 17.0_f64.sqrt()).abs() < 1.0e-12,
            "{results:?}"
        );
        assert!((result("LATER").value.unwrap() - 2.0_f64.sqrt()).abs() < 1.0e-12);
        crate::xspice::unregister_data_file(file).expect("unregister live ERROR table");
    }

    #[test]
    fn untraced_consumers_still_freeze_file_error_on_first_active_read() {
        let file = "virtual://measure/untraced-live-file-error.prn";
        let _ = crate::xspice::unregister_data_file(file);
        crate::xspice::register_data_file(
            file,
            "Index TIME REF\n0 0 0\n1 1 0\n2 2 0\nEnd of Xyce(TM) Simulation\n",
        )
        .expect("register untraced-consumer ERROR table");
        let netlist = Netlist::parse(&format!(
            "untraced ERROR dependency reads\n\
             V1 out 0 0\n\
             .tran 1 2\n\
             .measure tran EARLY ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran early_reader ERR EARLY V(out) FROM=0 TO=0 MINVAL=1e-12\n\
             .measure tran forward_reader ERR LATER V(out) FROM=0 TO=0 MINVAL=1e-12\n\
             .measure tran LATER ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .end\n"
        ))
        .expect("untraced-consumer ERROR deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0], vec![1.0, 2.0, 4.0]);

        let signals = transient_signal_map(&result);
        let internal =
            evaluate_equation_measurements(&netlist, "TRAN", &result.time, &signals, -1.0, None)
                .expect("untraced consumers preserve ERROR side effects");
        assert_eq!(
            internal
                .iter()
                .map(|trace| trace.name.as_str())
                .collect::<Vec<_>>(),
            vec!["EARLY", "LATER"]
        );
        let early_cached = 3.0_f64.sqrt();
        assert!(
            internal[0]
                .values
                .iter()
                .all(|value| (value - early_cached).abs() < 1.0e-12)
        );
        assert_eq!(internal[1].values, vec![0.0, 0.0, 0.0]);

        let results = evaluate_tran_measurements(&netlist, &result);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named untraced-consumer result")
        };
        assert!(
            (result("EARLY").value.expect("EARLY cached value") - early_cached).abs() < 1.0e-12
        );
        assert_eq!(result("LATER").value, Some(0.0));
        crate::xspice::unregister_data_file(file)
            .expect("unregister untraced-consumer ERROR table");
    }

    #[test]
    fn lazy_expression_reads_freeze_only_the_condition_and_selected_arm() {
        let file = "virtual://measure/lazy-live-file-error.prn";
        let _ = crate::xspice::unregister_data_file(file);
        crate::xspice::register_data_file(
            file,
            "Index TIME REF\n0 0 0\n1 1 0\n2 2 0\nEnd of Xyce(TM) Simulation\n",
        )
        .expect("register lazy ERROR comparison table");
        let netlist = Netlist::parse(&format!(
            "lazy ERROR dependency reads\n\
             V1 out 0 0\n\
             .tran 1 2\n\
             .measure tran NEVER ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran never_reader EQN {{IF(TIME<0,NEVER,0)}}\n\
             .measure tran ARM ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran arm_reader EQN {{TIME>=1 ? ARM : 0}}\n\
             .measure tran CONDITION ERROR V(out) FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran condition_reader EQN {{IF(CONDITION>=0,1,0)}} FROM=1\n\
             .end\n"
        ))
        .expect("lazy ERROR dependency deck parses");
        let result = tran_waveform(vec![0.0, 1.0, 2.0], vec![1.0, 2.0, 4.0]);
        let signals = transient_signal_map(&result);
        let traces =
            evaluate_equation_measurements(&netlist, "TRAN", &result.time, &signals, -1.0, None)
                .expect("lazy ERROR dependencies evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named lazy ERROR trace")
                .values
        };

        assert_eq!(trace("NEVER"), &[0.0, 0.0, 0.0]);
        assert_eq!(trace("never_reader"), &[0.0, 0.0, 0.0]);
        for producer in ["ARM", "CONDITION"] {
            let values = trace(producer);
            assert_eq!(values[0], 0.0, "{producer} froze before its first read");
            assert!(values[1].is_finite() && values[1] > 0.0, "{values:?}");
            assert_eq!(values[2], values[1], "{producer} did not remain frozen");
        }
        assert_eq!(trace("arm_reader")[0], 0.0);
        assert_eq!(trace("arm_reader")[1], trace("ARM")[1]);
        assert_eq!(trace("condition_reader"), &[-1.0, 1.0, 1.0]);
        crate::xspice::unregister_data_file(file).expect("unregister lazy ERROR table");
    }

    #[test]
    fn file_error_forward_and_backward_getters_cache_raw_nan() {
        let file = "virtual://measure/raw-nan-live-file-error.prn";
        let _ = crate::xspice::unregister_data_file(file);
        crate::xspice::register_data_file(
            file,
            "Index TIME REF\n0 0 0\n1 1 0\nEnd of Xyce(TM) Simulation\n",
        )
        .expect("register raw-NaN ERROR table");
        let netlist = Netlist::parse(&format!(
            "raw NaN ERROR dependency reads\n\
             V1 source 0 0\n\
             V2 cond 0 0\n\
             .tran 1 2\n\
             .measure tran latest FIND V(source) WHEN V(cond)=0 CROSS=LAST DEFAULT_VAL=-7\n\
             .measure tran BACK ERROR latest FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran back_reader EQN BACK FROM=1\n\
             .measure tran braced_back EQN {{BACK}} FROM=1\n\
             .measure tran forward_reader EQN LATER FROM=2\n\
             .measure tran LATER ERROR latest FILE=\"{file}\" COMP_FUNCTION=L2NORM INDEPVARCOL=1 DEPVARCOL=2\n\
             .measure tran braced_later EQN {{LATER}} FROM=2\n\
             .measure tran independent EQN 42\n\
             .end\n"
        ))
        .expect("raw-NaN ERROR dependency deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0],
            step_sizes: vec![0.0; 3],
            voltages: vec![
                vec![Value::INFINITY, Value::NEG_INFINITY, 0.0],
                vec![-1.0, 1.0, 0.0],
            ],
            branch_currents: Vec::new(),
            num_nodes: 2,
            node_names: vec!["source".to_string(), "cond".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_equation_measurements(
            &netlist,
            "TRAN",
            &result.time,
            &transient_signal_map(&result),
            -1.0,
            None,
        )
        .expect("raw-NaN ERROR getters evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named raw-NaN ERROR trace")
                .values
        };
        assert!(trace("BACK")[1..].iter().all(|value| value.is_nan()));
        assert!(trace("back_reader")[1..].iter().all(|value| value.is_nan()));
        assert_eq!(trace("braced_back")[1..], [1.0e50; 2]);
        assert!(trace("LATER")[2].is_nan());
        assert!(trace("forward_reader")[2].is_nan());
        assert_eq!(trace("braced_later")[2], 1.0e50);
        assert_eq!(trace("independent"), &vec![42.0; 3]);

        let terminal = evaluate_tran_measurements(&netlist, &result);
        let terminal = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named raw-NaN ERROR result")
        };
        assert!(terminal("BACK").value.is_some_and(Value::is_nan));
        assert!(terminal("back_reader").value.is_some_and(Value::is_nan));
        assert!(terminal("LATER").value.is_some_and(Value::is_nan));
        assert!(terminal("forward_reader").value.is_some_and(Value::is_nan));
        assert_eq!(terminal("braced_back").value, Some(1.0e50));
        assert_eq!(terminal("braced_later").value, Some(1.0e50));
        assert_eq!(terminal("independent").value, Some(42.0));
        crate::xspice::unregister_data_file(file).expect("unregister raw-NaN ERROR table");
    }

    #[test]
    fn issue_277_operator_letter_measure_names_feed_equations() {
        let netlist = Netlist::parse(
            "* Xyce issue 277\n\
             V1 1 0 0\n\
             .tran 0.5 1\n\
             .measure tran DMAX MAX V(1)\n\
             .measure tran IMAX MAX V(1)\n\
             .measure tran NMAX MAX V(1)\n\
             .measure tran PMAX MAX V(1)\n\
             .measure tran SMAX MAX V(1)\n\
             .measure tran VMAX MAX V(1)\n\
             .measure tran WMAX MAX V(1)\n\
             .measure tran YMAX1 MAX V(1)\n\
             .measure tran ZMAX MAX V(1)\n\
             .measure tran EQN1 EQN DMAX\n\
             .measure tran EQN2 EQN IMAX\n\
             .measure tran EQN3 EQN NMAX\n\
             .measure tran EQN4 EQN PMAX\n\
             .measure tran EQN5 EQN SMAX\n\
             .measure tran EQN6 EQN VMAX\n\
             .measure tran EQN7 EQN WMAX\n\
             .measure tran EQN8 EQN YMAX1\n\
             .measure tran EQN9 EQN ZMAX\n\
             .end\n",
        )
        .expect("issue 277 deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 0.5, 1.0],
            step_sizes: vec![0.0; 3],
            voltages: vec![vec![0.0, 1.0, 0.0]],
            branch_currents: Vec::new(),
            num_nodes: 1,
            node_names: vec!["1".to_string()],
            branch_names: Vec::new(),
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: Vec::new(),
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let results = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(results.len(), 18);
        assert!(results.iter().all(|result| result.passed), "{results:?}");
        assert!(
            results.iter().all(|result| result.value == Some(1.0)),
            "{results:?}"
        );
    }

    #[test]
    fn live_trace_storage_is_limited_to_equations_and_referenced_producers() {
        let netlist = Netlist::parse(
            "selective live traces\n\
             V1 out 0 0\n\
             .tran 1 1\n\
             .measure tran unused MAX V(out)\n\
             .measure tran used MAX V(out)\n\
             .measure tran consumer EQN used\n\
             .end\n",
        )
        .expect("selective trace deck parses");
        let result = tran_waveform(vec![0.0, 1.0], vec![1.0, 2.0]);
        let signals = transient_signal_map(&result);
        let internal =
            evaluate_equation_measurements(&netlist, "TRAN", &result.time, &signals, -1.0, None)
                .expect("internal live traces evaluate");
        assert_eq!(
            internal
                .iter()
                .map(|trace| trace.name.as_str())
                .collect::<Vec<_>>(),
            vec!["USED", "CONSUMER"]
        );
        let public = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("public equation traces evaluate");
        assert_eq!(public.len(), 1);
        assert_eq!(public[0].name, "CONSUMER");

        let expression = crate::netlist::expr::parse_expression(
            "V(out)+VM(out)+I(V1)+DNO(M1,thermal)+DNI(M1)+gain",
        )
        .expect("probe dependency expression parses");
        let prepared =
            LivePreparedExpression::compile(&expression, &crate::netlist::ParamContext::new())
                .expect("probe dependency expression prepares");
        let mut dependencies = prepared
            .parameters
            .values()
            .map(|parameter| parameter.canonical_measure.clone())
            .collect::<Vec<_>>();
        dependencies.sort();
        dependencies.dedup();
        assert_eq!(dependencies, vec!["GAIN"]);
    }

    #[test]
    fn transient_continuous_adapter_retains_interpolated_events() {
        let netlist = Netlist::parse(
            "* continuous transient events\n\
             V1 out 0 0\n\
             .tran 1 3\n\
             .meas tran_cont crossing WHEN V(out)=1.5\n\
             .meas tran_cont slope DERIV V(out) AT=1.5\n\
             .end\n",
        )
        .expect("continuous transient measures parse");

        let results = evaluate_tran_continuous_measurements(&netlist, &tran_result());
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|result| result.failure.is_none()));
        assert_eq!(results[0].records.len(), 1);
        assert_eq!(results[0].records[0].value, 1.5);
        assert_eq!(results[0].records[0].event_axis, Some(1.5));
        assert_eq!(results[1].records.len(), 1);
        assert_eq!(results[1].records[0].value, 1.0);
        assert_eq!(results[1].records[0].event_axis, Some(1.5));
    }

    #[test]
    fn transient_measurements_materialize_direct_differential_voltage_operands() {
        let netlist = Netlist::parse(
            "* differential transient measurements\n\
             V1 X1.INTERNAL 0 0\n\
             V2 reference 0 0\n\
             .tran 1 3\n\
             .meas tran scalar WHEN V(X1:internal,reference)=1.5\n\
             .meas tran_cont continuous FIND V(X1:internal,0) WHEN V(X1:internal,reference)=1.5\n\
             .end\n",
        )
        .expect("differential transient measures parse");
        let mut result = tran_result();
        result.node_names[0] = "X1.INTERNAL".to_string();
        result.voltages.push(vec![0.0, 0.0, 0.0, 0.0]);
        result.node_names.push("reference".to_string());
        result.num_nodes = 2;

        let scalar = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(scalar.len(), 1);
        assert!(scalar[0].passed, "{:?}", scalar[0].error);
        assert_eq!(scalar[0].value, Some(1.5));

        let continuous = evaluate_tran_continuous_measurements(&netlist, &result);
        assert_eq!(continuous.len(), 1);
        assert!(continuous[0].failure.is_none());
        assert_eq!(continuous[0].records.len(), 1);
        assert_eq!(continuous[0].records[0].value, 1.5);
        assert_eq!(continuous[0].records[0].event_axis, Some(1.5));
    }

    #[test]
    fn ac_series_exposes_derived_real_quantities() {
        let point = |freq: f64, voltage: crate::Complex64| AcResult {
            unlisted_labels: Default::default(),
            frequency: freq,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![voltage],
            currents: vec![],
        };
        let sweep = vec![
            point(1.0, crate::Complex64::new(1.0, 0.0)),
            point(10.0, crate::Complex64::new(0.0, -1.0)),
        ];

        let series = AcSweepSeries::from_sweep(&sweep)
            .expect("AC result schema is valid")
            .expect("non-empty sweep");
        assert_eq!(series.axis(), &[1.0, 10.0]);
        let signals = series.signal_map();
        assert_eq!(signals["V(out)"], &[1.0, 1.0][..], "magnitude");
        assert_eq!(signals["VDB(out)"], &[0.0, 0.0][..], "decibels");
        assert_eq!(signals["VR(out)"], &[1.0, 0.0][..], "real part");
        assert_eq!(signals["VI(out)"], &[0.0, -1.0][..], "imaginary part");
        assert_eq!(signals["VP(out)"][1], -90.0, "phase in degrees");
        assert!(signals.contains_key("FREQUENCY"));
    }

    #[test]
    fn ac_series_rejects_missing_branch_values_instead_of_zero_filling() {
        let point = |frequency, current| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: vec!["V1".to_string()].into(),
            voltages: vec![crate::Complex64::new(1.0, 0.0)],
            currents: vec![current],
        };
        let first = point(1.0, crate::Complex64::new(2.0, 0.0));
        let mut malformed = point(2.0, crate::Complex64::new(3.0, 0.0));
        malformed.currents.clear();

        let error = AcSweepSeries::from_sweep(&[first, malformed])
            .err()
            .expect("a missing branch value must be a schema error");
        assert_eq!(error.descriptor().code.as_str(), "result_schema_mismatch");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("typed result-schema detail was lost");
        };
        assert_eq!(detail.analysis_label, "AC");
        assert_eq!(detail.signal_family, "branch currents");
        assert_eq!(detail.expected_value_count, 1);
        assert_eq!(detail.actual_value_count, 0);
        assert_eq!(
            detail.coordinate_label.as_deref(),
            Some("frequency point 1 (2.0000000000000000e0 Hz)")
        );
    }

    #[test]
    fn ac_series_rejects_changed_signal_names_with_the_same_shape() {
        let first = AcResult {
            unlisted_labels: Default::default(),
            frequency: 1.0,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(1.0, 0.0)],
            currents: Vec::new(),
        };
        let mut changed = first.clone();
        changed.frequency = 2.0;
        std::sync::Arc::make_mut(&mut changed.node_names)[0] = "other".to_string();

        let error = AcSweepSeries::from_sweep(&[first, changed])
            .err()
            .expect("a renamed signal must be a schema error");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("typed result-schema detail was lost");
        };
        assert_eq!(detail.signal_family, "node voltages");
        assert_eq!(detail.expected_names, ["out"]);
        assert_eq!(detail.actual_names, ["other"]);
    }

    #[test]
    fn ac_equations_resolve_hierarchical_derived_current_spellings() {
        let netlist = Netlist::parse(
            "hierarchical AC current equation\n\
             .AC LIN 2 1 2\n\
             .MEASURE AC currentEquation EQN {IR(X1:V1)+IM(X1:V1)}\n\
             .END\n",
        )
        .expect("hierarchical current equation parses");
        let point = |frequency, current| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: Default::default(),
            branch_names: vec!["X1.V1".to_string()].into(),
            voltages: Vec::new(),
            currents: vec![current],
        };
        let sweep = vec![
            point(1.0, crate::Complex64::new(3.0, 4.0)),
            point(2.0, crate::Complex64::new(5.0, 12.0)),
        ];

        let traces = evaluate_ac_equation_measurements(&netlist, &sweep)
            .expect("hierarchical current equation evaluates");
        assert_eq!(traces[0].values, vec![8.0, 18.0]);

        let scalar = evaluate_ac_measurements(&netlist, &sweep);
        assert_eq!(scalar[0].value, Some(18.0));
        assert!(scalar[0].passed, "{scalar:?}");
    }

    #[test]
    fn ac_continuous_measurements_use_canonical_complex_projections() {
        let netlist = Netlist::parse(
            "AC continuous projections\n\
             V1 out 0 AC 1\n\
             .ac lin 3 1 3\n\
             .meas ac_cont samples FIND VR(out) WHEN VI(out)=0 CROSS=1\n\
             .end\n",
        )
        .expect("AC_CONT deck parses");
        let point = |frequency, real, imaginary| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(real, imaginary)],
            currents: Vec::new(),
        };
        let sweep = vec![
            point(1.0, 0.0, -1.0),
            point(2.0, 10.0, 1.0),
            point(3.0, 40.0, -1.0),
        ];

        let results = evaluate_ac_continuous_measurements(&netlist, &sweep);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].failure, None);
        assert_eq!(
            results[0]
                .records
                .iter()
                .map(|record| (record.event_axis, record.value))
                .collect::<Vec<_>>(),
            vec![(Some(1.5), 5.0), (Some(2.5), 25.0)]
        );
    }

    /// `.MEAS AC` and `.MEAS NOISE` read a phase in the deck's unit. On an RC
    /// pole ngspice-46's `find vp(out) at=1k` gives -0.785398 (radians), and
    /// Xyce 7.10's gives -45 (degrees), or -0.7853983 under
    /// PHASE_OUTPUT_RADIANS.
    #[test]
    fn ac_and_noise_measures_read_phase_in_the_decks_unit() {
        use crate::config::SpiceDialect;
        let pole = crate::Complex64::new(0.5, -0.5);
        let ac = |frequency| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: vec!["V1".to_string()].into(),
            voltages: vec![pole],
            currents: vec![pole],
        };
        let ac_sweep = [ac(1.0), ac(2.0)];
        let noise_sweep = [noise_point(1.0, pole, pole), noise_point(2.0, pole, pole)];
        let quarter = -std::f64::consts::FRAC_PI_4;
        for (dialect, options, expected) in [
            (SpiceDialect::Ngspice, "", quarter),
            (SpiceDialect::Xyce, "", -45.0),
            (
                SpiceDialect::Xyce,
                ".options output phase_output_radians=1\n",
                quarter,
            ),
            (SpiceDialect::BestAvailable, "", -45.0),
        ] {
            let netlist = Netlist::parse_with_options(
                &format!(
                    "phase unit\nV1 out 0 AC 1\n.ac lin 2 1 2\n.noise v(out) V1 lin 2 1 2\n\
                     {options}.meas ac vp1 find vp(out) at=1.5\n\
                     .meas ac ip1 find ip(V1) at=1.5\n\
                     .meas noise vp2 find vp(out) at=1.5\n.end\n"
                ),
                crate::netlist::NetlistParseOptions {
                    spice_dialect: Some(dialect),
                    ..Default::default()
                },
            )
            .expect("phase deck parses");
            let results = evaluate_ac_measurements(&netlist, &ac_sweep)
                .into_iter()
                .chain(evaluate_noise_measurements(&netlist, &noise_sweep))
                .collect::<Vec<_>>();
            assert_eq!(results.len(), 3, "{dialect:?} {options}");
            for result in results {
                let value = result.value.expect("phase measure has a value");
                assert!(
                    (value - expected).abs() < 1e-12,
                    "{dialect:?} {options}{}: {value}",
                    result.name
                );
            }
        }
    }

    /// A differential `VP(a,b)` and an `EQN` over one read the phase in the
    /// deck's unit too: on an RC pole at its corner Xyce 7.10 gives
    /// `find vp(out,in) at=1k` -135 (degrees), or -2.356195 under
    /// PHASE_OUTPUT_RADIANS, the phase of V(out) - V(in) = -0.5 - 0.5j.
    #[test]
    fn a_differential_phase_measure_reads_the_decks_unit() {
        use crate::config::SpiceDialect;
        let ac = |frequency| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["in".to_string(), "out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![
                crate::Complex64::new(1.0, 0.0),
                crate::Complex64::new(0.5, -0.5),
            ],
            currents: Vec::new(),
        };
        let sweep = [ac(1.0), ac(2.0)];
        let three_quarters = -3.0 * std::f64::consts::FRAC_PI_4;
        for (dialect, options, expected) in [
            (SpiceDialect::Xyce, "", -135.0),
            (
                SpiceDialect::Xyce,
                ".options output phase_output_radians=1\n",
                three_quarters,
            ),
            (SpiceDialect::BestAvailable, "", -135.0),
        ] {
            let netlist = Netlist::parse_with_options(
                &format!(
                    "differential phase\nV1 in 0 AC 1\nR1 in out 1\nC1 out 0 1\n.ac lin 2 1 2\n\
                     {options}.meas ac pd find vp(out,in) at=1.5\n\
                     .meas ac pe eqn vp(out,in)\n.end\n"
                ),
                crate::netlist::NetlistParseOptions {
                    spice_dialect: Some(dialect),
                    ..Default::default()
                },
            )
            .expect("differential phase deck parses");
            let results = evaluate_ac_measurements(&netlist, &sweep);
            assert_eq!(results.len(), 2, "{dialect:?} {options}");
            for result in results {
                let value = result
                    .value
                    .unwrap_or_else(|| panic!("{dialect:?} {}: {:?}", result.name, result.error));
                assert!(
                    (value - expected).abs() < 1e-12,
                    "{dialect:?} {options}{}: {value}",
                    result.name
                );
            }
        }
    }

    #[test]
    fn ac_find_and_derivative_at_use_authored_minval_across_adapters() {
        let netlist = Netlist::parse(
            "AC accepted-row MINVAL parity\n\
             V1 out 0 AC 1\n\
             .ac lin 3 1 3\n\
             .measure ac found FIND VR(out) AT=2.05 MINVAL=0.1 DEFAULT_VAL=-7\n\
             .measure ac found_live EQN found\n\
             .measure ac slope DERIV VR(out) AT=2.05 MINVAL=0.1 DEFAULT_VAL=-7\n\
             .measure ac slope_live EQN slope\n\
             .measure ac_cont found_cont FIND VR(out) AT=2.05 MINVAL=0.1\n\
             .measure ac_cont slope_cont DERIV VR(out) AT=2.05 MINVAL=0.1\n\
             .end\n",
        )
        .expect("AC accepted-row MINVAL deck parses");
        let point = |frequency, real| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(real, 0.0)],
            currents: Vec::new(),
        };
        let sweep = vec![point(1.0, 0.0), point(2.0, 10.0), point(3.0, 40.0)];

        let traces = evaluate_ac_equation_measurements(&netlist, &sweep)
            .expect("AC accepted-row live traces evaluate");
        assert_eq!(traces[0].values, vec![-7.0, 10.0, 10.0]);
        assert_eq!(traces[1].values, vec![-7.0, 10.0, 10.0]);

        let scalar = evaluate_ac_measurements(&netlist, &sweep);
        assert_eq!(scalar[0].value, Some(10.0));
        assert_eq!(scalar[1].value, Some(10.0));
        assert_eq!(scalar[2].value, Some(10.0));
        assert_eq!(scalar[3].value, Some(10.0));

        let continuous = evaluate_ac_continuous_measurements(&netlist, &sweep);
        assert_eq!(continuous.len(), 2);
        assert_eq!(continuous[0].records[0].value, 10.0);
        assert_eq!(continuous[1].records[0].value, 10.0);
    }

    #[test]
    fn ac_interface_aliases_cover_complex_equation_and_continuous_projections() {
        let netlist = Netlist::parse(
            "AC interface measurement paths\n\
             V1 1 0 AC 1\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .AC LIN 2 1 2\n\
             .MEASURE AC real MAX V(X1:A)\n\
             .MEASURE AC magnitude MAX VM(X1:A)\n\
             .MEASURE AC imaginary MAX VI(X1:A)\n\
             .MEASURE AC phase MAX VP(X1:A)\n\
             .MEASURE AC decibels MAX VDB(X1:A)\n\
             .MEASURE AC groundVoltage MAX V(X1:B)\n\
             .MEASURE AC groundDecibels MAX VDB(X1:B)\n\
             .MEASURE AC equation EQN {V(X1:A)+VM(X1:A)}\n\
             .MEASURE AC spacedEquation EQN {VM( X1 : A )}\n\
             .MEASURE AC groundDbEquation EQN {VDB(X1:B)}\n\
             .MEASURE AC_CONT crossing WHEN VR(X1:A)=2\n\
             .END\n",
        )
        .expect("AC interface deck parses");
        let point = |frequency, real, imaginary| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["1".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(real, imaginary)],
            currents: Vec::new(),
        };
        let sweep = vec![point(1.0, 1.0, 0.0), point(2.0, 3.0, 4.0)];

        let traces = evaluate_ac_equation_measurements(&netlist, &sweep)
            .expect("AC interface equation evaluates");
        assert_eq!(traces[0].values, vec![2.0, 8.0]);
        assert_eq!(traces[1].values, vec![1.0, 5.0]);
        assert_eq!(traces[2].values, vec![-1.0e50, -1.0e50]);

        let scalar = evaluate_ac_measurements(&netlist, &sweep);
        let result = |name: &str| {
            scalar
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named AC interface measurement")
        };
        assert_eq!(result("real").value, Some(3.0));
        assert_eq!(result("magnitude").value, Some(5.0));
        assert_eq!(result("imaginary").value, Some(4.0));
        assert_eq!(result("phase").value, Some(4.0_f64.atan2(3.0).to_degrees()));
        assert_eq!(result("decibels").value, Some(20.0 * 5.0_f64.log10()));
        assert_eq!(result("groundVoltage").value, Some(0.0));
        assert_eq!(result("groundDecibels").value, Some(Value::NEG_INFINITY));
        assert!(result("groundDecibels").passed);
        assert_eq!(result("equation").value, Some(8.0));
        assert_eq!(result("spacedEquation").value, Some(5.0));
        assert_eq!(result("groundDbEquation").value, Some(-1.0e50));
        assert!(scalar.iter().all(|result| result.passed), "{scalar:?}");

        let continuous = evaluate_ac_continuous_measurements(&netlist, &sweep);
        assert_eq!(continuous.len(), 1);
        assert_eq!(continuous[0].failure, None);
        assert_eq!(continuous[0].records[0].event_axis, Some(1.5));
    }

    #[test]
    fn xyce_ac_ground_db_preserves_raw_infinity_and_saturates_equations() {
        let netlist = Netlist::parse_with_options(
            "Xyce ground decibel semantics\n\
             V1 1 0 AC 1\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .AC LIN 2 1 2\n\
             .MEASURE AC raw MAX VDB(0)\n\
             .MEASURE AC bare_equation EQN VDB(0)\n\
             .MEASURE AC braced_equation EQN {VDB(0)}\n\
             .MEASURE AC bare_param PARAM VDB(0)\n\
             .MEASURE AC quoted_param PARAM='VDB(0)'\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce AC ground-decibel deck parses");
        let point = |frequency| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["1".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(1.0, 0.0)],
            currents: Vec::new(),
        };
        let results = evaluate_ac_measurements(&netlist, &[point(1.0), point(2.0)]);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named Xyce AC measurement")
        };

        assert_eq!(result("raw").value, Some(Value::NEG_INFINITY));
        assert_eq!(
            result("bare_equation").value,
            Some(Value::NEG_INFINITY),
            "{results:?}"
        );
        assert_eq!(
            result("braced_equation").value,
            Some(-1.0e50),
            "{results:?}"
        );
        assert_eq!(
            result("bare_param").value,
            Some(Value::NEG_INFINITY),
            "{results:?}"
        );
        assert_eq!(result("quoted_param").value, Some(-1.0e50), "{results:?}");
        assert!(results.iter().all(|result| result.passed), "{results:?}");
    }

    #[test]
    fn xyce_unbraced_equations_bind_raw_output_operator_families() {
        let netlist = Netlist::parse_with_options(
            "Xyce raw equation output operators\n\
             V1 1 0 AC 1\n\
             .AC LIN 2 1 2\n\
             .MEASURE AC raw_voltage EQN VDB(0) FROM=1 TO=2\n\
             .MEASURE AC raw_current EQN IDB(V1)\n\
             .MEASURE AC raw_dno EQN DNO(M1,thermal)\n\
             .MEASURE AC raw_dni EQN DNI(M1)\n\
             .MEASURE AC raw_device EQN N(X1:M1:id)\n\
             .MEASURE AC raw_power EQN P(R1)\n\
             .MEASURE AC raw_watt EQN W(R1)\n\
             .MEASURE AC raw_network EQN SDB(1,2)\n\
             .MEASURE AC braced_voltage EQN {VDB(0)}\n\
             .MEASURE AC quoted_voltage PARAM='VDB(0)'\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce raw equation operator deck parses");
        let axis = [1.0, 2.0];
        let negative_infinity = [Value::NEG_INFINITY; 2];
        let positive_infinity = [Value::INFINITY; 2];
        let device = [3.0, 4.0];
        let power = [5.0, 6.0];
        let watt = [7.0, 8.0];
        let network = [Value::INFINITY; 2];
        let signals = HashMap::from([
            ("VDB(0)".to_string(), negative_infinity.as_slice()),
            ("IDB(V1)".to_string(), positive_infinity.as_slice()),
            ("DNO(M1,thermal)".to_string(), positive_infinity.as_slice()),
            ("DNI(M1)".to_string(), negative_infinity.as_slice()),
            ("N(X1:M1:id)".to_string(), device.as_slice()),
            ("P(R1)".to_string(), power.as_slice()),
            ("W(R1)".to_string(), watt.as_slice()),
            ("SDB(1,2)".to_string(), network.as_slice()),
        ]);

        let traces = evaluate_equation_measurements(&netlist, "AC", &axis, &signals, -1.0, None)
            .expect("raw output-operator equations evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named raw output-operator trace")
                .values
        };
        assert_eq!(trace("raw_voltage"), &vec![Value::NEG_INFINITY; 2]);
        assert_eq!(trace("raw_current"), &vec![Value::INFINITY; 2]);
        assert_eq!(trace("raw_dno"), &vec![Value::INFINITY; 2]);
        assert_eq!(trace("raw_dni"), &vec![Value::NEG_INFINITY; 2]);
        assert_eq!(trace("raw_device"), &device);
        assert_eq!(trace("raw_power"), &power);
        assert_eq!(trace("raw_watt"), &watt);
        assert_eq!(trace("raw_network"), &vec![1.0e50; 2]);
        assert_eq!(trace("braced_voltage"), &vec![-1.0e50; 2]);
        assert_eq!(trace("quoted_voltage"), &vec![-1.0e50; 2]);
    }

    #[test]
    fn i_prefix_expression_builtins_bind_as_functions_not_current_accessors() {
        let netlist = Netlist::parse_with_options(
            "I-prefix builtins remain expression functions\n\
             V1 out 0 0\n\
             .TRAN 1 1\n\
             .MEASURE TRAN collision EQN {IF(V(out)>0,INT(V(out)),IMG(V(out)))}\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("I-prefix builtin equation parses");
        let axis = [0.0, 1.0];
        let waveform = [1.75, -2.25];
        let signals = HashMap::from([("V(out)".to_string(), waveform.as_slice())]);

        let traces = evaluate_equation_measurements(&netlist, "TRAN", &axis, &signals, -1.0, None)
            .expect("IF, INT, and IMG bind and evaluate as expression builtins");
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].values, [1.0, 0.0]);
    }

    #[test]
    fn xyce_raw_current_spellings_use_direct_live_and_terminal_lookups() {
        let netlist = Netlist::parse_with_options(
            "typed raw current lookup\n\
             .tran 1 2\n\
             .measure tran legacy EQN I(YPDE BRANCH)\n\
             .measure tran collector EQN IC(Q1)\n\
             .measure tran hierarchical EQN IC(X1:Q1)\n\
             .end\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("typed raw-current deck parses");
        let result = TransientResult {
            instance_unknowns: Vec::new(),
            potential_units: Vec::new(),
            voltage_impulses: None,
            current_impulses: None,
            time: vec![0.0, 1.0, 2.0],
            step_sizes: vec![0.0; 3],
            voltages: Vec::new(),
            branch_currents: vec![vec![1.0, 2.0, 3.0]],
            num_nodes: 0,
            node_names: Vec::new(),
            branch_names: vec!["YPDE BRANCH".to_string()],
            digital_traces: Vec::new(),
            digital_buses: Vec::new(),
            real_traces: Vec::new(),
            hdl_sources: Vec::new(),
            event_only_nodes: Vec::new(),
            unsaved_device_ops: Vec::new(),
            device_op_traces: vec![
                TransientDeviceOpTrace {
                    device_name: "Q1".to_string(),
                    parameter: "ic".to_string(),
                    values: vec![4.0, 5.0, 6.0],
                },
                TransientDeviceOpTrace {
                    device_name: "X1:Q1".to_string(),
                    parameter: "IC".to_string(),
                    values: vec![7.0, 8.0, 9.0],
                },
            ],
            store_traces: Vec::new(),
            steady_state: None,
            energy: None,
            wave_files: Vec::new(),
            fft_results: Vec::new(),
        };

        let traces = evaluate_tran_equation_measurements(&netlist, &result)
            .expect("typed raw currents evaluate live");
        assert_eq!(traces[0].values, [1.0, 2.0, 3.0]);
        assert_eq!(traces[1].values, [4.0, 5.0, 6.0]);
        assert_eq!(traces[2].values, [7.0, 8.0, 9.0]);
        let terminal = evaluate_tran_measurements(&netlist, &result);
        assert_eq!(terminal[0].value, Some(3.0));
        assert_eq!(terminal[1].value, Some(6.0));
        assert_eq!(terminal[2].value, Some(9.0));
        assert!(
            netlist
                .output_requests
                .iter()
                .any(|request| { request.selects_transient_device_current("X1:Q1") })
        );
    }

    #[test]
    fn xyce_differential_voltage_families_work_live_and_terminal() {
        let netlist = Netlist::parse_with_options(
            "differential voltage operators\n\
             .ac lin 2 1 2\n\
             .measure ac raw_vm EQN VM(a,b)\n\
             .measure ac raw_vdb EQN VDB(a,b)\n\
             .measure ac expression_vdb EQN {VDB(a,b)}\n\
             .end\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("differential voltage equation deck parses");
        let point = |frequency, a: crate::Complex64, b: crate::Complex64| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["a".to_string(), "b".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![a, b],
            currents: Vec::new(),
        };
        let sweep = [
            point(
                1.0,
                crate::Complex64::new(3.0, 4.0),
                crate::Complex64::new(1.0, 1.0),
            ),
            point(
                2.0,
                crate::Complex64::new(1.0, 1.0),
                crate::Complex64::new(1.0, 1.0),
            ),
        ];
        let traces = evaluate_ac_equation_measurements(&netlist, &sweep)
            .expect("differential voltage equations evaluate live");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named differential trace")
                .values
        };
        assert!((trace("raw_vm")[0] - 13.0_f64.sqrt()).abs() < 1.0e-12);
        assert_eq!(trace("raw_vm")[1], 0.0);
        assert!(trace("raw_vdb")[1].is_infinite() && trace("raw_vdb")[1].is_sign_negative());
        assert_eq!(trace("expression_vdb")[1], -1.0e50);

        let terminal = evaluate_ac_measurements(&netlist, &sweep);
        let value = |name: &str| {
            terminal
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named differential terminal result")
                .value
        };
        assert_eq!(value("raw_vm"), Some(0.0));
        assert_eq!(value("raw_vdb"), Some(Value::NEG_INFINITY));
        assert_eq!(value("expression_vdb"), Some(-1.0e50));
    }

    #[test]
    fn ac_file_error_uses_akima_interpolation_and_extrapolation() {
        let file = "virtual://measure/ac-file-error.prn";
        let _ = crate::xspice::unregister_data_file(file);
        crate::xspice::register_data_file(
            file,
            "Index FREQ REF\n0 5 0.5\n1 15 1.5\n2 55 5.5\nEnd of Xyce(TM) Simulation\n",
        )
        .expect("register AC ERROR comparison table");
        let netlist = Netlist::parse(&format!(
            "AC file error interpolation\n\
             V1 out 0 AC 1\n\
             .ac lin 5 10 50\n\
             .measure ac fit ERROR VM(out) FILE=\"{file}\" INDEPVARCOL=1 DEPVARCOL=2\n\
             .end\n"
        ))
        .expect("AC ERROR deck parses");
        let point = |frequency, magnitude| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(magnitude, 0.0)],
            currents: Vec::new(),
        };
        let results = evaluate_ac_measurements(
            &netlist,
            &[
                point(10.0, 1.0),
                point(20.0, 2.0),
                point(30.0, 3.0),
                point(40.0, 4.0),
                point(50.0, 5.0),
            ],
        );

        assert_eq!(results.len(), 1);
        assert!(results[0].value.is_some_and(|value| value.abs() < 1.0e-14));
        assert!(results[0].passed);
        crate::xspice::unregister_data_file(file).expect("unregister AC ERROR table");
    }

    #[test]
    fn ac_equations_use_xyce_accessors_frequency_aliases_and_windows() {
        let netlist = Netlist::parse(
            "* continuous AC equations\n\
             V1 out 0 AC 1\n\
             .ac lin 2 10 20\n\
             .meas ac bare EQN {1+V(out)}\n\
             .meas ac mag EQN {1+VM(out)}\n\
             .meas ac real EQN {1+VR(out)}\n\
             .meas ac imag EQN {1+VI(out)}\n\
             .meas ac phase EQN {1+VP(out)}\n\
             .meas ac db EQN {1+VDB(out)}\n\
             .meas ac current EQN {1+IM(V1)}\n\
             .meas ac freq EQN {FREQ}\n\
             .meas ac hertz EQN {HERTZ}\n\
             .meas ac bounded EQN {VM(out)} FROM=20 TO=20\n\
             .meas ac invalid EQN {VM(out)} FROM=30 TO=40\n\
             .meas ac expravg AVG {1+VR(out)}\n\
             .end\n",
        )
        .expect("AC equations parse");
        let point = |frequency, voltage, current| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: vec!["V1".to_string()].into(),
            voltages: vec![voltage],
            currents: vec![current],
        };
        let sweep = vec![
            point(
                10.0,
                crate::Complex64::new(3.0, 4.0),
                crate::Complex64::new(0.0, -2.0),
            ),
            point(
                20.0,
                crate::Complex64::new(0.0, -2.0),
                crate::Complex64::new(3.0, 4.0),
            ),
        ];

        let traces =
            evaluate_ac_equation_measurements(&netlist, &sweep).expect("AC equations evaluate");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
        };

        assert_eq!(trace("bare").values, vec![4.0, 1.0]);
        assert_eq!(trace("mag").values, vec![6.0, 3.0]);
        assert_eq!(trace("real").values, vec![4.0, 1.0]);
        assert_eq!(trace("imag").values, vec![5.0, -1.0]);
        assert_eq!(
            trace("phase").values,
            vec![1.0 + 4.0_f64.atan2(3.0).to_degrees(), -89.0]
        );
        assert_eq!(
            trace("db").values,
            vec![1.0 + 20.0 * 5.0_f64.log10(), 1.0 + 20.0 * 2.0_f64.log10()]
        );
        assert_eq!(trace("current").values, vec![3.0, 6.0]);
        assert_eq!(trace("freq").values, vec![10.0, 20.0]);
        assert_eq!(trace("hertz").values, vec![10.0, 20.0]);
        assert_eq!(trace("bounded").values, vec![-1.0, 2.0]);
        assert!(!trace("invalid").initialized);
        assert_eq!(trace("invalid").values, vec![-1.0, -1.0]);

        let results = evaluate_ac_measurements(&netlist, &sweep);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named measurement result")
        };
        assert_eq!(result("mag").value, Some(3.0));
        assert_eq!(result("bounded").value, Some(2.0));
        assert_eq!(result("invalid").value, None);
        assert_eq!(result("expravg").value, Some(2.5));
    }

    #[test]
    fn ac_point_events_observe_prior_continuous_equation_measures() {
        let netlist = Netlist::parse(
            "* prior AC equation references\n\
             V1 out 0 AC 1\n\
             .ac lin 3 1 3\n\
             .measure ac forward_crossing WHEN level=-0.5\n\
             .measure ac forward_found FIND VM(out) WHEN level=-0.5\n\
             .measure ac level EQN {VM(out)}\n\
             .measure ac crossing WHEN level=0.1\n\
             .measure ac found FIND VM(out) WHEN level=0.1\n\
             .end\n",
        )
        .expect("AC equation reference deck parses");
        let point = |frequency, magnitude| AcResult {
            unlisted_labels: Default::default(),
            frequency,
            node_names: vec!["out".to_string()].into(),
            branch_names: Default::default(),
            voltages: vec![crate::Complex64::new(magnitude, 0.0)],
            currents: Vec::new(),
        };
        let sweep = vec![point(1.0, 0.0), point(2.0, 0.05), point(3.0, 0.15)];

        let results = evaluate_ac_measurements(&netlist, &sweep);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named AC measurement")
        };
        assert_eq!(result("forward_crossing").value, Some(1.5));
        assert_eq!(result("forward_found").value, Some(0.025));
        assert_eq!(result("level").value, Some(0.15));
        assert_eq!(result("crossing").value, Some(2.5));
        assert_eq!(result("found").value, Some(0.1));
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn measurement_units_native_producers_type_dc_axes_and_noise_inputs() {
        for (source, expected) in [("V1", "1"), ("I1", "ohm")] {
            let netlist = Netlist::parse(&format!("Unit sweep\n{source} out 0 0\nR1 out 0 1k\n.dc {source} 0 2 1\n.meas dc slope DERIV V(out) AT=1\n.end\n")).unwrap();
            let points = crate::Engine::default()
                .run_dc_sweep(&netlist, source, 0.0, 2.0, 1.0)
                .unwrap();
            let measured = evaluate_dc_measurements(&netlist, &points);
            assert!(measured[0].passed, "{:?}", measured[0]);
            let units = measured[0].units.as_ref().unwrap();
            assert_eq!(units.value.convert_value(1.0, expected).unwrap(), 1.0);
        }
        let netlist = Netlist::parse("Noise units\nV1 out 0 AC 1\nR1 out 0 1k\n.meas noise output FIND ONOISE AT=1\n.meas noise input FIND INOISE AT=1\n.meas noise level EQN {sqrt(INOISE)}\n.end\n").unwrap();
        for (quantity, symbol) in [
            (crate::analysis::noise::NoiseInputQuantity::Voltage, "V"),
            (crate::analysis::noise::NoiseInputQuantity::Current, "A"),
        ] {
            let mut point = noise_point(
                1.0,
                crate::Complex64::new(1.0, 0.0),
                crate::Complex64::new(0.0, 0.0),
            );
            point.input_quantity = Some(quantity);
            let measured = evaluate_noise_measurements(&netlist, &[point]);
            assert!(measured.iter().all(|result| result.passed), "{measured:?}");
            for (result, expected) in measured.iter().zip([
                "V^2/Hz".to_owned(),
                format!("{symbol}^2/Hz"),
                format!("{symbol}/sqrt(Hz)"),
            ]) {
                assert_eq!(
                    result
                        .units
                        .as_ref()
                        .unwrap()
                        .value
                        .convert_value(1.0, &expected)
                        .unwrap(),
                    1.0,
                    "{result:?}"
                );
            }
        }
    }

    fn noise_point(
        frequency: Value,
        voltage: crate::Complex64,
        current: crate::Complex64,
    ) -> crate::analysis::NoiseResult {
        crate::analysis::NoiseResult {
            input_quantity: None,
            frequency,
            output_noise_density: 4.0,
            input_referred_density: 9.0,
            input_gain_magnitude: 2.0 / 3.0,
            input_gain_squared: 4.0 / 9.0,
            contribution_catalog: Default::default(),
            mechanisms_unavailable: Default::default(),
            contributions: Vec::new(),
            node_names: vec!["out".to_string()].into(),
            branch_names: vec!["V1".to_string()].into(),
            voltages: vec![voltage],
            currents: vec![current],
        }
    }

    fn noise_point_with_contributions(
        frequency: Value,
        scale: Value,
    ) -> crate::analysis::NoiseResult {
        use crate::analysis::NoiseContribution;
        use crate::analysis::{NoiseSourceIdentity, NoiseSourceType};

        crate::analysis::NoiseResult {
            input_quantity: None,
            frequency,
            output_noise_density: 10.0 * scale,
            input_referred_density: 2.5 * scale,
            input_gain_magnitude: 2.0,
            input_gain_squared: 4.0,
            contribution_catalog: vec![
                NoiseSourceIdentity::device("R4"),
                NoiseSourceIdentity::mechanism("Q1", "IB"),
                NoiseSourceIdentity::mechanism("Q1", "FN"),
            ]
            .into(),
            mechanisms_unavailable: Default::default(),
            contributions: vec![
                NoiseContribution {
                    identity: NoiseSourceIdentity::device("r4"),
                    noise_type: NoiseSourceType::Thermal,
                    output_contribution: 4.0 * scale,
                    input_contribution: scale,
                    percentage: 0.0,
                },
                NoiseContribution {
                    identity: NoiseSourceIdentity::mechanism("Q1", "IB"),
                    noise_type: NoiseSourceType::Shot,
                    output_contribution: 2.0 * scale,
                    input_contribution: 0.5 * scale,
                    percentage: 0.0,
                },
                NoiseContribution {
                    identity: NoiseSourceIdentity::mechanism("q1", "ib"),
                    noise_type: NoiseSourceType::Shot,
                    output_contribution: 3.0 * scale,
                    input_contribution: 0.75 * scale,
                    percentage: 0.0,
                },
            ],
            node_names: Default::default(),
            branch_names: Default::default(),
            voltages: Vec::new(),
            currents: Vec::new(),
        }
    }

    #[test]
    fn noise_interface_aliases_cover_scalar_equation_and_continuous_paths() {
        let netlist = Netlist::parse(
            "NOISE interface measurement paths\n\
             X1 1 0 CELL\n\
             .SUBCKT CELL A B\n\
             R1 A B 1\n\
             .ENDS\n\
             .MEASURE NOISE real MAX V(X1:A)\n\
             .MEASURE NOISE magnitude MAX VM(X1:A)\n\
             .MEASURE NOISE equation EQN {V(X1:A)+VM(X1:A)}\n\
             .MEASURE NOISE groundDb MAX VDB(0)\n\
             .MEASURE NOISE_CONT crossing WHEN VR(X1:A)=2\n\
             .END\n",
        )
        .expect("NOISE interface deck parses");
        let mut first = noise_point(
            10.0,
            crate::Complex64::new(1.0, 0.0),
            crate::Complex64::new(0.0, 0.0),
        );
        first.node_names = vec!["1".to_string()].into();
        let mut second = noise_point(
            20.0,
            crate::Complex64::new(3.0, 4.0),
            crate::Complex64::new(0.0, 0.0),
        );
        second.node_names = vec!["1".to_string()].into();
        let sweep = vec![first, second];

        let traces = evaluate_noise_equation_measurements(&netlist, &sweep)
            .expect("NOISE interface equation evaluates");
        assert_eq!(traces[0].values, vec![2.0, 8.0]);

        let scalar = evaluate_noise_measurements(&netlist, &sweep);
        assert_eq!(
            scalar.iter().map(|result| result.value).collect::<Vec<_>>(),
            vec![Some(3.0), Some(5.0), Some(8.0), Some(Value::NEG_INFINITY)]
        );
        assert!(scalar.iter().all(|result| result.passed), "{scalar:?}");

        let continuous = evaluate_noise_continuous_measurements(&netlist, &sweep);
        assert_eq!(continuous.len(), 1);
        assert_eq!(continuous[0].failure, None);
        assert_eq!(continuous[0].records[0].event_axis, Some(15.0));
    }

    #[test]
    fn noise_series_exposes_complex_projections_and_noise_aliases() {
        let sweep = vec![
            noise_point(
                10.0,
                crate::Complex64::new(3.0, 4.0),
                crate::Complex64::new(0.0, -2.0),
            ),
            noise_point(
                20.0,
                crate::Complex64::new(0.0, -2.0),
                crate::Complex64::new(3.0, 4.0),
            ),
        ];

        let series = NoiseSweepSeries::from_sweep(&sweep)
            .expect("noise series is valid")
            .expect("non-empty noise sweep");
        let signals = series.signal_map();
        assert_eq!(signals["VM(out)"], &[5.0, 2.0]);
        assert_eq!(signals["VR(out)"], &[3.0, 0.0]);
        assert_eq!(signals["VI(out)"], &[4.0, -2.0]);
        assert_eq!(signals["VP(out)"][0], 4.0_f64.atan2(3.0).to_degrees());
        assert_eq!(signals["VDB(out)"][0], 20.0 * 5.0_f64.log10());
        assert_eq!(signals["IM(V1)"], &[2.0, 5.0]);
        assert_eq!(signals["IR(V1)"], &[0.0, 3.0]);
        assert_eq!(signals["II(V1)"], &[-2.0, 4.0]);
        assert_eq!(signals["IP(V1)"], &[-90.0, 4.0_f64.atan2(3.0).to_degrees()]);
        assert_eq!(
            signals["IDB(V1)"],
            &[20.0 * 2.0_f64.log10(), 20.0 * 5.0_f64.log10()]
        );
        assert_eq!(signals["ONOISE"], &[4.0, 4.0]);
        assert_eq!(signals["ONOISE_SPECTRUM"], &[4.0, 4.0]);
        assert_eq!(signals["INOISE"], &[9.0, 9.0]);
        assert_eq!(signals["INOISE_SPECTRUM"], &[9.0, 9.0]);
        assert_eq!(signals["HERTZ"], &[10.0, 20.0]);

        let equation_signals = series.equation_signal_map();
        assert_eq!(equation_signals["V(out)"], &[3.0, 0.0]);
        assert_eq!(equation_signals["I(V1)"], &[0.0, 3.0]);
    }

    #[test]
    fn noise_series_rejects_missing_node_values_instead_of_zero_filling() {
        let first = noise_point(
            10.0,
            crate::Complex64::new(1.0, 0.0),
            crate::Complex64::new(2.0, 0.0),
        );
        let mut malformed = noise_point(
            20.0,
            crate::Complex64::new(3.0, 0.0),
            crate::Complex64::new(4.0, 0.0),
        );
        malformed.voltages.clear();

        let error = NoiseSweepSeries::from_sweep(&[first, malformed])
            .err()
            .expect("a missing node value must be a schema error");
        assert_eq!(error.descriptor().code.as_str(), "result_schema_mismatch");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("typed result-schema detail was lost");
        };
        assert_eq!(detail.analysis_label, "NOISE");
        assert_eq!(detail.signal_family, "node voltages");
        assert_eq!(detail.expected_value_count, 1);
        assert_eq!(detail.actual_value_count, 0);
    }

    #[test]
    fn noise_series_exposes_dno_dni_device_and_mechanism_contributions() {
        let sweep = vec![
            noise_point_with_contributions(10.0, 1.0),
            noise_point_with_contributions(20.0, 2.0),
        ];
        let series = NoiseSweepSeries::from_sweep(&sweep)
            .expect("contribution catalogs remain stable")
            .expect("non-empty noise sweep");
        let signals = series.signal_map();

        assert_eq!(signals["DNO(R4)"], &[4.0, 8.0]);
        assert_eq!(signals["DNI(R4)"], &[1.0, 2.0]);
        assert_eq!(signals["DNO(Q1)"], &[5.0, 10.0]);
        assert_eq!(signals["DNI(Q1)"], &[1.25, 2.5]);
        assert_eq!(signals["DNO(Q1,IB)"], &[5.0, 10.0]);
        assert_eq!(signals["DNI(Q1,IB)"], &[1.25, 2.5]);
        assert_eq!(signals["DNO(Q1,FN)"], &[0.0, 0.0]);
        assert!(!signals.contains_key("DNO(R4,R4)"));
    }

    #[test]
    fn noise_measurements_bind_direct_braced_and_equation_dno_dni() {
        let netlist = Netlist::parse(
            "* noise contribution measures\n\
             .measure noise direct AVG DNI(r4)\n\
             .measure noise braced AVG {DNI(R4)}\n\
             .measure noise mechanism AVG {DNO(q1, ib)}\n\
             .measure noise equation EQN {DNO(Q1,IB)+DNI(q1,ib)}\n\
             .end\n",
        )
        .expect("noise contribution measurement deck parses");
        let sweep = vec![
            noise_point_with_contributions(10.0, 1.0),
            noise_point_with_contributions(20.0, 2.0),
        ];

        let results = evaluate_noise_measurements(&netlist, &sweep);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named noise measurement")
        };
        assert_eq!(result("direct").value, Some(1.5));
        assert_eq!(result("braced").value, Some(1.5));
        assert_eq!(result("mechanism").value, Some(7.5));
        assert_eq!(result("equation").value, Some(12.5));
        assert!(results.iter().all(|result| result.passed), "{results:#?}");
    }

    #[test]
    fn noise_measurements_resolve_hierarchical_contribution_spellings() {
        let netlist = Netlist::parse(
            "hierarchical noise contribution measures\n\
             .MEASURE NOISE direct AVG DNO(X1:R4)\n\
             .MEASURE NOISE equation EQN {DNO(X1:R4)+DNI(X1:R4)}\n\
             .END\n",
        )
        .expect("hierarchical noise measurement deck parses");
        let mut sweep = vec![
            noise_point_with_contributions(10.0, 1.0),
            noise_point_with_contributions(20.0, 2.0),
        ];
        for point in &mut sweep {
            for identity in std::sync::Arc::make_mut(&mut point.contribution_catalog) {
                identity.device = format!("X1.{}", identity.device);
            }
            for contribution in &mut point.contributions {
                contribution.identity.device = format!("X1.{}", contribution.identity.device);
            }
        }

        let results = evaluate_noise_measurements(&netlist, &sweep);

        assert_eq!(results[0].value, Some(6.0));
        assert_eq!(results[1].value, Some(10.0));
        assert!(results.iter().all(|result| result.passed), "{results:#?}");
    }

    #[test]
    fn noise_series_rejects_frequency_dependent_contribution_catalogs() {
        let mut changed = noise_point_with_contributions(20.0, 2.0);
        changed.contribution_catalog =
            changed.contribution_catalog[..changed.contribution_catalog.len() - 1].into();
        let error =
            NoiseSweepSeries::from_sweep(&[noise_point_with_contributions(10.0, 1.0), changed])
                .err()
                .expect("catalog mismatch must fail closed");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("catalog mismatch must retain typed schema detail");
        };
        assert_eq!(detail.analysis_label, "NOISE");
        assert_eq!(detail.signal_family, "noise contribution catalog");
        assert_eq!(
            detail.coordinate_label.as_deref(),
            Some("frequency point 1 (2.0000000000000000e1 Hz)")
        );
    }

    #[test]
    fn noise_equations_use_frequency_accessors_defaults_and_statement_order() {
        let netlist = Netlist::parse(
            "* continuous NOISE equations\n\
             .meas noise first EQN {VR(out)+FREQ}\n\
             .meas noise follows EQN {first+HERTZ}\n\
             .meas noise forward EQN {later+1}\n\
             .meas noise later EQN {FREQ}\n\
             .meas noise when_first WHEN first=16.5\n\
             .meas noise find_first FIND VM(out) WHEN first=16.5\n\
             .meas noise bounded EQN {VM(out)} FROM=20 TO=20\n\
             .meas noise invalid EQN {VM(out)} FROM=30 TO=40 DEFAULT_VAL=-9\n\
             .end\n",
        )
        .expect("NOISE equations parse");
        let sweep = vec![
            noise_point(
                10.0,
                crate::Complex64::new(3.0, 4.0),
                crate::Complex64::new(0.0, -2.0),
            ),
            noise_point(
                20.0,
                crate::Complex64::new(0.0, -2.0),
                crate::Complex64::new(3.0, 4.0),
            ),
        ];

        let traces = evaluate_noise_equation_measurements(&netlist, &sweep)
            .expect("NOISE equations evaluate");
        let trace = |name: &str| {
            traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
        };
        assert_eq!(trace("first").values, vec![13.0, 20.0]);
        assert_eq!(trace("follows").values, vec![23.0, 40.0]);
        assert_eq!(trace("forward").values, vec![0.0, 11.0]);
        assert_eq!(trace("later").values, vec![10.0, 20.0]);
        assert_eq!(trace("bounded").values, vec![-1.0, 2.0]);
        assert_eq!(trace("invalid").values, vec![-9.0, -9.0]);
        assert!(!trace("invalid").initialized);

        let results = evaluate_noise_measurements(&netlist, &sweep);
        let result = |name: &str| {
            results
                .iter()
                .find(|result| result.name.eq_ignore_ascii_case(name))
                .expect("named measurement result")
        };
        assert_eq!(result("follows").value, Some(40.0));
        assert_eq!(result("forward").value, Some(11.0));
        assert_eq!(result("when_first").value, Some(15.0));
        assert_eq!(result("find_first").value, Some(3.5));
        assert_eq!(result("bounded").value, Some(2.0));
        assert!(!result("invalid").passed);
        assert_eq!(result("invalid").value, None);
    }

    #[test]
    fn dc_series_uses_sweep_as_axis() {
        let mut point = SimulationResult::new(1, 0);
        point.node_voltages = vec![0.0, 2.5];
        point.node_names = vec!["0".to_string(), "out".to_string()];
        let sweep = vec![(0.0, point.clone()), (5.0, point)];

        let series = DcSweepSeries::from_sweep(&sweep)
            .expect("DC result schema is valid")
            .expect("non-empty sweep");
        assert_eq!(series.axis(), &[0.0, 5.0]);
        let signals = series.signal_map();
        assert!(signals.contains_key("TIME"));
        assert_eq!(signals["V(out)"], &[2.5, 2.5][..]);
    }

    #[test]
    fn dc_series_spells_device_lead_currents_as_xyce_operators() {
        let mut point = SimulationResult::new(1, 0);
        point.node_voltages = vec![0.0, 2.5];
        point.node_names = vec!["0".to_string(), "out".to_string()];
        point.push_dc_observable("Q1:ib".to_string(), -8.0e-6);
        point.push_dc_observable("X1:M2:id".to_string(), 3.0e-4);
        point.push_dc_observable("C1:ic".to_string(), 0.5);
        let sweep = vec![(0.0, point.clone()), (5.0, point)];

        let series = DcSweepSeries::from_sweep(&sweep)
            .expect("DC result schema is valid")
            .expect("non-empty sweep");
        let signals = series.signal_map();
        assert_eq!(signals["IB(Q1)"], &[-8.0e-6, -8.0e-6][..]);
        assert_eq!(signals["ID(X1:M2)"], &[3.0e-4, 3.0e-4][..]);
        assert!(!signals.contains_key("IC(C1)"));
    }

    #[test]
    fn dc_series_rejects_missing_node_values_instead_of_zero_filling() {
        let mut first = SimulationResult::new(1, 0);
        first.node_names = vec!["0".to_string(), "out".to_string()];
        first.node_voltages = vec![0.0, 1.0];
        let mut malformed = first.clone();
        malformed.node_voltages.pop();

        let error = DcSweepSeries::from_sweep(&[(0.0, first), (1.0, malformed)])
            .err()
            .expect("a missing node value must be a schema error");
        assert_eq!(error.descriptor().code.as_str(), "result_schema_mismatch");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("typed result-schema detail was lost");
        };
        assert_eq!(detail.analysis_label, "DC");
        assert_eq!(detail.signal_family, "node voltages");
        assert_eq!(detail.expected_value_count, 2);
        assert_eq!(detail.actual_value_count, 1);
        assert_eq!(
            detail.coordinate_label.as_deref(),
            Some("sweep point 1 (1.0000000000000000e0)")
        );
    }

    #[test]
    fn dc_series_rejects_changed_branch_schema_with_the_same_shape() {
        let mut first = SimulationResult::new(0, 1);
        first.branch_names = vec!["V1".to_string()];
        first.branch_currents = vec![1.0];
        let mut changed = first.clone();
        changed.branch_names[0] = "V2".to_string();

        let error = DcSweepSeries::from_sweep(&[(0.0, first), (1.0, changed)])
            .err()
            .expect("a renamed branch must be a schema error");
        let SimulationError::ResultSchemaMismatch(detail) = error else {
            panic!("typed result-schema detail was lost");
        };
        assert_eq!(detail.signal_family, "branch currents");
        assert_eq!(detail.expected_names, ["V1"]);
        assert_eq!(detail.actual_names, ["V2"]);
    }

    #[test]
    fn global_measure_default_overrides_equation_local_default() {
        let netlist = Netlist::parse(
            "global equation default\n\
             V1 out 0 0\n\
             .options measure default_val=-10\n\
             .dc V1 0 1 1\n\
             .measure dc outside EQN {V(out)} FROM=2 TO=3 DEFAULT_VAL=2\n\
             .end\n",
        )
        .expect("global measurement default deck parses");
        let sweep = [0.0, 1.0]
            .into_iter()
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, axis];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis, point)
            })
            .collect::<Vec<_>>();

        let traces =
            evaluate_dc_equation_measurements(&netlist, &sweep).expect("equation trace evaluates");
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].values, vec![-10.0, -10.0]);
        assert!(!traces[0].initialized);
    }

    #[test]
    fn programmatic_dc_sweeps_do_not_require_a_deck_dc_card() {
        let netlist = Netlist::parse(
            "OP-only DC measurement\n\
             V1 out 0 1\n\
             .op\n\
             .measure dc maximum MAX V(out)\n\
             .end\n",
        )
        .expect("OP-only measurement deck parses");
        let mut point = SimulationResult::new(1, 0);
        point.node_voltages = vec![0.0, 1.0];
        point.node_names = vec!["0".to_string(), "out".to_string()];

        let results = evaluate_dc_measurements(&netlist, &[(0.0, point)]);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].value, Some(1.0));
        assert!(results[0].passed);
    }

    #[test]
    fn dc_measurements_observe_point_local_parameter_contexts() {
        let netlist = Netlist::parse(
            "row-local parameters\n\
             .param P=0\n\
             V1 out 0 0\n\
             .dc V1 1 2 1\n\
             .measure dc average AVG {P}\n\
             .end\n",
        )
        .expect("parameter measurement deck parses");
        let sweep = [1.0, 2.0]
            .into_iter()
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, 0.0];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis, point)
            })
            .collect::<Vec<_>>();
        let contexts = [1.0, 2.0]
            .into_iter()
            .map(|value| {
                let mut params = netlist.params.clone();
                params.set("P", value);
                params
            })
            .collect::<Vec<_>>();

        let results = evaluate_dc_measurements_with_parameter_contexts(&netlist, &sweep, &contexts);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].value, Some(1.5));
        assert!(results[0].passed);
    }

    #[test]
    fn dc_continuous_measurements_observe_point_local_parameter_contexts() {
        let netlist = Netlist::parse(
            "DC continuous row-local parameters\n\
             .param P=0\n\
             V1 out 0 0\n\
             .dc V1 0 2 1\n\
             .meas dc_cont sampled FIND {P*2} WHEN V(out)=0 CROSS=1\n\
             .end\n",
        )
        .expect("DC_CONT parameter deck parses");
        let voltages = [-1.0, 1.0, -1.0];
        let sweep = voltages
            .into_iter()
            .enumerate()
            .map(|(axis, voltage)| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, voltage];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis as Value, point)
            })
            .collect::<Vec<_>>();
        let contexts = [1.0, 3.0, 5.0]
            .into_iter()
            .map(|value| {
                let mut params = netlist.params.clone();
                params.set("P", value);
                params
            })
            .collect::<Vec<_>>();

        let results = evaluate_dc_continuous_measurements_with_parameter_contexts(
            &netlist, &sweep, &contexts,
        );

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].failure, None);
        assert_eq!(
            results[0]
                .records
                .iter()
                .map(|record| (record.event_axis, record.value))
                .collect::<Vec<_>>(),
            vec![(Some(0.5), 4.0), (Some(1.5), 8.0)]
        );
    }

    #[test]
    fn dc_continuous_measurements_do_not_interpolate_across_nested_sweep_restarts() {
        let netlist = Netlist::parse(
            "nested DC continuous events\n\
             V1 out 0 0\n\
             V2 bias 0 0\n\
             .dc V1 0 2 1 V2 0 1 1\n\
             .meas dc_cont crossings WHEN V(out)=0 CROSS=1\n\
             .end\n",
        )
        .expect("nested DC_CONT deck parses");
        let sweep = [
            (0.0, -1.0),
            (1.0, 1.0),
            (2.0, 1.0),
            (0.0, -1.0),
            (1.0, 1.0),
            (2.0, 1.0),
        ]
        .into_iter()
        .map(|(axis, voltage)| {
            let mut point = SimulationResult::new(1, 0);
            point.node_voltages = vec![0.0, voltage];
            point.node_names = vec!["0".to_string(), "out".to_string()];
            (axis, point)
        })
        .collect::<Vec<_>>();

        let results = evaluate_dc_continuous_measurements(&netlist, &sweep);

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].failure, None);
        assert_eq!(
            results[0]
                .records
                .iter()
                .map(|record| record.value)
                .collect::<Vec<_>>(),
            vec![0.5, 0.5]
        );
    }

    #[test]
    fn dc_average_supports_differential_ground_and_reversed_decreasing_windows() {
        let netlist = Netlist::parse(
            "differential DC average\n\
             V1 out 0 0\n\
             .dc V1 3 1 -1\n\
             .meas dc reversed AVG V(GND,out) FROM=2 TO=1\n\
             .meas dc from_only AVG V(GND,out) FROM=2\n\
             .meas dc to_only AVG V(GND,out) TO=2\n\
             .end\n",
        )
        .expect("DC average parses");
        let sweep = (1..=3)
            .rev()
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, axis as Value];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis as Value, point)
            })
            .collect::<Vec<_>>();

        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].value, Some(-1.5));
        assert_eq!(results[1].value, Some(-1.5));
        assert_eq!(results[2].value, Some(-2.5));
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn dc_rms_uses_absolute_width_with_descending_one_sided_windows() {
        let netlist = Netlist::parse(
            "descending DC RMS\n\
             V1 out 0 0\n\
             .dc V1 3 1 -1\n\
             .meas dc all RMS V(out)\n\
             .meas dc from_only RMS V(out) FROM=2\n\
             .meas dc to_only RMS V(out) TO=2\n\
             .meas dc reversed RMS V(out) FROM=2 TO=3\n\
             .end\n",
        )
        .expect("DC RMS parses");
        let sweep = (1..=3)
            .rev()
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, axis as Value];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis as Value, point)
            })
            .collect::<Vec<_>>();

        let results = evaluate_dc_measurements(&netlist, &sweep);
        let expected = [
            4.5_f64.sqrt(),
            2.5_f64.sqrt(),
            6.5_f64.sqrt(),
            6.5_f64.sqrt(),
        ];
        for (result, expected) in results.iter().zip(expected) {
            assert_eq!(result.value, Some(expected));
            assert!(result.passed);
        }
    }

    #[test]
    fn dc_integration_preserves_requested_and_sweep_directions() {
        let netlist = Netlist::parse(
            "directional DC integration\n\
             V1 out 0 0\n\
             .dc V1 5 1 -1\n\
             .meas dc all INTEG V(out)\n\
             .meas dc from_only INTEG V(out) FROM=4\n\
             .meas dc to_only INTEG V(out) TO=3\n\
             .meas dc forward INTEG V(out) FROM=4 TO=2\n\
             .meas dc reverse INTEG V(out) FROM=2 TO=4\n\
             .end\n",
        )
        .expect("DC integration parses");
        let sweep = (1..=5)
            .rev()
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, axis as Value];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis as Value, point)
            })
            .collect::<Vec<_>>();

        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(
            results
                .iter()
                .map(|result| result.value)
                .collect::<Vec<_>>(),
            vec![Some(-12.0), Some(-7.5), Some(-8.0), Some(-6.0), Some(6.0)]
        );
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn dc_average_retains_state_across_secondary_sweep_cycles() {
        let netlist = Netlist::parse(
            "nested DC average\n\
             V1 out 0 0\n\
             V2 bias 0 0\n\
             .dc V1 3 1 -1 V2 0 1 1\n\
             .meas dc combined AVG V(out)\n\
             .end\n",
        )
        .expect("nested DC average parses");
        let sweep = [
            (3.0, 9.0),
            (2.0, 4.0),
            (1.0, 1.0),
            (3.0, 19.0),
            (2.0, 14.0),
            (1.0, 11.0),
        ]
        .into_iter()
        .map(|(axis, voltage)| {
            let mut point = SimulationResult::new(1, 0);
            point.node_voltages = vec![0.0, voltage];
            point.node_names = vec!["0".to_string(), "out".to_string()];
            (axis, point)
        })
        .collect::<Vec<_>>();

        // Each pass contributes its own curve: (9 + 29) / (2 + 2). The jump
        // from the end of one pass to the start of the next is not part of
        // either waveform, as in Xyce's AvgTest2DC gold.
        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].value, Some(9.5));
        assert!(results[0].passed);
    }

    #[test]
    fn nested_dc_live_aggregates_continue_but_events_respect_segment_barriers() {
        let netlist = Netlist::parse(
            "nested DC live state\n\
             V1 out 0 0\n\
             V2 bias 0 0\n\
             .dc V1 3 1 -1 V2 0 1 1\n\
             .measure dc combined AVG V(out)\n\
             .measure dc combined_live EQN combined\n\
             .measure dc barrier WHEN V(out)=10 DEFAULT_VAL=-7\n\
             .measure dc barrier_live EQN barrier\n\
             .end\n",
        )
        .expect("nested DC live-state deck parses");
        let sweep = [
            (3.0, 9.0),
            (2.0, 4.0),
            (1.0, 1.0),
            (3.0, 19.0),
            (2.0, 14.0),
            (1.0, 11.0),
        ]
        .into_iter()
        .map(|(axis, voltage)| {
            let mut point = SimulationResult::new(1, 0);
            point.node_voltages = vec![0.0, voltage];
            point.node_names = vec!["0".to_string(), "out".to_string()];
            (axis, point)
        })
        .collect::<Vec<_>>();

        let traces = evaluate_dc_equation_measurements(&netlist, &sweep)
            .expect("nested DC equation traces evaluate");
        let trace = |name: &str| {
            &traces
                .iter()
                .find(|trace| trace.name.eq_ignore_ascii_case(name))
                .expect("named trace")
                .values
        };
        let expected_average = [0.0, 6.5, 4.5, 4.5, 8.5, 9.5];
        for (actual, expected) in trace("combined_live").iter().zip(expected_average) {
            assert!(
                (actual - expected).abs() < 1.0e-12,
                "live {:?}",
                trace("combined_live")
            );
        }
        assert_eq!(trace("barrier_live"), &vec![-7.0; 6]);

        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results[0].value, Some(9.5));
        assert_eq!(results[1].value, Some(9.5));
        assert!(!results[2].passed, "barrier event must not bridge segments");
        assert_eq!(results[3].value, Some(-7.0));
    }

    #[test]
    fn live_extrema_match_windows_between_accepted_rows_in_both_directions() {
        for (start, stop) in [(-2., 2.), (2., -2.)] {
            let netlist = Netlist::parse(&format!(
                "live extrema\nV1 out 0 0\n.dc V1 {start} {stop} {}\n\
                 .meas dc low MIN V(out) FROM=-1 TO=1\n\
                 .meas dc high MAX V(out) FROM=-1 TO=1\n\
                 .meas dc span PP V(out) FROM=-1 TO=1\n\
                 .meas dc lo_live EQN low\n.meas dc hi_live EQN high\n\
                 .meas dc span_live EQN span\n.end\n",
                stop - start,
            ))
            .unwrap();
            let sweep = [start, stop].map(|x| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0., 2. * x];
                point.node_names = vec!["0".into(), "out".into()];
                (x, point)
            });
            let results = evaluate_dc_measurements(&netlist, &sweep);
            assert_eq!(results.len(), 6);
            for (result, expected) in results.iter().zip([-2., 2., 4., -2., 2., 4.]) {
                assert_eq!(
                    result.value,
                    Some(expected),
                    "{start} to {stop}: {result:?}"
                );
            }
        }
    }

    #[test]
    fn live_dc_average_cuts_window_edges_between_samples_like_the_result() {
        let netlist = Netlist::parse(
            "live windowed DC average\n\
             V1 out 0 0\n\
             .dc V1 0 3 1\n\
             .measure dc windowed AVG V(out) FROM=0.5 TO=2.5\n\
             .measure dc windowed_live EQN windowed\n\
             .end\n",
        )
        .expect("windowed live deck parses");
        let sweep = [(0.0, 0.0), (1.0, 1.0), (2.0, 4.0), (3.0, 9.0)]
            .into_iter()
            .map(|(axis, voltage)| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, voltage];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis, point)
            })
            .collect::<Vec<_>>();

        // (0.375 + 2.5 + 2.625) / 2: the window edges at 0.5 and 2.5 cut the
        // first and last intervals, which the live trace must count too.
        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results[0].value, Some(2.75));
        let traces = evaluate_dc_equation_measurements(&netlist, &sweep)
            .expect("windowed DC equation traces evaluate");
        let live = &traces
            .iter()
            .find(|trace| trace.name.eq_ignore_ascii_case("windowed_live"))
            .expect("live trace")
            .values;
        let last = *live.last().expect("live trace has rows");
        assert!((last - 2.75).abs() < 1.0e-12, "live {live:?}");
    }

    #[test]
    fn live_and_final_rms_interpolate_before_squaring_extreme_voltages() {
        let netlist = Netlist::parse(
            "clipped RMS\nV1 out 0 0\n.dc V1 0 1 1\n\
             .measure dc rms_out RMS V(out) FROM=0.25 TO=0.75\n\
             .measure dc trace EQN rms_out\n.end\n",
        )
        .unwrap();
        for peak in [1.0e308, 1.0e-300] {
            let sweep = [0., 1.].map(|x| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0., if x == 0. { -peak } else { peak }];
                point.node_names = vec!["0".into(), "out".into()];
                (x, point)
            });
            let results = evaluate_dc_measurements(&netlist, &sweep);
            assert_eq!(results.len(), 2);
            // The window endpoints are -peak/2 and peak/2. The RMS of
            // their trapezoidal weights is exactly peak/2.
            for result in results {
                assert!(
                    (result.value.unwrap() / peak - 0.5).abs() < 1e-14,
                    "{result:?}"
                );
            }
        }
    }

    #[test]
    fn opposite_large_voltages_give_finite_crossings_slopes_and_window_extrema() {
        let netlist = Netlist::parse(
            "DC measurements\nV1 out 0 0\n.dc V1 -2 2 4\n\
             .meas dc cross_x WHEN V(out)=0 RISE=1\n\
             .meas dc live EQN cross_x\n\
             .meas dc slope_x DERIV V(out) AT=0\n\
             .meas dc top MAX V(out) FROM=-1 TO=1\n\
             .meas dc bottom MIN V(out) FROM=-1 TO=1\n\
             .meas dc delay_x TRIG V(out) VAL=0 RISE=1 TARG V(out) VAL=5e307 RISE=1\n.end\n",
        )
        .unwrap();
        let sweep = [-2., 2.].map(|x| {
            let mut point = SimulationResult::new(1, 0);
            point.node_voltages = vec![0., x * 5e307];
            point.node_names = vec!["0".into(), "out".into()];
            (x, point)
        });
        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results.len(), 6);
        for (result, expected) in results.iter().zip([0., 0., 5e307, 5e307, -5e307, 1.]) {
            assert!(
                (result.value.unwrap() - expected).abs()
                    <= 1e-14_f64 * f64::max(1., expected.abs()),
                "{result:?}"
            );
        }
    }

    #[test]
    fn dc_find_at_interpolates_femtoampere_sweeps_in_both_directions() {
        for (start, stop) in [(0., 1e-14), (1e-14, 0.)] {
            let netlist = Netlist::parse(&format!(
                "Small bias\nI1 0 out 0\nR1 out 0 1e14\n.dc I1 {start:e} {stop:e} {:e}\n\
                 .measure dc mid FIND V(out) AT=5f\n.measure dc live EQN mid\n.end\n",
                stop - start,
            ))
            .unwrap();
            let sweep = [start, stop].map(|current| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0., current * 1e14];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (current, point)
            });
            let results = evaluate_dc_measurements(&netlist, &sweep);
            assert_eq!(results.len(), 2);
            for sample in results {
                assert!((sample.value.unwrap() - 0.5).abs() <= 1e-14, "{sample:?}");
            }
        }
    }

    #[test]
    fn dc_find_at_exact_later_segment_start_publishes_current_sample() {
        let netlist = Netlist::parse(
            "nested DC segment-start FIND\n\
             V1 out 0 0\n\
             V2 bias 0 0\n\
             .dc V1 0 1 1 V2 0 1 1\n\
             .measure dc sample FIND V(out) AT=2 DEFAULT_VAL=-7\n\
             .measure dc sample_live EQN sample\n\
             .measure dc near FIND V(out) AT=2.0000000000005 DEFAULT_VAL=-7\n\
             .measure dc near_live EQN near\n\
             .end\n",
        )
        .expect("nested DC segment-start FIND deck parses");
        let sweep = [(0.0, 10.0), (1.0, 11.0), (2.0, 20.0), (3.0, 21.0)]
            .into_iter()
            .map(|(axis, voltage)| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, voltage];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis, point)
            })
            .collect::<Vec<_>>();

        let traces = evaluate_dc_equation_measurements(&netlist, &sweep)
            .expect("nested DC segment-start FIND traces evaluate");
        assert_eq!(traces.len(), 2);
        assert_eq!(traces[0].values, vec![-7.0, -7.0, 20.0, 20.0]);
        assert_eq!(traces[1].values, vec![-7.0, -7.0, 20.0, 20.0]);

        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results[0].value, Some(20.0));
        assert_eq!(results[1].value, Some(20.0));
        assert_eq!(results[2].value, Some(20.0));
        assert_eq!(results[3].value, Some(20.0));
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn reversed_dc_windows_apply_to_live_extrema_and_statistics() {
        let netlist = Netlist::parse(
            "reversed DC live windows\n\
             V1 out 0 0\n\
             .dc V1 3 1 -1\n\
             .measure dc maximum MAX V(out) FROM=3 TO=2\n\
             .measure dc maximum_live EQN maximum\n\
             .measure dc average AVG V(out) FROM=3 TO=2\n\
             .measure dc average_live EQN average\n\
             .end\n",
        )
        .expect("reversed DC live-window deck parses");
        let sweep = [(3.0, 9.0), (2.0, 4.0), (1.0, 1.0)]
            .into_iter()
            .map(|(axis, voltage)| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, voltage];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis, point)
            })
            .collect::<Vec<_>>();

        let traces = evaluate_dc_equation_measurements(&netlist, &sweep)
            .expect("reversed DC live traces evaluate");
        assert_eq!(traces[0].values, vec![9.0, 9.0, 9.0]);
        assert_eq!(traces[1].values, vec![0.0, 6.5, 6.5]);
        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(results[0].value, Some(9.0));
        assert_eq!(results[2].value, Some(6.5));
    }

    #[test]
    fn dc_extrema_filter_every_repeated_descending_window_segment() {
        let netlist = Netlist::parse(
            "nested DC extrema\n\
             V1 out 0 0\n\
             V2 bias 0 0\n\
             .dc V1 3 1 -1 V2 0 1 1\n\
             .meas dc maximum MAX V(out) FROM=2 TO=3\n\
             .meas dc minimum MIN V(out) FROM=2 TO=3\n\
             .meas dc span PP V(out) FROM=2 TO=3\n\
             .end\n",
        )
        .expect("nested DC extrema parse");
        let sweep = [
            (3.0, 9.0),
            (2.0, 4.0),
            (1.0, 1.0),
            (3.0, 19.0),
            (2.0, 14.0),
            (1.0, 11.0),
        ]
        .into_iter()
        .map(|(axis, voltage)| {
            let mut point = SimulationResult::new(1, 0);
            point.node_voltages = vec![0.0, voltage];
            point.node_names = vec!["0".to_string(), "out".to_string()];
            (axis, point)
        })
        .collect::<Vec<_>>();

        let results = evaluate_dc_measurements(&netlist, &sweep);
        assert_eq!(
            results
                .iter()
                .map(|result| result.value)
                .collect::<Vec<_>>(),
            vec![Some(19.0), Some(4.0), Some(15.0)]
        );
        assert!(results.iter().all(|result| result.passed));
    }

    fn dc_equation_sweep() -> Vec<(Value, SimulationResult)> {
        (0..=4)
            .map(|axis| {
                let mut point = SimulationResult::new(1, 0);
                point.node_voltages = vec![0.0, axis as Value];
                point.node_names = vec!["0".to_string(), "out".to_string()];
                (axis as Value, point)
            })
            .collect()
    }

    #[test]
    fn dc_equations_use_zero_default_ordered_dependencies_and_held_values() {
        let netlist = Netlist::parse(
            "* continuous DC equations\n\
             V1 out 0 0\n\
             .dc V1 0 4 1\n\
             .meas dc bounded EQN {V(out)+1} FROM=3 TO=1\n\
             .meas dc derived EQN {bounded*2}\n\
             .end\n",
        )
        .expect("DC equations parse");

        let traces = evaluate_dc_equation_measurements(&netlist, &dc_equation_sweep())
            .expect("DC equations evaluate");

        assert_eq!(traces.len(), 2);
        assert_eq!(traces[0].name, "BOUNDED");
        assert_eq!(traces[0].values, vec![0.0, 2.0, 3.0, 4.0, 4.0]);
        assert!(traces[0].initialized);
        assert_eq!(traces[1].name, "DERIVED");
        assert_eq!(traces[1].values, vec![0.0, 4.0, 6.0, 8.0, 8.0]);

        let results = evaluate_dc_measurements(&netlist, &dc_equation_sweep());
        assert_eq!(results[0].value, Some(4.0));
        assert_eq!(results[1].value, Some(8.0));
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn dc_point_events_observe_equations_in_netlist_update_order() {
        let netlist = Netlist::parse(
            "DC equation visibility order\n\
             V1 out 0 0\n\
             .dc V1 0 4 1\n\
             .meas dc before WHEN tracked=2.5\n\
             .meas dc tracked EQN {V(out)}\n\
             .meas dc after WHEN tracked=2.5\n\
             .end\n",
        )
        .expect("ordered DC equation consumers parse");

        let results = evaluate_dc_measurements(&netlist, &dc_equation_sweep());

        assert_eq!(results[0].value, Some(3.5));
        assert_eq!(results[1].value, Some(4.0));
        assert_eq!(results[2].value, Some(2.5));
        assert!(results.iter().all(|result| result.passed));
    }

    #[test]
    fn nested_dc_boundaries_require_an_exact_unambiguous_sweep_shape() {
        let matching = Netlist::parse(
            "nested DC shape\n\
             V1 one 0 0\n\
             V2 two 0 0\n\
             .dc V1 0 2 1 V2 0 1 1\n\
             .end\n",
        )
        .expect("nested DC parses");
        assert_eq!(dc_primary_segment_starts(&matching, 6), vec![3]);
        assert!(dc_primary_segment_starts(&matching, 5).is_empty());

        let ambiguous = Netlist::parse(
            "ambiguous nested DC shapes\n\
             V1 one 0 0\n\
             V2 two 0 0\n\
             .dc V1 0 2 1 V2 0 1 1\n\
             .dc V1 0 1 1 V2 0 2 1\n\
             .end\n",
        )
        .expect("multiple nested DC analyses parse");
        assert!(dc_primary_segment_starts(&ambiguous, 6).is_empty());
    }

    #[test]
    fn dc_equations_ignore_time_delay_qualifiers() {
        let netlist = Netlist::parse(
            "* continuous DC equation default\n\
             V1 out 0 0\n\
             .dc V1 0 4 1\n\
             .meas dc delayed EQN {V(out)} TD=2 DEFAULT_VAL=-7\n\
             .end\n",
        )
        .expect("DC equation parses");

        let traces = evaluate_dc_equation_measurements(&netlist, &dc_equation_sweep())
            .expect("DC equation evaluates");

        assert_eq!(traces[0].values, vec![0.0, 1.0, 2.0, 3.0, 4.0]);
        assert!(traces[0].initialized);
    }

    #[test]
    fn dc_equations_orient_one_sided_windows_to_descending_sweeps() {
        let netlist = Netlist::parse(
            "descending DC equations\n\
             V1 out 0 0\n\
             .dc V1 4 0 -1\n\
             .meas dc from_only EQN {V(out)} FROM=2\n\
             .meas dc to_only EQN {V(out)} TO=2\n\
             .meas dc paired EQN {V(out)} FROM=3 TO=1\n\
             .end\n",
        )
        .expect("descending DC equations parse");
        let sweep = dc_equation_sweep().into_iter().rev().collect::<Vec<_>>();

        let traces = evaluate_dc_equation_measurements(&netlist, &sweep)
            .expect("descending DC equations evaluate");

        assert_eq!(traces[0].values, vec![0.0, 0.0, 2.0, 1.0, 0.0]);
        assert_eq!(traces[1].values, vec![4.0, 3.0, 2.0, 2.0, 2.0]);
        assert_eq!(traces[2].values, vec![0.0, 3.0, 2.0, 1.0, 1.0]);
        assert!(traces.iter().all(|trace| trace.initialized));
    }

    #[test]
    fn dc_equation_singleton_uses_declared_sweep_direction() {
        let netlist = Netlist::parse(
            "singleton descending DC equation\n\
             V1 out 0 0\n\
             .dc V1 1 1 -1\n\
             .meas dc bounded EQN {V(out)} FROM=2\n\
             .end\n",
        )
        .expect("singleton descending DC equation parses");
        let mut point = SimulationResult::new(1, 0);
        point.node_voltages = vec![0.0, 1.0];
        point.node_names = vec!["0".to_string(), "out".to_string()];

        let traces = evaluate_dc_equation_measurements(&netlist, &[(1.0, point)])
            .expect("singleton descending DC equation evaluates");

        assert_eq!(traces[0].values, vec![1.0]);
        assert!(traces[0].initialized);
    }

    #[test]
    fn dc_measure_goal_failure_preserves_contract() {
        let netlist = Netlist::parse(
            "measure goal\n\
             V1 in 0 10\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .dc V1 0 10 1\n\
             .meas dc vout MAX V(out) GOAL=4 TOL=0.1\n\
             .end\n",
        )
        .expect("aggregate .MEAS with GOAL/TOL parses");

        let mut low = SimulationResult::new(2, 0);
        low.node_voltages = vec![0.0, 0.0, 0.0];
        low.node_names = vec!["0".to_string(), "in".to_string(), "out".to_string()];

        let mut high = low.clone();
        high.node_voltages[2] = 5.0;

        let results = evaluate_dc_measurements(&netlist, &[(0.0, low), (10.0, high)]);

        assert_eq!(results.len(), 1);
        let result = &results[0];
        assert_eq!(result.name, "VOUT");
        assert_eq!(result.value, Some(5.0));
        assert_eq!(result.expected, Some(4.0));
        assert_eq!(result.tolerance, Some(0.1));
        assert!(!result.passed);
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|message| message.contains("GOAL"))
        );
    }

    #[test]
    fn dc_measure_goal_failure_preserves_contract_with_engine_sweep() {
        let netlist = Netlist::parse(
            "* dc measurement with failing goal\n\
             V1 in 0 10\n\
             R1 in out 1k\n\
             R2 out 0 1k\n\
             .dc V1 0 10 1\n\
             .meas dc vout MAX V(out) GOAL=4 TOL=0.1\n\
             .end\n",
        )
        .expect("aggregate .MEAS with GOAL/TOL parses");
        let engine = crate::Engine::default();
        let sweep = engine
            .run_dc_sweep(&netlist, "V1", 0.0, 10.0, 1.0)
            .expect("DC sweep runs");

        let results = evaluate_dc_measurements(&netlist, &sweep);

        assert_eq!(results.len(), 1);
        let result = &results[0];
        // ngspice-46 measures MAX v(out) = 5 exactly: its direct solve puts
        // no GMIN on the divider's node.
        assert_eq!(result.value, Some(5.0));
        assert_eq!(result.expected, Some(4.0));
        assert_eq!(result.tolerance, Some(0.1));
        assert!(!result.passed);
    }

    #[test]
    fn dc_error_functions_filter_the_measured_operand_and_ignore_weight() {
        let netlist = Netlist::parse(
            "DC relative error functions\n\
             V3 3 0 2.5\n\
             R3 3 0 1\n\
             V1 1 0 1\n\
             R1 1 2 1\n\
             R2 2 0 3\n\
             .dc V1 -5 5 1\n\
             .measure dc baseline ERR1 V(1) V(2) WEIGHT=9\n\
             .measure dc filtered ERR1 V(1) V(3) YMIN=2.5\n\
             .measure dc filtered_abs ERR2 V(1) V(3) IGNORE=2.5\n\
             .end\n",
        )
        .expect("DC ERR deck parses");
        let engine = crate::Engine::default();
        let sweep = engine
            .run_dc_sweep(&netlist, "V1", -5.0, 5.0, 1.0)
            .expect("DC ERR sweep runs");

        let results = evaluate_dc_measurements(&netlist, &sweep);

        assert!((results[0].value.expect("baseline ERR1") - 0.25).abs() < 1.0e-12);
        assert!(
            (results[1].value.expect("filtered ERR1") - 1.202091156338881).abs() < 1.0e-12,
            "unexpected filtered ERR1 result: {:?}",
            results[1]
        );
        assert!((results[2].value.expect("filtered ERR2") - 1.0).abs() < 1.0e-12);
    }
}
