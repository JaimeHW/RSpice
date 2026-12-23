//! Structural identity for a fully built circuit.
//!
//! Run planners need this before publishing any coordinate output.  The
//! fingerprint is assembled from the actual MNA unknown layout and frozen
//! sparse pattern plus the flattened component/model vocabulary.  Numeric
//! values are deliberately absent, so ordinary parameter sweeps keep one
//! topology identity while conditionals and topology-selecting model options
//! change it.
//!
//! The computation lives here rather than on `Engine` because
//! [`TopologyFingerprint`] is a planning identity: it is consumed by the deck
//! materializer that publishes coordinate output, and an engine that reached
//! up for it would invert the layer order (see `tests/contracts/module_layering.rs`).
//! Both directions of the work are still done exactly once — the engine
//! elaborates, this module names the result.

use std::collections::BTreeMap;

use super::{TopologyComponent, TopologyFingerprint};
use crate::abort_signal::{AbortSignal, NoAbort};
use crate::engine::{BuiltTopology, Engine, SimulationError};
use crate::netlist::{
    Element, ElementKind, FlattenerConfig, Netlist, ParseWithAbortError, XspicePort,
    flatten_netlist_with_models_config_with_abort, reduce_supernode_topology,
};

/// Fingerprint the solver topology an engine produces from a parsed netlist.
pub fn topology_fingerprint(
    engine: &Engine,
    netlist: &Netlist,
) -> Result<TopologyFingerprint, SimulationError> {
    topology_fingerprint_with_abort(engine, netlist, &NoAbort)
}

/// Elaborate the circuit an engine builds from a parsed netlist, and refuse
/// it on every error [`topology_fingerprint_with_abort`] would, without
/// naming its topology.
///
/// A planner refuses a deck whose coordinates do not all build before it
/// solves any of them, as LTspice does a `.STEP` value its circuit cannot
/// take, and names a coordinate's topology later from the circuit that
/// coordinate's own solve builds, when something publishes it.
pub(crate) fn validate_topology_with_abort(
    engine: &Engine,
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let engine = engine.resolved_for_netlist(netlist);
    elaborated_topology(&engine, netlist, abort)?;
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    Ok(())
}

/// The matrix is the authoritative elaborated sparsity, including
/// generated/private unknowns selected by model options. A run that kept the
/// topology of the circuit its analyses built is named by that build;
/// otherwise the deck is elaborated here, and its own build has already
/// reported its topology warnings.
fn elaborated_topology(
    engine: &Engine,
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<BuiltTopology, SimulationError> {
    match engine.built_topology(netlist) {
        Some(built) => Ok(built),
        None => {
            let circuit = crate::engine::without_repeated_topology_reports(|| {
                engine.build_circuit_with_abort(netlist, abort)
            })?;
            BuiltTopology::of(engine, &circuit)
        }
    }
}

/// Fingerprint the solver topology while observing cooperative aborts.
pub fn topology_fingerprint_with_abort(
    engine: &Engine,
    netlist: &Netlist,
    abort: &dyn AbortSignal,
) -> Result<TopologyFingerprint, SimulationError> {
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    let engine = engine.resolved_for_netlist(netlist);
    let built = elaborated_topology(&engine, netlist, abort)?;
    if abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }

    // Every build restarts and consumes the deterministic statistical
    // stream. Restart it again so topology descriptors are produced from the
    // exact same flattened coordinate, not the next pseudo-random draw.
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
    .map_err(|error| match error {
        // Cancellation is not a property of the deck. Folding it into a
        // circuit error would publish a cancelled coordinate as an invalid
        // one, which costs the caller the timeout exit code and the "stop at
        // the next safe point" contract.
        ParseWithAbortError::Aborted => SimulationError::Aborted,
        ParseWithAbortError::Parse(error) => SimulationError::Circuit(format!(
            "topology fingerprint hierarchy flattening failed: {error}"
        )),
    })?;
    if netlist.options.topology_supernode.unwrap_or(false) {
        flattened.elements = reduce_supernode_topology(
            flattened.elements,
            netlist
                .options
                .device_zero_resistance_tol
                .unwrap_or(crate::netlist::XYCE_DEFAULT_ZERO_RESISTANCE_TOL),
        )
        .elements;
    }

    let mut nodes = vec!["0".to_string()];
    nodes.extend(built.node_names.iter().cloned());
    let canonical_nodes = nodes
        .iter()
        .map(|name| (name.trim().to_ascii_lowercase(), name.clone()))
        .collect::<BTreeMap<_, _>>();
    let ground_policy = netlist.ground_policy();

    let mut model_types = BTreeMap::new();
    // Source order never decides which spelling becomes canonical.
    for model in netlist.models.iter().chain(flattened.scoped_models.iter()) {
        let candidate = model.model_type.to_ascii_lowercase();
        model_types
            .entry(model.name.to_ascii_lowercase())
            .and_modify(|kind: &mut String| {
                if candidate < *kind {
                    kind.clone_from(&candidate);
                }
            })
            .or_insert(candidate);
    }

    let mut components = Vec::with_capacity(flattened.elements.len().saturating_add(1));
    for element in &flattened.elements {
        if abort.is_aborted() {
            return Err(SimulationError::Aborted);
        }
        let (kind, model_reference) = element_kind_and_model(&element.kind);
        let model_identity = model_reference.map_or_else(
            || format!("builtin:{kind}"),
            |name| {
                let implementation = model_types
                    .get(&name.to_ascii_lowercase())
                    .map_or("untyped", String::as_str);
                format!("model:{implementation}:{}", name.to_ascii_lowercase())
            },
        );
        let terminals = element_terminal_names(element)
            .into_iter()
            .map(|terminal| {
                let canonical = ground_policy.canonical_node(&terminal);
                canonical_nodes
                    .get(&canonical.to_ascii_lowercase())
                    .cloned()
                    .ok_or_else(|| {
                        SimulationError::Circuit(format!(
                            "cannot fingerprint elaborated topology: flattened component '{}' terminal '{}' is absent from the built circuit node namespace",
                            element.name, terminal
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        components.push(
            TopologyComponent::new(
                kind,
                &element.name,
                model_identity,
                terminals,
                std::iter::empty(),
            )
            .map_err(topology_error)?,
        );
    }

    // Component descriptors retain identity/terminals; this aggregate
    // descriptor retains the exact assembled matrix positions.  Keeping
    // the two facts in one collision-resistant fingerprint avoids
    // assigning shared nonlinear positions to an arbitrary device.
    components.push(
        TopologyComponent::new(
            "assembled-mna",
            "rspice-assembled-circuit",
            format!("sparse-mna-v1:devices={}", built.devices),
            nodes.iter().cloned(),
            built.stamp_sparsity,
        )
        .map_err(topology_error)?,
    );

    let mut unknown_layout = built
        .node_names
        .iter()
        .map(|name| format!("v({name})"))
        .collect::<Vec<_>>();
    unknown_layout.extend(built.branch_names.iter().map(|name| format!("i({name})")));
    unknown_layout.extend((0..built.hidden_states).map(|index| format!("state-unknown-{index}")));
    let state_layout = (0..built.hidden_states)
        .map(|index| format!("state-{index}"))
        .collect::<Vec<_>>();

    TopologyFingerprint::from_materialized(nodes, unknown_layout, state_layout, components)
        .map_err(topology_error)
}

fn topology_error(error: impl std::fmt::Display) -> SimulationError {
    SimulationError::Circuit(format!("cannot fingerprint elaborated topology: {error}"))
}

fn element_kind_and_model(kind: &ElementKind) -> (&'static str, Option<&str>) {
    match kind {
        ElementKind::Resistor { model, .. } => ("resistor", model.as_deref()),
        ElementKind::Capacitor { model, .. } => ("capacitor", model.as_deref()),
        ElementKind::Inductor { model, .. } => ("inductor", model.as_deref()),
        ElementKind::JilesAthertonInductor { model, .. } => {
            ("jiles-atherton-inductor", Some(model))
        }
        ElementKind::VoltageSource(_)
        | ElementKind::VoltageSourceDeferred(_)
        | ElementKind::RfPortDeferred { .. } => ("voltage-source", None),
        ElementKind::CurrentSource(_) | ElementKind::CurrentSourceDeferred(_) => {
            ("current-source", None)
        }
        ElementKind::Diode { model, .. } => ("diode", Some(model)),
        ElementKind::Bjt { model, .. } => ("bjt", Some(model)),
        ElementKind::Mosfet { model, .. } => ("mosfet", Some(model)),
        ElementKind::Jfet { model, .. } => ("jfet", Some(model)),
        ElementKind::Mesfet { model, .. } => ("mesfet", Some(model)),
        ElementKind::XyceMemristor { model, .. } => ("xyce-memristor", Some(model)),
        ElementKind::NPort { model, .. } => ("nport", model.as_deref()),
        ElementKind::Vcvs { .. } => ("vcvs", None),
        ElementKind::Cccs { .. } => ("cccs", None),
        ElementKind::Vccs { .. } => ("vccs", None),
        ElementKind::DeferredTransfer { .. } => ("transfer-source", None),
        ElementKind::UrcLine(_) => ("distributed-rc-line", None),
        ElementKind::Ccvs { .. } => ("ccvs", None),
        ElementKind::BehavioralVoltage { .. } => ("behavioral-voltage", None),
        ElementKind::BehavioralCurrent { .. } => ("behavioral-current", None),
        ElementKind::ElectronicLoad { mode, .. } => ("electronic-load", Some(mode.card_word())),
        ElementKind::VSwitch { model, .. } => ("voltage-switch", Some(model)),
        ElementKind::ISwitch { model, .. } => ("current-switch", Some(model)),
        ElementKind::GenericSwitch { model, .. } => ("generic-switch", Some(model)),
        ElementKind::TransmissionLine { model, .. } => ("transmission-line", model.as_deref()),
        ElementKind::Coupling { model, .. } => ("coupling", model.as_deref()),
        ElementKind::Subcircuit { subckt_name, .. } => ("subcircuit", Some(subckt_name)),
        ElementKind::Xspice { model, .. } => ("xspice", Some(model)),
        ElementKind::SpecialFunction { function, .. } => {
            ("special-function", Some(function.model_token()))
        }
        ElementKind::StateMachine(_) => ("state-machine", None),
    }
}

fn element_terminal_names(element: &Element) -> Vec<String> {
    let mut terminals = element.nodes.clone();
    match &element.kind {
        ElementKind::Vcvs { control_nodes, .. } | ElementKind::Vccs { control_nodes, .. } => {
            terminals.extend([control_nodes.0.clone(), control_nodes.1.clone()]);
        }
        ElementKind::VSwitch {
            control_pos,
            control_neg,
            ..
        } => terminals.extend([control_pos.clone(), control_neg.clone()]),
        ElementKind::Xspice { ports, .. } => {
            for port in ports {
                append_xspice_port_nodes(port, &mut terminals);
            }
        }
        _ => {}
    }
    terminals
}

fn append_xspice_port_nodes(port: &XspicePort, terminals: &mut Vec<String>) {
    match port {
        XspicePort::Analog(node)
        | XspicePort::ExplicitVoltage(node)
        | XspicePort::Digital(node)
        | XspicePort::ExplicitDigital(node)
        | XspicePort::DigitalInverted(node)
        | XspicePort::Conductance(node)
        | XspicePort::Current(node)
        | XspicePort::Hybrid(node) => terminals.push(node.clone()),
        XspicePort::AnalogVector(nodes) | XspicePort::DigitalVector(nodes) => {
            terminals.extend(nodes.iter().cloned());
        }
        XspicePort::DigitalVectorMixed(nodes) => {
            terminals.extend(nodes.iter().map(|node| node.name.clone()));
        }
        XspicePort::DifferentialVoltage { pos, neg }
        | XspicePort::DifferentialCurrent { pos, neg }
        | XspicePort::DifferentialConductance { pos, neg }
        | XspicePort::DifferentialHybrid { pos, neg } => {
            terminals.extend([pos.clone(), neg.clone()]);
        }
        XspicePort::VoltageName(_) | XspicePort::Null => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abort_signal::CountingAbort;

    /// A deck whose hierarchy expansion is long enough that cancellation can
    /// land inside the flattener rather than only at the entry checks.
    fn hierarchical_deck() -> Netlist {
        let mut source = String::from("cancellable topology\n.subckt leg a b\nR1 a b 1k\n.ends\n");
        for index in 0..24 {
            source.push_str(&format!("X{index} n{index} n{} leg\n", index + 1));
        }
        source.push_str("V1 n0 0 1\nRT n24 0 1k\n.end\n");
        Netlist::parse(&source).expect("hierarchical deck parses")
    }

    #[test]
    fn cancelling_the_fingerprint_reports_a_stop_at_every_poll() {
        let netlist = hierarchical_deck();
        let engine = Engine::default();

        // How many times a complete fingerprint polls; every one of those is
        // a point at which a `--timeout` can land.
        let complete = CountingAbort::new(usize::MAX);
        topology_fingerprint_with_abort(&engine, &netlist, &complete)
            .expect("an uncancelled fingerprint succeeds");
        let polls = complete.count();
        assert!(polls > 1, "the fingerprint must poll for cancellation");

        for threshold in 0..polls {
            let abort = CountingAbort::new(threshold);
            match topology_fingerprint_with_abort(&engine, &netlist, &abort) {
                Ok(_) => {}
                Err(error) => assert!(
                    error.is_stopped(),
                    "cancelling at poll {} reported a deck failure instead of a stop: {error}",
                    threshold + 1
                ),
            }
        }
    }

    #[test]
    fn numeric_values_do_not_change_the_assembled_topology_fingerprint() {
        let first = Netlist::parse("same topology\nV1 in 0 1\nR1 in 0 1k\n.end\n")
            .expect("first deck parses");
        let second = Netlist::parse("same topology\nV1 in 0 2\nR1 in 0 2k\n.end\n")
            .expect("second deck parses");
        let engine = Engine::default();

        assert_eq!(
            topology_fingerprint(&engine, &first).expect("first topology"),
            topology_fingerprint(&engine, &second).expect("second topology")
        );
    }

    #[test]
    fn component_membership_and_connectivity_change_the_fingerprint() {
        let base = Netlist::parse("base topology\nV1 in 0 1\nR1 in 0 1k\n.end\n")
            .expect("base deck parses");
        let parallel =
            Netlist::parse("parallel topology\nV1 in 0 1\nR1 in 0 1k\nR2 in 0 2k\n.end\n")
                .expect("parallel deck parses");
        let extra_node =
            Netlist::parse("extra topology\nV1 in 0 1\nR1 in out 1k\nR2 out 0 1k\n.end\n")
                .expect("extra-node deck parses");
        let engine = Engine::default();
        let base = topology_fingerprint(&engine, &base).expect("base topology");

        assert_ne!(
            base,
            topology_fingerprint(&engine, &parallel).expect("parallel topology")
        );
        assert_ne!(
            base,
            topology_fingerprint(&engine, &extra_node).expect("extra-node topology")
        );
    }

    #[test]
    fn terminal_polarity_order_is_part_of_the_fingerprint() {
        let forward = Netlist::parse("forward polarity\nV1 a b 1\nR1 a 0 1k\nR2 b 0 1k\n.end\n")
            .expect("forward deck parses");
        let reverse = Netlist::parse("reverse polarity\nV1 b a 1\nR1 a 0 1k\nR2 b 0 1k\n.end\n")
            .expect("reverse deck parses");
        let engine = Engine::default();

        assert_ne!(
            topology_fingerprint(&engine, &forward).expect("forward topology"),
            topology_fingerprint(&engine, &reverse).expect("reverse topology"),
            "terminal order and source polarity must remain structural"
        );
    }
}
