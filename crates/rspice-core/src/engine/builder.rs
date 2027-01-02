//! Circuit builder - constructs CircuitData from Netlist
//!
//! This module handles the conversion from parsed netlist elements
//! to the runtime circuit representation.

use super::{Engine, JfetLevel2Model, SimulationError, SpiceDialect, extract_dc_value_with_limits};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::circuit::SourceExcitation;
use crate::circuit::{ResistorValues, SolutionDependentCapacitorSpec};
use crate::device::DistributedRlgc;
use crate::device::controlled::VoltageControlledNodes;
use crate::device::passive::CoupledWinding;
use crate::xspice::{AUTO_BRIDGE_PREFIX, CodeModelVectorParams};
use behavioral::{BehavioralResistorModel, BehavioralResistorPolicy};
use rspice_core_base::instance_param_reads::{InstanceParamReads, note_instance_param_read};

/// A model parameter the deck left as text: its name and the unresolved
/// expression or string literal that follows it.
type NamedTextParam = (String, String);
use crate::device::{Diode, DiodeLevel, JfetChannelModel, MosBodyJunctionModel};
use crate::netlist::expr::prepare_behavioral_expression;
use crate::netlist::{
    Element, ElementKind, FlattenerConfig, ParseError, ParseWithAbortError, SourceSpec,
    XYCE_DEFAULT_ZERO_RESISTANCE_TOL, XspiceAutoBridgeNodeHint, XspiceAutoBridgeTemplate,
    XspicePort, flatten_netlist_with_models, flatten_netlist_with_models_config_with_abort,
    flatten_netlist_with_parameter_direction, reduce_supernode_topology,
};
use crate::resource::{ResourceKind, ResourceLimitError, ResourceLimits};
use crate::{CircuitData, Netlist, Value};
#[cfg(feature = "veriloga")]
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(feature = "veriloga")]
use std::io::Read;
#[cfg(all(feature = "veriloga", not(target_arch = "wasm32")))]
use std::io::Write;
use std::path::Path;
#[cfg(feature = "veriloga")]
use std::path::PathBuf;
use std::sync::OnceLock;
#[cfg(feature = "veriloga")]
use std::sync::RwLock;
#[cfg(all(feature = "veriloga", not(target_arch = "wasm32")))]
use std::time::Duration;

pub(in crate::engine) mod bridge_files;
pub(in crate::engine) mod data_dependencies;
mod frequency_output;
mod ground_reference;
mod igbt;
mod isolated_parts;
mod lead_current_meters;
mod machine;
#[cfg(test)]
mod model_defaults_drift;
mod model_resolution;
mod model_safety;
mod model_tolerances;
pub(crate) use model_tolerances::{element_card, used_model_tolerances};
mod nport;
mod parameter_reference;
#[cfg(test)]
mod resistor_conditioning;
mod resistor_currents;
mod special_function;
mod template_cards;
mod terminal_probes;
mod variable_delay;

/// Case-insensitive lookup shared by K cards, nonlinear Core groups, and
/// periodic overlay checks. Reuse a single buffer for mixed-case references.
#[derive(Default)]
pub(super) struct WindingIndex {
    names: HashMap<String, Option<usize>>,
    key: String,
}

impl WindingIndex {
    pub(super) fn new(names: &[String]) -> Self {
        let mut index = HashMap::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            index
                .entry(name.to_ascii_uppercase())
                .and_modify(|entry| *entry = None)
                .or_insert(Some(i));
        }
        Self {
            names: index,
            key: String::new(),
        }
    }

    pub(super) fn find(&mut self, name: &str) -> Result<Option<usize>, SimulationError> {
        self.key.clear();
        self.key.push_str(name);
        self.key.make_ascii_uppercase();
        match self.names.get(&self.key) {
            Some(None) => Err(SimulationError::Circuit(format!(
                "magnetic coupling references non-unique inductor name '{name}'"
            ))),
            entry => Ok(entry.copied().flatten()),
        }
    }
}

use model_resolution::*;
pub use model_resolution::{
    ModelBinAxisRange, ModelBinCardGeometry, ModelBinCardInspection, ModelBinCoverageGap,
    ModelBinDecisions, ModelBinInspection, ModelBinInstanceInspection, ModelBinSelectionKind,
    ResolvedResistorParameters, XYCE_DEFAULT_CAPACITOR_AGE_DEGRADATION,
    validate_native_xyce_ltra_model_contract,
};
pub(in crate::engine) use model_resolution::{
    model_card_parameter, resolved_element_value_expression,
};
use template_cards::{Elaborated, Settled, TemplateCards, TemplateScope};
mod behavioral;
mod boundary_supply;
mod builtin_models;
mod code_model_translation;
mod electronic_load;
mod pspice_interfaces;
mod transmission_lines;
mod vector_inputs;
mod xspice_ports;
use behavioral::*;
use builtin_models::*;
use transmission_lines::*;
use xspice_ports::*;
#[cfg(feature = "veriloga")]
mod module_conduction;
#[cfg(feature = "veriloga")]
mod veriloga_cache;
#[cfg(feature = "veriloga")]
mod veriloga_record;
#[cfg(feature = "veriloga")]
mod veriloga_seal;
#[cfg(feature = "veriloga")]
pub mod veriloga_store;
#[cfg(feature = "veriloga")]
use veriloga_cache::normalize_model_key;
#[cfg(feature = "veriloga")]
pub use veriloga_cache::{
    HeldVerilogASources, InstalledProjectVerilogARuntime,
    ProjectVerilogAConnectionLibraryRegistration, ProjectVerilogARuntimeRegistration,
    ProjectVerilogASourceRegistration, VerilogACacheTelemetry,
    hold_installed_project_veriloga_runtimes, hold_project_veriloga_sources_for_session,
    register_precompiled_veriloga_model, register_precompiled_veriloga_model_with_dependencies,
    register_precompiled_veriloga_runtime_with_dependencies, veriloga_cache_telemetry,
};
#[cfg(feature = "veriloga")]
pub use veriloga_seal::{
    SealedVerilogAArtifact, open_sealed_veriloga_artifact, seal_veriloga_artifact,
};
#[cfg(feature = "veriloga")]
mod hdl_library_map;
#[cfg(feature = "veriloga")]
mod source_dependencies;
#[cfg(feature = "veriloga")]
mod veriloga_sources;

#[cfg(feature = "veriloga")]
mod connect_execution;
#[cfg(feature = "veriloga")]
mod connect_modules;
#[cfg(feature = "veriloga")]
mod hdl_external_paths;
#[cfg(feature = "veriloga")]
pub(super) mod hdl_spice_leaves;
#[cfg(feature = "veriloga")]
mod mixed_boundaries;
#[cfg(feature = "veriloga")]
mod mixed_modules;
#[cfg(feature = "veriloga")]
pub use mixed_modules::{BoundaryPortLayout, boundary_port_layout};
#[cfg(feature = "veriloga")]
mod real_converters;
#[cfg(feature = "veriloga")]
mod simprobes;
#[cfg(feature = "veriloga")]
mod veriloga_instances;
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
mod veriloga_terminal_meters;

#[cfg(feature = "veriloga")]
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum VerilogABindingPriority {
    FileStem,
    ModuleName,
    ExplicitAlias,
}

#[cfg(feature = "veriloga")]
struct VerilogAModelBinding {
    priority: VerilogABindingPriority,
    /// None means multiple differing artifacts claim this name at this priority.
    model: Option<veriloga_cache::CachedVerilogAModel>,
}

/// Where the deck asks for `name`, a quantity or a node as an error spells it:
/// the first `.PRINT`, `.PLOT` or measurement that reads it. A `.SAVE` card
/// keeps its place without the names it lists, so none is found for it.
fn place_of_request<'a>(
    netlist: &'a Netlist,
    name: &str,
) -> Option<&'a crate::netlist::NetlistSourceLocation> {
    use crate::netlist::{expression_device_values, measure_texts};
    let spelled = |text: &str| {
        text.split_whitespace()
            .collect::<String>()
            .replace(':', ".")
            .to_ascii_lowercase()
    };
    let name = spelled(name);
    let reads = |text: &str| {
        spelled(text) == name
            || expression_device_values(text)
                .any(|(device, value)| spelled(&format!("@{device}[{value}]")) == name)
    };
    netlist
        .output_requests
        .iter()
        .find(|request| {
            let measured = netlist.measurements.iter().filter(|measurement| {
                request
                    .name
                    .as_ref()
                    .is_some_and(|written| written.eq_ignore_ascii_case(&measurement.name))
            });
            request.operands.iter().any(|operand| reads(operand))
                || measured.flat_map(measure_texts).any(reads)
                || request.dependencies.iter().any(|read| {
                    spelled(&read.symbol) == name
                        || spelled(&format!("{}({})", read.operator, read.symbol)) == name
                })
        })
        .map(|request| &request.origin)
}

/// `error` of a build of `netlist`, leading with the file and line of the card
/// it is about. `part` is the part that was being built, or empty between
/// parts, when the error's words name the one they are about.
///
/// An element of the flattened deck carries no line, so its card is looked up
/// by its name now that there is an error to place.
fn at_its_card(error: SimulationError, part: &str, netlist: &Netlist) -> SimulationError {
    let placed = |text: String| {
        if crate::netlist::NetlistSourceLocation::leading(&text).is_some() {
            return text;
        }
        // Words that lead with a name in backquotes refuse one the run was
        // asked for. It is at the card that asks for it, and never at the card
        // of the part it looks inside.
        if let Some((asked, _)) = text.strip_prefix('`').and_then(|rest| rest.split_once('`')) {
            return match place_of_request(netlist, asked) {
                Some(card) => format!("{card}: {text}"),
                None => text,
            };
        }
        let quoted = || text.split('\'').skip(1).step_by(2);
        let (part, place) = if part.is_empty() {
            quoted().find_map(|name| Some((name, netlist.place_of_part(name)?)))
        } else {
            netlist.place_of_part(part).map(|place| (part, place))
        }
        .unzip();
        let part = part.unwrap_or_default();
        // An error of a model's own value is at the model's card, which the
        // part reads.
        let model = text
            .strip_prefix("Model '")
            .and_then(|_| netlist.place_of_model(quoted().next()?));
        let place = match model {
            Some(card) => crate::netlist::CardPlace {
                card,
                used_by: place.map(|place| (part.to_owned(), place.card)),
            },
            None => match place {
                Some(place) => place,
                None => return text,
            },
        };
        place.message(part, &text)
    };
    match error {
        SimulationError::Circuit(text) => SimulationError::Circuit(placed(text)),
        SimulationError::Netlist(text) => SimulationError::Netlist(placed(text)),
        SimulationError::BehavioralReference(mut error) => {
            error.card = netlist
                .place_of_part(&error.owner_name)
                .map(|place| Box::new(place.card));
            SimulationError::BehavioralReference(error)
        }
        error => error,
    }
}

/// Point an elaboration refusal of an instance at the card that wrote it,
/// when the site that raised it knew no narrower place: the element the
/// flattener hands the builder carries no line, so the flattener files the
/// card of each instance it leaves to the builder in `cards`.
fn at_instance_card(
    error: SimulationError,
    cards: &HashMap<String, crate::netlist::NetlistSourceLocation>,
) -> SimulationError {
    match error {
        SimulationError::Elaboration(mut refusal) if refusal.span.is_none() => {
            if let Some(card) = refusal
                .instance
                .as_deref()
                .and_then(|instance| cards.get(&instance.to_ascii_uppercase()))
            {
                refusal.span = Some(card.clone());
            }
            SimulationError::Elaboration(refusal)
        }
        other => other,
    }
}

/// Every refusal the analog Verilog-A X-card route raises, built once.
///
/// The mixed route has the same helper in `mixed_modules.rs`; the two agree
/// deliberately, because a deck author moving a module from one route to the
/// other by adding a process must not see the same mistake reported in a
/// different vocabulary.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn refuse_veriloga_instance(
    instance: &str,
    module: &str,
    kind: crate::ElaborationErrorKind,
    detail: impl Into<String>,
) -> SimulationError {
    crate::ElaborationError::new(kind, detail)
        .instance(instance)
        .module(module)
        .into()
}

/// Which binding step a compiled-model construction failure belongs to.
///
/// The runtime separates a rejected parameter value from a corrupt artifact
/// and from a backend that would not build, and those are three different
/// things to do next; everything else is the engine failing a step.
#[cfg(feature = "veriloga")]
fn veriloga_construction_kind(error: &rspice_veriloga::vm::VmError) -> crate::ElaborationErrorKind {
    use crate::ElaborationErrorKind as Kind;
    use rspice_veriloga::vm::VmError;
    match error {
        VmError::ParameterValue(_) => Kind::ParameterValue,
        VmError::InvalidModel(_) => Kind::CacheCorrupt,
        VmError::NativeJit(_) | VmError::WasmJit(_) => Kind::CompileRefusal,
        _ => Kind::Internal,
    }
}

/// The first thing validation found wrong with a compiled artifact.
#[cfg(feature = "veriloga")]
fn artifact_fault(found: &[rspice_veriloga::canonical_ir::IrDiagnostic]) -> String {
    let detail = found
        .first()
        .map_or("canonical artifact validation failed", |diagnostic| {
            diagnostic.message.as_str()
        });
    format!("canonical Verilog-A artifact failed integrity validation: {detail}")
}

/// What a Verilog-A instance's temperature key says, once the master has
/// declined to claim the name.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum VerilogAInstanceTemperature {
    /// `TEMP=` — this instance's operating temperature in Celsius, absolute.
    Absolute,
    /// `DTEMP=`/`TRISE=` — an offset from the circuit temperature, in kelvin.
    /// The two spellings are one parameter, as they are on a native VBIC
    /// (`model_policy::validate_bjt_instance_controls`).
    Offset,
}

/// The engine-owned temperature keys on a Verilog-A instance card.
///
/// A master that declares one of these names owns it: the value is an
/// ordinary parameter override and the engine applies no temperature of its
/// own — the same precedence the `m`/`$mfactor` carve-out has (pinned by
/// `model_declared_m_parameter_takes_precedence`), because a module that
/// models its own self-heating must not also be moved by the engine.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn veriloga_instance_temperature_key(
    name: &str,
    declares: &dyn Fn(&str) -> bool,
) -> Option<VerilogAInstanceTemperature> {
    let role = if name.eq_ignore_ascii_case("temp") {
        VerilogAInstanceTemperature::Absolute
    } else if name.eq_ignore_ascii_case("dtemp") || name.eq_ignore_ascii_case("trise") {
        VerilogAInstanceTemperature::Offset
    } else {
        return None;
    };
    (!declares(name)).then_some(role)
}

/// Resolve one Verilog-A instance's operating temperature, in kelvin.
///
/// An absolute `TEMP=` wins over an offset, which is the precedence
/// `model_resolution::resolve_passive_eval_context` gives a resistor and what
/// `branch_form_noise_honors_quiet_dtemp_and_absolute_temp_precedence` pins
/// for one. Two offset spellings that disagree are refused rather than
/// silently ordered: they are one parameter, so a card giving both has said
/// two things about it.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn veriloga_instance_temperature(
    instance: &str,
    module: &str,
    params: &[(String, crate::netlist::ParametricValue)],
    declares: &dyn Fn(&str) -> bool,
    context: &mut InstanceParameterContext<'_>,
    circuit_temperature_kelvin: f64,
) -> Result<f64, SimulationError> {
    let mut absolute: Option<f64> = None;
    let mut offset: Option<(&str, f64)> = None;
    for (name, value) in params {
        let Some(role) = veriloga_instance_temperature_key(name, declares) else {
            continue;
        };
        let resolved = veriloga_instance_numeric_value(instance, module, name, value, context)?;
        if !resolved.is_finite() {
            return Err(refuse_veriloga_instance(
                instance,
                module,
                crate::ElaborationErrorKind::ParameterValue,
                format!("instance temperature '{name}' must be finite, got {resolved}"),
            ));
        }
        match role {
            VerilogAInstanceTemperature::Absolute => {
                if absolute.is_some_and(|previous| previous != resolved) {
                    return Err(refuse_veriloga_instance(
                        instance,
                        module,
                        crate::ElaborationErrorKind::ParameterValue,
                        "the card sets TEMP twice with different values".to_owned(),
                    ));
                }
                absolute = Some(resolved);
            }
            VerilogAInstanceTemperature::Offset => {
                if let Some((previous_name, previous)) = offset
                    && previous != resolved
                {
                    return Err(refuse_veriloga_instance(
                        instance,
                        module,
                        crate::ElaborationErrorKind::ParameterValue,
                        format!(
                            "{} and {} are two spellings of one temperature offset and this card \
                             gives them different values ({previous} and {resolved})",
                            previous_name.to_ascii_uppercase(),
                            name.to_ascii_uppercase()
                        ),
                    ));
                }
                offset = Some((name, resolved));
            }
        }
    }
    Ok(match (absolute, offset) {
        (Some(celsius), _) => crate::constants::celsius_to_kelvin(celsius),
        (None, Some((_, offset))) => circuit_temperature_kelvin + offset,
        (None, None) => circuit_temperature_kelvin,
    })
}

/// One instance parameter's numeric value, evaluated the way every other
/// element's parameter expressions are.
///
/// An expression here is a deck expression, not a behavioral one: it may name
/// `.param`s, the temperature scalars and a statistical draw, and it may not
/// read circuit state, which is a solution-dependent quantity and not a value
/// an instance can be built with.
#[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
fn veriloga_instance_numeric_value(
    instance: &str,
    module: &str,
    name: &str,
    value: &crate::netlist::ParametricValue,
    context: &mut InstanceParameterContext<'_>,
) -> Result<Value, SimulationError> {
    match value {
        crate::netlist::ParametricValue::Resolved(value) => Ok(*value),
        crate::netlist::ParametricValue::Expression(expression) => {
            // A circuit probe, not every runtime quantity: `TEMPER` and `VT`
            // are values the instance is built *with*, and the context below
            // binds them. `V(...)`/`I(...)` are the solution itself.
            if crate::netlist::expr::parameter_expression_circuit_probe(expression).is_some() {
                return Err(refuse_veriloga_instance(
                    instance,
                    module,
                    crate::ElaborationErrorKind::ParameterValue,
                    format!(
                        "parameter '{name}' is built from circuit state ({expression}); an \
                         instance parameter is fixed when the instance is built"
                    ),
                ));
            }
            context
                .get()
                .evaluate_parameter_binding(expression)
                .map(|(value, _)| value.re)
                .map_err(|error| {
                    refuse_veriloga_instance(
                        instance,
                        module,
                        crate::ElaborationErrorKind::ParameterValue,
                        format!("parameter '{name}': {error}"),
                    )
                })
        }
        crate::netlist::ParametricValue::String(_)
        | crate::netlist::ParametricValue::StringExpression(_) => Err(refuse_veriloga_instance(
            instance,
            module,
            crate::ElaborationErrorKind::ParameterValue,
            format!("parameter '{name}' expects a numeric value, got string value"),
        )),
        crate::netlist::ParametricValue::Array(_) => Err(refuse_veriloga_instance(
            instance,
            module,
            crate::ElaborationErrorKind::ParameterValue,
            format!("parameter '{name}' expects a single numeric value, got an array"),
        )),
    }
}

#[cfg(feature = "veriloga")]
fn bind_veriloga_model(
    bindings: &mut HashMap<String, VerilogAModelBinding>,
    name: &str,
    priority: VerilogABindingPriority,
    model: &veriloga_cache::CachedVerilogAModel,
) -> Result<(), SimulationError> {
    use std::collections::hash_map::Entry;
    match bindings.entry(normalize_model_key(name)) {
        Entry::Vacant(slot) => {
            slot.insert(VerilogAModelBinding {
                priority,
                model: Some(model.clone()),
            });
        }
        Entry::Occupied(mut slot) => {
            let binding = slot.get_mut();
            if priority > binding.priority {
                binding.priority = priority;
                binding.model = Some(model.clone());
            } else if priority == binding.priority
                && let Some(previous) = &binding.model
                && !previous
                    .has_same_artifact(model)
                    .map_err(SimulationError::Netlist)?
            {
                // Keep ambiguity until a higher-priority binding
                // resolves it. Include order must never choose the device.
                binding.model = None;
            }
        }
    }
    Ok(())
}

/// The masters a deck names for itself: its subcircuits and what its
/// Verilog-A source directives declare.
fn deck_master_names(netlist: &Netlist) -> impl Iterator<Item = &str> {
    netlist
        .subcircuits
        .iter()
        .map(|subcircuit| subcircuit.name.as_str())
        .chain(
            netlist
                .veriloga_includes
                .iter()
                .flat_map(|include| include.declared_model_names()),
        )
}

/// An undefined-master refusal completed with the one of `candidates` the
/// master most likely misspells.
fn with_intended_master<'n>(
    refusal: SimulationError,
    master: &str,
    candidates: impl IntoIterator<Item = &'n str>,
) -> SimulationError {
    #[cfg(feature = "veriloga")]
    {
        // Masters match case-insensitively: compare normalized names and
        // give the definition as its source spells it.
        let names: BTreeMap<String, &str> = candidates
            .into_iter()
            .map(|name| (name.to_ascii_uppercase(), name))
            .collect();
        let intended = rspice_veriloga::preprocessor::closest_name(
            &master.to_ascii_uppercase(),
            names.keys().map(String::as_str),
        )
        .and_then(|closest| names.get(closest));
        if let (SimulationError::Netlist(message), Some(intended)) = (&refusal, intended) {
            // Before the instance that reads the card, where the message ends
            // with one.
            let (said, used_by) = message
                .find(" (used by ")
                .map_or((message.as_str(), ""), |at| message.split_at(at));
            return SimulationError::Netlist(format!(
                "{said} (did you mean '{intended}'?){used_by}"
            ));
        }
    }
    #[cfg(not(feature = "veriloga"))]
    let _ = (master, candidates.into_iter());
    refusal
}

mod geometry_scale;
mod model_policy;
pub(crate) use model_policy::BJT_MODEL_ALIAS_GROUPS;
pub use model_policy::native_instance_parameters;
pub(crate) use model_policy::without_repeated_topology_reports;
use model_policy::*;
pub use parameter_reference::{ModelParameterReference, model_parameter_reference};
mod advanced_mos;
mod version_metadata;
use advanced_mos::{
    Bsim3v3SharedModel, Bsim3v3SharedModelKey, Bsim4v8SharedModel, DeviceModelContext,
};
#[cfg(feature = "veriloga-builtins-base")]
mod generated_model_routing;
#[cfg(test)]
mod inventory_tests;
#[cfg(test)]
mod pwl_time_order_tests;
#[cfg(feature = "veriloga-builtins-base")]
use generated_model_routing::{
    GeneratedRoutingContext, try_route_generated_bjt_model, try_route_generated_diode_model,
    try_route_generated_mos_model, try_route_generated_resistor_model,
};

/// Whether a transient's stop time changes the shape of `circuit`, built
/// without one. Of everything a stop time changes, only a BJT's internal
/// nodes change the circuit's shape.
fn stop_time_reshapes(circuit: &CircuitData) -> bool {
    !circuit.bjts.devices.is_empty()
}

/// Whether a transient's stop time changes anything in `circuit`, built
/// without one: its shape, or the samples a TRNOISE or TRRANDOM source draws
/// over the run.
fn stop_time_changes(circuit: &CircuitData) -> bool {
    stop_time_reshapes(circuit)
        // A transient runs an N-port's realisation, which a circuit built
        // for another analysis does not carry.
        || circuit.nports.iter().any(|port| port.time_domain.is_none())
        || circuit
            .voltage_sources
            .source_specs
            .iter()
            .chain(&circuit.current_sources.source_specs)
            .flatten()
            .any(super::transient::noise::spec_contains_transient_random)
}

/// Records one elaboration's wall time into the run's phase timings when the
/// elaboration ends, whichever way it ends.
struct ElaborationTimer<'a> {
    timings: &'a crate::config::PhaseTimings,
    started: crate::time_compat::Instant,
}

impl<'a> ElaborationTimer<'a> {
    fn start(timings: &'a crate::config::PhaseTimings) -> Self {
        Self {
            timings,
            started: crate::time_compat::Instant::now(),
        }
    }
}

impl Drop for ElaborationTimer<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        self.timings.record(|record| {
            record.elaboration += elapsed;
            record.circuit_builds += 1;
        });
    }
}

#[inline]
fn check_build_abort(abort: &dyn AbortSignal) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        Err(SimulationError::Aborted)
    } else {
        Ok(())
    }
}

/// The names a runtime Verilog-A instance's solver unknowns take in the
/// circuit.
///
/// The compiled bytecode keeps only a count of internal nodes, because nothing
/// it executes needs a name; the names live in the canonical artifact the same
/// compilation produced. Branch sources carry their declaration name in the
/// compiled model itself.
#[cfg(feature = "veriloga")]
pub(super) struct VerilogAUnknownNames<'a> {
    /// One entry per internal node, in solver order. Empty when the artifact
    /// that carries the names is absent, which is when the positional spelling
    /// is used instead.
    pub(super) internal: &'a [String],
    /// One entry per branch unknown, in solver order; `None` for a source the
    /// module never named.
    pub(super) branches: &'a [Option<String>],
    /// The declared names of the trailing terminals the card leaves out, in
    /// terminal order. Each is a net of the instance's own, as the
    /// Verilog-AMS LRM makes an unconnected port's net, so it is named as an
    /// internal net is.
    pub(super) unconnected: &'a [String],
}

/// The `__` prefix the Verilog-A compiler reserves for the unknowns it
/// introduces itself.
#[cfg(feature = "veriloga")]
fn is_compiler_owned_name(name: &str) -> bool {
    name.starts_with("__")
}

/// A net name as the output layer compares it: case-insensitive, and with `:`
/// and `.` the same separator.
///
/// `.PRINT`/`.SAVE` already treat the two spellings as aliases (`netlist::ast`
/// folds them before matching a selection), so `x1:b` and `x1.b` select each
/// other and two unknowns that differ only there are one name to every reader
/// downstream.
#[cfg(feature = "veriloga")]
fn canonical_observable_name(name: &str) -> String {
    name.replace(':', ".").to_ascii_uppercase()
}

/// Every net the flattened deck authors, folded for that comparison.
#[cfg(feature = "veriloga")]
pub(super) fn authored_net_name_set(
    elements: &[crate::netlist::Element],
) -> std::collections::HashSet<String> {
    elements
        .iter()
        .flat_map(|element| element.nodes.iter())
        .map(|node| canonical_observable_name(node))
        .collect()
}

#[cfg(feature = "veriloga")]
impl VerilogAUnknownNames<'_> {
    /// Spectre names an instance's internal net `X1.inner`, and a workbench
    /// probes it by that name. The separator is the flattener's own
    /// (`FlattenerConfig::hierarchy_separator`, `.` by default), so a
    /// Verilog-A instance's internal net reads exactly like a
    /// subcircuit-internal net one level down.
    pub(super) fn internal_node(&self, instance: &str, index: usize) -> String {
        match self.internal.get(index) {
            Some(name) => format!("{instance}.{name}"),
            None => format!("{instance}.__int{}", index + 1),
        }
    }

    /// A terminal the card leaves out: `X1.t` for the `index`th of them.
    pub(super) fn unconnected_terminal(&self, instance: &str, index: usize) -> String {
        format!("{instance}.{}", self.unconnected[index])
    }

    /// And its branch currents `X1:b`, in the separate namespace Spectre gives
    /// them. A source the module never named has no name to take, so it keeps
    /// its ordinal.
    pub(super) fn branch_unknown(&self, instance: &str, index: usize) -> String {
        match self.branches.get(index).and_then(Option::as_ref) {
            Some(name) => format!("{instance}:{name}"),
            None => format!("{instance}:__br{}", index + 1),
        }
    }

    /// An internal node the module never named, or named as the compiler's
    /// own (`__flow_state0`), is a solver unknown and no net the user drew.
    fn internal_node_is_private(&self, index: usize) -> bool {
        self.internal
            .get(index)
            .is_none_or(|name| is_compiler_owned_name(name))
    }

    /// A branch current is a reportable current only when the module names
    /// its branch; the unnamed source of `V(out) <+ …` is the solver's.
    fn branch_unknown_kind(&self, index: usize) -> crate::solver::InstanceUnknown {
        match self.branches.get(index).and_then(Option::as_ref) {
            Some(name) if !is_compiler_owned_name(name) => {
                crate::solver::InstanceUnknown::BranchCurrent
            }
            _ => crate::solver::InstanceUnknown::Private,
        }
    }

    /// Refuse before any unknown is created, rather than letting
    /// `get_or_create_node` alias a module's own net onto a deck net that
    /// happens to be spelled the same way.
    pub(super) fn check_free(
        &self,
        instance: &str,
        internal_count: usize,
        branch_count: usize,
        authored: &std::collections::HashSet<String>,
        // The nets inside the design its SPICE leaves and hoisted ports
        // name: the deck authors them for the design, on purpose.
        design: &std::collections::HashSet<String>,
    ) -> Result<(), (crate::ElaborationErrorKind, String)> {
        let mut claimed: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        let candidates = (0..self.unconnected.len())
            .map(|index| {
                (
                    "unconnected terminal",
                    self.unconnected_terminal(instance, index),
                )
            })
            .chain(
                (0..internal_count)
                    .map(|index| ("internal node", self.internal_node(instance, index))),
            )
            .chain(
                (0..branch_count)
                    .map(|index| ("branch current", self.branch_unknown(instance, index))),
            );
        for (kind, candidate) in candidates {
            let canonical = canonical_observable_name(&candidate);
            if authored.contains(&canonical) && !design.contains(&canonical) {
                return Err((
                    crate::ElaborationErrorKind::NameCollision,
                    format!(
                        "the master's {kind} takes circuit net '{candidate}', which the deck \
                         already authors; rename the deck net or the module's own declaration"
                    ),
                ));
            }
            if let Some(previous) = claimed.insert(canonical, candidate.clone()) {
                return Err((
                    crate::ElaborationErrorKind::NameCollision,
                    format!(
                        "the master's {kind} takes circuit net '{candidate}', which this \
                         instance already uses for '{previous}'; rename the module's own \
                         declaration"
                    ),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(feature = "veriloga")]
fn bind_veriloga_solver_unknowns(
    circuit: &mut CircuitData,
    instance: &str,
    device: &mut rspice_veriloga::device::VerilogADevice,
    names: &VerilogAUnknownNames<'_>,
    artifact: Option<&rspice_veriloga::canonical_ir::CanonicalIrArtifact>,
) -> Result<(), String> {
    // Before the internal nodes, so the numbering follows the module's own
    // order, terminals first: the order a generated instance is built in.
    let unconnected: Vec<_> = (0..names.unconnected.len())
        .map(|index| circuit.get_or_create_node(&names.unconnected_terminal(instance, index)))
        .collect();
    if !unconnected.is_empty() {
        device
            .try_set_unconnected_terminal_indices(&unconnected)
            .map_err(|error| error.to_string())?;
    }
    let internal_nodes: Vec<_> = (0..device.num_internal_nodes())
        .map(|index| {
            let name = names.internal_node(instance, index);
            if names.internal_node_is_private(index) {
                circuit
                    .veriloga_instance_unknowns
                    .push((name.clone(), crate::solver::InstanceUnknown::Private));
            }
            circuit.get_or_create_node(&name)
        })
        .collect();
    if !internal_nodes.is_empty() {
        device
            .try_set_internal_node_indices(&internal_nodes)
            .map_err(|error| error.to_string())?;
    }
    if !names.internal.is_empty() {
        device
            .try_set_internal_node_names(
                names
                    .internal
                    .iter()
                    .map(|name| name.as_str().into())
                    .collect(),
            )
            .map_err(|error| error.to_string())?;
    }
    let branch_nodes: Vec<_> = (0..device.num_branch_unknowns())
        .map(|index| {
            let name = names.branch_unknown(instance, index);
            circuit
                .veriloga_instance_unknowns
                .push((name.clone(), names.branch_unknown_kind(index)));
            circuit.get_or_create_node(&name)
        })
        .collect();
    if !branch_nodes.is_empty() {
        device
            .try_set_branch_current_indices(&branch_nodes)
            .map_err(|error| error.to_string())?;
    }
    if let Some(artifact) = artifact {
        record_veriloga_potential_units(circuit, device, artifact, &internal_nodes);
    }
    circuit
        .non_electrical_state_nodes
        .extend(device.non_electrical_node_indices());
    // The instance owns its internal nodes and the nets of the terminals the
    // card left out: no final GMIN floor reaches them.
    let private: Vec<_> = unconnected
        .iter()
        .chain(&internal_nodes)
        .copied()
        .filter(|&node| node > 0)
        .collect();
    // How far its stamps reach into them, from the locations its programs
    // name rather than from any one evaluation. Matrix indices are zero-based.
    let locations: Vec<_> = device
        .mapped_jacobian_locations()
        .into_iter()
        .flatten()
        .chain(device.mapped_branch_incidence())
        .collect();
    let stamped_rows: std::collections::HashSet<_> =
        locations.iter().filter_map(|&(row, _)| row).collect();
    // A row counts at DC when an equation that is not a sum of `ddt()` terms
    // stamps into it. Without the canonical MIR to say which those are, every
    // stamped row counts.
    let dc_rows: Vec<_> =
        match artifact.and_then(|artifact| device.mapped_dc_equation_rows(artifact)) {
            Some(rows) => rows
                .into_iter()
                .filter(|row| stamped_rows.contains(row))
                .collect(),
            None => stamped_rows.iter().copied().collect(),
        };
    circuit.record_compact_model_stamp_reach(
        &private,
        dc_rows.into_iter().map(|row| row + 1),
        locations
            .iter()
            .filter_map(|&(_, col)| col.map(|col| col + 1)),
    );
    circuit.compact_model_private_nodes.extend(private);
    Ok(())
}

/// Record the nets the instance's ports and the nodes of its own whose
/// discipline gives a potential other than a voltage, with its units, so a
/// thermal net is listed in kelvin.
#[cfg(feature = "veriloga")]
fn record_veriloga_potential_units(
    circuit: &mut CircuitData,
    device: &rspice_veriloga::device::VerilogADevice,
    artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
    internal_nodes: &[crate::NodeId],
) {
    let ports = artifact
        .hir
        .ports
        .iter()
        .enumerate()
        .map(|(terminal, port)| (device.node_for_terminal(terminal), &port.potential_units));
    let internal = internal_nodes
        .iter()
        .zip(&artifact.hir.internal_nodes)
        .map(|(&node, declared)| (node, &declared.potential_units));
    for (node, units) in ports.chain(internal) {
        if let Some(units) = units {
            circuit.record_potential_units(node, units);
        }
    }
}

/// The internal-node names a cached compilation carries, or an empty list when
/// it carries none.
#[cfg(feature = "veriloga")]
pub(super) fn veriloga_internal_node_names(
    artifact: Option<&rspice_veriloga::canonical_ir::CanonicalIrArtifact>,
    expected: usize,
) -> Vec<String> {
    artifact
        .map(|artifact| {
            artifact
                .hir
                .internal_nodes
                .iter()
                .map(|node| node.name.to_string())
                .collect::<Vec<_>>()
        })
        .filter(|names| names.len() == expected)
        .unwrap_or_default()
}

/// The declaration name of each branch-current unknown, in solver order.
#[cfg(feature = "veriloga")]
pub(super) fn veriloga_branch_unknown_names(
    model: &rspice_veriloga::CompiledModel,
) -> Vec<Option<String>> {
    model
        .branch_sources
        .iter()
        .map(|source| source.declared_name.as_ref().map(|name| name.to_string()))
        .collect()
}

pub(super) fn map_build_parse_error(context: &str, error: ParseWithAbortError) -> SimulationError {
    match error {
        ParseWithAbortError::Aborted => SimulationError::Aborted,
        ParseWithAbortError::Parse(ParseError::ResourceLimit(error)) => {
            SimulationError::ResourceLimit(error)
        }
        // A refusal the grammar recognized keeps its capability category
        // across the parse/elaboration boundary instead of flattening into a
        // netlist error that reads like an authoring mistake.
        ParseWithAbortError::Parse(ParseError::UnsupportedCapability {
            origin,
            capability,
            instance,
            detail,
        }) => {
            let mut refusal =
                crate::engine::UnsupportedCapabilityError::new(capability, detail).at(origin);
            refusal.instance = instance;
            refusal.into()
        }
        // An error at a card leads with the card and says what is wrong
        // there; which step met it tells its reader nothing more.
        ParseWithAbortError::Parse(error @ ParseError::AtCard(_)) => {
            SimulationError::Netlist(error.to_string())
        }
        ParseWithAbortError::Parse(error) => {
            SimulationError::Netlist(format!("{context} error: {error}"))
        }
    }
}

/// The statistical coordinate a build draws at: the one the caller set, or
/// the trial the deck names.
///
/// A trial the deck names is drawn by its seed and number alone, never by the
/// temperature its deck is solved at: a Monte Carlo run draws trial 7 at every
/// corner it runs, and the corners compare sample for sample only when trial
/// 7 is the same draw at each of them.
fn spectre_statistical_coordinate_for_build(
    netlist: &Netlist,
) -> Option<crate::netlist::SpectreStatisticalCoordinate> {
    netlist.spectre_statistical_coordinate.clone().or_else(|| {
        let trial = netlist.spectre_statistics.trial?;
        Some(crate::netlist::SpectreStatisticalCoordinate {
            seed: trial.seed,
            monte_carlo_run: trial.run,
            temperature_celsius: TRIAL_COORDINATE_TEMPERATURE_CELSIUS,
            axes: Vec::new(),
            sampling: trial.sampling,
        })
    })
}

/// The temperature every trial a deck names is drawn at, whatever the
/// temperature its deck is solved at.
const TRIAL_COORDINATE_TEMPERATURE_CELSIUS: Value = 27.0;

fn statistical_expression_context(
    netlist: &Netlist,
    mismatch: &BTreeMap<String, Value>,
    temperature_kelvin: Value,
) -> Result<crate::netlist::ParamContext, SimulationError> {
    let mut context = netlist.params.clone();
    for (name, value) in mismatch {
        context.set(name, *value);
    }
    crate::netlist::expr::set_model_temperature_scalars(
        &mut context,
        crate::constants::kelvin_to_celsius(temperature_kelvin),
        netlist.options.tnom.unwrap_or(27.0),
    );
    context.set(
        "GMIN",
        netlist.options.gmin.unwrap_or(crate::constants::GMIN),
    );
    context
        .materialize_statistical_parameter_captures()
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "Spectre parameter capture could not be evaluated: {error}"
            ))
        })?;
    crate::netlist::expr::materialize_available_parameter_expressions(&mut context);
    Ok(context)
}

/// A parallel copy includes all of the owner's parasitics. Use the final
/// M once, after hierarchy, sweeps and statistical values are resolved.
/// In particular do not draw M again for each generated component.
fn bind_passive_copy_counts(
    elements: &mut [Element],
    abort: &dyn AbortSignal,
) -> Result<bool, SimulationError> {
    use crate::netlist::ElementProvenance;
    let mut helpers = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        if index.is_multiple_of(256) {
            check_build_abort(abort)?;
        }
        if let ElementProvenance::GeneratedPassiveHelper { owner, role } = &element.provenance {
            // Statistical values and sweep overrides can be assigned after
            // flattening. Check the final number before applying copy counts.
            role.is_present(owner, &element.kind)
                .map_err(SimulationError::ParameterDomain)?;
            helpers.push(index);
        }
    }
    if helpers.is_empty() {
        return Ok(false);
    }
    let mut owners = HashMap::new();
    for (index, element) in elements.iter().enumerate() {
        if index.is_multiple_of(256) {
            check_build_abort(abort)?;
        }
        if let ElementKind::Resistor {
            instance_params, ..
        }
        | ElementKind::Capacitor {
            instance_params, ..
        }
        | ElementKind::Inductor {
            instance_params, ..
        } = &element.kind
        {
            let m = instance_param(instance_params, &["M", "MULT"]);
            let temperature = ["TEMP", "DTEMP"]
                .into_iter()
                .find_map(|key| instance_param(instance_params, &[key]).map(|value| (key, value)));
            if m.is_some()
                || temperature.is_some()
                || instance_param(instance_params, &["NOISY"]).is_some()
            {
                owners.insert(element.name.to_ascii_uppercase(), (m, temperature));
            }
        }
    }
    for index in helpers {
        let helper = &mut elements[index];
        let resistor = matches!(helper.kind, ElementKind::Resistor { .. });
        if let ElementProvenance::GeneratedPassiveHelper { owner, .. } = &helper.provenance
            && let Some(&(m, temperature)) = owners.get(&owner.to_ascii_uppercase())
            && let ElementKind::Resistor {
                instance_params, ..
            }
            | ElementKind::Capacitor {
                instance_params, ..
            }
            | ElementKind::Inductor {
                instance_params, ..
            } = &mut helper.kind
        {
            // Discard the parser's NOISY hint on R/C/L helpers. Only
            // the final owner controls noise after a sweep. RF ports
            // aren't passive owners; retain their zero-K NOISY flag.
            instance_params.retain(|(key, _)| !key.eq_ignore_ascii_case("NOISY"));
            // Rser and Rpar dissipate at the owner's temperature. Keep
            // absolute TEMP distinct from DTEMP for noise-temperature sweeps.
            if resistor
                && let Some((key, value)) = temperature
                && instance_param(instance_params, &["TEMP", "DTEMP", "NOISETEMP"]).is_none()
            {
                instance_params.push((key.to_owned(), value));
            }
            if let Some(m) = m {
                upsert_numeric_parameter(instance_params, "M".to_owned(), m);
            }
        }
    }
    Ok(true)
}

fn upsert_numeric_parameter(parameters: &mut Vec<(String, Value)>, name: String, value: Value) {
    parameters.retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
    parameters.push((name, value));
}

fn resolve_statistical_deferred_parameters(
    numeric: &mut Vec<(String, Value)>,
    deferred: &mut Vec<(String, String)>,
    context: &crate::netlist::ParamContext,
    plan: &crate::netlist::SpectreStatisticsPlan,
    owner: &str,
) -> Result<(), SimulationError> {
    let mut retained = Vec::new();
    for (name, expression) in std::mem::take(deferred) {
        if !plan.references_parameter(&expression, context) {
            retained.push((name, expression));
            continue;
        }
        let value = crate::netlist::expr::eval_expression(&expression, context).map_err(|error| {
            SimulationError::Circuit(format!(
                "Spectre statistical expression for {owner} parameter '{name}' could not be resolved: {error}"
            ))
        })?;
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Spectre statistical expression for {owner} parameter '{name}' produced a non-finite value"
            )));
        }
        upsert_numeric_parameter(numeric, name, value);
    }
    *deferred = retained;
    Ok(())
}

fn resolve_statistical_scalar_expression(
    value: &mut Value,
    expression: &mut Option<String>,
    context: &crate::netlist::ParamContext,
    plan: &crate::netlist::SpectreStatisticsPlan,
    owner: &str,
) -> Result<(), SimulationError> {
    let Some(source) = expression.as_ref() else {
        return Ok(());
    };
    if !plan.references_parameter(source, context) {
        return Ok(());
    }
    let resolved = crate::netlist::expr::eval_expression(source, context).map_err(|error| {
        SimulationError::Circuit(format!(
            "Spectre statistical expression for {owner} could not be resolved: {error}"
        ))
    })?;
    if !resolved.is_finite() {
        return Err(SimulationError::Circuit(format!(
            "Spectre statistical expression for {owner} produced a non-finite value"
        )));
    }
    *value = resolved;
    *expression = None;
    Ok(())
}

fn materialize_statistical_element(
    element: &mut Element,
    context: &crate::netlist::ParamContext,
    plan: &crate::netlist::SpectreStatisticsPlan,
) -> Result<(), SimulationError> {
    let owner = element.name.clone();
    let mut replacement = None;
    match &mut element.kind {
        ElementKind::Resistor {
            value,
            value_expr,
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Capacitor {
            value,
            value_expr,
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Inductor {
            value,
            value_expr,
            instance_params,
            deferred_params,
            ..
        } => {
            resolve_statistical_scalar_expression(
                value,
                value_expr,
                context,
                plan,
                &format!("element '{owner}' value"),
            )?;
            resolve_statistical_deferred_parameters(
                instance_params,
                deferred_params,
                context,
                plan,
                &format!("element '{owner}'"),
            )?;
        }
        ElementKind::Diode {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Bjt {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Mosfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Jfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::Mesfet {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::XyceMemristor {
            instance_params,
            deferred_params,
            ..
        }
        | ElementKind::NPort {
            instance_params,
            deferred_params,
            ..
        } => resolve_statistical_deferred_parameters(
            instance_params,
            deferred_params,
            context,
            plan,
            &format!("element '{owner}'"),
        )?,
        ElementKind::Vcvs {
            gain, gain_expr, ..
        }
        | ElementKind::Cccs {
            gain, gain_expr, ..
        } => resolve_statistical_scalar_expression(
            gain,
            gain_expr,
            context,
            plan,
            &format!("element '{owner}' gain"),
        )?,
        ElementKind::Vccs {
            transconductance,
            transconductance_expr,
            ..
        } => resolve_statistical_scalar_expression(
            transconductance,
            transconductance_expr,
            context,
            plan,
            &format!("element '{owner}' transconductance"),
        )?,
        ElementKind::Ccvs {
            transresistance,
            transresistance_expr,
            ..
        } => resolve_statistical_scalar_expression(
            transresistance,
            transresistance_expr,
            context,
            plan,
            &format!("element '{owner}' transresistance"),
        )?,
        ElementKind::BehavioralVoltage { expression, .. }
        | ElementKind::BehavioralCurrent { expression, .. }
        | ElementKind::GenericSwitch {
            control_expression: expression,
            ..
        } if plan.references_parameter(expression, context) => {
            *expression = prepare_behavioral_expression(expression, context).map_err(|error| {
                SimulationError::Circuit(format!(
                    "Spectre statistical expression for element '{owner}' could not be prepared: {error}"
                ))
            })?;
        }
        ElementKind::VoltageSourceDeferred(source)
            if plan.references_parameter(source, context) =>
        {
            let spec = crate::netlist::parse_source_spec_text(source, 0, context).map_err(|error| {
                SimulationError::Circuit(format!(
                    "Spectre statistical source expression for element '{owner}' could not be materialized: {error}"
                ))
            })?;
            replacement = Some(ElementKind::VoltageSource(spec));
        }
        ElementKind::CurrentSourceDeferred(source)
            if plan.references_parameter(source, context) =>
        {
            let spec = crate::netlist::parse_source_spec_text(source, 0, context).map_err(|error| {
                SimulationError::Circuit(format!(
                    "Spectre statistical source expression for element '{owner}' could not be materialized: {error}"
                ))
            })?;
            replacement = Some(ElementKind::CurrentSource(spec));
        }
        _ => {}
    }
    if let Some(replacement) = replacement {
        element.kind = replacement;
    }
    crate::netlist::materialize_passive_initial_condition(element)
        .map_err(|error| map_build_parse_error("statistical initial condition", error.into()))?;
    Ok(())
}

/// A Run Set trial enters through the deck's trial directive, not the batch
/// driver. Each part already has one independent deck parameter. Sample it
/// once before flattening, so a shared master never shares a draw. Sampling
/// separately preserves the process sampler's dimensions and correlations.
fn trial_tolerances(
    netlist: &Netlist,
) -> Result<crate::netlist::SpectreStatisticsPlan, SimulationError> {
    use crate::netlist::{
        PartToleranceDistribution, SpectreDistribution, SpectreSpread, SpectreStatisticsPlan,
        SpectreVariation, SpectreVariationScope,
    };
    let mut plan = SpectreStatisticsPlan::default();
    if netlist.spectre_statistical_coordinate.is_some()
        || !netlist
            .spectre_statistics
            .trial
            .is_some_and(|trial| trial.mismatch)
    {
        return Ok(plan);
    }
    for part in netlist
        .options
        .part_tolerances
        .iter()
        .filter(|part| part.relative > 0.0)
    {
        if netlist
            .spectre_statistics
            .variations
            .iter()
            .any(|v| v.parameter.eq_ignore_ascii_case(&part.parameter))
        {
            return Err(SimulationError::Circuit(format!(
                "{} has both a .TOLERANCE and a statistical variation",
                part.parameter
            )));
        }
        let percent = part.relative * 100.0;
        let (distribution, spread) = match part.distribution {
            PartToleranceDistribution::Gaussian { sigmas } => (
                SpectreDistribution::Gaussian,
                SpectreSpread::StandardDeviation((percent / sigmas).to_string()),
            ),
            PartToleranceDistribution::Uniform => (
                SpectreDistribution::Uniform,
                SpectreSpread::HalfRange(percent.to_string()),
            ),
        };
        plan.variations.push(SpectreVariation {
            line: 0,
            scope: SpectreVariationScope::Process,
            parameter: part.parameter.clone(),
            distribution,
            spread,
            percent: true,
            bounds: None,
        });
    }
    Ok(plan)
}

/// Record what a trial's process sampler drew, for a trial that records.
fn record_process_draws(
    netlist: &Netlist,
    drawn: &BTreeMap<String, Value>,
) -> Result<(), SimulationError> {
    if !crate::statistical_draws::is_recording() {
        return Ok(());
    }
    let quantities = netlist
        .spectre_statistics
        .varied_quantities(
            crate::netlist::SpectreVariationScope::Process,
            &netlist.params,
            &BTreeMap::new(),
        )
        .map_err(|error| SimulationError::Circuit(error.to_string()))?;
    let parts: BTreeMap<_, _> = netlist
        .options
        .part_tolerances
        .iter()
        .filter(|part| part.relative > 0.0)
        .map(|part| (part.parameter.as_str(), part))
        .collect();
    for (variable, quantity) in quantities {
        if let Some(&value) = drawn.get(&variable) {
            let (quantity, scale) = match parts.get(variable.as_str()) {
                Some(part) => part.recorded_quantity(quantity),
                None => (quantity, 1.0),
            };
            crate::statistical_draws::record(|| crate::statistical_draws::Draw {
                quantity,
                value: value * scale,
            });
        }
    }
    Ok(())
}

/// `expression`, the value of the element `name` that follows the temperature
/// or the circuit, with its random values drawn, once for the element. `None`
/// when it has none.
fn drawn_value_expression(
    netlist: &Netlist,
    name: &str,
    expression: &str,
    abort: &dyn AbortSignal,
) -> Result<Option<String>, SimulationError> {
    use crate::netlist::expr::{BehavioralPreparationError, draw_random_calls};
    draw_random_calls(expression, &base_eval_context(netlist), abort).map_err(|error| match error {
        BehavioralPreparationError::Aborted => SimulationError::from_abort(abort),
        BehavioralPreparationError::Semantic(error) => {
            SimulationError::Circuit(format!("The value of {name} could not be drawn: {error}"))
        }
    })
}

/// The statistical expressions an element states for itself: its value,
/// gain or behavioural expression, deferred instance parameters and source.
pub(super) fn element_statistical_expressions(kind: &ElementKind) -> Vec<&str> {
    fn deferred(deferred: &[(String, String)]) -> Vec<&str> {
        deferred
            .iter()
            .map(|(_, expression)| expression.as_str())
            .collect()
    }
    match kind {
        ElementKind::Resistor {
            value_expr,
            deferred_params,
            ..
        }
        | ElementKind::Capacitor {
            value_expr,
            deferred_params,
            ..
        }
        | ElementKind::Inductor {
            value_expr,
            deferred_params,
            ..
        } => value_expr
            .as_deref()
            .into_iter()
            .chain(deferred(deferred_params))
            .collect(),
        ElementKind::Diode {
            deferred_params, ..
        }
        | ElementKind::Bjt {
            deferred_params, ..
        }
        | ElementKind::Mosfet {
            deferred_params, ..
        }
        | ElementKind::Jfet {
            deferred_params, ..
        }
        | ElementKind::Mesfet {
            deferred_params, ..
        }
        | ElementKind::XyceMemristor {
            deferred_params, ..
        }
        | ElementKind::NPort {
            deferred_params, ..
        } => deferred(deferred_params),
        ElementKind::Vcvs { gain_expr, .. } | ElementKind::Cccs { gain_expr, .. } => {
            gain_expr.as_deref().into_iter().collect()
        }
        ElementKind::Vccs {
            transconductance_expr,
            ..
        } => transconductance_expr.as_deref().into_iter().collect(),
        ElementKind::Ccvs {
            transresistance_expr,
            ..
        } => transresistance_expr.as_deref().into_iter().collect(),
        ElementKind::BehavioralVoltage { expression, .. }
        | ElementKind::BehavioralCurrent { expression, .. }
        | ElementKind::GenericSwitch {
            control_expression: expression,
            ..
        } => vec![expression.as_str()],
        ElementKind::VoltageSourceDeferred(source) | ElementKind::CurrentSourceDeferred(source) => {
            vec![source.as_str()]
        }
        _ => Vec::new(),
    }
}

/// Whether `element` reads statistical variable `variable`: through one of
/// its own expressions, or through a parameter of its model card.
fn element_reads_variable(
    element: &Element,
    model: Option<&crate::netlist::ModelDef>,
    variable: &str,
    context: &crate::netlist::ParamContext,
) -> bool {
    let reads = |expression: &str| {
        context.expression_references_parameters(expression, |identifier| {
            identifier.eq_ignore_ascii_case(variable)
        })
    };
    element_statistical_expressions(&element.kind)
        .into_iter()
        .chain(
            model
                .into_iter()
                .flat_map(|model| model.expr_params.iter())
                .map(|(_, expression)| expression.as_str()),
        )
        .any(reads)
}

/// The mismatch variables each mismatch scope of a flattened design reads.
///
/// A scope reads a variable when one of its elements does, by
/// [`element_reads_variable`]'s rule: through its own expressions, its model
/// card, a function they call, or a design parameter that captures the
/// variable. That is the rule the draw recorder applies, and it inspects every
/// expression the materializer resolves, so a scope missing from a variable's
/// readers is one the variable has no path to. `netlist` carries the models
/// the elements name, the flattener's scoped models among them. Scopes are
/// keyed by their canonical (upper-case) name; one that reads nothing is
/// absent.
pub(crate) fn spectre_mismatch_reads(
    netlist: &Netlist,
    elements: &[Element],
    variables: &[String],
    temperature_kelvin: Value,
    abort: &dyn AbortSignal,
) -> Result<BTreeMap<String, BTreeSet<String>>, SimulationError> {
    let context = statistical_expression_context(netlist, &BTreeMap::new(), temperature_kelvin)?;
    let mut reads = BTreeMap::<String, BTreeSet<String>>::new();
    for element in elements {
        check_build_abort(abort)?;
        let scope = spectre_mismatch_identity(&element.name).to_ascii_uppercase();
        let model = element_model_name(&element.kind).and_then(|name| {
            netlist
                .models
                .iter()
                .rev()
                .find(|model| model.name.eq_ignore_ascii_case(name))
        });
        for variable in variables {
            let known = reads
                .get(&scope)
                .is_some_and(|read| read.contains(variable));
            if !known && element_reads_variable(element, model, variable, &context) {
                reads
                    .entry(scope.clone())
                    .or_default()
                    .insert(variable.clone());
            }
        }
    }
    Ok(reads)
}

/// The model card an element names, as the deck names it.
pub(super) fn element_model_name(kind: &ElementKind) -> Option<&str> {
    match kind {
        ElementKind::Resistor { model, .. }
        | ElementKind::Capacitor { model, .. }
        | ElementKind::Inductor { model, .. }
        | ElementKind::TransmissionLine { model, .. }
        | ElementKind::NPort { model, .. }
        | ElementKind::Coupling { model, .. } => model.as_deref(),
        ElementKind::JilesAthertonInductor { model, .. }
        | ElementKind::Diode { model, .. }
        | ElementKind::Bjt { model, .. }
        | ElementKind::Mosfet { model, .. }
        | ElementKind::Jfet { model, .. }
        | ElementKind::Mesfet { model, .. }
        | ElementKind::XyceMemristor { model, .. }
        | ElementKind::VSwitch { model, .. }
        | ElementKind::ISwitch { model, .. }
        | ElementKind::GenericSwitch { model, .. } => Some(model),
        _ => None,
    }
}

fn element_model_name_mut(kind: &mut ElementKind) -> Option<&mut String> {
    match kind {
        ElementKind::Resistor { model, .. }
        | ElementKind::Capacitor { model, .. }
        | ElementKind::Inductor { model, .. }
        | ElementKind::TransmissionLine { model, .. }
        | ElementKind::NPort { model, .. }
        | ElementKind::Coupling { model, .. } => model.as_mut(),
        ElementKind::JilesAthertonInductor { model, .. }
        | ElementKind::Diode { model, .. }
        | ElementKind::Bjt { model, .. }
        | ElementKind::Mosfet { model, .. }
        | ElementKind::Jfet { model, .. }
        | ElementKind::Mesfet { model, .. }
        | ElementKind::XyceMemristor { model, .. }
        | ElementKind::VSwitch { model, .. }
        | ElementKind::ISwitch { model, .. }
        | ElementKind::GenericSwitch { model, .. } => Some(model),
        _ => None,
    }
}

fn model_depends_on_statistics(
    model: &crate::netlist::ModelDef,
    plan: &crate::netlist::SpectreStatisticsPlan,
    context: &crate::netlist::ParamContext,
) -> bool {
    let mut affected = plan
        .variations
        .iter()
        .map(|variation| variation.parameter.to_ascii_uppercase())
        .collect::<BTreeSet<_>>();
    let mut changed = true;
    while changed {
        changed = false;
        for (name, expression) in &model.expr_params {
            if context.expression_references_parameters(expression, |identifier| {
                affected.contains(&identifier.to_ascii_uppercase())
            }) && affected.insert(name.to_ascii_uppercase())
            {
                changed = true;
            }
        }
    }
    model
        .expr_params
        .iter()
        .any(|(name, _)| affected.contains(&name.to_ascii_uppercase()))
}

fn materialize_statistical_model(
    model: &crate::netlist::ModelDef,
    context: &crate::netlist::ParamContext,
    generated_name: String,
) -> Result<crate::netlist::ModelDef, SimulationError> {
    let mut materialized = model.clone();
    materialized.name = generated_name;
    let mut evaluation = context.clone();
    for (name, value) in &materialized.params {
        evaluation.set(name, *value);
    }
    let mut pending = std::mem::take(&mut materialized.expr_params);
    loop {
        let mut retained = Vec::new();
        let mut progressed = false;
        for (name, expression) in pending {
            match crate::netlist::expr::eval_expression(&expression, &evaluation) {
                Ok(value) if value.is_finite() => {
                    upsert_numeric_parameter(&mut materialized.params, name.clone(), value);
                    evaluation.set(&name, value);
                    progressed = true;
                }
                _ => retained.push((name, expression)),
            }
        }
        pending = retained;
        if pending.is_empty() || !progressed {
            break;
        }
    }
    materialized.expr_params = pending;
    Ok(materialized)
}

/// The mismatch scope one flattened element belongs to.
///
/// Spectre mismatch variables belong to the concrete subcircuit instance, so
/// all primitive elements inside that instance share one draw. A top-level
/// primitive is its own instance scope. `.DCMATCH` enumerates contributors by
/// the same rule, which is why it lives here rather than inline.
pub(crate) fn spectre_mismatch_identity(element_name: &str) -> &str {
    element_name
        .rsplit_once('.')
        .map_or(element_name, |(parent, _)| parent)
}

fn materialize_spectre_statistics_after_flattening(
    netlist: &mut Netlist,
    elements: &mut [Element],
    process: &BTreeMap<String, Value>,
    coordinate: Option<&crate::netlist::SpectreStatisticalCoordinate>,
    temperature_kelvin: Value,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    check_build_abort(abort)?;
    let plan = netlist.spectre_statistics.clone();
    let displacement = netlist.spectre_mismatch_override().cloned();
    if displacement.is_some() && coordinate.is_some() {
        return Err(SimulationError::Circuit(
            "a Spectre mismatch displacement and a statistical coordinate cannot both be active: \
             the build would have to both sample and hold the same variable"
                .to_owned(),
        ));
    }
    let samples_mismatch = coordinate.is_some()
        && plan
            .variations
            .iter()
            .any(|variation| variation.scope == crate::netlist::SpectreVariationScope::Mismatch);
    let has_mismatch = samples_mismatch || displacement.is_some();
    // A trial that records its draws records each instance's mismatch
    // variables where that instance reads them.
    let mismatch_quantities = if samples_mismatch && crate::statistical_draws::is_recording() {
        plan.varied_quantities(
            crate::netlist::SpectreVariationScope::Mismatch,
            &netlist.params,
            process,
        )
        .map_err(|error| SimulationError::Circuit(error.to_string()))?
    } else {
        Vec::new()
    };
    let mut recorded_reads = BTreeSet::<(String, String)>::new();
    let mut mismatch_cache = BTreeMap::<String, BTreeMap<String, Value>>::new();
    let mut model_cache = BTreeMap::<(String, String), String>::new();
    for element in elements {
        check_build_abort(abort)?;
        let mismatch_identity = spectre_mismatch_identity(&element.name);
        let canonical_mismatch_identity = mismatch_identity.to_ascii_uppercase();
        let empty_mismatch = BTreeMap::new();
        let mismatch = if has_mismatch {
            match mismatch_cache.entry(canonical_mismatch_identity.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let mismatch = if let Some(displacement) = &displacement {
                        // An instance the displacement does not name is at
                        // nominal, which `statistical_expression_context`
                        // already reads from the design's parameters.
                        displacement
                            .for_instance(entry.key())
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        let coordinate = coordinate.ok_or_else(|| {
                            SimulationError::Circuit(
                                "Spectre mismatch materialization requires an active statistical coordinate"
                                    .to_owned(),
                            )
                        })?;
                        plan.sample_mismatch(
                            &netlist.params,
                            process,
                            mismatch_identity,
                            coordinate,
                        )
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?
                    };
                    entry.insert(mismatch)
                }
            }
        } else {
            &empty_mismatch
        };
        let context = statistical_expression_context(netlist, mismatch, temperature_kelvin)?;
        if !mismatch_quantities.is_empty() {
            let model = element_model_name(&element.kind).and_then(|name| {
                netlist
                    .models
                    .iter()
                    .rev()
                    .find(|model| model.name.eq_ignore_ascii_case(name))
            });
            for (variable, quantity) in &mismatch_quantities {
                let Some(&value) = mismatch.get(variable) else {
                    continue;
                };
                if recorded_reads.contains(&(canonical_mismatch_identity.clone(), variable.clone()))
                    || !element_reads_variable(element, model, variable, &context)
                {
                    continue;
                }
                recorded_reads.insert((canonical_mismatch_identity.clone(), variable.clone()));
                crate::statistical_draws::record(|| crate::statistical_draws::Draw {
                    quantity: crate::statistical_draws::VariedQuantity {
                        owner: crate::statistical_draws::DrawOwner::Instance(
                            mismatch_identity.to_owned(),
                        ),
                        ..quantity.clone()
                    },
                    value,
                });
            }
        }
        materialize_statistical_element(element, &context, &plan)?;
        let Some(model_name) = element_model_name_mut(&mut element.kind) else {
            continue;
        };
        let Some(source_model) = netlist
            .models
            .iter()
            .rev()
            .find(|model| model.name.eq_ignore_ascii_case(model_name))
            .cloned()
        else {
            continue;
        };
        if !model_depends_on_statistics(&source_model, &plan, &context) {
            continue;
        }
        let context_identity = if has_mismatch {
            canonical_mismatch_identity
        } else {
            "__PROCESS__".to_owned()
        };
        let model_key = (
            context_identity.clone(),
            source_model.name.to_ascii_uppercase(),
        );
        if let Some(generated_name) = model_cache.get(&model_key) {
            *model_name = generated_name.clone();
            continue;
        }
        let identity = context_identity.bytes().fold(0_u64, |state, byte| {
            state
                .wrapping_mul(0x100_0000_01B3)
                .wrapping_add(u64::from(byte.to_ascii_uppercase()))
        });
        let generated_name = format!("{}.__rspice_stat_{identity:016x}", source_model.name);
        let materialized =
            materialize_statistical_model(&source_model, &context, generated_name.clone())?;
        if materialized
            .expr_params
            .iter()
            .any(|(_, expression)| plan.references_parameter(expression, &context))
        {
            return Err(SimulationError::Circuit(format!(
                "Spectre statistical model '{}' for instance '{}' retains an unresolved statistical expression",
                source_model.name, element.name
            )));
        }
        *model_name = generated_name;
        netlist.models.push(materialized);
        model_cache.insert(model_key, model_name.clone());
    }
    Ok(())
}

fn validate_voltage_switch_physical_parameters(
    switch: &crate::device::VoltageSwitch,
    model_name: &str,
) -> Result<(), SimulationError> {
    if let Some(reason) = switch.physical_parameter_error() {
        return Err(SimulationError::Circuit(format!(
            "Voltage-controlled switch '{}' model '{}' has invalid physical parameters: {reason} (VT={}, VH={}, RON={}, ROFF={}, SMOOTH={})",
            switch.name, model_name, switch.vt, switch.vh, switch.ron, switch.roff, switch.smooth
        )));
    }
    Ok(())
}

fn validate_generic_switch_physical_parameters(
    switch: &crate::device::GenericSwitch,
    model_name: &str,
) -> Result<(), SimulationError> {
    if let Some(reason) = switch.physical_parameter_error() {
        return Err(SimulationError::Circuit(format!(
            "Generic switch '{}' model '{}' has invalid physical parameters: {reason} (ON={}, OFF={}, ONH={}, OFFH={}, RON={}, ROFF={})",
            switch.name,
            model_name,
            switch.on,
            switch.off,
            switch.onh,
            switch.offh,
            switch.ron,
            switch.roff
        )));
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GenericSwitchModelFamily {
    Generic,
    Voltage,
    Current,
}

const XYCE_UNIFIED_SWITCH_MODEL_PARAMS: &[&str] = &[
    "RON", "ROFF", "VON", "VOFF", "VHON", "VHOFF", "ION", "IOFF", "IHON", "IHOFF", "ON", "OFF",
    "ONH", "OFFH",
];

fn validate_switch_model_parameter_names(
    model_def: &crate::netlist::ModelDef,
    element_kind: &str,
    element_name: &str,
    model_name: &str,
    supported: &[&str],
) -> Result<(), SimulationError> {
    let names = model_def
        .params
        .iter()
        .map(|(name, _)| name.as_str())
        .chain(model_def.expr_params.iter().map(|(name, _)| name.as_str()))
        .chain(
            model_def
                .string_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .string_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .real_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .real_vector_expr_params
                .iter()
                .map(|(name, _)| name.as_str()),
        )
        .chain(
            model_def
                .integer_vector_params
                .iter()
                .map(|(name, _)| name.as_str()),
        );
    for name in names {
        if !supported
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
        {
            return Err(SimulationError::Circuit(format!(
                "{element_kind} '{element_name}' model '{model_name}' does not support model parameter '{name}'"
            )));
        }
    }
    Ok(())
}

impl GenericSwitchModelFamily {
    fn from_model_type(model_type: &str) -> Option<Self> {
        if model_type.eq_ignore_ascii_case("SWITCH") || model_type.eq_ignore_ascii_case("SW") {
            Some(Self::Generic)
        } else if model_type.eq_ignore_ascii_case("VSWITCH")
            || model_type.eq_ignore_ascii_case("VSW")
        {
            Some(Self::Voltage)
        } else if model_type.eq_ignore_ascii_case("ISWITCH")
            || model_type.eq_ignore_ascii_case("ISW")
            || model_type.eq_ignore_ascii_case("CSW")
        {
            Some(Self::Current)
        } else {
            None
        }
    }

    fn exact_xyce_model_type(model_type: &str) -> Option<Self> {
        if model_type.eq_ignore_ascii_case("SWITCH") {
            Some(Self::Generic)
        } else if model_type.eq_ignore_ascii_case("VSWITCH") {
            Some(Self::Voltage)
        } else if model_type.eq_ignore_ascii_case("ISWITCH") {
            Some(Self::Current)
        } else {
            None
        }
    }
}

/// Apply Xyce's model-family threshold projection after all authored scalar
/// parameters have been resolved. Generic ON/OFF values override VON/VOFF or
/// ION/IOFF. Family-specific hysteresis values have the opposite precedence;
/// when only generic ONH/OFFH is authored, Xyce enables hysteresis but resets
/// those thresholds to the effective base ON/OFF values.
///
/// Xyce 7.10 registers `IHOFF` against its `IOFF` storage member while marking
/// `IHOFFGiven`. Exact Xyce-dialect compatibility therefore makes authored
/// `IHOFF` replace `IOFF`, while the later projection reads the untouched
/// default `IHOFF=0` into `OFFH`. Other dialects retain the coherent declared
/// `IHOFF -> OFFH` mapping.
fn finalize_generic_switch_family_params(
    params: &mut HashMap<String, Value>,
    family: GenericSwitchModelFamily,
    model_def: &crate::netlist::ModelDef,
    xyce_710_compatibility: bool,
) -> Result<(), SimulationError> {
    if family == GenericSwitchModelFamily::Current
        && xyce_710_compatibility
        && params.contains_key("IHOFF")
    {
        let numeric_aliases = model_def
            .params
            .iter()
            .filter(|(name, _)| {
                name.eq_ignore_ascii_case("IOFF") || name.eq_ignore_ascii_case("IHOFF")
            })
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        let expression_aliases = model_def
            .expr_params
            .iter()
            .filter(|(name, _)| {
                name.eq_ignore_ascii_case("IOFF") || name.eq_ignore_ascii_case("IHOFF")
            })
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        if !numeric_aliases.is_empty() && !expression_aliases.is_empty() {
            return Err(SimulationError::Circuit(format!(
                "Xyce 7.10 ISWITCH model '{}' cannot preserve IOFF/IHOFF assignment order when the aliased parameters mix literal and expression values",
                model_def.name
            )));
        }
        let last_registered_name = numeric_aliases
            .last()
            .or_else(|| expression_aliases.last())
            .expect("resolved IHOFF retains its authored model parameter");
        let registered_ioff = params
            .get(&last_registered_name.to_ascii_uppercase())
            .copied()
            .expect("resolved switch parameter map contains the authored IOFF/IHOFF value");
        params.insert("IOFF".to_string(), registered_ioff);
        params.insert("IHOFF".to_string(), 0.0);
    }
    let (family_on, family_off, family_onh, family_offh, default_on, default_off) = match family {
        GenericSwitchModelFamily::Generic => return Ok(()),
        GenericSwitchModelFamily::Voltage => ("VON", "VOFF", "VHON", "VHOFF", 1.0, 0.0),
        GenericSwitchModelFamily::Current => ("ION", "IOFF", "IHON", "IHOFF", 1.0e-3, 0.0),
    };

    let on = params
        .get("ON")
        .copied()
        .or_else(|| params.get(family_on).copied())
        .unwrap_or(default_on);
    let off = params
        .get("OFF")
        .copied()
        .or_else(|| params.get(family_off).copied())
        .unwrap_or(default_off);
    params.insert("ON".to_string(), on);
    params.insert("OFF".to_string(), off);

    let generic_onh_given = params.contains_key("ONH");
    if let Some(value) = params.get(family_onh).copied() {
        params.insert("ONH".to_string(), value);
    } else if generic_onh_given {
        params.insert("ONH".to_string(), on);
    } else {
        params.remove("ONH");
    }

    let generic_offh_given = params.contains_key("OFFH");
    if let Some(value) = params.get(family_offh).copied() {
        params.insert("OFFH".to_string(), value);
    } else if generic_offh_given {
        params.insert("OFFH".to_string(), off);
    } else {
        params.remove("OFFH");
    }
    Ok(())
}

fn xspice_creation_error(context: String, error: crate::xspice::CmError) -> SimulationError {
    let message = format!("{context}: {error}");
    match error {
        crate::xspice::CmError::ParameterDomain { .. } => SimulationError::ParameterDomain(message),
        _ => SimulationError::Circuit(message),
    }
}

fn validate_level1_mos_authored_parameters(
    element_name: &str,
    model_name: &str,
    model_params: Option<&HashMap<String, Value>>,
    instance_params: &[(String, Value)],
) -> Result<(), SimulationError> {
    if let Some(model_params) = model_params {
        for (name, value) in model_params {
            let requirement = match name.as_str() {
                "VTO" | "VT0" | "VTH0" => Some("finite"),
                "KP" | "GAMMA" | "LD" | "LAMBDA" | "IS" | "JS" | "CJ" | "CJ0" | "CJSW" | "CGSO"
                | "CGDO" | "CGBO" | "CBD" | "CAPBD" | "CBS" | "CAPBS" => {
                    Some("finite and nonnegative")
                }
                "L" | "W" | "PHI" | "PB" | "TOX" | "U0" | "UO" => Some("finite and positive"),
                "MJ" | "MJSW" => Some("finite and in the interval [0, 1]"),
                "FC" => Some("finite and in the interval [0, 1)"),
                _ => None,
            };
            let Some(requirement) = requirement else {
                continue;
            };
            let valid = match requirement {
                "finite" => value.is_finite(),
                "finite and nonnegative" => value.is_finite() && *value >= 0.0,
                "finite and positive" => value.is_finite() && *value > 0.0,
                "finite and in the interval [0, 1]" => {
                    value.is_finite() && (0.0..=1.0).contains(value)
                }
                _ => value.is_finite() && (0.0..1.0).contains(value),
            };
            if !valid {
                let message = format!(
                    "MOSFET '{element_name}' model '{model_name}' requires Level-1 parameter {name} to be {requirement}, got {value}"
                );
                return Err(if value.is_finite() {
                    SimulationError::ParameterDomain(message)
                } else {
                    SimulationError::Circuit(message)
                });
            }
        }
    }

    for (name, value) in instance_params {
        let requirement = if matches!(name.as_str(), "W" | "L" | "M" | "MULT" | "NF") {
            Some("finite and positive")
        } else if matches!(name.as_str(), "AD" | "AS" | "PD" | "PS" | "NRD" | "NRS") {
            Some("finite and nonnegative")
        } else {
            None
        };
        let Some(requirement) = requirement else {
            continue;
        };
        let valid = if requirement == "finite and positive" {
            value.is_finite() && *value > 0.0
        } else {
            value.is_finite() && *value >= 0.0
        };
        if !valid {
            let message = format!(
                "MOSFET '{element_name}' model '{model_name}' requires instance parameter {name} to be {requirement}, got {value}"
            );
            return Err(if value.is_finite() {
                SimulationError::ParameterDomain(message)
            } else {
                SimulationError::Circuit(message)
            });
        }
    }
    Ok(())
}

fn validate_resolved_level1_mos(
    mosfet: &crate::device::Mosfet,
    model_name: &str,
) -> Result<(), SimulationError> {
    if let Some(reason) = mosfet.level1_physical_parameter_error() {
        return Err(SimulationError::Circuit(format!(
            "MOSFET '{}' model '{}' has invalid resolved Level-1 parameters: {reason} (L={}, W={}, LD={}, KP={})",
            mosfet.name, model_name, mosfet.l, mosfet.w, mosfet.ld, mosfet.kp
        )));
    }
    Ok(())
}

fn check_circuit_resource_limits(
    engine: &Engine,
    circuit: &CircuitData,
) -> Result<(), SimulationError> {
    ResourceLimitError::ensure(
        ResourceKind::CircuitNodes,
        circuit.num_nodes(),
        engine.config.resource_limits.max_circuit_nodes,
    )?;
    ResourceLimitError::ensure(
        ResourceKind::MatrixUnknowns,
        circuit.matrix_size(),
        engine.config.resource_limits.max_matrix_unknowns,
    )?;
    Ok(())
}

fn check_netlist_source_resource_limits(
    engine: &Engine,
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    ResourceLimitError::ensure(
        ResourceKind::NetlistBytes,
        netlist.retained_source_bytes(),
        engine.config.resource_limits.max_netlist_bytes,
    )?;
    let Some(source) = netlist.source_text.as_deref() else {
        return Ok(());
    };
    for (index, line) in source.lines().enumerate() {
        if index.is_multiple_of(64) {
            check_build_abort(abort)?;
        }
        for _ in line.as_bytes().chunks(4096) {
            check_build_abort(abort)?;
        }
        ResourceLimitError::ensure(
            ResourceKind::NetlistLines,
            index.saturating_add(1),
            engine.config.resource_limits.max_netlist_lines,
        )?;
    }
    check_build_abort(abort)
}

/// LTspice's `.TRAN ... STARTUP` rise for an independent source whose value
/// is DC alone: zero at the transient's operating point, a straight line to
/// its DC value at `ramp`, and that value from then on. The operating point
/// and every small-signal analysis keep the DC value.
impl Engine {
    /// What an independent source of `spec` named `name` drives with in a
    /// circuit this engine builds from `netlist`: its DC value, its AC
    /// excitation, the waveform a transient plays, and the external PWL data
    /// that waveform reads, loaded.
    pub(in crate::engine) fn independent_source_excitation(
        &self,
        netlist: &Netlist,
        name: &str,
        spec: &crate::netlist::SourceSpec,
    ) -> Result<
        (
            SourceExcitation,
            Option<std::sync::Arc<crate::device::pwl_file::PwlWaveform>>,
        ),
        SimulationError,
    > {
        let pwl_waveform = validate_source_inputs(
            name,
            spec,
            self.config.spice_dialect,
            self.config.resource_limits,
        )?;
        let dc_value = extract_dc_value_with_limits(
            spec,
            self.config.spice_dialect,
            self.config.resource_limits,
        );
        let (ac_magnitude, ac_phase) = super::extract_ac_value(spec);
        // Flattening has applied the current multiplier, including enclosing
        // instances. Validate the resulting excitation before allocating a
        // branch. Omitted waveform timing arguments retain their sentinels.
        for (quantity, value) in [
            ("DC value", dc_value),
            ("AC magnitude", ac_magnitude),
            ("AC phase", ac_phase),
        ] {
            if !value.is_finite() {
                return Err(SimulationError::Circuit(format!(
                    "Source '{name}' has a non-finite effective {quantity} ({value}) after scaling"
                )));
            }
        }
        let transient_spec = match spec {
            crate::netlist::SourceSpec::Distortion { .. }
            | crate::netlist::SourceSpec::RfPort { .. }
            | crate::netlist::SourceSpec::Pulse { .. }
            | crate::netlist::SourceSpec::Sin { .. }
            | crate::netlist::SourceSpec::MultiTone(_)
            | crate::netlist::SourceSpec::Pwl { .. }
            | crate::netlist::SourceSpec::PwlFile { .. }
            | crate::netlist::SourceSpec::Pat { .. }
            | crate::netlist::SourceSpec::DcTransient { .. }
            | crate::netlist::SourceSpec::AcTransient { .. }
            | crate::netlist::SourceSpec::DcAcTransient { .. }
            | crate::netlist::SourceSpec::Exp { .. }
            | crate::netlist::SourceSpec::ExpTrain(_)
            | crate::netlist::SourceSpec::Prbs(_)
            | crate::netlist::SourceSpec::Sffm { .. }
            | crate::netlist::SourceSpec::Am { .. }
            | crate::netlist::SourceSpec::TrNoise { .. }
            | crate::netlist::SourceSpec::TrRandom { .. } => Some(spec.clone()),
            _ => None,
        }
        .or_else(|| startup_ramp(netlist.options.transient_startup_ramp, dc_value));
        Ok((
            SourceExcitation {
                dc_value,
                ac_magnitude,
                ac_phase,
                source_spec: transient_spec,
            },
            pwl_waveform,
        ))
    }
}

fn startup_ramp(ramp: Option<Value>, dc_value: Value) -> Option<crate::netlist::SourceSpec> {
    ramp.map(|ramp| crate::netlist::SourceSpec::Pwl {
        points: vec![(0.0, 0.0), (ramp, dc_value)],
        delay: 0.0,
        repeat_from: None,
    })
}

fn validate_source_inputs(
    source_name: &str,
    spec: &crate::netlist::SourceSpec,
    dialect: crate::config::SpiceDialect,
    resource_limits: ResourceLimits,
) -> Result<Option<std::sync::Arc<crate::device::pwl_file::PwlWaveform>>, SimulationError> {
    use crate::netlist::SourceSpec;

    match spec {
        SourceSpec::RfPort { inner, .. } | SourceSpec::Distortion { inner, .. } => {
            validate_source_inputs(source_name, inner, dialect, resource_limits)
        }
        SourceSpec::Sin { frequency, .. }
            if dialect == crate::config::SpiceDialect::Xyce && frequency.is_nan() =>
        {
            Err(SimulationError::Circuit(format!(
                "Xyce SIN source '{source_name}' requires an authored frequency; zero is a valid explicit frequency"
            )))
        }
        SourceSpec::PwlFile {
            path,
            time_scale,
            value_scale,
            time_offset,
            value_offset,
            repeat_from,
            wav_channel,
            data_rule,
            ..
        } => {
            let waveform = crate::circuit::VoltageSources::load_pwl_waveform_cached_with_limits(
                path,
                *time_scale,
                *value_scale,
                *time_offset,
                *value_offset,
                (*wav_channel, *data_rule),
                resource_limits,
            )
            .map_err(|error| match error {
                crate::device::pwl_file::PwlFileError::ResourceLimit(error) => {
                    SimulationError::ResourceLimit(error)
                }
                error => SimulationError::Circuit(format!(
                    "source '{source_name}': failed to load {} '{path}': {error}",
                    if wav_channel.is_some() {
                        "the WAVEFILE"
                    } else {
                        "PWL file"
                    }
                )),
            })?;
            if let Some(repeat_from) = repeat_from
                && *repeat_from >= waveform.last_source_time()
            {
                return Err(SimulationError::Circuit(format!(
                    "source '{source_name}': PWL R must be less than the final PWL time"
                )));
            }
            Ok(Some(waveform))
        }
        SourceSpec::DcTransient { transient, .. }
        | SourceSpec::AcTransient { transient, .. }
        | SourceSpec::DcAcTransient { transient, .. } => {
            validate_source_inputs(source_name, transient, dialect, resource_limits)
        }
        // The default accepts vertical steps but refuses backwards times.
        // Explicit LTspice and QSPICE profiles resolve inline times in the
        // parser. ngspice warns ([`warn_non_increasing_pwl_times`]) and Xyce says nothing
        // (N_DEV_SourceData.C, PWLinData); both play the table as written,
        // by the first segment whose end follows the time.
        SourceSpec::Pwl { points, .. } if dialect == SpiceDialect::BestAvailable => {
            match points.windows(2).find(|pair| pair[1].0 < pair[0].0) {
                Some(pair) => Err(SimulationError::Circuit(format!(
                    "source '{source_name}': PWL time {} follows time {}; PWL times must not decrease",
                    pair[1].0, pair[0].0
                ))),
                None => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

/// ngspice warns about a PWL table with a time that does not increase, a
/// repeated time included, and then plays it as written (vsrcpar.c and
/// isrcpar.c test `t[i+1] <= t[i]`). This reads the tables the deck wrote:
/// a TRNOISE train is expanded later, and its random-telegraph steps repeat
/// a time.
fn warn_non_increasing_pwl_times(elements: &[Element]) {
    for element in elements {
        let (family, spec) = match &element.kind {
            ElementKind::VoltageSource(spec) => ("voltage", spec),
            ElementKind::CurrentSource(spec) => ("current", spec),
            _ => continue,
        };
        if crate::circuit::inline_pwl_points(spec)
            .is_some_and(|points| points.windows(2).any(|pair| pair[1].0 <= pair[0].0))
        {
            // Once per run, not once per elaboration of it.
            let line = format!(
                "{family} source {} has non-increasing PWL time points",
                element.name
            );
            if crate::log_scope::first_saying(&line) {
                log::warn!("{line}");
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeXyceMemristorFamily {
    Team,
    Pem,
}

pub(crate) fn resolve_native_xyce_memristor_family(
    netlist: &Netlist,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    temperature_kelvin: f64,
) -> Result<NativeXyceMemristorFamily, SimulationError> {
    resolve_native_xyce_memristor_family_with_context(
        &ModelResolution::new(netlist, &NoAbort),
        model_def,
        element_name,
        model_name,
        temperature_kelvin,
    )
}

fn resolve_native_xyce_memristor_family_with_context(
    netlist: &ModelResolution<'_>,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    temperature_kelvin: f64,
) -> Result<NativeXyceMemristorFamily, SimulationError> {
    ensure_model_type(
        "Xyce memristor",
        element_name,
        model_name,
        model_def,
        &["MEMRISTOR"],
    )?;
    let level = resolve_supported_model_params_upper_map(
        netlist,
        model_def,
        "Xyce memristor",
        element_name,
        model_name,
        &["LEVEL"],
        temperature_kelvin,
    )?
    .get("LEVEL")
    .copied()
    .unwrap_or(1.0);
    if !level.is_finite() || (level - level.round()).abs() > 1.0e-12 {
        return Err(SimulationError::Circuit(format!(
            "Xyce memristor '{}' model '{}' requires an integer LEVEL selector, got LEVEL={level}",
            element_name, model_name
        )));
    }
    match level.round() as i32 {
        2 => Ok(NativeXyceMemristorFamily::Team),
        4 => Ok(NativeXyceMemristorFamily::Pem),
        level => Err(SimulationError::Circuit(format!(
            "Xyce memristor '{}' model '{}' uses unsupported MEMRISTOR LEVEL={level}; native LEVEL=2 TEAM and LEVEL=4 PEM are supported",
            element_name, model_name
        ))),
    }
}

fn build_xyce_team_memristor(
    netlist: &ModelResolution<'_>,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<crate::device::XyceTeamMemristor, SimulationError> {
    ensure_model_type(
        "TEAM memristor",
        element_name,
        model_name,
        model_def,
        &["MEMRISTOR"],
    )?;

    // `YMEMRISTOR` is the common Xyce lexical form for multiple model
    // families. Resolve the family selector before validating TEAM-specific
    // parameters so a PEM model fails at the capability boundary instead of
    // being misdiagnosed as a malformed TEAM model.
    let level = resolve_supported_model_params_upper_map(
        netlist,
        model_def,
        "TEAM memristor",
        element_name,
        model_name,
        &["LEVEL"],
        temperature_kelvin,
    )?
    .get("LEVEL")
    .copied()
    .unwrap_or(1.0);
    if !level.is_finite() || (level - 2.0).abs() > 1.0e-12 {
        return Err(SimulationError::Circuit(format!(
            "TEAM memristor '{}' model '{}' requires MEMRISTOR LEVEL=2, got LEVEL={level}",
            element_name, model_name
        )));
    }

    let supported = |name: &str| {
        XYCE_TEAM_MODEL_PARAMS
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    };
    for name in model_def
        .params
        .iter()
        .map(|(name, _)| name)
        .chain(model_def.expr_params.iter().map(|(name, _)| name))
        .chain(model_def.string_params.iter().map(|(name, _)| name))
        .chain(model_def.string_vector_params.iter().map(|(name, _)| name))
        .chain(model_def.real_vector_params.iter().map(|(name, _)| name))
        .chain(
            model_def
                .real_vector_expr_params
                .iter()
                .map(|(name, _)| name),
        )
        .chain(model_def.integer_vector_params.iter().map(|(name, _)| name))
    {
        if !supported(name) {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' model '{}' has unsupported parameter '{}'",
                element_name, model_name, name
            )));
        }
    }

    let params = resolve_supported_model_params_upper_map(
        netlist,
        model_def,
        "TEAM memristor",
        element_name,
        model_name,
        XYCE_TEAM_MODEL_PARAMS,
        temperature_kelvin,
    )?;

    let mut resistance_noise = crate::device::XyceTeamResistanceNoiseParams::default();
    if let Some(value) = params.get("RESNOISE") {
        if !value.is_finite() || (*value != 0.0 && *value != 1.0) {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' model '{}' requires RESNOISE=0 or 1, got {value}",
                element_name, model_name
            )));
        }
        resistance_noise.enabled = *value == 1.0;
    }
    if let Some(value) = params.get("RESSEED") {
        if !value.is_finite()
            || *value < i32::MIN as Value
            || *value > i32::MAX as Value
            || value.fract() != 0.0
        {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' model '{}' requires a 32-bit integer RESSEED, got {value}",
                element_name, model_name
            )));
        }
        resistance_noise.seed = *value as i32 as u32;
    }
    macro_rules! assign_noise {
        ($field:ident, $name:literal) => {
            if let Some(value) = params.get($name) {
                resistance_noise.$field = *value;
            }
        };
    }
    assign_noise!(lambda, "RESLAMBDA");
    assign_noise!(update_time, "RESTD");
    assign_noise!(epsilon_update_time, "RESEPTD");
    assign_noise!(delta, "RESDELTA");
    assign_noise!(delta_gradient, "RESDELTAGRAD");

    let mut model = crate::device::XyceTeamModelParams::default();
    macro_rules! assign {
        ($field:ident, $name:literal) => {
            if let Some(value) = params.get($name) {
                model.$field = *value;
            }
        };
    }
    assign!(k_on, "KON");
    assign!(k_off, "KOFF");
    assign!(alpha_on, "ALPHAON");
    assign!(alpha_off, "ALPHAOFF");
    assign!(x_on, "XON");
    assign!(x_off, "XOFF");
    assign!(r_on, "RON");
    assign!(r_off, "ROFF");
    assign!(i_on, "ION");
    assign!(i_off, "IOFF");
    assign!(x_scaling, "XSCALING");
    assign!(d, "D");
    assign!(p, "P");
    assign!(j, "J");
    assign!(a_on, "AON");
    assign!(a_off, "AOFF");
    assign!(wc, "WC");
    if let Some(value) = params.get("WT") {
        if (*value - value.round()).abs() > 1.0e-12 {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' model '{}' requires integer WT, got {value}",
                element_name, model_name
            )));
        }
        model.window_type = value.round() as i32;
    }

    let mut instance = crate::device::XyceTeamInstanceParams::default();
    for (name, value) in instance_params {
        if !name.eq_ignore_ascii_case("IVRELATION") {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' has unsupported instance parameter '{}'",
                element_name, name
            )));
        }
        if !value.is_finite() || (*value - value.round()).abs() > 1.0e-12 {
            return Err(SimulationError::Circuit(format!(
                "TEAM memristor '{}' requires integer IVRELATION, got {value}",
                element_name
            )));
        }
        instance.iv_relation = value.round() as i32;
    }

    crate::device::XyceTeamMemristor::new(model, instance)
        .and_then(|device| device.with_resistance_noise(resistance_noise))
        .map_err(|error| {
            SimulationError::Circuit(format!(
                "TEAM memristor '{}' model '{}': {error}",
                element_name, model_name
            ))
        })
}

fn xyce_pem_table_path(
    netlist: &Netlist,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    parameter: &str,
    default: &str,
) -> Result<String, SimulationError> {
    let invalid_scalar_kind = model_def
        .params
        .iter()
        .map(|(name, _)| name)
        .chain(model_def.expr_params.iter().map(|(name, _)| name))
        .chain(model_def.string_vector_params.iter().map(|(name, _)| name))
        .chain(model_def.real_vector_params.iter().map(|(name, _)| name))
        .chain(
            model_def
                .real_vector_expr_params
                .iter()
                .map(|(name, _)| name),
        )
        .chain(model_def.integer_vector_params.iter().map(|(name, _)| name))
        .any(|name| name.eq_ignore_ascii_case(parameter));
    if invalid_scalar_kind {
        return Err(SimulationError::Circuit(format!(
            "PEM memristor '{}' model '{}' parameter {parameter} must be a scalar string path",
            element_name, model_name
        )));
    }

    let authored = model_def
        .string_params
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(parameter))
        .map(|(_, value)| value.clone());
    let path = authored.unwrap_or_else(|| {
        netlist
            .source_path
            .as_deref()
            .and_then(Path::parent)
            .map(|base| base.join(default).to_string_lossy().into_owned())
            .unwrap_or_else(|| default.to_string())
    });
    if path.trim().is_empty() {
        return Err(SimulationError::Circuit(format!(
            "PEM memristor '{}' model '{}' parameter {parameter} must not be empty",
            element_name, model_name
        )));
    }
    Ok(path)
}

fn load_xyce_pem_table(
    element_name: &str,
    model_name: &str,
    parameter: &str,
    path: &str,
) -> Result<crate::device::XycePemPwlTable, SimulationError> {
    // Read as every other external data file is read, under the external
    // data policy; the table's own records are reserved fallibly.
    let contents = crate::xspice::read_data_file_to_string(path).map_err(|error| {
        SimulationError::Circuit(format!(
            "PEM memristor '{}' model '{}' failed to read {parameter} table '{}': {error}",
            element_name, model_name, path
        ))
    })?;
    let table = crate::device::parse_xyce_7_10_legacy_two_column_table(path, &contents).map_err(
        |error| {
            if let Some((bytes, source)) = error.allocation() {
                return SimulationError::Allocation {
                    object: "PEM memristor state table",
                    bytes,
                    source: source.clone(),
                };
            }
            SimulationError::Circuit(format!(
                "PEM memristor '{}' model '{}' could not parse {parameter}: {error}",
                element_name, model_name
            ))
        },
    )?;
    Ok(table)
}

fn xyce_pem_instance_params(
    element_name: &str,
    instance_params: &[(String, f64)],
) -> Result<crate::device::XycePemInstanceParams, SimulationError> {
    let mut instance = crate::device::XycePemInstanceParams::default();
    for (name, value) in instance_params {
        if !name.eq_ignore_ascii_case("XO") {
            return Err(SimulationError::Circuit(format!(
                "PEM memristor '{}' has unsupported instance parameter '{}'",
                element_name, name
            )));
        }
        if !value.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "PEM memristor '{}' instance parameter XO must be finite, got {value}",
                element_name
            )));
        }
        instance.x0 = *value;
        instance.x0_given = true;
    }
    Ok(instance)
}

fn build_xyce_pem_memristor(
    netlist: &ModelResolution<'_>,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<crate::device::XycePemMemristor, SimulationError> {
    ensure_model_type(
        "PEM memristor",
        element_name,
        model_name,
        model_def,
        &["MEMRISTOR"],
    )?;
    if resolve_native_xyce_memristor_family_with_context(
        netlist,
        model_def,
        element_name,
        model_name,
        temperature_kelvin,
    )? != NativeXyceMemristorFamily::Pem
    {
        return Err(SimulationError::Circuit(format!(
            "PEM memristor '{}' model '{}' requires MEMRISTOR LEVEL=4",
            element_name, model_name
        )));
    }

    let supported = |name: &str| {
        XYCE_PEM_MODEL_PARAMS
            .iter()
            .any(|candidate| name.eq_ignore_ascii_case(candidate))
    };
    for name in model_def
        .params
        .iter()
        .map(|(name, _)| name)
        .chain(model_def.expr_params.iter().map(|(name, _)| name))
        .chain(model_def.string_params.iter().map(|(name, _)| name))
        .chain(model_def.string_vector_params.iter().map(|(name, _)| name))
        .chain(model_def.real_vector_params.iter().map(|(name, _)| name))
        .chain(
            model_def
                .real_vector_expr_params
                .iter()
                .map(|(name, _)| name),
        )
        .chain(model_def.integer_vector_params.iter().map(|(name, _)| name))
    {
        if !supported(name) {
            return Err(SimulationError::Circuit(format!(
                "PEM memristor '{}' model '{}' has unsupported parameter '{}'",
                element_name, model_name, name
            )));
        }
    }

    let params = resolve_supported_model_params_upper_map(
        netlist,
        model_def,
        "PEM memristor",
        element_name,
        model_name,
        XYCE_PEM_NUMERIC_MODEL_PARAMS,
        temperature_kelvin,
    )?;
    let mut model = crate::device::XycePemModelParams::default();
    macro_rules! assign {
        ($field:ident, $name:literal) => {
            if let Some(value) = params.get($name) {
                model.$field = *value;
            }
        };
    }
    assign!(v1, "V1");
    assign!(v2, "V2");
    assign!(i1, "I1");
    assign!(i2, "I2");
    assign!(g0, "G0");
    assign!(v_p, "VP");
    assign!(v_n, "VN");
    assign!(d1, "D1");
    assign!(d2, "D2");
    assign!(c1, "C1");
    assign!(c2, "C2");

    let instance = xyce_pem_instance_params(element_name, instance_params)?;

    let positive_path = xyce_pem_table_path(
        netlist,
        model_def,
        element_name,
        model_name,
        "FXPDATA",
        crate::device::XYCE_PEM_DEFAULT_POSITIVE_TABLE_FILE,
    )?;
    let negative_path = xyce_pem_table_path(
        netlist,
        model_def,
        element_name,
        model_name,
        "FXMDATA",
        crate::device::XYCE_PEM_DEFAULT_NEGATIVE_TABLE_FILE,
    )?;
    let positive_table = load_xyce_pem_table(element_name, model_name, "FXPDATA", &positive_path)?;
    let negative_table = load_xyce_pem_table(element_name, model_name, "FXMDATA", &negative_path)?;
    crate::device::XycePemMemristor::new(model, instance, positive_table, negative_table).map_err(
        |error| {
            SimulationError::Circuit(format!(
                "PEM memristor '{}' model '{}': {error}",
                element_name, model_name
            ))
        },
    )
}

pub fn build_native_xyce_memristor(
    netlist: &Netlist,
    model_def: &crate::netlist::ModelDef,
    element_name: &str,
    model_name: &str,
    instance_params: &[(String, f64)],
    temperature_kelvin: f64,
) -> Result<crate::device::XyceMemristor, SimulationError> {
    let resolution = ModelResolution::new(netlist, &NoAbort);
    let netlist = &resolution;
    match resolve_native_xyce_memristor_family_with_context(
        netlist,
        model_def,
        element_name,
        model_name,
        temperature_kelvin,
    )? {
        NativeXyceMemristorFamily::Team => build_xyce_team_memristor(
            netlist,
            model_def,
            element_name,
            model_name,
            instance_params,
            temperature_kelvin,
        )
        .map(crate::device::XyceMemristor::Team),
        NativeXyceMemristorFamily::Pem => build_xyce_pem_memristor(
            netlist,
            model_def,
            element_name,
            model_name,
            instance_params,
            temperature_kelvin,
        )
        .map(crate::device::XyceMemristor::Pem),
    }
}

fn xyce_memristor_namespace_key(name: &str) -> String {
    name.to_ascii_uppercase().replace(':', ".")
}

/// Reject authored electrical nodes that would alias a generated native Xyce memristor state
/// node or typed store output. The complete flattened element list is scanned
/// before construction so the result cannot depend on netlist element order.
/// The neutral Xyce memristor syntax is filtered through canonical family
/// resolution so unsupported model families never reserve generated names.
/// Namespace validation deliberately does not construct devices or load their
/// external tables; schema/equation validation remains owned by the ordinary
/// construction pass below.
fn validate_xyce_memristor_generated_namespaces(
    netlist: &ModelResolution<'_>,
    elements: &[Element],
    temperature_kelvin: f64,
) -> Result<(), SimulationError> {
    if !elements
        .iter()
        .any(|element| matches!(element.kind, ElementKind::XyceMemristor { .. }))
    {
        return Ok(());
    }
    let mut authored_nodes = BTreeMap::new();
    for node in elements.iter().flat_map(|element| element.nodes.iter()) {
        authored_nodes
            .entry(xyce_memristor_namespace_key(node))
            .or_insert_with(|| node.clone());
    }
    let authored_devices = elements
        .iter()
        .map(|element| {
            (
                xyce_memristor_namespace_key(&element.name),
                element.name.clone(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut generated_names = BTreeMap::<String, (String, &'static str, String)>::new();

    for element in elements {
        let ElementKind::XyceMemristor {
            model,
            instance_params: _,
            deferred_params,
        } = &element.kind
        else {
            continue;
        };
        let Some(model_def) = netlist.exact_model(model) else {
            continue;
        };
        if !deferred_params.is_empty()
            || resolve_native_xyce_memristor_family_with_context(
                netlist,
                model_def,
                &element.name,
                model,
                temperature_kelvin,
            )
            .is_err()
        {
            continue;
        }

        for (namespace_kind, generated_name) in [
            ("state", format!("{}_X", element.name)),
            ("store", format!("{}:R", element.name)),
        ] {
            let namespace_key = xyce_memristor_namespace_key(&generated_name);
            if let Some(authored_node) = authored_nodes.get(&namespace_key) {
                return Err(SimulationError::Circuit(format!(
                    "Xyce memristor '{}' generated {namespace_kind} name '{}' collides with authored node '{}'; generated Xyce memristor state/store names are reserved case-insensitively, with hierarchical ':' and '.' spellings treated as aliases",
                    element.name, generated_name, authored_node
                )));
            }
            if let Some(authored_device) = authored_devices.get(&namespace_key) {
                return Err(SimulationError::Circuit(format!(
                    "Xyce memristor '{}' generated {namespace_kind} name '{}' collides with authored device '{}'; generated Xyce memristor state/store names are reserved case-insensitively, with hierarchical ':' and '.' spellings treated as aliases",
                    element.name, generated_name, authored_device
                )));
            }
            if let Some((other_element, other_kind, other_name)) =
                generated_names.get(&namespace_key)
            {
                return Err(SimulationError::Circuit(format!(
                    "Xyce memristors '{}' and '{}' generate aliased {other_kind}/{} names '{}' and '{}'; generated Xyce memristor state/store names must be globally unique case-insensitively, with hierarchical ':' and '.' spellings treated as aliases",
                    other_element, element.name, namespace_kind, other_name, generated_name
                )));
            }
            generated_names.insert(
                namespace_key,
                (element.name.clone(), namespace_kind, generated_name),
            );
        }
    }

    Ok(())
}

fn xtradev_scalar_terminal_node(port: &XspicePort) -> Option<&str> {
    match port {
        XspicePort::Analog(name) | XspicePort::Conductance(name) => Some(name),
        _ => None,
    }
}

fn xtradev_two_terminal_nodes(
    element_name: &str,
    model_name: &str,
    model_type: &str,
    ports: &[XspicePort],
) -> Result<(String, String), SimulationError> {
    match ports {
        [XspicePort::DifferentialVoltage { pos, neg }]
        | [XspicePort::DifferentialCurrent { pos, neg }]
        | [XspicePort::DifferentialConductance { pos, neg }]
        | [XspicePort::DifferentialHybrid { pos, neg }] => Ok((pos.clone(), neg.clone())),
        [first, second] => {
            let pos = xtradev_scalar_terminal_node(first);
            let neg = xtradev_scalar_terminal_node(second);
            match (pos, neg) {
                (Some(pos), Some(neg)) => Ok((pos.to_string(), neg.to_string())),
                _ => Err(SimulationError::Circuit(format!(
                    "xtradev {model_type} instance '{element_name}' model '{model_name}' \
                     expects one differential terminal pair or two bare analog nodes"
                ))),
            }
        }
        _ => Err(SimulationError::Circuit(format!(
            "xtradev {model_type} instance '{element_name}' model '{model_name}' \
             expects one differential terminal pair or two bare analog nodes"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XspiceMeterKind {
    Capacitance,
    Inductance,
}

fn xspice_meter_kind(model_name: &str) -> Option<XspiceMeterKind> {
    if model_name.eq_ignore_ascii_case("cmeter") {
        Some(XspiceMeterKind::Capacitance)
    } else if model_name.eq_ignore_ascii_case("lmeter") {
        Some(XspiceMeterKind::Inductance)
    } else {
        None
    }
}

/// The XTRADEV meter instance being resolved: which element and model card
/// named it, the ports it was given, and which quantity it measures.
#[derive(Clone, Copy)]
struct XspiceMeterProbe<'a> {
    element_name: &'a str,
    model_name: &'a str,
    ports: &'a [XspicePort],
    kind: XspiceMeterKind,
}

fn xspice_meter_input_node<'a>(
    element_name: &str,
    model_name: &str,
    ports: &'a [XspicePort],
) -> Result<&'a str, SimulationError> {
    match ports.first() {
        Some(XspicePort::Analog(node)) => Ok(node),
        Some(XspicePort::DifferentialVoltage { pos, .. }) => Ok(pos),
        Some(other) => Err(SimulationError::Circuit(format!(
            "xtradev meter instance '{element_name}' model '{model_name}' expects first \
             port to be voltage or differential voltage input, got {other:?}"
        ))),
        None => Err(SimulationError::Circuit(format!(
            "xtradev meter instance '{element_name}' model '{model_name}' requires an input port"
        ))),
    }
}

/// The nodes a reactive element touches, lower-cased and each once: its
/// terminals, and for an XSPICE reactive model the two its ports name.
fn xspice_meter_incident_nodes(element: &Element) -> Result<Vec<String>, SimulationError> {
    let mut terminals: Vec<String> = element
        .nodes
        .iter()
        .map(|node| node.to_ascii_lowercase())
        .collect();
    if let ElementKind::Xspice { model, ports, .. } = &element.kind {
        let (pos, neg) = xtradev_two_terminal_nodes(&element.name, model, "reactive", ports)?;
        terminals.extend([pos.to_ascii_lowercase(), neg.to_ascii_lowercase()]);
    }
    let mut nodes: Vec<String> = Vec::with_capacity(terminals.len());
    for node in terminals {
        if !nodes.contains(&node) {
            nodes.push(node);
        }
    }
    Ok(nodes)
}

fn xspice_meter_zero_dc_voltage_source(spec: &SourceSpec) -> bool {
    match spec {
        SourceSpec::RfPort { inner, .. } => xspice_meter_zero_dc_voltage_source(inner),
        SourceSpec::Dc(value) => *value == 0.0,
        SourceSpec::DcAc { dc_value, .. } => *dc_value == 0.0,
        _ => false,
    }
}

/// Each node's zero-volt sources, by the node on their far side, in deck
/// order.
fn xspice_meter_zero_sources(elements: &[Element]) -> HashMap<String, Vec<String>> {
    let mut joined: HashMap<String, Vec<String>> = HashMap::new();
    for element in elements {
        let ElementKind::VoltageSource(spec) = &element.kind else {
            continue;
        };
        if !xspice_meter_zero_dc_voltage_source(spec) || element.nodes.len() < 2 {
            continue;
        }
        let (first, second) = (&element.nodes[0], &element.nodes[1]);
        joined
            .entry(first.to_ascii_lowercase())
            .or_default()
            .push(second.to_ascii_lowercase());
        if !first.eq_ignore_ascii_case(second) {
            joined
                .entry(second.to_ascii_lowercase())
                .or_default()
                .push(first.to_ascii_lowercase());
        }
    }
    joined
}

fn xspice_meter_resolved_capacitance(
    netlist: &ModelResolution<'_>,
    element: &Element,
    temperature: f64,
    spice_dialect: SpiceDialect,
) -> Result<Option<f64>, SimulationError> {
    match &element.kind {
        ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } => Ok(Some(resolve_capacitor_instance_value(
            netlist,
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            temperature,
            spice_dialect,
        )?)),
        ElementKind::Xspice {
            model,
            params,
            expr_params,
            string_params,
            string_expr_params,
            string_vector_params,
            string_vector_expr_params,
            real_vector_params,
            real_vector_expr_params,
            ..
        } => {
            match resolve_native_xtradev_reactive_model(
                netlist,
                model,
                &element.name,
                XspiceInstanceParams {
                    params,
                    expr_params,
                    string_params,
                    string_expr_params,
                    string_vector_params,
                    string_vector_expr_params,
                    real_vector_params,
                    real_vector_expr_params,
                },
            )? {
                Some(NativeXtradevReactiveModel::Capacitor { capacitance, .. }) => {
                    Ok(Some(capacitance))
                }
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn xspice_meter_resolved_inductance(
    netlist: &ModelResolution<'_>,
    element: &Element,
    temperature: f64,
    spice_dialect: SpiceDialect,
) -> Result<Option<f64>, SimulationError> {
    match &element.kind {
        ElementKind::Inductor {
            value,
            model,
            instance_params,
            ..
        } => Ok(Some(resolve_inductor_instance_value(
            netlist,
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            temperature,
            spice_dialect,
        )?)),
        ElementKind::Xspice {
            model,
            params,
            expr_params,
            string_params,
            string_expr_params,
            string_vector_params,
            string_vector_expr_params,
            real_vector_params,
            real_vector_expr_params,
            ..
        } => {
            match resolve_native_xtradev_reactive_model(
                netlist,
                model,
                &element.name,
                XspiceInstanceParams {
                    params,
                    expr_params,
                    string_params,
                    string_expr_params,
                    string_vector_params,
                    string_vector_expr_params,
                    real_vector_params,
                    real_vector_expr_params,
                },
            )? {
                Some(NativeXtradevReactiveModel::Inductor { inductance, .. }) => {
                    Ok(Some(inductance))
                }
                _ => Ok(None),
            }
        }
        _ => Ok(None),
    }
}

fn xspice_meter_parallel_inductance(existing: f64, next: f64) -> f64 {
    1.0 / (1.0 / existing + 1.0 / next)
}

type XspiceMeterResolve =
    fn(&ModelResolution<'_>, &Element, f64, SpiceDialect) -> Result<Option<f64>, SimulationError>;

/// What cmeters and lmeters read from the deck, gathered once in deck order
/// the first time a meter of each kind asks: the capacitors or inductors by
/// the nodes they touch, and the zero-volt sources by the nodes they join. A
/// meter reads the elements on its input node, then those on the far side of
/// each zero-volt source there, in deck order.
struct XspiceMeterReadings<'d, 'm> {
    netlist: &'d ModelResolution<'m>,
    elements: &'d [Element],
    temperature: f64,
    spice_dialect: SpiceDialect,
    capacitance: Option<HashMap<String, Vec<f64>>>,
    inductance: Option<HashMap<String, Vec<f64>>>,
    zero_sources: Option<HashMap<String, Vec<String>>>,
}

impl<'d, 'm> XspiceMeterReadings<'d, 'm> {
    fn new(
        netlist: &'d ModelResolution<'m>,
        elements: &'d [Element],
        temperature: f64,
        spice_dialect: SpiceDialect,
    ) -> Self {
        Self {
            netlist,
            elements,
            temperature,
            spice_dialect,
            capacitance: None,
            inductance: None,
            zero_sources: None,
        }
    }

    /// Every element's value by the nodes it touches.
    fn by_node(
        &self,
        resolve: XspiceMeterResolve,
    ) -> Result<HashMap<String, Vec<f64>>, SimulationError> {
        let mut by_node: HashMap<String, Vec<f64>> = HashMap::new();
        for element in self.elements {
            if let Some(value) =
                resolve(self.netlist, element, self.temperature, self.spice_dialect)?
            {
                for node in xspice_meter_incident_nodes(element)? {
                    by_node.entry(node).or_default().push(value);
                }
            }
        }
        Ok(by_node)
    }

    /// The capacitance a cmeter or the inductance an lmeter measures.
    fn measured_value(&mut self, probe: XspiceMeterProbe<'_>) -> Result<f64, SimulationError> {
        let XspiceMeterProbe {
            element_name,
            model_name,
            ports,
            kind,
        } = probe;
        let input = xspice_meter_input_node(element_name, model_name, ports)?.to_ascii_lowercase();
        match kind {
            XspiceMeterKind::Capacitance if self.capacitance.is_none() => {
                self.capacitance = Some(self.by_node(xspice_meter_resolved_capacitance)?);
            }
            XspiceMeterKind::Inductance if self.inductance.is_none() => {
                self.inductance = Some(self.by_node(xspice_meter_resolved_inductance)?);
            }
            _ => {}
        }
        let elements = self.elements;
        let zero_sources = self
            .zero_sources
            .get_or_insert_with(|| xspice_meter_zero_sources(elements));
        let by_node = match kind {
            XspiceMeterKind::Capacitance => self.capacitance.as_ref(),
            XspiceMeterKind::Inductance => self.inductance.as_ref(),
        }
        .expect("the meter's elements were gathered above");
        let on = |node: &str| by_node.get(node).map_or(&[][..], Vec::as_slice);
        let far_sides = zero_sources.get(&input).map_or(&[][..], Vec::as_slice);
        let values = on(&input)
            .iter()
            .chain(far_sides.iter().flat_map(|node| on(node)));
        Ok(match kind {
            XspiceMeterKind::Capacitance => values.fold(0.0, |sum, value| sum + value),
            XspiceMeterKind::Inductance => values.fold(1.0e12, |inductance, value| {
                xspice_meter_parallel_inductance(inductance, *value)
            }),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum XspiceAutoBridgeKind {
    Adc,
    Dac,
    Bidi,
    RealToV,
    VToReal,
    /// Bidirectional real conversion requires a connect rule (the shipped
    /// `rbidir` or an authored body) or a template.
    #[cfg(feature = "veriloga")]
    RealBidi,
}

#[derive(Debug, Clone)]
struct PlannedXspiceAutoBridge {
    node: usize,
    /// A distinct event endpoint for an HDL port connected to a physical net.
    /// Legacy XSPICE boundaries use both representations of `node`.
    event_node: Option<usize>,
    kind: XspiceAutoBridgeKind,
    vcc: crate::Value,
    /// Where [`Self::vcc`] came from, for the one pass that says so or refuses
    /// to guess. `None` is a bridge with no supply at all: real-valued event
    /// traffic carries a number rather than a logic level.
    supply: Option<boundary_supply::SupplyDerivation>,
    family: Option<String>,
    /// The instance and port whose discrete side meets the node: an HDL
    /// instance's port, or the first XSPICE port on it. One bit of a bus
    /// carries its index, `q[3]`.
    port: Option<(String, String)>,
    /// The Verilog-AMS connect module selected for this boundary, when the
    /// design has a `connectrules` block that reaches it.
    ///
    /// This is the extension `plan_xspice_auto_bridges` documented and
    /// deliberately did not carry until something produced it: one field
    /// naming the selected module, read by materialization, rather than a
    /// second pass that decides boundaries again. `None` is a design with no
    /// connect rules, which is every design that had none before this field
    /// existed — and materialization takes exactly the path it took then.
    #[cfg(feature = "veriloga")]
    connect_module: Option<connect_modules::PlannedConnectModule>,
}

#[derive(Debug, Clone)]
struct XspiceAutoBridgeNodeMetadata {
    vcc: Option<crate::Value>,
    family: Option<String>,
}

#[derive(Debug, Clone)]
struct XspiceAutoBridgeFamilyCandidate {
    depth: usize,
    family: String,
}

#[derive(Debug, Clone, Copy)]
enum XspiceAutoBridgeOutputBranch {
    Scalar { port_idx: usize },
    Vector { port_idx: usize, element_idx: usize },
}

#[derive(Debug, Default, Clone, Copy)]
struct XspiceAutoBridgeUsage {
    digital_input: bool,
    digital_output: bool,
    digital_inout: bool,
}

/// Which directions of real-valued event traffic a node carries.
///
/// The real-valued analogue of [`XspiceAutoBridgeUsage`], and separate from it
/// because the two node worlds meet the matrix through different models: a
/// digital node needs a threshold and a supply, a real one needs neither.
///
/// A node that carries a real event *output* is driven by a model, so the
/// bridge it needs is `real_to_v` — carry that event into the matrix. A node
/// that carries only a real event *input* has no driver at all, so the bridge
/// it needs is the observer `v_to_real` — sample the matrix into the event.
/// Output wins when a node has both, because a driven event needs no observer
/// and observing one would publish a second value onto a net that already has
/// one.
#[derive(Debug, Default, Clone, Copy)]
struct XspiceRealBridgeUsage {
    real_input: bool,
    real_output: bool,
}

#[derive(Debug, Default, Clone, Copy)]
struct XspiceExplicitDigitalBridgeCoverage {
    adc: bool,
    dac: bool,
    bidi: bool,
}

impl XspiceExplicitDigitalBridgeCoverage {
    fn register(&mut self, kind: XspiceAutoBridgeKind) {
        match kind {
            XspiceAutoBridgeKind::Adc => self.adc = true,
            XspiceAutoBridgeKind::Dac => self.dac = true,
            XspiceAutoBridgeKind::Bidi => self.bidi = true,
            XspiceAutoBridgeKind::RealToV | XspiceAutoBridgeKind::VToReal => {}
            #[cfg(feature = "veriloga")]
            XspiceAutoBridgeKind::RealBidi => {}
        }
    }

    fn covers_adc(self) -> bool {
        self.adc || self.bidi
    }

    fn covers_dac(self) -> bool {
        self.dac || self.bidi
    }

    fn covers_bidi(self) -> bool {
        self.bidi || (self.adc && self.dac)
    }
}

impl XspiceAutoBridgeUsage {
    fn register(&mut self, direction: crate::xspice::PortDirection) {
        match direction {
            crate::xspice::PortDirection::In => self.digital_input = true,
            crate::xspice::PortDirection::Out => self.digital_output = true,
            crate::xspice::PortDirection::InOut => self.digital_inout = true,
        }
    }

    fn bridge_kind(
        self,
        coverage: XspiceExplicitDigitalBridgeCoverage,
    ) -> Option<XspiceAutoBridgeKind> {
        if self.digital_inout {
            if coverage.covers_bidi() {
                None
            } else {
                Some(XspiceAutoBridgeKind::Bidi)
            }
        } else if self.digital_input && self.digital_output {
            match (coverage.covers_adc(), coverage.covers_dac()) {
                (true, true) => None,
                (true, false) => Some(XspiceAutoBridgeKind::Dac),
                (false, true) => Some(XspiceAutoBridgeKind::Adc),
                (false, false) => Some(XspiceAutoBridgeKind::Bidi),
            }
        } else if self.digital_input && !coverage.covers_adc() {
            Some(XspiceAutoBridgeKind::Adc)
        } else if self.digital_output && !coverage.covers_dac() {
            Some(XspiceAutoBridgeKind::Dac)
        } else {
            None
        }
    }
}

fn direction_outputs_events(direction: crate::xspice::PortDirection) -> bool {
    matches!(
        direction,
        crate::xspice::PortDirection::Out | crate::xspice::PortDirection::InOut
    )
}

fn insert_non_ground_node(nodes: &mut BTreeSet<usize>, node: usize) {
    if node > 0 {
        nodes.insert(node);
    }
}

/// Whether a mixed module drives an analog node a device other than an
/// inserted converter touches (`loaded`): through a code model that reads an
/// event net the module drives and has a continuous output on that node, as
/// the D/A converter elaboration puts on a module output does.
#[cfg(feature = "veriloga")]
fn mixed_module_drives_analog_load(circuit: &CircuitData, loaded: &BTreeSet<usize>) -> bool {
    let driven: BTreeSet<usize> = circuit
        .mixed_signal_hosts
        .iter()
        .flat_map(crate::xspice::verilog::MixedSignalHost::driven_event_nodes)
        .collect();
    if driven.is_empty() {
        return false;
    }
    circuit.xspice_instances.iter().any(|instance| {
        let mut reads_module = false;
        instance.for_each_event_input_net(|_, node| reads_module |= driven.contains(&node));
        if !reads_module || !instance.drives_continuous_outputs() {
            return false;
        }
        let mut nodes = BTreeSet::new();
        for index in 0..instance.ports().len() {
            if let Some(connection) = instance.connection_at(index) {
                collect_analog_connection_nodes(&mut nodes, connection);
            }
        }
        nodes.iter().any(|node| loaded.contains(node))
    })
}

fn collect_flat_analog_nodes(
    nodes: &mut BTreeSet<usize>,
    circuit: &CircuitData,
    flat_elements: &[Element],
) {
    #[cfg(feature = "veriloga")]
    for host in &circuit.mixed_signal_hosts {
        nodes.extend(host.electrical_terminal_nodes().filter(|node| *node > 0));
    }
    // Generated bridge subcircuits are absent from the source element list.
    // Include their R/C/L terminals so a template cannot make an electrically
    // loaded event endpoint look like a direct event net.
    for stamp in circuit
        .resistors
        .stamps
        .iter()
        .chain(&circuit.capacitors.stamps)
    {
        insert_non_ground_node(nodes, stamp.pp.row);
        insert_non_ground_node(nodes, stamp.nn.row);
    }
    for &node in circuit
        .inductors
        .node_pos
        .iter()
        .chain(&circuit.inductors.node_neg)
    {
        insert_non_ground_node(nodes, node);
    }
    for element in flat_elements {
        if matches!(element.kind, ElementKind::Xspice { .. }) {
            continue;
        }
        #[cfg(feature = "veriloga")]
        if let Some(host) = circuit
            .mixed_signal_hosts
            .iter()
            .find(|host| host.instance_name() == element.name)
        {
            for node in host.electrical_terminal_nodes() {
                insert_non_ground_node(nodes, node);
            }
            continue;
        }
        // A controlled source or a switch reads its controlling pair as a
        // voltage, an electrical use the terminal list leaves out.
        let control = match &element.kind {
            ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
                Some([&control_nodes.0, &control_nodes.1])
            }
            ElementKind::VSwitch {
                control_pos,
                control_neg,
                ..
            } => Some([control_pos, control_neg]),
            _ => None,
        };
        for node_name in element.nodes.iter().chain(control.into_iter().flatten()) {
            if let Some(node) = circuit.get_node_by_name(node_name) {
                insert_non_ground_node(nodes, node);
            }
        }
    }
    // A voltage read is an electrical use even if the node is absent from
    // the element's terminal list: every node any of the circuit's compiled
    // expressions reads, after parameter and expression lowering.
    for program in circuit.expressions() {
        for name in program.node_map.keys() {
            if let Some(node) = circuit.get_node_by_name(name) {
                insert_non_ground_node(nodes, node);
            }
        }
    }
}

fn collect_analog_connection_nodes(
    nodes: &mut BTreeSet<usize>,
    connection: &crate::xspice::PortConnection,
) {
    use crate::xspice::{AnalogInputConnection, PortConnection};

    match connection {
        PortConnection::Analog(node) => insert_non_ground_node(nodes, *node),
        PortConnection::Differential(pos, neg)
        | PortConnection::CurrentProbe { pos, neg, .. }
        | PortConnection::VoltageOutput { pos, neg }
        | PortConnection::CurrentOutput { pos, neg }
        | PortConnection::Hybrid { pos, neg, .. } => {
            insert_non_ground_node(nodes, *pos);
            insert_non_ground_node(nodes, *neg);
        }
        PortConnection::AnalogVector(vector) => {
            for node in vector {
                insert_non_ground_node(nodes, *node);
            }
        }
        PortConnection::TypedAnalogVector(vector) => {
            for connection in vector {
                match connection {
                    AnalogInputConnection::Node(node) => insert_non_ground_node(nodes, *node),
                    AnalogInputConnection::Differential(pos, neg)
                    | AnalogInputConnection::CurrentProbe { pos, neg, .. }
                    | AnalogInputConnection::VoltageOutput { pos, neg }
                    | AnalogInputConnection::CurrentOutput { pos, neg }
                    | AnalogInputConnection::Hybrid { pos, neg, .. } => {
                        insert_non_ground_node(nodes, *pos);
                        insert_non_ground_node(nodes, *neg);
                    }
                    AnalogInputConnection::BranchCurrent { .. }
                    | AnalogInputConnection::NamedBranchCurrent { .. }
                    | AnalogInputConnection::NamedCurrentSource { .. } => {}
                }
            }
        }
        PortConnection::Digital(_)
        | PortConnection::DigitalInverted(_)
        | PortConnection::Real(_)
        | PortConnection::DigitalVector(_)
        | PortConnection::DigitalVectorMapped(_)
        | PortConnection::RealVector(_)
        | PortConnection::BranchCurrent { .. }
        | PortConnection::NamedBranchCurrent { .. }
        | PortConnection::NamedCurrentSource { .. }
        | PortConnection::Null => {}
    }
}

/// Count the event endpoints each code model puts on a node.
///
/// The counting mirror of `mark_xspice_event_connection_nets`: every connection
/// that gives a net a discrete kind is one discrete endpoint on it. The mixed
/// boundary classifier needs how MANY meet on a net, not merely whether any
/// does, because one discrete endpoint alone leaves the net analog.
#[cfg(feature = "veriloga")]
fn count_discrete_connection_endpoints(
    endpoints: &mut BTreeMap<usize, usize>,
    connection: &crate::xspice::PortConnection,
) {
    for node in connection.event_nodes().filter(|node| *node > 0) {
        *endpoints.entry(node).or_insert(0) += 1;
    }
}

fn register_digital_connection_family(
    nodes: &mut BTreeMap<usize, XspiceAutoBridgeFamilyCandidate>,
    connection: &crate::xspice::PortConnection,
    family: Option<&str>,
    depth: usize,
) {
    let Some(family) = family.map(str::trim).filter(|family| !family.is_empty()) else {
        return;
    };
    for node in connection.digital_nodes().filter(|node| *node > 0) {
        if nodes.get(&node).is_none_or(|held| depth > held.depth) {
            nodes.insert(
                node,
                XspiceAutoBridgeFamilyCandidate {
                    depth,
                    family: family.to_string(),
                },
            );
        }
    }
}

fn xspice_instance_hierarchy_depth(name: &str) -> usize {
    name.bytes().filter(|byte| *byte == b'.').count()
}

fn register_real_connection_nodes(
    nodes: &mut BTreeMap<usize, XspiceRealBridgeUsage>,
    connection: &crate::xspice::PortConnection,
    direction: crate::xspice::PortDirection,
) {
    use crate::xspice::PortDirection;

    let outputs = direction_outputs_events(direction);
    let inputs = matches!(direction, PortDirection::In | PortDirection::InOut);
    if !outputs && !inputs {
        return;
    }
    for node in connection.real_nodes().filter(|node| *node > 0) {
        let usage = nodes.entry(node).or_default();
        usage.real_output |= outputs;
        usage.real_input |= inputs;
    }
}

fn is_xspice_digital_bridge_model(model_name: &str) -> bool {
    model_name.eq_ignore_ascii_case("adc_bridge")
        || model_name.eq_ignore_ascii_case("dac_bridge")
        || model_name.eq_ignore_ascii_case("bidi_bridge")
}

fn is_xspice_real_bridge_model(model_name: &str) -> bool {
    model_name.eq_ignore_ascii_case("real_to_v") || model_name.eq_ignore_ascii_case("r_to_v")
}

fn explicit_digital_bridge_kind_for_port(
    model_name: &str,
    port: &crate::xspice::PortSpec,
) -> Option<XspiceAutoBridgeKind> {
    use crate::xspice::{PortDirection, PortType};

    if port.default_type != PortType::Digital {
        return None;
    }

    if model_name.eq_ignore_ascii_case("adc_bridge") && port.direction == PortDirection::Out {
        Some(XspiceAutoBridgeKind::Adc)
    } else if model_name.eq_ignore_ascii_case("dac_bridge") && port.direction == PortDirection::In {
        Some(XspiceAutoBridgeKind::Dac)
    } else if model_name.eq_ignore_ascii_case("bidi_bridge")
        && port.direction == PortDirection::InOut
        && port.name.eq_ignore_ascii_case("d")
    {
        Some(XspiceAutoBridgeKind::Bidi)
    } else {
        None
    }
}

/// Plans the converters of the code models' event ports: the three digital
/// bridges, and the two real-event ones added by the `Real` arm below.
///
/// The ports of Verilog modules have a planner of their own,
/// [`mixed_boundaries::plan_conversions`], because the two worlds convert
/// different nets: ngspice puts one bridge on a node that has both kinds of
/// connection, the LRM converts at each port. `module_nodes` are the nodes this
/// planner leaves to that one. The converters of both are added to the circuit
/// by [`add_planned_xspice_auto_bridges`].
///
/// # Where a Verilog-AMS connect module joins
///
/// Verilog-AMS LRM 2.4 clause 7 decides three things about a mixed-discipline
/// net — which connect module bridges it, where the instance goes, and which
/// of its ports binds to which side. Those decisions are the front end's, in
/// `rspice_veriloga::connect`, because they are about *disciplines*, and a
/// discipline is a language construct nothing in this crate represents: this
/// planner reads XSPICE port types, which say analog-or-event and nothing
/// about which analog.
///
/// What a connect module changes is *which model* bridges a node, not whether
/// the node is a boundary or where the boundary is. So the extension this
/// planner takes is one more field on [`PlannedXspiceAutoBridge`] naming the
/// selected module, read by materialization — not a second pass that decides
/// boundaries again. That field is
/// [`PlannedXspiceAutoBridge::connect_module`], and its producer is
/// [`connect_modules::select_for_boundary`], which runs *after* this planner
/// and over its answers: this decides where the boundaries are, clause 7
/// decides what goes on them.
///
/// A Verilog-AMS hierarchy elaborated into [`CircuitData`] nodes is still
/// missing, and it is still what a general connect-module route needs — the
/// hierarchical placement of section 7.8.4's rule 2, and `split` mode's
/// per-port instances, both live there. What a flat deck presents instead is
/// the smallest signal clause 7 describes, one node and one instance port, and
/// [`connect_modules`] builds exactly that rather than approximating it.
fn plan_xspice_auto_bridges(
    circuit: &CircuitData,
    flat_elements: &[Element],
    bridge_metadata: &BTreeMap<usize, XspiceAutoBridgeNodeMetadata>,
    supplies: &boundary_supply::BoundarySupplies,
    module_nodes: &BTreeSet<usize>,
    template_cards: &TemplateCards,
) -> Result<Vec<PlannedXspiceAutoBridge>, SimulationError> {
    if circuit.xspice_instances.is_empty() {
        return Ok(Vec::new());
    }
    let mut analog_nodes = BTreeSet::new();
    let mut digital_nodes: BTreeMap<usize, XspiceAutoBridgeUsage> = BTreeMap::new();
    let mut digital_node_families = BTreeMap::new();
    let mut real_nodes: BTreeMap<usize, XspiceRealBridgeUsage> = BTreeMap::new();
    let mut explicit_digital_bridge_coverage: BTreeMap<usize, XspiceExplicitDigitalBridgeCoverage> =
        BTreeMap::new();
    let mut explicit_real_bridge_nodes = BTreeSet::new();

    collect_flat_analog_nodes(&mut analog_nodes, circuit, flat_elements);
    // A net whose code models join a mixed module's digital segment
    // (`module_nodes`, `mixed_boundaries::shared_segment_nodes`) is the
    // module route's to split (`mixed_boundaries::plan_conversions`), so no
    // bridge is planned here. A code model that only reads a net several
    // module ports convert on is bridged here like any other. A template's
    // card is a bridge itself, and its own nets are not bridged.

    for instance in &circuit.xspice_instances {
        if template_cards.wrote(&instance.name) {
            continue;
        }
        let explicit_digital_bridge = is_xspice_digital_bridge_model(instance.model_name());
        let explicit_real_bridge = is_xspice_real_bridge_model(instance.model_name());
        for (port_idx, port) in instance.ports().iter().enumerate() {
            let Some(connection) = instance.connection_at(port_idx) else {
                continue;
            };

            if explicit_digital_bridge {
                if let Some(kind) =
                    explicit_digital_bridge_kind_for_port(instance.model_name(), port)
                {
                    for node in connection.digital_nodes().filter(|node| *node > 0) {
                        explicit_digital_bridge_coverage
                            .entry(node)
                            .or_default()
                            .register(kind);
                    }
                }
                continue;
            }
            if explicit_real_bridge {
                for node in connection.real_nodes() {
                    insert_non_ground_node(&mut explicit_real_bridge_nodes, node);
                }
                continue;
            }

            collect_analog_connection_nodes(&mut analog_nodes, connection);
            if port.default_type == crate::xspice::PortType::Digital {
                for node in connection.digital_nodes().filter(|node| *node > 0) {
                    digital_nodes
                        .entry(node)
                        .or_default()
                        .register(port.direction);
                }
                register_digital_connection_family(
                    &mut digital_node_families,
                    connection,
                    instance.string_param("family"),
                    xspice_instance_hierarchy_depth(&instance.name),
                );
            } else if port.default_type == crate::xspice::PortType::Real {
                register_real_connection_nodes(&mut real_nodes, connection, port.direction);
            }
        }
    }

    let node_names = circuit.node_names_sorted();
    let mut planned: Vec<PlannedXspiceAutoBridge> = digital_nodes
        .into_iter()
        .filter_map(|(node, usage)| {
            if !analog_nodes.contains(&node) || module_nodes.contains(&node) {
                return None;
            }
            let coverage = explicit_digital_bridge_coverage
                .get(&node)
                .copied()
                .unwrap_or_default();
            let metadata = bridge_metadata.get(&node);
            usage.bridge_kind(coverage).map(|kind| {
                // The scoped `vcc` a hierarchical instance carries outranks
                // the design-wide parameter, which outranks whatever reaches
                // the net: one precedence, stated once, in the resolver both
                // boundary routes use.
                let supply = supplies.resolve(
                    &xspice_auto_bridge_node_label(Some(&node_names), node),
                    metadata.and_then(|metadata| metadata.vcc),
                );
                PlannedXspiceAutoBridge {
                    node,
                    event_node: None,
                    kind,
                    vcc: supply.level,
                    supply: Some(supply.derivation),
                    family: digital_node_families
                        .get(&node)
                        .map(|candidate: &XspiceAutoBridgeFamilyCandidate| candidate.family.clone())
                        .or_else(|| metadata.and_then(|metadata| metadata.family.clone())),
                    port: None,
                    #[cfg(feature = "veriloga")]
                    connect_module: None,
                }
            })
        })
        .collect();

    planned.extend(real_nodes.into_iter().filter_map(|(node, usage)| {
        if !analog_nodes.contains(&node) || module_nodes.contains(&node) {
            return None;
        }
        let kind = if usage.real_output {
            // An explicit `real_to_v`/`r_to_v` already reading this event net
            // is the bridge, so a second one is not planned. That suppression
            // is the driver direction's alone: an explicit reader is not a
            // *producer*, so it says nothing about whether the observer below
            // is needed.
            if explicit_real_bridge_nodes.contains(&node) {
                return None;
            }
            XspiceAutoBridgeKind::RealToV
        } else if usage.real_input {
            // Nothing drives this real event net and an analog node carries
            // the same name, so the value the reader wants is the node's. An
            // explicit `v_to_real` publishing here would have set
            // `real_output` above, which is why no separate coverage set is
            // needed to keep the two from both firing.
            XspiceAutoBridgeKind::VToReal
        } else {
            return None;
        };
        Some(PlannedXspiceAutoBridge {
            node,
            event_node: None,
            kind,
            vcc: 0.0,
            supply: None,
            family: None,
            port: None,
            // Real-valued event traffic is not a discipline boundary: a
            // `wreal` carries a real number, not a discipline's potential and
            // flow, so clause 7 has nothing to say about it.
            #[cfg(feature = "veriloga")]
            connect_module: None,
        })
    }));

    if !planned.is_empty() {
        let owners = event_port_owners(circuit);
        for bridge in &mut planned {
            bridge.port = owners.get(&bridge.node).cloned();
        }
    }
    template_cards.leave_unserved(circuit, &mut planned, false)?;
    Ok(planned)
}

/// The XSPICE instance and port that made each node discrete: the first one
/// on it, in instance order. An element of a vector port wider than one is
/// `out[2]`, counted from zero as the instance line lists it.
///
/// Clause 7's `PortLink` names them, and a converter's insertion record says
/// which port its boundary is. It is a second walk over the instances rather
/// than a field on the planner's own traversal so that a deck with no
/// boundary pays nothing.
fn event_port_owners(circuit: &CircuitData) -> BTreeMap<usize, (String, String)> {
    let mut owners: BTreeMap<usize, (String, String)> = BTreeMap::new();
    for instance in &circuit.xspice_instances {
        for (port_idx, port) in instance.ports().iter().enumerate() {
            let Some(connection) = instance.connection_at(port_idx) else {
                continue;
            };
            let nodes: Vec<usize> = connection.event_nodes().collect();
            for (element, &node) in nodes.iter().enumerate().filter(|(_, node)| **node > 0) {
                owners.entry(node).or_insert_with(|| {
                    let port = if nodes.len() > 1 {
                        format!("{}[{element}]", port.name)
                    } else {
                        port.name.clone()
                    };
                    (instance.name.clone(), port)
                });
            }
        }
    }
    owners
}

/// The record of a converter about to be inserted for `bridge`: its boundary,
/// port and direction, before what converts it.
fn converter_record(
    boundary: String,
    bridge: &PlannedXspiceAutoBridge,
    kind: crate::circuit::ConverterKind,
    module: String,
    instance: String,
    rules: crate::circuit::ConverterSource,
) -> crate::circuit::ConverterInsertion {
    use crate::xspice::PortDirection;
    let direction = match bridge.kind {
        XspiceAutoBridgeKind::Adc | XspiceAutoBridgeKind::VToReal => PortDirection::In,
        XspiceAutoBridgeKind::Dac | XspiceAutoBridgeKind::RealToV => PortDirection::Out,
        XspiceAutoBridgeKind::Bidi => PortDirection::InOut,
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => PortDirection::InOut,
    };
    crate::circuit::ConverterInsertion::new(
        boundary,
        bridge
            .port
            .as_ref()
            .map(|(instance, port)| format!("{instance}.{port}")),
        direction,
        kind,
        module,
        instance,
        rules,
    )
}

/// Say where each planned bridge's supply came from, or refuse to guess.
///
/// This runs after clause 7 has attached its connect modules and before any
/// bridge is materialized, because a `connectrules` block stating `vsup` is
/// the answer for that boundary: the rail the deck happens to have is then
/// neither used nor worth a sentence. Everything else is either the deck's own
/// parameter (silent, as always), one rail (named), no rail (the 3.3 V default,
/// named), or more than one rail, which is the refusal.
///
/// A bridge a user auto-bridge template materializes is the template's card,
/// converting against the static level: it is never bound live, so it is
/// never reported as live. Its insertion record says it is static.
fn report_planned_xspice_auto_bridge_supplies(
    circuit: &CircuitData,
    bridges: &[PlannedXspiceAutoBridge],
    supplies: &boundary_supply::BoundarySupplies,
    templates: &[XspiceAutoBridgeTemplate],
    source_path: Option<&Path>,
    family_enabled: bool,
) -> Result<(), SimulationError> {
    if bridges.iter().all(|bridge| bridge.supply.is_none()) {
        return Ok(());
    }
    let node_names = circuit.node_names_sorted();
    let templates =
        xspice_auto_bridge_effective_templates(templates, bridges, source_path, family_enabled);
    for bridge in bridges {
        let Some(derivation) = bridge.supply.as_ref() else {
            continue;
        };
        let node_label = xspice_auto_bridge_node_label(Some(&node_names), bridge.node);
        if find_xspice_auto_bridge_template(&templates, bridge, family_enabled).is_some() {
            supplies.report(&node_label, derivation, false)?;
            continue;
        }
        #[cfg(feature = "veriloga")]
        if let Some(selected) = bridge.connect_module.as_ref() {
            // An authored module's supply ports say what they are wired to:
            // an inferred rail as any inferred supply is, the rest as the
            // statement, attribute or default that bound them.
            if !selected.supply_bindings.is_empty() {
                for binding in &selected.supply_bindings {
                    match &binding.inferred {
                        Some(derivation) => supplies.report(&node_label, derivation, true)?,
                        None => boundary_supply::report_supply_port(
                            &node_label,
                            &selected.name,
                            binding,
                        ),
                    }
                }
                continue;
            }
            if let connect_modules::SupplyAuthority::Statement { net, .. } =
                connect_modules::planned_supply_authority(bridge)
            {
                if let Some(net) = net {
                    boundary_supply::report_declared_live(&node_label, net);
                }
                continue;
            }
            // An authored body converts against its supply ports and the
            // supply its statement states, and against nothing else: with
            // neither, no supply is consulted, so none is reported.
            if selected.signature().is_none() && !selected.states_supply() {
                continue;
            }
        }
        supplies.report(
            &node_label,
            derivation,
            boundary_supply::live_supply_net(bridge).is_some(),
        )?;
    }
    Ok(())
}

/// Resolve the analog-interface parameters carried by a PSpice/Xyce `DIG`
/// model referenced by a lowered U-device.  The digital XSPICE primitives use
/// their own model parameters, while Xyce's U-device frontend additionally
/// needs the DIG card to drive the external analog output network.  Keep this
/// translation at the builder boundary so authored model cards remain the
/// single source of truth and ordinary XSPICE instances are unaffected.
fn pspice_u_dig_model_params(
    netlist: &Netlist,
    model: &str,
    timing: Option<&crate::netlist::PspiceUTiming>,
) -> Vec<(String, crate::Value)> {
    let is_xyce_dig_model = model.eq_ignore_ascii_case("xyce_d_tff")
        || matches!(
            model.to_ascii_lowercase().as_str(),
            "d_dff"
                | "d_dlatch"
                | "d_jkff"
                | "d_and"
                | "d_add"
                | "d_buffer"
                | "d_inverter"
                | "d_nand"
                | "d_nor"
                | "d_or"
                | "d_xnor"
                | "d_xor"
                | "xyce_d_and"
                | "xyce_d_add"
                | "xyce_d_buffer"
                | "xyce_d_inverter"
                | "xyce_d_nand"
                | "xyce_d_nor"
                | "xyce_d_or"
                | "xyce_d_xnor"
                | "xyce_d_xor"
                | "xyce_d_dff"
                | "xyce_d_dlatch"
                | "xyce_d_jkff"
        );
    if !is_xyce_dig_model {
        return Vec::new();
    }

    let mut params = timing
        .and_then(|timing| timing.timing_model.as_deref())
        .and_then(|name| find_model_def(netlist, name))
        .filter(|model_def| model_def.model_type.eq_ignore_ascii_case("DIG"))
        .map(|model_def| model_def.params.clone())
        .unwrap_or_default();
    // Xyce ignores a U-device card's VLO, VHI and VREF: its rails are DPWR
    // and DGND, and its inputs read against DGND (N_DEV_Digital.C).
    if timing.is_none_or(|timing| timing.xyce_y_rail_nodes.is_none()) {
        params.retain(|(name, _)| {
            !["vlo", "vhi", "vref"]
                .iter()
                .any(|rail| name.eq_ignore_ascii_case(rail))
        });
    }
    // Xyce's DIGINITSTATE reaches every flip-flop and latch, and nothing else.
    if let Some(state) = netlist.options.digital_init_state
        && matches!(
            model.to_ascii_lowercase().as_str(),
            "xyce_d_tff" | "xyce_d_dff" | "xyce_d_dlatch" | "xyce_d_jkff"
        )
    {
        params.push(("diginitstate".to_string(), crate::Value::from(state)));
    }
    params
}

fn pspice_u_dig_gate_model(
    netlist: &Netlist,
    model: &str,
    timing: Option<&crate::netlist::PspiceUTiming>,
) -> Option<&'static str> {
    let timing = timing?;
    let timing_model = find_model_def(netlist, timing.timing_model.as_deref()?)?;
    if !timing_model.model_type.eq_ignore_ascii_case("DIG") {
        return None;
    }
    // A Y-device's rails come from its card and its line's rail nodes.
    if timing.xyce_y_rail_nodes.is_none() {
        timing.power_pins.as_ref()?;
    }

    match model.to_ascii_lowercase().as_str() {
        "d_dff" => Some("xyce_d_dff"),
        "d_dlatch" => Some("xyce_d_dlatch"),
        "d_jkff" => Some("xyce_d_jkff"),
        "d_add" => Some("xyce_d_add"),
        "d_and" => Some("xyce_d_and"),
        "d_buffer" => Some("xyce_d_buffer"),
        "d_inverter" => Some("xyce_d_inverter"),
        "d_nand" => Some("xyce_d_nand"),
        "d_nor" => Some("xyce_d_nor"),
        "d_or" => Some("xyce_d_or"),
        "d_xnor" => Some("xyce_d_xnor"),
        "d_xor" => Some("xyce_d_xor"),
        _ => None,
    }
}

fn pspice_u_dig_gate_ports(
    ports: &[XspicePort],
    rails: &[XspicePort; 3],
    model: &str,
) -> Option<Vec<XspicePort>> {
    let model_lower = model.to_ascii_lowercase();
    let sequential_input_count = match model_lower.as_str() {
        "d_dff" | "d_dlatch" => Some(4),
        "d_jkff" => Some(5),
        _ => None,
    };
    let (inputs, outputs): (Vec<XspicePort>, Vec<XspicePort>) =
        if let Some(input_count) = sequential_input_count {
            if ports.len() != input_count + 2 {
                return None;
            }
            (ports[..input_count].to_vec(), ports[input_count..].to_vec())
        } else if model.eq_ignore_ascii_case("d_add") {
            let [inputs, sum, carry] = ports else {
                return None;
            };
            (vec![inputs.clone()], vec![sum.clone(), carry.clone()])
        } else {
            let [inputs, output] = ports else {
                return None;
            };
            (vec![inputs.clone()], vec![output.clone()])
        };
    let analog_inputs = if sequential_input_count.is_some() {
        let nodes = inputs
            .iter()
            .map(|input| match input {
                // The active-low marker is a digital-domain semantic.  The
                // finite-output model receives the physical analog voltage
                // and applies the PREB/CLRB truth table itself.
                XspicePort::Digital(node)
                | XspicePort::DigitalInverted(node)
                | XspicePort::ExplicitDigital(node)
                | XspicePort::Analog(node) => Some(node.clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        XspicePort::AnalogVector(nodes)
    } else {
        let input = inputs.first()?;
        match input {
            XspicePort::Digital(node)
            | XspicePort::ExplicitDigital(node)
            | XspicePort::Analog(node) => XspicePort::Analog(node.clone()),
            XspicePort::DigitalVector(nodes) | XspicePort::AnalogVector(nodes) => {
                XspicePort::AnalogVector(nodes.clone())
            }
            _ => return None,
        }
    };
    // DPWR and DGND come first and the input reference last, as the DIG
    // models list them.
    let [dpwr, dgnd, reference] = rails.clone();
    let mut effective_ports = vec![dpwr, dgnd, analog_inputs];
    for output in outputs {
        let analog_output = match output {
            XspicePort::Digital(node)
            | XspicePort::ExplicitDigital(node)
            | XspicePort::Analog(node)
            | XspicePort::Conductance(node) => XspicePort::Conductance(node.clone()),
            _ => return None,
        };
        effective_ports.push(analog_output);
    }
    effective_ports.push(reference);
    Some(effective_ports)
}

/// A DIG device's three rail ports, DPWR, DGND and its input reference, or
/// `None` for a U-device without power pins.
///
/// A U-device's rails are its DPWR and DGND pins, and it reads its inputs
/// against DGND. A Y-device has a rail node for each of VLO, VHI and VREF
/// that its card leaves out, in that order (`N_DEV_Digital.C`); a rail its
/// card gives is left open here and read from the card. A line whose rail
/// nodes do not match its card is refused.
fn dig_rail_ports(
    netlist: &Netlist,
    element_name: &str,
    model: &str,
    timing: Option<&crate::netlist::PspiceUTiming>,
) -> Result<Option<[XspicePort; 3]>, SimulationError> {
    let Some(timing) = timing else {
        return Ok(None);
    };
    let Some(rail_nodes) = timing.xyce_y_rail_nodes.as_ref() else {
        return Ok(timing.power_pins.as_ref().map(|(dpwr, dgnd)| {
            [
                XspicePort::Analog(dpwr.clone()),
                XspicePort::Analog(dgnd.clone()),
                XspicePort::Null,
            ]
        }));
    };
    let refuse = |kind, message: String| -> Result<Option<[XspicePort; 3]>, SimulationError> {
        Err(crate::ElaborationError::new(kind, message)
            .instance(element_name)
            .module(model)
            .into())
    };
    let timing_model = timing.timing_model.as_deref().unwrap_or_default();
    let Some(card) = find_model_def(netlist, timing_model)
        .filter(|card| card.model_type.eq_ignore_ascii_case("DIG"))
    else {
        return refuse(
            crate::ElaborationErrorKind::UnknownModule,
            format!(
                "Xyce digital device {element_name} names model {timing_model}, which is not a DIG card"
            ),
        );
    };
    let omitted: Vec<&str> = ["VLO", "VHI", "VREF"]
        .into_iter()
        .filter(|rail| {
            !card
                .params
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(rail))
        })
        .collect();
    if omitted.len() != rail_nodes.len() {
        let count = |n: usize| match n {
            1 => "1 rail node".to_string(),
            n => format!("{n} rail nodes"),
        };
        let left_out = match omitted.as_slice() {
            [] => "none of VLO, VHI and VREF".to_string(),
            [only] => (*only).to_string(),
            [first, last] => format!("{first} and {last}"),
            [first, second, last] => format!("{first}, {second} and {last}"),
            _ => unreachable!("a card leaves out at most three rails"),
        };
        return refuse(
            crate::ElaborationErrorKind::PortCount,
            format!(
                "Xyce digital device {element_name} names {}, but its DIG card {} leaves out \
                 {left_out}. Xyce gives a Y-device one rail node, ahead of its pins, for each \
                 of VLO, VHI and VREF its card leaves out, so this line needs {}.",
                count(rail_nodes.len()),
                card.name,
                count(omitted.len())
            ),
        );
    }
    let node_for = |rail: &str| {
        omitted
            .iter()
            .position(|omitted| *omitted == rail)
            .map_or(XspicePort::Null, |index| {
                XspicePort::Analog(rail_nodes[index].clone())
            })
    };
    Ok(Some([node_for("VHI"), node_for("VLO"), node_for("VREF")]))
}

fn merge_pspice_u_numeric_params(
    base: &[(String, crate::Value)],
    overrides: &[(String, crate::Value)],
) -> Vec<(String, crate::Value)> {
    let mut merged = base.to_vec();
    for (name, value) in overrides {
        if let Some(existing) = merged
            .iter_mut()
            .find(|(existing_name, _)| existing_name.eq_ignore_ascii_case(name))
        {
            existing.1 = *value;
        } else {
            merged.push((name.clone(), *value));
        }
    }
    merged
}

fn xspice_auto_bridge_scoped_metadata(
    circuit: &CircuitData,
    hints: &[XspiceAutoBridgeNodeHint],
) -> BTreeMap<usize, XspiceAutoBridgeNodeMetadata> {
    let mut best_by_node: BTreeMap<usize, (usize, XspiceAutoBridgeNodeMetadata)> = BTreeMap::new();
    for hint in hints {
        let Some(node) = circuit.get_node_by_name(&hint.node) else {
            continue;
        };
        if node == 0 {
            continue;
        }
        let metadata = XspiceAutoBridgeNodeMetadata {
            vcc: hint.vcc,
            family: hint.family.clone(),
        };
        if metadata.vcc.is_none() && metadata.family.is_none() {
            continue;
        }
        match best_by_node.get_mut(&node) {
            Some((depth, existing)) if hint.depth > *depth => {
                *depth = hint.depth;
                *existing = metadata;
            }
            Some(_) => {}
            None => {
                best_by_node.insert(node, (hint.depth, metadata));
            }
        }
    }
    best_by_node
        .into_iter()
        .map(|(node, (_, metadata))| (node, metadata))
        .collect()
}

fn xspice_auto_bridge_node_label(node_names: Option<&[String]>, node: usize) -> String {
    if node == 0 {
        return "0".to_string();
    }

    node_names
        .and_then(|names| names.get(node - 1))
        .cloned()
        .unwrap_or_else(|| node.to_string())
}

fn xspice_auto_bridge_kind_label(kind: XspiceAutoBridgeKind) -> &'static str {
    match kind {
        XspiceAutoBridgeKind::Adc => "analog-to-digital",
        XspiceAutoBridgeKind::Dac => "digital-to-analog",
        XspiceAutoBridgeKind::Bidi => "bidirectional digital/analog",
        XspiceAutoBridgeKind::RealToV => "real-to-voltage",
        XspiceAutoBridgeKind::VToReal => "voltage-to-real",
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => "bidirectional real/electrical",
    }
}

fn xspice_auto_bridge_generated_card(
    bridge: &PlannedXspiceAutoBridge,
    instance_name: &str,
    node_label: &str,
    event_label: &str,
) -> Option<String> {
    let vcc = bridge.vcc;
    let low = boundary_supply::driven_low(bridge).unwrap_or(0.0);
    let half_vcc = (vcc + low) / 2.0;
    let bidi_low = if low == 0.0 {
        String::new()
    } else {
        format!(" out_low={low}")
    };
    Some(match bridge.kind {
        XspiceAutoBridgeKind::Adc => format!(
            "{instance_name} [ {node_label} ] [ {event_label} ] adc_bridge(in_low={half_vcc} in_high={half_vcc})"
        ),
        XspiceAutoBridgeKind::Dac => format!(
            "{instance_name} [ {event_label} ] [ {node_label} ] dac_bridge(out_low={low} out_high={vcc})"
        ),
        XspiceAutoBridgeKind::Bidi => format!(
            "{instance_name} [ {node_label} ] [ {event_label} ] null bidi_bridge(out_high={vcc}{bidi_low} in_low={half_vcc} in_high={half_vcc})"
        ),
        XspiceAutoBridgeKind::RealToV => {
            format!("{instance_name} {event_label} {node_label} real_to_v")
        }
        XspiceAutoBridgeKind::VToReal => {
            format!("{instance_name} {node_label} {event_label} v_to_real")
        }
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => return None,
    })
}

fn reject_disabled_xspice_auto_bridge(
    circuit: &CircuitData,
    bridges: &[PlannedXspiceAutoBridge],
) -> Result<(), SimulationError> {
    if let Some(bridge) = bridges.first() {
        let node_names = circuit.node_names_sorted();
        let node_label = xspice_auto_bridge_node_label(Some(&node_names), bridge.node);
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge insertion is disabled, but node '{}' is mixed-type and needs a {} bridge",
            node_label,
            xspice_auto_bridge_kind_label(bridge.kind)
        )));
    }
    Ok(())
}

fn xspice_auto_bridge_template_type_name(kind: XspiceAutoBridgeKind) -> &'static str {
    match kind {
        XspiceAutoBridgeKind::Adc | XspiceAutoBridgeKind::Dac | XspiceAutoBridgeKind::Bidi => "d",
        XspiceAutoBridgeKind::RealToV | XspiceAutoBridgeKind::VToReal => "real",
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => "real",
    }
}

fn xspice_auto_bridge_template_direction(kind: XspiceAutoBridgeKind) -> &'static str {
    match kind {
        // The direction names the *node's* side of the bridge, which is what a
        // deck author overriding the template has in hand. `adc_bridge` reads an
        // analog node, so does the observer; `dac_bridge` and `real_to_v` drive
        // one.
        XspiceAutoBridgeKind::Adc | XspiceAutoBridgeKind::VToReal => "in",
        XspiceAutoBridgeKind::Dac | XspiceAutoBridgeKind::RealToV => "out",
        XspiceAutoBridgeKind::Bidi => "inout",
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => "inout",
    }
}

fn find_xspice_auto_bridge_template<'a>(
    templates: &'a [XspiceAutoBridgeTemplate],
    bridge: &PlannedXspiceAutoBridge,
    family_enabled: bool,
) -> Option<&'a XspiceAutoBridgeTemplate> {
    let type_name = xspice_auto_bridge_template_type_name(bridge.kind);
    let direction = xspice_auto_bridge_template_direction(bridge.kind);

    if family_enabled
        && let Some(family) = bridge
            .family
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let family = family.strip_prefix('*').unwrap_or(family);
        if !family.is_empty() {
            let key = format!("auto_bridge_{family}_{type_name}_{direction}");
            if let Some(template) = find_xspice_auto_bridge_template_key(templates, &key) {
                return Some(template);
            }
        }
    }

    let key = format!("auto_bridge_{type_name}_{direction}");
    find_xspice_auto_bridge_template_key(templates, &key)
}

fn find_xspice_auto_bridge_template_key<'a>(
    templates: &'a [XspiceAutoBridgeTemplate],
    key: &str,
) -> Option<&'a XspiceAutoBridgeTemplate> {
    templates
        .iter()
        .rev()
        .find(|template| template.key.eq_ignore_ascii_case(key))
}

fn xspice_auto_bridge_standard_family_template(
    bridge: &PlannedXspiceAutoBridge,
    source_path: Option<&Path>,
) -> Option<XspiceAutoBridgeTemplate> {
    let family = bridge.family.as_deref()?.trim();
    if family.is_empty() || family.starts_with('*') {
        return None;
    }

    let type_name = xspice_auto_bridge_template_type_name(bridge.kind);
    let direction = xspice_auto_bridge_template_direction(bridge.kind);
    let include_file = bridge_files::family_bridge_file(family, bridge.kind);
    // A host that read the circuit's files says whether it found this one.
    let include_exists = match crate::xspice::registered_data_file(&include_file) {
        Some(contents) => !contents.is_empty(),
        None => source_path
            .and_then(Path::parent)
            .is_some_and(|folder| folder.join(&include_file).exists()),
    };
    if !include_exists {
        return None;
    }

    let key = format!("auto_bridge_{family}_{type_name}_{direction}");
    Some(XspiceAutoBridgeTemplate {
        key,
        setup_card: format!(".include {include_file}"),
        device_card: format!("Xauto_bridge%d %s %s bridge_{family}_{type_name}_{direction} vcc=%g"),
        max_nodes: Some(1),
    })
}

fn xspice_auto_bridge_effective_templates(
    templates: &[XspiceAutoBridgeTemplate],
    bridges: &[PlannedXspiceAutoBridge],
    source_path: Option<&Path>,
    family_enabled: bool,
) -> Vec<XspiceAutoBridgeTemplate> {
    let mut effective_templates = templates.to_vec();
    if !family_enabled {
        return effective_templates;
    }

    let mut seen_standard_keys = BTreeSet::new();
    for bridge in bridges {
        let Some(template) = xspice_auto_bridge_standard_family_template(bridge, source_path)
        else {
            continue;
        };
        if seen_standard_keys.insert(template.key.to_ascii_uppercase()) {
            effective_templates.push(template);
        }
    }
    effective_templates
}

enum XspiceAutoBridgeFormatArg<'a> {
    Int(usize),
    Str(&'a str),
    Float(crate::Value),
}

#[derive(Default)]
struct XspiceAutoBridgePrintfFlags {
    left_justify: bool,
    sign_plus: bool,
    sign_space: bool,
    alternate: bool,
    zero_pad: bool,
}

struct XspiceAutoBridgePrintfSpec {
    placeholder: String,
    flags: XspiceAutoBridgePrintfFlags,
    width: Option<usize>,
    precision: Option<usize>,
    specifier: char,
}

fn parse_xspice_auto_bridge_printf_spec(
    template_key: &str,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Result<XspiceAutoBridgePrintfSpec, SimulationError> {
    let mut placeholder = String::from("%");
    let mut flags = XspiceAutoBridgePrintfFlags::default();

    loop {
        let Some(&ch) = chars.peek() else {
            return Err(SimulationError::Circuit(format!(
                "Auto-bridge template '{template_key}' has a trailing '%' in format card"
            )));
        };
        match ch {
            '-' => flags.left_justify = true,
            '+' => flags.sign_plus = true,
            ' ' => flags.sign_space = true,
            '#' => flags.alternate = true,
            '0' => flags.zero_pad = true,
            _ => break,
        }
        placeholder.push(ch);
        chars.next();
    }

    let width = parse_xspice_auto_bridge_printf_digits(chars, &mut placeholder);

    let precision = if chars.peek() == Some(&'.') {
        placeholder.push('.');
        chars.next();
        Some(parse_xspice_auto_bridge_printf_digits(chars, &mut placeholder).unwrap_or(0))
    } else {
        None
    };

    if chars.peek() == Some(&'*') {
        placeholder.push('*');
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{template_key}' uses unsupported dynamic-width format placeholder {placeholder}"
        )));
    }

    match chars.peek().copied() {
        Some('h' | 'l') => {
            let length = chars.next().expect("peeked length modifier");
            placeholder.push(length);
            if chars.peek() == Some(&length) {
                placeholder.push(length);
                chars.next();
            }
        }
        Some('L' | 'j' | 'z' | 't') => {
            let length = chars.next().expect("peeked length modifier");
            placeholder.push(length);
        }
        _ => {}
    }

    let Some(specifier) = chars.next() else {
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{template_key}' has a trailing '%' in format card"
        )));
    };
    placeholder.push(specifier);

    Ok(XspiceAutoBridgePrintfSpec {
        placeholder,
        flags,
        width,
        precision,
        specifier,
    })
}

fn parse_xspice_auto_bridge_printf_digits(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    placeholder: &mut String,
) -> Option<usize> {
    let mut value = 0usize;
    let mut saw_digit = false;
    while let Some(ch) = chars.peek().copied() {
        let Some(digit) = ch.to_digit(10) else {
            break;
        };
        saw_digit = true;
        placeholder.push(ch);
        chars.next();
        value = value.saturating_mul(10).saturating_add(digit as usize);
    }
    saw_digit.then_some(value)
}

fn xspice_auto_bridge_format_len(value: &str) -> usize {
    value.chars().count()
}

fn apply_xspice_auto_bridge_string_width(
    mut value: String,
    spec: &XspiceAutoBridgePrintfSpec,
) -> String {
    let Some(width) = spec.width else {
        return value;
    };
    let len = xspice_auto_bridge_format_len(&value);
    if len >= width {
        return value;
    }

    let padding = " ".repeat(width - len);
    if spec.flags.left_justify {
        value.push_str(&padding);
        value
    } else {
        format!("{padding}{value}")
    }
}

fn xspice_auto_bridge_numeric_prefix_len(value: &str) -> usize {
    let mut prefix_len = match value.as_bytes().first().copied() {
        Some(b'+' | b'-' | b' ') => 1,
        _ => 0,
    };
    let rest = &value[prefix_len..];
    if rest.starts_with("0x") || rest.starts_with("0X") {
        prefix_len += 2;
    }
    prefix_len
}

fn apply_xspice_auto_bridge_numeric_width(
    value: String,
    spec: &XspiceAutoBridgePrintfSpec,
    zero_pad_allowed: bool,
) -> String {
    let Some(width) = spec.width else {
        return value;
    };
    let len = xspice_auto_bridge_format_len(&value);
    if len >= width {
        return value;
    }

    let pad_len = width - len;
    if spec.flags.left_justify {
        let mut padded = value;
        padded.push_str(&" ".repeat(pad_len));
        return padded;
    }

    if spec.flags.zero_pad && zero_pad_allowed {
        let prefix_len = xspice_auto_bridge_numeric_prefix_len(&value);
        let (prefix, body) = value.split_at(prefix_len);
        format!("{prefix}{}{body}", "0".repeat(pad_len))
    } else {
        format!("{}{value}", " ".repeat(pad_len))
    }
}

fn format_xspice_auto_bridge_int(value: usize, spec: &XspiceAutoBridgePrintfSpec) -> String {
    let mut digits = match spec.specifier {
        'o' => format!("{value:o}"),
        'x' => format!("{value:x}"),
        'X' => format!("{value:X}"),
        _ => value.to_string(),
    };

    if spec.precision == Some(0) && value == 0 {
        digits.clear();
    } else if let Some(precision) = spec.precision {
        let len = xspice_auto_bridge_format_len(&digits);
        if len < precision {
            digits = format!("{}{digits}", "0".repeat(precision - len));
        }
    }

    let mut formatted = String::new();
    match spec.specifier {
        'd' | 'i' => {
            if spec.flags.sign_plus {
                formatted.push('+');
            } else if spec.flags.sign_space {
                formatted.push(' ');
            }
        }
        'o' if spec.flags.alternate && !digits.starts_with('0') => formatted.push('0'),
        'x' if spec.flags.alternate && value != 0 => formatted.push_str("0x"),
        'X' if spec.flags.alternate && value != 0 => formatted.push_str("0X"),
        _ => {}
    }
    formatted.push_str(&digits);
    apply_xspice_auto_bridge_numeric_width(formatted, spec, spec.precision.is_none())
}

fn trim_xspice_auto_bridge_float_zeros(value: &mut String) {
    let exponent = value.find('e').or_else(|| value.find('E'));
    let suffix = exponent.map(|index| value.split_off(index));

    if let Some(dot) = value.find('.') {
        while value.ends_with('0') {
            value.pop();
        }
        if value.len() > dot && value.ends_with('.') {
            value.pop();
        }
    }

    if let Some(suffix) = suffix {
        value.push_str(&suffix);
    }
}

fn format_xspice_auto_bridge_general_float(
    value: crate::Value,
    precision: Option<usize>,
    uppercase: bool,
    alternate: bool,
) -> String {
    let precision = precision.unwrap_or(6).max(1);
    if !value.is_finite() {
        let formatted = value.to_string();
        return if uppercase {
            formatted.to_ascii_uppercase()
        } else {
            formatted
        };
    }

    let abs = value.abs();
    let exponent = if abs == 0.0 {
        0
    } else {
        abs.log10().floor() as i32
    };

    let mut formatted = if exponent < -4 || exponent >= precision as i32 {
        let digits_after_decimal = precision.saturating_sub(1);
        if uppercase {
            format!("{:.*E}", digits_after_decimal, value)
        } else {
            format!("{:.*e}", digits_after_decimal, value)
        }
    } else {
        let digits_after_decimal = (precision as i32 - exponent - 1).max(0) as usize;
        format!("{:.*}", digits_after_decimal, value)
    };

    if !alternate {
        trim_xspice_auto_bridge_float_zeros(&mut formatted);
    }
    if uppercase {
        formatted = formatted.to_ascii_uppercase();
    }
    formatted
}

fn format_xspice_auto_bridge_float(
    value: crate::Value,
    spec: &XspiceAutoBridgePrintfSpec,
) -> String {
    let mut formatted = match spec.specifier {
        'e' => format!("{:.*e}", spec.precision.unwrap_or(6), value),
        'E' => format!("{:.*E}", spec.precision.unwrap_or(6), value),
        'f' | 'F' => {
            let mut fixed = format!("{:.*}", spec.precision.unwrap_or(6), value);
            if spec.specifier == 'F' {
                fixed = fixed.to_ascii_uppercase();
            }
            if spec.flags.alternate && spec.precision == Some(0) && !fixed.contains('.') {
                fixed.push('.');
            }
            fixed
        }
        'g' => format_xspice_auto_bridge_general_float(
            value,
            spec.precision,
            false,
            spec.flags.alternate,
        ),
        'G' => format_xspice_auto_bridge_general_float(
            value,
            spec.precision,
            true,
            spec.flags.alternate,
        ),
        _ => value.to_string(),
    };

    if !formatted.starts_with('-') {
        if spec.flags.sign_plus {
            formatted.insert(0, '+');
        } else if spec.flags.sign_space {
            formatted.insert(0, ' ');
        }
    }

    apply_xspice_auto_bridge_numeric_width(formatted, spec, true)
}

fn format_xspice_auto_bridge_str(value: &str, spec: &XspiceAutoBridgePrintfSpec) -> String {
    let formatted = if let Some(precision) = spec.precision {
        value.chars().take(precision).collect()
    } else {
        value.to_string()
    };
    apply_xspice_auto_bridge_string_width(formatted, spec)
}

fn format_xspice_auto_bridge_template_card(
    template_key: &str,
    card: &str,
    args: &[XspiceAutoBridgeFormatArg<'_>],
) -> Result<String, SimulationError> {
    let mut output = String::with_capacity(card.len() + 32);
    let mut chars = card.chars().peekable();
    let mut arg_index = 0usize;

    while let Some(ch) = chars.next() {
        if ch != '%' {
            output.push(ch);
            continue;
        }

        let Some(next) = chars.peek().copied() else {
            return Err(SimulationError::Circuit(format!(
                "Auto-bridge template '{template_key}' has a trailing '%' in format card"
            )));
        };
        if next == '%' {
            chars.next();
            output.push('%');
            continue;
        }

        let spec = parse_xspice_auto_bridge_printf_spec(template_key, &mut chars)?;

        let Some(arg) = args.get(arg_index) else {
            return Err(SimulationError::Circuit(format!(
                "Auto-bridge template '{template_key}' has too many {} placeholders",
                spec.placeholder
            )));
        };
        arg_index += 1;

        match (spec.specifier, arg) {
            ('d' | 'i' | 'u' | 'o' | 'x' | 'X', XspiceAutoBridgeFormatArg::Int(value)) => {
                output.push_str(&format_xspice_auto_bridge_int(*value, &spec));
            }
            ('s', XspiceAutoBridgeFormatArg::Str(value)) => {
                output.push_str(&format_xspice_auto_bridge_str(value, &spec));
            }
            ('e' | 'E' | 'f' | 'F' | 'g' | 'G', XspiceAutoBridgeFormatArg::Float(value)) => {
                output.push_str(&format_xspice_auto_bridge_float(*value, &spec));
            }
            ('d' | 'i' | 'u' | 'o' | 'x' | 'X' | 's' | 'e' | 'E' | 'f' | 'F' | 'g' | 'G', _) => {
                return Err(SimulationError::Circuit(format!(
                    "Auto-bridge template '{template_key}' placeholder {} has the wrong argument type",
                    spec.placeholder
                )));
            }
            _ => {
                return Err(SimulationError::Circuit(format!(
                    "Auto-bridge template '{template_key}' uses unsupported format placeholder {}",
                    spec.placeholder
                )));
            }
        }
    }

    Ok(output)
}

fn assign_xspice_output_branches(
    circuit: &mut CircuitData,
    instance: &mut crate::xspice::XspiceInstance,
    instance_name: &str,
) -> Result<(), SimulationError> {
    use crate::xspice::{PortConnection, PortDirection, PortType};
    let ports = instance.ports().to_vec();
    for (port_idx, port) in ports.iter().enumerate() {
        if port.direction != PortDirection::Out {
            continue;
        }
        let Some(connection) = instance.connection_at(port_idx).cloned() else {
            continue;
        };
        let mut assign = |kind, element_idx: Option<usize>| -> Result<(), SimulationError> {
            if !matches!(kind, PortType::Voltage | PortType::DifferentialVoltage) {
                return Ok(());
            }
            let port_name = match element_idx {
                Some(index) => format!("{}[{}]", port.name, index),
                None => port.name.clone(),
            };
            let branch = circuit.allocate_branch_named(&format!("{instance_name}#{port_name}"));
            let result = match element_idx {
                Some(index) => instance.set_output_vector_branch(port_idx, index, branch),
                None => instance.set_output_branch(port_idx, branch),
            };
            result.map_err(|error| SimulationError::Circuit(format!(
                "Failed to assign branch for code-model instance '{instance_name}' port '{port_name}': {error}"
            )))
        };
        match &connection {
            PortConnection::AnalogVector(nodes) => {
                for index in 0..nodes.len() {
                    assign(port.default_type, Some(index))?;
                }
            }
            PortConnection::TypedAnalogVector(elements) => {
                for (index, element) in elements.iter().enumerate() {
                    if element.output_nodes().is_some() {
                        assign(element.output_type(port.default_type), Some(index))?;
                    }
                }
            }
            _ if connection.output_nodes().is_some() => {
                assign(connection.output_type(port.default_type), None)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_generated_xspice_auto_bridge_deck(
    generated_deck: &str,
    source_path: Option<&Path>,
    resolve_includes: bool,
    resource_limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Netlist, ParseWithAbortError> {
    let options = crate::netlist::NetlistParseOptions {
        resource_limits,
        ..crate::netlist::NetlistParseOptions::default()
    };
    if !resolve_includes {
        return Netlist::parse_with_options_and_abort(generated_deck, options, abort);
    }

    let synthetic_path =
        source_path.unwrap_or_else(|| Path::new("rspice_generated_auto_bridge.cir"));
    Netlist::parse_with_path_and_options_and_abort(generated_deck, synthetic_path, options, abort)
}

fn add_generated_xspice_auto_bridge_resistor(
    circuit: &mut CircuitData,
    generated: &ModelResolution<'_>,
    element: &Element,
    temperature: crate::Value,
    spice_dialect: SpiceDialect,
) -> Result<(), SimulationError> {
    let ElementKind::Resistor {
        value,
        value_expr,
        model,
        instance_params,
        ..
    } = &element.kind
    else {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge element '{}' is not a resistor",
            element.name
        )));
    };
    if element.nodes.len() != 2 {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge resistor '{}' requires 2 nodes",
            element.name
        )));
    }
    if value_expr
        .as_deref()
        .is_some_and(expression_references_circuit_state)
    {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge resistor '{}' cannot use a circuit-state expression",
            element.name
        )));
    }

    let evaluation = ResistorEvaluation::new(
        generated,
        &element.name,
        ResistorResolutionContext {
            model_name: model.as_deref(),
            instance_params,
            temperature_kelvin: temperature,
            spice_dialect,
        },
    )?;
    let resolved = evaluation.effective_parameters(*value, value_expr.as_deref())?;
    let resistance = resolved.resistance;
    let small_signal_resistance = evaluation.small_signal_resistance(resistance)?;
    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let zero_resistance_tol = generated
        .options
        .device_zero_resistance_tol
        .unwrap_or(XYCE_DEFAULT_ZERO_RESISTANCE_TOL)
        .max(0.0);
    if resistance.is_finite()
        && (resistance.abs() <= zero_resistance_tol
            || small_signal_resistance.abs() < f64::MIN_POSITIVE)
    {
        if !small_signal_resistance.is_finite() {
            return Err(SimulationError::Circuit(format!(
                "Generated auto-bridge resistor '{}' resolved to non-finite branch-form small-signal resistance {}",
                element.name, small_signal_resistance
            )));
        }
        let branch = circuit.allocate_branch_named(&element.name);
        circuit.resistor_branches.add_with_reported(
            element.name.clone(),
            np,
            nn,
            branch,
            ResistorValues {
                resistance,
                small_signal_resistance,
                reported_resistance: resolved.reported_resistance,
            },
        );
        let noise = evaluation.noise_policy()?;
        if let Some(temperature) = noise.absolute_temperature {
            circuit
                .resistor_branches
                .set_last_absolute_noise_temperature(temperature);
        } else if noise.temperature_offset != 0.0 {
            circuit
                .resistor_branches
                .set_last_noise_temperature_offset(noise.temperature_offset);
        }
        circuit.resistor_branches.set_last_noisy(noise.enabled);
        if let Some(flicker) = noise.flicker {
            circuit.resistor_branches.set_last_flicker_noise(flicker);
        }
    } else {
        circuit.resistors.add_with_small_signal_and_reported(
            element.name.clone(),
            np,
            nn,
            ResistorValues {
                resistance,
                small_signal_resistance,
                reported_resistance: resolved.reported_resistance,
            },
        );
        let noise = evaluation.noise_policy()?;
        if let Some(temperature) = noise.absolute_temperature {
            circuit.set_last_resistor_absolute_noise_temperature(temperature);
        } else if noise.temperature_offset != 0.0 {
            circuit.set_last_resistor_noise_temperature_offset(noise.temperature_offset);
        }
        circuit.resistors.set_last_noisy(noise.enabled);
        if let Some(flicker) = noise.flicker {
            circuit.resistors.set_last_flicker_noise(flicker);
        }
    }
    Ok(())
}

fn add_generated_xspice_auto_bridge_capacitor(
    circuit: &mut CircuitData,
    generated: &ModelResolution<'_>,
    element: &Element,
    temperature: crate::Value,
    spice_dialect: SpiceDialect,
) -> Result<(), SimulationError> {
    let ElementKind::Capacitor {
        value,
        initial_voltage,
        model,
        instance_params,
        ..
    } = &element.kind
    else {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge element '{}' is not a capacitor",
            element.name
        )));
    };
    if element.nodes.len() != 2 {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge capacitor '{}' requires 2 nodes",
            element.name
        )));
    }

    let capacitance = resolve_capacitor_instance_value(
        generated,
        &element.name,
        *value,
        model.as_deref(),
        instance_params,
        temperature,
        spice_dialect,
    )?;
    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    if let Some(ic) = *initial_voltage {
        if holds_initial_condition_through_every_operating_point(element, spice_dialect) {
            let branch = circuit.allocate_branch_named(&element.name);
            circuit.capacitors.add_with_ic_branch(
                element.name.clone(),
                np,
                nn,
                capacitance,
                ic,
                branch,
            );
        } else {
            circuit
                .capacitors
                .add_with_ic(element.name.clone(), np, nn, capacitance, ic);
        }
    } else {
        circuit
            .capacitors
            .add(element.name.clone(), np, nn, capacitance);
    }
    Ok(())
}

/// A periodic analysis takes no `idt()` with a reset. The integral jumps at
/// the reset, which no spectrum holds, and whether anything resets it within
/// a period, and so whether it repeats, is known only once it is solved.
fn resetting_integral_refusal(owner: &str) -> SimulationError {
    crate::engine::UnsupportedCapabilityError::new(
        "analysis.periodic.integral_reset",
        format!(
            "behavioral source '{owner}' calls idt() with a reset argument, and a periodic \
             analysis cannot follow an integral that is reset. Remove the reset argument, or \
             run a transient analysis until the circuit has settled"
        ),
    )
    .for_instance(owner.to_owned())
    .into()
}

/// Whether an element's IC holds through every operating point, the DC
/// solves included, not only the transient bias: every IC under Xyce, and a
/// held state ([`Element::holds_initial_condition`]) in every dialect. A
/// capacitor holds its IC through a branch of its own; a winding holds its
/// by the same rule, as a current source in place of its short.
fn holds_initial_condition_through_every_operating_point(
    element: &Element,
    spice_dialect: SpiceDialect,
) -> bool {
    spice_dialect == SpiceDialect::Xyce || element.holds_initial_condition()
}

/// Hands each frequency response, measured or a LAPLACE expression known only
/// at s = jω, to the behavioral source that owns it, with the node its
/// generated input source drives.
fn attach_frequency_responses(
    circuit: &mut CircuitData,
    elements: &[Element],
) -> Result<(), SimulationError> {
    for element in elements {
        let crate::netlist::ElementProvenance::GeneratedFrequencyResponseInput {
            owner,
            node,
            response,
        } = &element.provenance
        else {
            continue;
        };
        let named = |name: &str| name.eq_ignore_ascii_case(owner);
        let sources = &circuit.behavioral_sources;
        let output = sources
            .voltage_sources
            .iter()
            .position(|source| named(&source.name))
            .map(crate::circuit::BehavioralOutput::Voltage)
            .or_else(|| {
                sources
                    .current_sources
                    .iter()
                    .position(|source| named(&source.name))
                    .map(crate::circuit::BehavioralOutput::Current)
            })
            .ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "{} source '{owner}' has no output source for its frequency response",
                    response.form().label()
                ))
            })?;
        let input = circuit.get_or_create_node(node);
        circuit
            .frequency_responses
            .push(crate::circuit::FrequencyResponseSource {
                output,
                input,
                response: response.clone(),
            });
    }
    Ok(())
}

fn capacitor_ic_dc_mode(spice_dialect: SpiceDialect) -> crate::netlist::CapacitorIcDcMode {
    if spice_dialect == SpiceDialect::Xyce {
        crate::netlist::CapacitorIcDcMode::EnforcedConstraint
    } else {
        crate::netlist::CapacitorIcDcMode::TransientSeedOnly
    }
}

fn add_generated_xspice_auto_bridge_inductor(
    circuit: &mut CircuitData,
    generated: &ModelResolution<'_>,
    element: &Element,
    temperature: crate::Value,
    spice_dialect: SpiceDialect,
) -> Result<(), SimulationError> {
    let ElementKind::Inductor {
        value,
        initial_current,
        model,
        instance_params,
        ..
    } = &element.kind
    else {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge element '{}' is not an inductor",
            element.name
        )));
    };
    if element.nodes.len() != 2 {
        return Err(SimulationError::Circuit(format!(
            "Generated auto-bridge inductor '{}' requires 2 nodes",
            element.name
        )));
    }

    let inductance = resolve_inductor_instance_value(
        generated,
        &element.name,
        *value,
        model.as_deref(),
        instance_params,
        temperature,
        spice_dialect,
    )?;
    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let branch = circuit.allocate_branch_named(&element.name);
    if let Some(ic) = *initial_current {
        circuit
            .inductors
            .add_with_ic(element.name.clone(), np, nn, branch, inductance, ic);
    } else {
        circuit
            .inductors
            .add(element.name.clone(), np, nn, branch, inductance);
    }
    Ok(())
}

/// Everything an auto-bridge instantiation needs besides the bridge itself:
/// where the generated deck came from, the analysis temperature and the
/// digital ramp, the delay-type selector, the dialect whose defaults apply,
/// whether the family is enabled and whether its generated deck is echoed, the
/// node names to label diagnostics with, and the resource ceilings the
/// generated deck is held to. One record threads the whole instantiation
/// chain, so a step of it cannot be reached with a different temperature or a
/// different ceiling than the step above it.
#[derive(Clone, Copy)]
struct XspiceAutoBridgeContext<'a> {
    source_path: Option<&'a Path>,
    temperature: crate::Value,
    ramptime: crate::Value,
    digital_delay_type: Option<i64>,
    spice_dialect: SpiceDialect,
    family_enabled: bool,
    show_generated: bool,
    node_names: Option<&'a [String]>,
    resource_limits: ResourceLimits,
}

/// The code model a template's A-card names, with its parameters, resolved in
/// the deck the template made.
fn resolve_generated_xspice_model(
    circuit: &CircuitData,
    generated: &ModelResolution<'_>,
    element: &Element,
    template_key: &str,
) -> Result<ResolvedXspiceModel, SimulationError> {
    let ElementKind::Xspice {
        model,
        params,
        expr_params,
        string_params,
        string_expr_params,
        string_vector_params,
        string_vector_expr_params,
        real_vector_params,
        real_vector_expr_params,
        ..
    } = &element.kind
    else {
        return Err(unsupported_template_element(template_key, &element.name));
    };
    resolve_xspice_model_instance(
        generated,
        &circuit.xspice_registry,
        model,
        XspiceInstanceParams {
            params,
            expr_params,
            string_params,
            string_expr_params,
            string_vector_params,
            string_vector_expr_params,
            real_vector_params,
            real_vector_expr_params,
        },
    )
    .map_err(|e| {
        if matches!(e, SimulationError::Aborted) {
            return e;
        }
        SimulationError::Circuit(format!(
            "Failed to resolve generated auto-bridge model '{}' for template '{}': {}",
            model, template_key, e
        ))
    })
}

/// The code model of an instance the simulator evaluates. The instances of
/// every other model became native elements before the circuit was built.
fn running_code_model(
    resolved: &ResolvedXspiceModel,
    element: &str,
) -> Result<std::sync::Arc<dyn crate::xspice::CodeModel>, SimulationError> {
    resolved.code_model.running().ok_or_else(|| {
        SimulationError::Circuit(format!(
            "'{element}' is an instance of the code model '{}', which only native elements \
             stand for, and it reached the circuit as a code model",
            resolved.code_model.name()
        ))
    })
}

/// The refusal of an element a template may not write.
fn unsupported_template_element(template_key: &str, element: &str) -> SimulationError {
    SimulationError::Circuit(format!(
        "Auto-bridge template '{template_key}' generated unsupported element '{element}'; \
         RSpice supports R/C/L passives and A-device cards in generated bridges"
    ))
}

fn add_generated_xspice_auto_bridge_instance(
    circuit: &mut CircuitData,
    generated: &ModelResolution<'_>,
    element: &Element,
    template_key: &str,
    context: XspiceAutoBridgeContext<'_>,
) -> Result<(), SimulationError> {
    let XspiceAutoBridgeContext {
        temperature,
        ramptime,
        digital_delay_type,
        resource_limits,
        ..
    } = context;
    let resolved_model = resolve_generated_xspice_model(circuit, generated, element, template_key)?;
    let ElementKind::Xspice { ports, .. } = &element.kind else {
        return Err(unsupported_template_element(template_key, &element.name));
    };

    let ports_spec = resolved_model.code_model.ports().to_vec();
    let connections = coerce_xspice_connections(
        circuit,
        &ports_spec,
        ports,
        &element.name,
        resolved_model.code_model.name(),
    )?;

    let mut instance = crate::xspice::XspiceInstance::new_with_string_vectors(
        element.name.clone(),
        running_code_model(&resolved_model, &element.name)?,
        connections,
        &resolved_model.numeric_params,
        CodeModelVectorParams {
            string_params: &resolved_model.string_params,
            string_vector_params: &resolved_model.string_vector_params,
            real_vector_params: &resolved_model.real_vector_params,
            integer_vector_params: &resolved_model.integer_vector_params,
        },
    )
    .map_err(|e| {
        xspice_creation_error(
            format!("Failed to create generated auto-bridge '{}'", element.name),
            e,
        )
    })?;

    instance.set_temperature(temperature);
    instance.set_ramptime(ramptime);
    instance.set_digital_delay_type(digital_delay_type);
    instance.set_resource_limits(resource_limits);
    assign_xspice_output_branches(circuit, &mut instance, &element.name)?;
    instance.init().map_err(|e| {
        SimulationError::Circuit(format!(
            "Failed to initialize generated auto-bridge '{}': {}",
            element.name, e
        ))
    })?;

    circuit.add_xspice_instance(instance);
    Ok(())
}

/// The elements one template card is: itself, or its subcircuit's body, whose
/// own model cards join those of `generated`.
fn flatten_generated_xspice_auto_bridge(
    generated: &mut Netlist,
    template: &XspiceAutoBridgeTemplate,
    is_subcircuit: bool,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Vec<Element>, SimulationError> {
    if !is_subcircuit {
        if generated.elements.len() != 1 {
            return Err(SimulationError::Circuit(format!(
                "Auto-bridge template '{}' must generate exactly one A-device card",
                template.key
            )));
        }
        return Ok(generated.elements.clone());
    }
    let flattened = flatten_netlist_with_models_config_with_abort(
        generated,
        FlattenerConfig {
            max_depth: limits.max_hierarchy_depth,
            max_elements: limits.max_flattened_elements,
            ..Default::default()
        },
        abort,
    )
    .map_err(|error| map_build_parse_error("generated auto-bridge hierarchy", error))?;
    if !flattened.scoped_initial_conditions.is_empty() || !flattened.scoped_node_sets.is_empty() {
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{}' generated subcircuit startup directives; RSpice supports device/model cards in this path",
            template.key
        )));
    }
    if !flattened
        .elements
        .iter()
        .any(|element| matches!(element.kind, ElementKind::Xspice { .. }))
    {
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{}' generated no A-device cards",
            template.key
        )));
    }
    generated.models.extend(flattened.scoped_models);
    Ok(flattened.elements)
}

/// Insert the elements one template card is.
fn add_generated_xspice_auto_bridge_elements(
    circuit: &mut CircuitData,
    generated: &ModelResolution<'_>,
    elements: &[Element],
    template: &XspiceAutoBridgeTemplate,
    context: XspiceAutoBridgeContext<'_>,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let XspiceAutoBridgeContext {
        temperature,
        spice_dialect,
        ..
    } = context;
    for element in elements {
        check_build_abort(abort)?;
        match &element.kind {
            ElementKind::Resistor { .. } => {
                add_generated_xspice_auto_bridge_resistor(
                    circuit,
                    generated,
                    element,
                    temperature,
                    spice_dialect,
                )?;
            }
            ElementKind::Capacitor { .. } => {
                add_generated_xspice_auto_bridge_capacitor(
                    circuit,
                    generated,
                    element,
                    temperature,
                    spice_dialect,
                )?;
            }
            ElementKind::Inductor { .. } => {
                add_generated_xspice_auto_bridge_inductor(
                    circuit,
                    generated,
                    element,
                    temperature,
                    spice_dialect,
                )?;
            }
            ElementKind::Xspice { .. } => {
                add_generated_xspice_auto_bridge_instance(
                    circuit,
                    generated,
                    element,
                    &template.key,
                    context,
                )?;
            }
            _ => return Err(unsupported_template_element(&template.key, &element.name)),
        }
    }
    Ok(())
}

fn add_template_xspice_auto_bridge(
    circuit: &mut CircuitData,
    bridges: &[&PlannedXspiceAutoBridge],
    template: &XspiceAutoBridgeTemplate,
    context: XspiceAutoBridgeContext<'_>,
    deck: &[Element],
    kept: &mut TemplateCards,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let XspiceAutoBridgeContext {
        source_path,
        temperature,
        node_names,
        resource_limits,
        ..
    } = context;
    check_build_abort(abort)?;
    let Some(first_bridge) = bridges.first().copied() else {
        return Ok(());
    };

    let owned_node_names;
    let all_node_names: &[String] = match node_names {
        Some(node_names) => node_names,
        None => {
            owned_node_names = circuit.node_names_sorted();
            &owned_node_names
        }
    };
    let node_labels: Vec<String> = bridges
        .iter()
        .map(|bridge| xspice_auto_bridge_node_label(Some(all_node_names), bridge.node))
        .collect();
    let node_list = node_labels.join(" ");
    let event_list = bridges
        .iter()
        .map(|bridge| {
            xspice_auto_bridge_node_label(
                Some(all_node_names),
                bridge.event_node.unwrap_or(bridge.node),
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let (inputs, outputs) = match first_bridge.kind {
        XspiceAutoBridgeKind::Dac | XspiceAutoBridgeKind::RealToV => (&event_list, &node_list),
        _ => (&node_list, &event_list),
    };

    // One supply above ground is all ngspice gives a template: `find_bridge`
    // writes `vcc` into every `%g` of the setup card and `flush_card` into the
    // device card's, a family's `vcc=%g` included (`evtcheck_nodes.c`).
    let cards = |vcc: crate::Value| -> Result<(String, String), SimulationError> {
        let setup = format_xspice_auto_bridge_template_card(
            &template.key,
            &template.setup_card,
            &std::array::from_fn::<_, 5, _>(|_| XspiceAutoBridgeFormatArg::Float(vcc)),
        )?;
        let device = format_xspice_auto_bridge_template_card(
            &template.key,
            &template.device_card,
            &[
                XspiceAutoBridgeFormatArg::Int(
                    first_bridge.event_node.unwrap_or(first_bridge.node),
                ),
                XspiceAutoBridgeFormatArg::Str(inputs),
                XspiceAutoBridgeFormatArg::Str(outputs),
                XspiceAutoBridgeFormatArg::Float(vcc),
            ],
        )?;
        Ok((setup, device))
    };
    let (mut setup_card, device_card) = cards(first_bridge.vcc)?;
    // A template that writes its own levels takes nothing from the supply, so
    // a swing off ground is no surprise to it.
    if bridges
        .iter()
        .any(|bridge| boundary_supply::driven_low(bridge).is_some())
        && cards(first_bridge.vcc + 1.0)? != (setup_card.clone(), device_card.clone())
    {
        for (bridge, label) in bridges.iter().zip(&node_labels) {
            boundary_supply::warn_template_reads_from_ground(label, bridge, &template.key);
        }
    }

    let setup_trimmed = setup_card.trim_start();
    let mut setup_is_include = setup_trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".inc"));
    if !setup_is_include
        && !setup_trimmed
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(".model"))
    {
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{}' setup card must be a .model or .include card",
            template.key
        )));
    }

    let device_trimmed = device_card.trim_start();
    if !device_trimmed
        .chars()
        .next()
        .is_some_and(|ch| ch.eq_ignore_ascii_case(&'a') || ch.eq_ignore_ascii_case(&'x'))
    {
        return Err(SimulationError::Circuit(format!(
            "Auto-bridge template '{}' device card must be an A-device card or subcircuit X-device card",
            template.key
        )));
    }
    let device_is_subcircuit = device_trimmed
        .chars()
        .next()
        .is_some_and(|ch| ch.eq_ignore_ascii_case(&'x'));

    if setup_is_include
        && let Some(file) = crate::netlist::include::parse_include_directive(setup_trimmed)
    {
        if let Some(contents) = crate::xspice::registered_data_file(&file) {
            setup_card = contents.to_string();
            setup_is_include = false;
        } else if source_path.is_none() && !Path::new(&file).is_absolute() {
            return Err(SimulationError::Circuit(format!(
                "auto-bridge template '{}' includes '{file}', and this circuit has no folder to \
                 read it from",
                template.key
            )));
        }
    }

    let generated_deck =
        format!("RSpice generated auto bridge\n{setup_card}\n{device_card}\n.end\n");
    let mut generated = parse_generated_xspice_auto_bridge_deck(
        &generated_deck,
        source_path,
        setup_is_include,
        resource_limits,
        abort,
    )
    .map_err(|error| match error {
        ParseWithAbortError::Aborted => SimulationError::Aborted,
        ParseWithAbortError::Parse(ParseError::ResourceLimit(error)) => {
            SimulationError::ResourceLimit(error)
        }
        ParseWithAbortError::Parse(error) => SimulationError::Circuit(format!(
            "Failed to parse generated auto-bridge template '{}': {}",
            template.key, error
        )),
    })?;
    let written = generated.clone();
    let flatten = |generated: &mut Netlist| {
        flatten_generated_xspice_auto_bridge(
            generated,
            template,
            device_is_subcircuit,
            &resource_limits,
            abort,
        )
    };
    let mut elements = flatten(&mut generated)?;
    let translates = {
        let resolution = ModelResolution::new(&generated, abort);
        elements
            .iter()
            .any(|element| code_model_translation::translates(&resolution, element))
    };
    // The native elements and nodes of a card that translates are named after
    // it, so two cards a template names alike take names of their own.
    if translates && let Some(card) = written.elements.first() {
        let name = kept.free_name(&card.name, deck);
        if name != card.name {
            generated = written;
            generated.elements[0].name = name;
            elements = flatten(&mut generated)?;
        }
    }
    let card = generated.elements.first();
    let instance = card.map_or_else(|| template.key.clone(), |element| element.name.clone());
    let module = match card.map(|element| &element.kind) {
        Some(crate::netlist::ElementKind::Xspice { model, .. }) => model.clone(),
        Some(crate::netlist::ElementKind::Subcircuit { subckt_name, .. }) => subckt_name.clone(),
        _ => template.key.clone(),
    };
    // The card converts against the level formatted into it: static, from
    // wherever the deck's supply came.
    let records: Vec<_> = bridges
        .iter()
        .zip(node_labels)
        .map(|(bridge, boundary)| {
            let mut record = converter_record(
                boundary,
                bridge,
                crate::circuit::ConverterKind::Template,
                module.clone(),
                instance.clone(),
                crate::circuit::ConverterSource::Template(template.key.clone()),
            );
            record.supply = bridge.supply.as_ref().map(|derivation| {
                crate::circuit::ConverterSupply::new(
                    bridge.vcc,
                    None,
                    boundary_supply::supply_source(Some(derivation)),
                )
            });
            record
        })
        .collect();
    let resolution = ModelResolution::new(&generated, abort);
    if translates {
        kept.keep(
            circuit,
            &resolution,
            elements,
            TemplateScope {
                key: &template.key,
                temperature,
                abort,
            },
            bridges,
            records,
        )?;
    } else {
        add_generated_xspice_auto_bridge_elements(
            circuit,
            &resolution,
            &elements,
            template,
            context,
            abort,
        )?;
        record_template_converters(circuit, records);
    }
    if node_names.is_some() {
        log::debug!("Generated auto-bridge card: {}", device_card);
    }
    Ok(())
}

/// State the converters one template card is, and keep their records.
fn record_template_converters(
    circuit: &mut CircuitData,
    records: Vec<crate::circuit::ConverterInsertion>,
) {
    let stated = crate::log_scope::stating(|| {
        say_bridge_inserted(crate::circuit::record_text(&records));
    });
    boundary_supply::report_template_static(&records, stated);
    circuit.converter_insertions.extend(records);
}

/// State one bridge the builder inserted, once per run: a run elaborates the
/// circuit for its operating point, each sweep point and each Monte Carlo
/// sample, and inserts the same bridges every time.
/// State the converters the build inserted, one line per kind of boundary
/// with the ports that caused each underneath, and warn for each kind the
/// built-in rule set chose because no connect rule of the design reached it.
fn report_converters(circuit: &CircuitData, engine: &Engine) {
    let groups = circuit.converter_report();
    if groups.is_empty() {
        return;
    }
    say_bridge_inserted(crate::circuit::converter_report_text(&groups));
    if let Some(observer) = &engine.converter_observer {
        observer(circuit.converter_insertions(), &groups);
        return;
    }
    for warning in groups
        .iter()
        .filter_map(crate::circuit::ConverterGroup::default_warning)
    {
        if crate::log_scope::first_saying(&warning) {
            log::warn!("{warning}");
        }
    }
}

fn say_bridge_inserted(line: String) {
    if crate::log_scope::first_saying(&line) {
        log::info!("{line}");
    }
}

/// Insert the planned bridges. The cards of a template that writes one with a
/// native translation go to `kept` instead, named apart from `deck`'s
/// elements, for the next build of the deck; see [`template_cards`].
fn add_planned_xspice_auto_bridges(
    circuit: &mut CircuitData,
    bridges: &[PlannedXspiceAutoBridge],
    templates: &[XspiceAutoBridgeTemplate],
    context: XspiceAutoBridgeContext<'_>,
    deck: &[Element],
    kept: &mut TemplateCards,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let XspiceAutoBridgeContext {
        source_path,
        family_enabled,
        show_generated,
        ..
    } = context;
    check_build_abort(abort)?;
    let node_names = show_generated.then(|| circuit.node_names_sorted());
    let effective_templates =
        xspice_auto_bridge_effective_templates(templates, bridges, source_path, family_enabled);
    let templates = effective_templates.as_slice();
    if family_enabled {
        for warning in bridge_files::bridges_without_a_folder(bridges, source_path) {
            log::warn!("{warning}");
        }
    }
    let mut consumed = vec![false; bridges.len()];

    for index in 0..bridges.len() {
        check_build_abort(abort)?;
        if consumed[index] {
            continue;
        }

        let bridge = &bridges[index];
        let Some(template) = find_xspice_auto_bridge_template(templates, bridge, family_enabled)
        else {
            consumed[index] = true;
            add_planned_xspice_auto_bridge(
                circuit,
                bridge,
                XspiceAutoBridgeContext {
                    node_names: node_names.as_deref(),
                    ..context
                },
                abort,
            )?;
            continue;
        };

        // A template and a connect module are two answers to "what bridges
        // this node", and taking either silently would make the deck's other
        // request disappear.
        #[cfg(feature = "veriloga")]
        if let Some(selected) = bridge.connect_module.as_ref() {
            let node_label = xspice_auto_bridge_node_label(node_names.as_deref(), bridge.node);
            return Err(SimulationError::Circuit(format!(
                "node '{node_label}' selects connect module '{}' and also matches auto-bridge \
                 template '{}'; a node takes one bridge, so remove the template override or \
                 the connect rule",
                selected.name, template.key
            )));
        }

        let max_nodes = template.max_nodes.unwrap_or(bridges.len()).max(1);
        let mut group = Vec::with_capacity(max_nodes.min(bridges.len() - index));
        consumed[index] = true;
        group.push(bridge);

        for candidate_index in index + 1..bridges.len() {
            if candidate_index.is_multiple_of(64) {
                check_build_abort(abort)?;
            }
            if group.len() >= max_nodes {
                break;
            }
            if consumed[candidate_index] {
                continue;
            }
            let candidate = &bridges[candidate_index];
            if xspice_auto_bridge_template_group_compatible(
                templates,
                template,
                bridge,
                candidate,
                family_enabled,
            ) {
                consumed[candidate_index] = true;
                group.push(candidate);
            }
        }

        add_template_xspice_auto_bridge(
            circuit,
            &group,
            template,
            XspiceAutoBridgeContext {
                node_names: node_names.as_deref(),
                ..context
            },
            deck,
            kept,
            abort,
        )?;
    }
    Ok(())
}

fn xspice_auto_bridge_template_group_compatible(
    templates: &[XspiceAutoBridgeTemplate],
    template: &XspiceAutoBridgeTemplate,
    first: &PlannedXspiceAutoBridge,
    candidate: &PlannedXspiceAutoBridge,
    family_enabled: bool,
) -> bool {
    if first.kind != candidate.kind || first.vcc != candidate.vcc {
        return false;
    }

    find_xspice_auto_bridge_template(templates, candidate, family_enabled).is_some_and(
        |candidate_template| candidate_template.key.eq_ignore_ascii_case(&template.key),
    )
}

fn add_planned_xspice_auto_bridge(
    circuit: &mut CircuitData,
    bridge: &PlannedXspiceAutoBridge,
    context: XspiceAutoBridgeContext<'_>,
    #[cfg_attr(not(feature = "veriloga"), allow(unused_variables))] abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    use crate::xspice::PortConnection;

    let XspiceAutoBridgeContext {
        temperature,
        ramptime,
        digital_delay_type,
        node_names,
        resource_limits,
        ..
    } = context;

    #[cfg(feature = "veriloga")]
    if let Some(selected) = &bridge.connect_module
        && let Some(execution) = selected.execution.as_deref()
        && let connect_execution::ConnectExecution::Authored(body) = execution
    {
        return connect_execution::materialize(
            circuit,
            bridge,
            selected,
            body,
            context.temperature,
            crate::constants::PhysicalConstants::CODATA_2018.thermal_voltage_per_kelvin,
            abort,
        );
    }

    // A real port whose connect rule selects a shipped real module converts
    // through that module's parameters.
    #[cfg(feature = "veriloga")]
    if connect_modules::converts_real_built_in(bridge)
        && let Some(selected) = &bridge.connect_module
    {
        return real_converters::materialize(circuit, bridge, selected, context);
    }

    let event_node = bridge.event_node.unwrap_or(bridge.node);
    // A converter bound live to a supply net takes its levels and thresholds
    // as fractions of that net's voltage.
    let live_supply = boundary_supply::live_supply_node(circuit, bridge)?;

    // HDL ports and connect rules that select a shipped module convert
    // through the one connect-rule converter law, on either route.
    #[cfg(feature = "veriloga")]
    if connect_modules::converts_built_in(bridge) {
        return add_connect_rule_converter(circuit, bridge, event_node, live_supply, context);
    }

    let vcc = if live_supply.is_some() {
        1.0
    } else {
        bridge.vcc
    };
    // A functional part's swing that does not start at ground is read at its
    // midpoint and driven low at its low level. A live supply is a rail's,
    // never a part's.
    let low = boundary_supply::driven_low(bridge)
        .filter(|_| live_supply.is_none())
        .unwrap_or(0.0);
    let half_vcc = (vcc + low) / 2.0;
    let (model_name, instance_name, connections, numeric_params, output_branch) = match bridge.kind
    {
        XspiceAutoBridgeKind::Adc => (
            "adc_bridge",
            format!("{AUTO_BRIDGE_PREFIX}adc_{event_node}"),
            vec![
                PortConnection::AnalogVector(vec![bridge.node]),
                PortConnection::DigitalVector(vec![event_node]),
            ],
            vec![
                ("in_low".to_string(), half_vcc),
                ("in_high".to_string(), half_vcc),
            ],
            None,
        ),
        XspiceAutoBridgeKind::Dac => (
            "dac_bridge",
            format!("{AUTO_BRIDGE_PREFIX}dac_{event_node}"),
            vec![
                PortConnection::DigitalVector(vec![event_node]),
                PortConnection::AnalogVector(vec![bridge.node]),
            ],
            vec![("out_low".to_string(), low), ("out_high".to_string(), vcc)],
            Some(XspiceAutoBridgeOutputBranch::Vector {
                port_idx: 1,
                element_idx: 0,
            }),
        ),
        XspiceAutoBridgeKind::Bidi => (
            "bidi_bridge",
            format!("{AUTO_BRIDGE_PREFIX}bidi_{event_node}"),
            vec![
                PortConnection::AnalogVector(vec![bridge.node]),
                PortConnection::DigitalVector(vec![event_node]),
                PortConnection::Null,
            ],
            [("out_low".to_string(), low)]
                .into_iter()
                .filter(|_| low != 0.0)
                .chain([
                    ("out_high".to_string(), vcc),
                    ("in_low".to_string(), half_vcc),
                    ("in_high".to_string(), half_vcc),
                ])
                .collect(),
            None,
        ),
        // RSpice's own converter, not the deck's `real_to_v`: see
        // `RealBoundaryToVoltage`.
        XspiceAutoBridgeKind::RealToV => (
            "__rspice_real_to_v",
            format!("{AUTO_BRIDGE_PREFIX}real_to_v_{event_node}"),
            vec![
                PortConnection::Real(event_node),
                PortConnection::Analog(bridge.node),
            ],
            Vec::new(),
            Some(XspiceAutoBridgeOutputBranch::Scalar { port_idx: 1 }),
        ),
        XspiceAutoBridgeKind::VToReal => (
            "v_to_real",
            format!("{AUTO_BRIDGE_PREFIX}v_to_real_{event_node}"),
            vec![
                PortConnection::Analog(bridge.node),
                PortConnection::Real(event_node),
            ],
            Vec::new(),
            // No output branch: the observer's output is an event, not a
            // matrix contribution, so there is no current for a branch to
            // carry.
            None,
        ),
        #[cfg(feature = "veriloga")]
        XspiceAutoBridgeKind::RealBidi => {
            let node = circuit
                .node_name_by_id(bridge.node)
                .map_or_else(|| bridge.node.to_string(), str::to_owned);
            let (instance, port) = bridge.port.clone().unwrap_or_default();
            return Err(crate::ElaborationError::new(
                crate::ElaborationErrorKind::PortDiscipline,
                format!(
                    "its real-valued inout port '{port}' reaches node '{node}', which needs a \
                     bidirectional real/electrical converter: select the shipped rbidir or an \
                     authored bidirectional real connect module, or give real inout boundaries a \
                     bridge template"
                ),
            )
            .instance(instance)
            .into());
        }
    };

    let code_model: std::sync::Arc<dyn crate::xspice::CodeModel> =
        if bridge.kind == XspiceAutoBridgeKind::RealToV {
            std::sync::Arc::new(crate::xspice::models::RealBoundaryToVoltage)
        } else {
            circuit.xspice_registry.running(model_name).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Failed to resolve generated auto-bridge model '{}'",
                    model_name
                ))
            })?
        };

    let (code_model, connections) =
        boundary_supply::with_live_supply(bridge, live_supply, code_model, connections);

    let mut instance = crate::xspice::XspiceInstance::new_with_string_vectors(
        instance_name.clone(),
        code_model,
        connections,
        &numeric_params,
        CodeModelVectorParams {
            string_params: &[],
            string_vector_params: &[],
            real_vector_params: &[],
            integer_vector_params: &[],
        },
    )
    .map_err(|e| {
        xspice_creation_error(
            format!("Failed to create generated auto-bridge '{}'", instance_name),
            e,
        )
    })?;

    instance.set_temperature(temperature);
    instance.set_ramptime(ramptime);
    instance.set_digital_delay_type(digital_delay_type);
    instance.set_resource_limits(resource_limits);

    if let Some(output_branch) = output_branch {
        match output_branch {
            XspiceAutoBridgeOutputBranch::Scalar { port_idx } => {
                let branch_name = format!("{}#out", instance_name);
                let branch_ordinal = circuit.allocate_branch_named(&branch_name);
                instance
                    .set_output_branch(port_idx, branch_ordinal)
                    .map_err(|e| {
                        SimulationError::Circuit(format!(
                            "Failed to assign branch for generated auto-bridge '{}': {}",
                            instance_name, e
                        ))
                    })?;
            }
            XspiceAutoBridgeOutputBranch::Vector {
                port_idx,
                element_idx,
            } => {
                let branch_name = format!("{}#out[{}]", instance_name, element_idx);
                let branch_ordinal = circuit.allocate_branch_named(&branch_name);
                instance
                    .set_output_vector_branch(port_idx, element_idx, branch_ordinal)
                    .map_err(|e| {
                        SimulationError::Circuit(format!(
                            "Failed to assign branch for generated auto-bridge '{}': {}",
                            instance_name, e
                        ))
                    })?;
            }
        }
    }

    instance.init().map_err(|e| {
        SimulationError::Circuit(format!(
            "Failed to initialize generated auto-bridge '{}': {}",
            instance_name, e
        ))
    })?;

    let mut record = converter_record(
        circuit
            .node_name_by_id(bridge.node)
            .map_or_else(|| bridge.node.to_string(), str::to_owned),
        bridge,
        match bridge.kind {
            XspiceAutoBridgeKind::Adc => crate::circuit::ConverterKind::AdcBridge,
            XspiceAutoBridgeKind::Dac => crate::circuit::ConverterKind::DacBridge,
            XspiceAutoBridgeKind::RealToV => crate::circuit::ConverterKind::RealToV,
            XspiceAutoBridgeKind::VToReal => crate::circuit::ConverterKind::VToReal,
            _ => crate::circuit::ConverterKind::BidiBridge,
        },
        model_name.to_owned(),
        instance_name.clone(),
        crate::circuit::ConverterSource::AutoBridge,
    );
    record.supply = bridge.supply.as_ref().map(|derivation| {
        crate::circuit::ConverterSupply::new(
            bridge.vcc,
            live_supply.and(boundary_supply::live_supply_net(bridge).map(str::to_owned)),
            boundary_supply::supply_source(Some(derivation)),
        )
    });
    // The stock bridges' levels are ngspice's defaults for the supply; a
    // level the bridge reads as a fraction of a live supply tracks it.
    let tracks = live_supply.is_some();
    record.parameters = numeric_params
        .iter()
        .map(|(name, value)| {
            let rule = match name.as_str() {
                "in_low" | "in_high" if low != 0.0 => Some("(vcc+VLOW)/2"),
                "in_low" | "in_high" => Some("vcc/2"),
                "out_low" if low != 0.0 => Some("VLOW"),
                "out_high" => Some("vcc"),
                _ => None,
            };
            let value = if tracks && rule.is_some() {
                value * bridge.vcc
            } else {
                *value
            };
            crate::circuit::ConverterParameter::new(
                name,
                value,
                "V",
                rule,
                crate::circuit::ConverterSource::AutoBridge,
                tracks && rule.is_some(),
            )
        })
        .collect();
    say_bridge_inserted(record.to_string());
    circuit.converter_insertions.push(record);
    if node_names.is_some() && log::log_enabled!(log::Level::Debug) {
        let node_label = xspice_auto_bridge_node_label(node_names, bridge.node);
        let event_label = xspice_auto_bridge_node_label(node_names, event_node);
        if let Some(card) =
            xspice_auto_bridge_generated_card(bridge, &instance_name, &node_label, &event_label)
        {
            log::debug!("Generated auto-bridge card: {card}");
        }
    }
    circuit.add_xspice_instance(instance);
    Ok(())
}

/// Materialize one boundary through the built-in connect-rule converter
/// (`xspice/models/connect_bridges.rs`), on either route, and log its
/// insertion record: every parameter with its value and where it came from.
///
/// A D/A on an XSPICE event node converts each driver of the node separately
/// (one output element per driver, the branches summing on the analog node),
/// so a weak 1 against a strong 0 divides as their resistances say rather
/// than converting the digitally resolved strong 0. An HDL port is one
/// driver already: its own drivers resolve inside the module first.
#[cfg(feature = "veriloga")]
fn add_connect_rule_converter(
    circuit: &mut CircuitData,
    bridge: &PlannedXspiceAutoBridge,
    event_node: usize,
    live_supply: Option<usize>,
    context: XspiceAutoBridgeContext<'_>,
) -> Result<(), SimulationError> {
    use crate::xspice::PortConnection;

    let selected = bridge.connect_module.as_ref();
    let names = context
        .node_names
        .map(<[String]>::to_vec)
        .unwrap_or_else(|| circuit.node_names_sorted());
    let node_label = xspice_auto_bridge_node_label(Some(&names), bridge.node);
    let net = boundary_supply::live_supply_net(bridge).map(str::to_string);
    let (level, source) = match connect_modules::planned_supply_authority(bridge) {
        connect_modules::SupplyAuthority::Statement { level, .. } => (
            level.unwrap_or(bridge.vcc),
            connect_modules::ParameterSource::ConnectStatement,
        ),
        _ => (
            bridge.vcc,
            boundary_supply::supply_source(bridge.supply.as_ref()),
        ),
    };
    let supply = connect_modules::ConverterSupply::new(level, net, source);
    // What converts the boundary: as planned, or the bidirectional converter
    // where only a bidirectional rule covers a one-way port.
    let converts = selected.map_or(bridge.kind, |selected| {
        connect_modules::delegated_kind(&selected.name, bridge.kind)
    });
    let mut law = connect_modules::converter_law(selected, converts, supply)?;
    if let Some(low) = boundary_supply::driven_low(bridge) {
        law = law.onto_swing(low);
    }
    let tracking = live_supply.is_some();

    // A D/A reads the code models that drive its event node: every driver of
    // a legacy XSPICE boundary, and those a split net's segment holds when no
    // module port drives it. An HDL port's own endpoint has none. A segment a
    // module port drives too resolves its drivers first, as Verilog-AMS
    // resolves a digital net before its connect module reads it, so its
    // converter reads the resolved drive instead.
    let module_drives = circuit
        .mixed_signal_hosts
        .iter()
        .any(|host| host.driven_event_nodes().any(|node| node == event_node));
    let drivers = if converts == XspiceAutoBridgeKind::Dac && !module_drives {
        connect_modules::event_node_drivers(circuit, event_node)
    } else {
        Vec::new()
    };
    let width = drivers.len().max(1);
    let (label, code_model, mut connections): (
        &str,
        std::sync::Arc<dyn crate::xspice::CodeModel>,
        Vec<PortConnection>,
    ) = match converts {
        XspiceAutoBridgeKind::Adc => (
            "adc",
            std::sync::Arc::new(crate::xspice::models::ConnectAdc { tracking }),
            vec![
                PortConnection::AnalogVector(vec![bridge.node]),
                PortConnection::DigitalVector(vec![event_node]),
            ],
        ),
        XspiceAutoBridgeKind::Dac => (
            "dac",
            std::sync::Arc::new(crate::xspice::models::ConnectDac { tracking }),
            vec![
                PortConnection::DigitalVector(vec![event_node; width]),
                PortConnection::AnalogVector(vec![bridge.node; width]),
            ],
        ),
        _ => (
            "bidi",
            std::sync::Arc::new(crate::xspice::models::ConnectBidi { tracking }),
            vec![
                PortConnection::DigitalVector(vec![event_node]),
                PortConnection::AnalogVector(vec![bridge.node]),
                PortConnection::AnalogVector(vec![bridge.node]),
            ],
        ),
    };
    if let Some(supply) = live_supply {
        connections.push(PortConnection::Analog(supply));
    }
    let instance_name = format!("{AUTO_BRIDGE_PREFIX}{label}_{event_node}");
    let mut instance = crate::xspice::XspiceInstance::new_with_string_vectors(
        instance_name.clone(),
        code_model,
        connections,
        &law.model_parameters(),
        CodeModelVectorParams {
            string_params: &[],
            string_vector_params: &[],
            real_vector_params: &[],
            integer_vector_params: &[],
        },
    )
    .map_err(|e| {
        xspice_creation_error(
            format!("Failed to create the connect-rule converter '{instance_name}' on node '{node_label}'"),
            e,
        )
    })?;
    instance.set_temperature(context.temperature);
    instance.set_ramptime(context.ramptime);
    instance.set_digital_delay_type(context.digital_delay_type);
    instance.set_resource_limits(context.resource_limits);
    let taps_code_models = !drivers.is_empty();
    if taps_code_models {
        instance.tap_digital_drivers("in", drivers);
    }
    // An HDL port's converter reads the design's strength levels, which the
    // XSPICE value on its event node carries only as a class, resolved with
    // the code models that drive its segment beside it, unless code models
    // alone drive the segment.
    if bridge.event_node.is_some() && !taps_code_models {
        match converts {
            XspiceAutoBridgeKind::Adc => {}
            XspiceAutoBridgeKind::Dac => instance.read_hdl_drives("in"),
            _ => instance.read_hdl_drives("d"),
        }
    }
    instance.init().map_err(|e| {
        SimulationError::Circuit(format!(
            "Failed to initialize the connect-rule converter '{instance_name}' on node \
             '{node_label}': {e}"
        ))
    })?;

    let (module, rules) = match selected {
        Some(selected) => (selected.name.clone(), selected.rules()),
        None => (
            connect_modules::module_name(converts).to_string(),
            connect_modules::ParameterSource::RuleSet(crate::circuit::BUILTIN_RULE_SET.into()),
        ),
    };
    let kind = match converts {
        XspiceAutoBridgeKind::Adc => crate::circuit::ConverterKind::A2d,
        XspiceAutoBridgeKind::Dac => crate::circuit::ConverterKind::D2a,
        _ => crate::circuit::ConverterKind::Bidir,
    };
    let mut record = converter_record(node_label, bridge, kind, module, instance_name, rules);
    record.location = selected.and_then(|selected| selected.location.clone());
    record.parameters = law.record();
    record.supply = Some(law.supply);
    log::info!("{record}");
    circuit.converter_insertions.push(record);
    circuit.add_xspice_instance(instance);
    Ok(())
}

/// A BJT built in a frame of its own and handed back boxed.
///
/// `elaborate_circuit`'s frame stays on the stack under all the work an
/// elaboration does, the flattener's first parse of the functional library
/// and a B-source's expression included, and an unoptimized build gives every
/// by-value temporary in it a slot of its own. A `Bjt` is about 15 KiB, and
/// building one by value there took eight such slots, a third of the frame.
#[inline(never)]
fn boxed_bjt(
    bjt_type: crate::netlist::BjtType,
    name: String,
    collector: crate::NodeId,
    base: crate::NodeId,
    emitter: crate::NodeId,
) -> Box<crate::device::Bjt> {
    Box::new(match bjt_type {
        crate::netlist::BjtType::Npn => crate::device::Bjt::new_npn(name, collector, base, emitter),
        crate::netlist::BjtType::Pnp => crate::device::Bjt::new_pnp(name, collector, base, emitter),
    })
}

/// One by-value builder step on a boxed device, taken in a frame of its own
/// for the reason [`boxed_bjt`] gives.
#[inline(never)]
fn rebuilt<T>(mut device: Box<T>, step: impl FnOnce(T) -> T) -> Box<T> {
    *device = step(*device);
    device
}

/// An analysis that needs a particular branch layout before the matrix is built.
#[derive(Clone, Copy)]
pub(super) enum BranchRequest<'a> {
    DcSweep(crate::circuit::DcSourceSweep<'a>),
    TerminalCurrent(&'a str),
}

/// A deck flattened as its build flattens it, for a caller that reads the
/// flat elements before it builds the deck: `rspice check` runs its topology
/// checks on them, and the build then takes them rather than flattening the
/// deck a second time.
pub struct FlattenedDeck<'a> {
    netlist: &'a Netlist,
    flattened: crate::netlist::FlattenedNetlist,
    parameter_direction: Option<Box<crate::netlist::ParameterDirectionCapture>>,
    /// The hierarchy depth and element limits it was flattened under.
    limits: (usize, usize),
    /// Whether flattening drew from the deck's statistical stream. A build
    /// rewinds that stream before it flattens, so a deck whose flattening
    /// draws is flattened again there.
    drew: bool,
}

impl FlattenedDeck<'_> {
    /// The deck's flat elements.
    pub fn elements(&self) -> &[Element] {
        &self.flattened.elements
    }

    /// This flattening, for a build of `netlist` under `limits`, when it is
    /// the one that build would make: the same deck, untouched by the
    /// rewrites a build makes first (`.VEC` inputs, a statistical sample,
    /// startup validation each build from a copy), the same limits, and no
    /// statistical draw.
    fn reusable_for(
        self,
        netlist: &Netlist,
        limits: &ResourceLimits,
    ) -> Option<(
        crate::netlist::FlattenedNetlist,
        Option<Box<crate::netlist::ParameterDirectionCapture>>,
    )> {
        (std::ptr::eq(self.netlist, netlist)
            && self.limits == (limits.max_hierarchy_depth, limits.max_flattened_elements)
            && !self.drew)
            .then_some((self.flattened, self.parameter_direction))
    }
}

impl Engine {
    /// Flatten `netlist` as [`Self::build_circuit_with_abort`] would, for
    /// [`Self::build_flattened_circuit_with_abort`] to build. The elements and
    /// any refusal are those of
    /// [`flatten_netlist_with_models_config_with_abort`] under this engine's
    /// hierarchy limits.
    pub fn flatten_for_build_with_abort<'a>(
        &self,
        netlist: &'a Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<FlattenedDeck<'a>, ParseWithAbortError> {
        let limits = &self.config.resource_limits;
        let draws = netlist.params.statistical_draw_count();
        let (flattened, parameter_direction) = flatten_netlist_with_parameter_direction(
            netlist,
            FlattenerConfig {
                max_depth: limits.max_hierarchy_depth,
                max_elements: limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            abort,
        )?;
        Ok(FlattenedDeck {
            netlist,
            flattened,
            parameter_direction,
            limits: (limits.max_hierarchy_depth, limits.max_flattened_elements),
            drew: netlist.params.statistical_draw_count() != draws,
        })
    }

    /// [`Self::build_circuit_with_abort`] of the deck `deck` flattened, taking
    /// its flattening where it is the one the build would make.
    pub fn build_flattened_circuit_with_abort(
        &self,
        deck: FlattenedDeck<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        self.build_circuit_for_analysis(deck.netlist, &[], None, Some(deck), None, abort)
            .map(|built| built.circuit)
    }
}

impl Engine {
    /// A source includes its generated modules and design dependencies. A
    /// library map can supply masters even without a source card in the deck.
    pub(in crate::engine) fn has_hdl_units(
        netlist: &Netlist,
        config: &crate::SimulationConfig,
    ) -> bool {
        !netlist.veriloga_includes.is_empty() || config.hdl.library_map.is_some()
    }

    #[cfg(feature = "veriloga")]
    fn hdl_library_map_path(&self, netlist: &Netlist) -> Option<PathBuf> {
        // `.options hdl_libmap` is relative to the deck, as its other
        // file references are.
        self.config.hdl.library_map.as_deref().map(|map| {
            let deck = netlist
                .source_path
                .as_deref()
                .and_then(std::path::Path::parent)
                .or(self.config.hdl.deck_directory.as_deref());
            match deck {
                Some(deck) if map.is_relative() => deck.join(map),
                _ => map.to_path_buf(),
            }
        })
    }

    /// LTspice and QSPICE use AC=0 to select the ordinary resistance.
    /// Device construction and sensitivity must select the same field.
    pub(in crate::engine) fn uses_resistor_ac_override(netlist: &Netlist, ac: Value) -> bool {
        use crate::netlist::SpiceInputProfile;
        ac != 0.
            || !matches!(
                netlist.ast_overlay().input_profile,
                SpiceInputProfile::Ltspice | SpiceInputProfile::Qspice
            )
    }

    /// Effective resistor parameters after parameter substitution.
    ///
    /// Answers "what values did this device actually receive?" once `.PARAM`
    /// expressions, model cards, and `.STEP` bindings have been applied — the
    /// question a schematic inspector or a sweep report asks.
    pub fn resolved_resistor_parameters(
        &self,
        netlist: &Netlist,
        resistor_name: &str,
    ) -> Result<Option<ResolvedResistorParameters>, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        let mut flattened = flatten_netlist_with_models(netlist)
            .map_err(|e| SimulationError::Netlist(format!("Flattening error: {}", e)))?;
        let mut effective_netlist;
        let netlist = if flattened.scoped_models.is_empty() {
            netlist
        } else {
            effective_netlist = netlist.clone();
            effective_netlist.models.extend(flattened.scoped_models);
            &effective_netlist
        };

        geometry_scale::scale_instance_geometry(
            &mut flattened.elements,
            netlist,
            engine.config.spice_dialect,
        );

        let Some(element) = flattened
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(resistor_name))
        else {
            return Ok(None);
        };

        let ElementKind::Resistor {
            value,
            value_expr,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            return Ok(None);
        };

        let resolution = ModelResolution::new(netlist, &NoAbort);
        let netlist = &resolution;
        resolve_resistor_effective_parameters(
            netlist,
            &element.name,
            *value,
            value_expr.as_deref(),
            ResistorResolutionContext {
                model_name: model.as_deref(),
                instance_params,
                temperature_kelvin: engine.config.temperature,
                spice_dialect: engine.config.spice_dialect,
            },
        )
        .map(Some)
    }

    /// Return a canonical effective resistor parameter suitable for device
    /// reporting. Parameters copied from the model are resolved through the
    /// same path used to construct the simulated resistor.
    pub fn resolved_resistor_parameter(
        &self,
        netlist: &Netlist,
        resistor_name: &str,
        parameter: &str,
    ) -> Result<Option<f64>, SimulationError> {
        let Some(parameters) = self.resolved_resistor_parameters(netlist, resistor_name)? else {
            return Ok(None);
        };
        Ok(match parameter.to_ascii_uppercase().as_str() {
            "R" | "VALUE" | "RES" | "RESISTANCE" => Some(parameters.reported_resistance),
            "W" | "WIDTH" | "DEFW" => Some(parameters.width),
            "TC" | "TC1" => Some(parameters.tc1),
            "TC2" => Some(parameters.tc2),
            "TEMP" | "TEMPER" => Some(parameters.temperature_celsius),
            _ => None,
        })
    }

    /// Effective inductance after parameter substitution.
    pub fn resolved_inductor_value(
        &self,
        netlist: &Netlist,
        inductor_name: &str,
    ) -> Result<Option<f64>, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        let flattened = flatten_netlist_with_models(netlist)
            .map_err(|e| SimulationError::Netlist(format!("Flattening error: {}", e)))?;
        let mut effective_netlist;
        let netlist = if flattened.scoped_models.is_empty() {
            netlist
        } else {
            effective_netlist = netlist.clone();
            effective_netlist.models.extend(flattened.scoped_models);
            &effective_netlist
        };

        let Some(element) = flattened
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(inductor_name))
        else {
            return Ok(None);
        };

        let ElementKind::Inductor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            return Ok(None);
        };

        let resolution = ModelResolution::new(netlist, &NoAbort);
        let netlist = &resolution;
        resolve_inductor_instance_value(
            netlist,
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            engine.config.temperature,
            engine.config.spice_dialect,
        )
        .map(Some)
    }

    /// Effective capacitance after parameter substitution.
    pub fn resolved_capacitor_value(
        &self,
        netlist: &Netlist,
        capacitor_name: &str,
    ) -> Result<Option<f64>, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        let mut flattened = flatten_netlist_with_models(netlist)
            .map_err(|e| SimulationError::Netlist(format!("Flattening error: {}", e)))?;
        let mut effective_netlist;
        let netlist = if flattened.scoped_models.is_empty() {
            netlist
        } else {
            effective_netlist = netlist.clone();
            effective_netlist.models.extend(flattened.scoped_models);
            &effective_netlist
        };

        geometry_scale::scale_instance_geometry(
            &mut flattened.elements,
            netlist,
            engine.config.spice_dialect,
        );

        let Some(element) = flattened
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case(capacitor_name))
        else {
            return Ok(None);
        };

        let ElementKind::Capacitor {
            value,
            model,
            instance_params,
            ..
        } = &element.kind
        else {
            return Ok(None);
        };

        let resolution = ModelResolution::new(netlist, &NoAbort);
        let netlist = &resolution;
        resolve_capacitor_instance_value(
            netlist,
            &element.name,
            *value,
            model.as_deref(),
            instance_params,
            engine.config.temperature,
            engine.config.spice_dialect,
        )
        .map(Some)
    }

    /// Inspect every geometry-binned MOS model reference without constructing
    /// device equations or allocating a circuit matrix.
    ///
    /// The returned receipt is the authoritative frontend projection: it uses
    /// the same hierarchy flattening, scoped model cards, expression context,
    /// geometry tolerance, and declaration-order resolver as
    /// [`Self::build_circuit`]. Shared inclusive edges remain deterministic;
    /// uncovered instances, malformed bounds, and positive-area overlaps fail
    /// closed rather than yielding a partial receipt.
    pub fn inspect_model_bins(
        &self,
        netlist: &Netlist,
    ) -> Result<ModelBinInspection, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        engine.ensure_valid_configuration()?;
        netlist.params.restart_statistical_stream();
        let flattened = flatten_netlist_with_models_config_with_abort(
            netlist,
            FlattenerConfig {
                max_depth: engine.config.resource_limits.max_hierarchy_depth,
                max_elements: engine.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            &NoAbort,
        )
        .map_err(|error| map_build_parse_error("model-bin hierarchy flattening", error))?;
        engine.inspect_resolved_model_bins(netlist, flattened, None)
    }

    /// [`Self::inspect_model_bins`], with each instance no bin card of its
    /// family covers named as a gap, as [`Self::model_bin_coverage_gaps`]
    /// names it, rather than refusing every other instance's decision.
    ///
    /// One flattening, one resolver: an instance's decision here is the one
    /// circuit construction makes, and an instance is a gap exactly when
    /// construction refuses it as uncovered.
    pub fn inspect_model_bin_decisions(
        &self,
        netlist: &Netlist,
    ) -> Result<ModelBinDecisions, SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        engine.ensure_valid_configuration()?;
        netlist.params.restart_statistical_stream();
        let flattened = flatten_netlist_with_models_config_with_abort(
            netlist,
            FlattenerConfig {
                max_depth: engine.config.resource_limits.max_hierarchy_depth,
                max_elements: engine.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            &NoAbort,
        )
        .map_err(|error| map_build_parse_error("model-bin hierarchy flattening", error))?;
        let mut gaps = Vec::new();
        let inspection = engine.inspect_resolved_model_bins(netlist, flattened, Some(&mut gaps))?;
        Ok(ModelBinDecisions { inspection, gaps })
    }

    /// [`Self::validate_model_bin_contracts`] over `flattened`, the
    /// flattening of a freshly parsed `netlist` under this engine's limits
    /// that the caller has already made, so a caller that needs the
    /// flattening for other checks too makes it once.
    pub fn validate_flattened_model_bin_contracts(
        &self,
        netlist: &Netlist,
        flattened: crate::netlist::FlattenedNetlist,
    ) -> Result<(), SimulationError> {
        let engine = self.resolved_for_netlist(netlist);
        engine.ensure_valid_configuration()?;
        engine
            .inspect_resolved_model_bins(netlist, flattened, None)
            .map(|_| ())
    }

    /// The inspection [`Self::inspect_model_bins`] makes once `netlist` is
    /// flattened, on an engine already resolved for it. With `gaps`, an
    /// instance no card of its family covers is recorded there instead of
    /// refusing the inspection.
    fn inspect_resolved_model_bins(
        &self,
        netlist: &Netlist,
        mut flattened: crate::netlist::FlattenedNetlist,
        mut gaps: Option<&mut Vec<ModelBinCoverageGap>>,
    ) -> Result<ModelBinInspection, SimulationError> {
        let engine = self;
        let mut effective_model_netlist;
        let netlist = if flattened.scoped_models.is_empty() {
            netlist
        } else {
            effective_model_netlist = netlist.clone();
            effective_model_netlist
                .models
                .extend(flattened.scoped_models);
            &effective_model_netlist
        };

        let resolution = ModelResolution::new(netlist, &NoAbort);
        let netlist = &resolution;
        geometry_scale::scale_instance_geometry(
            &mut flattened.elements,
            netlist,
            engine.config.spice_dialect,
        );
        let mut inspection = ModelBinInspection::default();
        // Evaluate every declared bin card before resolving instances. This
        // makes the receipt a complete audit of the exact executable model
        // set rather than only a trace of families happened to be referenced
        // by placed devices. It also prevents a malformed dormant card from
        // becoming a latent production failure when a geometry later reaches
        // that family. The bounds read here are the ones every instance's
        // choice then reads.
        let bounds = netlist.bin_bounds(engine.config.temperature);
        for (declaration_order, model) in netlist.models.iter().enumerate() {
            let Some(geometry) = bounds.get(declaration_order)? else {
                continue;
            };
            inspection.cards.push(ModelBinCardInspection {
                model: model.name.clone(),
                family: model_bin_family_name(&model.name).to_owned(),
                model_type: model.model_type.clone(),
                declaration_order,
                geometry,
            });
        }

        for element in &flattened.elements {
            let ElementKind::Mosfet {
                model,
                instance_params,
                ..
            } = &element.kind
            else {
                continue;
            };
            if let Some(gaps) = gaps.as_deref_mut()
                && let Some(gap) = model_bin_coverage_gap(
                    netlist,
                    &element.name,
                    model,
                    instance_params,
                    engine.config.temperature,
                )?
            {
                gaps.push(gap);
                continue;
            }
            let Some(resolved) = resolve_binned_model_def(
                netlist,
                &element.name,
                model,
                instance_params,
                engine.config.temperature,
            )?
            else {
                continue;
            };
            let Some(_) = bounds.get(resolved.declaration_order)? else {
                continue;
            };
            inspection.instances.push(ModelBinInstanceInspection {
                element: element.name.clone(),
                requested_model: model.clone(),
                selected_model: resolved.model.name.clone(),
                selection: resolved.selection,
                match_count: resolved.match_count,
                length: instance_param(instance_params, &["L", "LENGTH"]),
                width: instance_param(instance_params, &["W", "WIDTH"]),
                nfin: instance_param(instance_params, &["NFIN"]),
                multiplier: instance_param(instance_params, &["M"]),
            });
        }

        Ok(inspection)
    }

    /// Validate every geometry-binned MOS model reference using the exact
    /// authoritative inspection path retained by frontends.
    pub fn validate_model_bin_contracts(&self, netlist: &Netlist) -> Result<(), SimulationError> {
        self.inspect_model_bins(netlist).map(|_| ())
    }

    /// Every flattened MOS instance whose geometry no bin card of its family
    /// covers, each with the family card nearest to it.
    ///
    /// [`Self::build_circuit`] refuses the first such instance with a message;
    /// this names all of them, with the geometry they were evaluated at, over
    /// the same flattening, scoped cards, expression context and inclusive
    /// bounds. A malformed card fails here as it fails construction, and a
    /// raised `abort` stops it as it stops construction, with
    /// [`SimulationError::Aborted`].
    pub fn model_bin_coverage_gaps(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<ModelBinCoverageGap>, SimulationError> {
        check_build_abort(abort)?;
        let engine = self.resolved_for_netlist(netlist);
        engine.ensure_valid_configuration()?;
        netlist.params.restart_statistical_stream();
        let mut flattened = flatten_netlist_with_models_config_with_abort(
            netlist,
            FlattenerConfig {
                max_depth: engine.config.resource_limits.max_hierarchy_depth,
                max_elements: engine.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            abort,
        )
        .map_err(|error| map_build_parse_error("model-bin hierarchy flattening", error))?;
        let mut effective_model_netlist;
        let netlist = if flattened.scoped_models.is_empty() {
            netlist
        } else {
            effective_model_netlist = netlist.clone();
            effective_model_netlist
                .models
                .extend(flattened.scoped_models);
            &effective_model_netlist
        };
        let resolution = ModelResolution::new(netlist, abort);
        geometry_scale::scale_instance_geometry(
            &mut flattened.elements,
            &resolution,
            engine.config.spice_dialect,
        );
        let mut gaps = Vec::new();
        for element in &flattened.elements {
            let ElementKind::Mosfet {
                model,
                instance_params,
                ..
            } = &element.kind
            else {
                continue;
            };
            check_build_abort(abort)?;
            gaps.extend(model_bin_coverage_gap(
                &resolution,
                &element.name,
                model,
                instance_params,
                engine.config.temperature,
            )?);
        }
        Ok(gaps)
    }

    /// Match the eager root bindings to the temperature at which the device
    /// laws will be solved. Prepared study points already own their bindings.
    pub(super) fn ambient_deck(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Box<Netlist>>, SimulationError> {
        let Some(parsed) = netlist.eager_temperature_kelvin() else {
            return Ok(None);
        };
        if parsed == self.config_for_deck(netlist).temperature {
            return Ok(None);
        }
        let policy = self.replay_temperature(netlist, None);
        let mut rebound = netlist
            .replay_ambient_with_abort(
                policy.fixed,
                policy.fallback,
                self.config.resource_limits,
                abort,
            )
            .map_err(|error| map_build_parse_error("ambient temperature", error))?;
        let mut overlay = netlist.ast_overlay().clone();
        overlay.used_default_temperature = rebound.ast_overlay().used_default_temperature;
        overlay.default_temperature = rebound.ast_overlay().default_temperature;
        Self::reapply_ast_overlay_with_abort(&mut rebound, &overlay, abort)?;
        Ok(Some(rebound))
    }

    pub(super) fn statistical_deck(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Box<Netlist>>, SimulationError> {
        let ambient = self.ambient_deck(netlist, abort)?;
        let active = ambient.as_deref().unwrap_or(netlist);
        let Some(mut readings) = active
            .attached_statistics_readings(self.config.resource_limits, abort)
            .map_err(|error| map_build_parse_error("statistical binding", error))?
        else {
            return Ok(ambient);
        };
        for reading in &mut readings {
            Self::reapply_ast_overlay_with_abort(reading, active.ast_overlay(), abort)?;
        }
        active
            .bind_attached_statistics(readings, abort)
            .map(Some)
            .map_err(|error| map_build_parse_error("statistical binding", error))
    }

    /// Build a circuit from a netlist, using a non-cancellable compatibility path.
    pub fn build_circuit(&self, netlist: &Netlist) -> Result<CircuitData, SimulationError> {
        self.build_circuit_with_abort(netlist, &NoAbort)
    }

    /// Build a circuit while observing cooperative cancellation throughout
    /// validation, hierarchy flattening, and device instantiation.
    ///
    /// All public cancellable analyses use this entry point so a large or
    /// deeply hierarchical deck cannot make a timeout, UI stop request, or
    /// Python interrupt wait for construction to finish.
    pub fn build_circuit_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        self.build_circuit_with_rf_ports(netlist, &[], abort)
            .map(|built| built.circuit)
    }

    /// The circuit a time-domain analysis other than a transient builds of
    /// `netlist`: an N-port in it carries its rational model's realisation.
    pub(super) fn build_time_domain_circuit_with_abort(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        let _time_domain = nport::TimeDomainBuild::start();
        self.build_circuit_with_abort(netlist, abort)
    }

    pub(super) fn build_transient_circuit_with_abort(
        &self,
        netlist: &Netlist,
        tstop: Value,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        self.build_circuit_for_analysis(netlist, &[], Some(tstop), None, None, abort)
            .map(|built| built.circuit)
    }

    /// The circuit a transient to `tstop` builds of `netlist`, given `built`,
    /// the circuit [`Self::build_circuit_with_abort`] built of it: `built`
    /// itself when a stop time changes nothing in it, else the transient's
    /// own build.
    pub(super) fn transient_circuit_from(
        &self,
        netlist: &Netlist,
        built: CircuitData,
        tstop: Value,
        abort: &dyn AbortSignal,
    ) -> Result<CircuitData, SimulationError> {
        if self.small_signal_state.is_none() && !stop_time_changes(&built) {
            return Ok(built);
        }
        drop(built);
        self.build_transient_circuit_with_abort(netlist, tstop, abort)
    }

    /// Retain RF identities from the same elaboration that constructs the circuit.
    pub(super) fn build_circuit_with_rf_ports(
        &self,
        netlist: &Netlist,
        default_ports: &[crate::analysis::s_param::Port],
        abort: &dyn AbortSignal,
    ) -> Result<BuiltRfCircuit, SimulationError> {
        self.build_circuit_for_analysis(netlist, default_ports, None, None, None, abort)
    }

    /// Build the circuit a deck describes. A refusal names the deck's models
    /// and subcircuits as the deck does.
    pub(super) fn build_circuit_for_analysis(
        &self,
        netlist: &Netlist,
        default_ports: &[crate::analysis::s_param::Port],
        transient_stop_time: Option<Value>,
        flattened: Option<FlattenedDeck<'_>>,
        request: Option<BranchRequest<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<BuiltRfCircuit, SimulationError> {
        // Covers RF ports, transient stop times and branch requests too.
        // FlattenedDeck::reusable_for checks the actual root by identity.
        let rebound = if netlist.spectre_statistical_coordinate.is_some()
            || netlist.spectre_statistics.trial.is_some()
            || netlist.has_bound_statistics()
        {
            self.statistical_deck(netlist, abort)?
        } else {
            self.ambient_deck(netlist, abort)?
        };
        let netlist = rebound.as_deref().unwrap_or(netlist);
        self.settle_circuit(
            netlist,
            default_ports,
            transient_stop_time,
            flattened,
            request,
            abort,
        )
        .map_err(|error| error.saying(|text| netlist.text_without_branches(text)))
    }

    /// Elaborate the deck until nothing it settles changes the circuit.
    ///
    /// A deck that names no node 0 is built as written first. Only when
    /// nothing in that circuit references node 0 either is it built once more,
    /// with the reference that build chose aliased to node 0 before any node
    /// exists; see [`ground_reference`]. A deck whose auto-bridge templates
    /// write cards that translate is built again with them; see
    /// [`template_cards`].
    ///
    /// The elaboration hands its circuit back boxed. This frame stays on the
    /// stack under every elaboration, a deeply nested expression's included,
    /// and an unoptimized build gives each temporary of the circuit its own
    /// slot in it.
    fn settle_circuit(
        &self,
        netlist: &Netlist,
        default_ports: &[crate::analysis::s_param::Port],
        transient_stop_time: Option<Value>,
        flattened: Option<FlattenedDeck<'_>>,
        request: Option<BranchRequest<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<BuiltRfCircuit, SimulationError> {
        // Expressions elaborated here are read in the deck's dialect.
        let _numbers = crate::spice_number::read_numbers_as(netlist.number_reading());
        // An engine holding a transient state elaborates the transient's own
        // topology, so the circuit a small-signal analysis builds and the
        // state it linearizes around are one elaboration.
        let transient_stop_time = transient_stop_time.or_else(|| {
            self.small_signal_state
                .as_deref()
                .map(super::small_signal_state::TransientStateBias::transient_stop)
        });
        let _elaboration_timer = self.phase_timings().map(ElaborationTimer::start);
        let mut settled = Settled::default();
        let mut flattened = flattened;
        let built = loop {
            match self.elaborate_circuit(
                netlist,
                default_ports,
                transient_stop_time,
                &settled,
                false,
                flattened.take(),
                request,
                abort,
            )? {
                Elaborated::Circuit(built) => break built,
                Elaborated::Reference(reference) => settled.reference = Some(reference),
                Elaborated::TemplateCards(cards) => settled.template_cards.append(cards),
            }
        };
        #[cfg(feature = "veriloga")]
        self.record_module_units(&built.circuit);
        if log::log_enabled!(log::Level::Info) {
            let inventory = built.circuit.inventory_line();
            // A run elaborates the same circuit for its operating point, each
            // sweep point and each Monte Carlo sample; it says what it built
            // once for each circuit that differs.
            if crate::log_scope::first_saying(&inventory) {
                log::info!("{inventory}");
            }
        }
        if crate::backends::is_recording() {
            crate::backends::record(&built.circuit.execution_backends());
        }
        let mut built = built;
        built.circuit.analog_task_output = self.config.hdl.output.clone();
        built.circuit.floating_startup_groups =
            self.floating_startup_groups(netlist, &built.circuit);
        #[cfg(feature = "veriloga")]
        built
            .circuit
            .configure_analog_hdl(&self.config.hdl, &self.hdl_run_files)
            .map_err(SimulationError::Circuit)?;
        #[cfg(behavioral_kernels)]
        self.install_behavioral_kernels(&mut built.circuit)?;
        if default_ports.is_empty()
            // These analyses can add branches an ordinary build would not have.
            && (request.is_none() || matches!(request, Some(BranchRequest::DcSweep(..)))
                && built.circuit.resistor_branches.is_empty())
            && (transient_stop_time.is_none() || !stop_time_reshapes(&built.circuit))
            // The deck as written has the private nodes.
            && (!built.circuit.integrals_in_expressions
                || built.circuit.integral_nodes.is_empty())
        {
            self.record_built_topology(netlist, &built.circuit);
        }
        Ok(*built)
    }

    /// One elaboration of the deck, with what earlier ones settled: the
    /// reference, when given, aliased to node 0 before any node exists, and
    /// the template cards built with the deck's own.
    ///
    /// Without a reference, it returns the one the deck should take instead of
    /// a circuit: only when the deck names no node 0, has a voltage source to
    /// take one from, and nothing in the circuit just built references node 0.
    /// It returns template cards when a template wrote some that translate.
    ///
    /// A refusal names the card it is about, unless its site knew a narrower
    /// place.
    #[allow(clippy::too_many_arguments)]
    fn elaborate_circuit(
        &self,
        netlist: &Netlist,
        default_ports: &[crate::analysis::s_param::Port],
        transient_stop_time: Option<Value>,
        settled: &Settled,
        // Whether `netlist` already carries the SPICE leaves of its HDL
        // designs as cards (`hdl_spice_leaves`).
        leaves_built: bool,
        // The deck as a caller already flattened it, taken in place of
        // flattening it again where it is the flattening this build makes.
        flattened: Option<FlattenedDeck<'_>>,
        request: Option<BranchRequest<'_>>,
        abort: &dyn AbortSignal,
    ) -> Result<Elaborated, SimulationError> {
        let mut instance_cards = HashMap::new();
        let mut part = String::new();
        let built = self
            .elaborate_circuit_unlocated(
                netlist,
                default_ports,
                transient_stop_time,
                settled,
                leaves_built,
                flattened,
                request,
                &mut instance_cards,
                &mut part,
                abort,
            )
            .map_err(|error| at_instance_card(error, &instance_cards))
            .map_err(|error| at_its_card(error, &part, netlist))?;
        // The circuit stands: what runs from here is the analysis, whose own stages (an operating
        // point first, where it solves one) report themselves.
        abort.observe_phase(crate::abort_signal::EnginePhase::Analysis);
        Ok(built)
    }

    /// [`Self::elaborate_circuit`] without locating its refusals.
    /// `instance_cards` receives, once the deck is flattened, where each
    /// instance left to the builder was written, and `part` holds the name of
    /// the part being built.
    #[allow(clippy::too_many_arguments)]
    fn elaborate_circuit_unlocated(
        &self,
        netlist: &Netlist,
        default_ports: &[crate::analysis::s_param::Port],
        transient_stop_time: Option<Value>,
        settled: &Settled,
        leaves_built: bool,
        flattened: Option<FlattenedDeck<'_>>,
        request: Option<BranchRequest<'_>>,
        instance_cards: &mut HashMap<String, crate::netlist::NetlistSourceLocation>,
        part: &mut String,
        abort: &dyn AbortSignal,
    ) -> Result<Elaborated, SimulationError> {
        let Settled {
            reference,
            template_cards,
        } = settled;
        let reference = reference.as_deref();
        self.ensure_valid_configuration()?;
        check_build_abort(abort)?;
        check_netlist_source_resource_limits(self, netlist, abort)?;
        // A `.VEC` file's inputs are sources of the deck from here on.
        let vector_inputs;
        let netlist = if netlist.vector_files.is_empty() {
            netlist
        } else {
            vector_inputs = vector_inputs::with_vector_inputs(
                netlist,
                self.config.resource_limits.max_external_data_bytes,
            )?;
            &vector_inputs
        };
        // The deck as given, which a design's SPICE leaves are added to and
        // whose own cells the HDL compiler is offered.
        #[cfg(feature = "veriloga")]
        let deck_netlist = netlist;
        #[cfg(not(feature = "veriloga"))]
        let _ = leaves_built;
        let mut statistical_base;
        let mut statistical_process = BTreeMap::new();
        let mut statistical_coordinate = None;
        let mut statistical_temperature = self.config.temperature;
        let requested_coordinate = spectre_statistical_coordinate_for_build(netlist);
        // A trial the deck names draws only the variations it asks for.
        let scoped_trial;
        let netlist = match netlist.spectre_statistics.trial {
            Some(trial)
                if netlist.spectre_statistical_coordinate.is_none()
                    && !(trial.process && trial.mismatch) =>
            {
                let mut scoped = netlist.clone();
                scoped
                    .spectre_statistics
                    .retain_scopes(trial.process, trial.mismatch);
                scoped_trial = scoped;
                &scoped_trial
            }
            _ => netlist,
        };
        let tolerances = trial_tolerances(netlist)?;
        let netlist = if netlist.spectre_statistics.variations.is_empty()
            && tolerances.variations.is_empty()
        {
            netlist
        } else if let Some(coordinate) = requested_coordinate {
            check_build_abort(abort)?;
            // An explicit coordinate carries the sweep's temperature. A
            // deck-named trial keeps its seed at every corner, but spread
            // expressions still see the temperature being solved.
            let celsius = if netlist.spectre_statistical_coordinate.is_some() {
                coordinate.temperature_celsius
            } else {
                self.resolved_temperature_celsius(netlist)
            };
            statistical_temperature = crate::constants::celsius_to_kelvin(celsius);
            statistical_base = netlist.clone();
            if celsius != netlist.options.temp.unwrap_or(27.0) {
                statistical_base.params.set_temperature_defaults(celsius);
            }
            statistical_process = netlist
                .spectre_statistics
                .sample_process(&statistical_base.params, &coordinate)
                .map_err(|error| SimulationError::Circuit(error.to_string()))?;
            check_build_abort(abort)?;
            if !tolerances.variations.is_empty() {
                // The parameter is global only so its value can travel
                // through the X arguments. It represents device mismatch.
                // Use the mismatch sampler's Latin padding so a part never
                // reuses the first process variable's Halton dimension.
                use crate::netlist::SpectreSampling;
                let mut part_coordinate = coordinate.clone();
                if let SpectreSampling::LowDiscrepancy { strata } = coordinate.sampling {
                    part_coordinate.sampling = SpectreSampling::LatinHypercube { strata };
                }
                statistical_process.extend(
                    tolerances
                        .sample_process(&statistical_base.params, &part_coordinate)
                        .map_err(|error| SimulationError::Circuit(error.to_string()))?,
                );
                statistical_base
                    .spectre_statistics
                    .variations
                    .extend(tolerances.variations);
            }
            record_process_draws(&statistical_base, &statistical_process)?;
            // A Monte Carlo trial that keeps its parameters writes them into
            // the run's log.
            if let Some(line) = statistical_base
                .spectre_statistics
                .trial_draws_line_with_parts(
                    &statistical_process,
                    &statistical_base.options.part_tolerances,
                )
            {
                log::info!("{line}");
            }
            for (name, value) in &statistical_process {
                statistical_base.params.set(name, *value);
            }
            statistical_coordinate = Some(coordinate);
            &statistical_base
        } else {
            netlist
        };
        // One elaboration, one statistical sequence. Subcircuit `.param`s that
        // call `agauss`/`unif` are evaluated during flattening below, so
        // without this a netlist built twice draws different mismatch offsets
        // and the same deck disagrees with itself run to run. Monte-Carlo
        // sweeps are unaffected: they vary parameters through their own seeded
        // sampler and re-elaborate per run.
        netlist.params.restart_statistical_stream();
        let mut startup_validated;
        let netlist = if !netlist.has_startup_directives() {
            netlist
        } else {
            startup_validated = netlist.clone();
            crate::netlist::validate_startup_directives_with_abort(&mut startup_validated, abort)
                .map_err(|error| map_build_parse_error("startup validation", error))?;
            &startup_validated
        };
        crate::netlist::validate_output_requests_with_abort(netlist, abort)
            .map_err(|error| map_build_parse_error("output validation", error))?;
        check_build_abort(abort)?;
        let mut circuit = CircuitData::new();
        circuit.scheduler.xspice_max_event_passes = netlist.options.max_event_passes;
        circuit.inductors.ic_mode = match self.config.spice_dialect {
            SpiceDialect::Ngspice => crate::circuit::InductorIcMode::UicOnly,
            SpiceDialect::Xyce | SpiceDialect::BestAvailable => {
                crate::circuit::InductorIcMode::TransientOperatingPoint
            }
        };
        if netlist
            .options
            .device_pnjmaxi
            .is_some_and(|value| !value.is_finite() || value <= 0.0)
        {
            return Err(SimulationError::Circuit(
                "DEVICE.PNJMAXI must be a finite scalar greater than zero".into(),
            ));
        }
        let nominal_temperature = netlist.options.tnom.unwrap_or(27.0);
        if !nominal_temperature.is_finite() || nominal_temperature <= -273.15 {
            return Err(SimulationError::Circuit(
                "TNOM (nominal temperature) must be finite and above absolute zero".into(),
            ));
        }
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        {
            circuit
                .generated_simulation_parameters
                .set_pnjmaxi(netlist.options.device_pnjmaxi);
            circuit
                .generated_simulation_parameters
                .set_gmin(self.config.convergence_config.junction_gmin_target);
            // Every other value the deck fixes for the whole run that
            // `$simparam` has a name for (LRM 2.4 section 9.15 leaves the list
            // to the simulator). "reltol" stays unknown, so a model takes its own
            // default: HICUM/L2 skips a charge correction smaller than this
            // value, and the deck's 1e-3 puts a 2.6 % step in its current.
            use rspice_veriloga_runtime::SimulationParameter;
            for (parameter, value) in [
                (SimulationParameter::Tnom, nominal_temperature),
                (
                    SimulationParameter::Scale,
                    netlist.options.scale.unwrap_or(1.0),
                ),
                (SimulationParameter::Abstol, self.current_abstol()),
                (SimulationParameter::Vntol, self.voltage_abstol()),
                (SimulationParameter::Chgtol, self.charge_abstol()),
            ] {
                circuit
                    .generated_simulation_parameters
                    .try_set(parameter, Some(value))
                    .map_err(|error| SimulationError::Circuit(error.into()))?;
            }
        }
        circuit.set_global_shunts(
            self.nodal_shunt_conductance(),
            netlist.options.gshunt.unwrap_or(0.0),
        );
        circuit.settled_node_gmin = self.config.convergence_config.gmin_target.max(0.0);
        circuit.capacitors.xyce_external_ac_charge =
            self.config.spice_dialect == SpiceDialect::Xyce;
        circuit.b3soi_gmin_scale = if self.config.b3soi_gmin_scaling {
            1.0e-6
        } else {
            1.0
        };

        // Flatten subcircuit instances into top-level elements, unless the
        // caller's flattening of this very deck is the one this would make.
        let reused =
            flattened.and_then(|deck| deck.reusable_for(netlist, &self.config.resource_limits));
        let (flattened, parameter_direction) = match reused {
            Some(reused) => reused,
            None => {
                abort.observe_phase(crate::abort_signal::EnginePhase::Flattening);
                let flatten_started = self
                    .phase_timings()
                    .map(|_| crate::time_compat::Instant::now());
                let flattened = flatten_netlist_with_parameter_direction(
                    netlist,
                    FlattenerConfig {
                        max_depth: self.config.resource_limits.max_hierarchy_depth,
                        max_elements: self.config.resource_limits.max_flattened_elements,
                        ..FlattenerConfig::default()
                    },
                    abort,
                )
                .map_err(|error| {
                    let master = match &error {
                        ParseWithAbortError::Parse(error) => match error.cause() {
                            ParseError::UndefinedSubcircuit(undefined) => {
                                Some(undefined.subcircuit_name.clone())
                            }
                            _ => None,
                        },
                        ParseWithAbortError::Aborted => None,
                    };
                    let refusal = map_build_parse_error("subcircuit flattening", error);
                    match master {
                        Some(master) => {
                            with_intended_master(refusal, &master, deck_master_names(netlist))
                        }
                        None => refusal,
                    }
                })?;
                if let (Some(timings), Some(started)) = (self.phase_timings(), flatten_started) {
                    let elapsed = started.elapsed();
                    timings.record(|record| record.flatten += elapsed);
                }
                flattened
            }
        };
        circuit.parameter_direction = parameter_direction;
        if let Some(capture) = &mut circuit.parameter_direction
            && self.has_fixed_config()
        {
            // These two shunts come from the fixed configuration. GSHUNT
            // still comes directly from the deck, even under this policy.
            capture.rshunt = None;
            capture.cshunt = None;
        }
        *instance_cards = flattened.external_instance_origins;
        let instance_bodies =
            crate::netlist::InstanceBodies::expanded(netlist, flattened.instance_choices);
        let mut flat_elements = flattened.elements;
        let mut scoped_models = flattened.scoped_models;
        // Where a PSpice U-device's pin meets an analog node, PSpice puts an
        // interface; so does RSpice, before any element is built.
        pspice_interfaces::generate(
            netlist,
            &circuit.xspice_registry,
            &mut flat_elements,
            &mut scoped_models,
            reference,
            FlattenerConfig {
                max_depth: self.config.resource_limits.max_hierarchy_depth,
                max_elements: self.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            abort,
        )?
        .report();
        template_cards.join(
            &mut flat_elements,
            &mut scoped_models,
            &self.config.resource_limits,
        )?;
        abort.observe_phase(crate::abort_signal::EnginePhase::Preparing {
            devices: flat_elements.len(),
        });
        circuit.integral_nodes = crate::netlist::integral_nodes(&flat_elements);
        if self.integrals_in_expressions {
            if let Some(integral) = circuit.integral_nodes.iter().find(|idt| idt.resets) {
                return Err(resetting_integral_refusal(&integral.owner));
            }
            crate::netlist::integrals_to_expressions(&mut flat_elements, &circuit.integral_nodes);
            circuit.integrals_in_expressions = true;
        }
        let requires_statistical_materialization =
            !netlist.spectre_statistics.variations.is_empty();
        let tolerance_trial = netlist.drawn_tolerance_trial().filter(|_| {
            netlist
                .models
                .iter()
                .chain(&scoped_models)
                .any(|model| !model.tolerances.is_empty())
        });
        let mut effective_model_netlist;
        let netlist = if scoped_models.is_empty()
            && !requires_statistical_materialization
            && tolerance_trial.is_none()
        {
            netlist
        } else {
            effective_model_netlist = netlist.clone();
            effective_model_netlist.models.extend(scoped_models);
            if requires_statistical_materialization {
                materialize_spectre_statistics_after_flattening(
                    &mut effective_model_netlist,
                    &mut flat_elements,
                    &statistical_process,
                    statistical_coordinate.as_ref(),
                    statistical_temperature,
                    abort,
                )?;
            }
            if let Some(trial) = &tolerance_trial {
                model_tolerances::draw_model_tolerances(
                    &mut effective_model_netlist,
                    &mut flat_elements,
                    trial,
                    abort,
                )?;
            }
            &effective_model_netlist
        };
        let has_passive_helpers = bind_passive_copy_counts(&mut flat_elements, abort)?;
        let resolution = ModelResolution::new(netlist, abort);
        let netlist = &resolution;
        // An A-card whose code model has a native equivalent becomes those
        // native elements now, before any element is classified or built.
        let translations = code_model_translation::translate_code_models(
            netlist,
            &circuit.xspice_registry,
            &mut flat_elements,
            code_model_translation::TranslationSettings {
                temperature: self.config.temperature,
                spice_dialect: self.config.spice_dialect,
                ramp_active: self.config.ramptime.is_finite() && self.config.ramptime > 0.0,
                newton: code_model_translation::NewtonTolerance {
                    reltol: self.voltage_reltol(),
                    vntol: self.voltage_abstol(),
                },
                resource_limits: self.config.resource_limits,
            },
        )?;
        circuit.translated_transfers = translations.transfers;
        let translated_lines = translations.lines;
        let translated_switches = translations.switches;
        let mut translated_networks = translations.networks;
        let mut translated_expressions = translations.expressions;
        circuit.translated_ground_referents = translations.connecting_ground;
        circuit.noiseless_code_models = translations.noiseless;
        geometry_scale::scale_instance_geometry(
            &mut flat_elements,
            netlist,
            self.config.spice_dialect,
        );
        if self.config.spice_dialect == SpiceDialect::Ngspice {
            warn_non_increasing_pwl_times(&flat_elements);
        }
        if let Some(tstop) = transient_stop_time {
            super::transient::noise::expand_transient_noise(
                &mut flat_elements,
                netlist
                    .options
                    .transient_noise
                    .and_then(|noise| noise.seed)
                    .or(netlist.options.seed),
                tstop,
                abort,
            )?;
        }
        let (rf_ports, rf_port_origin) = crate::analysis::s_param::materialize_rf_ports(
            netlist,
            &mut flat_elements,
            default_ports,
            self.config.resource_limits.max_flattened_elements,
            abort,
        )
        .map_err(SimulationError::from)?;
        // Every net the flattened deck authors, for the one check that a
        // runtime Verilog-A instance's own unknowns are not about to take a
        // name the deck already uses. Built at most once per build, and only
        // when an instance actually reaches the runtime route.
        #[cfg(feature = "veriloga")]
        let authored_net_names: std::cell::OnceCell<std::collections::HashSet<String>> =
            std::cell::OnceCell::new();
        let mut known_device_names = terminal_probes::KnownDeviceNames::default();
        if netlist.options.topology_supernode.unwrap_or(false) {
            // The reduction removes devices a behavioral source may still name.
            known_device_names.of(&flat_elements);
            if let Some(capture) = &mut circuit.parameter_direction {
                capture.has_uncaptured_dependencies = true;
            }
            let reduction = reduce_supernode_topology(
                flat_elements,
                netlist
                    .options
                    .device_zero_resistance_tol
                    .unwrap_or(XYCE_DEFAULT_ZERO_RESISTANCE_TOL),
            );
            flat_elements = reduction.elements;
        }
        // A deck that names no node 0 takes its reference here, before any
        // node exists, so every device is built against the final numbering.
        // The first build only notes the candidate; the census at its end
        // decides whether the deck takes it.
        let candidate_reference = match reference {
            Some(reference) => {
                circuit.reference_ground_at(reference);
                None
            }
            // The build that wrote the cards found the deck's own.
            None if !template_cards.is_empty() => None,
            None => ground_reference::automatic(&flat_elements, translations.name_ground)
                .map(str::to_owned),
        };
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        if candidate_reference.is_some() {
            circuit.ground_census = crate::circuit::GroundCensus::Open;
        }
        let probe_connections = terminal_probes::materialize(
            netlist,
            &mut flat_elements,
            &mut known_device_names,
            self.config.resource_limits.max_flattened_elements,
            abort,
        )?;
        for (private, external) in probe_connections {
            let private = circuit.get_or_create_node(&private);
            let external = circuit.get_or_create_node(&external);
            circuit.terminal_probe_nodes.insert(private, external);
        }
        circuit.terminal_probe_source_names.extend(
            netlist
                .ast_overlay()
                .terminal_current_probes
                .iter()
                .map(|probe| probe.source_name.to_ascii_uppercase()),
        );
        // Discover solution-dependent reads once, before inserting lead meters.
        let xyce = self.config.spice_dialect == SpiceDialect::Xyce;
        let current_reads = if !xyce || has_passive_helpers {
            resistor_currents::current_reads(
                &mut flat_elements,
                netlist.ast_overlay().input_profile,
            )
        } else {
            HashSet::new()
        };
        let mut lead_meters = if xyce {
            Vec::new()
        } else {
            lead_current_meters::materialize(
                &mut flat_elements,
                &mut known_device_names,
                self.config.resource_limits.max_flattened_elements,
                &current_reads,
            )?
        };
        let mut metered_resistors = HashSet::new();
        lead_meters.extend(lead_current_meters::meter_loads_and_passives(
            &mut flat_elements,
            &mut known_device_names,
            self.config.resource_limits.max_flattened_elements,
            has_passive_helpers.then_some(&current_reads),
            self.config.spice_dialect == SpiceDialect::BestAvailable,
            match request {
                Some(BranchRequest::TerminalCurrent(name)) => Some(name),
                _ => None,
            },
        )?);
        for meter in &lead_meters {
            // A numerical floor or global shunt here would add an extra
            // load to the original node and leak current through the meter.
            let private = circuit.get_or_create_node(&meter.private);
            let external = circuit.get_or_create_node(&meter.external);
            circuit.terminal_probe_nodes.insert(private, external);
            if meter.shunted_resistor {
                metered_resistors.insert(meter.device.to_ascii_uppercase());
            }
        }
        validate_xyce_memristor_generated_namespaces(
            netlist,
            &flat_elements,
            self.config.temperature,
        )?;

        // Xyce encodes a nonlinear magnetic core on a K-card rather than on
        // the winding's L-card (`Kname L1 1 CoreModel`).  Pre-index those
        // relationships before construction so the winding is dispatched to
        // the native hysteretic runtime regardless of source order.
        #[derive(Clone, Debug)]
        struct XyceCoreGroupPlan {
            core_name: String,
            model: String,
            coefficient: f64,
            windings: Vec<String>,
            winding_temperature_factor: f64,
        }

        #[derive(Clone, Debug)]
        struct XyceCoreWindingPlan {
            group_index: usize,
            core_name: String,
            model: String,
        }

        let mut xyce_core_groups: Vec<XyceCoreGroupPlan> = Vec::new();
        let mut xyce_core_by_winding: HashMap<String, XyceCoreWindingPlan> = HashMap::new();
        for element in &flat_elements {
            let ElementKind::Coupling {
                inductors,
                coefficient,
                model,
                ..
            } = &element.kind
            else {
                continue;
            };
            // Stepped and programmatically supplied netlists also reach this
            // boundary; constructors must not silently clamp their values.
            let minimum = if model.is_some() { 0.0 } else { -1.0 };
            if !coefficient.is_finite() || !(minimum..=1.0).contains(coefficient) {
                return Err(SimulationError::Circuit(format!(
                    "Invalid coupling coefficient {}={} (expected a finite value in [{minimum}, 1])",
                    element.name, coefficient
                )));
            }
            let Some(model) = model else {
                continue;
            };
            if inductors.is_empty() {
                return Err(SimulationError::Circuit(format!(
                    "Nonlinear magnetic coupling '{}' with model '{}' has no windings",
                    element.name, model
                )));
            }
            let Some(model_def) = netlist
                .exact_model(model)
                .filter(|definition| definition.model_type.eq_ignore_ascii_case("CORE"))
            else {
                return Err(SimulationError::Circuit(format!(
                    "Nonlinear magnetic coupling '{}' references '{}' which is not a CORE model",
                    element.name, model
                )));
            };
            let winding_temperature_factor =
                resolve_xyce_core_temperature_factor(netlist, model_def, self.config.temperature)?;
            let group_index = xyce_core_groups.len();
            xyce_core_groups.push(XyceCoreGroupPlan {
                core_name: element.name.clone(),
                model: model.clone(),
                coefficient: *coefficient,
                windings: inductors.clone(),
                winding_temperature_factor,
            });
            for winding in inductors {
                let winding_key = winding.to_ascii_uppercase();
                if xyce_core_by_winding
                    .insert(
                        winding_key,
                        XyceCoreWindingPlan {
                            group_index,
                            core_name: element.name.clone(),
                            model: model.clone(),
                        },
                    )
                    .is_some()
                {
                    return Err(SimulationError::Circuit(format!(
                        "Winding '{}' is referenced by more than one nonlinear magnetic coupling",
                        winding
                    )));
                }
            }
        }

        log::debug!("Building circuit with {} elements", flat_elements.len());
        if log::log_enabled!(log::Level::Trace) {
            for element in &flat_elements {
                log::trace!(
                    "Element {} nodes={:?} kind={:?}",
                    element.name,
                    element.nodes,
                    element.kind
                );
            }
        }

        // One shared Arc per model: instances share the (megabyte-scale)
        // program and a single JIT compilation
        #[cfg(feature = "veriloga")]
        let mut veriloga_models = HashMap::new();

        // One shared BSIM3v3.3 card + temperature block per .model name,
        // with the (W, L) size knots memoized across instances.
        let mut bsim3v3_models: HashMap<Bsim3v3SharedModelKey, Bsim3v3SharedModel> = HashMap::new();

        // Likewise for BSIM4 v4.8, keyed on (W, L, NF) size knots.
        let mut bsim4v8_models: HashMap<(String, u64), Bsim4v8SharedModel> = HashMap::new();

        // PEM tables are immutable and may be megabytes large. Resolve and
        // parse them once per effective model, then cheaply clone their Arc
        // storage while applying each instance's independent XO value.
        let mut xyce_pem_models: HashMap<String, crate::device::XycePemMemristor> = HashMap::new();

        // Device connection rules come from the compiled active source closure;
        // a standalone connect library contributes its discovered specification.
        #[cfg(feature = "veriloga")]
        let mut design_connect_rules = connect_modules::DesignConnectRules::for_netlist(
            netlist,
            crate::xspice::verilog::compiler_delay_select(self.config.hdl.delay_select),
        )?;
        #[cfg(not(feature = "veriloga"))]
        if netlist.options.connect_rules.is_some()
            || netlist.options.connect_rules_source.is_some()
            || !netlist.connect_rules.is_empty()
        {
            return Err(SimulationError::Netlist(
                "Selecting Verilog-AMS connectrules requires the veriloga feature".to_owned(),
            ));
        }
        #[cfg(feature = "veriloga")]
        let mut instance_specializations = veriloga_instances::InstanceSpecializations::default();

        // No HDL units means no masters to bind or SPICE leaves to expand.
        // A standalone connectrules selection still needs validation, and a
        // library map must be read even if the deck names no files.
        #[cfg(feature = "veriloga")]
        if !Self::has_hdl_units(netlist, &self.config) {
            design_connect_rules.finish_registration()?;
            design_connect_rules.configuration()?;
        } else {
            let library_map = self.hdl_library_map_path(netlist);
            // A design may instantiate the deck's own cells as leaves.
            let deck_hdl = veriloga_cache::DeckHdl {
                discipline_resolution: netlist.options.discipline_resolution,
                limexp: netlist.options.external_limexp(),
                accept_sealed_limexp: netlist.options.limexp.is_none(),
                string_overrides: hdl_spice_leaves::hdl_string_overrides(deck_netlist),
                wreal_resolution: veriloga_sources::wreal_resolution(
                    netlist.options.wreal_resolution,
                ),
                external_cells: Some(std::sync::Arc::new(hdl_spice_leaves::hdl_external_cells(
                    deck_netlist,
                ))),
                delay_select: crate::xspice::verilog::compiler_delay_select(
                    self.config.hdl.delay_select,
                ),
                include_paths: netlist.ast_overlay().veriloga_include_paths.clone(),
                ..Default::default()
            };
            let resolved = veriloga_sources::resolve_includes(
                netlist,
                &flat_elements,
                library_map.as_deref(),
                &mut design_connect_rules,
                &deck_hdl,
                self.config.resource_limits,
                abort,
            )?;
            design_connect_rules.finish_registration()?;
            for (include, entry) in resolved.sources.iter().zip(resolved.models) {
                let Some(entry) = entry else {
                    continue; // Standalone connection library, already registered.
                };
                self.record_compiler_diagnostics(&entry.diagnostics);
                let library = include.is_library_module();
                if !library {
                    refuse_device_of_a_module(netlist, &flattened.part_cards, include, &entry)?;
                    bind_veriloga_model(
                        &mut veriloga_models,
                        entry.model.name.as_str(),
                        VerilogABindingPriority::ModuleName,
                        &entry,
                    )?;
                }

                if let Some(alias) = include.model_name.as_deref() {
                    bind_veriloga_model(
                        &mut veriloga_models,
                        alias,
                        VerilogABindingPriority::ExplicitAlias,
                        &entry,
                    )?;
                }

                if !library
                    && let Some(stem) = include.file_path.file_stem().and_then(|s| s.to_str())
                {
                    bind_veriloga_model(
                        &mut veriloga_models,
                        stem,
                        VerilogABindingPriority::FileStem,
                        &entry,
                    )?;
                }

                log::info!(
                    "Loaded Verilog-A model '{}' from {}",
                    entry.model.name,
                    include.file_path.display()
                );
            }
            veriloga_instances::bind_instance_masters(
                &mut flat_elements,
                &veriloga_models,
                veriloga_instances::ParamsetContext {
                    netlist,
                    bodies: &instance_bodies,
                    specializations: &mut instance_specializations,
                    temperature: self.config.temperature,
                    delay_select: deck_hdl.delay_select,
                    simulation_parameters: circuit.generated_simulation_parameters,
                    abort,
                },
            )?;
            // A design that instantiates SPICE cells has them built as cards
            // of the deck: the deck is built once more with them in it.
            if !leaves_built
                && let Some(deck) =
                    hdl_spice_leaves::deck_with_leaves(deck_netlist, &flat_elements, |master| {
                        veriloga_models
                            .get(&normalize_model_key(master))
                            .and_then(|binding| binding.model.as_ref())
                            .and_then(|entry| entry.canonical_ir.as_ref())
                            .map(|artifact| std::sync::Arc::clone(artifact.shared()))
                    })?
            {
                return self.elaborate_circuit(
                    &deck,
                    default_ports,
                    transient_stop_time,
                    settled,
                    true,
                    None,
                    request,
                    abort,
                );
            }
        }

        // A Verilog-A instance's port positions and names are its module's, so
        // its terminal meters go in once the sources are resolved; and before
        // the topology walk, the boundary supplies and the devices are built,
        // all of which must see the meter's private node as the terminal. A
        // SPICE card the generated route will build is metered on the
        // terminals that routing gives it.
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let ports_of = |element: &crate::netlist::Element| {
            let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                return veriloga_terminal_meters::card_routed_ports(netlist, element, &self.config);
            };
            #[cfg(feature = "veriloga")]
            if let Some(binding) = veriloga_models.get(&normalize_model_key(subckt_name)) {
                return binding
                    .model
                    .as_ref()
                    .map(|entry| veriloga_terminal_meters::runtime_instance_ports(element, entry));
            }
            veriloga_terminal_meters::generated_instance_ports(element, subckt_name)
        };
        // What a module reads of other instances with `$simprobe` is looked
        // up here for the same reasons, and first, so a terminal one reads is
        // metered with those the deck reads.
        #[cfg(feature = "veriloga")]
        let mut planned_probes = {
            let mut prepare = |element: &crate::netlist::Element| {
                let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                    return Ok(None);
                };
                let Some(entry) = veriloga_models
                    .get(&normalize_model_key(subckt_name))
                    .and_then(|binding| binding.model.as_ref())
                else {
                    return Ok(None);
                };
                veriloga_instances::prepare(
                    netlist,
                    element,
                    entry,
                    &mut instance_specializations,
                    self.config.temperature,
                    crate::xspice::verilog::compiler_delay_select(self.config.hdl.delay_select),
                    abort,
                )
                .map(Some)
            };
            let asking: HashSet<&str> = veriloga_models
                .iter()
                .filter(|(_, binding)| binding.model.as_ref().is_some_and(simprobes::may_call))
                .map(|(name, _)| name.as_str())
                .collect();
            let mut callers = Vec::new();
            if !asking.is_empty() {
                for element in &flat_elements {
                    if let ElementKind::Subcircuit { subckt_name, .. } = &element.kind
                        && asking.contains(normalize_model_key(subckt_name).as_str())
                        && let Some(prepared) = prepare(element)?
                        && simprobes::calls(&prepared.model)
                    {
                        callers.push(simprobes::Caller {
                            instance: element.name.clone(),
                            model: std::sync::Arc::clone(&prepared.model),
                        });
                    }
                }
            }
            if callers.is_empty() {
                simprobes::Planned::default()
            } else {
                simprobes::plan(
                    &callers,
                    &mut flat_elements,
                    &lead_meters,
                    &mut known_device_names,
                    self.config.resource_limits.max_flattened_elements,
                    &ports_of,
                    &mut |element| {
                        Ok(prepare(element)?
                            .and_then(|prepared| prepared.canonical_ir)
                            .map(|artifact| artifact.hir.placed_variables.clone()))
                    },
                    abort,
                )?
            }
        };
        #[cfg(feature = "veriloga")]
        for meter in std::mem::take(&mut planned_probes.meters) {
            let private = circuit.get_or_create_node(&meter.private);
            let external = circuit.get_or_create_node(&meter.external);
            circuit.terminal_probe_nodes.insert(private, external);
            lead_meters.push(meter);
        }
        #[cfg(feature = "veriloga")]
        let probed_terminals = planned_probes.terminals.as_slice();
        #[cfg(all(not(feature = "veriloga"), feature = "veriloga-builtins-base"))]
        let probed_terminals: &[(String, String)] = &[];
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        let veriloga_terminal_meters = veriloga_terminal_meters::materialize(
            netlist,
            &mut flat_elements,
            &mut known_device_names,
            self.config.resource_limits.max_flattened_elements,
            ports_of,
            probed_terminals,
            abort,
        )?;

        // A compiled module's instance ties the nodes its DC equations tie,
        // so the walk can prove a node only its capacitor or its controlled
        // current reaches has no DC path.
        #[cfg(feature = "veriloga")]
        let module_conduction = |element: &crate::netlist::Element| {
            let ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
                return None;
            };
            let binding = veriloga_models.get(&normalize_model_key(subckt_name))?;
            module_conduction::cached_module_dc_conduction(binding.model.as_ref()?, element)
        };
        #[cfg(not(feature = "veriloga"))]
        let module_conduction = |_: &crate::netlist::Element| None;
        let (floating_nodes, unreported_nodes) = collect_floating_nodes(
            self,
            &flat_elements,
            circuit.has_global_shunt(),
            capacitor_ic_dc_mode(self.config.spice_dialect),
            self.config.spice_dialect == SpiceDialect::Xyce,
            reference,
            &module_conduction,
            &model_policy::CodeModelNodes::classify(
                netlist,
                &circuit.xspice_registry,
                &flat_elements,
            ),
        );
        if !floating_nodes.analysis_complete {
            log::debug!(
                "Static DC topology is partial; post-solve diagnostics will require component-local matrix rank proof"
            );
        }
        circuit.ic_solve_unset_components = model_policy::ic_solve_unset_components(
            &flat_elements,
            &floating_nodes,
            circuit.has_global_shunt(),
            capacitor_ic_dc_mode(self.config.spice_dialect),
            !matches!(
                self.config.spice_dialect,
                SpiceDialect::Xyce | SpiceDialect::Ngspice
            ),
            reference,
            &module_conduction,
        );
        let mut dc_components = isolated_parts::DcComponents {
            components: floating_nodes.floating_components,
            is_certain: floating_nodes.floating_component_is_certain,
            has_module_terminal: floating_nodes.floating_component_has_module_terminal,
            unreported: unreported_nodes,
        };
        circuit.no_dc_path_nodes = floating_nodes.no_dc_path_nodes;
        let own_reference = reference;
        #[cfg_attr(not(feature = "veriloga"), allow(unused_mut))]
        let mut instance_modules = isolated_parts::InstanceModules::new();

        // One answer per boundary net for the whole build, consulted by the
        // mixed instances the element loop creates below and by the XSPICE
        // auto-bridge planner after it. Built from the same flattened elements
        // the DC topology walk above reads.
        let deck_elements = template_cards.deck_elements(&flat_elements);
        let boundary_supplies = boundary_supply::BoundarySupplies::new(
            netlist,
            &deck_elements,
            reference,
            &flattened.functional_drive_hints,
        );

        note_library_models(netlist, &flat_elements, &flattened.part_cards);

        // LTspice and QSPICE quiet every device built from a model card
        // flagged `noiseless`, and QSPICE a device whose own card is.
        let flagged = |params: &[(String, Value)]| {
            params
                .iter()
                .any(|(name, value)| name.eq_ignore_ascii_case("NOISELESS") && *value != 0.0)
        };
        for element in &flat_elements {
            // An M line may name a bin family. Use the selected model below
            // rather than resolving its geometry and expressions twice.
            if matches!(element.kind, ElementKind::Mosfet { .. }) {
                continue;
            }
            part.clone_from(&element.name);
            let model =
                element_model_name(&element.kind).and_then(|model| netlist.exact_model(model));
            let noiseless = match &element.kind {
                ElementKind::Resistor {
                    instance_params, ..
                }
                | ElementKind::Capacitor {
                    instance_params, ..
                }
                | ElementKind::Inductor {
                    instance_params, ..
                } => {
                    passive_is_noiseless(netlist, model, instance_params, self.config.temperature)?
                }
                ElementKind::Diode {
                    instance_params, ..
                }
                | ElementKind::Bjt {
                    instance_params, ..
                }
                | ElementKind::Jfet {
                    instance_params, ..
                }
                | ElementKind::Mesfet {
                    instance_params, ..
                } => flagged(instance_params) || model.is_some_and(|model| flagged(&model.params)),
                _ => model.is_some_and(|model| flagged(&model.params)),
            };
            if noiseless {
                circuit
                    .noiseless_devices
                    .insert(element.name.to_ascii_uppercase());
            }
        }

        part.clear();

        // Helpers may precede their owner. Inherit only after every owner
        // has resolved its model and instance settings, without drawing
        // parameters a second time for its series or shunt resistor.
        if has_passive_helpers && !circuit.noiseless_devices.is_empty() {
            for element in &flat_elements {
                if let crate::netlist::ElementProvenance::GeneratedPassiveHelper { owner, .. } =
                    &element.provenance
                    && matches!(element.kind, ElementKind::Resistor { .. })
                    && circuit.device_is_noiseless(owner)
                {
                    circuit
                        .noiseless_devices
                        .insert(element.name.to_ascii_uppercase());
                }
            }
        }

        let mut resistors_read_as_currents = if xyce { HashSet::new() } else { current_reads };

        // Keep the intrinsic resistor branch as I(R.__INTERNAL), even
        // when no expression reads the public current. Adding a reader
        // therefore cannot change the equivalent circuit.
        resistors_read_as_currents.extend(metered_resistors);
        #[cfg(feature = "veriloga")]
        resistors_read_as_currents.extend(std::mem::take(&mut planned_probes.resistors));

        // State machines read nodes any element may create, so they are built
        // once every other element is.
        let mut machines = Vec::new();
        // A diode's series resistance is a resistor of its own, so a column
        // sized for the authored resistors alone is copied again halfway.
        let (resistor_count, diode_count) =
            flat_elements
                .iter()
                .fold((0, 0), |(resistors, diodes), element| match element.kind {
                    ElementKind::Resistor { .. } => (resistors + 1, diodes),
                    ElementKind::Diode { .. } => (resistors, diodes + 1),
                    _ => (resistors, diodes),
                });
        circuit.resistors.reserve(resistor_count + diode_count);
        circuit.diodes.devices.reserve(diode_count);
        let mut diode_model_setups: HashMap<*const crate::netlist::ModelDef, DiodeModelSetup> =
            HashMap::new();
        for (element_index, element) in flat_elements.iter().enumerate() {
            if element_index.is_multiple_of(64) {
                check_build_abort(abort)?;
                check_circuit_resource_limits(self, &circuit)?;
            }
            // A parameter the element's model replaces while it is bound is
            // reported against this element and its card.
            // A translated code model's elements report against its A-card.
            let binding_name = match &element.provenance {
                crate::netlist::ElementProvenance::TranslatedCodeModel { owner, .. } => {
                    circuit.note_translated_code_model_element(&element.name);
                    owner
                }
                _ => &element.name,
            };
            part.clone_from(binding_name);
            let _binding = crate::notice::binding(binding_name, element_model_name(&element.kind));
            // A statistical function its value draws as it is built is the
            // element's own.
            let _draws = crate::statistical_draws::label_kept(
                crate::statistical_draws::DrawOwner::Instance(element.name.clone()),
                "value",
                crate::statistical_draws::DrawKind::Mismatch,
            );
            if let crate::netlist::ElementProvenance::GeneratedVariableDelay {
                owner,
                input,
                delay,
                maximum,
                ..
            } = &element.provenance
            {
                variable_delay::build(
                    &mut circuit,
                    element,
                    owner,
                    (input, delay, maximum.as_deref()),
                    self.config.temperature,
                )?;
                continue;
            }
            if let crate::netlist::ElementProvenance::GeneratedFrequencyResponseOutput {
                input,
                fitted,
                ..
            } = &element.provenance
            {
                frequency_output::build(
                    &mut circuit,
                    element,
                    (input, fitted),
                    self.config.temperature,
                )?;
                continue;
            }
            match &element.kind {
                ElementKind::SpecialFunction {
                    function,
                    instance_params,
                    deferred_params,
                } => special_function::build(
                    &mut circuit,
                    element,
                    *function,
                    instance_params,
                    deferred_params,
                    self.config.temperature,
                )?,
                ElementKind::StateMachine(definition) => {
                    machines.push((element, definition.as_ref()))
                }
                ElementKind::ElectronicLoad {
                    mode,
                    instance_params,
                    ..
                } => electronic_load::build(
                    &mut circuit,
                    element,
                    *mode,
                    instance_params,
                    self.config.temperature,
                )?,
                ElementKind::Resistor {
                    value,
                    value_expr,
                    model,
                    instance_params,
                    deferred_params,
                } => {
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    let _ = deferred_params;

                    let authored_value_expr = value_expr.as_deref();
                    let scalar_primary = authored_value_expr.is_some()
                        && !value.is_finite()
                        && model.is_none()
                        && crate::netlist::PassiveScaleDirections::supports(instance_params)
                        && deferred_params.is_empty()
                        && !netlist.params.has_retained_parameter_expressions();
                    let prepared_value_expr = match value_expr.as_deref() {
                        None => None,
                        Some(expression) => match prepare_behavioral_expression(
                            expression,
                            &base_eval_context(netlist),
                        ) {
                            Ok(prepared) => Some(prepared),
                            // A statistical draw such as `agauss(10k,0.5k,1)` has
                            // no behavioral form; the parameter evaluator below
                            // draws it once, as ngspice's numparam does.
                            Err(_) if scalar_primary => None,
                            Err(error) => {
                                return Err(SimulationError::Circuit(format!(
                                    "Resistor '{}' value expression could not be prepared: {}",
                                    element.name, error
                                )));
                            }
                        },
                    };
                    let value_expr = prepared_value_expr.as_deref();

                    #[cfg(feature = "veriloga-builtins-base")]
                    if let Some(model_name) = model.as_deref()
                        && try_route_generated_resistor_model(
                            &mut circuit,
                            netlist,
                            element,
                            model_name,
                            GeneratedRoutingContext {
                                instance_params,
                                deferred_params,
                                spice_dialect: self.config.spice_dialect,
                                temperature: self.config.temperature,
                                voltage_limiting: self.config.device_voltage_limiting,
                            },
                        )?
                    {
                        continue;
                    }
                    warn_unknown_passive_params(
                        &element.name,
                        instance_params,
                        RESISTOR_INSTANCE_PARAMS,
                    );

                    if let Some(expression) = value_expr
                        && expression_references_circuit_state(expression)
                    {
                        let drawn =
                            drawn_value_expression(netlist, &element.name, expression, abort)?;
                        let expression = drawn.as_deref().unwrap_or(expression);
                        add_behavioral_resistor(
                            &mut circuit,
                            netlist,
                            element,
                            expression,
                            BehavioralResistorModel {
                                model_name: model.as_deref(),
                                instance_params,
                                temperature_kelvin: self.config.temperature,
                            },
                            BehavioralResistorPolicy {
                                expression_gmin: self
                                    .config
                                    .convergence_config
                                    .junction_gmin_target,
                                resource_limits: self.config.resource_limits,
                                spice_dialect: self.config.spice_dialect,
                            },
                        )?;
                        continue;
                    }

                    // Scalar parameter expressions use the parameter evaluator, which
                    // preserves complex bindings and function argument evaluation. The
                    // behavioral expansion above only classifies circuit-state values.
                    let mut direction = None;
                    let primary_value = if scalar_primary {
                        let context =
                            instance_parameter_eval_context(netlist, self.config.temperature);
                        let (value, tangent) = context
                            .evaluate_parameter_binding(
                                authored_value_expr.expect("scalar expression"),
                            )
                            .map_err(|error| {
                                SimulationError::Circuit(part_without_a_value(
                                    &element.name,
                                    &error,
                                ))
                            })?;
                        // Explicit option bindings have not yet retained their directions.
                        if circuit.parameter_direction.is_some()
                            && netlist.options.temp.is_none()
                            && netlist.options.tnom.is_none()
                            && netlist.options.gmin.is_none()
                        {
                            direction = tangent
                                .transpose()
                                .map_err(|error| {
                                    SimulationError::Circuit(format!(
                                        "Resistor '{}' parameter derivative could not be resolved: {error}",
                                        element.name
                                    ))
                                })?
                                .map(|direction| direction.re);
                        }
                        if value.re.is_nan() || value.re == f64::NEG_INFINITY {
                            return Err(SimulationError::Circuit(format!(
                                "Resistor '{}' has invalid resistance {}",
                                element.name, value.re
                            )));
                        }
                        value.re
                    } else {
                        *value
                    };
                    let evaluation = ResistorEvaluation::new(
                        netlist,
                        &element.name,
                        ResistorResolutionContext {
                            model_name: model.as_deref(),
                            instance_params,
                            temperature_kelvin: self.config.temperature,
                            spice_dialect: self.config.spice_dialect,
                        },
                    )?;
                    let resolved = evaluation.effective_parameters(primary_value, value_expr)?;
                    if resolved.resistance.is_finite()
                        && resolved.resistance > 0.0
                        && let (Some(capture), Some(direction)) =
                            (&mut circuit.parameter_direction, direction)
                    {
                        use crate::netlist::ElementParameterDirection;
                        let field = if instance_params.is_empty() {
                            Some(ElementParameterDirection::Passive {
                                value: resolved.resistance,
                                direction,
                            })
                        } else if let Some(ElementParameterDirection::PendingResistance(scales)) =
                            capture.elements.get(&element.name)
                        {
                            scales.apply(instance_params, false, primary_value, direction)
                        } else {
                            None
                        };
                        if let Some(field) = field {
                            capture.elements.insert(element.name.clone(), field);
                        }
                    }
                    let resistance = resolved.resistance;
                    let thermal_state = evaluation.thermal_state()?;
                    let small_signal_resistance = evaluation.small_signal_resistance(resistance)?;
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let zero_resistance_tol = netlist
                        .options
                        .device_zero_resistance_tol
                        .unwrap_or(XYCE_DEFAULT_ZERO_RESISTANCE_TOL)
                        .max(0.0);
                    if thermal_state.is_none()
                        && resistance.is_finite()
                        && (resistance.abs() <= zero_resistance_tol
                            // AC can short an ordinary DC resistance. A
                            // branch keeps both values without taking the
                            // reciprocal of zero or a subnormal resistance.
                            || small_signal_resistance.abs() < f64::MIN_POSITIVE
                            || (!resistors_read_as_currents.is_empty()
                                && resistors_read_as_currents
                                    .contains(&element.name.to_ascii_uppercase())))
                    {
                        if !small_signal_resistance.is_finite() {
                            return Err(SimulationError::Circuit(format!(
                                "Resistor '{}' resolved to non-finite branch-form small-signal resistance {}",
                                element.name, small_signal_resistance
                            )));
                        }
                        let branch = circuit.allocate_branch_named(&element.name);
                        circuit.resistor_branches.add_with_reported(
                            element.name.clone(),
                            np,
                            nn,
                            branch,
                            ResistorValues {
                                resistance,
                                small_signal_resistance,
                                reported_resistance: resolved.reported_resistance,
                            },
                        );
                        let noise = evaluation.noise_policy()?;
                        if let Some(temperature) = noise.absolute_temperature {
                            circuit
                                .resistor_branches
                                .set_last_absolute_noise_temperature(temperature);
                        } else if noise.temperature_offset != 0. {
                            circuit
                                .resistor_branches
                                .set_last_noise_temperature_offset(noise.temperature_offset);
                        }
                        let enabled = noise.enabled && !circuit.device_is_noiseless(&element.name);
                        circuit.resistor_branches.set_last_noisy(enabled);
                        if let Some(flicker) = noise.flicker {
                            circuit.resistor_branches.set_last_flicker_noise(flicker);
                        }
                        continue;
                    }
                    circuit.resistors.add_with_small_signal_and_reported(
                        element.name.clone(),
                        np,
                        nn,
                        ResistorValues {
                            resistance,
                            small_signal_resistance,
                            reported_resistance: resolved.reported_resistance,
                        },
                    );
                    if self.config.spice_dialect == SpiceDialect::Xyce {
                        circuit.record_xyce_topology_device(
                            crate::circuit::xyce_load::XyceDeviceRef::Resistor(
                                circuit.resistors.len() - 1,
                            ),
                        );
                    }
                    if let Some(thermal_state) = thermal_state {
                        circuit.resistors.set_last_thermal(thermal_state);
                    }
                    let noise = evaluation.noise_policy()?;
                    if let Some(temperature) = noise.absolute_temperature {
                        circuit.set_last_resistor_absolute_noise_temperature(temperature);
                    } else if noise.temperature_offset != 0. {
                        circuit
                            .set_last_resistor_noise_temperature_offset(noise.temperature_offset);
                    }
                    let enabled = noise.enabled && !circuit.device_is_noiseless(&element.name);
                    circuit.resistors.set_last_noisy(enabled);
                    if let Some(flicker) = noise.flicker {
                        circuit.resistors.set_last_flicker_noise(flicker);
                    }
                }
                ElementKind::Capacitor {
                    value,
                    value_expr,
                    initial_voltage,
                    model,
                    instance_params,
                    ..
                } => {
                    warn_unknown_passive_params(
                        &element.name,
                        instance_params,
                        CAPACITOR_INSTANCE_PARAMS,
                    );
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    if element.holds_initial_condition() && initial_voltage.is_some() {
                        let index = circuit.capacitors.len();
                        circuit.capacitors.held_states.push(index);
                    }

                    // Xyce permits an explicit capacitor value to be a
                    // solution-dependent expression (for example
                    // `C={20u*(1+V(ctrl))}`).  Keep the expression in the
                    // circuit and use the ordinary capacitor resolver with a
                    // unit base value to obtain only the static instance/model
                    // scale (temperature, aging, SCALE, and multiplicity).
                    // The transient companion evaluates the expression and
                    // applies this scale at each Newton point.
                    if let Some(expression) = value_expr.as_deref() {
                        let drawn =
                            drawn_value_expression(netlist, &element.name, expression, abort)?;
                        let expression = drawn.as_deref().unwrap_or(expression);
                        refuse_constant_without_a_value(
                            netlist,
                            &element.name,
                            expression,
                            self.config.temperature,
                        )?;
                        let scale = resolve_capacitor_instance_value(
                            netlist,
                            &element.name,
                            1.0,
                            model.as_deref(),
                            instance_params,
                            self.config.temperature,
                            self.config.spice_dialect,
                        )?;
                        let mut evaluator =
                            crate::device::SolutionDependentCapacitor::new_with_source_path_and_limits(
                                element.name.clone(),
                                expression,
                                netlist.source_path.as_deref(),
                                self.config.resource_limits,
                            )
                            .map_err(SimulationError::Circuit)?;
                        evaluator.set_temperature(crate::constants::kelvin_to_celsius(
                            self.config.temperature,
                        ));
                        evaluator.set_gmin(self.config.convergence_config.junction_gmin_target);
                        evaluator.set_expression_dialect(netlist.params.expression_dialect());
                        if let Some(ic) = *initial_voltage {
                            let branch_ordinal =
                                holds_initial_condition_through_every_operating_point(
                                    element,
                                    self.config.spice_dialect,
                                )
                                .then(|| circuit.allocate_branch_named(&element.name));
                            circuit.capacitors.add_with_value_expression_and_ic(
                                element.name.clone(),
                                np,
                                nn,
                                SolutionDependentCapacitorSpec {
                                    capacitance: scale,
                                    value_expression: evaluator,
                                    ic,
                                },
                                branch_ordinal,
                            );
                        } else {
                            circuit.capacitors.add_with_value_expression(
                                element.name.clone(),
                                np,
                                nn,
                                scale,
                                evaluator,
                            );
                        }
                        continue;
                    }

                    let capacitance = resolve_capacitor_instance_value(
                        netlist,
                        &element.name,
                        *value,
                        model.as_deref(),
                        instance_params,
                        self.config.temperature,
                        self.config.spice_dialect,
                    )?;
                    if let Some(ic) = *initial_voltage {
                        if holds_initial_condition_through_every_operating_point(
                            element,
                            self.config.spice_dialect,
                        ) {
                            let branch = circuit.allocate_branch_named(&element.name);
                            circuit.capacitors.add_with_ic_branch(
                                element.name.clone(),
                                np,
                                nn,
                                capacitance,
                                ic,
                                branch,
                            );
                            // A translated code model's state is no
                            // potential, as the Xyce memristor's is not.
                            if matches!(
                                element.provenance,
                                crate::netlist::ElementProvenance::TranslatedCodeModel {
                                    role: crate::netlist::CodeModelTranslationRole::HeldState,
                                    ..
                                }
                            ) {
                                circuit.non_electrical_state_nodes.insert(np);
                            }
                        } else {
                            circuit.capacitors.add_with_ic(
                                element.name.clone(),
                                np,
                                nn,
                                capacitance,
                                ic,
                            );
                        }
                    } else {
                        circuit
                            .capacitors
                            .add(element.name.clone(), np, nn, capacitance);
                    }
                }
                ElementKind::Inductor {
                    value,
                    value_expr,
                    initial_current,
                    model,
                    instance_params,
                    ..
                } => {
                    warn_unknown_passive_params(
                        &element.name,
                        instance_params,
                        INDUCTOR_INSTANCE_PARAMS,
                    );
                    if value.is_nan()
                        && let Some(expression) = value_expr.as_deref()
                    {
                        refuse_solution_dependent_inductance(
                            &netlist.params,
                            &element.name,
                            expression,
                        )?;
                        refuse_constant_without_a_value(
                            netlist,
                            &element.name,
                            expression,
                            self.config.temperature,
                        )?;
                    }
                    if let Some(core_plan) =
                        xyce_core_by_winding.get(&element.name.to_ascii_uppercase())
                    {
                        let group = &xyce_core_groups[core_plan.group_index];
                        let effective_turns = *value * group.winding_temperature_factor;
                        if group.windings.len() == 1 {
                            add_xyce_core_inductor_element(
                                &mut circuit,
                                netlist,
                                element,
                                effective_turns,
                                &core_plan.model,
                                format!("YMIN!{}", core_plan.core_name),
                                *initial_current,
                            )?;
                        } else {
                            add_xyce_core_winding_element(
                                &mut circuit,
                                netlist,
                                element,
                                effective_turns,
                                &core_plan.model,
                                *initial_current,
                            )?;
                        }
                        continue;
                    }

                    // Magnetic-core model cards (Jiles-Atherton) route to the
                    // hysteretic inductor; plain L/IND cards and modelless
                    // instances stay linear.
                    let core_model = model.as_deref().and_then(|model_name| {
                        netlist
                            .exact_model(model_name)
                            .filter(|def| is_magnetic_core_model_type(&def.model_type))
                            .map(|_| model_name)
                    });

                    if let Some(model_name) = core_model {
                        add_jiles_atherton_inductor_element(
                            &mut circuit,
                            netlist,
                            element,
                            *value,
                            model_name,
                            *initial_current,
                        )?;
                        continue;
                    }

                    let inductance = resolve_inductor_instance_value(
                        netlist,
                        &element.name,
                        *value,
                        model.as_deref(),
                        instance_params,
                        self.config.temperature,
                        self.config.spice_dialect,
                    )?;
                    if inductance == 0.0 {
                        log::warn!(
                            "Inductor '{}' has zero inductance: it is a short, a 0 V branch whose current I({}) is still computed",
                            element.name,
                            element.name
                        );
                    }
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let branch = circuit.allocate_branch_named(&element.name);
                    if let Some(ic) = *initial_current {
                        circuit.inductors.add_with_ic(
                            element.name.clone(),
                            np,
                            nn,
                            branch,
                            inductance,
                            ic,
                        );
                        if element.holds_initial_condition() {
                            let index = circuit.inductors.len() - 1;
                            circuit.inductors.hold_initial_condition(index);
                        }
                    } else {
                        circuit
                            .inductors
                            .add(element.name.clone(), np, nn, branch, inductance);
                    }
                }
                ElementKind::JilesAthertonInductor {
                    value,
                    model,
                    initial_current,
                } => {
                    add_jiles_atherton_inductor_element(
                        &mut circuit,
                        netlist,
                        element,
                        *value,
                        model,
                        *initial_current,
                    )?;
                }
                ElementKind::VoltageSource(spec) => {
                    let (excitation, pwl_waveform) =
                        self.independent_source_excitation(netlist, &element.name, spec)?;
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let branch = circuit.allocate_branch_named(&element.name);
                    log::debug!(
                        "VoltageSource {}: DC={}, AC_mag={}, AC_phase={}, spec={:?}",
                        element.name,
                        excitation.dc_value,
                        excitation.ac_magnitude,
                        excitation.ac_phase,
                        spec
                    );
                    circuit.voltage_sources.add_with_ac_spec_and_pwl_waveform(
                        element.name.clone(),
                        np,
                        nn,
                        branch,
                        excitation,
                        pwl_waveform,
                    );
                    if self.config.spice_dialect == SpiceDialect::Xyce {
                        circuit.record_xyce_topology_device(
                            crate::circuit::xyce_load::XyceDeviceRef::VoltageSource(
                                circuit.voltage_sources.len() - 1,
                            ),
                        );
                    }
                }
                ElementKind::CurrentSource(spec) => {
                    let (excitation, pwl_waveform) =
                        self.independent_source_excitation(netlist, &element.name, spec)?;
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let multiplier = element.current_source_multiplier();
                    if multiplier != 1.0 {
                        let index = circuit.current_sources.len();
                        circuit
                            .current_sources
                            .dc_multipliers
                            .insert(index, multiplier);
                    }
                    circuit.current_sources.add_with_ac_spec_and_pwl_waveform(
                        element.name.clone(),
                        np,
                        nn,
                        excitation,
                        pwl_waveform,
                    );
                    if self.config.spice_dialect == SpiceDialect::Xyce {
                        circuit.record_xyce_topology_device(
                            crate::circuit::xyce_load::XyceDeviceRef::CurrentSource(
                                circuit.current_sources.len() - 1,
                            ),
                        );
                    }
                }
                ElementKind::VoltageSourceDeferred(_)
                | ElementKind::CurrentSourceDeferred(_)
                | ElementKind::RfPortDeferred { .. }
                | ElementKind::DeferredTransfer { .. }
                | ElementKind::UrcLine(_) => {
                    return Err(SimulationError::Circuit(format!(
                        "'{}' still has unresolved parameter scope after flattening",
                        element.name
                    )));
                }
                ElementKind::Diode {
                    model,
                    instance_params,
                    deferred_params,
                } => {
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    let _ = deferred_params;

                    let selected_diode_model = netlist.exact_model(model);
                    model_safety::record(
                        &mut circuit,
                        &element.name,
                        model,
                        selected_diode_model,
                        selected_diode_model
                            .is_none()
                            .then(|| generic_model_card(model).filter(|card| is_diode_card(card)))
                            .flatten(),
                    );
                    #[cfg(feature = "veriloga-builtins-base")]
                    if try_route_generated_diode_model(
                        &mut circuit,
                        netlist,
                        element,
                        model,
                        GeneratedRoutingContext {
                            instance_params,
                            deferred_params,
                            spice_dialect: self.config.spice_dialect,
                            temperature: self.config.temperature,
                            voltage_limiting: self.config.device_voltage_limiting,
                        },
                    )? {
                        if !self.config.device_voltage_limiting {
                            return Err(voltage_limiting_cannot_be_disabled(
                                &element.name,
                                "generated diode",
                            ));
                        }
                        continue;
                    }

                    warn_unknown_instance_params(
                        &element.name,
                        instance_params,
                        DIODE_INSTANCE_PARAMS,
                    );
                    let resolved_model = resolve_native_model_card(
                        netlist,
                        selected_diode_model,
                        instance_params,
                        self.config.temperature,
                    )?;
                    let selected_diode_model = resolved_model.as_deref();

                    let anode = circuit.get_or_create_node(&element.nodes[0]);
                    let cathode = circuit.get_or_create_node(&element.nodes[1]);
                    // Model cards start from ngspice's defaults: parameters a
                    // card omits must mean what they mean in SPICE, not
                    // inherit the 1N4148-like convenience values.
                    let mut diode;

                    // Junction temperature: instance TEMP is absolute (C),
                    // DTEMP offsets the circuit temperature; the model TNOM
                    // (or .options tnom) anchors the legacy SPICE scaling.
                    let tnom_k =
                        crate::constants::celsius_to_kelvin(netlist.options.tnom.unwrap_or(27.0));
                    let (temp_k, explicit_temp_k, dtemp) = junction_temperature(
                        "Diode",
                        &element.name,
                        instance_params,
                        self.config.temperature,
                        &["DTEMP"],
                    )?;

                    // Look up model and apply parameters
                    let (rs_given, cj0_given, sidewall_cj0_given);
                    // Retained past the branch: the geometric LEVEL=3 card
                    // carries AREA/PJ defaults and the metal/poly overlap
                    // dimensions, all of which the instance scaling below
                    // still needs.
                    let owned_model_params: HashMap<String, f64>;
                    let model_params: &HashMap<String, f64>;
                    let owned_setup: DiodeModelSetup;
                    if let Some(device_model) = selected_diode_model {
                        ensure_model_type(
                            "Diode",
                            &element.name,
                            model,
                            device_model,
                            &["D", "DIODE"],
                        )?;
                        // A card resolved without expressions is the deck's
                        // own and stays put for the whole build, so what it
                        // decides is read once for all its instances.
                        let setup = match &resolved_model {
                            Some(std::borrow::Cow::Borrowed(card)) => {
                                match diode_model_setups.entry(std::ptr::from_ref(*card)) {
                                    std::collections::hash_map::Entry::Occupied(entry) => {
                                        entry.into_mut()
                                    }
                                    std::collections::hash_map::Entry::Vacant(entry) => entry
                                        .insert(DiodeModelSetup::new(
                                            &element.name,
                                            model,
                                            device_model,
                                        )?),
                                }
                            }
                            _ => {
                                owned_setup =
                                    DiodeModelSetup::new(&element.name, model, device_model)?;
                                &owned_setup
                            }
                        };
                        rs_given = setup.rs_given;
                        cj0_given = setup.cj0_given;
                        sidewall_cj0_given = setup.sidewall_cj0_given;
                        diode = setup.instance(element.name.clone(), anode, cathode);
                        model_params = &setup.params;
                    } else if let Some(card) =
                        generic_model_card(model).filter(|card| is_diode_card(card))
                    {
                        let params_map = &card.params;
                        rs_given = params_map.contains_key("RS");
                        cj0_given = ["CJO", "CJ0", "CJ"]
                            .iter()
                            .any(|name| params_map.contains_key(*name));
                        sidewall_cj0_given = ["CJSW", "CJP"]
                            .iter()
                            .any(|name| params_map.contains_key(*name));
                        diode = crate::device::Diode::spice_defaults(
                            element.name.clone(),
                            anode,
                            cathode,
                        )
                        .with_model_params(params_map);
                        owned_model_params = params_map.clone();
                        model_params = &owned_model_params;
                        note_generic_model(model);
                    } else if self.config.spice_dialect == SpiceDialect::BestAvailable {
                        // QSPICE gives a diode whose model it cannot find the
                        // default parameters and warns; LTspice, ngspice and
                        // Xyce refuse it.
                        rs_given = false;
                        cj0_given = false;
                        sidewall_cj0_given = false;
                        diode = crate::device::Diode::spice_defaults(
                            element.name.clone(),
                            anode,
                            cathode,
                        );
                        owned_model_params = HashMap::new();
                        model_params = &owned_model_params;
                        let line = format!(
                            "{} uses default diode parameters: the deck defines no .MODEL '{}'",
                            element.name, model
                        );
                        if crate::log_scope::first_saying(&line) {
                            log::warn!("{line}");
                        }
                    } else {
                        return Err(SimulationError::Circuit(format!(
                            "Diode '{}' references unknown model '{}'",
                            element.name, model
                        )));
                    }

                    diode.apply_xyce_device_minimums(
                        netlist.options.device_min_resistance,
                        netlist.options.device_min_capacitance,
                        rs_given,
                        cj0_given,
                        sidewall_cj0_given,
                    );
                    // A positive global MINRES is a model-level default in
                    // Xyce, so an omitted RS must follow the same explicit
                    // internal-node path as an authored RS.  Keep RS=0
                    // (authored or defaulted) inline because no resistor is
                    // required for that value.
                    let minres_applied = !rs_given
                        && netlist
                            .options
                            .device_min_resistance
                            .is_some_and(|value| value.is_finite() && value > 0.0);
                    let rs_externalized = rs_given || minres_applied;

                    diode.set_xyce_compatibility(self.config.spice_dialect == SpiceDialect::Xyce);
                    diode.set_ngspice_compatibility(
                        self.config.spice_dialect == SpiceDialect::Ngspice,
                    );

                    // Select the dialect before resolving AREA and M/MULT:
                    // Xyce and ngspice differ in injection and breakdown
                    // scaling. Both scale depletion charge up and RS down.
                    //
                    // The defaults come off the model card, not from 1.0/0.0:
                    // LEVEL=3 foundry cards routinely carry their own AREA and
                    // PJ so an instance can be written bare. ngspice takes the
                    // model's values only when the instance gives neither a
                    // dimension nor an explicit override — a W/L instance
                    // derives its own geometry and must not inherit a second
                    // area on top of it.
                    let mult = instance_param(instance_params, &["M", "MULT"]).unwrap_or(1.0);
                    let width = instance_param(instance_params, &["W"]);
                    let length = instance_param(instance_params, &["L"]);
                    let dimensioned = width.is_some() || length.is_some();
                    let scale = netlist
                        .options
                        .scale
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .unwrap_or(1.0);

                    let geometric = matches!(diode.level, DiodeLevel::Geometric);
                    let derived = match (geometric, width, length) {
                        (true, Some(width), Some(length)) => {
                            Some(Diode::geometric_area_and_perimeter(
                                width,
                                length,
                                diode_model_param(model_params, "XW").unwrap_or(0.0),
                                scale,
                            ))
                        }
                        _ => None,
                    };

                    let area = instance_param(instance_params, &["AREA"])
                        .or(derived.map(|(area, _)| area))
                        .or_else(|| {
                            (!dimensioned)
                                .then(|| diode_model_param(model_params, "AREA"))
                                .flatten()
                        })
                        .unwrap_or(1.0);
                    let sidewall_perimeter = instance_param(instance_params, &["PJ", "PERIM"])
                        .or(derived.map(|(_, perimeter)| perimeter))
                        .or_else(|| {
                            (!dimensioned)
                                .then(|| diode_model_param(model_params, "PJ"))
                                .flatten()
                        })
                        .unwrap_or(0.0);
                    if !area.is_finite() || area <= 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "Diode '{}' has invalid AREA={} (must be finite and > 0)",
                            element.name, area
                        )));
                    }
                    if !mult.is_finite() || mult <= 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "Diode '{}' has invalid multiplicity M={} (must be finite and > 0)",
                            element.name, mult
                        )));
                    }
                    if !sidewall_perimeter.is_finite() || sidewall_perimeter < 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "Diode '{}' has invalid PJ={} (must be finite and >= 0)",
                            element.name, sidewall_perimeter
                        )));
                    }
                    validate_effective_area(&element.name, area, mult)?;
                    diode.apply_instance_scaling(area, mult);
                    diode.set_sidewall_perimeter(sidewall_perimeter * mult);
                    diode.set_initially_off(
                        instance_param(instance_params, &["OFF"]).is_some_and(|off| off != 0.0),
                    );
                    diode.set_voltage_limiting_enabled(self.config.device_voltage_limiting);
                    // `IC=` is the junction drop the UIC transient operating
                    // point opens at (dioload.c:153-157). The D-line tail has
                    // always parsed it; until now nothing asked for it.
                    diode.set_transient_initial_condition(instance_param(instance_params, &["IC"]));
                    if geometric {
                        // Metal and poly overlap capacitance. Every dimension
                        // may be given per-instance or defaulted from the
                        // model card; the oxide thicknesses are model-only.
                        let instance_or_model = |names: &[&str], model_name: &str| -> f64 {
                            instance_param(instance_params, names)
                                .or_else(|| diode_model_param(model_params, model_name))
                                .unwrap_or(0.0)
                        };
                        diode.set_overlap_capacitance(
                            mult,
                            instance_or_model(&["WM"], "WM"),
                            instance_or_model(&["LM"], "LM"),
                            instance_or_model(&["WP"], "WP"),
                            instance_or_model(&["LP"], "LP"),
                            diode_model_param(model_params, "XOM").unwrap_or(1e4),
                            diode_model_param(model_params, "XOI").unwrap_or(1e4),
                            diode_model_param(model_params, "XM").unwrap_or(0.0),
                            diode_model_param(model_params, "XP").unwrap_or(0.0),
                            scale,
                        );
                    }
                    diode.set_temperature_with_constants(
                        temp_k,
                        tnom_k,
                        self.config.diode_constants.pair(),
                    );
                    if let Some(series) = instance_param(instance_params, &["N"]) {
                        diode.set_series_devices(series);
                        if !series.is_finite()
                            || series <= 0.0
                            || !series.recip().is_finite()
                            || !(diode.n * diode.vt).is_finite()
                            || !diode.rs.is_finite()
                            || !diode.cj0.is_finite()
                            || !diode.vj.is_finite()
                            || diode.bv.is_some_and(|v| !v.is_finite())
                        {
                            return Err(SimulationError::Circuit(format!(
                                "Diode '{}' has invalid or unrepresentable series count N={series}",
                                element.name
                            )));
                        }
                    }

                    // RS and RSW inherit the diode's temperature. Only
                    // ngspice's dionoise.c adds nominal Celsius to an
                    // explicitly specified instance TEMP.
                    let set_series_noise_temperature = |circuit: &mut CircuitData| {
                        if let Some(temp) = explicit_temp_k {
                            let temperature = if self.config.spice_dialect == SpiceDialect::Ngspice
                            {
                                temp + netlist.options.tnom.unwrap_or(27.0)
                            } else {
                                temp
                            };
                            circuit.set_last_resistor_absolute_noise_temperature(temperature);
                        } else if dtemp != 0.0 {
                            circuit.set_last_resistor_noise_temperature_offset(dtemp);
                        }
                    };

                    // ngspice gives the sidewall a private node behind RSW
                    // (dio.c:58, diosetup.c:396-408): the junction splits
                    // into a bottom diode behind RS and a sidewall diode
                    // behind RSW. Xyce has no RSW. A JSW without its own NS
                    // stays on the shared junction voltage: dioload.c still
                    // evaluates that sidewall current at the bottom voltage.
                    let sidewall = if self.config.spice_dialect != SpiceDialect::Xyce
                        && (diode.sidewall_current_given || diode.sidewall_cj0 != 0.0)
                        && (diode.sidewall_emission_given || !diode.sidewall_current_given)
                        && let Some(rsw) =
                            diode_model_param(model_params, "RSW").filter(|rsw| *rsw > 0.0)
                        && let Some(resistance) = diode.rsw_resistance(rsw)
                    {
                        let swint =
                            circuit.get_or_create_node(&format!("{}.__swint", element.name));
                        circuit.resistors.add_device_series(
                            &element.name,
                            format!("{}.__rsw", element.name),
                            anode,
                            swint,
                            resistance,
                        );
                        set_series_noise_temperature(&mut circuit);
                        Some(diode.split_rsw_sidewall(format!("{}.__sw", element.name), swint))
                    } else {
                        None
                    };

                    // Series resistance participates in the solution as an
                    // explicit resistor between the anode and an internal
                    // node (the junction model itself never stamps RS). Only
                    // externalized when the model card or MINRES provides RS,
                    // keeping decks without either source bit-identical.
                    if rs_externalized && diode.rs.is_finite() && diode.rs > 0.0 {
                        let aint_name = format!("{}.__aint", element.name);
                        let aint = circuit.get_or_create_node(&aint_name);
                        let rs_name = format!("{}.__rs", element.name);
                        circuit.resistors.add_device_series(
                            &element.name,
                            rs_name,
                            anode,
                            aint,
                            diode.rs,
                        );
                        diode.node_anode = aint;
                        diode.rs = 0.0;
                        set_series_noise_temperature(&mut circuit);
                    }

                    circuit.diodes.add(diode);
                    // Directly after its owner: reports find it there
                    // (`Diodes::split_sidewall_of`).
                    if let Some(sidewall) = sidewall {
                        circuit.diodes.add(sidewall);
                    }
                }
                ElementKind::Bjt {
                    model,
                    bjt_type,
                    instance_params,
                    deferred_params,
                } => {
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    let _ = deferred_params;

                    let collector = circuit.get_or_create_node(&element.nodes[0]);
                    let base = circuit.get_or_create_node(&element.nodes[1]);
                    let emitter = circuit.get_or_create_node(&element.nodes[2]);
                    let fourth_terminal = element
                        .nodes
                        .get(3)
                        .map(|n| circuit.get_or_create_node(n))
                        .unwrap_or(0);
                    let fifth_terminal = element
                        .nodes
                        .get(4)
                        .map(|n| circuit.get_or_create_node(n))
                        .unwrap_or(0);
                    // Resolve polarity from model card when available.
                    let model_def = netlist.exact_model(model);
                    let generic_model = model_def
                        .is_none()
                        .then(|| {
                            generic_model_card(model).filter(|card| {
                                card.model_type.eq_ignore_ascii_case("NPN")
                                    || card.model_type.eq_ignore_ascii_case("PNP")
                            })
                        })
                        .flatten();
                    model_safety::record(
                        &mut circuit,
                        &element.name,
                        model,
                        model_def,
                        generic_model,
                    );
                    #[cfg(feature = "veriloga-builtins-base")]
                    if try_route_generated_bjt_model(
                        &mut circuit,
                        netlist,
                        element,
                        model,
                        model_def,
                        GeneratedRoutingContext {
                            instance_params,
                            deferred_params,
                            spice_dialect: self.config.spice_dialect,
                            temperature: self.config.temperature,
                            voltage_limiting: self.config.device_voltage_limiting,
                        },
                    )? {
                        continue;
                    }
                    if !self.config.device_voltage_limiting
                        && let Some(device_model) = model_def
                    {
                        let params_map = model_params_upper_map(&device_model.params);
                        let level = params_map.get("LEVEL").copied().unwrap_or(1.0);
                        if resolve_bjt_type_from_model(&device_model.model_type).is_none()
                            || !supported_bjt_level(level)
                        {
                            return Err(SimulationError::Circuit(format!(
                                "DEVICE.VOLTLIM=0 is not implemented for BJT '{}' model '{}' family '{}' {}; its voltage limiting cannot yet be disabled",
                                element.name,
                                model,
                                device_model.model_type,
                                bjt_level_descriptor(level)
                            )));
                        }
                    }

                    // A compact-model type the Verilog-A model program owns is
                    // refused by name before native resolution can report it
                    // as an incompatible type. The generated routing above
                    // consumed it when its module is compiled in, so reaching
                    // here means this build does not carry it.
                    if let Some(device_model) = model_def
                        && let Some(delivered) =
                            verilog_a_delivered_bjt_model(&device_model.model_type)
                    {
                        return Err(verilog_a_delivered_bjt_model_error(
                            &element.name,
                            model,
                            &device_model.model_type,
                            delivered,
                        ));
                    }

                    let resolved_model = resolve_native_model_card(
                        netlist,
                        model_def,
                        instance_params,
                        self.config.temperature,
                    )?;
                    let model_def = resolved_model.as_deref();

                    let resolved_bjt_type = if let Some(device_model) = model_def {
                        resolve_bjt_type_from_model(&device_model.model_type).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "BJT '{}' references model '{}' with incompatible type '{}'; expected NPN, PNP, or LPNP",
                                element.name, model, device_model.model_type
                            ))
                        })?
                    } else if let Some(card) = generic_model {
                        resolve_bjt_type_from_model(&card.model_type)
                            .expect("generic BJT type was filtered above")
                    } else {
                        *bjt_type
                    };

                    if let Some(device_model) = model_def {
                        let params_map = model_params_upper_map(&device_model.params);
                        if is_lpnp_bjt_model_type(&device_model.model_type) {
                            let level = params_map.get("LEVEL").copied().unwrap_or(1.0);
                            if !legacy_gummel_poon_bjt_level(level) {
                                let descriptor = bjt_level_descriptor(level);
                                return Err(SimulationError::Circuit(format!(
                                    "BJT '{}': model '{}' uses LPNP with {descriptor}; \
                                     LPNP is a legacy Gummel-Poon lateral-PNP alias and is \
                                     supported only for no LEVEL or LEVEL=0/1/2 until separate \
                                     reference-backed validation exists",
                                    element.name, model
                                )));
                            }
                        }
                    }

                    // Boxed, and rebuilt in frames of their own (`boxed_bjt`).
                    let mut bjt = boxed_bjt(
                        resolved_bjt_type,
                        element.name.clone(),
                        collector,
                        base,
                        emitter,
                    );

                    // Look up model and apply parameters
                    if let Some(device_model) = model_def {
                        // Normalize keys so model cards remain case-insensitive.
                        let mut params_map = model_params_upper_map(&device_model.params);
                        let effective_tnom = effective_native_bjt_tnom_celsius(
                            &element.name,
                            model,
                            Some(device_model),
                            &params_map,
                            netlist.options.tnom,
                        )?;
                        params_map
                            .entry("TNOM".to_string())
                            .or_insert(effective_tnom);
                        // VBIC 1.3 runs only on its generated module, which a
                        // card reaches before this point where it is built in.
                        if selects_generated_vbic13_bjt(
                            &device_model.model_type,
                            params_map.get("LEVEL").copied(),
                        ) {
                            return Err(missing_generated_vbic13_error(
                                &element.name,
                                model,
                                params_map.get("LEVEL").copied().unwrap_or_default(),
                            ));
                        }
                        validate_bjt_model_level(
                            &element.name,
                            model,
                            self.config.spice_dialect,
                            &params_map,
                            &device_model.expr_params,
                            &device_model.string_params,
                            !device_model.string_vector_params.is_empty()
                                || !device_model.real_vector_params.is_empty()
                                || !device_model.real_vector_expr_params.is_empty()
                                || !device_model.integer_vector_params.is_empty(),
                        )?;
                        if self.config.spice_dialect == crate::config::SpiceDialect::Xyce {
                            params_map.retain(|name, _| !xyce_ignores_bjt_parameter(name));
                        }
                        bjt = rebuilt(bjt, |bjt| bjt.with_params(&params_map));
                    } else if let Some(card) = generic_model {
                        let mut effective_params = card.params.clone();
                        let effective_tnom = effective_native_bjt_tnom_celsius(
                            &element.name,
                            model,
                            None,
                            &effective_params,
                            netlist.options.tnom,
                        )?;
                        effective_params
                            .entry("TNOM".to_string())
                            .or_insert(effective_tnom);
                        // The generic card's standard defaults, when no .MODEL
                        // card of its name is present in the parsed netlist.
                        bjt = rebuilt(bjt, |bjt| bjt.with_params(&effective_params));
                        note_generic_model(model);
                    } else {
                        return Err(SimulationError::Circuit(format!(
                            "BJT '{}' references unknown model '{}'",
                            element.name, model
                        )));
                    }

                    if let Some(ratings) = circuit
                        .device_model_safety
                        .get_mut(&element.name.to_ascii_uppercase())
                    {
                        ratings.bjt_family = Some(if bjt.uses_vbic_dynamic_charges() {
                            crate::circuit::BjtModelSafetyFamily::Vbic
                        } else {
                            crate::circuit::BjtModelSafetyFamily::GummelPoon
                        });
                    }
                    validate_bjt_instance_controls(
                        &element.name,
                        bjt.uses_vbic_dynamic_charges(),
                        self.config.spice_dialect,
                        instance_params,
                    )?;
                    validate_junction_scale(&element.name, instance_params, &[])?;
                    junction_temperature(
                        "BJT",
                        &element.name,
                        instance_params,
                        self.config.temperature,
                        &["DTEMP", "TRISE", "DTA"],
                    )?;
                    warn_unknown_instance_params(
                        &element.name,
                        instance_params,
                        BJT_INSTANCE_PARAMS,
                    );
                    bjt = rebuilt(bjt, |bjt| bjt.with_instance_params(instance_params));
                    validate_effective_area(&element.name, bjt.area, bjt.m)?;
                    bjt.set_xyce_compatibility(self.config.spice_dialect == SpiceDialect::Xyce);
                    bjt.set_ngspice_compatibility(
                        self.config.spice_dialect == SpiceDialect::Ngspice,
                    );
                    bjt.set_voltage_limiting_enabled(self.config.device_voltage_limiting);
                    bjt.set_gp_constants(self.config.gp_constants);
                    bjt.set_temperature(self.config.temperature);
                    bjt.validate_legacy_temperature_parameters()
                        .map_err(SimulationError::Circuit)?;
                    bjt.validate_legacy_excess_phase()
                        .map_err(SimulationError::Circuit)?;
                    bjt.refresh_noise_temperature_offset(self.config.temperature);
                    let substrate = fourth_terminal;
                    let external_thermal = fifth_terminal;
                    circuit.record_bjt_terminal_layout(
                        &element.name,
                        crate::circuit::BjtTerminalLayout {
                            substrate: (element.nodes.len() >= 4).then_some(3),
                        },
                    );
                    bjt.set_substrate_node(substrate);
                    let thermal_pin_present = element.nodes.len() >= 5;
                    if bjt.uses_vbic_dynamic_charges() && thermal_pin_present {
                        bjt.set_vbic_external_thermal_node(external_thermal);
                    }

                    // Constant GP lead resistances use the circuit-resistor
                    // path, including its thermal noise. The remaining
                    // intrinsic states share the BJT MNA allocation below.
                    if bjt.uses_legacy_gummel_poon() {
                        let absolute = bjt.noise_absolute_temperature();
                        let offset = bjt.noise_temperature_offset;
                        let set_series_noise_temperature = |circuit: &mut CircuitData| {
                            if let Some(temp) = absolute {
                                circuit.set_last_resistor_absolute_noise_temperature(temp);
                            } else if offset != 0.0 {
                                circuit.set_last_resistor_noise_temperature_offset(offset);
                            }
                        };
                        if bjt.rcx.is_finite() && bjt.rcx > 0.0 {
                            let cint_name = format!("{}.__cint", element.name);
                            let cint = circuit.get_or_create_node(&cint_name);
                            let rc_name = format!("{}.__rc", element.name);
                            circuit.resistors.add_device_series(
                                &element.name,
                                rc_name,
                                collector,
                                cint,
                                bjt.rcx,
                            );
                            bjt.externalize_legacy_collector_lead(cint, bjt.rcx);
                            bjt.clear_collector_series_resistance();
                            set_series_noise_temperature(&mut circuit);
                        }
                        if bjt.re.is_finite() && bjt.re > 0.0 {
                            let eint_name = format!("{}.__eint", element.name);
                            let eint = circuit.get_or_create_node(&eint_name);
                            let re_name = format!("{}.__re", element.name);
                            circuit.resistors.add_device_series(
                                &element.name,
                                re_name,
                                emitter,
                                eint,
                                bjt.re,
                            );
                            bjt.externalize_legacy_emitter_lead(eint, bjt.re);
                            bjt.clear_emitter_series_resistance();
                            set_series_noise_temperature(&mut circuit);
                        }
                        // Constant RB stays on the fast circuit-resistor path.
                        // A varying RB/RBM pair shares one private physical
                        // branch so temperature and noise use the whole law.
                        // The device owns junction limiting in both topologies.
                        // XCJC must stay on the authored base when its other
                        // end belongs to the private collector network.
                        if bjt.rbx.is_finite()
                            && bjt.rbx > 0.0
                            && bjt.can_externalize_legacy_base_lead()
                        {
                            let bint_name = format!("{}.__bint", element.name);
                            let bint = circuit.get_or_create_node(&bint_name);
                            let rb_name = format!("{}.__rb", element.name);
                            circuit.resistors.add_device_series(
                                &element.name,
                                rb_name,
                                base,
                                bint,
                                bjt.rbx,
                            );
                            bjt.externalize_legacy_base_lead(bint, bjt.rbx);
                            bjt.clear_base_constant_resistance();
                            set_series_noise_temperature(&mut circuit);
                        }
                    }

                    // The shooting orbit and the pole-zero descriptor need a
                    // PTF as finite states, which this build's circuit holds.
                    let excess_phase_network =
                        nport::TimeDomainBuild::active() && bjt.nominal_excess_phase_delay() > 0.0;
                    if excess_phase_network {
                        bjt.carry_legacy_excess_phase_network();
                    }
                    // Transient collapsed GP states alias existing terminals;
                    // direct charge currents need no extra matrix unknowns.
                    if transient_stop_time.is_some()
                        || excess_phase_network
                        || bjt.uses_vbic_dynamic_charges()
                        || bjt.has_intrinsic_state_unknowns()
                    {
                        bjt.assign_mna_internal_nodes(|suffix| {
                            circuit.get_or_create_node(&format!(
                                "{}.__{}.internal",
                                element.name, suffix
                            ))
                        });
                        if bjt.needs_mna_rbi_branch() {
                            let branch = circuit.allocate_branch_named(&format!(
                                "{}.__irbi.internal",
                                element.name
                            ));
                            bjt.assign_mna_rbi_branch(branch);
                        }
                    }

                    circuit.bjts.add(bjt);
                }
                ElementKind::Mosfet {
                    model,
                    mos_type: _mos_type,
                    compact_syntax,
                    instance_params,
                    deferred_params,
                } => {
                    let instance_param_reads = InstanceParamReads::watch(instance_params);
                    // Resolve NMOS/PMOS from model card when available.
                    let model_def = find_binned_model_def(
                        netlist,
                        &element.name,
                        model,
                        instance_params,
                        self.config.temperature,
                    )?;
                    // A vertical power card is reached by the same `M` element
                    // as an ordinary bulk card, so both type families are
                    // offered here; the polarity comes from the card either
                    // way, and no bare `VDMOS` type name is invented.
                    let generic_model = model_def
                        .is_none()
                        .then(|| {
                            generic_model_card(model).filter(|card| {
                                resolve_mos_type_from_model(&card.model_type).is_some()
                                    || is_vdmos_model_type(&card.model_type)
                            })
                        })
                        .flatten();
                    model_safety::record(
                        &mut circuit,
                        &element.name,
                        model,
                        model_def,
                        generic_model,
                    );
                    #[cfg(feature = "veriloga-builtins-base")]
                    if try_route_generated_mos_model(
                        &mut circuit,
                        netlist,
                        element,
                        model,
                        model_def,
                        *compact_syntax,
                        GeneratedRoutingContext {
                            instance_params,
                            deferred_params,
                            spice_dialect: self.config.spice_dialect,
                            temperature: self.config.temperature,
                            voltage_limiting: self.config.device_voltage_limiting,
                        },
                    )? {
                        if !self.config.device_voltage_limiting {
                            return Err(voltage_limiting_cannot_be_disabled(
                                &element.name,
                                "generated MOSFET",
                            ));
                        }
                        if model_def.is_some_and(|model| flagged(&model.params)) {
                            circuit
                                .noiseless_devices
                                .insert(element.name.to_ascii_uppercase());
                        }
                        continue;
                    }

                    let resolved_model = resolve_native_model_card(
                        netlist,
                        model_def,
                        instance_params,
                        self.config.temperature,
                    )?;
                    let model_def = resolved_model.as_deref();
                    if model_def.is_some_and(|model| flagged(&model.params)) {
                        circuit
                            .noiseless_devices
                            .insert(element.name.to_ascii_uppercase());
                    }

                    let params_map = model_def
                        .map(|device_model| model_params_upper_map(&device_model.params))
                        .or_else(|| generic_model.map(|card| card.params.clone()));
                    let resolved_mos_type = if let Some(device_model) = model_def {
                        resolve_mos_type_from_model(&device_model.model_type)
                            .or_else(|| {
                                params_map.as_ref().and_then(|params| {
                                    resolve_vdmos_type_from_model(&device_model.model_type, params)
                                })
                            })
                            .ok_or_else(|| {
                                SimulationError::Circuit(format!(
                                    "MOSFET '{}' references model '{}' with incompatible type '{}'; expected NMOS, PMOS, or VDMOS",
                                    element.name, model, device_model.model_type
                                ))
                            })?
                    } else if let Some(card) = generic_model {
                        resolve_mos_type_from_model(&card.model_type)
                            .or_else(|| {
                                resolve_vdmos_type_from_model(&card.model_type, &card.params)
                            })
                            .expect("generic MOSFET type was filtered above")
                    } else {
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}' references unknown model '{}'",
                            element.name, model
                        )));
                    };
                    let level = match (params_map.as_ref(), model_def) {
                        (Some(params), Some(device_model)) => checked_integer_model_level(
                            "MOSFET",
                            &element.name,
                            model,
                            params,
                            &device_model.expr_params,
                            &device_model.string_params,
                        )?,
                        // A generic card is handed out already reduced to
                        // finite numeric parameters, so it defers nothing and
                        // its LEVEL is read under the same rule as a deck
                        // card's. Defaulting it here instead would bind the
                        // generic SOI card as a LEVEL=1 bulk device.
                        (Some(params), None) => checked_integer_model_level(
                            "MOSFET",
                            &element.name,
                            model,
                            params,
                            &[],
                            &[],
                        )?,
                        _ => None,
                    }
                    .unwrap_or(1);
                    if level == 1 {
                        validate_level1_mos_authored_parameters(
                            &element.name,
                            model,
                            params_map.as_ref(),
                            instance_params,
                        )?;
                    }
                    // Which card the native routes below name in their
                    // diagnostics, and the deferred sets they must reject.
                    // Resolved once from whichever source supplied the
                    // parameters, so no route has to assume a deck card.
                    let (native_model_key, native_expr_params, native_string_params): (
                        String,
                        &[NamedTextParam],
                        &[NamedTextParam],
                    ) = match model_def {
                        Some(device_model) => (
                            device_model.name.clone(),
                            device_model.expr_params.as_slice(),
                            device_model.string_params.as_slice(),
                        ),
                        None => (model.clone(), &[], &[]),
                    };
                    let is_vdmos_compatible = level == 18
                        || model_def.is_some_and(|def| is_vdmos_model_type(&def.model_type))
                        || generic_model.is_some_and(|card| is_vdmos_model_type(&card.model_type));

                    // An EKV 2.6 card reaches this point only when the
                    // generated EKV 2.6 route above is not compiled in. The
                    // native BSIM2 and BSIM3-SOI FD ports that ngspice gives
                    // LEVEL=5 and 55 are other models and must not stand in.
                    if !is_vdmos_compatible && selects_ekv26(self.config.spice_dialect, level) {
                        return Err(missing_advanced_mos_builtin_error(
                            &element.name,
                            model,
                            level,
                            self.config.spice_dialect,
                        ));
                    }

                    if *compact_syntax
                        && !is_vdmos_compatible
                        && known_advanced_mos_level_without_native(level)
                    {
                        return Err(missing_advanced_mos_builtin_error(
                            &element.name,
                            model,
                            level,
                            self.config.spice_dialect,
                        ));
                    }

                    if *compact_syntax && !is_vdmos_compatible {
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}': compact three-terminal syntax `M D G S model` is only supported for VDMOS-compatible models; ordinary MOSFETs require an explicit bulk node.",
                            element.name
                        )));
                    }

                    circuit.record_mos_terminal_layout(
                        &element.name,
                        crate::circuit::MosTerminalLayout {
                            body: if is_bsimsoi_level(level) {
                                (element.nodes.len() > 4).then_some(4)
                            } else {
                                (!*compact_syntax && element.nodes.len() > 3).then_some(3)
                            },
                            back_gate: is_bsimsoi_level(level).then_some(3),
                        },
                    );

                    // A B4SOI card reaches this point only when the generated
                    // BSIM-SOI route above is not compiled in.
                    if matches!(level, 10 | 58) {
                        let version =
                            card_version_metadata(params_map.as_ref(), native_string_params);
                        if selects_b4soi(self.config.spice_dialect, level, version) {
                            return Err(missing_b4soi_builtin_error(
                                &element.name,
                                model,
                                level,
                                version,
                            ));
                        }
                    }

                    // BSIMSOI variants are distinct devices with their own SOI node
                    // topology and charge model. Route each native level to its port:
                    // 55 -> FD (fully depleted), 56 -> DD (dynamic depletion),
                    // 57 -> PD (partially depleted). Xyce LEVEL=10 (BSIMSOI3)
                    // uses SOIMOD to select the same native family.
                    if is_bsimsoi_level(level)
                        && let Some(params_map) = params_map.as_ref()
                    {
                        if element.nodes.len() > 5 {
                            return Err(SimulationError::Circuit(format!(
                                "MOSFET '{}': native BSIMSOI supports four terminals or five terminals with a body contact; {} terminals were provided, and six/seven-terminal forms are not yet represented",
                                element.name,
                                element.nodes.len()
                            )));
                        }
                        let mut bsimsoi_params = native_bsimsoi_model_params_upper_map(
                            &element.name,
                            model,
                            params_map,
                            native_expr_params,
                            native_string_params,
                        )?;
                        normalize_bsim_doping(
                            &mut bsimsoi_params,
                            level,
                            self.config.spice_dialect,
                        );
                        let temperature =
                            self.bsim_temperature(&element.name, level, instance_params)?;
                        if level == 10
                            && self.config.spice_dialect == SpiceDialect::Xyce
                            && let Some(tnom) = netlist.options.tnom
                        {
                            bsimsoi_params.entry("TNOM".into()).or_insert(tnom);
                        }
                        let native_level =
                            native_bsimsoi_level_for(level, &bsimsoi_params, instance_params)
                                .map_err(|err| {
                                    SimulationError::Circuit(format!(
                                        "MOSFET '{}': model '{}' {err}",
                                        element.name, model
                                    ))
                                })?
                                .expect("is_bsimsoi_level must map to a native SOI level");
                        match native_level {
                            55 => {
                                Self::build_b3soi_fd(
                                    &mut circuit,
                                    element,
                                    resolved_mos_type,
                                    self.config.spice_dialect,
                                    DeviceModelContext {
                                        model_key: model,
                                        params_map: &bsimsoi_params,
                                        instance_params,
                                        deferred_params,
                                        temperature,
                                        voltage_limiting: self.config.device_voltage_limiting,
                                    },
                                )?;
                                warn_unread_instance_params(&element.name, instance_param_reads);
                                continue;
                            }
                            56 => {
                                Self::build_b3soi_dd(
                                    &mut circuit,
                                    element,
                                    resolved_mos_type,
                                    DeviceModelContext {
                                        model_key: model,
                                        params_map: &bsimsoi_params,
                                        instance_params,
                                        deferred_params,
                                        temperature,
                                        voltage_limiting: self.config.device_voltage_limiting,
                                    },
                                )?;
                                warn_unread_instance_params(&element.name, instance_param_reads);
                                continue;
                            }
                            57 => {
                                Self::build_b3soi_pd(
                                    &mut circuit,
                                    element,
                                    resolved_mos_type,
                                    DeviceModelContext {
                                        model_key: model,
                                        params_map: &bsimsoi_params,
                                        instance_params,
                                        deferred_params,
                                        temperature,
                                        voltage_limiting: self.config.device_voltage_limiting,
                                    },
                                    level == 10,
                                )?;
                                warn_unread_instance_params(&element.name, instance_param_reads);
                                continue;
                            }
                            _ => {}
                        }
                    }

                    // BSIM3v3.3: LEVEL=8/49 (ngspice) and BSIM3-shaped
                    // LEVEL=9 (Xyce) cards route to the native port. ngspice
                    // also uses LEVEL=9 for MOS9, so BestAvailable dispatch
                    // keeps MOS9-shaped cards on the Berkeley MOS path below.
                    if level == 8 && self.config.spice_dialect == SpiceDialect::Xyce {
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}': Xyce MOSFET_B3 is registered at LEVEL=9 and LEVEL=49, \
                             not LEVEL=8; use the model level required by the Xyce device front",
                            element.name
                        )));
                    }
                    // ngspice runs a LEVEL=8/49 card that asks for BSIM3 3.0,
                    // 3.1 or 3.2 on separate ports with other equations. Xyce
                    // reads VERSION as a label and runs its one BSIM3.
                    if self.config.spice_dialect != SpiceDialect::Xyce
                        && matches!(level, 8 | 49)
                        && let (Some(params_map), Some(device_model)) =
                            (params_map.as_ref(), model_def)
                        && let Some(version_family) =
                            bsim3_version_family(params_map, &device_model.string_params)
                        && let Some(requested) = version_family.before_33()
                    {
                        return Err(bsim3_version_refusal(
                            &element.name,
                            model,
                            level,
                            requested,
                        ));
                    }
                    // PSpice numbers BSIM3 LEVEL=7, and QSPICE runs such a
                    // card on BSIM3v3.3 whatever VERSION it names. Only the
                    // default dialect reads it so: ngspice and Xyce have no
                    // LEVEL=7, and HSPICE's LEVEL=7 is another model.
                    let level7_is_bsim3 = level == 7
                        && self.config.spice_dialect == SpiceDialect::BestAvailable
                        && matches!((params_map.as_ref(), model_def), (Some(params), Some(device_model))
                        if level7_selects_pspice_bsim3(
                            params,
                            &device_model.expr_params,
                            &device_model.string_params,
                        ));
                    // One shared model card + temperature block per .model;
                    // size knots are memoized across instances exactly as
                    // ngspice reuses pSizeDependParamKnot.
                    let level9_is_bsim3 = matches!((level, params_map.as_ref(), model_def), (9, Some(params), Some(device_model))
                    if level9_selects_bsim3(
                        params,
                        &device_model.expr_params,
                        &device_model.string_params,
                        self.config.spice_dialect,
                    ));
                    if (matches!(level, 8 | 49) || level9_is_bsim3 || level7_is_bsim3)
                        && let Some(params_map) = params_map.as_ref()
                    {
                        let mut bsim3_params = native_bsim3_model_params_upper_map(
                            &element.name,
                            model,
                            params_map,
                            native_expr_params,
                            native_string_params,
                        )?;
                        normalize_bsim_doping(&mut bsim3_params, level, self.config.spice_dialect);
                        let model_key = native_model_key.clone();
                        let tnom_default_k = crate::constants::celsius_to_kelvin(
                            netlist.options.tnom.unwrap_or(27.0),
                        );
                        let temperature =
                            self.bsim_temperature(&element.name, level, instance_params)?;
                        let bsim3_equation_set = if level == 9
                            || (level == 49 && self.config.spice_dialect == SpiceDialect::Xyce)
                        {
                            crate::device::Bsim3v3EquationSet::XyceV322
                        } else {
                            crate::device::Bsim3v3EquationSet::NgspiceV330
                        };
                        // Said once per card: its first instance builds the
                        // card's shared model.
                        if level7_is_bsim3
                            && !bsim3v3_models.contains_key(&Bsim3v3SharedModelKey {
                                model_name: model_key.clone(),
                                equation_set: bsim3_equation_set,
                                temperature_bits: temperature.kelvin.to_bits(),
                            })
                            && let Some(requested) = model_def
                                .and_then(|device_model| {
                                    bsim3_version_family(params_map, &device_model.string_params)
                                })
                                .as_ref()
                                .and_then(Bsim3VersionFamily::before_33)
                        {
                            note_pspice_bsim3_version(model, requested);
                        }
                        Self::build_bsim3v3(
                            &mut circuit,
                            element,
                            resolved_mos_type,
                            DeviceModelContext {
                                model_key: &model_key,
                                params_map: &bsim3_params,
                                instance_params,
                                deferred_params,
                                temperature,
                                voltage_limiting: self.config.device_voltage_limiting,
                            },
                            tnom_default_k,
                            bsim3_equation_set,
                            &mut bsim3v3_models,
                        )?;
                        model_safety::native_mos(
                            &mut circuit,
                            &element.name,
                            crate::circuit::MosModelSafetyFamily::Bsim3,
                            resolved_mos_type,
                        );
                        warn_unread_instance_params(&element.name, instance_param_reads);
                        continue;
                    }

                    // BSIM4 v4.8: LEVEL=14/54 cards route to the native port
                    // with the same sharing scheme (the size knots carry NF).
                    // Supported external resistance modes are lowered before
                    // the intrinsic device is registered; unsupported selectors
                    // surface the module's typed construction error.
                    if matches!(level, 14 | 54)
                        && let Some(params_map) = params_map.as_ref()
                    {
                        let mut bsim4_params = native_bsim4_model_params_upper_map(
                            &element.name,
                            model,
                            params_map,
                            native_expr_params,
                            native_string_params,
                        )?;
                        normalize_bsim_doping(&mut bsim4_params, level, self.config.spice_dialect);
                        let model_key = native_model_key.clone();
                        let tnom_default_k = crate::constants::celsius_to_kelvin(
                            netlist.options.tnom.unwrap_or(27.0),
                        );
                        Self::build_bsim4v8(
                            &mut circuit,
                            element,
                            resolved_mos_type,
                            &model_key,
                            &bsim4_params,
                            instance_params,
                            self.config.spice_dialect,
                            self.bsim_temperature(&element.name, level, instance_params)?,
                            tnom_default_k,
                            self.config.device_voltage_limiting,
                            &mut bsim4v8_models,
                        )?;
                        model_safety::native_mos(
                            &mut circuit,
                            &element.name,
                            crate::circuit::MosModelSafetyFamily::Bsim4,
                            resolved_mos_type,
                        );
                        warn_unread_instance_params(&element.name, instance_param_reads);
                        continue;
                    }

                    // Native VDMOS accepts both compatibility fronts:
                    // Xyce MOS LEVEL=18 (`.model ... NMOS/PMOS level=18`)
                    // and ngspice VDMOS (`.model ... VDMOS nchan/pchan`).
                    if is_vdmos_compatible && let Some(params_map) = params_map.as_ref() {
                        let model_key = native_model_key.clone();
                        reject_deferred_native_mos_model_params(
                            &element.name,
                            &model_key,
                            "VDMOS",
                            params_map,
                            native_expr_params,
                            native_string_params,
                        )?;
                        let ltspice_reading = netlist
                            .options
                            .vdmos_subthres_is_ltspice
                            .then(|| Self::vdmos_params_reading_ltspice_subthres(params_map));
                        Self::build_vdmos(
                            &mut circuit,
                            element,
                            resolved_mos_type,
                            ltspice_reading.as_ref().unwrap_or(params_map),
                            instance_params,
                            self.config.temperature,
                            crate::constants::celsius_to_kelvin(
                                netlist.options.tnom.unwrap_or(27.0),
                            ),
                            self.config.spice_dialect,
                            self.config.device_voltage_limiting,
                        )?;
                        model_safety::native_mos(
                            &mut circuit,
                            &element.name,
                            crate::circuit::MosModelSafetyFamily::Vdmos,
                            resolved_mos_type,
                        );
                        warn_unread_instance_params(&element.name, instance_param_reads);
                        continue;
                    }

                    // Levels without a native implementation must not fall
                    // through to the simplified short-channel approximation
                    // silently: a BSIM3/BSIM4 card evaluated with ~15 honored
                    // parameters yields plausible-looking but wrong currents,
                    // which is strictly worse than an error.
                    if !native_bulk_mos_level(level) {
                        if level == 7 {
                            return Err(level7_refusal(
                                &element.name,
                                model,
                                self.config.spice_dialect,
                            ));
                        }
                        if known_advanced_mos_level_without_native(level) {
                            return Err(missing_advanced_mos_builtin_error(
                                &element.name,
                                model,
                                level,
                                self.config.spice_dialect,
                            ));
                        }
                        let descriptor = mos_level_descriptor(level, self.config.spice_dialect);
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}': model '{}' requests {}, which has no native \
                             implementation. The native MOS levels are {}. A card at any \
                             other level is refused rather than run on an approximation.",
                            element.name,
                            model,
                            descriptor,
                            native_mos_levels(self.config.spice_dialect)
                        )));
                    }

                    let bulk_node_name = &element.nodes[3];

                    let drain_external = circuit.get_or_create_node(&element.nodes[0]);
                    let gate = circuit.get_or_create_node(&element.nodes[1]);
                    let source_external = circuit.get_or_create_node(&element.nodes[2]);
                    let bulk = circuit.get_or_create_node(bulk_node_name);

                    // Series RD/RS topology is constructed once below, after
                    // all model and instance parameters have been applied, so
                    // explicit RD/RS precedence, RSH squares, multiplicity,
                    // and noise temperature share one canonical path.
                    let drain = drain_external;
                    let source = source_external;

                    let mut mosfet = match resolved_mos_type {
                        crate::netlist::MosType::Nmos => crate::device::Mosfet::new_nmos(
                            element.name.clone(),
                            drain,
                            gate,
                            source,
                            bulk,
                        ),
                        crate::netlist::MosType::Pmos => crate::device::Mosfet::new_pmos(
                            element.name.clone(),
                            drain,
                            gate,
                            source,
                            bulk,
                        ),
                    };
                    use crate::config::{ClassicMosModel, NonlinearPolicy};
                    // The input dialect can select different device identities for
                    // higher levels. For MOS1/2/3 it cannot change the equations.
                    let law = if matches!(level, 1..=3) {
                        self.config.classic_mos_model
                    } else {
                        match self.config.spice_dialect {
                            SpiceDialect::Xyce => ClassicMosModel::Xyce,
                            SpiceDialect::Ngspice => ClassicMosModel::Spice3,
                            SpiceDialect::BestAvailable => ClassicMosModel::Native,
                        }
                    };
                    mosfet.set_body_junction_model(match law {
                        ClassicMosModel::Native => MosBodyJunctionModel::Qspice,
                        ClassicMosModel::Spice3 => MosBodyJunctionModel::NgspiceReverseClamp,
                        ClassicMosModel::Xyce => MosBodyJunctionModel::XyceClassicLinearizedReverse,
                    });
                    let xyce_newton =
                        self.config.resolved_numerical_policy().nonlinear == NonlinearPolicy::Xyce;
                    mosfet.set_ngspice_dialect(!xyce_newton);
                    mosfet.set_physical_constants(crate::constants::PhysicalConstants::CODATA_2018);
                    mosfet.set_fixed_intrinsic_density(law == ClassicMosModel::Native);
                    mosfet.set_level2_vbin_cutoff(law == ClassicMosModel::Spice3);
                    mosfet.set_xyce_initial_fix(xyce_newton);
                    mosfet.set_voltage_limiting_enabled(self.config.device_voltage_limiting);
                    // Diffusion squares the instance does not name. QSPICE
                    // and LTspice give a level 1-3 MOSFET none, so RSH alone
                    // adds no series resistance, where ngspice (mos1set.c:130)
                    // and Xyce (N_DEV_MOSFET1.C:93) give one. LTspice and
                    // ngspice give MOS6 none and Xyce one. BSIM1, BSIM2 and
                    // level 9 keep one, as ngspice and LTspice (BSIM1, BSIM2)
                    // give them.
                    let unnamed_squares_are_zero = match level {
                        1..=3 => self.config.spice_dialect == SpiceDialect::BestAvailable,
                        6 => self.config.spice_dialect != SpiceDialect::Xyce,
                        _ => false,
                    };
                    if unnamed_squares_are_zero {
                        mosfet.nrd = 0.0;
                        mosfet.nrs = 0.0;
                    }
                    // QSPICE and LTspice shunt a level 1-3 channel with GMIN;
                    // ngspice and Xyce load GMIN on the junctions alone.
                    mosfet.set_channel_gmin_enabled(law == ClassicMosModel::Native);

                    // Device temperature: instance TEMP is absolute (C),
                    // DTEMP offsets the circuit temperature; model TNOM
                    // (or .options tnom) anchors the scaling and the NSUB
                    // preprocessing.
                    let tnom_k = params_map
                        .as_ref()
                        .and_then(|params| params.get("TNOM").copied())
                        .filter(|v| v.is_finite())
                        .map(crate::constants::celsius_to_kelvin)
                        .unwrap_or_else(|| {
                            crate::constants::celsius_to_kelvin(
                                netlist.options.tnom.unwrap_or(27.0),
                            )
                        });

                    // Look up model and apply parameters including LEVEL
                    if let Some(params_map) = params_map.as_ref() {
                        mosfet = mosfet.with_level(level);

                        // Apply all model parameters (VTO, KP, GAMMA, KC, NC, etc.)
                        mosfet = mosfet.with_params_at_tnom(params_map, tnom_k);
                    }

                    warn_unknown_instance_params(
                        &element.name,
                        instance_params,
                        CLASSIC_MOS_INSTANCE_PARAMS,
                    );
                    for (name, value) in instance_params {
                        if ["M", "MULT", "NF"]
                            .iter()
                            .any(|label| name.eq_ignore_ascii_case(label))
                            && (!value.is_finite() || *value <= 0.0)
                        {
                            return Err(SimulationError::Circuit(format!(
                                "MOSFET '{}' requires {name} to be finite and positive, got {value}",
                                element.name
                            )));
                        }
                    }
                    mosfet = mosfet.with_instance_params(instance_params);
                    if !mosfet.multiplicity.is_finite() || mosfet.multiplicity <= 0.0 {
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}' requires the resolved M*NF product to be finite and positive",
                            element.name
                        )));
                    }

                    let (temp_k, explicit_temp_k, _) = junction_temperature(
                        "MOSFET",
                        &element.name,
                        instance_params,
                        self.config.temperature,
                        &["DTEMP"],
                    )?;
                    mosfet.set_temperature(temp_k, tnom_k);
                    if level == 1 {
                        validate_resolved_level1_mos(&mosfet, model)?;
                    } else if let Some(reason) = mosfet.resolved_parameter_error() {
                        return Err(SimulationError::Circuit(format!(
                            "MOSFET '{}' model '{model}': {reason}",
                            element.name
                        )));
                    }

                    // The physical source temperature is the resolved
                    // instance temperature. TNOM only anchors model-parameter
                    // scaling and must not heat an explicit TEMP a second time.
                    mosfet.set_noise_absolute_temperature(explicit_temp_k);
                    mosfet.noise_temperature_offset = if explicit_temp_k.is_some() {
                        0.0
                    } else {
                        temp_k - self.config.temperature
                    };

                    // Drain/source ohmic resistances, matching the canonical
                    // prime-node topology used by mos1temp.c and the legacy
                    // BSIM1/BSIM2 b1temp.c/b2temp.c paths: RD (or RS) when
                    // given, else RSH times the diffusion squares. ngspice
                    // stamps the conductance at internal prime nodes scaled
                    // by the multiplicity; the explicit resistor uses the
                    // reciprocal equivalent R/m, and the repointed device
                    // terminals make junction noise and limiting act at the
                    // true internal nodes. BSIM1/BSIM2 default NRD/NRS to one
                    // and therefore participate in this path as well.
                    let series_resistance = |label: &str, explicit: Value, squares: Value| {
                        // Xyce selects a nonzero RD/RS; Berkeley selects
                        // an authored RD/RS, including zero (mos1temp.c).
                        let given = explicit != 0.0
                            || (self.config.spice_dialect != SpiceDialect::Xyce
                                && params_map
                                    .as_ref()
                                    .is_some_and(|params| params.contains_key(label)));
                        let (resistance, scale) = if given {
                            (explicit, 1.0)
                        } else {
                            (mosfet.rsh, squares)
                        };
                        advanced_mos::scaled_mos_series_resistance(resistance, scale, mosfet.multiplicity)
                            .ok_or_else(|| SimulationError::Circuit(format!(
                                "MOSFET '{}' model '{model}': resolved {label} series resistance and conductance must be finite and positive",
                                element.name
                            )))
                    };
                    let drain_r = series_resistance("RD", mosfet.rd_model, mosfet.nrd)?;
                    let source_r = series_resistance("RS", mosfet.rs_model, mosfet.nrs)?;
                    if drain_r > 0.0 {
                        let dint_name = format!("{}.__dint", element.name);
                        let dint = circuit.get_or_create_node(&dint_name);
                        let rd_name = format!("{}.__rd", element.name);
                        circuit.resistors.add_device_series(
                            &element.name,
                            rd_name,
                            drain,
                            dint,
                            drain_r,
                        );
                        mosfet.node_drain = dint;
                        if let Some(temp_k) = mosfet.noise_absolute_temperature() {
                            circuit.set_last_resistor_absolute_noise_temperature(temp_k);
                        } else if mosfet.noise_temperature_offset != 0.0 {
                            circuit.set_last_resistor_noise_temperature_offset(
                                mosfet.noise_temperature_offset,
                            );
                        }
                    }
                    if source_r > 0.0 {
                        let sint_name = format!("{}.__sint", element.name);
                        let sint = circuit.get_or_create_node(&sint_name);
                        let rs_name = format!("{}.__rs", element.name);
                        circuit.resistors.add_device_series(
                            &element.name,
                            rs_name,
                            source,
                            sint,
                            source_r,
                        );
                        mosfet.node_source = sint;
                        if let Some(temp_k) = mosfet.noise_absolute_temperature() {
                            circuit.set_last_resistor_absolute_noise_temperature(temp_k);
                        } else if mosfet.noise_temperature_offset != 0.0 {
                            circuit.set_last_resistor_noise_temperature_offset(
                                mosfet.noise_temperature_offset,
                            );
                        }
                    }

                    circuit.mosfets.add(mosfet);
                }
                ElementKind::Jfet {
                    model,
                    jfet_type: _jfet_type,
                    instance_params,
                    ..
                } => {
                    let drain = circuit.get_or_create_node(&element.nodes[0]);
                    let gate = circuit.get_or_create_node(&element.nodes[1]);
                    let source = circuit.get_or_create_node(&element.nodes[2]);

                    // Resolve NJF/PJF from model card when available.
                    let model_def = netlist.exact_model(model);
                    let generic_model = model_def
                        .is_none()
                        .then(|| {
                            generic_model_card(model).filter(|card| {
                                card.model_type.eq_ignore_ascii_case("NJF")
                                    || card.model_type.eq_ignore_ascii_case("PJF")
                            })
                        })
                        .flatten();
                    model_safety::record(
                        &mut circuit,
                        &element.name,
                        model,
                        model_def,
                        generic_model,
                    );
                    let model_order = netlist.exact_card(model).unwrap_or(usize::MAX);
                    let resolved_jfet_type = if let Some(device_model) = model_def {
                        resolve_jfet_type_from_model(&device_model.model_type).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "JFET '{}' references model '{}' with incompatible type '{}'; expected NJF or PJF",
                                element.name, model, device_model.model_type
                            ))
                        })?
                    } else if let Some(card) = generic_model {
                        resolve_jfet_type_from_model(&card.model_type)
                            .expect("generic JFET type was filtered above")
                    } else {
                        return Err(SimulationError::Circuit(format!(
                            "JFET '{}' references unknown model '{}'",
                            element.name, model
                        )));
                    };

                    let mut jfet = match resolved_jfet_type {
                        crate::netlist::JfetType::Njf => {
                            crate::device::Jfet::njf(&element.name, drain, gate, source)
                        }
                        crate::netlist::JfetType::Pjf => {
                            crate::device::Jfet::pjf(&element.name, drain, gate, source)
                        }
                    };

                    let resolved_model = resolve_native_model_card(
                        netlist,
                        model_def,
                        instance_params,
                        self.config.temperature,
                    )?;
                    let model_def = resolved_model.as_deref();

                    // Look up model and apply parameters
                    if let Some(device_model) = model_def {
                        let params_map = model_params_upper_map(&device_model.params);
                        let level = checked_integer_model_level(
                            "JFET",
                            &element.name,
                            model,
                            &params_map,
                            &device_model.expr_params,
                            &device_model.string_params,
                        )?;
                        if let Some(level) = level
                            && !matches!(level, 1 | 2)
                        {
                            return Err(SimulationError::Circuit(format!(
                                "JFET '{}' model '{}' requests unsupported LEVEL={level}; supported native JFET levels are legacy LEVEL=1/no LEVEL and ngspice/Xyce LEVEL=2",
                                element.name, model
                            )));
                        }
                        if level == Some(2) {
                            jfet = match self.config.resolved_jfet_level2_model() {
                                JfetLevel2Model::DialectDefault => unreachable!(
                                    "resolved_jfet_level2_model must return a concrete selector"
                                ),
                                JfetLevel2Model::ParkerSkellern => jfet.enable_jfet2_model(),
                                JfetLevel2Model::XyceModifiedShockley => {
                                    jfet.enable_xyce_jfet2_model()
                                }
                            };
                        } else if self.config.spice_dialect == SpiceDialect::Xyce {
                            jfet = jfet.enable_xyce_jfet1_model();
                        }
                        jfet.params.tnom = netlist.options.tnom.unwrap_or(27.0) + 273.15;
                        jfet = jfet.with_model_params(&params_map);
                        // The default dialect scales a level-1 gate by
                        // QSPICE's temperature law, which reads none of
                        // ngspice's EG, TCV and BEX.
                        if self.config.spice_dialect == SpiceDialect::BestAvailable
                            && jfet.params.channel_model == JfetChannelModel::ShichmanHodges
                        {
                            for name in ["EG", "TCV", "BEX"] {
                                if params_map.contains_key(name) {
                                    let line = format!(
                                        "Ignoring model parameter \"{name}\" of JFET model {model}, which QSPICE does not read."
                                    );
                                    if crate::log_scope::first_saying(&line) {
                                        log::warn!("{line}");
                                    }
                                }
                            }
                        }
                    } else if let Some(card) = generic_model {
                        jfet.params.tnom = netlist.options.tnom.unwrap_or(27.0) + 273.15;
                        jfet = jfet.with_model_params(&card.params);
                    }
                    validate_junction_scale(&element.name, instance_params, &["W", "L", "NF"])?;
                    let (_, explicit_temp_k, _) = junction_temperature(
                        "JFET",
                        &element.name,
                        instance_params,
                        self.config.temperature,
                        &["DTEMP"],
                    )?;
                    warn_unknown_instance_params(
                        &element.name,
                        instance_params,
                        FET_INSTANCE_PARAMS,
                    );
                    jfet = jfet.with_instance_params(instance_params);
                    validate_fet_scale(&jfet, instance_params)?;
                    jfet.set_noise_absolute_temperature(explicit_temp_k);
                    jfet.set_analysis_temperature(self.config.temperature);
                    jfet.set_model_order(model_order);

                    // jfetnoi.c heats the thermal sources by the instance
                    // offset; resolve it once for the channel source and the
                    // externalized resistors below.
                    jfet.noise_dtemp = if explicit_temp_k.is_some() {
                        0.0
                    } else {
                        jfet.noise_temperature_offset(
                            self.config.temperature,
                            netlist.options.tnom.unwrap_or(27.0),
                        )
                    };

                    // Realistic extrinsic JFET series resistances (RD/RS) are modeled by
                    // inserting explicit linear resistors and connecting the intrinsic JFET
                    // to generated internal drain/source nodes.
                    // ngspice stamps model RD/RS as conductance scaled by the
                    // instance area/multiplicity. Explicit resistors therefore
                    // use the reciprocal equivalent, R / scale.
                    let resistance_scale = jfet_extrinsic_resistance_scale(&jfet);
                    let rd = scaled_extrinsic_resistance(jfet.params.rd, resistance_scale);
                    let rs = scaled_extrinsic_resistance(jfet.params.rs, resistance_scale);

                    if rd > 0.0 {
                        let dint_name = format!("{}.__dint", element.name);
                        let dint = circuit.get_or_create_node(&dint_name);
                        let rd_name = format!("{}.__rd", element.name);
                        circuit.resistors.add_device_series(
                            &element.name,
                            rd_name,
                            drain,
                            dint,
                            rd,
                        );
                        jfet.externalize_drain_resistance(dint, rd);
                        if let Some(temp_k) = jfet.noise_absolute_temperature() {
                            circuit.set_last_resistor_absolute_noise_temperature(temp_k);
                        } else if jfet.noise_dtemp != 0.0 {
                            circuit.set_last_resistor_noise_temperature_offset(jfet.noise_dtemp);
                        }
                    }
                    if rs > 0.0 {
                        let sint_name = format!("{}.__sint", element.name);
                        let sint = circuit.get_or_create_node(&sint_name);
                        let rs_name = format!("{}.__rs", element.name);
                        circuit.resistors.add_device_series(
                            &element.name,
                            rs_name,
                            source,
                            sint,
                            rs,
                        );
                        jfet.externalize_source_resistance(sint, rs);
                        if let Some(temp_k) = jfet.noise_absolute_temperature() {
                            circuit.set_last_resistor_absolute_noise_temperature(temp_k);
                        } else if jfet.noise_dtemp != 0.0 {
                            circuit.set_last_resistor_noise_temperature_offset(jfet.noise_dtemp);
                        }
                    }

                    circuit.jfets.push(jfet);
                }
                ElementKind::NPort { .. } => {
                    let lines_before = circuit.tlines.len();
                    let time_domain =
                        transient_stop_time.is_some() || nport::TimeDomainBuild::active();
                    if let Some(network) = translated_networks.remove(&element.name) {
                        nport::build_closed_form(
                            &mut circuit,
                            element,
                            network,
                            time_domain,
                            abort,
                        )?;
                    } else {
                        nport::build_nport(
                            &mut circuit,
                            netlist,
                            element,
                            &self.config.resource_limits,
                            time_domain,
                            self.team_size(),
                            abort,
                        )?;
                    }
                    // The delay lines of its realisation take arrivals as
                    // any lossless line does, and no step past their delay.
                    for index in lines_before..circuit.tlines.len() {
                        if circuit.tlines[index].supports_sided_history_events() {
                            circuit.tlines[index].set_arrival_tolerances(
                                self.voltage_reltol(),
                                self.voltage_abstol(),
                            );
                            let delay = circuit.tlines[index].delay();
                            circuit.tighten_transient_max_step_hint(delay);
                        }
                    }
                }
                ElementKind::XyceMemristor {
                    model,
                    instance_params,
                    deferred_params,
                } => {
                    if !deferred_params.is_empty() {
                        return Err(SimulationError::Circuit(format!(
                            "Xyce memristor '{}' retains unresolved instance parameter expression(s) after flattening",
                            element.name
                        )));
                    }
                    let model_def = netlist.exact_model(model).ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Xyce memristor '{}' references unknown model '{}'",
                            element.name, model
                        ))
                    })?;
                    let family = resolve_native_xyce_memristor_family_with_context(
                        netlist,
                        model_def,
                        &element.name,
                        model,
                        self.config.temperature,
                    )?;
                    let device = if family == NativeXyceMemristorFamily::Pem {
                        let model_key = model.to_ascii_uppercase();
                        if let Some(shared) = xyce_pem_models.get(&model_key) {
                            let instance =
                                xyce_pem_instance_params(&element.name, instance_params)?;
                            crate::device::XycePemMemristor::new(
                                *shared.model(),
                                instance,
                                shared.positive_table().clone(),
                                shared.negative_table().clone(),
                            )
                            .map(crate::device::XyceMemristor::Pem)
                            .map_err(|error| {
                                SimulationError::Circuit(format!(
                                    "PEM memristor '{}' model '{}': {error}",
                                    element.name, model
                                ))
                            })?
                        } else {
                            let device = build_xyce_pem_memristor(
                                netlist,
                                model_def,
                                &element.name,
                                model,
                                instance_params,
                                self.config.temperature,
                            )?;
                            xyce_pem_models.insert(model_key, device.clone());
                            crate::device::XyceMemristor::Pem(device)
                        }
                    } else {
                        build_xyce_team_memristor(
                            netlist,
                            model_def,
                            &element.name,
                            model,
                            instance_params,
                            self.config.temperature,
                        )
                        .map(crate::device::XyceMemristor::Team)?
                    };
                    let node_pos = circuit.get_or_create_node(&element.nodes[0]);
                    let node_neg = circuit.get_or_create_node(&element.nodes[1]);
                    let node_x = circuit.get_or_create_node(&format!("{}_X", element.name));

                    // Qx=x is exactly a unit capacitor from the hidden state
                    // unknown to ground. Reusing the canonical capacitor
                    // pipeline gives every native Xyce memristor family the
                    // engine's accepted-step history,
                    // variable-step BE/Trap/Gear companions, LTE control, and
                    // checkpoint behavior without a second integration stack.
                    circuit.capacitors.add_internal(
                        format!("__RSPICE_XYCE_MEMRISTOR_Q!{}", element.name),
                        node_x,
                        0,
                        1.0,
                    );
                    circuit.non_electrical_state_nodes.insert(node_x);
                    let resistance_noise = match &device {
                        crate::device::XyceMemristor::Team(team) => {
                            Some(crate::device::XyceTeamResistanceNoiseRuntime::new(
                                *team.resistance_noise(),
                                &element.name,
                            ))
                        }
                        crate::device::XyceMemristor::Pem(_) => None,
                    };
                    circuit
                        .xyce_memristors
                        .push(crate::circuit::XyceMemristorBinding {
                            name: element.name.clone(),
                            node_pos,
                            node_neg,
                            node_x,
                            device,
                            resistance_noise,
                            resistance_store: 0.0,
                        });
                }
                // MESFET (GaAs FET) families share the JFET device container,
                // with model selection below preserving the ngspice equations.
                ElementKind::Mesfet {
                    model,
                    mesfet_type: _mesfet_type,
                    instance_params,
                    ..
                } => {
                    // Resolve NMF/PMF from model card when available.
                    let model_def = netlist.exact_model(model);
                    let igbt_card = resolve_native_model_card(
                        netlist,
                        model_def,
                        instance_params,
                        self.config.temperature,
                    )?;
                    if igbt::build_if_igbt(
                        &mut circuit,
                        element,
                        igbt_card.as_deref(),
                        instance_params,
                        self.config.temperature,
                        nominal_temperature,
                    )? {
                        continue;
                    }
                    let drain = circuit.get_or_create_node(&element.nodes[0]);
                    let gate = circuit.get_or_create_node(&element.nodes[1]);
                    let source = circuit.get_or_create_node(&element.nodes[2]);
                    let generic_model = model_def
                        .is_none()
                        .then(|| {
                            generic_model_card(model).filter(|card| {
                                resolve_mesfet_type_from_model(&card.model_type).is_some()
                            })
                        })
                        .flatten();
                    model_safety::record(
                        &mut circuit,
                        &element.name,
                        model,
                        model_def,
                        generic_model,
                    );
                    let model_order = netlist.exact_card(model).unwrap_or(usize::MAX);
                    let resolved_model = resolve_native_model_card(
                        netlist,
                        model_def,
                        instance_params,
                        self.config.temperature,
                    )?;
                    let model_def = resolved_model.as_deref();

                    let params_map = model_def
                        .map(|device_model| model_params_upper_map(&device_model.params))
                        .or_else(|| generic_model.map(|card| card.params.clone()));
                    let mesfet_level = match (params_map.as_ref(), model_def) {
                        (Some(params), Some(device_model)) => checked_integer_model_level(
                            "MESFET",
                            &element.name,
                            model,
                            params,
                            &device_model.expr_params,
                            &device_model.string_params,
                        )?,
                        // A generic card is handed out already reduced to
                        // finite numeric parameters, so it defers nothing and
                        // its LEVEL is read under the same rule as a deck
                        // card's. Reading it here rather than defaulting is
                        // what keeps a generic card from binding to a
                        // different device than the same text spelled out.
                        (Some(params), None) => checked_integer_model_level(
                            "MESFET",
                            &element.name,
                            model,
                            params,
                            &[],
                            &[],
                        )?,
                        _ => None,
                    };
                    if let Some(level) = mesfet_level
                        && !matches!(level, 0..=6)
                    {
                        return Err(SimulationError::Circuit(format!(
                            "MESFET '{}' model '{}' requests unsupported LEVEL={level}; \
                             supported native MESFET/HFET levels are no LEVEL/LEVEL=0/1 \
                             (legacy MESFET), LEVEL=2/3/4 (MESA), LEVEL=5 (HFET1), \
                             and LEVEL=6 (HFET2)",
                            element.name, model
                        )));
                    }
                    // ngspice selects the HFET-family equations either by the
                    // NHFET/PHFET model type or by NMF/PMF with LEVEL=5/6
                    // (the z-device level map: 1 = MES, 2-4 = MESA,
                    // 5 = HFET1, 6 = HFET2).
                    let card_is_hfet_level =
                        mesfet_level.is_some_and(|level| matches!(level, 5 | 6));
                    let card_model_type = model_def
                        .map(|device_model| device_model.model_type.as_str())
                        .or_else(|| generic_model.map(|card| card.model_type.as_str()));
                    let use_hfet_defaults = card_model_type
                        .map(|model_type| {
                            model_type.eq_ignore_ascii_case("NHFET")
                                || model_type.eq_ignore_ascii_case("PHFET")
                        })
                        .unwrap_or_else(|| {
                            model.eq_ignore_ascii_case("NHFET")
                                || model.eq_ignore_ascii_case("PHFET")
                        })
                        || card_is_hfet_level;
                    let resolved_mesfet_type = if let Some(device_model) = model_def {
                        resolve_mesfet_type_from_model(&device_model.model_type).ok_or_else(|| {
                            SimulationError::Circuit(format!(
                                "MESFET '{}' references model '{}' with incompatible type '{}'; expected NMF, PMF, NHFET, or PHFET",
                                element.name, model, device_model.model_type
                            ))
                        })?
                    } else if let Some(card) = generic_model {
                        resolve_mesfet_type_from_model(&card.model_type)
                            .expect("generic MESFET type was filtered above")
                    } else if model.eq_ignore_ascii_case("NHFET") {
                        crate::netlist::MesfetType::Nmf
                    } else if model.eq_ignore_ascii_case("PHFET") {
                        crate::netlist::MesfetType::Pmf
                    } else {
                        return Err(SimulationError::Circuit(format!(
                            "MESFET '{}' references unknown model '{}'",
                            element.name, model
                        )));
                    };

                    let jfet_base = match resolved_mesfet_type {
                        crate::netlist::MesfetType::Nmf => {
                            crate::device::Jfet::njf(&element.name, drain, gate, source)
                        }
                        crate::netlist::MesfetType::Pmf => {
                            crate::device::Jfet::pjf(&element.name, drain, gate, source)
                        }
                    };
                    let mut jfet = if use_hfet_defaults {
                        jfet_base.enable_hfet_model()
                    } else if mesfet_level.is_some_and(|level| matches!(level, 2..=4)) {
                        jfet_base.enable_mesa_model()
                    } else {
                        jfet_base.enable_legacy_mesfet_model()
                    };

                    // MESA and HFET thermal coefficients refer to the deck's
                    // nominal temperature unless a model TNOM overrides it.
                    if jfet.params.hfet_level >= 2 {
                        jfet.params.tnom = crate::constants::celsius_to_kelvin(nominal_temperature);
                    }
                    if let Some(params_map) = params_map.as_ref() {
                        jfet = jfet.with_model_params(params_map);
                    }
                    validate_junction_scale(&element.name, instance_params, &["W", "L", "NF"])?;
                    let (_, explicit_temp_k, _) = junction_temperature(
                        "MESFET",
                        &element.name,
                        instance_params,
                        self.config.temperature,
                        &["DTEMP"],
                    )?;
                    warn_unknown_instance_params(
                        &element.name,
                        instance_params,
                        FET_INSTANCE_PARAMS,
                    );
                    jfet = jfet.with_instance_params(instance_params);
                    validate_fet_scale(&jfet, instance_params)?;
                    jfet.set_analysis_temperature(self.config.temperature);
                    let [rd, rs, rg, ri, rf] = jfet.mesfet_series_terms().ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Instance '{}' has invalid MESFET resistance or thermal parameters (RG/RI/RF, RTC1/RTC2, TMU, TETA0, TLAMBDA)",
                            element.name
                        ))
                    })?;
                    jfet.set_noise_absolute_temperature(rs.1.or(explicit_temp_k));
                    jfet.set_model_order(model_order);

                    // jfetnoi.c heats the thermal sources by the instance
                    // offset; resolve it once for the channel source and the
                    // externalized resistors below.
                    jfet.noise_dtemp = if explicit_temp_k.is_some() {
                        0.0
                    } else {
                        jfet.noise_temperature_offset(
                            self.config.temperature,
                            netlist.options.tnom.unwrap_or(27.0),
                        )
                    };

                    // ngspice stamps model RD/RS as conductance scaled by the
                    // instance area/multiplicity. Explicit resistors therefore
                    // use the reciprocal equivalent, R / scale.
                    let resistance_scale = jfet_extrinsic_resistance_scale(&jfet);
                    let offset = jfet.noise_dtemp;
                    let mut series =
                        |suffix: &str, node, (nominal, temp): (Value, Option<Value>)| {
                            if nominal == 0.0 {
                                return Ok(None);
                            }
                            let r = scaled_extrinsic_resistance(nominal, resistance_scale);
                            if !r.is_finite() || !r.recip().is_finite() {
                                return Err(SimulationError::Circuit(format!(
                                    "Instance '{}' requires a finite positive scaled R{suffix} and conductance",
                                    element.name
                                )));
                            }
                            let internal = circuit
                                .get_or_create_node(&format!("{}.__{suffix}int", element.name));
                            circuit.resistors.add_device_series(
                                &element.name,
                                format!("{}.__r{suffix}", element.name),
                                node,
                                internal,
                                r,
                            );
                            if let Some(temp_k) = temp.or(explicit_temp_k) {
                                circuit.set_last_resistor_absolute_noise_temperature(temp_k);
                            } else if offset != 0.0 {
                                circuit.set_last_resistor_noise_temperature_offset(offset);
                            }
                            Ok(Some((internal, r)))
                        };
                    if let Some((dint, rd)) = series("d", drain, rd)? {
                        jfet.externalize_drain_resistance(dint, rd);
                    }
                    if let Some((sint, rs)) = series("s", source, rs)? {
                        jfet.externalize_source_resistance(sint, rs);
                    }
                    if let Some((gint, rg)) = series("g", gate, rg)? {
                        jfet.externalize_gate_resistance(gint, rg);
                    }
                    jfet.set_gate_charge_nodes([
                        series("i", jfet.source, ri)?.map(|(node, _)| node),
                        series("f", jfet.drain, rf)?.map(|(node, _)| node),
                    ]);

                    circuit.jfets.push(jfet);
                }
                // Controlled sources
                ElementKind::Vcvs {
                    gain,
                    control_nodes,
                    ..
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let cp = circuit.get_or_create_node(&control_nodes.0);
                    let cn = circuit.get_or_create_node(&control_nodes.1);
                    let branch = circuit.allocate_branch_named(&element.name);
                    circuit.vcvs.add(
                        element.name.clone(),
                        VoltageControlledNodes {
                            node_pos: np,
                            node_neg: nn,
                            ctrl_pos: cp,
                            ctrl_neg: cn,
                        },
                        branch,
                        *gain,
                    );
                }
                ElementKind::Vccs {
                    transconductance,
                    multiplicity,
                    control_nodes,
                    ..
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let cp = circuit.get_or_create_node(&control_nodes.0);
                    let cn = circuit.get_or_create_node(&control_nodes.1);
                    let xyce_source_semantics = self.config.spice_dialect == SpiceDialect::Xyce
                        || netlist.params.expression_dialect()
                            == crate::config::ExpressionDialect::Xyce;
                    let multiplicity = resolved_source_multiplicity(
                        &element.name,
                        multiplicity,
                        xyce_source_semantics,
                    )?;
                    circuit.vccs.add(
                        element.name.clone(),
                        VoltageControlledNodes {
                            node_pos: np,
                            node_neg: nn,
                            ctrl_pos: cp,
                            ctrl_neg: cn,
                        },
                        *transconductance * multiplicity,
                    );
                }
                ElementKind::Cccs {
                    gain,
                    control_element,
                    ..
                } => {
                    // CCCS needs the branch of a controlling voltage source
                    // Register for deferred resolution after all elements are added
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let cccs_idx = circuit.cccs.len();
                    // Add with placeholder branch (will be resolved later)
                    circuit.cccs.add(element.name.clone(), np, nn, 0, *gain);
                    circuit.add_cccs_pending(cccs_idx, control_element.clone());
                }
                ElementKind::Ccvs {
                    transresistance,
                    control_element,
                    ..
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let branch = circuit.allocate_branch_named(&element.name);
                    let ccvs_idx = circuit.ccvs.len();
                    // Add with placeholder control branch (will be resolved later)
                    circuit
                        .ccvs
                        .add(element.name.clone(), np, nn, branch, 0, *transresistance);
                    circuit.add_ccvs_pending(ccvs_idx, control_element.clone());
                }
                // Behavioral sources
                ElementKind::BehavioralVoltage {
                    expression,
                    tc1,
                    tc2,
                    multiplicity,
                    jacobian,
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let branch = circuit.allocate_branch_named(&element.name);
                    // A translated code model's tree is built in code, with no
                    // temperature coefficient and a single copy.
                    let translated = translated_expressions.remove(&element.name);
                    let mut bvs = if let Some(tree) = translated {
                        crate::device::BehavioralVoltageSource::from_expression(
                            element.name.clone(),
                            np,
                            nn,
                            branch,
                            tree,
                        )
                    } else {
                        let prepared_expression = prepare_temperature_scaled_behavioral_expression(
                            expression,
                            &netlist.params,
                            self.config.temperature,
                            netlist.options.tnom.unwrap_or(27.0),
                            *tc1,
                            *tc2,
                        )
                        .map_err(|e| {
                            SimulationError::Circuit(format!(
                                "Behavioral source '{}': {}",
                                element.name, e
                            ))
                        })?;
                        let xyce_source_semantics = self.config.spice_dialect == SpiceDialect::Xyce
                            || netlist.params.expression_dialect()
                                == crate::config::ExpressionDialect::Xyce;
                        let multiplicity = resolved_source_multiplicity(
                            &element.name,
                            multiplicity,
                            xyce_source_semantics,
                        )?;
                        let prepared_expression = if xyce_source_semantics {
                            prepared_expression
                        } else {
                            scale_behavioral_expression(prepared_expression, multiplicity)
                        };
                        crate::device::BehavioralVoltageSource::new_with_source_path_and_limits(
                            element.name.clone(),
                            np,
                            nn,
                            branch,
                            &prepared_expression,
                            netlist.source_path.as_deref(),
                            self.config.resource_limits,
                        )
                        .map_err(SimulationError::Circuit)?
                    };
                    bvs.set_temperature(crate::constants::kelvin_to_celsius(
                        self.config.temperature,
                    ));
                    bvs.set_gmin(self.config.convergence_config.junction_gmin_target);
                    bvs.set_expression_dialect(netlist.params.expression_dialect());
                    bvs.validate_phases().map_err(SimulationError::Circuit)?;
                    bvs.set_jacobian(*jacobian);
                    circuit.behavioral_sources.add_voltage(bvs);
                }
                ElementKind::BehavioralCurrent {
                    expression,
                    tc1,
                    tc2,
                    multiplicity,
                    jacobian,
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let translated = translated_expressions.remove(&element.name);
                    let mut bcs = if let Some(tree) = translated {
                        crate::device::BehavioralCurrentSource::from_expression(
                            element.name.clone(),
                            np,
                            nn,
                            tree,
                        )
                    } else {
                        let prepared_expression = prepare_temperature_scaled_behavioral_expression(
                            expression,
                            &netlist.params,
                            self.config.temperature,
                            netlist.options.tnom.unwrap_or(27.0),
                            *tc1,
                            *tc2,
                        )
                        .map_err(|e| {
                            SimulationError::Circuit(format!(
                                "Behavioral source '{}': {}",
                                element.name, e
                            ))
                        })?;
                        let xyce_source_semantics = self.config.spice_dialect == SpiceDialect::Xyce
                            || netlist.params.expression_dialect()
                                == crate::config::ExpressionDialect::Xyce;
                        let multiplicity = resolved_source_multiplicity(
                            &element.name,
                            multiplicity,
                            xyce_source_semantics,
                        )?;
                        let prepared_expression =
                            scale_behavioral_expression(prepared_expression, multiplicity);
                        crate::device::BehavioralCurrentSource::new_with_source_path_and_limits(
                            element.name.clone(),
                            np,
                            nn,
                            &prepared_expression,
                            netlist.source_path.as_deref(),
                            self.config.resource_limits,
                        )
                        .map_err(SimulationError::Circuit)?
                    };
                    bcs.set_temperature(crate::constants::kelvin_to_celsius(
                        self.config.temperature,
                    ));
                    bcs.set_gmin(self.config.convergence_config.junction_gmin_target);
                    bcs.set_expression_dialect(netlist.params.expression_dialect());
                    bcs.validate_phases().map_err(SimulationError::Circuit)?;
                    bcs.set_jacobian(*jacobian);
                    circuit.behavioral_sources.add_current(bcs);
                }
                // Flattened tree leaves external subcircuit-backed devices here
                // (for example, Verilog-A model instances).
                ElementKind::Subcircuit {
                    subckt_name,
                    params,
                } => {
                    #[cfg(not(feature = "veriloga-builtins-base"))]
                    let _ = params;

                    #[cfg(feature = "veriloga")]
                    {
                        if let Some(binding) =
                            veriloga_models.get(&normalize_model_key(subckt_name))
                        {
                            let entry = binding.model.as_ref().ok_or_else(|| {
                                refuse_veriloga_instance(
                                    &element.name,
                                    subckt_name,
                                    crate::ElaborationErrorKind::ModuleNotSelected,
                                    "this name is claimed by more than one Verilog-A artifact; assign distinct explicit aliases in the .VERILOGA includes",
                                )
                            })?;
                            // Parameters can add or remove discrete processes and solver
                            // unknowns. Select the route only after source specialization.
                            let prepared = veriloga_instances::prepare(
                                netlist,
                                element,
                                entry,
                                &mut instance_specializations,
                                self.config.temperature,
                                crate::xspice::verilog::compiler_delay_select(
                                    self.config.hdl.delay_select,
                                ),
                                abort,
                            )?;
                            if let Some(artifact) = prepared.canonical_ir.as_deref() {
                                design_connect_rules
                                    .validate_hierarchical_context(artifact, &element.name)?;
                            }
                            if mixed_modules::try_build_mixed_signal_instance(
                                &mut circuit,
                                element,
                                &prepared,
                                authored_net_names
                                    .get_or_init(|| authored_net_name_set(&flat_elements)),
                                crate::constants::PhysicalConstants::CODATA_2018
                                    .thermal_voltage_per_kelvin,
                                abort,
                            )? {
                                continue;
                            }

                            let model = &prepared.model;
                            // Nets `analog initial` binds to deck nodes are
                            // hidden terminals after the declared ports,
                            // which the card does not name.
                            let aliases = prepared
                                .canonical_ir
                                .as_deref()
                                .map_or(&[][..], |artifact| &artifact.hir.node_aliases[..]);
                            let declared = model.num_terminals.saturating_sub(aliases.len());
                            if element.nodes.len() > declared {
                                return Err(refuse_veriloga_instance(
                                    &element.name,
                                    subckt_name,
                                    crate::ElaborationErrorKind::PortCount,
                                    format!(
                                        "the master declares at most {} terminal(s) and the card connects {}",
                                        declared,
                                        element.nodes.len()
                                    ),
                                ));
                            }

                            let mut node_ids = Vec::with_capacity(model.num_terminals);
                            for node_name in &element.nodes {
                                node_ids.push(if node_name.eq_ignore_ascii_case("0") {
                                    0
                                } else {
                                    circuit.get_or_create_node(node_name)
                                });
                            }
                            let mut unbound_terminals = Vec::new();
                            if !aliases.is_empty() {
                                // A declared port the card leaves out is a net
                                // of the instance's own, as it is without
                                // aliases, but it no longer trails the
                                // terminals: the device is told by index.
                                for terminal in node_ids.len()..declared {
                                    node_ids.push(circuit.get_or_create_node(&format!(
                                        "{}.{}",
                                        element.name, model.terminal_names[terminal]
                                    )));
                                    unbound_terminals.push(terminal);
                                }
                                let (unbound, unresolved) =
                                    hdl_external_paths::bind_alias_terminals(
                                        &mut circuit,
                                        &instance_bodies,
                                        &flat_elements,
                                        &element.name,
                                        declared,
                                        aliases,
                                        &mut node_ids,
                                    );
                                unbound_terminals.extend(unbound);
                                self.record_compiler_diagnostics(&unresolved);
                            }

                            if prepared.canonical_ir.is_none()
                                && model.noise_process_schema >= 1
                                && !model.noise_sources.is_empty()
                            {
                                return Err(refuse_veriloga_instance(
                                    &element.name,
                                    &model.name,
                                    crate::ElaborationErrorKind::CacheCorrupt,
                                    "this grouped-noise model requires canonical IR, and the artifact bound to it carries none",
                                ));
                            }
                            let mut device = crate::device::veriloga::VerilogADevice::try_new_shared_with_environment_and_control(
                                element.name.clone(),
                                std::sync::Arc::clone(model),
                                prepared.canonical_ir.as_ref(),
                                &node_ids,
                                &prepared.overrides,
                                prepared.environment(
                                    circuit.generated_simulation_parameters,
                                    &unbound_terminals,
                                ),
                                &veriloga_cache::VerilogACompileControl { abort },
                            )
                            .map_err(|err| {
                                if matches!(err, rspice_veriloga::vm::VmError::CompilationCancelled) {
                                    return SimulationError::Aborted;
                                }
                                refuse_veriloga_instance(
                                    &element.name,
                                    subckt_name,
                                    veriloga_construction_kind(&err),
                                    match err {
                                        // The refusal names the parameter, its
                                        // value and the range it left.
                                        rspice_veriloga::vm::VmError::ParameterValue(message) => {
                                            message
                                        }
                                        other => other.to_string(),
                                    },
                                )
                            })?;

                            // Allocate global circuit node indices for the
                            // instance's internal nodes and branch currents,
                            // under the module's own names for them. The
                            // internal names live in the canonical artifact,
                            // which the bytecode-only path may not carry; a
                            // count without names falls back to the
                            // positional spelling.
                            let internal_names = veriloga_internal_node_names(
                                prepared.canonical_ir.as_deref(),
                                model.internal_nodes,
                            );
                            let branch_names = veriloga_branch_unknown_names(model);
                            let unconnected_names: Vec<String> = model
                                .terminal_names
                                .iter()
                                .skip(node_ids.len())
                                .map(ToString::to_string)
                                .collect();
                            let names = VerilogAUnknownNames {
                                internal: &internal_names,
                                branches: &branch_names,
                                unconnected: &unconnected_names,
                            };
                            names
                                .check_free(
                                    &element.name,
                                    model.internal_nodes,
                                    model.branch_sources.len(),
                                    authored_net_names
                                        .get_or_init(|| authored_net_name_set(&flat_elements)),
                                    &prepared
                                        .canonical_ir
                                        .as_deref()
                                        .map(|artifact| {
                                            hdl_spice_leaves::design_nets(element, artifact)
                                        })
                                        .unwrap_or_default(),
                                )
                                .map_err(|(kind, detail)| {
                                    refuse_veriloga_instance(
                                        &element.name,
                                        subckt_name,
                                        kind,
                                        detail,
                                    )
                                })?;
                            bind_veriloga_solver_unknowns(
                                &mut circuit,
                                &element.name,
                                &mut device,
                                &names,
                                prepared.canonical_ir.as_deref(),
                            )
                            .map_err(|error| {
                                refuse_veriloga_instance(
                                    &element.name,
                                    subckt_name,
                                    crate::ElaborationErrorKind::Internal,
                                    error,
                                )
                            })?;
                            ground_reference::note_module(
                                &mut circuit,
                                &element.name,
                                prepared.canonical_ir.as_deref(),
                                &device,
                            );
                            instance_modules.insert(
                                element.name.to_ascii_lowercase(),
                                std::sync::Arc::clone(&prepared.model),
                            );
                            if let Some(artifact) = &prepared.canonical_ir {
                                circuit.veriloga_instance_modules.insert(
                                    element.name.to_ascii_lowercase(),
                                    std::sync::Arc::clone(artifact.shared()),
                                );
                            }
                            circuit.add_veriloga_device(device);
                            continue;
                        }
                    }

                    #[cfg(feature = "veriloga-builtins-base")]
                    {
                        if let Some(mut device) = generated_model_routing::try_build_generated_x(
                            &mut circuit,
                            netlist,
                            element,
                            subckt_name,
                            params,
                            self.config.temperature,
                        )? {
                            device
                                .set_voltage_limiting_enabled(self.config.device_voltage_limiting);
                            ground_reference::note_generated(&mut circuit, &device);
                            circuit.add_generated_veriloga_device(device);
                            continue;
                        }
                    }

                    // Every instance-master namespace has now answered: the
                    // deck's own subcircuits during hierarchy expansion, the
                    // Verilog-A artifacts this build resolved, and the
                    // generated catalog above. A master in none of them is the
                    // same authoring mistake a `.va`-free deck makes, so it is
                    // refused with the same typed error rather than a
                    // build-internal one — a `.VERILOGA` include must not cost
                    // a deck its `UndefinedSubcircuit` diagnostic.
                    //
                    // A shipped compact model this build does not compile in
                    // (its feature off, or a build without the catalog) is
                    // no authoring mistake: it is refused by its name.
                    if rspice_core_base::family_features::shipped_compact_model_feature(subckt_name)
                        .is_some()
                    {
                        return Err(crate::ElaborationError::new(
                            crate::ElaborationErrorKind::UnknownModule,
                            format!(
                                "{subckt_name} is a compact model RSpice ships, but this build \
                                 was made without it; a release build includes it"
                            ),
                        )
                        .instance(&element.name)
                        .module(subckt_name)
                        .into());
                    }
                    let mut error = ParseError::UndefinedSubcircuit(Box::new(
                        crate::netlist::UndefinedSubcircuitError {
                            subcircuit_name: subckt_name.clone(),
                            canonical_subcircuit_name: subckt_name.to_ascii_uppercase(),
                            instance_name: element.name.clone(),
                            canonical_instance_name: element.name.to_ascii_uppercase(),
                            // Hierarchy expansion already qualified this
                            // name, so the instance and its path are the
                            // same string here.
                            qualified_instance_name: element.name.clone(),
                        },
                    ));
                    if let Some(place) = netlist.place_of_part(&element.name) {
                        error = ParseError::AtCard(Box::new(crate::netlist::CardError {
                            place,
                            part: element.name.clone(),
                            error,
                        }));
                    }
                    let refusal = map_build_parse_error("subcircuit flattening", error.into());
                    // The modules compiled sources declare are known here,
                    // beyond what the deck's directives name.
                    #[cfg(feature = "veriloga")]
                    let loaded = veriloga_models
                        .values()
                        .filter_map(|binding| binding.model.as_ref())
                        .map(|entry| entry.model.name.as_str());
                    #[cfg(not(feature = "veriloga"))]
                    let loaded = std::iter::empty();
                    return Err(with_intended_master(
                        refusal,
                        subckt_name,
                        deck_master_names(netlist).chain(loaded),
                    ));
                }

                // New element types
                ElementKind::VSwitch {
                    control_pos,
                    control_neg,
                    model,
                    initial_state,
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);
                    let cp = circuit.get_or_create_node(control_pos);
                    let cn = circuit.get_or_create_node(control_neg);

                    // A translation's switch is ideal, undated and noiseless
                    // in every dialect, and has no card.
                    if let Some(switch) = translated_switches.get(&element.name) {
                        let mut sw =
                            crate::device::VoltageSwitch::new(element.name.clone(), np, nn, cp, cn)
                                .with_params(&switch.params("VT", "VH"))
                                .undated();
                        if let Some(state) = initial_state {
                            sw = sw.with_initial_state(map_switch_state(*state));
                        }
                        circuit
                            .noiseless_devices
                            .insert(element.name.to_ascii_uppercase());
                        circuit.vswitches.push(sw);
                        continue;
                    }

                    let model_def = netlist.exact_model(model).ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Voltage-controlled switch '{}' references unknown model '{}'",
                            element.name, model
                        ))
                    })?;
                    // Xyce's single `S` implementation evaluates all three
                    // registered model families through expression-valued
                    // CONTROL. The legacy four-node spelling supplies
                    // V(cp)-V(cn) implicitly. Xyce registers only the exact
                    // SWITCH/VSWITCH/ISWITCH model names; compatibility
                    // aliases remain scoped to the other dialects.
                    let xyce_family = if self.config.spice_dialect == SpiceDialect::Xyce {
                        ensure_model_type(
                            "Generic switch",
                            &element.name,
                            model,
                            model_def,
                            &["SWITCH", "VSWITCH", "ISWITCH"],
                        )?;
                        Some(
                            GenericSwitchModelFamily::exact_xyce_model_type(&model_def.model_type)
                                .expect("ensure_model_type accepted an exact Xyce switch family"),
                        )
                    } else {
                        None
                    };
                    if let Some(family) = xyce_family {
                        validate_switch_model_parameter_names(
                            model_def,
                            "Generic switch",
                            &element.name,
                            model,
                            XYCE_UNIFIED_SWITCH_MODEL_PARAMS,
                        )?;
                        let mut params_map = resolve_supported_model_params_upper_map(
                            netlist,
                            model_def,
                            "Generic switch",
                            &element.name,
                            model,
                            XYCE_UNIFIED_SWITCH_MODEL_PARAMS,
                            self.config.temperature,
                        )?;
                        finalize_generic_switch_family_params(
                            &mut params_map,
                            family,
                            model_def,
                            true,
                        )?;
                        let implicit_control = format!("V({})-V({})", control_pos, control_neg);
                        let mut sw = crate::device::GenericSwitch::new(
                            element.name.clone(),
                            np,
                            nn,
                            &implicit_control,
                        )
                        .map_err(SimulationError::Circuit)?
                        .with_params(&params_map);
                        validate_generic_switch_physical_parameters(&sw, model)?;
                        if sw.program.sdt_count != 0 {
                            return Err(SimulationError::Circuit(format!(
                                "Generic switch '{}' CONTROL does not support stateful SDT expressions",
                                element.name
                            )));
                        }
                        sw.set_expression_context(
                            crate::constants::kelvin_to_celsius(self.config.temperature),
                            self.config.convergence_config.junction_gmin_target,
                            netlist.params.expression_dialect(),
                        );
                        if let Some(state) = initial_state {
                            sw = sw.with_initial_state(map_switch_state(*state));
                        }
                        circuit.generic_switches.push(sw);
                        continue;
                    }
                    ensure_model_type(
                        "Voltage-controlled switch",
                        &element.name,
                        model,
                        model_def,
                        &["SW", "VSWITCH", "VSW"],
                    )?;
                    let mut params_map = resolve_supported_model_params_upper_map(
                        netlist,
                        model_def,
                        "Voltage-controlled switch",
                        &element.name,
                        model,
                        VSWITCH_MODEL_PARAMS,
                        self.config.temperature,
                    )?;
                    insert_default_switch_off_resistance(
                        &mut params_map,
                        self.config.spice_dialect,
                        &model_def.model_type,
                        self.config.convergence_config.junction_gmin_target,
                        &element.name,
                        model,
                    )?;

                    insert_smooth_switch_transition(
                        &mut params_map,
                        self.config.spice_dialect,
                        ["VT", "VH"],
                    );

                    let series_inductance = settle_ltspice_switch_card_params(
                        &mut params_map,
                        self.config.spice_dialect,
                        &element.name,
                        model,
                    )?;
                    let np = match series_inductance {
                        Some(henries) => {
                            let internal =
                                circuit.get_or_create_node(&format!("{}.__lser", element.name));
                            let branch =
                                circuit.allocate_branch_named(&format!("{}.__lser", element.name));
                            circuit.inductors.add(
                                format!("{}.__lser", element.name),
                                np,
                                internal,
                                branch,
                                henries,
                            );
                            let index = circuit.inductors.len() - 1;
                            circuit.inductors.transient_only.insert(index);
                            internal
                        }
                        None => np,
                    };
                    let mut sw = crate::device::VoltageSwitch::new(
                        element.name.clone(),
                        np,
                        nn, // Switch terminals
                        cp,
                        cn, // Control terminals
                    )
                    .with_params(&params_map);
                    sw.blocked_conductance = self.config.convergence_config.junction_gmin_target;
                    validate_voltage_switch_physical_parameters(&sw, model)?;
                    if let Some(state) = initial_state {
                        sw = sw.with_initial_state(map_switch_state(*state));
                    }
                    circuit.vswitches.push(sw);
                }
                ElementKind::ISwitch {
                    control_element,
                    model,
                    initial_state,
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);

                    if let Some(switch) = translated_switches.get(&element.name) {
                        let mut sw = crate::device::CurrentSwitch::new(
                            element.name.clone(),
                            np,
                            nn,
                            control_element.clone(),
                        )
                        .with_params(&switch.params("IT", "IH"))
                        .undated();
                        if let Some(state) = initial_state {
                            sw = sw.with_initial_state(map_switch_state(*state));
                        }
                        circuit
                            .noiseless_devices
                            .insert(element.name.to_ascii_uppercase());
                        let iswitch_idx = circuit.iswitches.len();
                        circuit.iswitches.push(sw);
                        circuit.add_iswitch_pending(iswitch_idx, control_element.clone());
                        continue;
                    }

                    let model_def = netlist.exact_model(model).ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Current-controlled switch '{}' references unknown model '{}'",
                            element.name, model
                        ))
                    })?;
                    ensure_model_type(
                        "Current-controlled switch",
                        &element.name,
                        model,
                        model_def,
                        &["CSW", "ISWITCH", "ISW"],
                    )?;
                    refuse_unmeasured_current_switch_params(model_def, &element.name, model)?;
                    let mut params_map = resolve_supported_model_params_upper_map(
                        netlist,
                        model_def,
                        "Current-controlled switch",
                        &element.name,
                        model,
                        ISWITCH_MODEL_PARAMS,
                        self.config.temperature,
                    )?;
                    insert_default_switch_off_resistance(
                        &mut params_map,
                        self.config.spice_dialect,
                        &model_def.model_type,
                        self.config.convergence_config.junction_gmin_target,
                        &element.name,
                        model,
                    )?;
                    insert_xyce_current_switch_curve(
                        &mut params_map,
                        self.config.spice_dialect,
                        &model_def.model_type,
                    );
                    insert_smooth_switch_transition(
                        &mut params_map,
                        self.config.spice_dialect,
                        ["IT", "IH"],
                    );

                    let mut sw = crate::device::CurrentSwitch::new(
                        element.name.clone(),
                        np,
                        nn,
                        control_element.clone(), // Control source name
                    )
                    .with_params(&params_map);
                    if let Some(reason) = sw.physical_parameter_error() {
                        return Err(SimulationError::Circuit(format!(
                            "Current-controlled switch '{}' model '{}' has invalid physical \
                             parameters: {reason} (SMOOTH={})",
                            element.name, model, sw.smooth
                        )));
                    }
                    if let Some(state) = initial_state {
                        sw = sw.with_initial_state(map_switch_state(*state));
                    }
                    let iswitch_idx = circuit.iswitches.len();
                    circuit.iswitches.push(sw);
                    circuit.add_iswitch_pending(iswitch_idx, control_element.clone());
                }
                ElementKind::GenericSwitch {
                    model,
                    control_expression,
                    initial_state,
                } => {
                    let np = circuit.get_or_create_node(&element.nodes[0]);
                    let nn = circuit.get_or_create_node(&element.nodes[1]);

                    let model_def = netlist.exact_model(model).ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "Generic switch '{}' references unknown model '{}'",
                            element.name, model
                        ))
                    })?;
                    let supported_model_types: &[&str] =
                        if self.config.spice_dialect == SpiceDialect::Xyce {
                            &["SWITCH", "VSWITCH", "ISWITCH"]
                        } else {
                            &["SW", "SWITCH", "VSWITCH", "VSW", "ISWITCH", "ISW", "CSW"]
                        };
                    ensure_model_type(
                        "Generic switch",
                        &element.name,
                        model,
                        model_def,
                        supported_model_types,
                    )?;
                    let family = if self.config.spice_dialect == SpiceDialect::Xyce {
                        GenericSwitchModelFamily::exact_xyce_model_type(&model_def.model_type)
                            .expect("ensure_model_type accepted an exact Xyce switch family")
                    } else {
                        GenericSwitchModelFamily::from_model_type(&model_def.model_type).expect(
                            "ensure_model_type accepted an exhaustive generic-switch family",
                        )
                    };
                    validate_switch_model_parameter_names(
                        model_def,
                        "Generic switch",
                        &element.name,
                        model,
                        XYCE_UNIFIED_SWITCH_MODEL_PARAMS,
                    )?;
                    let mut params_map = resolve_supported_model_params_upper_map(
                        netlist,
                        model_def,
                        "Generic switch",
                        &element.name,
                        model,
                        XYCE_UNIFIED_SWITCH_MODEL_PARAMS,
                        self.config.temperature,
                    )?;
                    finalize_generic_switch_family_params(
                        &mut params_map,
                        family,
                        model_def,
                        self.config.spice_dialect == SpiceDialect::Xyce,
                    )?;

                    let mut sw = crate::device::GenericSwitch::new(
                        element.name.clone(),
                        np,
                        nn,
                        control_expression,
                    )
                    .map_err(SimulationError::Circuit)?
                    .with_params(&params_map);
                    validate_generic_switch_physical_parameters(&sw, model)?;
                    if sw.program.sdt_count != 0 {
                        return Err(SimulationError::Circuit(format!(
                            "Generic switch '{}' CONTROL does not support stateful SDT expressions",
                            element.name
                        )));
                    }
                    sw.set_expression_context(
                        crate::constants::kelvin_to_celsius(self.config.temperature),
                        self.config.convergence_config.junction_gmin_target,
                        netlist.params.expression_dialect(),
                    );
                    if let Some(state) = initial_state {
                        sw = sw.with_initial_state(map_switch_state(*state));
                    }
                    circuit.generic_switches.push(sw);
                }
                ElementKind::TransmissionLine {
                    z0,
                    td,
                    freq,
                    nl,
                    model,
                    ..
                } => {
                    if element.nodes.len() < 4 {
                        return Err(SimulationError::Circuit(format!(
                            "Transmission line '{}' requires 4 nodes",
                            element.name
                        )));
                    }

                    if let Some(model_name) = model.as_deref() {
                        if let Some(model_def) = netlist.exact_model(model_name) {
                            if model_def.model_type.eq_ignore_ascii_case("CPL") {
                                build_cpl_multiconductor_line(
                                    &mut circuit,
                                    netlist,
                                    element,
                                    model_name,
                                    self.transient_trtol(),
                                )?;
                                continue;
                            }

                            ensure_model_type(
                                "Transmission line",
                                &element.name,
                                model_name,
                                model_def,
                                &["LTRA", "TXL"],
                            )?;
                        } else if z0.is_none() {
                            return Err(SimulationError::Circuit(format!(
                                "Transmission line '{}' references unknown model '{}'",
                                element.name, model_name
                            )));
                        }
                    }

                    // A translated `tline` is a distortionless line: no TXL
                    // runtime, nor TXL's near-lossless shortcut.
                    let translated_line = translated_lines.get(&element.name).copied();
                    let model_params = if translated_line.is_some() {
                        translated_line
                    } else if let Some(name) = model.as_deref() {
                        resolve_tline_model_params(netlist, name)?
                    } else {
                        None
                    };

                    let p1p = circuit.get_or_create_node(&element.nodes[0]);
                    let p1n = circuit.get_or_create_node(&element.nodes[1]);
                    let p2p = circuit.get_or_create_node(&element.nodes[2]);
                    let p2n = circuit.get_or_create_node(&element.nodes[3]);

                    let freq_eff = (*freq).or(model_params.and_then(|m| m.freq));
                    // Xyce's lossless TRA instance default is NL=0.25.  It
                    // participates only in the F/NL delay form; an explicit
                    // TD remains authoritative and does not acquire an
                    // electrical-length parameter.
                    let nl_eff = (*nl)
                        .or(model_params.and_then(|m| m.nl))
                        .or_else(|| (td.is_none() && freq_eff.is_some()).then_some(0.25));
                    // Keep scalar LTRA/TXL instances on the delayed-wave device path.
                    // A synthesized RLGC ladder is useful for diagnostics, but it is
                    // not behaviorally equivalent to ngspice's transmission-line models
                    // and can be substantially slower on the regression decks.
                    let synthesize_distributed_rlgc = false;

                    let delay = (*td)
                        .or_else(|| {
                            if let (Some(f), Some(n)) = (freq_eff, nl_eff) {
                                if f > 0.0 { Some(n / f) } else { None }
                            } else {
                                None
                            }
                        })
                        .or(model_params.and_then(|m| m.td))
                        .unwrap_or(1e-9);

                    let z0_eff = (*z0).or(model_params.and_then(|m| m.z0)).unwrap_or(50.0);
                    if z0_eff <= 0.0 || !z0_eff.is_finite() {
                        return Err(SimulationError::Circuit(format!(
                            "Transmission line '{}' has invalid Z0={}",
                            element.name, z0_eff
                        )));
                    }
                    if delay <= 0.0 || !delay.is_finite() {
                        return Err(SimulationError::Circuit(format!(
                            "Transmission line '{}' has invalid TD={}",
                            element.name, delay
                        )));
                    }

                    let txl_lossless_branch = translated_line.is_none()
                        && model_params
                            .map(|params| {
                                params.uses_txl_lossless_branch()
                                    && (self.config.spice_dialect == SpiceDialect::Ngspice
                                        || params.r == Some(0.0)
                                            && params.g.unwrap_or_default() == 0.0)
                            })
                            .unwrap_or(false);
                    let finite_rc_ltra = model_params
                        .map(|params| params.is_finite_rc())
                        .unwrap_or(false);
                    let zero_length_pass_through = model_params
                        .map(|params| params.is_zero_length_rc_rg())
                        .unwrap_or(false);
                    let finite_rg_ltra = model_params
                        .map(|params| params.is_finite_rg())
                        .unwrap_or(false);
                    let attenuation = model_params.and_then(|p| {
                        if txl_lossless_branch || finite_rc_ltra || finite_rg_ltra {
                            None
                        } else {
                            tline_model_attenuation(p, z0_eff)
                        }
                    });
                    let loss_time_constant = model_params.and_then(|p| {
                        if txl_lossless_branch
                            || finite_rc_ltra
                            || finite_rg_ltra
                            || translated_line.is_some()
                        {
                            None
                        } else {
                            tline_model_loss_time_constant(p)
                        }
                    });
                    let compact_reltol = match model_params.and_then(|p| p.compactrel) {
                        Some(0.0) => self.voltage_reltol(),
                        Some(value) => value,
                        None => crate::device::DISTRIBUTED_RLC_COMPACT_RELTOL_DEFAULT,
                    };
                    let compact_abstol = match model_params.and_then(|p| p.compactabs) {
                        Some(0.0) => self.current_abstol(),
                        Some(value) => value,
                        None => crate::device::DISTRIBUTED_RLC_COMPACT_ABSTOL_DEFAULT,
                    };
                    let try_to_compact = self.config.spice_dialect == SpiceDialect::Xyce
                        && netlist.options.device_try_to_compact.unwrap_or(false);
                    let dc_series_resistance = model_params
                        .and_then(|p| {
                            let r = p.r?;
                            if !r.is_finite() || r <= 0.0 {
                                return None;
                            }
                            let len = p.len.unwrap_or(1.0);
                            if !len.is_finite() || len <= 0.0 {
                                return None;
                            }
                            Some(r * len)
                        })
                        .unwrap_or(0.0);
                    // At DC an RLGC line is its RG line: its OP carries the
                    // shunt G*len as well as the series R*len.
                    let dc_shunt_conductance = model_params
                        .and_then(|p| {
                            let g = p.g?;
                            if !g.is_finite() || g <= 0.0 {
                                return None;
                            }
                            let len = p.len.unwrap_or(1.0);
                            if !len.is_finite() || len <= 0.0 {
                                return None;
                            }
                            Some(g * len)
                        })
                        .unwrap_or(0.0);
                    let dc_two_port = crate::device::LineDcTwoPort::of_line_totals(
                        dc_series_resistance,
                        dc_shunt_conductance,
                    )
                    .map_err(|reason| {
                        SimulationError::Circuit(format!(
                            "Transmission line '{}': {reason}",
                            element.name
                        ))
                    })?;
                    // An RG line's ABCD parameters are real constants, so they
                    // are resolved once here: a nonrepresentable R/G/LEN
                    // combination must fail before any instance exists rather
                    // than at the first stamp.
                    let rg_two_port = match model_params.filter(|params| params.is_finite_rg()) {
                        Some(params) => {
                            let (Some(r), Some(g), Some(len)) = (params.r, params.g, params.len)
                            else {
                                return Err(SimulationError::Circuit(format!(
                                    "Transmission line '{}' selects a finite-length RG model without complete R/G/LEN parameters",
                                    element.name
                                )));
                            };
                            Some(crate::device::LtraRgTwoPort::try_new(r, g, len).map_err(
                                |reason| {
                                    SimulationError::Circuit(format!(
                                        "Transmission line '{}': {reason}",
                                        element.name
                                    ))
                                },
                            )?)
                        }
                        None => None,
                    };
                    let push_tline = |circuit: &mut CircuitData,
                                      name: String,
                                      p1p: usize,
                                      p1n: usize,
                                      p2p: usize,
                                      p2n: usize,
                                      allow_native_txl: bool| {
                        let mut tline = crate::device::TransmissionLine::new(
                            name.clone(),
                            p1p,
                            p1n,
                            p2p,
                            p2n,
                            z0_eff,
                            delay,
                        );
                        tline.freq = freq_eff;
                        tline.nl = nl_eff;
                        tline.set_dc_line(dc_series_resistance, dc_two_port);
                        if self.config.spice_dialect == SpiceDialect::Xyce
                            && self.config.xyce_tra_interpolation
                                == crate::engine::XyceTraInterpolation::DerivativeGuarded
                        {
                            tline.set_xyce_tra_interpolation();
                        }
                        if let Some(params) = model_params {
                            tline.set_ltra_breakpoint_tolerances(
                                params.rel.unwrap_or(1.0),
                                params.abs.unwrap_or(1.0),
                            );
                            if !params.is_txl() {
                                tline.set_ltra_timestep_policy(
                                    params.ltra_step_limit,
                                    params.ltra_trunc_dont_cut,
                                );
                                match params.ltra_interpolation {
                                    LtraInterpolationMode::Linear => {
                                        tline.set_ltra_linear_interpolation()
                                    }
                                    LtraInterpolationMode::Quadratic => {
                                        tline.set_ltra_quadratic_interpolation()
                                    }
                                    LtraInterpolationMode::Mixed => {
                                        tline.set_ltra_mixed_interpolation()
                                    }
                                }
                            }
                        }
                        if let Some(params) = model_params
                            && params.is_txl()
                            && let (Some(r), Some(l), Some(g), Some(c), Some(len)) =
                                (params.r, params.l, params.g, params.c, params.len)
                        {
                            tline.set_txl_line(DistributedRlgc { r, l, g, c, len });
                        }
                        let native_txl = if allow_native_txl
                            && !txl_lossless_branch
                            && let Some(params) = model_params
                            && params.is_txl()
                            && let (Some(r), Some(l), Some(g), Some(c), Some(len)) =
                                (params.r, params.l, params.g, params.c, params.len)
                        {
                            let line = DistributedRlgc { r, l, g, c, len };
                            if self.config.spice_dialect == SpiceDialect::Ngspice {
                                tline.enable_txl_runtime(line)
                            } else if tline
                                .enable_txl_runtime_with_tolerance(line, self.voltage_reltol())
                            {
                                // Resolve the faster RLGC decay. A trapezoidal
                                // convolution at h*rate = 0.1 incurs under
                                // 0.1% steady-state error for a real pole.
                                circuit.tighten_transient_max_step_hint(0.1 / (r / l).max(g / c));
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if native_txl {
                            let branch1 = circuit.allocate_branch_named(&format!("{}#ibr1", name));
                            let branch2 = circuit.allocate_branch_named(&format!("{}#ibr2", name));
                            tline.set_txl_branch_ordinals(branch1, branch2);
                            // TXL's recurrence reads the far end's history one
                            // delay back, so no step may span the delay:
                            // ngspice caps CKTmaxStep at 0.9 of it (txlload.c),
                            // as it does for CPL.
                            if let Some(delay) = tline.txl_delay() {
                                circuit.tighten_transient_max_step_hint(0.9 * delay);
                            }
                        }
                        if !native_txl
                            && !txl_lossless_branch
                            && let Some(params) = model_params
                            && finite_rc_ltra
                            && let (Some(r), Some(c), Some(len)) = (params.r, params.c, params.len)
                        {
                            tline.set_distributed_rc(r, c, len);
                            tline.set_ltra_history_compaction(
                                try_to_compact,
                                compact_reltol,
                                compact_abstol,
                            );
                        } else if !native_txl
                            && !txl_lossless_branch
                            && let Some(params) = model_params
                            && let (Some(l), Some(c), Some(len)) = (params.l, params.c, params.len)
                        {
                            let r = params.r.unwrap_or(0.0);
                            let g = params.g.unwrap_or(0.0);
                            tline.set_distributed_rlgc_with_compaction(
                                DistributedRlgc { r, l, g, c, len },
                                compact_reltol,
                                compact_abstol,
                            );
                            tline.set_ltra_history_compaction(
                                try_to_compact,
                                compact_reltol,
                                compact_abstol,
                            );
                            if let Some(step_hint) = tline.distributed_rlgc_max_safe_step() {
                                circuit.tighten_transient_max_step_hint(step_hint);
                            }
                        }
                        if !native_txl
                            && tline.has_distributed_rlgc()
                            && let Some(params) = model_params
                            && !params.is_txl()
                        {
                            let branch1 = circuit.allocate_branch_named(&format!("{}#ibr1", name));
                            let branch2 = circuit.allocate_branch_named(&format!("{}#ibr2", name));
                            tline.set_ltra_branch_ordinals(branch1, branch2);
                        }
                        if zero_length_pass_through {
                            tline.set_zero_length_pass_through();
                            let branch1 = circuit.allocate_branch_named(&format!("{}#ibr1", name));
                            let branch2 = circuit.allocate_branch_named(&format!("{}#ibr2", name));
                            tline.set_zero_length_branch_ordinals(branch1, branch2);
                        }
                        if let Some(two_port) = rg_two_port {
                            tline.set_ltra_rg_two_port(two_port);
                            let branch1 = circuit.allocate_branch_named(&format!("{}#ibr1", name));
                            let branch2 = circuit.allocate_branch_named(&format!("{}#ibr2", name));
                            tline.set_rg_branch_ordinals(branch1, branch2);
                        }
                        if let Some(att) = attenuation {
                            tline.set_attenuation(att);
                        }
                        if let Some(tau) = loss_time_constant {
                            tline.set_loss_time_constant(tau);
                        }
                        if translated_line.is_some() {
                            tline.set_distortionless();
                        }
                        if tline.supports_sided_history_events() {
                            tline.set_arrival_tolerances(
                                self.voltage_reltol(),
                                self.voltage_abstol(),
                            );
                            // No step longer than the delay, as Xyce's TRA
                            // (N_DEV_TRA.C:1972): the far end then reads
                            // accepted history, never a value held past it.
                            circuit.tighten_transient_max_step_hint(tline.delay());
                        }
                        circuit.tlines.push(tline);
                    };

                    if element.nodes.len() == 4 {
                        if synthesize_distributed_rlgc {
                            build_scalar_rlgc_line(
                                &mut circuit,
                                &element.name,
                                p1p,
                                p1n,
                                p2p,
                                p2n,
                                model_params.expect("distributed RLGC synthesis requires model"),
                            )?;
                        } else {
                            push_tline(
                                &mut circuit,
                                element.name.clone(),
                                p1p,
                                p1n,
                                p2p,
                                p2n,
                                translated_line.is_none(),
                            );
                        }
                    } else {
                        if element.nodes.len() % 2 != 0 {
                            return Err(SimulationError::Circuit(format!(
                                "Multiconductor transmission line '{}' requires an even number of nodes, found {}",
                                element.name,
                                element.nodes.len()
                            )));
                        }

                        let conductors = element.nodes.len() / 2;
                        if conductors < 2 {
                            return Err(SimulationError::Circuit(format!(
                                "Multiconductor transmission line '{}' requires at least two conductors",
                                element.name
                            )));
                        }

                        for conductor_idx in 0..conductors {
                            let near = circuit.get_or_create_node(&element.nodes[conductor_idx]);
                            let far = circuit
                                .get_or_create_node(&element.nodes[conductor_idx + conductors]);
                            let conductor_name = format!("{}#{}", element.name, conductor_idx + 1);
                            if synthesize_distributed_rlgc {
                                build_scalar_rlgc_line(
                                    &mut circuit,
                                    &conductor_name,
                                    near,
                                    0,
                                    far,
                                    0,
                                    model_params
                                        .expect("distributed RLGC synthesis requires model"),
                                )?;
                            } else {
                                push_tline(&mut circuit, conductor_name, near, 0, far, 0, false);
                            }
                        }
                    }
                }
                ElementKind::Coupling {
                    inductors,
                    coefficient,
                    model,
                    ..
                } => {
                    if let Some(model) = model {
                        // Nonlinear CORE cards (single or multi-winding) are
                        // consumed by the Core dispatch/group registration
                        // above; they do not create a separate linear mutual
                        // overlay.
                        if netlist.exact_model(model).is_some_and(|definition| {
                            definition.model_type.eq_ignore_ascii_case("CORE")
                        }) {
                            continue;
                        }
                        return Err(SimulationError::Circuit(format!(
                            "Nonlinear magnetic coupling '{}' references model '{}' but has unsupported winding topology",
                            element.name, model
                        )));
                    }
                    // Store coupling for later resolution
                    circuit.couplings.push(crate::device::InductorCoupling::new(
                        element.name.clone(),
                        inductors.clone(),
                        *coefficient,
                    ));
                }

                // XSPICE code model instances
                ElementKind::Xspice {
                    model,
                    pspice_u_timing,
                    ports,
                    params,
                    expr_params,
                    string_params,
                    string_expr_params,
                    string_vector_params,
                    string_vector_expr_params,
                    real_vector_params,
                    real_vector_expr_params,
                } => {
                    let dig_rails =
                        dig_rail_ports(netlist, &element.name, model, pspice_u_timing.as_ref())?;
                    let dig_gate_model =
                        pspice_u_dig_gate_model(netlist, model, pspice_u_timing.as_ref());
                    let effective_model = dig_gate_model.unwrap_or(model.as_str());
                    let effective_ports = match (dig_gate_model, dig_rails.as_ref()) {
                        (Some(_), Some(rails)) => pspice_u_dig_gate_ports(ports, rails, model)
                            .unwrap_or_else(|| ports.clone()),
                        // A Y T flip-flop's lowering names its code model and
                        // leaves DPWR and DGND open; the input reference
                        // follows its outputs.
                        (None, Some([dpwr, dgnd, reference]))
                            if model.eq_ignore_ascii_case("xyce_d_tff")
                                && pspice_u_timing
                                    .as_ref()
                                    .is_some_and(|timing| timing.xyce_y_rail_nodes.is_some())
                                && ports.len() > 2 =>
                        {
                            [dpwr, dgnd]
                                .into_iter()
                                .chain(&ports[2..])
                                .chain([reference])
                                .cloned()
                                .collect()
                        }
                        _ => ports.clone(),
                    };
                    let dig_model_params = pspice_u_dig_model_params(
                        netlist,
                        effective_model,
                        pspice_u_timing.as_ref(),
                    );
                    let xspice_instance_params =
                        merge_pspice_u_numeric_params(&dig_model_params, params);
                    let resolved_model = resolve_xspice_model_instance(
                        netlist,
                        &circuit.xspice_registry,
                        effective_model,
                        XspiceInstanceParams {
                            params: &xspice_instance_params,
                            expr_params,
                            string_params,
                            string_expr_params,
                            string_vector_params,
                            string_vector_expr_params,
                            real_vector_params,
                            real_vector_expr_params,
                        },
                    )
                    .map_err(|error| match error {
                        SimulationError::Circuit(message) => SimulationError::Circuit(format!(
                            "Failed to resolve code model '{}' for element {}: {}",
                            model, element.name, message
                        )),
                        // Parsing, cancellation and other typed failures retain
                        // their category across the construction boundary.
                        error => error,
                    })?;
                    let ports_spec = resolved_model.code_model.ports().to_vec();
                    let connections = coerce_xspice_connections(
                        &mut circuit,
                        &ports_spec,
                        &effective_ports,
                        &element.name,
                        resolved_model.code_model.name(),
                    )?;
                    let mut instance = crate::xspice::XspiceInstance::new_with_string_vectors(
                        element.name.clone(),
                        running_code_model(&resolved_model, &element.name)?,
                        connections,
                        &resolved_model.numeric_params,
                        CodeModelVectorParams {
                            string_params: &resolved_model.string_params,
                            string_vector_params: &resolved_model.string_vector_params,
                            real_vector_params: &resolved_model.real_vector_params,
                            integer_vector_params: &resolved_model.integer_vector_params,
                        },
                    )
                    .map_err(|e| {
                        xspice_creation_error(
                            format!("Failed to create code-model instance '{}'", element.name),
                            e,
                        )
                    })?;

                    instance.set_temperature(self.config.temperature);
                    instance.set_ramptime(self.config.ramptime);
                    instance.set_digital_delay_type(self.config.digital_delay_type);
                    instance.set_xyce_tff_step_sampling(self.config.xyce_tff_step_sampling);
                    instance.set_resource_limits(self.config.resource_limits);

                    assign_xspice_output_branches(&mut circuit, &mut instance, &element.name)?;

                    // A singleton bracket parses as a scalar. Two scalars can
                    // fill one digital vector or separate digital and real
                    // vectors. An explicit multi-bit vector stays together.
                    let initialized = if resolved_model.code_model.name() == "d_vcd"
                        && matches!(
                            effective_ports.as_slice(),
                            [
                                XspicePort::Digital(_)
                                    | XspicePort::DigitalInverted(_)
                                    | XspicePort::ExplicitDigital(_)
                                    | XspicePort::Analog(_),
                                XspicePort::Digital(_) | XspicePort::Analog(_)
                            ]
                        ) {
                        instance.init_with_port_binding(|_, ctx, connections| {
                            crate::xspice::models::DigitalVcdSource::init_scalar_pair(
                                ctx,
                                connections,
                            )
                        })
                    } else {
                        instance.init()
                    };
                    initialized.map_err(|e| {
                        SimulationError::Circuit(format!(
                            "Failed to initialize code-model instance '{}': {}",
                            element.name, e
                        ))
                    })?;

                    if instance
                        .ports()
                        .iter()
                        .any(|port| port.default_type.is_event_driven())
                    {
                        circuit
                            .build_backends
                            .merge(&crate::backends::ExecutionBackends {
                                digital: vec![crate::backends::DigitalBackend::Xspice],
                                ..Default::default()
                            });
                    }
                    circuit.add_xspice_instance(instance);
                    log::debug!(
                        "Created code-model instance {}: model={}, ports={}",
                        element.name,
                        model,
                        ports.len()
                    );
                }
            }
        }
        part.clear();

        // Xyce holds every winding's IC through the DC solves too, as it
        // holds every capacitor's through its branch.
        if self.config.spice_dialect == SpiceDialect::Xyce {
            for index in 0..circuit.inductors.len() {
                circuit.inductors.hold_initial_condition(index);
            }
        }

        // Conditioning reads the partials of static current sources before
        // branch binding. The final installation skips these programs and
        // picks up any additional owners created during elaboration.
        #[cfg(behavioral_kernels)]
        if !circuit.behavioral_sources.current_sources.is_empty() {
            self.install_expression_kernels(&mut circuit.behavioral_sources, [], [])?;
        }

        // Determine the resistor representation before resolving branch
        // references or freezing any topology, matrix layout or stamp tokens.
        let switch_row_base = circuit.num_nodes();
        let initial = Self::initial_condition_constraints(
            netlist,
            &circuit,
            &flattened.scoped_initial_conditions,
        )
        .into_iter()
        .map(|ic| (ic.positive, ic.negative, ic.voltage))
        .collect::<Vec<_>>();
        let conductive_links = circuit.condition_resistors(
            match request {
                Some(BranchRequest::DcSweep(sweep)) => Some(sweep),
                _ => None,
            },
            &initial,
            rf_ports.iter().map(|resolved| {
                let port = &resolved.port;
                (port.node_pos.as_str(), port.node_neg.as_str(), port.z0)
            }),
            self.current_abstol(),
            self.config.resource_limits.max_matrix_unknowns,
            abort,
        )?;
        machine::build_all(
            self,
            &mut circuit,
            &machines,
            &netlist.params,
            self.config.temperature,
        )?;
        attach_frequency_responses(&mut circuit, &flat_elements)?;

        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        veriloga_terminal_meters::resolve(&mut circuit, veriloga_terminal_meters)?;

        // Every element the deck authors is in place: they alone decide the
        // reference. The converters the build inserts from here on drive and
        // sense against node 0, which is whichever net this settles.
        let reference = ground_reference::to_take(candidate_reference, &circuit);
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        {
            circuit.ground_census = crate::circuit::GroundCensus::Settled;
        }

        let scoped_auto_bridge_metadata =
            xspice_auto_bridge_scoped_metadata(&circuit, &flattened.xspice_auto_bridge_node_hints);
        // The nets a module's ports share with code models on one digital
        // segment, taken before any converter's ports join them.
        #[cfg(feature = "veriloga")]
        let shared_segments = mixed_boundaries::shared_segment_nodes(&circuit, template_cards);
        #[cfg(not(feature = "veriloga"))]
        let shared_segments = BTreeSet::new();
        #[cfg_attr(not(feature = "veriloga"), allow(unused_mut))]
        let mut auto_bridges = plan_xspice_auto_bridges(
            &circuit,
            &flat_elements,
            &scoped_auto_bridge_metadata,
            &boundary_supplies,
            &shared_segments,
            template_cards,
        )?;
        template_cards.record_converters(&mut circuit);
        let mut new_cards = TemplateCards::default();
        // Clause 7 runs over the boundaries the one planner found, never
        // instead of it. A design with no `connectrules` block leaves every
        // planned bridge exactly as it was planned.
        #[cfg(feature = "veriloga")]
        connect_modules::attach_to_planned_bridges(
            &circuit,
            &design_connect_rules,
            &boundary_supplies,
            &mut auto_bridges,
        )?;
        // Both planners' converters go in the same way: the code models' first,
        // so that what they add is in the circuit when the modules' ports are
        // planned.
        let convert = |circuit: &mut CircuitData,
                       bridges: &[PlannedXspiceAutoBridge],
                       new_cards: &mut TemplateCards|
         -> Result<(), SimulationError> {
            if bridges.is_empty() {
                return Ok(());
            }
            let options = &netlist.options;
            if !options.auto_bridge.unwrap_or(true) {
                reject_disabled_xspice_auto_bridge(circuit, bridges)?;
            }
            let source_path = netlist.source_path.as_deref();
            let family_enabled = options.auto_bridge_family.unwrap_or(true);
            report_planned_xspice_auto_bridge_supplies(
                circuit,
                bridges,
                &boundary_supplies,
                &options.auto_bridge_templates,
                source_path,
                family_enabled,
            )?;
            add_planned_xspice_auto_bridges(
                circuit,
                bridges,
                &options.auto_bridge_templates,
                XspiceAutoBridgeContext {
                    source_path,
                    temperature: self.config.temperature,
                    ramptime: self.config.ramptime,
                    digital_delay_type: self.config.digital_delay_type,
                    spice_dialect: self.config.spice_dialect,
                    family_enabled,
                    show_generated: options.auto_bridge_show_generated.unwrap_or(false),
                    node_names: None,
                    resource_limits: self.config.resource_limits,
                },
                &flat_elements,
                new_cards,
                abort,
            )
        };
        convert(&mut circuit, &auto_bridges, &mut new_cards)?;

        #[cfg(feature = "veriloga")]
        {
            let bridges = mixed_boundaries::plan_conversions(
                &mut circuit,
                &shared_segments,
                &flat_elements,
                &scoped_auto_bridge_metadata,
                &boundary_supplies,
                &design_connect_rules,
                template_cards,
            )?;
            convert(&mut circuit, &bridges, &mut new_cards)?;
        }

        // The deck is built again with these cards, once its reference is
        // known: their node names are read in the numbering it settles.
        if !new_cards.is_empty() {
            return Ok(match reference {
                Some(reference) => Elaborated::Reference(reference),
                None => Elaborated::TemplateCards(new_cards),
            });
        }

        // The run says where it converted, by kind of boundary, and warns
        // where only the built-in rule set chose how.
        report_converters(&circuit, self);

        // Which nodes an analog stamp reaches, classified once for the whole
        // build, after the planned auto-bridges are in the circuit so a
        // bridged boundary counts as the physical node it became.
        //
        // Two questions need this one answer. The mixed-boundary classifier
        // below tells an event-only net from an analog node whose only driver
        // is a connect module; the transient result namespace tells an
        // event-only net — whose MNA row is a pinned placeholder, not a
        // voltage — from a bridged one. A pure-XSPICE deck in a build without
        // the `veriloga` feature asks the second question too, so the set is
        // computed unconditionally and lives on the circuit rather than inside
        // the mixed-module block that first needed it.
        // Only an event net asks which nodes analog devices touch, and only an
        // XSPICE instance or a mixed-signal host makes one.
        #[cfg(feature = "veriloga")]
        let has_event_domain =
            !circuit.xspice_instances.is_empty() || !circuit.mixed_signal_hosts.is_empty();
        #[cfg(not(feature = "veriloga"))]
        let has_event_domain = !circuit.xspice_instances.is_empty();
        let mut physical_nodes = BTreeSet::new();
        if has_event_domain {
            collect_flat_analog_nodes(&mut physical_nodes, &circuit, &flat_elements);
            // The converters this build inserted on a mixed boundary, by the
            // record it keeps of each.
            let inserted: BTreeSet<String> = circuit
                .converter_insertions
                .iter()
                .map(|record| record.instance.to_ascii_uppercase())
                .collect();
            let mut converter_nodes = BTreeSet::new();
            for instance in &circuit.xspice_instances {
                let nodes = if inserted.contains(&instance.name.to_ascii_uppercase()) {
                    &mut converter_nodes
                } else {
                    &mut physical_nodes
                };
                for index in 0..instance.ports().len() {
                    if let Some(connection) = instance.connection_at(index) {
                        collect_analog_connection_nodes(nodes, connection);
                    }
                }
            }
            #[cfg(feature = "veriloga")]
            {
                circuit.mixed_module_drives_analog_load =
                    mixed_module_drives_analog_load(&circuit, &physical_nodes);
            }
            physical_nodes.extend(converter_nodes);
            circuit.set_analog_touched_nodes(&physical_nodes);
        }

        // Validate mixed bindings only after source and generated XSPICE
        // connections have completed the event-domain table.
        #[cfg(feature = "veriloga")]
        {
            // What makes a mixed boundary net *event-only*, and what a net with
            // a single discrete endpoint is instead.
            //
            // A net is event-only when the discrete domain is the only domain
            // that can resolve it: no analog element touches it, AND two or
            // more discrete endpoints meet on it — another mixed module's
            // boundary port, or a code model's digital or real port. Drivers
            // and readers with no continuous law between them have no
            // electrical question to answer, so the shared event store owns the
            // net outright and `coupled_nodes` claims no matrix row for it.
            //
            // A net with exactly ONE discrete endpoint and nothing else is not
            // that net. It is an analog node whose only driver happens to be a
            // connect module. `X1 q t4` with nothing else on `q` is a digital
            // output wired to open air, and what an author reads off that node
            // is the connect module's analog level — the supply level for a
            // driven output — which is what Spectre and AMS Designer show. It
            // keeps its converter and it keeps its row. Classifying it as
            // event-only would leave the node in the analog system with no
            // driver, and `V(q)` would read 0 V while its digital trace said
            // One. Counting endpoints is what stops a deck's load from deciding
            // whether the boundary exists at all.
            let mut discrete_endpoints: BTreeMap<usize, usize> = BTreeMap::new();
            let mut boundary_nodes = BTreeSet::new();
            let primitives = pspice_primitive_instances(&flat_elements);
            for host in &circuit.mixed_signal_hosts {
                let weight = discrete_endpoint_weight(host, &primitives);
                for node in host.boundary_port_nodes() {
                    boundary_nodes.insert(node);
                    *discrete_endpoints.entry(node).or_insert(0) += weight;
                }
            }
            for instance in &circuit.xspice_instances {
                for index in 0..instance.ports().len() {
                    if let Some(connection) = instance.connection_at(index) {
                        count_discrete_connection_endpoints(&mut discrete_endpoints, connection);
                    }
                }
            }
            let event_nodes: BTreeSet<_> = boundary_nodes
                .into_iter()
                .filter(|node| {
                    crate::event_net::joins_on_event_kernel(
                        *node == 0,
                        physical_nodes.contains(node),
                        discrete_endpoints.get(node).copied().unwrap_or(0),
                    )
                })
                .collect();
            circuit.validate_mixed_event_connections(&event_nodes)?;
            circuit
                .finalize_mixed_digital(
                    &event_nodes,
                    &veriloga_cache::VerilogACompileControl { abort },
                )
                .map_err(|error| {
                    if abort.is_aborted() {
                        SimulationError::Aborted
                    } else {
                        error
                    }
                })?;
            if let Some(coordinator) = &mut circuit.scheduler.mixed_digital_coordinator {
                coordinator.set_interval_event_limit(
                    self.config.resource_limits.max_mixed_interval_events,
                );
                coordinator.configure_hdl(&self.config.hdl, &self.hdl_run_files);
                coordinator.set_hdl_cards(generated_hdl_cards(&flat_elements));
            }
            if circuit.has_coupled_event_nets() {
                // Explicit and generated converters share the same physical
                // root contract once the complete event domain is enrolled.
                mixed_boundaries::bind_converter_thresholds(&mut circuit)?;
            }
        }

        let has_core_groups = xyce_core_groups
            .iter()
            .any(|group| group.windings.len() >= 2);
        let mut winding_index = if has_core_groups || !circuit.couplings.is_empty() {
            WindingIndex::new(&circuit.inductors.names)
        } else {
            WindingIndex::default()
        };
        let mut winding_sources = Vec::new();
        if has_core_groups {
            winding_sources.resize(circuit.inductors.len(), None);
            for element in &flat_elements {
                if matches!(element.kind, ElementKind::Inductor { .. })
                    && let Some(index) = winding_index.find(&element.name)?
                {
                    winding_sources[index] = Some(element);
                }
            }
        }
        // Register each multi-winding Core as one shared constitutive device
        // after all component L-card branches have been allocated.  The
        // component branches remain ordinary MNA storage; magnetic.rs owns
        // their coupled Q/F rows during transient assembly.
        for group in xyce_core_groups
            .iter()
            .filter(|group| group.windings.len() >= 2)
        {
            let model_def = netlist.exact_model(&group.model).ok_or_else(|| {
                SimulationError::Circuit(format!(
                    "Xyce Core group '{}' references unknown model '{}'",
                    group.core_name, group.model
                ))
            })?;
            let mut winding_bindings = Vec::with_capacity(group.windings.len());
            let mut first_turns = None;
            let mut first_index = None;
            for winding_name in &group.windings {
                let index = winding_index.find(winding_name)?.ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Xyce Core group '{}' references unknown winding '{}'",
                        group.core_name, winding_name
                    ))
                })?;
                let element = winding_sources[index].ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "Xyce Core group '{}' has no source L-card for winding '{}'",
                        group.core_name, winding_name
                    ))
                })?;
                let ElementKind::Inductor { value, .. } = &element.kind else {
                    return Err(SimulationError::Circuit(format!(
                        "Xyce Core group '{}' winding '{}' is not an L-card",
                        group.core_name, winding_name
                    )));
                };
                if !value.is_finite() || *value <= 0.0 {
                    return Err(SimulationError::Circuit(format!(
                        "Xyce Core group '{}' winding '{}' has invalid turns {}",
                        group.core_name, winding_name, value
                    )));
                }
                let effective_turns = *value * group.winding_temperature_factor;
                first_turns.get_or_insert(effective_turns);
                first_index.get_or_insert(index);
                winding_bindings.push(crate::circuit::XyceCoreWindingBinding {
                    inductor_index: index,
                    turns: effective_turns,
                });
            }
            let first_turns = first_turns.expect("multi-winding Core has at least two windings");
            let first_index = first_index.expect("multi-winding Core has at least two windings");
            let params = resolve_xyce_core_model_params(model_def, first_turns)?;
            let first_node_pos = circuit.inductors.node_pos[first_index];
            let first_node_neg = circuit.inductors.node_neg[first_index];
            let core = crate::device::passive::JilesAthertonInductor::new(
                group.core_name.clone(),
                first_node_pos,
                first_node_neg,
            )
            .with_params(params);
            let core_bh_si_units =
                model_param(&model_def.params, &["BHSIUNITS"]).is_some_and(|value| value != 0.0);
            circuit.add_xyce_core_group(
                core,
                format!("YMIN!{}", group.core_name),
                winding_bindings,
                group.coefficient,
                core_bh_si_units,
            );
        }

        if self.config.spice_dialect == SpiceDialect::Xyce {
            // Xyce's pass-two parser skips the authored L/K cards and appends
            // synthesized YMIN Core devices after the ordinary device scan.
            // Record that insertion point explicitly instead of inheriting
            // RSpice's inductor-family storage order.
            let standalone_cores = circuit
                .jiles_atherton_inductors
                .iter()
                .enumerate()
                .filter_map(|(index, binding)| binding.device.is_xyce_core().then_some(index))
                .collect::<Vec<_>>();
            for index in standalone_cores {
                circuit.record_xyce_topology_device(
                    crate::circuit::xyce_load::XyceDeviceRef::Core(index),
                );
            }
            for index in 0..circuit.xyce_core_groups.len() {
                circuit.record_xyce_topology_device(
                    crate::circuit::xyce_load::XyceDeviceRef::CoreGroup(index),
                );
            }
        }

        check_build_abort(abort)?;
        check_circuit_resource_limits(self, &circuit)?;

        // A deck about to be built again with a reference of its own gets its
        // ties then.
        if reference.is_none() {
            self.tie_isolated_parts(
                netlist,
                &flat_elements,
                own_reference,
                &mut circuit,
                &mut dc_components,
                &instance_modules,
            );
        }
        dc_components.report(self);
        let dc_floating_component_is_passive =
            passive_floating_components(&circuit, &flat_elements, &dc_components.components);
        circuit.set_dc_floating_components(
            dc_components.components,
            dc_components.is_certain,
            dc_floating_component_is_passive,
            dc_components.has_module_terminal,
        );
        circuit.join_conductive_links(conductive_links);
        circuit.fatal_no_dc_path_nodes =
            circuit.independent_dc_drive_nodes(self.current_abstol(), self.residual_reltol());
        // QSPICE's DC solve gives every inductor 1 pOhm, so a loop through a
        // winding solves there. Read the native way, the windings that close
        // such a loop get it and the build says so; ngspice and Xyce leave the
        // loop singular.
        if self.config.spice_dialect == SpiceDialect::BestAvailable {
            circuit.resolve_dc_inductor_loops();
        }

        // A device read through its meter answers to its own name.
        for lead in &lead_meters {
            let (device, meter) = (&lead.device, &lead.meter);
            if circuit.get_branch_by_name(device).is_some() {
                // The physical resistor, winding or plate keeps its own branch. Only
                // the outside meter answers to I(device).
                let internal = lead_current_meters::unused_name(
                    &format!("{device}.__INTERNAL"),
                    known_device_names.of(&flat_elements),
                );
                circuit.name_branch_after(device, &internal);
            }
            circuit.name_branch_after(meter, device);
        }
        if has_passive_helpers {
            circuit.bind_passive_leads(&flat_elements);
        }
        #[cfg(feature = "veriloga")]
        simprobes::resolve(&mut circuit, netlist, planned_probes)?;
        // Resolve behavioral source expression references once every node
        // exists.
        let no_device_names = HashSet::new();
        let behavioral_sources_empty = circuit.behavioral_sources.is_empty();
        circuit
            .bind_behavioral_references(if behavioral_sources_empty {
                &no_device_names
            } else {
                &*known_device_names.of(&flat_elements)
            })
            .map_err(SimulationError::from)?;
        // HDL reads of deck objects by path, now that a branch's solution
        // index is final.
        #[cfg(feature = "veriloga")]
        hdl_external_paths::bind_external_probes(&mut circuit, netlist)?;

        // Resolve all pending control element references after final node count
        // is established (required for current-controlled switch branch indexing).
        circuit.rebase_switch_current_rows(switch_row_base);
        circuit
            .resolve_control_elements()
            .map_err(|e| SimulationError::Circuit(e.to_string()))?;
        circuit
            .resolve_xspice_branch_references()
            .map_err(|e| SimulationError::Circuit(e.to_string()))?;

        // Resolve K couplings into mutual-coupling overlays now that every
        // inductor and its branch ordinal exist. The standalone inductors keep
        // their full self-inductance stamps; each pair contributes ONLY the
        // mutual terms (see CoupledInductorPair). K cards with 3+ inductors
        // couple every pair with the same k (ngspice semantics).
        let couplings = std::mem::take(&mut circuit.couplings);
        let mut indices = Vec::new();
        let mut last_card = if couplings.is_empty() {
            Vec::new()
        } else {
            vec![usize::MAX; circuit.inductors.len()]
        };
        let mut overlapping = false;
        for (coupling_index, coupling) in couplings.iter().enumerate() {
            if coupling_index.is_multiple_of(64) {
                check_build_abort(abort)?;
            }
            if coupling.inductor_names.len() < 2 {
                return Err(SimulationError::Circuit(format!(
                    "coupling {} names fewer than two inductors",
                    coupling.name
                )));
            }
            let n = coupling.inductor_names.len();
            // The pair overlays are device records too. Bound their quadratic
            // expansion before allocating or stamping any part of this card.
            let pairs = n.checked_mul(n - 1).map_or(usize::MAX, |v| v / 2);
            ResourceLimitError::ensure(
                ResourceKind::FlattenedElements,
                circuit.coupled_inductor_pairs.len().saturating_add(pairs),
                self.config.resource_limits.max_flattened_elements,
            )?;
            indices.clear();
            for lname in &coupling.inductor_names {
                let idx = winding_index.find(lname)?.ok_or_else(|| {
                    SimulationError::Circuit(format!(
                        "coupling {} references unknown inductor {}",
                        coupling.name, lname
                    ))
                })?;
                if last_card[idx] == coupling_index {
                    return Err(SimulationError::Circuit(format!(
                        "coupling '{}' repeats inductor '{lname}' (self-coupling)",
                        coupling.name
                    )));
                }
                overlapping |= last_card[idx] != usize::MAX;
                last_card[idx] = coupling_index;
                indices.push(idx);
            }
            // A uniform K card has eigenvalues 1-k and 1+(n-1)k.
            // A negative eigenvalue in this principal submatrix cannot
            // be repaired by coupling additional windings.
            if coupling.coefficient < -1.0 / (n - 1) as Value {
                return Err(SimulationError::Circuit(format!(
                    "coupling '{}' is not positive semidefinite: k={} for {n} windings",
                    coupling.name, coupling.coefficient
                )));
            }
            for a in 0..indices.len() {
                if a != 0 && a.is_multiple_of(64) {
                    check_build_abort(abort)?;
                }
                for b in (a + 1)..indices.len() {
                    let (i, j) = (indices[a], indices[b]);
                    let mut device = crate::device::CoupledInductorPair::new(
                        coupling.name.clone(),
                        CoupledWinding {
                            node_pos: circuit.inductors.node_pos[i],
                            node_neg: circuit.inductors.node_neg[i],
                            inductance: circuit.inductors.inductances[i],
                        },
                        CoupledWinding {
                            node_pos: circuit.inductors.node_pos[j],
                            node_neg: circuit.inductors.node_neg[j],
                            inductance: circuit.inductors.inductances[j],
                        },
                        coupling.coefficient,
                    );
                    device.set_initial_currents(
                        circuit.inductors.ic[i].unwrap_or(0.0),
                        circuit.inductors.ic[j].unwrap_or(0.0),
                    );
                    circuit.add_coupled_inductor_pair(
                        circuit.inductors.branch_indices[i],
                        circuit.inductors.branch_indices[j],
                        device,
                    );
                }
            }
        }
        circuit.couplings = couplings;
        if overlapping {
            check_build_abort(abort)?;
            circuit.validate_overlapping_couplings(self.config.spice_dialect)?;
        }

        // Every SPICE tool loads its junction GMIN beside each junction in
        // every analysis. Each family starts from the value the accepted
        // operating point reads, so harmonic balance, the periodic analyses
        // and a shooting orbit from a bound operating point solve the
        // equations DC solves, whether or not a DC solve runs first. The
        // continuation ladders raise it and set it back.
        circuit.set_semiconductor_junction_gmin(
            self.effective_device_junction_gmin(self.config.convergence_config.gmin_target),
        );
        for jfet in &mut circuit.jfets {
            jfet.set_voltage_limiting_enabled(self.config.device_voltage_limiting);
            jfet.set_physical_constants(crate::constants::PhysicalConstants::CODATA_2018);
            jfet.set_qspice_temperature_law(
                self.config.spice_dialect == SpiceDialect::BestAvailable,
            );
            jfet.set_qspice_gate_gmin(self.config.spice_dialect == SpiceDialect::BestAvailable);
            jfet.set_ngspice_hfet_compatibility(self.config.spice_dialect == SpiceDialect::Ngspice);
        }

        // `.OPTIONS BYPASS`. The bypass predicate wants ngspice's
        // `(CKTreltol, CKTabstol, CKTvoltTol)`, of which `BypassConfig` states
        // only the two the user may retune per-feature: its `reltol` is the
        // relative bound and its `abstol` is the *voltage* floor (it defaults
        // to `VNTOL`, and its own field documentation calls it a voltage
        // tolerance). The current floor has no per-feature spelling, so it
        // comes from the run's convergence tolerance, which is the same
        // `CKTabstol` ngspice compares `cdhat`/`cbhat` against.
        let bypass = &self.config.bypass_config;
        circuit.set_b3soi_bypass_tolerances(bypass.enabled.then_some((
            bypass.reltol,
            self.config.convergence_config.current_abstol,
            bypass.abstol,
        )));

        let has_gshunt = netlist.options.gshunt.is_some_and(|g| g != 0.0)
            || circuit
                .parameter_direction
                .as_ref()
                .is_some_and(|d| d.gshunt.is_some());
        if has_gshunt
            || (has_passive_helpers || !rf_ports.is_empty())
                && (circuit.global_shunt_conductance() != 0.0
                    || self.config.cshunt.is_some()
                    || circuit.parameter_direction.is_some())
        {
            circuit.bind_private_series_nodes(&flat_elements, has_gshunt, abort)?;
        }

        // `.OPTIONS CSHUNT`. ngspice realizes this as one real capacitor from
        // every voltage node to ground (`inppas4.c`), not as a solver
        // conditioning term: the capacitors damp the fast edges a switching
        // deck would otherwise have to resolve, and they change the waveform
        // the deck produces. A deck that asks for CSHUNT and silently does not
        // get it is simulating a different circuit.
        //
        // The node set comes from the flattened elements rather than from
        // `node_map`, which by now also holds the internal nodes devices
        // allocated for themselves. ngspice's pass runs before device setup,
        // so those carry no shunt — and loading a VBIC's internal collector
        // would be a physics change, not damping. Event-driven XSPICE nodes
        // are not voltage nodes and are excluded for the same reason.
        if let Some(cshunt) = self
            .config
            .cshunt
            .filter(|value| value.is_finite() && *value > 0.0)
        {
            let mut shunted: Vec<(crate::NodeId, &str)> = flat_elements
                .iter()
                .flat_map(|element| {
                    // XSPICE instances leave `nodes` empty and carry their
                    // connections in `ports`, so an analog node reached only
                    // through a code model would otherwise take no shunt.
                    // Its digital ports come back too and the event-node
                    // filter below removes them.
                    let ports = match &element.kind {
                        ElementKind::Xspice { ports, .. } => {
                            ports.iter().flat_map(XspicePort::node_names).collect()
                        }
                        _ => Vec::new(),
                    };
                    element
                        .nodes
                        .iter()
                        .map(String::as_str)
                        .chain(ports)
                        .collect::<Vec<&str>>()
                })
                .filter_map(|name| {
                    let node = circuit.get_node_by_name(name)?;
                    (node > 0
                        && !circuit.is_discrete_net(node)
                        && circuit.accepts_global_shunt_at(node - 1))
                    .then_some((node, name))
                })
                .collect();
            shunted.sort_unstable();
            shunted.dedup_by_key(|(node, _)| *node);
            for (node, name) in shunted {
                circuit
                    .capacitors
                    .add_internal(format!("Cshunt.{name}"), node, 0, cshunt);
                if let Some(capture) = &mut circuit.parameter_direction
                    && capture.cshunt.is_some_and(|direction| direction != 0.0)
                {
                    capture.cshunt_rows.push(node - 1);
                }
            }
        }

        if self.config.spice_dialect == SpiceDialect::Xyce {
            circuit
                .finalize_xyce_load_plan()
                .map_err(SimulationError::Circuit)?;
        }

        let projection_result = circuit
            .voltage_sources
            .finalize_constraint_projection(circuit.num_nodes());
        if let Err(error) = projection_result {
            // Preserve SPICE's analysis-time singularity contract. Circuit
            // construction records the invalid projection topology, while the
            // matrix solve remains responsible for diagnosing non-unique ideal
            // source branch currents in its analysis context. If a backend
            // regularizes through that singularity, projection still returns
            // this typed circuit error before publishing a candidate.
            log::debug!("deferring voltage-source topology error to analysis: {error}");
        }

        // A startup card on a compiled module's internal node passed parse
        // time unchecked; the module's nodes exist now.
        if !topology_already_reported() {
            for warning in crate::netlist::unresolved_module_startup_warnings(
                netlist,
                &flat_elements,
                |node| {
                    Self::node_lookup_candidates_in(&instance_bodies, node)
                        .iter()
                        .any(|candidate| circuit.get_node_by_name(candidate).is_some())
                },
            ) {
                log::warn!("{warning}");
            }
        }

        check_build_abort(abort)?;
        if let Some(capture) = &mut circuit.parameter_direction {
            capture.owners = flat_elements;
        }
        circuit.name_metered_discrete_ports_after_their_nets();
        if let Some(reference) = reference {
            return Ok(Elaborated::Reference(reference));
        }
        Ok(Elaborated::Circuit(Box::new(BuiltRfCircuit {
            circuit,
            rf_ports,
            rf_port_origin,
            parallel_sources: flattened.parallel_sources,
        })))
    }
}

/// One elaboration's circuit and the RF ports that elaboration materialized.
///
/// The origin travels with them because a caller that supplied its own
/// reference planes cannot otherwise tell whether they were used or quietly
/// passed over in favour of the deck's own `portnum=` annotations.
pub(super) struct BuiltRfCircuit {
    pub(super) circuit: CircuitData,
    pub(super) parallel_sources: HashMap<String, String>,
    pub(super) rf_ports: Vec<crate::analysis::s_param::MaterializedRfPort>,
    pub(super) rf_port_origin: crate::analysis::s_param::RfPortOrigin,
}

/// The module instances RSpice wrote for PSpice digital primitives, by name.
#[cfg(feature = "veriloga")]
fn pspice_primitive_instances(elements: &[crate::netlist::Element]) -> BTreeSet<&str> {
    elements
        .iter()
        .filter(|element| {
            matches!(
                element.provenance,
                crate::netlist::ElementProvenance::GeneratedPspiceHdl(_)
            )
        })
        .map(|element| element.name.as_str())
        .collect()
}

/// How many discrete endpoints a mixed host's port counts for on its net.
///
/// A pin of a PSpice digital primitive RSpice runs as a module it wrote is a
/// digital node by itself, as it is in PSpice: it counts for two, so an
/// output nothing else reads, such as a flip-flop's unused QBAR, stays on
/// the event kernel with no converter, and a TRISTATE output that releases
/// it leaves no analog node floating. Any other module's port counts once.
#[cfg(feature = "veriloga")]
fn discrete_endpoint_weight(
    host: &crate::xspice::verilog::MixedSignalHost,
    primitives: &BTreeSet<&str>,
) -> usize {
    if primitives.contains(host.instance_name()) {
        2
    } else {
        1
    }
}

/// The deck card of each module instance RSpice wrote for a PSpice CONSTRAINT
/// or PINDLY device, by the instance's scope in upper case, which is the
/// flattened device name its HDL records carry.
#[cfg(feature = "veriloga")]
fn generated_hdl_cards(
    elements: &[crate::netlist::Element],
) -> std::collections::HashMap<String, crate::xspice::verilog::GeneratedHdlInstance> {
    elements
        .iter()
        .filter_map(|element| {
            let crate::netlist::ElementProvenance::GeneratedPspiceHdl(device) = &element.provenance
            else {
                return None;
            };
            let card = crate::config::HdlCard {
                // A device lowered to more than one element names the
                // others `device#part`, as a RAM's write checks are.
                device: element
                    .name
                    .split('#')
                    .next()
                    .unwrap_or(&element.name)
                    .to_owned(),
                path: device
                    .card
                    .path
                    .as_ref()
                    .map(|path| path.display().to_string()),
                line: u32::try_from(device.card.line).unwrap_or(u32::MAX),
                check: None,
            };
            Some((
                element.name.to_ascii_uppercase(),
                crate::xspice::verilog::GeneratedHdlInstance {
                    card,
                    nodes: device.nodes.clone(),
                },
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {

    #[test]
    fn passive_reassignments_replace_numeric_and_deferred_fields() {
        use crate::config::ExpressionDialect;
        let engine = Engine::default();
        for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
            for nested in [false, true] {
                for (tail, expected_r, expected_c, expected_l) in [
                    ("1 VALUE=2 VALUE={q}", 4.0, 4.0, 4.0),
                    ("1 VALUE={q} VALUE=3", 3.0, 3.0, 3.0),
                    ("1 VALUE=2 VALUE=3", 3.0, 3.0, 3.0),
                    ("{q} 3", 3.0, 3.0, 3.0),
                    ("12 M=2 M=3", 4.0, 36.0, 4.0),
                    ("12 M={q} M=3", 4.0, 36.0, 4.0),
                    ("12 M=3 M={q}", 3.0, 48.0, 3.0),
                    ("12 M=3 MULT={q}", 3.0, 48.0, 3.0),
                    ("12 MULT={q} M=3", 4.0, 36.0, 4.0),
                    ("12 SCALE=2 SCALE=3", 36.0, 36.0, 36.0),
                    ("12 SCALE={q} SCALE=3", 36.0, 36.0, 36.0),
                    ("12 SCALE=3 SCALE={q}", 48.0, 48.0, 48.0),
                ] {
                    let body = format!("R1 r 0 {tail}\nC1 c 0 {tail}\nL1 l 0 {tail}");
                    let source = if nested {
                        format!(
                            "Passive replacements\nX1 cell q=4\n.subckt cell q=9\n{body}\n.ends\n.end"
                        )
                    } else {
                        format!("Passive replacements\n.param q=4\n{body}\n.end")
                    };
                    let netlist = Netlist::parse_with_options(
                        &source,
                        crate::netlist::NetlistParseOptions {
                            expression_dialect: dialect,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    for (actual, expected) in [
                        (circuit.resistors.conductances[0].recip(), expected_r),
                        (circuit.capacitors.capacitances[0], expected_c),
                        (circuit.inductors.inductances[0], expected_l),
                    ] {
                        assert_eq!(actual, expected, "{dialect:?} nested={nested}: {tail}");
                    }
                }
                // QSPICE adds a signed value that follows the first one;
                // Xyce lets it replace the first.
                let signed_tail = if matches!(dialect, ExpressionDialect::Xyce) {
                    -5.0
                } else {
                    (3.0_f64 - 0.2).recip()
                };
                for (fields, conductance) in [
                    ("3 VALUE=-.2", -5.0),
                    ("3 R=-.2", -5.0),
                    ("3 -.2", signed_tail),
                    ("R=-.2", -5.0),
                ] {
                    let body = format!("R1 r 0 {fields}");
                    let source = if nested {
                        format!("Signed replacements\nX1 cell\n.subckt cell\n{body}\n.ends\n.end")
                    } else {
                        format!("Signed replacements\n{body}\n.end")
                    };
                    let netlist = Netlist::parse_with_options(
                        &source,
                        crate::netlist::NetlistParseOptions {
                            expression_dialect: dialect,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let circuit = engine.build_circuit(&netlist).unwrap();
                    assert_eq!(
                        circuit.resistors.conductances[0], conductance,
                        "{dialect:?} nested={nested}: {fields}"
                    );
                }
            }
        }
    }

    #[test]
    fn winding_lookup_preserves_card_order_and_mixed_case_names() {
        use std::fmt::Write;
        let mut source = String::from("Many disjoint transformers\n");
        for i in 0..256 {
            writeln!(source, "Lpri{i} a{i} 0 1m\nLsec{i} b{i} 0 4m").unwrap();
        }
        for i in (0..256).rev() {
            writeln!(source, "K{i} lSEC{i} LPRI{i} 0.5").unwrap();
        }
        source.push_str(".end\n");
        let netlist = Netlist::parse(&source).unwrap();
        let circuit = Engine::default().build_circuit(&netlist).unwrap();
        assert_eq!(circuit.coupled_inductor_pairs.len(), 256);
        for (i, pair) in circuit.coupled_inductor_pairs.iter().rev().enumerate() {
            assert_eq!(
                pair.branch1_ordinal,
                circuit.inductors.branch_indices[2 * i + 1]
            );
            assert_eq!(
                pair.branch2_ordinal,
                circuit.inductors.branch_indices[2 * i]
            );
        }
    }

    #[test]
    fn signed_coupling_perfect_flux_rank_survives_square_root_roundoff() {
        for coefficient in [-1.0_f64, -0.999, 0.999, 1.0] {
            // These inductances normalize an authored |k|=1 to slightly below
            // one in binary64, which must not manufacture an independent mode.
            let netlist = Netlist::parse(&format!(
                "perfect mutual rank\nL1 a 0 10m\nL2 b 0 40m\nK1 L1 L2 {coefficient}\n.end\n"
            ))
            .unwrap();
            let circuit = Engine::default().build_circuit(&netlist).unwrap();
            assert_eq!(
                circuit.has_positive_definite_mutual_inductance(),
                coefficient.abs() < 1.0
            );
        }
    }

    #[test]
    fn coupling_groups_reject_duplicate_windings_and_indefinite_flux() {
        for (cards, error) in [
            ("K1 L1 L1 1", "self-coupling"),
            ("K1 L1 L2 l1 0", "self-coupling"),
            ("K1 L1 L2 0.6\nK2 L2 L1 0.6", "duplicate mutual coupling"),
            ("K1 L1 L2 L3 0\nK2 l3 L1 0", "duplicate mutual coupling"),
            ("K1 L1 L2 L3 -1", "positive semidefinite"),
            ("K1 L1 L2 0.8\nK2 L2 L3 0.8", "positive semidefinite"),
            (
                "K1 L1 L2 0.9\nK2 L2 L3 0.9\nK3 L1 L3 -0.9",
                "positive semidefinite",
            ),
            ("K1 L1 L2 1\nK2 L2 L3 0.1", "positive semidefinite"),
        ] {
            let netlist = Netlist::parse(&format!(
                "Invalid mutual group\nL1 a 0 1m\nL2 b 0 2m\nL3 c 0 3m\n{cards}\n.end\n"
            ))
            .unwrap();
            let result = Engine::default().build_circuit(&netlist).unwrap_err();
            assert!(result.to_string().contains(error), "{cards}: {result}");
        }
    }

    #[test]
    fn a_deck_for_xyce_or_ngspice_runs_with_an_indefinite_coupling_group() {
        let deck = "Two of three pairs coupled\nL1 a 0 1m\nL2 b 0 2m\nL3 c 0 3m\nK1 L1 L2 0.75\nK2 L1 L3 0.8\n.end\n";
        let netlist = Netlist::parse(deck).unwrap();
        for dialect in [SpiceDialect::Xyce, SpiceDialect::Ngspice] {
            let config = crate::SimulationConfig::default().with_spice_dialect(dialect);
            Engine::new(config).build_circuit(&netlist).unwrap();
        }
    }

    #[test]
    fn coupling_groups_accept_semidefinite_and_signed_flux() {
        for cards in [
            "K1 L1 L2 L3 -0.5",
            "K1 L1 L2 0.6\nK2 L2 L3 -0.8",
            "K1 L1 L2 1\nK2 L2 L3 -1\nK3 L3 L1 -1",
            "K1 L1 L2 0.9\nK2 L2 L3 -0.9\nK3 L3 L1 -0.9",
        ] {
            let netlist = Netlist::parse(&format!(
                "Valid mutual group\nL1 a 0 10m\nL2 b 0 40m\nL3 c 0 2u\n{cards}\n.end\n"
            ))
            .unwrap();
            Engine::default()
                .build_circuit(&netlist)
                .unwrap_or_else(|err| panic!("{cards}: {err}"));
        }
    }

    #[test]
    fn coupling_pair_expansion_obeys_the_device_limit() {
        let netlist = Netlist::parse(
            "Mutual overlay limit\nL1 a 0 1\nL2 b 0 2\nL3 c 0 3\nL4 d 0 4\nL5 e 0 5\nK1 L1 L2 L3 L4 L5 0.5\n.end\n",
        ).unwrap();
        let mut config = crate::SimulationConfig::default();
        config.resource_limits.max_flattened_elements = 9;
        let error = Engine::new(config).build_circuit(&netlist).unwrap_err();
        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::FlattenedElements,
                requested: 10,
                limit: 9,
            })
        ));
    }

    #[test]
    fn signed_coupling_preserves_resolved_overlays_and_validates_mutations() {
        for coefficient in [-0.5, -0.0, 0.0, 0.5, 1.0] {
            let netlist = Netlist::parse(&format!(
                "signed mutual overlays\n.param coupling={coefficient}\nL1 a 0 1\nL2 b 0 4\nL3 c 0 16\nK1 L1 L2 L3 {{coupling}}\n.end\n"
            )).unwrap();
            let circuit = Engine::default().build_circuit(&netlist).unwrap();
            assert_eq!(circuit.couplings[0].coefficient, coefficient);
            assert_eq!(circuit.coupled_inductor_pairs.len(), 3);
            for (pair, geometric_mean) in circuit.coupled_inductor_pairs.iter().zip([2.0, 4.0, 8.0])
            {
                assert_eq!(pair.device.k, coefficient);
                assert_eq!(pair.device.m, coefficient * geometric_mean);
            }
        }
        for invalid in [
            -1.01,
            1.01,
            Value::NAN,
            Value::INFINITY,
            Value::NEG_INFINITY,
        ] {
            let mut netlist =
                Netlist::parse("mutated coupling\nL1 a 0 1\nL2 b 0 4\nK1 L1 L2 0.5\n.end\n")
                    .unwrap();
            let ElementKind::Coupling { coefficient, .. } = &mut netlist.elements[2].kind else {
                panic!("coupling fixture");
            };
            *coefficient = invalid;
            let error = Engine::default().build_circuit(&netlist).unwrap_err();
            assert!(
                error.to_string().contains("coupling coefficient K1="),
                "{error}"
            );
        }
    }

    #[test]
    fn classic_mos_series_scaling_preserves_representable_extremes() {
        for level in [1, 2, 3, 4, 5, 6, 9] {
            for (model, geometry, expected) in [
                ("RSH=1e200", "NRD=1e200 NRS=0 M=1e200", 1e200),
                ("RSH=1e-200", "NRD=1e-120 NRS=0 M=1e-200", 1e-120),
                ("RSH=1e-120", "NRD=1e-200 NRS=0 M=1e-200", 1e-120),
                ("RSH=1e-200", "NRD=1e-200 NRS=0 M=1e-100", 1e-300),
                ("RD=1e-200 RS=0", "M=1e100", 1e-300),
                ("RD=1e200 RS=0", "M=1e-100", 1e300),
            ] {
                let netlist = Netlist::parse(&format!(
                    "MOS series scaling\nVD d 0 0\nVG g 0 0\nM1 d g 0 0 mm W=1u L=1u {geometry}\n.model mm NMOS(LEVEL={level} TOX=0.03 {model})\n.end\n"
                )).unwrap();
                // LEVEL=5 is ngspice's BSIM2; the Best dialect runs it on EKV 2.6.
                let dialect = if level == 5 {
                    SpiceDialect::Ngspice
                } else {
                    SpiceDialect::BestAvailable
                };
                let circuit =
                    Engine::new(crate::SimulationConfig::default().with_spice_dialect(dialect))
                        .build_circuit(&netlist)
                        .unwrap();
                assert_eq!(circuit.resistors.len(), 1);
                let actual = circuit.resistors.reported_resistances[0];
                assert!(
                    (actual / expected - 1.0).abs() < 1e-14,
                    "L{level} {model} {geometry}: {actual:e} vs {expected:e}"
                );
                let conductance = circuit.resistors.conductances[0];
                assert!(conductance.is_finite() && conductance > 0.0);
                assert!((conductance * expected - 1.0).abs() < 1e-14);
            }
        }
    }
    use super::*;
    use crate::SimulationConfig;

    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    #[test]
    fn simparam_environment_receives_nominal_temperature_and_junction_options() {
        for option in [None, Some(1e-6)] {
            let mut netlist = Netlist::parse("PNJMAXI context\nR1 out 0 1k\n.end\n").unwrap();
            netlist.options.device_pnjmaxi = option;
            netlist.options.tnom = Some(-40.0);
            let engine = Engine::default();
            let mut circuit = engine.build_circuit(&netlist).unwrap();
            assert_eq!(
                circuit.generated_simulation_parameters.get("tnom"),
                Some(-40.0)
            );
            assert_eq!(
                circuit.generated_simulation_parameters.get("gmin"),
                Some(engine.config.convergence_config.junction_gmin_target)
            );
            circuit.generated_simulation_parameters.set_gmin(1e-9);
            assert_eq!(
                circuit.generated_simulation_parameters.get("pnjmaxi"),
                option
            );
        }
    }

    /// `$simparam` answers every value the deck fixes for the run.
    #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
    #[test]
    fn simparam_environment_receives_the_deck_tolerances_and_scale() {
        let netlist = Netlist::parse(
            "tolerances\nR1 out 0 1k\n.options scale=1e-6 abstol=1e-10 reltol=1e-4 \
             vntol=1e-5 chgtol=1e-13\n.end\n",
        )
        .unwrap();
        let engine = Engine::new(crate::engine::resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&netlist.options),
            &crate::engine::SimulationConfigOverrides::default(),
        ));
        let circuit = engine.build_circuit(&netlist).unwrap();
        assert_eq!(circuit.generated_simulation_parameters.get("reltol"), None);
        for (name, value) in [
            ("scale", 1e-6),
            ("abstol", 1e-10),
            ("vntol", 1e-5),
            ("chgtol", 1e-13),
        ] {
            assert_eq!(
                circuit.generated_simulation_parameters.get(name),
                Some(value),
                "{name}"
            );
        }
    }

    #[test]
    fn generated_auto_bridge_decks_inherit_resource_limits() {
        let generated = "generated bridge\n.model adc adc_bridge\n.end\n";
        let limits =
            ResourceLimits::default().with(|limits| limits.max_netlist_bytes = generated.len() - 1);

        assert!(matches!(
            parse_generated_xspice_auto_bridge_deck(
                generated,
                None,
                false,
                limits,
                &NoAbort,
            ),
            Err(ParseWithAbortError::Parse(ParseError::ResourceLimit(
                ResourceLimitError {
                    resource: ResourceKind::NetlistBytes,
                    requested,
                    limit,
                }
            ))) if requested == generated.len() && limit == generated.len() - 1
        ));
    }

    #[test]
    fn generated_auto_bridge_resistor_retains_raw_reportable_value() {
        let generated = Netlist::parse(
            "generated bridge resistor\n\
             RAUTO bridge 0 8 RMOD M=2 TEMP=37\n\
             .model RMOD R (R=3 TC1=0.1 TNOM=27)\n\
             .end\n",
        )
        .expect("generated bridge resistor deck parses");
        let element = generated
            .elements
            .iter()
            .find(|element| element.name.eq_ignore_ascii_case("RAUTO"))
            .expect("generated resistor exists");
        let mut circuit = CircuitData::new();

        add_generated_xspice_auto_bridge_resistor(
            &mut circuit,
            &ModelResolution::new(&generated, &NoAbort),
            element,
            crate::constants::TEMP_REFERENCE,
            SpiceDialect::Xyce,
        )
        .expect("generated resistor is added to the auto-bridge subcircuit");

        assert_eq!(circuit.resistors.names, ["RAUTO"]);
        assert_eq!(
            circuit.resistors.conductances[0].recip().to_bits(),
            24.0_f64.to_bits()
        );
        assert_eq!(
            circuit.resistors.reported_resistances[0].to_bits(),
            8.0_f64.to_bits()
        );
    }

    #[test]
    fn generated_auto_bridge_resistor_noise_metadata_matches_branch_and_nodal_storage() {
        let build = |zero_resistance_tolerance: Value, dialect| {
            let generated = Netlist::parse(&format!(
                "generated bridge resistor noise metadata\n\
                 RAUTO bridge 0 0.6 RMOD AC=1.2 TEMP=37 DTEMP=999 NOISY=0\n\
                 .model RMOD R (KF=2e-12 AF=1.3 EF=0.8 TNOM=27)\n\
                 .options device zeroresistancetol={zero_resistance_tolerance}\n\
                 .end\n"
            ))
            .expect("generated bridge resistor deck parses");
            let element = generated
                .elements
                .iter()
                .find(|element| element.name.eq_ignore_ascii_case("RAUTO"))
                .expect("generated resistor exists");
            let mut circuit = CircuitData::new();
            add_generated_xspice_auto_bridge_resistor(
                &mut circuit,
                &ModelResolution::new(&generated, &NoAbort),
                element,
                crate::constants::TEMP_REFERENCE,
                dialect,
            )
            .expect("generated resistor is added to the auto-bridge subcircuit");
            circuit
        };

        for (dialect, expected) in [
            (SpiceDialect::BestAvailable, 310.15),
            (SpiceDialect::Ngspice, 337.15),
            (SpiceDialect::Xyce, 337.15),
        ] {
            assert_eq!(
                build(0., dialect).resistor_absolute_noise_temperature(0),
                Some(expected)
            );
            assert_eq!(
                build(1., dialect)
                    .resistor_branches
                    .absolute_noise_temperatures[0],
                Some(expected)
            );
        }
        let nodal = build(0.0, SpiceDialect::Xyce);
        let branch = build(1.0, SpiceDialect::Xyce);
        assert_eq!(nodal.resistors.len(), 1);
        assert_eq!(branch.resistor_branches.len(), 1);
        assert_eq!(
            nodal
                .resistors
                .small_signal_conductance(0)
                .recip()
                .to_bits(),
            branch.resistor_branches.small_signal_resistances[0].to_bits()
        );
        assert_eq!(
            nodal.resistor_absolute_noise_temperature(0),
            branch.resistor_branches.absolute_noise_temperatures[0]
        );
        assert_eq!(
            nodal.resistors.noise_temperature_offsets[0].to_bits(),
            branch.resistor_branches.noise_temperature_offsets[0].to_bits()
        );
        assert_eq!(nodal.resistors.noisy[0], branch.resistor_branches.noisy[0]);
        assert_eq!(
            nodal.resistors.flicker[0],
            branch.resistor_branches.flicker[0]
        );
    }

    #[test]
    fn xyce_device_minimums_reach_legacy_diode_construction() {
        let deck = "minimum diode defaults\n\
            .options device minres=1 mincap=1n\n\
            V1 in 0 1\n\
            D1 in 0 D\n\
            .model D D IS=1e-14\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("minimum diode deck parses");
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("minimum diode deck builds");
        let [diode] = circuit.diodes.devices.as_slice() else {
            panic!("expected one diode");
        };
        assert_eq!(diode.rs, 0.0);
        assert_eq!(diode.cj0, 1.0e-9);
        let rs_index = circuit
            .resistors
            .names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("D1.__rs"))
            .expect("MINRES creates the diode series resistor");
        assert_eq!(circuit.resistors.conductances[rs_index], 1.0);
    }

    #[test]
    fn xyce_jfet_inherits_global_tnom_and_keeps_b_distinct_from_beta() {
        let deck = "Xyce JFET model options\n\
            .options tnom=-40\n\
            VDS d 0 1\n\
            VGS g 0 0\n\
            J1 d g 0 JMOD\n\
            .model JMOD NJF LEVEL=1 B=0.605\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("Xyce JFET deck parses");
        let config = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let circuit = Engine::new(config)
            .build_circuit(&netlist)
            .expect("Xyce JFET deck builds");
        let [jfet] = circuit.jfets.as_slice() else {
            panic!("expected one native JFET");
        };
        assert_eq!(jfet.params.tnom.to_bits(), (-40.0_f64 + 273.15).to_bits());
        assert_eq!(jfet.params.beta.to_bits(), 1.0e-4_f64.to_bits());
        assert_eq!(jfet.params.mes_b.to_bits(), 0.605_f64.to_bits());
        assert!(matches!(
            jfet.params.channel_model,
            JfetChannelModel::XyceSydney
        ));
    }

    #[test]
    fn xyce_four_node_s_iswitch_uses_implicit_voltage_control_and_current_thresholds() {
        let deck = "Xyce four-node S with ISWITCH model\n\
            V1 1 0 5\n\
            VCTRL 3 0 0\n\
            S1 1 2 3 0 ISW\n\
            R1 2 0 1k\n\
            .model ISW ISWITCH (RON=2 ROFF=3MEG ION=10m IOFF=1m IHON=11m IHOFF=.5m)\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("four-node ISWITCH deck parses");
        let config = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let circuit = Engine::new(config)
            .build_circuit(&netlist)
            .expect("four-node ISWITCH deck builds through Xyce's unified switch semantics");

        assert!(circuit.vswitches.is_empty());
        assert!(circuit.iswitches.is_empty());
        let [switch] = circuit.generic_switches.as_slice() else {
            panic!("expected one expression-controlled switch");
        };
        assert_eq!(switch.ron.to_bits(), 2.0_f64.to_bits());
        assert_eq!(switch.roff.to_bits(), 3.0e6_f64.to_bits());
        assert_eq!(switch.on.to_bits(), 10.0e-3_f64.to_bits());
        assert_eq!(switch.off.to_bits(), 0.5e-3_f64.to_bits());
        assert_eq!(switch.onh.to_bits(), 11.0e-3_f64.to_bits());
        assert_eq!(switch.offh.to_bits(), 0.0_f64.to_bits());
        assert!(switch.hysteresis_enabled);
        assert!(switch.program.node_map.contains_key("3"));
        assert_eq!(switch.program.node_map.len(), 2);
    }

    #[test]
    fn xyce_explicit_s_iswitch_keeps_general_expression_control() {
        let deck = "Xyce explicit S with ISWITCH model\n\
            V1 1 0 5\n\
            VCTRL 3 0 0\n\
            S1 1 2 ISW CONTROL={V(3)+TIME}\n\
            R1 2 0 1k\n\
            .model ISW ISWITCH (RON=2 ROFF=3MEG ION=10m IOFF=1m IHON=11m IHOFF=.5m)\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("explicit ISWITCH deck parses");
        let config = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let circuit = Engine::new(config)
            .build_circuit(&netlist)
            .expect("explicit ISWITCH accepts Xyce's general scalar CONTROL expression");

        assert!(circuit.vswitches.is_empty());
        assert!(circuit.iswitches.is_empty());
        let [switch] = circuit.generic_switches.as_slice() else {
            panic!("expected one expression-controlled switch");
        };
        assert_eq!(switch.ron.to_bits(), 2.0_f64.to_bits());
        assert_eq!(switch.roff.to_bits(), 3.0e6_f64.to_bits());
        assert_eq!(switch.on.to_bits(), 10.0e-3_f64.to_bits());
        assert_eq!(switch.off.to_bits(), 0.5e-3_f64.to_bits());
        assert_eq!(switch.onh.to_bits(), 11.0e-3_f64.to_bits());
        assert_eq!(switch.offh.to_bits(), 0.0_f64.to_bits());
        assert!(switch.hysteresis_enabled);
        assert!(switch.program.node_map.contains_key("3"));
        assert_eq!(switch.program.node_map.len(), 1);
    }

    #[test]
    fn xyce_switch_family_defaults_and_hysteresis_precedence_are_exact() {
        let deck = "Xyce switch family projection\n\
            SDEFAULT 1 2 3 0 IDEFAULT\n\
            SCOLLIDE 1 4 3 0 ICOLLIDE\n\
            SREVERSED 1 7 3 0 IREVERSED\n\
            SGENERIC 1 5 3 0 IGENERIC\n\
            SVDEFAULT 1 6 3 0 VDEFAULT_MODEL\n\
            .model IDEFAULT ISWITCH\n\
            .model ICOLLIDE ISWITCH (ION=10m IOFF=1m ON=20m OFF=2m IHON=30m IHOFF=3m ONH=40m OFFH=4m)\n\
            .model IREVERSED ISWITCH (ION=10m IHOFF=3m IOFF=1m)\n\
            .model IGENERIC ISWITCH (ON=20m OFF=2m ONH=40m OFFH=4m)\n\
            .model VDEFAULT_MODEL VSWITCH\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("switch-family projection deck parses");
        let config = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let circuit = Engine::new(config)
            .build_circuit(&netlist)
            .expect("all Xyce switch families build through the unified implementation");

        assert!(circuit.vswitches.is_empty());
        assert!(circuit.iswitches.is_empty());
        assert_eq!(circuit.generic_switches.len(), 5);
        let find = |name: &str| {
            circuit
                .generic_switches
                .iter()
                .find(|switch| switch.name.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("missing switch {name}"))
        };

        let current_default = find("SDEFAULT");
        assert_eq!(current_default.on.to_bits(), 1.0e-3_f64.to_bits());
        assert_eq!(current_default.off.to_bits(), 0.0_f64.to_bits());
        assert_eq!(current_default.onh.to_bits(), 1.0e-3_f64.to_bits());
        assert_eq!(current_default.offh.to_bits(), 0.0_f64.to_bits());
        assert!(!current_default.hysteresis_enabled);

        let collisions = find("SCOLLIDE");
        assert_eq!(collisions.on.to_bits(), 20.0e-3_f64.to_bits());
        assert_eq!(collisions.off.to_bits(), 2.0e-3_f64.to_bits());
        assert_eq!(collisions.onh.to_bits(), 30.0e-3_f64.to_bits());
        assert_eq!(collisions.offh.to_bits(), 0.0_f64.to_bits());
        assert!(collisions.hysteresis_enabled);

        let reversed_alias_order = find("SREVERSED");
        assert_eq!(reversed_alias_order.off.to_bits(), 1.0e-3_f64.to_bits());
        assert_eq!(reversed_alias_order.offh.to_bits(), 0.0_f64.to_bits());
        assert!(reversed_alias_order.hysteresis_enabled);

        let generic_hysteresis = find("SGENERIC");
        assert_eq!(generic_hysteresis.on.to_bits(), 20.0e-3_f64.to_bits());
        assert_eq!(generic_hysteresis.off.to_bits(), 2.0e-3_f64.to_bits());
        assert_eq!(generic_hysteresis.onh.to_bits(), 20.0e-3_f64.to_bits());
        assert_eq!(generic_hysteresis.offh.to_bits(), 2.0e-3_f64.to_bits());
        assert!(generic_hysteresis.hysteresis_enabled);

        let voltage_default = find("SVDEFAULT");
        assert_eq!(voltage_default.on.to_bits(), 1.0_f64.to_bits());
        assert_eq!(voltage_default.off.to_bits(), 0.0_f64.to_bits());
        assert_eq!(voltage_default.onh.to_bits(), 1.0_f64.to_bits());
        assert_eq!(voltage_default.offh.to_bits(), 0.0_f64.to_bits());
        assert!(!voltage_default.hysteresis_enabled);
    }

    #[test]
    fn four_node_s_iswitch_normalization_is_xyce_scoped() {
        let deck = "non-Xyce four-node S with ISWITCH model\n\
            S1 1 2 3 0 ISW\n\
            .model ISW ISWITCH (RON=1 ROFF=1MEG ION=10m IOFF=0)\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("four-node ISWITCH deck parses");
        let error = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect_err("Xyce four-node normalization must not leak into other dialects");
        assert!(error.to_string().contains("ISWITCH"));
        assert!(error.to_string().contains("Voltage-controlled switch"));
    }

    #[test]
    fn xyce_unified_switch_rejects_noncanonical_native_switch_parameters() {
        for (model_type, parameter) in [("VSWITCH", "VT=0"), ("ISWITCH", "IT=1m")] {
            let deck = format!(
                "Xyce unified switch parameter policy\nS1 1 2 3 0 SMOD\n.model SMOD {model_type} ({parameter})\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("switch parameter-policy deck parses");
            let config = SimulationConfig {
                spice_dialect: SpiceDialect::Xyce,
                ..Default::default()
            };
            let error = Engine::new(config)
                .build_circuit(&netlist)
                .expect_err("Xyce's unified switch must reject unregistered native parameters");
            assert!(
                error
                    .to_string()
                    .contains("does not support model parameter")
            );
            assert!(
                error
                    .to_string()
                    .contains(parameter.split('=').next().unwrap())
            );
        }
    }

    #[test]
    fn xyce_unified_switch_rejects_noncanonical_model_aliases() {
        for (syntax, model_type) in [
            ("S1 1 2 3 0 SMOD", "SW"),
            ("S1 1 2 3 0 SMOD", "VSW"),
            ("S1 1 2 SMOD CONTROL={V(3)}", "ISW"),
            ("S1 1 2 SMOD CONTROL={V(3)}", "CSW"),
        ] {
            let deck = format!(
                "Xyce strict switch model names\n{syntax}\n.model SMOD {model_type}\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("switch alias-policy deck parses");
            let config = SimulationConfig {
                spice_dialect: SpiceDialect::Xyce,
                ..Default::default()
            };
            let error = Engine::new(config)
                .build_circuit(&netlist)
                .expect_err("Xyce switch syntax must reject unregistered model aliases");
            assert!(error.to_string().contains(model_type));
            assert!(
                error
                    .to_string()
                    .contains("expected SWITCH, VSWITCH, ISWITCH")
            );
        }
    }

    #[test]
    fn archived_gp_thermal_voltage_is_independent_of_input_dialect_and_diode_law() {
        use crate::config::JunctionConstants::{Codata2014, Si, Spice3};
        use crate::constants::PhysicalConstants;
        let deck = Netlist::parse(
            "GP voltage\nV1 c 0 1\nV2 b 0 .6\nQ1 c b 0 qmod\n.model qmod NPN (IS=1e-16)\n.end\n",
        )
        .unwrap();
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            for (gp_constants, pair) in [
                (Si, PhysicalConstants::CODATA_2018),
                (Spice3, PhysicalConstants::XYCE_7_10),
                (Codata2014, PhysicalConstants::NGSPICE_46),
            ] {
                let engine = Engine::new(SimulationConfig {
                    gp_constants,
                    diode_constants: if gp_constants == Si { Spice3 } else { Si },
                    ..SimulationConfig::default().with_spice_dialect(dialect)
                });
                let mut circuit = engine.build_circuit(&deck).unwrap();
                let bjt = &mut circuit.bjts.devices[0];
                for temperature in [300.15, 288.15, 348.15] {
                    bjt.set_temperature(temperature);
                    let expected = pair.boltzmann * temperature / pair.electron_charge;
                    assert!(
                        (bjt.vt - expected).abs() < 1e-15,
                        "{dialect:?} {gp_constants:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn native_bjt_inherits_global_tnom_and_model_tnom_overrides_it() {
        for (model_suffix, expected_celsius) in [("BF=100", -40.0), ("BF=100 TNOM=27", 27.0)] {
            let deck = format!(
                "BJT nominal temperature precedence\n.options tnom=-40\nV1 c 0 1\nQ1 c b 0 QMOD\n.model QMOD NPN ({model_suffix})\n.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("BJT TNOM precedence deck parses");
            let config = SimulationConfig {
                spice_dialect: SpiceDialect::Xyce,
                ..Default::default()
            };
            let circuit = Engine::new(config)
                .build_circuit(&netlist)
                .expect("BJT TNOM precedence deck builds");
            let [bjt] = circuit.bjts.devices.as_slice() else {
                panic!("expected one native BJT");
            };
            assert_eq!(
                bjt.tnom.to_bits(),
                crate::constants::celsius_to_kelvin(expected_celsius).to_bits()
            );
        }
    }

    #[test]
    fn global_nominal_temperature_is_validated_without_device_models() {
        let deck = "Global nominal temperature\nV1 p 0 1\n.end\n";
        let mut netlist = Netlist::parse(deck).expect("model-free fixture parses");
        for spice_dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let engine = Engine::new(SimulationConfig {
                spice_dialect,
                ..Default::default()
            });
            for tnom in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -273.15, -300.0] {
                netlist.options.tnom = Some(tnom);
                let error = engine
                    .build_circuit(&netlist)
                    .expect_err("invalid global TNOM must fail without a semiconductor model");
                assert!(error.to_string().contains("TNOM"), "{error}");
                assert!(error.to_string().contains("finite"), "{error}");
                assert!(error.to_string().contains("absolute zero"), "{error}");
            }
            for tnom in [(-273.15_f64).next_up(), -40.0, -0.0, 0.0, 27.0, 125.0] {
                netlist.options.tnom = Some(tnom);
                engine
                    .build_circuit(&netlist)
                    .unwrap_or_else(|error| panic!("valid TNOM={tnom} failed: {error}"));
            }
        }
    }

    #[test]
    fn native_bjt_rejects_invalid_effective_tnom() {
        let deck = "BJT invalid nominal temperature\n\
            V1 c 0 1\n\
            Q1 c b 0 QMOD\n\
            .model QMOD NPN (BF=100)\n\
            .end\n";
        let config = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };

        let mut invalid_model = Netlist::parse(deck).expect("BJT invalid-model fixture parses");
        invalid_model.models[0]
            .params
            .push(("TNOM".to_string(), -273.15));
        let model_error = Engine::new(config.clone())
            .build_circuit(&invalid_model)
            .expect_err("absolute-zero BJT model TNOM must fail");
        assert!(model_error.to_string().contains("TNOM"), "{model_error}");
        assert!(
            model_error.to_string().contains("absolute zero"),
            "{model_error}"
        );

        let mut invalid_global = Netlist::parse(deck).expect("BJT invalid-global fixture parses");
        invalid_global.options.tnom = Some(f64::NAN);
        let global_error = Engine::new(config)
            .build_circuit(&invalid_global)
            .expect_err("non-finite global BJT TNOM must fail");
        assert!(global_error.to_string().contains("TNOM"), "{global_error}");
        assert!(
            global_error.to_string().contains("finite"),
            "{global_error}"
        );
    }

    #[test]
    fn voltlim_false_builds_native_bjts_and_rejects_unimplemented_families() {
        let mut config = SimulationConfig {
            device_voltage_limiting: false,
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let bjt = Netlist::parse(
            "legacy BJT raw limiting\nV1 c 0 1\nQ1 c c 0 QMOD\n.model QMOD NPN LEVEL=1\n.end\n",
        )
        .expect("legacy BJT fixture parses");
        let circuit = Engine::new(config.clone())
            .build_circuit(&bjt)
            .expect("legacy GP BJT supports VOLTLIM=0");
        let [device] = circuit.bjts.devices.as_slice() else {
            panic!("expected one native BJT");
        };
        assert!(!device.uses_legacy_junction_limiting());

        let vbic = Netlist::parse(
            "VBIC raw limiting\nV1 c 0 1\nQ1 c c 0 QMOD\n.model QMOD NPN LEVEL=4\n.end\n",
        )
        .expect("VBIC fixture parses");
        Engine::new(config.clone())
            .build_circuit(&vbic)
            .expect("VBIC supports VOLTLIM=0");

        config.device_voltage_limiting = true;
        Engine::new(config)
            .build_circuit(&bjt)
            .expect("default limiter policy remains buildable");
    }

    /// A geometry sitting exactly on a shared bin edge takes the bin it
    /// starts, whatever order the cards are declared in.
    ///
    /// HSPICE and Spectre bin half-open, `min <= x < max`. ngspice's ranges
    /// are inclusive at both ends, but it prepends every model to its table
    /// (`inpmkmod.c`) and returns the first match, so the last-declared card
    /// wins: for a foundry table written in ascending order, the upper bin.
    /// ngspice 46 measured on two BSIM4 bins meeting at L=1u: the device at
    /// L=1u takes the `lmin=1u` card. The wrong bin swaps in a different
    /// parameter set, visible as drain current, not as an error.
    #[test]
    fn a_geometry_on_a_bin_boundary_takes_the_bin_it_starts() {
        let cards = [
            ".model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n",
            ".model NCH.1 NMOS LEVEL=1 LMIN=0.5u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n",
        ];
        for (first, second) in [(cards[0], cards[1]), (cards[1], cards[0])] {
            let deck = format!(
                "binned mosfet\nV1 d 0 1\nM1 d d 0 0 NCH W=1u L=0.5u\n{first}{second}.end\n"
            );
            let netlist = Netlist::parse(&deck).expect("binned deck parses");
            let circuit = Engine::new(SimulationConfig::default())
                .build_circuit(&netlist)
                .expect("binned deck builds");
            let [mosfet] = circuit.mosfets.devices.as_slice() else {
                panic!("expected one mosfet");
            };
            assert!(
                (mosfet.vto - 0.9).abs() < 1e-9,
                "L on the shared edge must take the bin starting there, got VTO={}",
                mosfet.vto
            );
        }
    }

    #[test]
    fn nfin_is_a_first_class_bin_axis_for_selection_and_inspection() {
        let deck = "nfin-binned mosfet\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L=0.5u NFIN=4\n\
             .model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=1u WMIN=0.5u WMAX=2u NFINMIN=1 NFINMAX=4 VTO=0.4\n\
             .model NCH.1 NMOS LEVEL=1 LMIN=0.28u LMAX=1u WMIN=0.5u WMAX=2u NFINMIN=4 NFINMAX=8 VTO=0.9\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("NFIN-binned deck parses");
        let inspection = Engine::new(SimulationConfig::default())
            .inspect_model_bins(&netlist)
            .expect("NFIN-binned deck inspects");
        let [instance] = inspection.instances.as_slice() else {
            panic!("expected one inspected MOS instance");
        };
        assert_eq!(instance.nfin, Some(4.0));
        assert_eq!(instance.selected_model, "NCH.1");
        assert_eq!(instance.selection, ModelBinSelectionKind::SharedBoundary);
        assert_eq!(inspection.cards[0].geometry.nfin.min, Some(1.0));
        assert_eq!(inspection.cards[0].geometry.nfin.max, Some(4.0));

        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("NFIN bin selection builds");
        let [mosfet] = circuit.mosfets.devices.as_slice() else {
            panic!("expected one mosfet");
        };
        assert!(
            (mosfet.vto - 0.9).abs() < 1e-9,
            "NFIN shared edge must take the bin starting there, got VTO={}",
            mosfet.vto
        );
    }

    #[test]
    fn model_bin_inspection_reports_expression_resolved_cards_and_shared_edges() {
        let deck = "inspected binned mosfet\n\
             .param LLO=0.28u LEDGE=0.5u LHI=1.2u\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L={LEDGE} M=2\n\
             .model NCH.0 NMOS LEVEL=1 LMIN={LLO} LMAX={LEDGE} WMIN=0.5u WMAX=2u VTO=0.4\n\
             .model NCH.1 NMOS LEVEL=1 LMIN={LEDGE} LMAX={LHI} WMIN=0.5u WMAX=2u VTO=0.9\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("binned inspection deck parses");
        let inspection = Engine::new(SimulationConfig::default())
            .inspect_model_bins(&netlist)
            .expect("binned inspection succeeds");

        assert_eq!(inspection.cards.len(), 2);
        assert_eq!(inspection.cards[0].model, "NCH.0");
        assert_eq!(inspection.cards[0].family, "NCH");
        assert_eq!(inspection.cards[0].geometry.length.min, Some(0.28e-6));
        assert_eq!(inspection.cards[0].geometry.length.max, Some(0.5e-6));
        let [instance] = inspection.instances.as_slice() else {
            panic!("expected one inspected MOS instance");
        };
        assert_eq!(instance.element, "M1");
        assert_eq!(instance.requested_model, "NCH");
        assert_eq!(instance.selected_model, "NCH.1");
        assert_eq!(instance.selection, ModelBinSelectionKind::SharedBoundary);
        assert_eq!(instance.match_count, 2);
        assert_eq!(instance.length, Some(0.5e-6));
        assert_eq!(instance.width, Some(1.0e-6));
        assert_eq!(instance.multiplier, Some(2.0));
    }

    #[test]
    fn model_bin_inspection_audits_unreferenced_cards() {
        let deck = "unreferenced binned family\n\
             V1 d 0 1\n\
             R1 d 0 1k\n\
             .model UNUSED.0 NMOS LEVEL=1 LMIN=0.1u LMAX=0.2u WMIN=0.5u WMAX=2u\n\
             .model UNUSED.1 NMOS LEVEL=1 LMIN=0.2u LMAX=0.4u WMIN=0.5u WMAX=2u\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("unreferenced bin deck parses");
        let inspection = Engine::new(SimulationConfig::default())
            .inspect_model_bins(&netlist)
            .expect("unreferenced cards remain auditable");

        assert_eq!(inspection.cards.len(), 2);
        assert!(inspection.instances.is_empty());
        assert!(inspection.cards.iter().all(|card| card.family == "UNUSED"));
    }

    #[test]
    fn a_positive_area_model_bin_overlap_fails_closed() {
        let deck = "ambiguous binned mosfet\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L=0.5u\n\
             .model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.7u WMIN=0.5u WMAX=2u VTO=0.4\n\
             .model NCH.1 NMOS LEVEL=1 LMIN=0.4u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("ambiguous bin deck parses");
        let error = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect_err("positive-area bin overlap must block circuit construction");
        let message = error.to_string();
        assert!(message.contains("MOSFET 'M1'"));
        assert!(message.contains("model family 'NCH' is ambiguous"));
        assert!(message.contains("'NCH.0' and 'NCH.1'"));
        assert!(message.contains("positive-area bin region"));
    }

    /// Construction refuses the first instance no bin covers; the coverage
    /// query names every one, at the geometry it was evaluated at, with the
    /// card nearest to it. A covered instance and an exact card are not gaps.
    #[test]
    fn every_uncovered_bin_instance_is_named_with_its_nearest_card() {
        let deck = "uncovered binned mosfets\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L=0.1u\n\
             M2 d d 0 0 NCH W=1u L=0.5u\n\
             M3 d d 0 0 NCH W=5u L=0.5u\n\
             M4 d d 0 0 NCH.0 W=5u L=0.1u\n\
             .model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n\
             .model NCH.1 NMOS LEVEL=1 LMIN=0.5u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("uncovered bin deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let message = engine
            .build_circuit(&netlist)
            .expect_err("an uncovered instance blocks construction")
            .to_string();
        assert!(
            message.contains("MOSFET 'M1' geometry is uncovered"),
            "{message}"
        );

        let gaps = engine
            .model_bin_coverage_gaps(&netlist, &NoAbort)
            .expect("well-formed cards inspect");
        let named: Vec<&str> = gaps.iter().map(|gap| gap.element.as_str()).collect();
        assert_eq!(named, ["M1", "M3"]);
        let near = |value: Option<f64>, expected: f64| {
            value.is_some_and(|value| (value - expected).abs() < 1e-15)
        };
        assert_eq!(gaps[0].family, "NCH");
        assert!(near(gaps[0].length, 0.1e-6), "{:?}", gaps[0]);
        assert!(near(gaps[0].width, 1.0e-6), "{:?}", gaps[0]);
        assert_eq!(gaps[0].nearest.model, "NCH.0");
        assert!(near(gaps[0].nearest.geometry.length.min, 0.28e-6));
        assert!(near(gaps[1].nearest.geometry.width.max, 2.0e-6));

        // The decisions name the same gaps and keep every covered instance's
        // bin, which the all-or-nothing inspection refuses to report.
        assert!(engine.inspect_model_bins(&netlist).is_err());
        let decisions = engine
            .inspect_model_bin_decisions(&netlist)
            .expect("well-formed cards inspect");
        assert_eq!(decisions.gaps, gaps);
        let decided: Vec<(&str, &str)> = decisions
            .inspection
            .instances
            .iter()
            .map(|instance| (instance.element.as_str(), instance.selected_model.as_str()))
            .collect();
        assert_eq!(decided, [("M2", "NCH.1"), ("M4", "NCH.0")]);
        assert_eq!(decisions.inspection.cards.len(), 2);
    }

    /// With every instance covered, the decisions are the inspection.
    #[test]
    fn covered_bin_decisions_are_the_inspection() {
        let deck = "covered binned mosfets\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L=0.3u\n\
             M2 d d 0 0 NCH W=1u L=0.8u\n\
             .model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n\
             .model NCH.1 NMOS LEVEL=1 LMIN=0.5u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("covered bin deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let decisions = engine
            .inspect_model_bin_decisions(&netlist)
            .expect("covered cards inspect");
        assert!(decisions.gaps.is_empty());
        assert_eq!(
            decisions.inspection,
            engine
                .inspect_model_bins(&netlist)
                .expect("covered cards inspect")
        );
    }

    /// A Stop raised at any point of the coverage scan ends it there, with no
    /// gap list: the scan flattens and resolves under the caller's abort, and
    /// asks it again before each instance.
    #[test]
    fn a_stopped_coverage_scan_names_no_gaps() {
        use crate::abort_signal::CountingAbort;

        let mut deck = String::from("uncovered binned mosfets\nV1 d 0 1\n");
        for index in 0..40 {
            deck.push_str(&format!("M{index} d d 0 0 NCH W=1u L=0.1u\n"));
        }
        deck.push_str(
            ".model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n.end\n",
        );
        let netlist = Netlist::parse(&deck).expect("uncovered bin deck parses");
        let engine = Engine::new(SimulationConfig::default());
        let unstopped = CountingAbort::new(usize::MAX);
        let gaps = engine
            .model_bin_coverage_gaps(&netlist, &unstopped)
            .expect("well-formed cards inspect");
        assert_eq!(gaps.len(), 40);
        assert!(
            unstopped.count() > 40,
            "the scan asks before each instance: {} polls",
            unstopped.count()
        );

        for threshold in 0..unstopped.count() {
            let stop = CountingAbort::new(threshold);
            let stopped = engine.model_bin_coverage_gaps(&netlist, &stop);
            assert!(
                matches!(stopped, Err(SimulationError::Aborted)),
                "a Stop at poll {} ends the scan: {stopped:?}",
                threshold + 1
            );
        }
    }

    #[test]
    fn an_invalid_model_bin_range_fails_closed() {
        let deck = "invalid binned mosfet\n\
             V1 d 0 1\n\
             M1 d d 0 0 NCH W=1u L=0.5u\n\
             .model NCH.0 NMOS LEVEL=1 LMIN=0.7u LMAX=0.28u WMIN=0.5u WMAX=2u VTO=0.4\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("invalid bin deck parses");
        let error = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect_err("reversed bin bounds must block circuit construction");
        let message = error.to_string();
        assert!(message.contains("Model 'NCH.0'"));
        assert!(message.contains("reversed geometry-bin range for L"));
    }

    /// The same netlist built twice must produce the same circuit.
    ///
    /// Subcircuit `.param`s calling `agauss` are evaluated during flattening,
    /// which happens per build. Without rewinding the statistical stream each
    /// build continues the sequence, so pressing "run" a second time on an
    /// unchanged deck silently answers differently — which is exactly how the
    /// GF180MCU corpus behaved, since its device wrappers apply a random
    /// per-instance `delvto`.
    #[test]
    fn rebuilding_one_netlist_redraws_the_same_statistical_values() {
        let deck = "mismatch reproducibility\n\
             .subckt biased a b\n\
             .param offset=agauss(1k, 200, 1)\n\
             R1 a b 'offset'\n\
             .ends\n\
             V1 in 0 1\n\
             X1 in 0 biased\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("deck parses");
        let engine = Engine::new(SimulationConfig::default());

        let resistance = |circuit: &CircuitData| -> f64 {
            let index = circuit
                .resistors
                .names
                .iter()
                .position(|name| name.to_ascii_uppercase().contains("R1"))
                .expect("the subcircuit resistor is instantiated");
            1.0 / circuit.resistors.conductances[index]
        };

        let first = resistance(&engine.build_circuit(&netlist).expect("first build"));
        let second = resistance(&engine.build_circuit(&netlist).expect("second build"));
        let third = resistance(&engine.build_circuit(&netlist).expect("third build"));

        assert_eq!(first, second, "a rebuild must redraw the same sample");
        assert_eq!(first, third);
        // The draw is a real statistical sample, not a collapsed nominal: if
        // this ever equalled 1k exactly the test above would prove nothing.
        assert!(
            (first - 1000.0).abs() > 1e-9,
            "expected an actual agauss draw, got {first}"
        );
    }

    #[test]
    fn scalar_initial_condition_aliases_reach_the_physical_device() {
        for (expression_dialect, spice_dialect) in [
            (
                crate::config::ExpressionDialect::Ngspice,
                SpiceDialect::Ngspice,
            ),
            (crate::config::ExpressionDialect::Xyce, SpiceDialect::Xyce),
        ] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(spice_dialect));
            for nested in [false, true] {
                for (device, model_type, first, second) in [
                    ("Q1 c b 0 dm", "npn", "VBE", "VCE"),
                    ("M1 d g 0 0 dm", "nmos", "VDS", "VGS"),
                    ("J1 d g 0 dm", "njf", "VDS", "VGS"),
                    ("Z1 d g 0 dm", "nmf", "VDS", "VGS"),
                ] {
                    let fields = [
                        "IC1={q},IC2=- q".to_owned(),
                        format!("IC{first}={{q}} IC{second}=-q"),
                        format!("IC-{first}={{q}} IC-{second}=-q"),
                        format!("IC_{first}={{q}} IC_{second}=-q"),
                        "IC=1,2 IC1={q} IC2=- q".to_owned(),
                        "IC1=1 IC2=2 IC={q},-q".to_owned(),
                        format!("IC{first}=1 IC_{first}={{q}} IC2=2 IC-{second}=- q"),
                        "IC={q},-q IC1=0.125".to_owned(),
                    ];
                    for field in fields {
                        let third = if model_type == "nmos" {
                            "IC3=1 IC_VBS=2 ICVBS={q/2}"
                        } else {
                            ""
                        };
                        let body = format!("{device} {field} {third}\n.model dm {model_type}");
                        let source = if nested {
                            format!(
                                "Scoped IC aliases\nX1 cell q=0.25\nX2 cell q=0.75\n\
                                 .subckt cell q=9\n{body}\n.ends\n.end"
                            )
                        } else {
                            format!("Root IC aliases\n.param q=0.25\n{body}\n.end")
                        };
                        let netlist = Netlist::parse_with_options(
                            &source,
                            crate::netlist::NetlistParseOptions {
                                expression_dialect,
                                ..Default::default()
                            },
                        )
                        .unwrap_or_else(|error| panic!("{source}: {error}"));
                        let circuit = engine
                            .build_circuit(&netlist)
                            .unwrap_or_else(|error| panic!("{source}: {error}"));
                        let qs: &[f64] = if nested { &[0.25, 0.75] } else { &[0.25] };
                        for (index, q) in qs.iter().enumerate() {
                            let actual = match model_type {
                                "npn" => circuit.bjts.devices[index].transient_initial_condition(),
                                "nmos" => circuit.mosfets.devices[index]
                                    .transient_initial_condition()
                                    .map(|(vds, vgs, vbs)| {
                                        assert_eq!(vbs, Some(q / 2.0), "{source}");
                                        (vds, vgs)
                                    }),
                                _ => circuit.jfets[index].transient_initial_condition(),
                            };
                            let first = if field.ends_with("IC1=0.125") {
                                0.125
                            } else {
                                *q
                            };
                            assert_eq!(
                                actual,
                                Some((Some(first), Some(-q))),
                                "{spice_dialect:?}: {source}"
                            );
                        }
                    }
                }
            }
            // SOI's extra scalar components share the vector's substrate/body
            // labels. Check their scope binding without selecting a model family.
            let netlist = Netlist::parse_with_options(
                "SOI IC aliases\nX1 cell q=0.75\n.subckt cell q=9\n\
                 M1 d g s e p b t dm IC4={q} IC5=-q\n.model dm nmos\n.ends\n.end",
                crate::netlist::NetlistParseOptions {
                    expression_dialect,
                    ..Default::default()
                },
            )
            .unwrap();
            let flattened = crate::netlist::flatten_netlist(&netlist).unwrap();
            let ElementKind::Mosfet {
                instance_params,
                deferred_params,
                ..
            } = &flattened[0].kind
            else {
                panic!("expected MOSFET");
            };
            assert!(deferred_params.is_empty());
            assert_eq!(
                instance_params,
                &[("IC_VES".into(), 0.75), ("IC_VPS".into(), -0.75)]
            );
        }
    }

    #[test]
    fn statistical_passive_initial_conditions_reach_the_physical_device() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "rv".into(),
                distribution: crate::netlist::SpectreDistribution::Uniform,
                spread: crate::netlist::SpectreSpread::HalfRange("0.1".into()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 831,
            monte_carlo_run: 2,
            temperature_celsius: 27.0,
            axes: vec![],
            sampling: Default::default(),
        };
        for nested in [false, true] {
            for override_ic in [false, true] {
                let body = "C1 c 0 1 IC={rv}\nL1 l 0 1 IC={-rv}\nR1 c 0 1\nR2 l 0 1";
                let body = if nested {
                    format!("X1 cell\n.subckt cell\n{body}\n.ends")
                } else {
                    body.into()
                };
                let directive = if override_ic {
                    if nested {
                        ".INITCOND X1:C1 IC=0.75"
                    } else {
                        ".INITCOND C1 IC=0.75"
                    }
                } else {
                    ""
                };
                let mut netlist = Netlist::parse(&format!(
                    "Statistical initial conditions\n.param rv=0.5\n.RSPICE_SPECTRE_STAT {}\n{body}\n{directive}\n.end",
                    plan.encode_internal(),
                )).unwrap();
                let expected = plan.sample_process(&netlist.params, &coordinate).unwrap()["RV"];
                netlist.spectre_statistical_coordinate = Some(coordinate.clone());
                let circuit = Engine::default().build_circuit(&netlist).unwrap();
                assert_eq!(
                    circuit.capacitors.ic[0],
                    Some(if override_ic { 0.75 } else { expected })
                );
                assert_eq!(circuit.inductors.ic[0], Some(-expected));
                assert_ne!(expected, 0.5);
            }
        }
    }

    #[test]
    fn native_spectre_process_sample_materializes_the_authored_element_expression() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "rv".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("5".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 41,
            monte_carlo_run: 9,
            temperature_celsius: 27.0,
            axes: vec![("corner".into(), 2.0)],
            sampling: Default::default(),
        };
        let deck = format!(
            "native process materialization\n.param rv=100\n.RSPICE_SPECTRE_STAT {}\nR1 in 0 {{rv}}\nV1 in 0 1\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("statistical deck parses");
        netlist.spectre_statistical_coordinate = Some(coordinate.clone());
        let expected = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("process sample")["RV"];
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("statistical circuit builds");
        let resistance = circuit.resistors.conductances[0].recip();
        assert_eq!(resistance.to_bits(), expected.to_bits());
        assert_ne!(resistance.to_bits(), 100.0_f64.to_bits());
    }

    #[test]
    fn native_spectre_plan_is_nominal_until_a_monte_carlo_coordinate_activates_it() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "rv".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("5".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let deck = format!(
            "nominal statistical declaration\n.param rv=100\n.RSPICE_SPECTRE_STAT {}\nR1 in 0 {{rv}}\nV1 in 0 1\n.end\n",
            plan.encode_internal()
        );
        let netlist = Netlist::parse(&deck).expect("statistical deck parses");
        assert!(netlist.spectre_statistical_coordinate.is_none());
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("ordinary build remains nominal");
        assert_eq!(
            circuit.resistors.conductances[0].recip().to_bits(),
            100.0_f64.to_bits()
        );
    }

    #[test]
    fn native_spectre_sample_reaches_a_deferred_compact_model_parameter() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "factor".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("0.2".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 8,
            monte_carlo_run: 12,
            temperature_celsius: 27.0,
            axes: vec![],
            sampling: Default::default(),
        };
        let deck = format!(
            "statistical model parameter\n.param factor=3\n.RSPICE_SPECTRE_STAT {}\nV1 in 0 1\nR1 in 0 8 RMOD\n.model RMOD R (R={{factor}})\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("statistical model deck parses");
        let nominal_circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("nominal statistical model deck builds");
        assert_eq!(
            nominal_circuit.resistors.conductances[0].recip().to_bits(),
            24.0_f64.to_bits()
        );
        let expected_factor = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("model factor samples")["FACTOR"];
        netlist.spectre_statistical_coordinate = Some(coordinate);
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("statistical model deck builds");
        let actual = circuit.resistors.conductances[0].recip();
        let expected = 8.0 * expected_factor;
        assert!((actual - expected).abs() <= expected.abs() * 4.0 * Value::EPSILON);
    }

    #[test]
    fn native_spectre_sample_materializes_a_deferred_independent_source() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "bias".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Uniform,
                spread: crate::netlist::SpectreSpread::HalfRange("0.25".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 81,
            monte_carlo_run: 2,
            temperature_celsius: 27.0,
            axes: vec![],
            sampling: Default::default(),
        };
        let deck = format!(
            "statistical source\n.param bias=1\n.RSPICE_SPECTRE_STAT {}\nV1 out 0 {{bias}}\nR1 out 0 1k\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("statistical source deck parses");
        assert!(
            matches!(
                netlist.elements[0].kind,
                crate::netlist::ElementKind::VoltageSourceDeferred(_)
            ),
            "statistical source must remain deferred, got {:?}",
            netlist.elements[0].kind
        );
        let nominal_circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("nominal statistical source deck builds");
        assert_eq!(
            nominal_circuit.voltage_sources.dc_values[0].to_bits(),
            1.0_f64.to_bits()
        );
        let expected = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("source bias samples")["BIAS"];
        netlist.spectre_statistical_coordinate = Some(coordinate);
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("statistical source deck builds");
        assert_eq!(
            circuit.voltage_sources.dc_values[0].to_bits(),
            expected.to_bits()
        );
    }

    #[test]
    fn native_spectre_process_model_is_materialized_once_for_repeated_devices() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Process,
                parameter: "factor".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("0.2".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 64,
            monte_carlo_run: 9,
            temperature_celsius: 27.0,
            axes: vec![],
            sampling: Default::default(),
        };
        let deck = format!(
            "process model cache\n.param factor=3\n.RSPICE_SPECTRE_STAT {}\nV1 in 0 1\nR1 in mid 8 RMOD\nR2 mid 0 8 RMOD\n.model RMOD R (R={{factor}})\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("process model cache deck parses");
        let process = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("process model factor samples");
        for (name, value) in &process {
            netlist.params.set(name, *value);
        }
        let mut elements = netlist.elements.clone();
        let initial_model_count = netlist.models.len();
        materialize_spectre_statistics_after_flattening(
            &mut netlist,
            &mut elements,
            &process,
            Some(&coordinate),
            crate::constants::celsius_to_kelvin(coordinate.temperature_celsius),
            &NoAbort,
        )
        .expect("process models materialize");

        assert_eq!(netlist.models.len(), initial_model_count + 1);
        let generated = elements
            .iter()
            .filter_map(|element| match &element.kind {
                ElementKind::Resistor { model, .. } => model.clone(),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(generated.len(), 2);
        assert_eq!(generated[0], generated[1]);
    }

    #[test]
    fn native_spectre_mismatch_model_is_materialized_once_per_hierarchy_identity() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Mismatch,
                parameter: "factor".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("0.2".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 65,
            monte_carlo_run: 10,
            temperature_celsius: 27.0,
            axes: vec![],
            sampling: Default::default(),
        };
        let deck = format!(
            "mismatch model cache\n.param factor=3\n.RSPICE_SPECTRE_STAT {}\n.subckt pair a b\nR1 a mid 8 RMOD\nR2 mid b 8 RMOD\n.ends\n.model RMOD R (R={{factor}})\nV1 in 0 1\nX1 in 0 pair\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("mismatch model cache deck parses");
        let process = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("empty process sample");
        let expected = plan
            .sample_mismatch(&netlist.params, &process, "X1", &coordinate)
            .expect("X1 mismatch factor")["FACTOR"];
        let flattened = flatten_netlist_with_models(&netlist).expect("hierarchy flattens");
        let mut elements = flattened.elements;
        netlist.models.extend(flattened.scoped_models);
        let initial_model_count = netlist.models.len();
        materialize_spectre_statistics_after_flattening(
            &mut netlist,
            &mut elements,
            &process,
            Some(&coordinate),
            crate::constants::celsius_to_kelvin(coordinate.temperature_celsius),
            &NoAbort,
        )
        .expect("mismatch models materialize");

        assert_eq!(netlist.models.len(), initial_model_count + 1);
        let generated_names = elements
            .iter_mut()
            .filter_map(|element| element_model_name_mut(&mut element.kind).cloned())
            .collect::<Vec<_>>();
        assert_eq!(generated_names.len(), 2);
        assert_eq!(generated_names[0], generated_names[1]);
        let generated_model = netlist
            .models
            .iter()
            .find(|model| model.name.eq_ignore_ascii_case(&generated_names[0]))
            .expect("generated mismatch model exists");
        let resistance_multiplier = generated_model
            .params
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("R"))
            .map(|(_, value)| *value)
            .expect("generated model has materialized R");
        assert_eq!(resistance_multiplier.to_bits(), expected.to_bits());
    }

    #[test]
    fn spectre_post_flatten_materialization_honors_preexisting_abort() {
        let mut netlist = Netlist::default();
        let coordinate = crate::netlist::SpectreStatisticalCoordinate::default();
        let mut elements = Vec::new();
        assert!(matches!(
            materialize_spectre_statistics_after_flattening(
                &mut netlist,
                &mut elements,
                &BTreeMap::new(),
                Some(&coordinate),
                crate::constants::TEMP_REFERENCE,
                &crate::abort_signal::ImmediateAbort,
            ),
            Err(SimulationError::Aborted)
        ));
    }

    #[test]
    fn native_spectre_mismatch_is_shared_per_subcircuit_and_reaches_derived_locals() {
        let plan = crate::netlist::SpectreStatisticsPlan {
            variations: vec![crate::netlist::SpectreVariation {
                bounds: None,
                line: 3,
                scope: crate::netlist::SpectreVariationScope::Mismatch,
                parameter: "rv".to_owned(),
                distribution: crate::netlist::SpectreDistribution::Gaussian,
                spread: crate::netlist::SpectreSpread::StandardDeviation("5".to_owned()),
                percent: false,
            }],
            correlations: vec![],
            ..Default::default()
        };
        let coordinate = crate::netlist::SpectreStatisticalCoordinate {
            seed: 72,
            monte_carlo_run: 4,
            temperature_celsius: -40.0,
            axes: vec![],
            sampling: Default::default(),
        };
        let deck = format!(
            "native mismatch materialization\n.param rv=100\n.RSPICE_SPECTRE_STAT {}\n.subckt pair a b\n.param local={{rv*2}}\nR1 a mid {{local}}\nR2 mid b {{local}}\n.ends\nV1 in 0 1\nX1 in 0 pair\nX2 in 0 pair\n.end\n",
            plan.encode_internal()
        );
        let mut netlist = Netlist::parse(&deck).expect("statistical hierarchy parses");
        netlist.spectre_statistical_coordinate = Some(coordinate.clone());
        let process = plan
            .sample_process(&netlist.params, &coordinate)
            .expect("empty process sample");
        let expected_x1 = 2.0
            * plan
                .sample_mismatch(&netlist.params, &process, "X1", &coordinate)
                .expect("X1 mismatch")["RV"];
        let expected_x2 = 2.0
            * plan
                .sample_mismatch(&netlist.params, &process, "X2", &coordinate)
                .expect("X2 mismatch")["RV"];
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("statistical hierarchy builds");
        let resistance = |name: &str| {
            let index = circuit
                .resistors
                .names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
                .expect("flattened resistor exists");
            circuit.resistors.conductances[index].recip()
        };
        assert_eq!(resistance("X1.R1").to_bits(), expected_x1.to_bits());
        assert_eq!(resistance("X1.R2").to_bits(), expected_x1.to_bits());
        assert_eq!(resistance("X2.R1").to_bits(), expected_x2.to_bits());
        assert_eq!(resistance("X2.R2").to_bits(), expected_x2.to_bits());
        assert_ne!(expected_x1.to_bits(), expected_x2.to_bits());
    }

    /// LEVEL=3 derives AREA and PJ from the drawn rectangle, and must land on
    /// the same junction an explicit `AREA`/`PJ` instance would.
    ///
    /// `W=10u L=10u` is `AREA=100p PJ=40u`, which is the geometry the vendored
    /// GF180MCU corpus already holds to ngspice — so pinning the equivalence
    /// here extends that evidence to the geometric path, which no vendored
    /// deck exercises.
    #[test]
    fn level3_width_and_length_derive_the_explicit_area_and_perimeter() {
        let build = |instance: &str| {
            let deck = format!(
                "level3 geometry\n\
                 V1 in 0 1\n\
                 D1 in 0 DGEO {instance}\n\
                 .model DGEO D LEVEL=3 IS=2.2959e-7 JSW=2.1207e-13 N=1.01 CJ=9.6797e-4\n\
                 .end\n"
            );
            let netlist = Netlist::parse(&deck).expect("geometric diode deck parses");
            let circuit = Engine::new(SimulationConfig::default())
                .build_circuit(&netlist)
                .expect("geometric diode deck builds");
            let [diode] = circuit.diodes.devices.as_slice() else {
                panic!("expected one diode");
            };
            diode.clone()
        };

        let drawn = build("W=10u L=10u");
        let explicit = build("AREA=100p PJ=40u");

        assert_eq!(drawn.level, DiodeLevel::Geometric);
        assert!(
            (drawn.is - explicit.is).abs() <= explicit.is * 1e-12,
            "derived area {} vs explicit {}",
            drawn.is,
            explicit.is
        );
        assert!(
            (drawn.sidewall_perimeter - explicit.sidewall_perimeter).abs() <= 1e-18,
            "derived perimeter {} vs explicit {}",
            drawn.sidewall_perimeter,
            explicit.sidewall_perimeter
        );
        assert!((drawn.cj0 - explicit.cj0).abs() <= explicit.cj0 * 1e-12);

        // A LEVEL=1 card takes no geometry from W/L, so it stays unit-area.
        let legacy_deck = "legacy geometry\n\
             V1 in 0 1\n\
             D1 in 0 DLEG W=10u L=10u\n\
             .model DLEG D IS=2.2959e-7\n\
             .end\n";
        let netlist = Netlist::parse(legacy_deck).expect("legacy diode deck parses");
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("legacy diode deck builds");
        let [legacy] = circuit.diodes.devices.as_slice() else {
            panic!("expected one diode");
        };
        assert!(legacy.is > drawn.is * 1e6, "LEVEL=1 ignores W/L geometry");
    }

    /// `M=2` on a W/L-drawn LEVEL=3 diode is two parallel copies of the drawn
    /// junction: saturation current, sidewall perimeter, depletion charge and
    /// overlap capacitance double, and series resistance halves. ngspice-47
    /// folded `M` into the derived area as well and scaled by `M²`; ngspice
    /// fixed `diosetup.c` in commit 8533ad9fb. The oracle-pinned current is in
    /// `tests/devices/multiplicity.rs`.
    #[test]
    fn level3_drawn_multiplicity_scales_the_junction_once() {
        let build = |instance: &str| {
            let deck = format!(
                "level3 multiplicity\n\
                 V1 in 0 1\n\
                 D1 in 0 DGEO {instance}\n\
                 .model DGEO D LEVEL=3 IS=2.2959e-7 JSW=2.1207e-13 N=1.01 CJ=9.6797e-4\n\
                 + CJSW=1e-10 RS=10 XOM=1e-6 WM=5u LM=5u\n\
                 .end\n"
            );
            let netlist = Netlist::parse(&deck).expect("geometric diode deck parses");
            let circuit = Engine::new(SimulationConfig::default())
                .build_circuit(&netlist)
                .expect("geometric diode deck builds");
            let [diode] = circuit.diodes.devices.as_slice() else {
                panic!("expected one diode");
            };
            diode.clone()
        };

        let single = build("W=10u L=10u");
        let double = build("W=10u L=10u M=2");
        let close = |got: Value, want: Value| (got - want).abs() <= want.abs() * 1e-12;

        assert!(
            close(double.is, 2.0 * single.is),
            "{} vs {}",
            double.is,
            single.is
        );
        assert!(close(
            double.sidewall_perimeter,
            2.0 * single.sidewall_perimeter
        ));
        assert!(close(double.cj0, 2.0 * single.cj0));
        assert!(close(
            double.overlap_capacitance,
            2.0 * single.overlap_capacitance
        ));
        assert!(single.overlap_capacitance > 0.0);
        assert!(close(double.rs, 0.5 * single.rs));
    }

    /// `.options scale` multiplies drawn dimensions, so it enters the derived
    /// area squared and the derived perimeter linearly.
    #[test]
    fn level3_geometry_honours_the_options_scale_factor() {
        let deck = "scaled level3 geometry\n\
             .options scale=2\n\
             V1 in 0 1\n\
             D1 in 0 DGEO W=10u L=10u\n\
             .model DGEO D LEVEL=3 IS=2.2959e-7 JSW=2.1207e-13\n\
             .end\n";
        let netlist = Netlist::parse(deck).expect("scaled deck parses");
        assert_eq!(netlist.options.scale, Some(2.0));
        let circuit = Engine::new(SimulationConfig::default())
            .build_circuit(&netlist)
            .expect("scaled deck builds");
        let [diode] = circuit.diodes.devices.as_slice() else {
            panic!("expected one diode");
        };

        // AREA = (20u)^2 = 400p, PJ = 2*(20u+20u) = 80u.
        assert!((diode.is - 2.2959e-7 * 400e-12).abs() <= diode.is * 1e-12);
        assert!((diode.sidewall_perimeter - 80e-6).abs() <= 1e-18);
    }

    /// `R1 a 0 {agauss(10k,0.5k,1)}` is a draw, not a behavioral resistance:
    /// ngspice's numparam evaluates it once and the circuit runs.
    #[test]
    fn a_statistical_resistance_is_drawn_once_and_runs() {
        let deck = "statistical resistance\nI1 0 a 1m\nR1 a 0 {agauss(10k,0.5k,1)}\n.op\n.end\n";
        let netlist = Netlist::parse(deck).expect("a statistical resistance parses");
        let result = Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .expect("a statistical resistance solves");
        let resistance = result
            .try_voltage_named("a")
            .expect("the node voltage is reported")
            / 1e-3;
        assert!(
            (7.5e3..=12.5e3).contains(&resistance),
            "a five-sigma draw of 10k +- 0.5k, got {resistance}"
        );
    }

    struct DiscardingStamper;

    impl crate::device::MatrixStamper for DiscardingStamper {
        fn stamp(&mut self, _row: crate::NodeId, _col: crate::NodeId, _value: crate::Value) {}

        fn stamp_rhs(&mut self, _index: crate::NodeId, _value: crate::Value) {}
    }

    fn built_bsim3_equation_set(
        level: i32,
        model_tail: &str,
        dialect: SpiceDialect,
    ) -> Result<crate::device::Bsim3v3EquationSet, SimulationError> {
        let deck = format!(
            "BSIM3 front routing\n\
             M1 d g s 0 MOD W=1u L=1u\n\
             .MODEL MOD NMOS LEVEL={level} {model_tail}\n\
             .END\n"
        );
        let netlist = Netlist::parse(&deck).expect("BSIM3 routing deck parses");
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let circuit = engine.build_circuit(&netlist)?;
        let [device] = circuit.bsim3v3.devices.as_slice() else {
            panic!("expected exactly one native BSIM3 device")
        };
        Ok(device.core.model.equation_set)
    }

    fn built_bsim3_geometry(
        level: i32,
        instance_tail: &str,
        model_tail: &str,
        dialect: SpiceDialect,
    ) -> Result<(f64, f64), SimulationError> {
        let deck = format!(
            "BSIM3 model geometry defaults\n\
             M1 d g s 0 MOD {instance_tail}\n\
             .MODEL MOD NMOS LEVEL={level} {model_tail}\n\
             .END\n"
        );
        let netlist = Netlist::parse(&deck).expect("BSIM3 geometry deck parses");
        let engine = Engine::new(SimulationConfig::default().with_spice_dialect(dialect));
        let circuit = engine.build_circuit(&netlist)?;
        let [device] = circuit.bsim3v3.devices.as_slice() else {
            panic!("expected exactly one native BSIM3 device")
        };
        Ok((device.core.geom.l, device.core.geom.w))
    }

    fn assert_bsim3_geometry(actual: (f64, f64), expected: (f64, f64)) {
        for (axis, actual, expected) in [("L", actual.0, expected.0), ("W", actual.1, expected.1)] {
            assert!(
                (actual - expected).abs() <= 1.0e-18,
                "BSIM3 {axis} geometry mismatch: actual={actual:.17e}, expected={expected:.17e}"
            );
        }
    }

    #[test]
    fn bsim3_equation_family_is_selected_by_simulator_front_and_level() {
        use crate::device::Bsim3v3EquationSet::{NgspiceV330, XyceV322};

        assert_eq!(
            built_bsim3_equation_set(9, "", SpiceDialect::Xyce).expect("Xyce LEVEL=9 builds"),
            XyceV322
        );
        assert_eq!(
            built_bsim3_equation_set(49, "", SpiceDialect::Xyce).expect("Xyce LEVEL=49 builds"),
            XyceV322
        );
        assert_eq!(
            built_bsim3_equation_set(8, "", SpiceDialect::Ngspice).expect("ngspice LEVEL=8 builds"),
            NgspiceV330
        );
        assert_eq!(
            built_bsim3_equation_set(49, "", SpiceDialect::Ngspice)
                .expect("ngspice LEVEL=49 builds"),
            NgspiceV330
        );
        assert_eq!(
            built_bsim3_equation_set(9, "CAPMOD=3", SpiceDialect::BestAvailable)
                .expect("auto-detected BSIM3 LEVEL=9 builds"),
            XyceV322
        );
    }

    #[test]
    fn xyce_bsim3_model_geometry_defaults_obey_instance_precedence() {
        let model_geometry = built_bsim3_geometry(9, "", "L=0.35u W=10u", SpiceDialect::Xyce)
            .expect("Xyce BSIM3 model geometry builds");
        assert_bsim3_geometry(model_geometry, (0.35e-6, 10.0e-6));

        let mixed_geometry = built_bsim3_geometry(9, "L=0.4u", "L=0.35u W=10u", SpiceDialect::Xyce)
            .expect("Xyce BSIM3 mixed instance/model geometry builds");
        assert_bsim3_geometry(mixed_geometry, (0.4e-6, 10.0e-6));

        let native_defaults = built_bsim3_geometry(9, "", "", SpiceDialect::Xyce)
            .expect("Xyce BSIM3 native geometry defaults build");
        assert_bsim3_geometry(native_defaults, (5.0e-6, 5.0e-6));
    }

    #[test]
    fn ngspice_bsim3_does_not_inherit_xyce_model_geometry_extension() {
        let model_geometry = built_bsim3_geometry(8, "", "L=0.35u W=10u", SpiceDialect::Ngspice)
            .expect("ngspice BSIM3 model with compatibility parameters builds");
        assert_bsim3_geometry(model_geometry, (5.0e-6, 5.0e-6));

        let instance_geometry =
            built_bsim3_geometry(8, "L=0.4u W=12u", "L=0.35u W=10u", SpiceDialect::Ngspice)
                .expect("ngspice BSIM3 instance geometry builds");
        assert_bsim3_geometry(instance_geometry, (0.4e-6, 12.0e-6));
    }

    #[test]
    fn xyce_level8_fails_closed_instead_of_changing_equation_family() {
        let error = built_bsim3_equation_set(8, "", SpiceDialect::Xyce)
            .expect_err("Xyce LEVEL=8 must not route to a different BSIM3 family");
        assert!(
            error
                .to_string()
                .contains("registered at LEVEL=9 and LEVEL=49")
        );
    }

    #[test]
    fn pem_instances_share_one_parsed_table_pair_per_model() {
        let unique = format!(
            "builder-pem-share-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        );
        let positive = format!("virtual://pem/{unique}/positive");
        let negative = format!("virtual://pem/{unique}/negative");
        crate::xspice::register_data_file(&positive, "0,1\n1,0\n")
            .expect("register positive table");
        crate::xspice::register_data_file(&negative, "0,0\n1,1\n")
            .expect("register negative table");
        let deck = format!(
            "shared PEM tables\n\
             .model pem memristor level=4 fxpdata={positive} fxmdata={negative}\n\
             YMEMRISTOR first 1 0 pem xo=0.25\n\
             YMEMRISTOR second 2 0 pem xo=0.75\n\
             .end\n"
        );
        let netlist = Netlist::parse(&deck).expect("shared PEM deck parses");
        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("shared PEM circuit builds");
        crate::xspice::unregister_data_file(&positive).expect("unregister positive table");
        crate::xspice::unregister_data_file(&negative).expect("unregister negative table");

        let [first, second] = circuit.xyce_memristors.as_slice() else {
            panic!("expected two PEM instances")
        };
        let crate::device::XyceMemristor::Pem(first) = &first.device else {
            panic!("first instance is PEM")
        };
        let crate::device::XyceMemristor::Pem(second) = &second.device else {
            panic!("second instance is PEM")
        };
        assert!(
            first
                .positive_table()
                .shares_storage_with(second.positive_table())
        );
        assert!(
            first
                .negative_table()
                .shares_storage_with(second.negative_table())
        );
        assert_eq!(first.instance().x0, 0.25);
        assert_eq!(second.instance().x0, 0.75);
    }

    #[test]
    fn behavioral_gmin_uses_resolved_engine_device_option() {
        let netlist = Netlist::parse_with_options(
            "resolved behavioral GMIN\nB1 out 0 V={GMIN}\n.END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce behavioral deck parses");
        let mut config = crate::engine::SimulationConfig::default();
        config.convergence_config.junction_gmin_target = 7.5e-9;

        let mut circuit = Engine::new(config)
            .build_circuit(&netlist)
            .expect("behavioral circuit builds");

        assert_eq!(
            circuit.behavioral_sources.voltage_sources[0]
                .evaluate(&[], 0.0)
                .expect("finite behavioral voltage"),
            7.5e-9
        );
    }

    fn build_xyce_behavioral_reference_fixture(
        controlling_source: &str,
        dependency: &str,
    ) -> Result<CircuitData, SimulationError> {
        let source = format!(
            "behavioral branch reference\n{controlling_source}\nR1 1 0 1\nB2 2 0 I={{I({dependency})*20}}\nR2 2 0 1\n.END\n"
        );
        let netlist = Netlist::parse_with_options(
            &source,
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .map_err(|error| SimulationError::Netlist(error.to_string()))?;
        Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
            .build_circuit(&netlist)
    }

    #[test]
    fn behavioral_lead_current_rejects_known_device_without_branch_variable() {
        let error = build_xyce_behavioral_reference_fixture("B1 1 0 I={1m}", "b1")
            .expect_err("a current-output B source has no branch-current solution variable");
        let SimulationError::BehavioralReference(error) = error else {
            panic!("expected typed behavioral-reference failure, got {error:?}");
        };
        assert_eq!(error.owner_name, "B2");
        assert_eq!(error.canonical_owner_name, "B2");
        assert_eq!(error.dependency_name, "b1");
        assert_eq!(error.canonical_dependency_name, "B1");
        assert_eq!(
            error.reason,
            crate::device::BehavioralReferenceReason::LeadCurrentNotSolutionVariable
        );
    }

    #[test]
    fn behavioral_branch_reference_distinguishes_valid_and_missing_devices() {
        build_xyce_behavioral_reference_fixture("B1 1 0 V={1m}", "b1")
            .expect("a voltage-output B source owns an MNA branch variable");

        let error = build_xyce_behavioral_reference_fixture("B1 1 0 I={1m}", "missing")
            .expect_err("an absent behavioral dependency must fail");
        let SimulationError::BehavioralReference(error) = error else {
            panic!("expected typed behavioral-reference failure, got {error:?}");
        };
        assert_eq!(error.canonical_dependency_name, "MISSING");
        assert_eq!(
            error.reason,
            crate::device::BehavioralReferenceReason::UnknownDevice
        );
    }

    #[test]
    fn generic_switch_retains_scoped_runtime_params_and_resolved_context() {
        let netlist = Netlist::parse_with_options(
            "scoped runtime switch control\n\
             .OPTIONS GMIN=2.5E-8\n\
             .MODEL SM SWITCH(RON=2 ROFF=1MEG ON=150 OFF=140)\n\
             X1 out CELL SCALE=2\n\
             .SUBCKT CELL P SCALE=1\n\
             .PARAM CONTROL_VALUE={SCALE*(TEMP+VT+GMIN)}\n\
             S1 P 0 SM CONTROL={CONTROL_VALUE}\n\
             .ENDS\n\
             .END\n",
            crate::netlist::NetlistParseOptions {
                expression_dialect: crate::config::ExpressionDialect::Xyce,
                ..Default::default()
            },
        )
        .expect("Xyce scoped generic-switch deck parses");
        let mut config = crate::engine::SimulationConfig {
            temperature: crate::constants::celsius_to_kelvin(80.0),
            ..Default::default()
        };
        config.convergence_config.junction_gmin_target = 9.0e-7;
        let engine = Engine::new(config).resolved_for_netlist(&netlist);
        assert_eq!(
            engine.config.convergence_config.junction_gmin_target, 2.5e-8,
            ".OPTIONS GMIN must override the base engine device-option value"
        );

        let mut circuit = engine
            .build_circuit(&netlist)
            .expect("scoped generic-switch circuit builds");
        assert_eq!(circuit.generic_switches.len(), 1);

        circuit.generic_switches[0].stamp_time_dependent_with_solution(
            0.0,
            &[],
            &mut DiscardingStamper,
        );
        assert_eq!(
            circuit.generic_switches[0].conductance(),
            0.5,
            "resolved SCALE, TEMP, VT, and GMIN should drive the switch fully on"
        );
    }

    #[test]
    fn xspice_vectors_read_final_scalar_overrides_instead_of_enclosing_values() {
        for fields in [
            "real=4 integer=5 real_array=[real integer]",
            "real_array=[real integer] real=4 integer=5",
            "real_array=\"[real integer]\" real={later+1} integer={later+2}",
            "real_array=[{field()} {integer}] real={later+1} integer={later+2}",
        ] {
            for scoped in [false, true] {
                let mut body = format!("A1 [in] print_param_types {fields}");
                if scoped {
                    body = format!(".SUBCKT cell in\n{body}\n.ENDS\nX1 in cell");
                }
                let source = format!(
                    "* vector override bindings\n.PARAM real=1 integer=2\n.FUNC field() {{real}}\n{body}\n.PARAM later=3\n.END\n"
                );
                let circuit = Engine::default()
                    .build_circuit(&Netlist::parse(&source).unwrap())
                    .unwrap();
                let instance = single_xspice_instance(&circuit, "print_param_types");
                assert_eq!(
                    instance.real_vector_param("real_array"),
                    Some([4.0, 5.0].as_slice()),
                    "{source}"
                );
            }
        }
    }

    fn xspice_model_count(circuit: &CircuitData, model_name: &str) -> usize {
        circuit
            .xspice_instances
            .iter()
            .filter(|instance| instance.model_name().eq_ignore_ascii_case(model_name))
            .count()
    }

    fn single_xspice_param(circuit: &CircuitData, model_name: &str, param: &str) -> crate::Value {
        let mut matches = circuit
            .xspice_instances
            .iter()
            .filter(|instance| instance.model_name().eq_ignore_ascii_case(model_name));
        let instance = matches
            .next()
            .unwrap_or_else(|| panic!("expected one {model_name} instance"));
        assert!(
            matches.next().is_none(),
            "expected exactly one {model_name} instance"
        );
        instance.param(param)
    }

    fn single_xspice_instance<'a>(
        circuit: &'a CircuitData,
        model_name: &str,
    ) -> &'a crate::xspice::XspiceInstance {
        let mut matches = circuit
            .xspice_instances
            .iter()
            .filter(|instance| instance.model_name().eq_ignore_ascii_case(model_name));
        let instance = matches
            .next()
            .unwrap_or_else(|| panic!("expected one {model_name} instance"));
        assert!(
            matches.next().is_none(),
            "expected exactly one {model_name} instance"
        );
        instance
    }

    #[test]
    fn explicit_adc_does_not_suppress_needed_auto_dac_on_same_node() {
        let netlist = Netlist::parse(
            "\
* explicit adc plus mixed digital-output node
vctrl ain 0 dc 1
aadc [ain] [mix] adc
apull [mix] pullup
rload mix 0 1k
.model adc adc_bridge
.model pullup d_pullup
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "adc_bridge"), 1);
        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(
            xspice_model_count(&circuit, "dac_bridge"),
            1,
            "explicit adc_bridge only covers analog-to-digital; mixed node 'mix' still needs a generated dac_bridge"
        );
    }

    #[test]
    fn real_input_on_an_analog_node_gets_a_generated_observer() {
        let netlist = Netlist::parse(
            "\
* a real event reader sitting on a node the matrix also owns
vin mix 0 dc 1.5
rload mix 0 1k
again mix robs rg
.model rg real_gain
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "real_gain"), 1);
        assert_eq!(
            xspice_model_count(&circuit, "v_to_real"),
            1,
            "nothing drives the real event on 'mix' and the matrix owns the node, so the reader needs the observer"
        );
        assert_eq!(
            xspice_model_count(&circuit, "__rspice_real_to_v"),
            0,
            "the observer direction must not also plan the driver"
        );

        let observer = single_xspice_instance(&circuit, "v_to_real");
        let mix = circuit
            .get_node_by_name("mix")
            .expect("the deck's mixed node is allocated");
        assert!(matches!(
            observer.connection_at(0),
            Some(crate::xspice::PortConnection::Analog(node)) if *node == mix
        ));
        assert!(matches!(
            observer.connection_at(1),
            Some(crate::xspice::PortConnection::Real(node)) if *node == mix
        ));
    }

    #[test]
    fn a_real_event_net_with_no_analog_node_gets_no_observer() {
        let netlist = Netlist::parse(
            "\
* the corpus shape: a real event chain the matrix never touches
avec [dclk] rmid d2r
again rmid rout rg
.model d2r d_to_real
.model rg real_gain
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(
            xspice_model_count(&circuit, "v_to_real"),
            0,
            "an event-only net has no analog value to observe"
        );
    }

    #[test]
    fn a_driven_real_event_net_keeps_its_driver_and_gains_no_observer() {
        let netlist = Netlist::parse(
            "\
* a real event both produced onto and read from one analog node
rload mix 0 1k
avec [dclk] mix d2r
again mix rout rg
.model d2r d_to_real
.model rg real_gain
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(
            xspice_model_count(&circuit, "__rspice_real_to_v"),
            1,
            "the driven event still reaches the matrix through the existing driver bridge"
        );
        assert_eq!(
            xspice_model_count(&circuit, "v_to_real"),
            0,
            "a driven real net must not also be observed; the two would race on one value"
        );
    }

    #[test]
    fn an_authored_observer_suppresses_the_generated_one() {
        let netlist = Netlist::parse(
            "\
* an author's own observer publishing onto the node a reader reads
vsrc src 0 dc 2
rsrc src 0 1k
rload mix 0 1k
aobs src mix obs
again mix rout rg
.model obs v_to_real
.model rg real_gain
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(
            xspice_model_count(&circuit, "v_to_real"),
            1,
            "the authored observer is the only one; real event drivers sum, so a second would double the value"
        );
    }

    #[test]
    fn disabled_auto_bridging_names_the_observer_direction() {
        let netlist = Netlist::parse(
            "\
* auto bridging off, with a node that would need an observer
.options auto_bridge=0
vin mix 0 dc 1.5
rload mix 0 1k
again mix robs rg
.model rg real_gain
.end
",
        )
        .expect("deck parses");

        let error = Engine::default()
            .build_circuit(&netlist)
            .expect_err("disabled auto bridging refuses the mixed node");
        let message = error.to_string();
        assert!(
            message.contains("voltage-to-real"),
            "the refusal must name the bridge the node needs, got: {message}"
        );
    }

    #[test]
    fn auto_bridge_uses_deepest_xspice_subckt_vcc() {
        let netlist = Netlist::parse(
            "\
* auto bridge uses scoped subckt vcc
.param vcc=3.3
rload mix 0 1k
xcell mix dcell vcc=5
.model pull d_pullup
.subckt dcell y vcc=5
apull [y] pull
.ends
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_high"),
            5.0,
            "generated dac_bridge should use the deepest connected code-model subckt vcc, not the top-level vcc"
        );
    }

    #[test]
    fn auto_bridge_uses_family_specific_template() {
        let netlist = Netlist::parse(
            "\
* auto bridge uses family-specific template
.param vcc=5
rload mix 0 1k
.model pull d_pullup(family=\"74HCT\")
apull [mix] pull
.control
pre_set auto_bridge_d_out = ( \".model generic_dac dac_bridge(out_low = -1 out_high = %g)\" \"ageneric%d [ %s ] [ %s ] generic_dac\" 1 )
pre_set auto_bridge_74HCT_d_out = ( \".model family_dac dac_bridge(out_low = -2 out_high = %g)\" \"afamily%d [ %s ] [ %s ] family_dac\" 1 )
.endc
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_low"), -2.0);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 5.0);
    }

    #[test]
    fn auto_bridge_uses_standard_family_include_template() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "rspice-auto-bridge-family-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        std::fs::write(
            temp_dir.join("bridge_74HCT_d_out.subcir"),
            "\
.subckt bridge_74HCT_d_out dig ana vcc=5
.model family_dac dac_bridge(out_low = -0.75 out_high = {vcc})
abuf [ dig ] [ ana ] family_dac
.ends
",
        )
        .expect("write family bridge include file");

        let deck_path = temp_dir.join("main.cir");
        let netlist = Netlist::parse_with_path(
            "\
* auto bridge uses standard family include
.param vcc=4.4
rload mix 0 1k
.model pull d_pullup(family=\"74HCT\")
apull [mix] pull
.end
",
            &deck_path,
        )
        .expect("deck parses with source path");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_low"),
            -0.75
        );
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 4.4);

        std::fs::remove_dir_all(temp_dir).expect("remove temp dir");
    }

    #[test]
    fn auto_bridge_no_family_uses_generic_template() {
        let netlist = Netlist::parse(
            "\
* auto bridge skips family-specific template when disabled
.param vcc=5
rload mix 0 1k
.model pull d_pullup(family=\"74HCT\")
apull [mix] pull
.control
pre_set no_auto_bridge_family
pre_set auto_bridge_d_out = ( \".model generic_dac dac_bridge(out_low = -1 out_high = %g)\" \"ageneric%d [ %s ] [ %s ] generic_dac\" 1 )
pre_set auto_bridge_74HCT_d_out = ( \".model family_dac dac_bridge(out_low = -2 out_high = %g)\" \"afamily%d [ %s ] [ %s ] family_dac\" 1 )
.endc
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_low"), -1.0);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 5.0);
    }

    #[test]
    fn auto_bridge_template_accepts_printf_width_and_precision() {
        let netlist = Netlist::parse(
            "\
* auto bridge template accepts printf modifiers
.param vcc=4.567
rload mix 0 1k
.model pull d_pullup
apull [mix] pull
.control
pre_set auto_bridge_d_out = ( \".model fmt_dac dac_bridge(out_low = 0 out_high = %.2f)\" \"afmt%03d [ %12s ] [ %12s ] fmt_dac\" 1 )
.endc
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        let dac = single_xspice_instance(&circuit, "dac_bridge");
        assert_eq!(dac.name, "AFMT001");
        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_high"),
            4.57
        );
    }

    #[test]
    fn auto_bridge_template_groups_nodes_up_to_max() {
        let netlist = Netlist::parse(
            "\
* auto bridge template max groups nodes into one vector bridge
.param vcc=4
rload0 mix0 0 1k
rload1 mix1 0 1k
.model pull d_pullup
apull0 [mix0] pull
apull1 [mix1] pull
.control
pre_set auto_bridge_d_out = ( \".model grouped_dac dac_bridge(out_low = -0.25 out_high = %g)\" \"agroup%d [ %s ] [ %s ] grouped_dac\" 2 )
.endc
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 2);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_low"),
            -0.25
        );
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 4.0);

        let dac = single_xspice_instance(&circuit, "dac_bridge");
        assert!(
            matches!(
                dac.connection("in"),
                Some(crate::xspice::PortConnection::DigitalVector(nodes)) if nodes.len() == 2
            ),
            "grouped template should generate a two-bit digital input vector"
        );
        assert!(
            matches!(
                dac.connection("out"),
                Some(crate::xspice::PortConnection::AnalogVector(nodes)) if nodes.len() == 2
            ),
            "grouped template should generate a two-node analog output vector"
        );
    }

    /// A template's cards translate as the deck's own do, and two cards the
    /// template names alike keep their elements and private nodes apart.
    #[test]
    fn auto_bridge_template_cards_translate_under_names_of_their_own() {
        use std::collections::BTreeSet;

        let directory = std::env::temp_dir().join(format!(
            "rspice-auto-bridge-translate-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        std::fs::write(
            directory.join("filtered.sub"),
            "\
.subckt filtered d a vcc=5
adac [d] [m] dm
.model dm dac_bridge(out_low=0 out_high={vcc})
afilter m a law
.model law s_xfer(gain=1 num_coeff=[1] den_coeff=[1e-12 1e-6 1])
.ends
",
        )
        .expect("write include file");
        let build = |card: &str| {
            let netlist = Netlist::parse_with_path(
                &format!(
                    "\
* two nets take one template
.param vcc=4
rload0 mix0 0 1k
rload1 mix1 0 1k
.model pull d_pullup
apull0 [mix0] pull
apull1 [mix1] pull
.control
pre_set auto_bridge_d_out = ( \".include filtered.sub\" \"xbridge%d %s %s filtered vcc=%g\" 1 )
.endc
.subckt lone p n
r1 p n 1k
.ends
{card}
.end
"
                ),
                &directory.join("main.cir"),
            )
            .expect("deck parses");
            Engine::default()
                .build_circuit(&netlist)
                .expect("circuit builds")
        };
        // The bridges by the boundary each serves, each a filter of its own.
        let bridges = |circuit: &CircuitData| {
            assert_eq!(xspice_model_count(circuit, "s_xfer"), 0);
            assert_eq!(xspice_model_count(circuit, "dac_bridge"), 2);
            let instances: Vec<_> = circuit
                .converter_insertions()
                .iter()
                .map(|record| {
                    (
                        record.boundary.clone(),
                        record.instance.to_ascii_uppercase(),
                    )
                })
                .collect();
            let owners: BTreeSet<_> = circuit
                .translated_code_model_elements
                .iter()
                .map(|name| name.to_ascii_uppercase())
                .map(|name| name.split(".__").next().expect("a name").to_owned())
                .collect();
            assert_eq!(
                owners,
                instances
                    .iter()
                    .map(|(_, instance)| format!("{instance}.AFILTER"))
                    .collect()
            );
            instances
        };

        let written = bridges(&build(""));
        let [(mix0, first), (mix1, second)] = &written[..] else {
            panic!("two bridges: {written:?}");
        };
        assert_eq!((mix0.as_str(), mix1.as_str()), ("MIX0", "MIX1"));
        assert_ne!(first, second);

        // A name the deck itself uses is the deck's.
        let renamed = bridges(&build(&format!("{first} mix1 0 lone")));
        assert_eq!(
            renamed,
            [
                (mix0.clone(), format!("{first}_2")),
                (mix1.clone(), second.clone())
            ]
        );

        std::fs::remove_dir_all(directory).expect("remove temp dir");
    }

    /// The builds a deck takes before its circuit is built: the cards each
    /// one keeps, by name, for the next.
    fn template_builds(netlist: &Netlist) -> (Vec<Vec<String>>, Box<BuiltRfCircuit>) {
        let engine = Engine::default();
        let mut settled = Settled::default();
        let mut kept = Vec::new();
        loop {
            assert!(kept.len() < 4, "the deck is built without end: {kept:?}");
            match engine
                .elaborate_circuit(netlist, &[], None, &settled, false, None, None, &NoAbort)
                .expect("the deck builds")
            {
                Elaborated::Circuit(built) => return (kept, built),
                Elaborated::Reference(reference) => settled.reference = Some(reference),
                Elaborated::TemplateCards(cards) => {
                    kept.push(cards.names());
                    settled.template_cards.append(cards);
                }
            }
        }
    }

    /// Templates that write cards which translate, one for a net the deck
    /// drives and one for a net it reads, take one further build together. A
    /// card that reads another digital net of the deck makes that net need a
    /// bridge, which takes one more.
    #[test]
    fn auto_bridge_template_cards_take_one_build_for_each_set_of_new_bridges() {
        let directory =
            std::env::temp_dir().join(format!("rspice-auto-bridge-builds-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create temp dir");
        std::fs::write(
            directory.join("both.sub"),
            "\
.subckt outward d a
adac [d] [m] dm
.model dm dac_bridge(out_low=0 out_high=5)
again m a law
.model law gain(gain=0.5)
.ends
.subckt inward a d
again a m law
.model law gain(gain=2)
aadc [m] [d] am
.model am adc_bridge(in_low=2 in_high=3)
.ends
.global other
.subckt reads d a
adac [d] [m] dm
.model dm dac_bridge(out_low=0 out_high=5)
asum [m other] a law
.model law summer(in_gain=[1 0.25])
.ends
",
        )
        .expect("write include file");
        let builds = |cards: &str, templates: &str| {
            let netlist = Netlist::parse_with_path(
                &format!(
                    "\
* templates that write cards which translate
vin a 0 pulse(0 5 1u 10n 10n 5u 10u)
.model buf d_buffer
rload out 0 1k
{cards}
.control
{templates}
.endc
.end
"
                ),
                &directory.join("main.cir"),
            )
            .expect("deck parses");
            template_builds(&netlist)
        };

        let (kept, both) = builds(
            "abuf a out buf",
            "pre_set auto_bridge_d_out = ( \".include both.sub\" \"xb%d %s %s outward\" 1 )
pre_set auto_bridge_d_in = ( \".include both.sub\" \"xb%d %s %s inward\" 1 )",
        );
        let [cards] = &kept[..] else {
            panic!("one further build: {kept:?}");
        };
        assert_eq!(cards.len(), 4, "{cards:?}");
        assert_eq!(xspice_model_count(&both.circuit, "gain"), 0);
        assert_eq!(xspice_model_count(&both.circuit, "dac_bridge"), 1);
        assert_eq!(xspice_model_count(&both.circuit, "adc_bridge"), 1);

        let (kept, read) = builds(
            "aadc [a] [gate] adc
.model adc adc_bridge(in_low=2 in_high=3)
abuf gate out buf
aother gate other fam
.model fam d_buffer(family=\"74HCT\")",
            "pre_set auto_bridge_d_out = ( \".include both.sub\" \"xb%d %s %s reads\" 1 )
pre_set auto_bridge_74HCT_d_out = ( \".include both.sub\" \"xb%d %s %s outward\" 1 )",
        );
        let [first, second] = &kept[..] else {
            panic!("two further builds: {kept:?}");
        };
        assert!(first.iter().any(|name| name.ends_with(".ASUM")), "{kept:?}");
        assert!(
            second.iter().any(|name| name.ends_with(".AGAIN")),
            "{kept:?}"
        );
        assert_eq!(xspice_model_count(&read.circuit, "dac_bridge"), 2);
        assert_eq!(read.circuit.converter_insertions().len(), 2);

        std::fs::remove_dir_all(directory).expect("remove temp dir");
    }

    #[test]
    fn auto_bridge_template_include_setup_resolves_model_card() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "rspice-auto-bridge-include-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        std::fs::write(
            temp_dir.join("bridge_models.cir"),
            ".model included_dac dac_bridge(out_low = -0.5 out_high = 4.4)\n",
        )
        .expect("write include file");

        let deck_path = temp_dir.join("main.cir");
        let netlist = Netlist::parse_with_path(
            "\
* auto bridge template include setup
rload mix 0 1k
.model pull d_pullup
apull [mix] pull
.control
pre_set auto_bridge_d_out = ( \".include bridge_models.cir\" \"ainc%d [ %s ] [ %s ] included_dac\" 1 )
.endc
.end
",
            &deck_path,
        )
        .expect("deck parses with source path");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_low"), -0.5);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 4.4);

        std::fs::remove_dir_all(temp_dir).expect("remove temp dir");
    }

    #[test]
    fn auto_bridge_template_include_setup_builds_subcircuit_bridge() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "rspice-auto-bridge-subckt-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        std::fs::write(
            temp_dir.join("bridge_sub.cir"),
            "\
.subckt auto_buf dig ana vcc=5
.model auto_dac dac_bridge(out_low = 0 out_high = {vcc})
abuf [ dig ] [ internal ] auto_dac
rint internal ana 100
.ends
",
        )
        .expect("write bridge subckt include file");

        let deck_path = temp_dir.join("main.cir");
        let netlist = Netlist::parse_with_path(
            "\
* auto bridge template subcircuit setup
.param vcc=4.4
rload mix 0 1k
.model pull d_pullup
apull [mix] pull
.control
pre_set auto_bridge_d_out = ( \".include bridge_sub.cir\" \"xauto_buf%d %s %s auto_buf vcc=%g\" 1 )
.endc
.end
",
            &deck_path,
        )
        .expect("deck parses with source path");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(single_xspice_param(&circuit, "dac_bridge", "out_high"), 4.4);
        assert!(
            circuit
                .resistors
                .names
                .iter()
                .any(|name| name.to_ascii_uppercase().contains("RINT")),
            "generated bridge subcircuit should add the included rint resistor"
        );

        std::fs::remove_dir_all(temp_dir).expect("remove temp dir");
    }

    #[test]
    fn auto_bridge_uses_custom_digital_param_name() {
        let netlist = Netlist::parse(
            "\
* auto bridge uses auto_bridge_parm_d
.param vcc=5 vdd=1.8
rload mix 0 1k
.model pull d_pullup
apull [mix] pull
.control
pre_set auto_bridge_parm_d = vdd
.endc
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(xspice_model_count(&circuit, "d_pullup"), 1);
        assert_eq!(xspice_model_count(&circuit, "dac_bridge"), 1);
        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_high"),
            1.8,
            "auto_bridge_parm_d should select vdd instead of the default vcc parameter"
        );
    }

    /// A deck with one rail and no `vcc` parameter converts against that rail
    /// rather than against 3.3 V.
    #[test]
    fn auto_bridge_derives_the_supply_from_the_only_rail_that_reaches_it() {
        let netlist = Netlist::parse(
            "\
* auto bridge with a rail and no vcc parameter
v1 vdd 0 dc 5
rpull mix vdd 10k
.model pull d_pullup
apull [mix] pull
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        // The 5 V rail reaches the boundary through rpull, so it is the
        // supply, and an inferred rail binds live: the converter reads vdd
        // through its supply port and its levels are fractions of it.
        let dac = single_xspice_instance(&circuit, "__rspice_tracking_dac");
        let rail = circuit.get_node_by_name("vdd").expect("the rail's node");
        assert!(
            matches!(
                dac.connection("sup"),
                Some(crate::xspice::PortConnection::Analog(node)) if *node == rail
            ),
            "the converter reads the rail's node"
        );
        assert_eq!(
            single_xspice_param(&circuit, "__rspice_tracking_dac", "out_high"),
            1.0,
            "a 1 is the whole supply"
        );
        assert_eq!(
            single_xspice_param(&circuit, "__rspice_tracking_dac", "out_low"),
            0.0,
            "the low level is still ground"
        );
    }

    /// Ground is not a path. Every rail touches it, so a walk through it would
    /// put every rail on every net.
    #[test]
    fn auto_bridge_does_not_reach_a_rail_through_ground() {
        let netlist = Netlist::parse(
            "\
* the rail and the boundary share only ground
v1 vdd 0 dc 5
rvdd vdd 0 1k
rload mix 0 1k
.model pull d_pullup
apull [mix] pull
.end
",
        )
        .expect("deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("circuit builds");

        assert_eq!(
            single_xspice_param(&circuit, "dac_bridge", "out_high"),
            3.3,
            "no rail reaches the boundary, so the default stands"
        );
    }

    /// Two rails at different levels is the case a silent default used to
    /// swallow; picking one of them is the same mistake with extra steps.
    #[test]
    fn auto_bridge_refuses_two_rails_reaching_one_boundary() {
        let netlist = Netlist::parse(
            "\
* a 1.8 V core rail and a 5 V I/O rail on one boundary net
vcore vcore 0 dc 1.8
vio vio 0 dc 5
rcore mix vcore 10k
rio mix vio 10k
.model pull d_pullup
apull [mix] pull
.end
",
        )
        .expect("deck parses");

        let message = Engine::default()
            .build_circuit(&netlist)
            .expect_err("two supplies on one boundary are refused")
            .to_string();
        assert!(
            message.contains("VCORE = 1.8 V") && message.contains("VIO = 5 V"),
            "the refusal names both rails, got: {message}"
        );
    }

    #[test]
    fn legacy_bsim1_rsh_uses_unit_default_diffusion_squares() {
        let netlist = Netlist::parse(
            "legacy BSIM1 default diffusion squares\n\
             vds d 0 0.05\n\
             vgs g 0 1.8\n\
             m1 d g 0 0 b1 l=10u w=50u\n\
             .model b1 nmos level=4 tox=0.03 vdd=5 rsh=35\n\
             .end\n",
        )
        .expect("legacy BSIM1 deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("legacy BSIM1 circuit builds");
        let drain = circuit.get_node_by_name("d").expect("external drain node");
        let drain_prime = circuit
            .get_node_by_name("m1.__dint")
            .expect("RSH creates a drain prime node");
        let source_prime = circuit
            .get_node_by_name("m1.__sint")
            .expect("RSH creates a source prime node");
        let mosfet = circuit
            .mosfets
            .devices
            .first()
            .expect("one legacy BSIM1 device");

        assert!(mosfet.uses_legacy_bsim());
        assert_eq!(mosfet.node_drain, drain_prime);
        assert_eq!(mosfet.node_source, source_prime);

        for (name, node_pos, node_neg) in [
            ("m1.__rd", drain, drain_prime),
            ("m1.__rs", 0, source_prime),
        ] {
            let index = circuit
                .resistors
                .names
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("expected generated resistor {name}"));
            let stamp = circuit.resistors.stamps[index];
            assert_eq!(stamp.pp.row, node_pos, "{name} positive terminal");
            assert_eq!(stamp.nn.row, node_neg, "{name} negative terminal");
            assert!(
                (circuit.resistors.conductances[index] - 1.0 / 35.0).abs() <= 1.0e-15,
                "{name} must implement RSH times the default one diffusion square"
            );
        }
    }

    #[test]
    fn legacy_bsim1_explicit_zero_diffusion_squares_disable_prime_nodes() {
        let netlist = Netlist::parse(
            "legacy BSIM1 zero diffusion squares\n\
             vds d 0 0.05\n\
             vgs g 0 1.8\n\
             m1 d g 0 0 b1 l=10u w=50u nrd=0 nrs=0\n\
             .model b1 nmos level=4 tox=0.03 vdd=5 rsh=35\n\
             .end\n",
        )
        .expect("legacy BSIM1 deck parses");

        let circuit = Engine::default()
            .build_circuit(&netlist)
            .expect("legacy BSIM1 circuit builds");
        let drain = circuit.get_node_by_name("d").expect("external drain node");
        let mosfet = circuit
            .mosfets
            .devices
            .first()
            .expect("one legacy BSIM1 device");

        assert!(mosfet.uses_legacy_bsim());
        assert_eq!(mosfet.node_drain, drain);
        assert_eq!(mosfet.node_source, 0);
        assert!(circuit.get_node_by_name("m1.__dint").is_none());
        assert!(circuit.get_node_by_name("m1.__sint").is_none());
        assert!(
            circuit.resistors.names.iter().all(|name| {
                !name.eq_ignore_ascii_case("m1.__rd") && !name.eq_ignore_ascii_case("m1.__rs")
            }),
            "explicit zero NRD/NRS must suppress both generated resistors"
        );
    }

    #[test]
    fn circuit_builder_honors_cancellation_before_construction() {
        let netlist = Netlist::parse("cancelled build\nV1 in 0 1\nR1 in 0 1k\n.end")
            .expect("cancellation fixture parses");

        assert!(matches!(
            Engine::default()
                .build_circuit_with_abort(&netlist, &crate::abort_signal::ImmediateAbort,),
            Err(SimulationError::Aborted)
        ));
    }

    #[test]
    fn circuit_builder_rechecks_source_limits_from_its_engine_policy() {
        let source = "strict engine source\nV1 in 0 1\nR1 in 0 1k\n.end\n";
        let netlist = Netlist::parse(source).expect("fixture parses under default policy");
        let mut config = crate::engine::SimulationConfig::default();
        config.resource_limits.max_netlist_bytes = source.len() - 1;

        let error = Engine::new(config)
            .build_circuit(&netlist)
            .expect_err("engine-specific source byte ceiling must be authoritative");

        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::NetlistBytes,
                requested,
                limit,
            }) if requested == source.len() && limit == source.len() - 1
        ));
    }

    #[test]
    fn circuit_builder_rechecks_source_line_limit_from_its_engine_policy() {
        let source = "strict engine lines\nV1 in 0 1\nR1 in 0 1k\n.end\n";
        let netlist = Netlist::parse(source).expect("fixture parses under default policy");
        let mut config = crate::engine::SimulationConfig::default();
        config.resource_limits.max_netlist_lines = 2;

        let error = Engine::new(config)
            .build_circuit(&netlist)
            .expect_err("engine-specific source line ceiling must be authoritative");

        assert!(matches!(
            error,
            SimulationError::ResourceLimit(ResourceLimitError {
                resource: ResourceKind::NetlistLines,
                requested: 3,
                limit: 2,
            })
        ));
    }

    #[test]
    fn xyce_builder_freezes_bh_source_order_from_reversed_bft() {
        let deck = "Xyce Core source load order\n\
            .tran 0 4\n\
            R1 1 0 1\n\
            L1 1 0 20\n\
            I1 1 0 SIN(0 .1 1 1)\n\
            I2 1 0 SIN(0 .2 1 2)\n\
            I3 1 0 SIN(0 .8 1 3)\n\
            K1 L1 1 CORE_MODEL\n\
            .model CORE_MODEL CORE (LEVEL=2 MS=510K A=62 C=.92 K=25 ALPHA=3.7e-4 AREA=1.12 GAP=0 PATH=8.49)\n\
            .end\n";
        let netlist = Netlist::parse(deck).expect("Core load-order fixture parses");
        let circuit =
            Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
                .build_circuit(&netlist)
                .expect("Core load-order fixture builds");

        assert_eq!(circuit.xyce_load_plan().current_sources(), &[2, 1, 0]);
        assert_eq!(circuit.xyce_load_plan().cores(), &[0]);
        assert!(circuit.xyce_load_plan().core_groups().is_empty());
    }

    /// Which mixed boundary nets are event-only, which keep their bridges, and
    /// which keep a matrix row — over every topology a boundary net can have.
    ///
    /// Nothing else pins this classification, and each answer is a different
    /// runtime. An event-only net is resolved entirely inside the shared
    /// digital store: its bridges are stripped and it claims no row. A bridged
    /// net is an ordinary analog node that the D/A source drives, and the deck
    /// may load it or not. The first two rows are the ones that used to
    /// disagree with each other — the same module, the same port, and a
    /// resistor as the only difference between a net that read its supply level
    /// and a net that read 0 V.
    ///
    /// The last row is that ruling read the other way round: a lone A/D INPUT
    /// port is analog for the same reason a lone D/A output is — one discrete
    /// endpoint does not make a net event-only — and it keeps both its bridge
    /// and its row. The row is not the bridge's doing. `coupled_nodes` spans
    /// every terminal the host's analog device carries and a module's discrete
    /// ports are terminals too, so every net this classifier leaves out of
    /// `event_nodes` keeps one. What differs is whether anything stamps into it:
    /// a D/A net needs the row because its Thevenin source lands there, while an
    /// A/D net only reads its node, so the row stays a reserved entry nothing
    /// fills — kept nonsingular by the nodal gmin floor, leaving the reader to
    /// sample the 0 V an undriven analog node holds.
    #[cfg(feature = "veriloga")]
    #[test]
    fn mixed_boundary_topologies_classify_event_nodes_bridges_and_rows() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let write_model = |module: &str, source: &str| {
            let path = std::env::temp_dir().join(format!(
                "rspice-mixed-boundary-{module}-{}-{unique}.va",
                std::process::id()
            ));
            std::fs::write(&path, source).expect("write the boundary model file");
            (path.display().to_string().replace('\\', "/"), path)
        };
        let (driver, driver_path) = write_model(
            "driver",
            "module driver(q);\n output q; reg q;\n initial begin q=0; #4 q=1; end\nendmodule\n",
        );
        let (reader, reader_path) = write_model(
            "reader",
            "module reader(d);\n input d; wire d;\n reg seen;\n initial seen=0;\n \
             always @(d) seen=1;\nendmodule\n",
        );

        // The deck body, the boundary net it is asked about, then: is that net
        // event-only, how many boundary bridges still land on it, and does a
        // host still claim its matrix row.
        for (label, body, probe, event_only, bridges, coupled) in [
            (
                "a lone discrete output port",
                format!("X1 q driver\n.va \"{driver}\"\n"),
                "q",
                false,
                1,
                true,
            ),
            (
                "a discrete output port and a resistor",
                format!("X1 q driver\nR1 q 0 1k\n.va \"{driver}\"\n"),
                "q",
                false,
                1,
                true,
            ),
            (
                "two mixed boundary ports",
                format!("X1 q driver\nX2 q reader\n.va \"{driver}\"\n.va \"{reader}\"\n"),
                "q",
                true,
                0,
                false,
            ),
            (
                "a discrete port and a code-model digital port",
                format!("X1 q driver\napull [q] pull\n.model pull d_pullup()\n.va \"{driver}\"\n"),
                "q",
                true,
                0,
                false,
            ),
            (
                "a discrete port and a code-model analog port",
                format!(
                    "X1 q driver\nA1 q qo amp\n.model amp gain(gain=1)\nR2 qo 0 1k\n.va \"{driver}\"\n"
                ),
                "q",
                false,
                1,
                true,
            ),
            (
                "a lone discrete input port",
                format!("X1 d reader\n.va \"{reader}\"\n"),
                "d",
                false,
                1,
                true,
            ),
        ] {
            let deck = format!("* mixed boundary topology\n{body}.end\n");
            let netlist =
                Netlist::parse(&deck).unwrap_or_else(|error| panic!("{label} parses: {error}"));
            let circuit = Engine::default()
                .build_circuit(&netlist)
                .unwrap_or_else(|error| panic!("{label} builds: {error}"));
            let node = circuit
                .get_node_by_name(probe)
                .unwrap_or_else(|| panic!("{label}: the deck named node {probe}"));

            let classified = circuit
                .scheduler
                .mixed_digital_coordinator
                .as_ref()
                .is_some_and(|digital| digital.event_nodes().any(|event| event == node));
            assert_eq!(classified, event_only, "{label}: event-only classification");

            let converted = circuit.xspice_instances.iter().filter(|instance| {
                matches!(instance.model_name(), "__rspice_connect_dac" | "__rspice_connect_adc")
                    && instance.connections().iter().any(|connection| {
                        matches!(connection, crate::xspice::PortConnection::AnalogVector(nodes) if nodes.contains(&node))
                    })
            }).count();
            assert_eq!(converted, bridges, "{label}: converters on the net");

            let claims_row = circuit
                .mixed_signal_hosts
                .iter()
                .any(|host| host.coupled_nodes().contains(&node));
            assert_eq!(
                claims_row, coupled,
                "{label}: matrix row claimed for the net"
            );
        }

        std::fs::remove_file(&driver_path).expect("remove the driver model file");
        std::fs::remove_file(&reader_path).expect("remove the reader model file");
    }
}
