//! Elaborate mixed Verilog-AMS X-cards into one analog device and typed ports.
//!
//! Typed ports select electrical conversion after the entire deck is wired,
//! using `mixed_boundaries` and the common converter materializer. Pure event
//! connections join the shared resolver. Input threshold detectors retain the
//! host's root-localization and feedback-causality contract while the common
//! converter scheduler owns digital publication and propagation delay.
//! Packed port order and deck trace/bus labels survive private event endpoints.

use crate::circuit::SensitivityNet;
use crate::xspice::event_scheduler::SchedulerLimits;
use crate::xspice::verilog::{BoundaryBus, MixedSignalHost};
use crate::{CircuitData, ElaborationError, ElaborationErrorKind, SimulationError};

use super::veriloga_instances::PreparedInstance;

/// Every refusal this module raises is about one X-card bound to one master,
/// so it is built once here rather than formatted at each site: the instance
/// and the master are the subject the rendering prints, and the `detail` each
/// site passes is the reason alone.
fn refuse(
    instance: &str,
    module: &str,
    kind: ElaborationErrorKind,
    detail: impl Into<String>,
) -> SimulationError {
    ElaborationError::new(kind, detail)
        .instance(instance)
        .module(module)
        .into()
}

/// Which binding step a host construction or update failure belongs to.
///
/// `MixedSignalError` already separates a source the compiler would not build
/// from a bridge declaration it will not execute, and both are the author's to
/// fix; everything else it can return at elaboration time is the engine
/// failing a step it expected to complete.
fn host_failure_kind(error: &crate::xspice::verilog::MixedSignalError) -> ElaborationErrorKind {
    use crate::xspice::verilog::MixedSignalError as Error;
    match error {
        Error::Compile { .. } => ElaborationErrorKind::CompileRefusal,
        Error::InvalidBridge { .. } => ElaborationErrorKind::PortDiscipline,
        _ => ElaborationErrorKind::Internal,
    }
}

/// Which way one boundary port faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryDirection {
    /// The analog side drives and the module reads.
    AnalogToDiscrete,
    /// The module drives and the analog side reads.
    DiscreteToAnalog,
    Bidirectional,
}

impl BoundaryDirection {
    fn link_direction(self) -> rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection {
        use rspice_veriloga::canonical_ir::digital_link::DigitalLinkDirection as Direction;
        match self {
            Self::AnalogToDiscrete => Direction::Input,
            Self::DiscreteToAnalog => Direction::Output,
            Self::Bidirectional => Direction::Inout,
        }
    }
}

/// One bit of one boundary port, resolved to the deck node it landed on.
///
/// A scalar port contributes one of these and a vector port contributes one
/// per bit, because the deck names one node per conductor and a bridge carries
/// one node.
struct BoundaryPort {
    /// The module's name for the whole signal, which is what the discrete
    /// plan is keyed by — `count`, not `count[1]`.
    signal: String,
    /// Which bit of that signal this net carries, counted from the least
    /// significant end.
    bit: u32,
    node: usize,
    direction: BoundaryDirection,
    real: bool,
}

/// What one boundary port declared, once its bits are deck nodes.
struct BoundaryLayout {
    /// One node per HIR port, in port order — what the continuous half binds.
    analog_terminals: Vec<usize>,
    /// Every bridged net, in port order and declared MSB first within a port.
    ports: Vec<BoundaryPort>,
    /// One entry per vector boundary port, over the nodes its bits landed on.
    buses: Vec<BoundaryBus>,
}

/// Build a mixed module instance, or report that this model is not mixed.
///
/// `Ok(false)` means the effective artifact needs no discrete runtime. The
/// caller builds an analog device from the same prepared instance.
pub(super) fn try_build_mixed_signal_instance(
    circuit: &mut CircuitData,
    element: &crate::netlist::Element,
    prepared: &PreparedInstance<'_>,
    // Every net the flattened deck authors, for the one check that this
    // instance's own unknowns are not about to take a name already in use.
    authored_nets: &std::collections::HashSet<String>,
    // The k/q the run's dialect gives Verilog-A's `$vt`.
    thermal_voltage_per_kelvin: f64,
    abort: &dyn crate::abort_signal::AbortSignal,
) -> Result<bool, SimulationError> {
    let crate::netlist::ElementKind::Subcircuit { subckt_name, .. } = &element.kind else {
        return Ok(false);
    };
    let Some(artifact) = prepared.canonical_ir.as_deref() else {
        // Only a native build can reach here without an artifact, and it has
        // already refused for its own reason; an interpreter build without one
        // simply has no plan to consult, which is the analog route.
        return Ok(false);
    };
    if !artifact.digital.has_executable_content() {
        return Ok(false);
    }
    // An aliased net is a hidden terminal the analog route connects; the
    // boundary this route builds has no place for one yet.
    if let Some(alias) = artifact.hir.node_aliases.first() {
        return Err(refuse(
            &element.name,
            subckt_name,
            ElaborationErrorKind::PortDiscipline,
            format!(
                "binds `{}` to the deck node \"{}\" with `{}` and also runs discrete processes; \
                 a module with discrete processes cannot alias a deck node yet, so read the node \
                 from discrete code with `$cds_get_analog_value`",
                alias.net,
                alias.path,
                if alias.port {
                    "$analog_port_alias"
                } else {
                    "$analog_node_alias"
                }
            ),
        ));
    }

    let model = &prepared.model;
    let declared_nodes = declared_node_count(artifact);
    if element.nodes.len() != declared_nodes {
        // `num_terminals` is one per module port and says nothing about how
        // wide a port is (`rspice-veriloga`'s `canonical_compat` pins it equal
        // to `hir.ports.len()`), so it is not the number the deck must match
        // once a vector discrete port takes one node per bit. It is still what
        // the sentence should say when nothing is a vector, because then the
        // two numbers are the same and "ports" is what an author counted.
        let shape = if declared_nodes == model.num_terminals {
            format!(
                "which declares {} ports; a mixed module's discrete ports are part of its \
                 boundary, so every port must be connected",
                model.num_terminals
            )
        } else {
            format!(
                "which declares {} ports needing {declared_nodes} nodes; a mixed module's \
                 discrete ports are part of its boundary and a vector discrete port is one net \
                 per bit, so every bit must be connected",
                model.num_terminals
            )
        };
        return Err(refuse(
            &element.name,
            subckt_name,
            ElaborationErrorKind::PortCount,
            format!("connects {} nodes to a master {shape}", element.nodes.len()),
        ));
    }

    let mut terminal_nodes = Vec::with_capacity(element.nodes.len());
    for node_name in &element.nodes {
        terminal_nodes.push(if node_name.eq_ignore_ascii_case("0") {
            0
        } else {
            circuit.get_or_create_node(node_name)
        });
    }

    let layout = classify_boundary_ports(artifact, element, subckt_name, &terminal_nodes)?;
    let boundary = &layout.ports;
    // The continuous half of a mixed instance brings the same internal nodes
    // and branch currents into the same circuit, so it takes the same names
    // and is checked against the same deck nets. A deck author moving a module
    // across the two routes by adding a process must not have to rewrite the
    // probes that read it.
    let internal_names = super::veriloga_internal_node_names(Some(artifact), model.internal_nodes);
    let branch_names = super::veriloga_branch_unknown_names(model);
    // A mixed instance connects every port (checked above).
    let unknown_names = super::VerilogAUnknownNames {
        internal: &internal_names,
        branches: &branch_names,
        unconnected: &[],
    };
    unknown_names
        .check_free(
            &element.name,
            model.internal_nodes,
            model.branch_sources.len(),
            authored_nets,
            &super::hdl_spice_leaves::design_nets(element, artifact),
        )
        .map_err(|(kind, detail)| refuse(&element.name, subckt_name, kind, detail))?;
    // Event connections may be declared by a later A-card or a generated
    // bridge. The completed circuit validates this boundary after all of
    // them are registered; querying a partial node table here is order dependent.

    let mut host = MixedSignalHost::from_compiled_with_analog_setup(
        &element.name,
        std::sync::Arc::clone(model),
        artifact,
        &layout.analog_terminals,
        &prepared.overrides,
        SchedulerLimits::HDL,
        circuit.generated_simulation_parameters,
        &super::veriloga_cache::VerilogACompileControl { abort },
        &mut |device| {
            super::bind_veriloga_solver_unknowns(
                circuit,
                &element.name,
                device,
                &unknown_names,
                Some(artifact),
            )
        },
    )
    .map_err(|error| {
        if abort.is_aborted() {
            return SimulationError::Aborted;
        }
        refuse(
            &element.name,
            subckt_name,
            host_failure_kind(&error),
            format!("could not be constructed: {error}"),
        )
    })?;

    // After the setup closure has bound this instance's solver unknowns and
    // before the analysis starts, which is where the analog route applies the
    // same factor to its own device.
    if let Some(multiplicity) = prepared.multiplicity {
        host.set_multiplicity(multiplicity).map_err(|error| {
            refuse(
                &element.name,
                subckt_name,
                host_failure_kind(&error),
                format!("multiplicity update failed: {error}"),
            )
        })?;
    }

    host.set_temperature(prepared.temperature)
        .map_err(|error| {
            refuse(
                &element.name,
                subckt_name,
                host_failure_kind(&error),
                format!("temperature update failed: {error}"),
            )
        })?;
    host.set_thermal_voltage_per_kelvin(thermal_voltage_per_kelvin)
        .map_err(|error| {
            refuse(
                &element.name,
                subckt_name,
                host_failure_kind(&error),
                format!("k/q update failed: {error}"),
            )
        })?;

    // A port's supply attributes reach the converter the build inserts on
    // it, which binds to the nets they name, and its discipline selects the
    // connect statement that converts it: the one it declares, else its
    // module's `default_discipline` (Verilog-AMS LRM 2.4 section 3.8).
    for port in &artifact.hir.ports {
        circuit.port_disciplines.insert(
            (element.name.clone(), port.name.to_string()),
            crate::circuit::PortDiscipline {
                declared: port.discipline.to_string(),
                default: artifact
                    .hir
                    .default_discipline
                    .as_deref()
                    .map(str::to_owned),
            },
        );
        if port.supply_sensitivity.is_some() || port.ground_sensitivity.is_some() {
            // Match HDL spelling before SPICE lookup. The continuous layout
            // uses a logic bus's first conductor as a placeholder, which must
            // never become a supply.
            let sensitivity = |attribute: &str, name: Option<&str>| {
                let Some(name) = name else { return Ok(None) };
                let Some(formal) = artifact.hir.formal_ports.iter().find(|p| p.name == name) else {
                    return Ok(Some(SensitivityNet::Scoped(name.to_owned())));
                };
                let index = usize::from(formal.lanes[0]);
                let terminal = &artifact.hir.ports[index];
                if formal.range.is_some()
                    || formal.domain == rspice_veriloga::disciplines::Domain::Discrete
                    || port_signal(artifact, name).is_some()
                    || terminal.nature_potential.is_none()
                    || terminal.potential_units.is_some()
                {
                    return Err(refuse(
                        &element.name,
                        subckt_name,
                        ElaborationErrorKind::PortDiscipline,
                        format!(
                            "the {attribute} attribute of port '{}' names '{name}', which is \
                             not a scalar electrical terminal",
                            port.name
                        ),
                    ));
                }
                Ok(Some(SensitivityNet::Node(layout.analog_terminals[index])))
            };
            circuit
                .port_sensitivities
                .push(crate::circuit::PortSensitivity {
                    instance: element.name.clone(),
                    port: port.name.to_string(),
                    supply: sensitivity("supplySensitivity", port.supply_sensitivity.as_deref())?,
                    ground: sensitivity("groundSensitivity", port.ground_sensitivity.as_deref())?,
                });
        }
    }

    for port in boundary {
        host.declare_event_port(
            &port.signal,
            (!port.real).then_some(port.bit),
            port.node,
            port.direction.link_direction(),
        )
        .map_err(|error| {
            refuse(
                &element.name,
                subckt_name,
                host_failure_kind(&error),
                error.to_string(),
            )
        })?;
    }

    // A discrete port the design links on a circuit node of its own: one an
    // in-design discipline boundary joins to a continuous net, or a variable
    // a SPICE leaf reads. It converts as a deck-level port does.
    for port in &artifact.hir.hoisted_ports {
        if let Some(discipline) = &port.discipline {
            circuit.port_disciplines.insert(
                (element.name.clone(), port.signal.to_string()),
                crate::circuit::PortDiscipline {
                    declared: discipline.to_string(),
                    default: None,
                },
            );
        }
        let node = super::hdl_spice_leaves::hoisted_node(circuit, element, artifact, &port.net)
            .ok_or_else(|| {
                refuse(
                    &element.name,
                    subckt_name,
                    ElaborationErrorKind::Internal,
                    format!(
                        "links discrete port '{}' on a port its design does not have",
                        port.signal
                    ),
                )
            })?;
        let direction = match port.direction {
            rspice_veriloga::ast::PortDirection::Input => BoundaryDirection::AnalogToDiscrete,
            rspice_veriloga::ast::PortDirection::Output => BoundaryDirection::DiscreteToAnalog,
            rspice_veriloga::ast::PortDirection::Inout => BoundaryDirection::Bidirectional,
        };
        host.declare_event_port(&port.signal, port.bit, node, direction.link_direction())
            .map_err(|error| {
                refuse(
                    &element.name,
                    subckt_name,
                    host_failure_kind(&error),
                    error.to_string(),
                )
            })?;
        // A port inside the design converts at the nets its supply attributes
        // name there, which the design resolved to circuit nets. A root port's
        // own attributes, registered above, name the same signal first.
        let mut attributed = |net: &Option<rspice_veriloga::canonical_ir::HirExternalNet>| {
            let Some(net) = net else {
                return Ok(None);
            };
            let node = super::hdl_spice_leaves::hoisted_node(circuit, element, artifact, net)
                .ok_or_else(|| {
                    refuse(
                        &element.name,
                        subckt_name,
                        ElaborationErrorKind::Internal,
                        format!(
                            "powers discrete port '{}' from a port its design does not have",
                            port.signal
                        ),
                    )
                })?;
            Ok::<_, SimulationError>(Some(SensitivityNet::Node(node)))
        };
        let supply = attributed(&port.supply_sensitivity)?;
        let ground = attributed(&port.ground_sensitivity)?;
        if (supply.is_some() || ground.is_some())
            && !circuit.port_sensitivities.iter().any(|registered| {
                registered.instance == element.name && registered.port == port.signal
            })
        {
            circuit
                .port_sensitivities
                .push(crate::circuit::PortSensitivity {
                    instance: element.name.clone(),
                    port: port.signal.to_string(),
                    supply,
                    ground,
                });
        }
    }

    for bus in layout.buses {
        let name = bus.name.clone();
        host.declare_boundary_bus(bus).map_err(|error| {
            refuse(
                &element.name,
                subckt_name,
                host_failure_kind(&error),
                format!("could not declare boundary bus '{name}': {error}"),
            )
        })?;
    }

    log::info!(
        "Instantiated mixed Verilog-AMS module '{}' as '{}' with {} boundary net(s) in {} bus(es)",
        subckt_name,
        element.name,
        boundary.len(),
        host.boundary_buses().len()
    );
    super::ground_reference::note_module(
        circuit,
        &element.name,
        prepared.canonical_ir.as_deref(),
        host.analog_device(),
    );
    circuit.add_mixed_signal_host(host)?;
    Ok(true)
}

/// How many deck nodes an X-card must name for this module.
///
/// One per module port, except that a discrete port carries one net per bit —
/// its own refusal used to say so ("a vector boundary needs one net per bit and
/// the deck names one node"), and this is that sentence answered rather than
/// refused.
///
/// A real-valued port occupies one event net, despite having no bit width.
fn declared_node_count(artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact) -> usize {
    port_node_widths(artifact).sum()
}

/// How many consecutive X-card nodes each module port takes, in port order:
/// one, or one per bit of a vector discrete port.
pub(super) fn port_node_widths(
    artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
) -> impl Iterator<Item = usize> + '_ {
    artifact
        .hir
        .ports
        .iter()
        .map(|port| port_conductors(port_signal(artifact, &port.name)))
}

/// The discrete plan's signal for the port named `name`, which is what makes
/// the port a boundary: a port the plan does not name is an electrical
/// terminal.
fn port_signal<'a>(
    artifact: &'a rspice_veriloga::canonical_ir::CanonicalIrArtifact,
    name: &str,
) -> Option<&'a rspice_veriloga::canonical_ir::DigitalSignal> {
    artifact
        .digital
        .signals
        .iter()
        .find(|signal| signal.name == name)
}

/// What a port whose plan signal is `signal` carries.
fn port_carrier(
    signal: Option<&rspice_veriloga::canonical_ir::DigitalSignal>,
) -> crate::event_net::PortCarrier {
    use crate::event_net::PortCarrier;
    match signal {
        None => PortCarrier::Electrical,
        Some(signal) if signal.kind.is_real() => PortCarrier::Real,
        Some(_) => PortCarrier::Logic,
    }
}

/// How many consecutive X-card nodes a port whose plan signal is `signal`
/// takes: one per bit of a logic port, one for anything else.
fn port_conductors(signal: Option<&rspice_veriloga::canonical_ir::DigitalSignal>) -> usize {
    match signal {
        Some(signal) if !signal.kind.is_real() => signal.width.max(1) as usize,
        _ => 1,
    }
}

/// One port of a compiled module as the engine's boundary lays it out on an
/// instance card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundaryPortLayout {
    /// The port's name as its module declares it: `mode`, not `mode[1]`.
    pub name: String,
    pub carrier: crate::event_net::PortCarrier,
    /// The consecutive card nodes it takes.
    pub conductors: usize,
    /// A logic vector's declared range: its conductors are its bits from the
    /// left bound to the right, whatever their values. `None` for a scalar.
    pub range: Option<rspice_veriloga::canonical_ir::VectorBounds>,
}

/// Every port of `artifact` in card order, as an X-card naming it binds it.
///
/// This is the boundary's own reading, the one elaboration lays out nodes
/// by: a port is a logic or real endpoint exactly when the discrete plan names
/// it, whatever discipline its declaration spells, and a logic vector takes
/// one node per bit, most significant first.
pub fn boundary_port_layout(
    artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
) -> Vec<BoundaryPortLayout> {
    artifact
        .hir
        .ports
        .iter()
        .map(|port| {
            let signal = port_signal(artifact, &port.name);
            let carrier = port_carrier(signal);
            BoundaryPortLayout {
                name: port.name.to_string(),
                carrier,
                conductors: port_conductors(signal),
                range: signal
                    .and_then(|signal| signal.bounds)
                    .filter(|_| carrier == crate::event_net::PortCarrier::Logic)
                    .map(|(msb, lsb)| rspice_veriloga::canonical_ir::VectorBounds { msb, lsb }),
            }
        })
        .collect()
}

/// Split the module's ports into the analog terminals the continuous half
/// stamps and the boundary nets the bridges carry.
///
/// # Why a port is not a node any more
///
/// The X-card's node list is read with a cursor rather than by port index,
/// because a discrete port of width N occupies N consecutive entries in it.
/// The two orders that makes this work are both fixed elsewhere and are not
/// choices taken here:
///
/// * *Ports against nodes.* `rspice-veriloga` pins `CompiledModel.num_terminals`
///   and `terminal_names` to `hir.ports` name for name (`canonical_compat.rs`),
///   and `VerilogADevice` binds terminal *i* to the *i*th node it is handed, so
///   HIR port order **is** X-card node order. The cursor generalizes that to
///   "the *i*th port's nets, in order".
/// * *Bits against nodes.* A vector port's nets are the deck's, declared MSB
///   first — the order `rspice-ui`'s netlister emits a vector pin's formals in,
///   and the order `DigitalBusDeclaration` lists members in. Which bit of the
///   value each one is comes from `VectorBounds::position_of`, the discrete
///   half's own rule for what a declared index names, so a `[7:4]` port's first
///   net is its bit 7 and is stored at position 3.
///
/// The continuous half still binds one node per port, because its terminal
/// count is one per port: a vector discrete port hands it the net its declared
/// MSB landed on. That is exactly what a scalar port handed it, generalized —
/// the analog equations cannot contribute to a discrete port anyway, since the
/// discrete plan is what makes it a boundary.
fn classify_boundary_ports(
    artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
    element: &crate::netlist::Element,
    subckt_name: &str,
    terminal_nodes: &[usize],
) -> Result<BoundaryLayout, SimulationError> {
    let mut layout = BoundaryLayout {
        analog_terminals: Vec::with_capacity(artifact.hir.ports.len()),
        ports: Vec::new(),
        buses: Vec::new(),
    };
    let mut cursor = 0usize;
    for port in &artifact.hir.ports {
        let signal = port_signal(artifact, &port.name);
        let width = port_conductors(signal);
        let first = cursor;
        cursor += width;
        layout.analog_terminals.push(terminal_nodes[first]);
        let Some(signal) = signal else {
            continue;
        };
        if port.coerced_from_input {
            return Err(refuse(
                &element.name,
                subckt_name,
                ElaborationErrorKind::CompileRefusal,
                format!(
                    "`input` port '{}' is driven inside module '{}', which IEEE 1364-2005 section \
                     12.3.8 coerces to inout; a coerced port on a circuit node needs a \
                     bidirectional converter, so declare the port `inout`",
                    port.name, artifact.hir.module_name
                ),
            ));
        }
        let direction = match port.direction {
            rspice_veriloga::ast::PortDirection::Input => BoundaryDirection::AnalogToDiscrete,
            rspice_veriloga::ast::PortDirection::Output => BoundaryDirection::DiscreteToAnalog,
            rspice_veriloga::ast::PortDirection::Inout => BoundaryDirection::Bidirectional,
        };
        // An `inout` port is a net here: the compiler refused a variable one
        // (IEEE 1364-2005 section 12.3.3).
        let bits = (if signal.kind.is_real() {
            Some(vec![0])
        } else {
            boundary_bit_order(signal)
        })
        .ok_or_else(|| {
            refuse(
                &element.name,
                subckt_name,
                ElaborationErrorKind::Internal,
                format!(
                    "declares discrete port '{}' as `[{}:{}]`, a range naming {} bit(s), and \
                     carries a value {} bit(s) wide; the plan the boundary was handed contradicts \
                     itself",
                    port.name,
                    signal.bounds.map_or(0, |(msb, _)| msb),
                    signal.bounds.map_or(0, |(_, lsb)| lsb),
                    signal.declared_range().width(),
                    signal.width,
                ),
            )
        })?;
        for (offset, bit) in bits.iter().copied().enumerate() {
            let deck_index = first + offset;
            let node = terminal_nodes[deck_index];
            // An input on ground reads the reference's 0 V through its
            // converter, which is a tie-low. A port the module drives would put
            // a converter's output on the node every voltage is measured from,
            // where the reference absorbs it and no solution ever shows it.
            if node == 0 && direction != BoundaryDirection::AnalogToDiscrete {
                return Err(refuse(
                    &element.name,
                    subckt_name,
                    ElaborationErrorKind::PortDiscipline,
                    format!(
                        "connects discrete port '{}', which the module drives, to ground; ground \
                         is the voltage reference rather than a net, so nothing the port drives \
                         onto it can be observed",
                        port.name
                    ),
                ));
            }
            layout.ports.push(BoundaryPort {
                signal: port.name.to_string(),
                bit,
                node,
                direction,
                real: signal.kind.is_real(),
            });
        }
        if let Some((msb, lsb)) = signal.bounds {
            layout.buses.push(BoundaryBus {
                // Spelled as the deck spells the nets beside it (`X1.B` next
                // to `S`): the parser folds deck names to upper case.
                name: format!("{}.{}", element.name, port.name).to_uppercase(),
                msb,
                lsb,
                members: terminal_nodes[first..first + bits.len()].to_vec(),
            });
        }
    }
    Ok(layout)
}

/// Where each of one boundary port's bits is stored, in the order the deck
/// names its nets: declared MSB first.
///
/// The deck's first net for a vector port is the port's most significant bit,
/// which is the *left* declared bound whatever its value (IEEE 1364-2005
/// section 3.3.1). Which bit of the stored value that is comes from
/// `VectorBounds::position_of`, the discrete half's own rule, so the boundary
/// and the kernel cannot disagree about which conductor is which bit: `[1:0]`
/// yields positions 1, 0 and so does `[0:1]`, because the leading declared
/// index is the most significant bit in both.
///
/// Where the range starts does not enter into it. `[7:4]` is a four-bit port
/// whose deck nets are its bits 7, 6, 5 and 4, stored at positions 3, 2, 1 and
/// 0 — the same four conductors a `[3:0]` port has, under the names the module
/// uses for them. This function refused such a port for as long as the discrete
/// half read a declared index as a position; now that it reads one as a name,
/// there is nothing left to refuse but a plan whose width and bounds contradict
/// each other, which no front end produces.
///
/// A scalar port has no range and is bit zero, which is what it has always
/// been.
fn boundary_bit_order(signal: &rspice_veriloga::canonical_ir::DigitalSignal) -> Option<Vec<u32>> {
    if signal.bounds.is_none() {
        return Some(vec![0]);
    }
    let range = signal.declared_range();
    if range.width() != signal.width {
        return None;
    }
    range
        .indices_msb_first()
        .map(|index| u32::try_from(range.position_of(index)).ok())
        .collect()
}
