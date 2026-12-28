use super::*;

/// Where port coercion numbers the nodes and branches an A-card's ports
/// name: the circuit being built, or a translation that only needs to know
/// which name each port connection refers to.
pub(in crate::engine::builder) trait XspicePortNumbering {
    /// The number of the node `name`, creating it if needed.
    fn port_node(&mut self, name: &str) -> usize;
    /// The ordinal of a new branch named `name`.
    fn port_branch(&mut self, name: &str) -> usize;
}

impl XspicePortNumbering for CircuitData {
    fn port_node(&mut self, name: &str) -> usize {
        self.get_or_create_node(name)
    }

    fn port_branch(&mut self, name: &str) -> usize {
        self.allocate_branch_named(name)
    }
}

pub(in crate::engine::builder) fn resolve_xspice_node<N: XspicePortNumbering>(
    circuit: &mut N,
    name: &str,
) -> usize {
    if name.eq_ignore_ascii_case("0") {
        0
    } else {
        circuit.port_node(name)
    }
}

#[cfg(test)]
pub(in crate::engine::builder) fn coerce_xspice_connection<N: XspicePortNumbering>(
    circuit: &mut N,
    port_spec: &crate::xspice::PortSpec,
    parsed_port: &crate::netlist::XspicePort,
) -> Result<crate::xspice::PortConnection, SimulationError> {
    coerce_xspice_connection_named(circuit, port_spec, parsed_port, "Axspice#port")
}

fn coerce_xspice_connection_named<N: XspicePortNumbering>(
    circuit: &mut N,
    port_spec: &crate::xspice::PortSpec,
    parsed_port: &crate::netlist::XspicePort,
    branch_name: &str,
) -> Result<crate::xspice::PortConnection, SimulationError> {
    use crate::netlist::XspicePort;
    use crate::xspice::{DigitalPortConnection, PortConnection};

    reject_unsupported_event_port_type(port_spec)?;

    if let Some(explicit_type) = explicit_xspice_port_type(parsed_port)
        && !port_spec_allows_type(port_spec, explicit_type)
    {
        return Err(SimulationError::Circuit(format!(
            "Code-model port '{}' does not allow explicit {:?} connection {:?}",
            port_spec.name, explicit_type, parsed_port
        )));
    }

    let expects_event = port_spec.default_type.is_event_driven();
    let expects_real = port_spec.default_type == crate::xspice::PortType::Real;

    let make_hybrid = |circuit: &mut N, pos: usize, neg: usize| {
        let branch_ordinal = circuit.port_branch(branch_name);
        PortConnection::Hybrid {
            pos,
            neg,
            branch_ordinal,
        }
    };

    let convert_scalar = |circuit: &mut N, node_name: &str| {
        let node = resolve_xspice_node(circuit, node_name);
        if port_spec.is_vector {
            if expects_real {
                PortConnection::RealVector(vec![node])
            } else if expects_event {
                PortConnection::DigitalVector(vec![node])
            } else {
                PortConnection::AnalogVector(vec![node])
            }
        } else if port_spec.default_type == crate::xspice::PortType::Hybrid {
            make_hybrid(circuit, node, 0)
        } else if expects_real {
            PortConnection::Real(node)
        } else if expects_event {
            PortConnection::Digital(node)
        } else {
            PortConnection::Analog(node)
        }
    };

    let convert_vector = |circuit: &mut N, node_names: &[String]| {
        let nodes: Vec<usize> = node_names
            .iter()
            .map(|name| resolve_xspice_node(circuit, name))
            .collect();

        if port_spec.is_vector {
            if expects_real {
                Ok(PortConnection::RealVector(nodes))
            } else if expects_event {
                Ok(PortConnection::DigitalVector(nodes))
            } else {
                Ok(PortConnection::AnalogVector(nodes))
            }
        } else if nodes.len() == 1 {
            if expects_real {
                Ok(PortConnection::Real(nodes[0]))
            } else if expects_event {
                Ok(PortConnection::Digital(nodes[0]))
            } else {
                Ok(PortConnection::Analog(nodes[0]))
            }
        } else {
            Err(SimulationError::Circuit(format!(
                "Code-model port '{}' expects a scalar connection but got {} nodes",
                port_spec.name,
                nodes.len()
            )))
        }
    };

    let convert_digital_inverted = |circuit: &mut N,
                                    node_name: &str|
     -> Result<crate::xspice::PortConnection, SimulationError> {
        if !expects_event {
            return Err(SimulationError::Circuit(format!(
                "Inverted digital port '{}' requires an event-driven model port",
                port_spec.name
            )));
        }

        let node = resolve_xspice_node(circuit, node_name);
        Ok(if port_spec.is_vector {
            PortConnection::DigitalVectorMapped(vec![DigitalPortConnection::new(node, true)])
        } else {
            PortConnection::DigitalInverted(node)
        })
    };

    let convert_mixed_digital_vector =
        |circuit: &mut N,
         node_refs: &[crate::netlist::XspiceDigitalNode]|
         -> Result<crate::xspice::PortConnection, SimulationError> {
            if !expects_event {
                return Err(SimulationError::Circuit(format!(
                    "Inverted digital vector port '{}' requires an event-driven model port",
                    port_spec.name
                )));
            }

            let nodes: Vec<DigitalPortConnection> = node_refs
                .iter()
                .map(|node_ref| {
                    DigitalPortConnection::new(
                        resolve_xspice_node(circuit, &node_ref.name),
                        node_ref.inverted,
                    )
                })
                .collect();

            if port_spec.is_vector {
                Ok(PortConnection::DigitalVectorMapped(nodes))
            } else if nodes.len() == 1 {
                let node = nodes[0];
                Ok(if node.inverted {
                    PortConnection::DigitalInverted(node.node)
                } else {
                    PortConnection::Digital(node.node)
                })
            } else {
                Err(SimulationError::Circuit(format!(
                    "Code-model port '{}' expects a scalar connection but got {} nodes",
                    port_spec.name,
                    nodes.len()
                )))
            }
        };

    match parsed_port {
        XspicePort::ExplicitVoltage(name)
            if port_spec.direction == crate::xspice::PortDirection::Out =>
        {
            Ok(PortConnection::VoltageOutput {
                pos: resolve_xspice_node(circuit, name),
                neg: 0,
            })
        }
        XspicePort::DifferentialVoltage { pos, neg }
            if port_spec.direction == crate::xspice::PortDirection::Out =>
        {
            Ok(PortConnection::VoltageOutput {
                pos: resolve_xspice_node(circuit, pos),
                neg: resolve_xspice_node(circuit, neg),
            })
        }
        XspicePort::Digital(name) if expects_real => Err(SimulationError::Circuit(format!(
            "Real port '{}' must use a bare real node name, got bracketed digital node '{}'",
            port_spec.name, name
        ))),
        XspicePort::DigitalInverted(name) => convert_digital_inverted(circuit, name),
        XspicePort::Analog(name)
        | XspicePort::ExplicitVoltage(name)
        | XspicePort::Digital(name)
        | XspicePort::ExplicitDigital(name)
        | XspicePort::Conductance(name) => Ok(convert_scalar(circuit, name)),
        XspicePort::Current(name) => {
            if port_spec.direction == crate::xspice::PortDirection::Out {
                Ok(PortConnection::CurrentOutput {
                    pos: resolve_xspice_node(circuit, name),
                    neg: 0,
                })
            } else {
                let pos = resolve_xspice_node(circuit, name);
                let branch_ordinal = circuit.port_branch(branch_name);
                Ok(PortConnection::CurrentProbe {
                    pos,
                    neg: 0,
                    branch_ordinal,
                })
            }
        }
        XspicePort::VoltageName(source_name) => Ok(PortConnection::NamedBranchCurrent {
            source_name: source_name.clone(),
            branch_ordinal: None,
        }),
        XspicePort::AnalogVector(names) | XspicePort::DigitalVector(names) => {
            convert_vector(circuit, names)
        }
        XspicePort::DigitalVectorMixed(nodes) => convert_mixed_digital_vector(circuit, nodes),
        XspicePort::DifferentialVoltage { pos, neg }
        | XspicePort::DifferentialConductance { pos, neg } => {
            let pos_node = resolve_xspice_node(circuit, pos);
            let neg_node = resolve_xspice_node(circuit, neg);
            Ok(PortConnection::Differential(pos_node, neg_node))
        }
        XspicePort::Hybrid(name) => {
            let node = resolve_xspice_node(circuit, name);
            Ok(make_hybrid(circuit, node, 0))
        }
        XspicePort::DifferentialHybrid { pos, neg } => {
            let pos_node = resolve_xspice_node(circuit, pos);
            let neg_node = resolve_xspice_node(circuit, neg);
            Ok(make_hybrid(circuit, pos_node, neg_node))
        }
        XspicePort::DifferentialCurrent { pos, neg } => {
            let pos_node = resolve_xspice_node(circuit, pos);
            let neg_node = resolve_xspice_node(circuit, neg);
            if port_spec.direction == crate::xspice::PortDirection::Out {
                Ok(PortConnection::CurrentOutput {
                    pos: pos_node,
                    neg: neg_node,
                })
            } else {
                let branch_ordinal = circuit.port_branch(branch_name);
                Ok(PortConnection::CurrentProbe {
                    pos: pos_node,
                    neg: neg_node,
                    branch_ordinal,
                })
            }
        }
        XspicePort::Null => Ok(PortConnection::Null),
    }
}

pub(in crate::engine::builder) fn coerce_xspice_connections<N: XspicePortNumbering>(
    circuit: &mut N,
    port_specs: &[crate::xspice::PortSpec],
    parsed_ports: &[crate::netlist::XspicePort],
    element_name: &str,
    model_name: &str,
) -> Result<Vec<crate::xspice::PortConnection>, SimulationError> {
    let mut connections = Vec::with_capacity(port_specs.len());
    let mut cursor = 0usize;

    for (spec_idx, port_spec) in port_specs.iter().enumerate() {
        if cursor >= parsed_ports.len() {
            if port_spec.null_allowed {
                connections.push(crate::xspice::PortConnection::Null);
                continue;
            }
            return Err(SimulationError::Circuit(format!(
                "Code-model element '{}' provides too few connections ({}) for model '{}' ports ({})",
                element_name,
                parsed_ports.len(),
                model_name,
                port_specs.len()
            )));
        }

        if port_spec.null_allowed
            && matches!(parsed_ports[cursor], crate::netlist::XspicePort::Null)
        {
            connections.push(crate::xspice::PortConnection::Null);
            cursor += 1;
            continue;
        }

        if port_spec.null_allowed
            && xspice_connection_shapes_feasible(
                &port_specs[spec_idx + 1..],
                &parsed_ports[cursor..],
            )
            && !xspice_current_assignment_feasible(
                port_spec,
                &port_specs[spec_idx + 1..],
                &parsed_ports[cursor..],
            )
        {
            connections.push(crate::xspice::PortConnection::Null);
            continue;
        }

        if port_spec.is_vector && !parsed_ports[cursor].is_vector_connection() {
            let Some(take) = choose_unpacked_vector_take(
                port_spec,
                &port_specs[spec_idx + 1..],
                &parsed_ports[cursor..],
            ) else {
                return Err(SimulationError::Circuit(format!(
                    "Code-model element '{}' vector port '{}' cannot be assigned connections compatible with model '{}'",
                    element_name, port_spec.name, model_name
                )));
            };
            if take == 0 {
                return Err(SimulationError::Circuit(format!(
                    "Code-model element '{}' vector port '{}' has no connections",
                    element_name, port_spec.name
                )));
            }
            connections.push(coerce_xspice_vector_connection(
                circuit,
                port_spec,
                &parsed_ports[cursor..cursor + take],
                element_name,
            )?);
            cursor += take;
        } else {
            let remaining_specs = port_specs.len() - spec_idx - 1;
            let remaining_ports = parsed_ports.len() - cursor;
            if remaining_ports > remaining_specs + 1
                && let Some(packed) =
                    try_pack_default_differential_port(port_spec, &parsed_ports[cursor..])
            {
                let branch_name = format!("{element_name}#{}#sense", port_spec.name);
                connections.push(coerce_xspice_connection_named(
                    circuit,
                    port_spec,
                    &packed,
                    &branch_name,
                )?);
                cursor += 2;
            } else {
                let branch_name = format!("{element_name}#{}#sense", port_spec.name);
                connections.push(coerce_xspice_connection_named(
                    circuit,
                    port_spec,
                    &parsed_ports[cursor],
                    &branch_name,
                )?);
                cursor += 1;
            }
        }
    }

    if cursor != parsed_ports.len() {
        return Err(SimulationError::Circuit(format!(
            "Code-model element '{}' provides more connections ({}) than model '{}' ports ({})",
            element_name,
            parsed_ports.len(),
            model_name,
            port_specs.len()
        )));
    }

    Ok(connections)
}

fn choose_unpacked_vector_take(
    port_spec: &crate::xspice::PortSpec,
    remaining_specs: &[crate::xspice::PortSpec],
    parsed_ports: &[crate::netlist::XspicePort],
) -> Option<usize> {
    let scalar_run = parsed_ports
        .iter()
        .take_while(|port| unpacked_vector_port_can_group(port))
        .count();
    if scalar_run == 0 {
        return None;
    }

    let min_take = port_spec.vector_min_len.unwrap_or(1).max(1);
    if min_take > scalar_run {
        return None;
    }

    let max_take = port_spec
        .vector_max_len
        .unwrap_or(scalar_run)
        .min(scalar_run);
    if min_take > max_take {
        return None;
    }

    (min_take..=max_take)
        .rev()
        .find(|take| xspice_connection_shapes_feasible(remaining_specs, &parsed_ports[*take..]))
}

fn xspice_current_assignment_feasible(
    port_spec: &crate::xspice::PortSpec,
    remaining_specs: &[crate::xspice::PortSpec],
    parsed_ports: &[crate::netlist::XspicePort],
) -> bool {
    let Some(current) = parsed_ports.first() else {
        return false;
    };
    if matches!(current, crate::netlist::XspicePort::Null) {
        return port_spec.null_allowed
            && xspice_connection_shapes_feasible(remaining_specs, &parsed_ports[1..]);
    }

    if port_spec.is_vector {
        if current.is_vector_connection() {
            let len = parsed_vector_connection_len(current).unwrap_or(1);
            return vector_connection_len_allowed(port_spec, len)
                && xspice_connection_shapes_feasible(remaining_specs, &parsed_ports[1..]);
        }
        return choose_unpacked_vector_take(port_spec, remaining_specs, parsed_ports).is_some();
    }

    if try_pack_default_differential_port(port_spec, parsed_ports).is_some()
        && xspice_connection_shapes_feasible(remaining_specs, &parsed_ports[2..])
    {
        return true;
    }

    !current.is_vector_connection()
        && xspice_connection_shapes_feasible(remaining_specs, &parsed_ports[1..])
}

fn xspice_connection_shapes_feasible(
    port_specs: &[crate::xspice::PortSpec],
    parsed_ports: &[crate::netlist::XspicePort],
) -> bool {
    if port_specs.is_empty() {
        return parsed_ports.is_empty();
    }

    let port_spec = &port_specs[0];
    if parsed_ports.is_empty() {
        return port_specs.iter().all(|spec| spec.null_allowed);
    }

    if port_spec.null_allowed && matches!(parsed_ports[0], crate::netlist::XspicePort::Null) {
        return xspice_connection_shapes_feasible(&port_specs[1..], &parsed_ports[1..]);
    }

    if port_spec.is_vector {
        if parsed_ports[0].is_vector_connection() {
            let len = parsed_vector_connection_len(&parsed_ports[0]).unwrap_or(1);
            return vector_connection_len_allowed(port_spec, len)
                && xspice_connection_shapes_feasible(&port_specs[1..], &parsed_ports[1..]);
        }

        let scalar_run = parsed_ports
            .iter()
            .take_while(|port| unpacked_vector_port_can_group(port))
            .count();
        let min_take = port_spec.vector_min_len.unwrap_or(1).max(1);
        let max_take = port_spec
            .vector_max_len
            .unwrap_or(scalar_run)
            .min(scalar_run);
        if min_take > max_take {
            return false;
        }

        return (min_take..=max_take).any(|take| {
            xspice_connection_shapes_feasible(&port_specs[1..], &parsed_ports[take..])
        });
    }

    if matches!(parsed_ports[0], crate::netlist::XspicePort::Null) {
        return false;
    }

    if try_pack_default_differential_port(port_spec, parsed_ports).is_some()
        && xspice_connection_shapes_feasible(&port_specs[1..], &parsed_ports[2..])
    {
        return true;
    }

    xspice_connection_shapes_feasible(&port_specs[1..], &parsed_ports[1..])
}

fn unpacked_vector_port_can_group(port: &crate::netlist::XspicePort) -> bool {
    !port.is_vector_connection() && !matches!(port, crate::netlist::XspicePort::Null)
}

fn parsed_vector_connection_len(port: &crate::netlist::XspicePort) -> Option<usize> {
    match port {
        crate::netlist::XspicePort::AnalogVector(nodes)
        | crate::netlist::XspicePort::DigitalVector(nodes) => Some(nodes.len()),
        crate::netlist::XspicePort::DigitalVectorMixed(nodes) => Some(nodes.len()),
        _ => None,
    }
}

fn vector_connection_len_allowed(port_spec: &crate::xspice::PortSpec, len: usize) -> bool {
    if let Some(min_len) = port_spec.vector_min_len
        && len < min_len
    {
        return false;
    }
    if let Some(max_len) = port_spec.vector_max_len
        && len > max_len
    {
        return false;
    }
    true
}

pub(in crate::engine::builder) fn explicit_xspice_port_type(
    parsed_port: &crate::netlist::XspicePort,
) -> Option<crate::xspice::PortType> {
    use crate::netlist::XspicePort;
    use crate::xspice::PortType;

    match parsed_port {
        XspicePort::ExplicitVoltage(_) | XspicePort::AnalogVector(_) => Some(PortType::Voltage),
        XspicePort::Conductance(_) => Some(PortType::Conductance),
        XspicePort::ExplicitDigital(_) => Some(PortType::Digital),
        XspicePort::Current(_) => Some(PortType::Current),
        XspicePort::VoltageName(_) => Some(PortType::VoltageName),
        XspicePort::DifferentialVoltage { .. } => Some(PortType::DifferentialVoltage),
        XspicePort::DifferentialCurrent { .. } => Some(PortType::DifferentialCurrent),
        XspicePort::DifferentialConductance { .. } => Some(PortType::DifferentialConductance),
        XspicePort::Hybrid(_) => Some(PortType::Hybrid),
        XspicePort::DifferentialHybrid { .. } => Some(PortType::DifferentialHybrid),
        _ => None,
    }
}

fn reject_unsupported_event_port_type(
    port_spec: &crate::xspice::PortSpec,
) -> Result<(), SimulationError> {
    if matches!(
        port_spec.default_type,
        crate::xspice::PortType::Integer | crate::xspice::PortType::UserDefined
    ) {
        return Err(SimulationError::Circuit(format!(
            "Code-model port '{}' uses unsupported {:?} event node type; RSpice supports digital and real event nodes",
            port_spec.name, port_spec.default_type
        )));
    }
    Ok(())
}

fn port_spec_allows_type(
    port_spec: &crate::xspice::PortSpec,
    port_type: crate::xspice::PortType,
) -> bool {
    port_spec.allowed_types.is_empty() && port_spec.default_type == port_type
        || port_spec.allowed_types.contains(&port_type)
}

fn pack_scalar_vector_port(
    port_spec: &crate::xspice::PortSpec,
    parsed_ports: &[crate::netlist::XspicePort],
) -> Result<crate::netlist::XspicePort, SimulationError> {
    use crate::netlist::XspicePort;

    let expects_event = port_spec.default_type.is_event_driven();
    let mut nodes = Vec::with_capacity(parsed_ports.len());
    for port in parsed_ports {
        if let Some(explicit_type) = explicit_xspice_port_type(port)
            && !port_spec_allows_type(port_spec, explicit_type)
        {
            return Err(SimulationError::Circuit(format!(
                "Code-model port '{}' does not allow explicit {:?} connection {:?}",
                port_spec.name, explicit_type, port
            )));
        }

        match port {
            XspicePort::Analog(name)
            | XspicePort::ExplicitVoltage(name)
            | XspicePort::Digital(name)
            | XspicePort::ExplicitDigital(name)
            | XspicePort::Conductance(name)
            | XspicePort::Hybrid(name) => {
                nodes.push(crate::netlist::XspiceDigitalNode::new(name.clone(), false))
            }
            XspicePort::DigitalInverted(name) => {
                nodes.push(crate::netlist::XspiceDigitalNode::new(name.clone(), true))
            }
            // A real vector packs as the bracket form, which carries no type:
            // an `AnalogVector` would read as an explicit voltage connection
            // and be refused on the real port it was packed for.
            XspicePort::AnalogVector(names) | XspicePort::DigitalVector(names)
                if parsed_ports.len() == 1 =>
            {
                return Ok(if expects_event {
                    XspicePort::DigitalVector(names.clone())
                } else {
                    XspicePort::AnalogVector(names.clone())
                });
            }
            XspicePort::DigitalVectorMixed(nodes) if parsed_ports.len() == 1 => {
                return Ok(XspicePort::DigitalVectorMixed(nodes.clone()));
            }
            other => {
                return Err(SimulationError::Circuit(format!(
                    "Vector port '{}' cannot group connection {:?}",
                    port_spec.name, other
                )));
            }
        }
    }

    Ok(if expects_event {
        if nodes.iter().any(|node| node.inverted) {
            XspicePort::DigitalVectorMixed(nodes)
        } else {
            XspicePort::DigitalVector(nodes.into_iter().map(|node| node.name).collect())
        }
    } else {
        XspicePort::AnalogVector(nodes.into_iter().map(|node| node.name).collect())
    })
}

fn coerce_xspice_vector_connection<N: XspicePortNumbering>(
    circuit: &mut N,
    port_spec: &crate::xspice::PortSpec,
    parsed_ports: &[crate::netlist::XspicePort],
    element_name: &str,
) -> Result<crate::xspice::PortConnection, SimulationError> {
    use crate::netlist::XspicePort;
    use crate::xspice::{AnalogInputConnection, PortConnection, PortDirection};

    let expects_event = port_spec.default_type.is_event_driven();
    if expects_event {
        let packed = pack_scalar_vector_port(port_spec, parsed_ports)?;
        return coerce_xspice_connection_named(
            circuit,
            port_spec,
            &packed,
            &format!("{element_name}#{}#sense", port_spec.name),
        );
    }

    if parsed_ports.len() == 1
        && let XspicePort::AnalogVector(names) = &parsed_ports[0]
    {
        return Ok(PortConnection::AnalogVector(
            names
                .iter()
                .map(|name| resolve_xspice_node(circuit, name))
                .collect(),
        ));
    }

    let mut simple_nodes = Vec::with_capacity(parsed_ports.len());
    let mut typed_elements = Vec::with_capacity(parsed_ports.len());
    let mut all_simple_nodes = true;

    for (index, port) in parsed_ports.iter().enumerate() {
        if let Some(explicit_type) = explicit_xspice_port_type(port)
            && !port_spec_allows_type(port_spec, explicit_type)
        {
            return Err(SimulationError::Circuit(format!(
                "Code-model port '{}' does not allow explicit {:?} connection {:?}",
                port_spec.name, explicit_type, port
            )));
        }

        let element = match port {
            XspicePort::ExplicitVoltage(name) if port_spec.direction == PortDirection::Out => {
                all_simple_nodes = false;
                AnalogInputConnection::VoltageOutput {
                    pos: resolve_xspice_node(circuit, name),
                    neg: 0,
                }
            }
            XspicePort::DifferentialVoltage { pos, neg }
                if port_spec.direction == PortDirection::Out =>
            {
                all_simple_nodes = false;
                AnalogInputConnection::VoltageOutput {
                    pos: resolve_xspice_node(circuit, pos),
                    neg: resolve_xspice_node(circuit, neg),
                }
            }
            XspicePort::DigitalInverted(_) | XspicePort::DigitalVectorMixed(_) => {
                return Err(SimulationError::Circuit(format!(
                    "Analog vector port '{}' cannot group inverted digital connection {:?}",
                    port_spec.name, port
                )));
            }
            XspicePort::Analog(name)
            | XspicePort::ExplicitVoltage(name)
            | XspicePort::Digital(name)
            | XspicePort::ExplicitDigital(name)
            | XspicePort::Conductance(name) => {
                let node = resolve_xspice_node(circuit, name);
                simple_nodes.push(node);
                AnalogInputConnection::Node(node)
            }
            XspicePort::Current(name) => {
                all_simple_nodes = false;
                if port_spec.direction == PortDirection::Out {
                    AnalogInputConnection::CurrentOutput {
                        pos: resolve_xspice_node(circuit, name),
                        neg: 0,
                    }
                } else {
                    let pos = resolve_xspice_node(circuit, name);
                    let branch_ordinal = circuit
                        .port_branch(&format!("{element_name}#{}[{index}]#sense", port_spec.name));
                    AnalogInputConnection::CurrentProbe {
                        pos,
                        neg: 0,
                        branch_ordinal,
                    }
                }
            }
            XspicePort::DifferentialVoltage { pos, neg }
            | XspicePort::DifferentialConductance { pos, neg } => {
                all_simple_nodes = false;
                AnalogInputConnection::Differential(
                    resolve_xspice_node(circuit, pos),
                    resolve_xspice_node(circuit, neg),
                )
            }
            XspicePort::Hybrid(name) => {
                all_simple_nodes = false;
                let node = resolve_xspice_node(circuit, name);
                let branch_ordinal = circuit.port_branch(&format!(
                    "{element_name}#{}[{index}]#hybrid",
                    port_spec.name
                ));
                AnalogInputConnection::Hybrid {
                    pos: node,
                    neg: 0,
                    branch_ordinal,
                }
            }
            XspicePort::DifferentialHybrid { pos, neg } => {
                all_simple_nodes = false;
                let pos_node = resolve_xspice_node(circuit, pos);
                let neg_node = resolve_xspice_node(circuit, neg);
                let branch_ordinal = circuit.port_branch(&format!(
                    "{element_name}#{}[{index}]#hybrid",
                    port_spec.name
                ));
                AnalogInputConnection::Hybrid {
                    pos: pos_node,
                    neg: neg_node,
                    branch_ordinal,
                }
            }
            XspicePort::DifferentialCurrent { pos, neg } => {
                all_simple_nodes = false;
                let pos_node = resolve_xspice_node(circuit, pos);
                let neg_node = resolve_xspice_node(circuit, neg);
                if port_spec.direction == PortDirection::Out {
                    AnalogInputConnection::CurrentOutput {
                        pos: pos_node,
                        neg: neg_node,
                    }
                } else {
                    let branch_ordinal = circuit
                        .port_branch(&format!("{element_name}#{}[{index}]#sense", port_spec.name));
                    AnalogInputConnection::CurrentProbe {
                        pos: pos_node,
                        neg: neg_node,
                        branch_ordinal,
                    }
                }
            }
            XspicePort::VoltageName(source_name) => {
                all_simple_nodes = false;
                AnalogInputConnection::NamedBranchCurrent {
                    source_name: source_name.clone(),
                    branch_ordinal: None,
                }
            }
            XspicePort::AnalogVector(names) | XspicePort::DigitalVector(names)
                if parsed_ports.len() == 1 =>
            {
                return Ok(PortConnection::AnalogVector(
                    names
                        .iter()
                        .map(|name| resolve_xspice_node(circuit, name))
                        .collect(),
                ));
            }
            XspicePort::DigitalVector(_) => {
                return Err(SimulationError::Circuit(format!(
                    "Analog vector port '{}' cannot group digital connection {:?}",
                    port_spec.name, port
                )));
            }
            XspicePort::AnalogVector(_) => {
                return Err(SimulationError::Circuit(format!(
                    "Analog vector port '{}' cannot mix nested vector connection {:?}",
                    port_spec.name, port
                )));
            }
            XspicePort::Null => {
                return Err(SimulationError::Circuit(format!(
                    "Analog vector port '{}' cannot group null connection",
                    port_spec.name
                )));
            }
        };
        typed_elements.push(element);
    }

    if all_simple_nodes {
        Ok(PortConnection::AnalogVector(simple_nodes))
    } else {
        Ok(PortConnection::TypedAnalogVector(typed_elements))
    }
}

fn try_pack_default_differential_port(
    port_spec: &crate::xspice::PortSpec,
    parsed_ports: &[crate::netlist::XspicePort],
) -> Option<crate::netlist::XspicePort> {
    use crate::netlist::XspicePort;
    use crate::xspice::PortType;

    if port_spec.is_vector || parsed_ports.len() < 2 {
        return None;
    }

    let (pos, neg) = match (&parsed_ports[0], &parsed_ports[1]) {
        (XspicePort::Analog(pos), XspicePort::Analog(neg)) => (pos.clone(), neg.clone()),
        _ => return None,
    };

    match port_spec.default_type {
        PortType::DifferentialVoltage => Some(XspicePort::DifferentialVoltage { pos, neg }),
        PortType::DifferentialConductance => Some(XspicePort::DifferentialConductance { pos, neg }),
        PortType::DifferentialHybrid => Some(XspicePort::DifferentialHybrid { pos, neg }),
        _ => None,
    }
}

trait XspicePortExt {
    fn is_vector_connection(&self) -> bool;
}

impl XspicePortExt for crate::netlist::XspicePort {
    fn is_vector_connection(&self) -> bool {
        matches!(
            self,
            crate::netlist::XspicePort::AnalogVector(_)
                | crate::netlist::XspicePort::DigitalVector(_)
                | crate::netlist::XspicePort::DigitalVectorMixed(_)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netlist::{XspiceDigitalNode, XspicePort};
    use crate::xspice::{AnalogInputConnection, PortConnection, PortDirection, PortSpec, PortType};

    fn gd_port(name: &str) -> PortSpec {
        PortSpec {
            name: name.to_string(),
            direction: PortDirection::InOut,
            default_type: PortType::DifferentialConductance,
            allowed_types: vec![PortType::Conductance, PortType::DifferentialConductance],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: String::new(),
        }
    }

    #[test]
    fn default_differential_conductance_ports_group_bare_node_pairs() {
        let mut circuit = CircuitData::new();
        let ports = vec![gd_port("cntl_in"), gd_port("out")];
        let parsed_ports = vec![
            XspicePort::Analog("CTRL".to_string()),
            XspicePort::Analog("0".to_string()),
            XspicePort::Analog("OUT".to_string()),
            XspicePort::Analog("0".to_string()),
        ];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "pswitch")
                .expect("bare node pairs should group into default gd ports");

        assert_eq!(connections.len(), 2);
        assert!(matches!(
            connections[0],
            PortConnection::Differential(ctrl, 0) if ctrl > 0
        ));
        assert!(matches!(
            connections[1],
            PortConnection::Differential(out, 0) if out > 0
        ));
    }

    #[test]
    fn explicit_conductance_connection_must_be_allowed_by_port_spec() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("in", PortType::Voltage);
        let parsed = XspicePort::DifferentialConductance {
            pos: "IN".to_string(),
            neg: "0".to_string(),
        };

        let err = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect_err("explicit gd must not satisfy a voltage-only port");

        assert!(
            err.to_string().contains("does not allow explicit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn explicit_digital_connection_must_be_allowed_by_port_spec() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("in", PortType::Voltage);
        let parsed = XspicePort::ExplicitDigital("IN".to_string());

        let err = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect_err("explicit %d must not satisfy a voltage-only port");

        assert!(
            err.to_string().contains("does not allow explicit Digital"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn explicit_scalar_current_does_not_satisfy_differential_current_port() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("in", PortType::DifferentialCurrent);
        let parsed = XspicePort::Current("vmon".to_string());

        let err = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect_err("explicit scalar current must not satisfy an id-only port");

        assert!(
            err.to_string().contains("does not allow explicit"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn explicit_scalar_current_input_allocates_single_ended_probe() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("in", PortType::Current);
        let parsed = XspicePort::Current("sense".to_string());

        let connection = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect("scalar %i input should allocate a current probe");

        assert!(matches!(
            connection,
            PortConnection::CurrentProbe {
                pos,
                neg: 0,
                branch_ordinal
            } if pos > 0 && branch_ordinal > 0
        ));
    }

    #[test]
    fn explicit_differential_current_satisfies_differential_current_port() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("in", PortType::DifferentialCurrent);
        let parsed = XspicePort::DifferentialCurrent {
            pos: "sense".to_string(),
            neg: "0".to_string(),
        };

        let connection = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect("explicit differential current should satisfy an id port");

        assert!(matches!(
            connection,
            PortConnection::CurrentProbe {
                pos,
                neg: 0,
                branch_ordinal
            } if pos > 0 && branch_ordinal > 0
        ));
    }

    #[test]
    fn nullable_vector_port_accepts_null_connection() {
        let mut circuit = CircuitData::new();
        let ports = vec![PortSpec::vector_input("dir", PortType::Digital).nullable()];
        let parsed_ports = vec![XspicePort::Null];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "bidi_bridge")
                .expect("nullable vector port should accept null");

        assert_eq!(connections.len(), 1);
        assert!(matches!(connections[0], PortConnection::Null));
    }

    #[test]
    fn trailing_nullable_vector_ports_may_be_omitted() {
        let ports = vec![
            PortSpec::vector_input("d_in", PortType::Digital)
                .with_vector_min_len(0)
                .nullable(),
            PortSpec::vector_output("d_out", PortType::Digital)
                .with_vector_min_len(0)
                .nullable(),
            PortSpec::vector_input("d_inout", PortType::Digital)
                .with_vector_min_len(0)
                .nullable(),
        ];

        let mut vector_circuit = CircuitData::new();
        let vector_connections = coerce_xspice_connections(
            &mut vector_circuit,
            &ports,
            &[
                XspicePort::DigitalVector(vec!["A".to_string(), "B".to_string()]),
                XspicePort::DigitalVector(vec!["Y".to_string(), "QB".to_string()]),
            ],
            "A1",
            "vector_probe",
        )
        .expect("omitted trailing nullable vector should default to null");

        assert_eq!(vector_connections.len(), 3);
        assert!(matches!(
            vector_connections[0],
            PortConnection::DigitalVector(_)
        ));
        assert!(matches!(
            vector_connections[1],
            PortConnection::DigitalVector(_)
        ));
        assert!(matches!(vector_connections[2], PortConnection::Null));

        let mut scalar_circuit = CircuitData::new();
        let scalar_connections = coerce_xspice_connections(
            &mut scalar_circuit,
            &ports,
            &[XspicePort::Null, XspicePort::Digital("OUT".to_string())],
            "A2",
            "vector_probe",
        )
        .expect("scalar output vector should not reserve a token for omitted nullable inout");

        assert_eq!(scalar_connections.len(), 3);
        assert!(matches!(scalar_connections[0], PortConnection::Null));
        assert!(matches!(
            scalar_connections[1],
            PortConnection::DigitalVector(_)
        ));
        assert!(matches!(scalar_connections[2], PortConnection::Null));

        let mut single_bit_circuit = CircuitData::new();
        let single_bit_connections = coerce_xspice_connections(
            &mut single_bit_circuit,
            &ports,
            &[
                XspicePort::Digital("DIN".to_string()),
                XspicePort::Digital("DOUT".to_string()),
            ],
            "A3",
            "vector_probe",
        )
        .expect("ambiguous scalar vector tokens should use the largest feasible prefix");

        assert_eq!(single_bit_connections.len(), 3);
        match &single_bit_connections[0] {
            PortConnection::DigitalVector(nodes) => assert_eq!(nodes.len(), 2),
            other => panic!("expected two digital input bits, got {other:?}"),
        }
        assert!(matches!(single_bit_connections[1], PortConnection::Null));
        assert!(matches!(single_bit_connections[2], PortConnection::Null));
    }

    #[test]
    fn middle_nullable_scalar_port_may_be_omitted_before_required_output() {
        let mut circuit = CircuitData::new();
        let ports = vec![
            PortSpec::input("in", PortType::Digital),
            PortSpec::input("enable", PortType::Digital).nullable(),
            PortSpec::output("out", PortType::Real),
        ];

        let connections = coerce_xspice_connections(
            &mut circuit,
            &ports,
            &[
                XspicePort::Digital("DIN".to_string()),
                XspicePort::Analog("ROUT".to_string()),
            ],
            "A_D2R",
            "d_to_real",
        )
        .expect("omitted middle nullable scalar should not consume the required output token");

        assert_eq!(connections.len(), 3);
        assert!(matches!(connections[0], PortConnection::Digital(_)));
        assert!(matches!(connections[1], PortConnection::Null));
        assert!(matches!(connections[2], PortConnection::Real(_)));
    }

    #[test]
    fn unsupported_integer_event_port_is_not_coerced_to_digital() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("count", PortType::Integer);
        let parsed = XspicePort::Digital("COUNT".to_string());

        let err = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect_err("integer event nodes must fail closed");
        let message = format!("{err}");
        assert!(
            message.contains("unsupported Integer") && message.contains("digital and real"),
            "diagnostic should identify unsupported integer event nodes: {message}"
        );
    }

    #[test]
    fn unsupported_user_defined_event_port_is_rejected_explicitly() {
        let mut circuit = CircuitData::new();
        let port = PortSpec::input("udn", PortType::UserDefined);
        let parsed = XspicePort::Digital("UDN".to_string());

        let err = coerce_xspice_connection(&mut circuit, &port, &parsed)
            .expect_err("user-defined event nodes must fail closed");
        let message = format!("{err}");
        assert!(
            message.contains("unsupported UserDefined") && message.contains("digital and real"),
            "diagnostic should identify unsupported user-defined event nodes: {message}"
        );
    }

    #[test]
    fn required_vector_port_takes_largest_prefix_before_nullable_tail() {
        let mut circuit = CircuitData::new();
        let ports = vec![
            PortSpec::vector_input("in", PortType::Digital).with_vector_min_len(2),
            PortSpec::output("out", PortType::Digital).nullable(),
            PortSpec::output("nout", PortType::Digital).nullable(),
        ];
        let parsed_ports = vec![
            XspicePort::Digital("A".to_string()),
            XspicePort::Digital("B".to_string()),
            XspicePort::Digital("Y".to_string()),
        ];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "d_and")
                .expect("vector input should consume the largest prefix before optional outputs");

        assert_eq!(connections.len(), 3);
        match &connections[0] {
            PortConnection::DigitalVector(nodes) => assert_eq!(nodes.len(), 3),
            other => panic!("expected three digital input bits, got {other:?}"),
        }
        assert!(matches!(connections[1], PortConnection::Null));
        assert!(matches!(connections[2], PortConnection::Null));
    }

    #[test]
    fn required_unpacked_vector_ports_split_by_declared_minimums() {
        let mut circuit = CircuitData::new();
        let ports = vec![
            PortSpec::vector_input("data_in", PortType::Digital).with_vector_min_len(2),
            PortSpec::vector_input("addr", PortType::Digital).with_vector_min_len(2),
        ];
        let parsed_ports = vec![
            XspicePort::Digital("D0".to_string()),
            XspicePort::Digital("D1".to_string()),
            XspicePort::Digital("A0".to_string()),
            XspicePort::Digital("A1".to_string()),
        ];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "ram")
                .expect("required vector ports should split unbracketed scalar tokens");

        assert_eq!(connections.len(), 2);
        for (index, connection) in connections.iter().enumerate() {
            match connection {
                PortConnection::DigitalVector(nodes) => assert_eq!(nodes.len(), 2),
                other => panic!("expected two-bit digital vector {index}, got {other:?}"),
            }
        }
    }

    #[test]
    fn digital_vector_port_preserves_ngspice_inverted_nodes() {
        let mut circuit = CircuitData::new();
        let ports = vec![PortSpec::vector_input("in", PortType::Digital)];
        let parsed_ports = vec![XspicePort::DigitalVectorMixed(vec![
            XspiceDigitalNode::new("A", false),
            XspiceDigitalNode::new("B", true),
            XspiceDigitalNode::new("C", false),
        ])];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "d_and")
                .expect("inverted digital vector should coerce to event connections");

        assert_eq!(connections.len(), 1);
        match &connections[0] {
            PortConnection::DigitalVectorMapped(nodes) => {
                assert_eq!(nodes.len(), 3);
                assert!(!nodes[0].inverted);
                assert!(nodes[1].inverted);
                assert!(!nodes[2].inverted);
            }
            other => panic!("expected mapped digital vector, got {other:?}"),
        }
    }

    #[test]
    fn bracketed_typed_current_entries_group_into_typed_vector_connection() {
        let mut circuit = CircuitData::new();
        let ports = vec![PortSpec::vector_input(
            "sense",
            PortType::DifferentialCurrent,
        )];
        let parsed_ports = vec![
            XspicePort::DifferentialCurrent {
                pos: "VDD".to_string(),
                neg: "VBIASP".to_string(),
            },
            XspicePort::DifferentialCurrent {
                pos: "VDD".to_string(),
                neg: "VOP".to_string(),
            },
        ];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "seemod2")
                .expect("typed current entries should group into one vector port");

        assert_eq!(connections.len(), 1);
        match &connections[0] {
            PortConnection::TypedAnalogVector(elements) => {
                assert_eq!(elements.len(), 2);
                assert!(matches!(
                    &elements[0],
                    AnalogInputConnection::CurrentProbe {
                        pos,
                        neg,
                        branch_ordinal
                    } if *pos > 0 && *neg > 0 && *branch_ordinal > 0
                ));
                assert!(matches!(
                    &elements[1],
                    AnalogInputConnection::CurrentProbe {
                        pos,
                        neg,
                        branch_ordinal
                    } if *pos > 0 && *neg > 0 && *branch_ordinal > 0
                ));
            }
            other => panic!("expected typed analog vector, got {other:?}"),
        }
    }

    #[test]
    fn analog_vector_port_accepts_bracketed_single_node_when_model_expects_analog() {
        let mut circuit = CircuitData::new();
        let ports = vec![PortSpec::vector_output("out", PortType::Voltage)];
        let parsed_ports = vec![XspicePort::Digital("OUT".to_string())];

        let connections =
            coerce_xspice_connections(&mut circuit, &ports, &parsed_ports, "A1", "dac_bridge")
                .expect("bracketed one-node analog vector should coerce from model port type");

        assert_eq!(connections.len(), 1);
        assert!(matches!(
            &connections[0],
            PortConnection::AnalogVector(nodes) if nodes.len() == 1 && nodes[0] > 0
        ));
    }

    #[test]
    fn real_vector_ports_connect_through_bracket_vectors() {
        use crate::xspice::{CmContext, CmResult, CodeModel, ParamSpec, XspiceInstance};
        use std::sync::Arc;

        struct RealVectors(Vec<PortSpec>);
        impl CodeModel for RealVectors {
            fn name(&self) -> &str {
                "real_vectors"
            }
            fn ports(&self) -> &[PortSpec] {
                &self.0
            }
            fn parameters(&self) -> &[ParamSpec] {
                &[]
            }
            fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
                Ok(())
            }
            fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
                Ok(())
            }
        }

        let model = Arc::new(RealVectors(vec![
            PortSpec::vector_input("in", PortType::Real),
            PortSpec::vector_output("out", PortType::Real),
        ]));
        let netlist = Netlist::parse("Real vectors\nA1 [r] [q1 q2] real_vectors\n.end\n").unwrap();
        let crate::netlist::ElementKind::Xspice { ports: parsed, .. } = &netlist.elements[0].kind
        else {
            panic!("XSPICE element");
        };
        let mut circuit = CircuitData::new();
        let connections =
            coerce_xspice_connections(&mut circuit, model.ports(), parsed, "A1", "real_vectors")
                .expect("a bracket vector connects a real vector port");

        assert!(matches!(
            &connections[..],
            [PortConnection::RealVector(input), PortConnection::RealVector(output)]
                if input.len() == 1 && output.len() == 2
        ));
        let mut instance =
            XspiceInstance::new("A1", model.clone(), connections, &[], &[], &[], &[])
                .expect("the real vector connections construct an instance");
        instance.init().expect("the instance initializes");

        // Inversion is digital even on a single packed element. A real
        // vector must reject it just as it rejects an inverted wider bus.
        for input in ["~r", "[~r]", "[~r s]"] {
            let netlist = Netlist::parse(&format!(
                "Real vectors\nA1 {input} [q1 q2] real_vectors\n.end\n"
            ))
            .unwrap();
            let crate::netlist::ElementKind::Xspice { ports, .. } = &netlist.elements[0].kind
            else {
                panic!("XSPICE element");
            };
            let connections =
                coerce_xspice_connections(&mut circuit, model.ports(), ports, "A1", "real_vectors")
                    .unwrap();
            assert!(matches!(
                XspiceInstance::new("A1", model.clone(), connections, &[], &[], &[], &[]),
                Err(crate::xspice::CmError::InvalidPortConnection(_))
            ));
        }
    }

    #[test]
    fn mixed_output_vector_types_control_branches_dc_ac_and_projection() {
        use crate::xspice::{
            AnalysisType, CmContext, CmResult, CodeModel, ParamSpec, XspiceInstance,
        };
        use std::sync::Arc;

        struct MixedOutputs(Vec<PortSpec>);
        impl CodeModel for MixedOutputs {
            fn name(&self) -> &str {
                "mixed_outputs"
            }
            fn ports(&self) -> &[PortSpec] {
                &self.0
            }
            fn parameters(&self) -> &[ParamSpec] {
                &[]
            }
            fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
                Ok(())
            }
            fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
                let input = ctx.input("in");
                ctx.set_output_vector("out", (1..=4).map(|i| 2.0 * i as f64 * input).collect())
            }
            fn output_vector_input_partials(
                &self,
                _ctx: &CmContext,
                _port: &str,
                index: usize,
            ) -> Vec<(String, f64)> {
                vec![("in".to_string(), 2.0 * (index + 1) as f64)]
            }
        }

        for default in [PortType::Current, PortType::Voltage] {
            let engine = Engine::default();
            let mut circuit = engine.build_circuit(&Netlist::parse(
                "Vector circuit\nVX x 0 DC 1 AC 1\nVREF ref 0 10\nRA a 0 2\nRB b 0 2\nRC c 0 2\nRD d 0 2\n.end\n"
            ).unwrap()).unwrap();
            let mut output = PortSpec::vector_output("out", default);
            output.allowed_types = vec![
                PortType::Voltage,
                PortType::DifferentialVoltage,
                PortType::Current,
                PortType::DifferentialCurrent,
            ];
            let model = Arc::new(MixedOutputs(vec![
                PortSpec::input("in", PortType::Voltage),
                output,
            ]));
            let port_netlist = Netlist::parse(
                "Mixed outputs\nA1 x %v(a) %vd[ref b] %id[c ref] d mixed_outputs\n.end\n",
            )
            .unwrap();
            let crate::netlist::ElementKind::Xspice { ports: parsed, .. } =
                &port_netlist.elements[0].kind
            else {
                panic!("XSPICE element");
            };
            let connections = coerce_xspice_connections(
                &mut circuit,
                model.ports(),
                parsed,
                "A1",
                "mixed_outputs",
            )
            .unwrap();
            let mut instance =
                XspiceInstance::new("A1", model, connections, &[], &[], &[], &[]).unwrap();
            assert!(
                instance.set_output_branch(1, 1).is_err(),
                "vector requires element branches"
            );
            assert!(
                instance.set_output_vector_branch(1, 0, 0).is_err(),
                "branch ordinals are one-based"
            );
            assert!(
                instance.set_output_vector_branch(1, 2, 1).is_err(),
                "current output has no voltage branch"
            );
            assert!(
                instance.set_output_vector_branch(1, 4, 1).is_err(),
                "element must exist"
            );
            assign_xspice_output_branches(&mut circuit, &mut instance, "A1").unwrap();
            assert!(instance.branch_vector_output_ordinal(1, 0).is_some());
            assert!(instance.branch_vector_output_ordinal(1, 1).is_some());
            assert!(instance.branch_vector_output_ordinal(1, 2).is_none());
            assert_eq!(
                instance.branch_vector_output_ordinal(1, 3).is_some(),
                default == PortType::Voltage
            );
            instance.init().unwrap();
            circuit.add_xspice_instance(instance);

            let row = |name: &str| circuit.get_node_by_name(name).unwrap() - 1;
            let (x, reference, a, b, c, d) =
                (row("x"), row("ref"), row("a"), row("b"), row("c"), row("d"));
            let mut initial = vec![0.0; circuit.matrix_size()];
            initial[x] = 1.0;
            initial[reference] = 10.0;
            circuit
                .try_evaluate_xspice_with_analysis(0.0, 1e-9, &initial, AnalysisType::DcOp)
                .unwrap();
            let mut matrix = engine.build_matrix(&circuit).unwrap();
            circuit.link_indices(&matrix);
            let mut rhs = vec![0.0; circuit.matrix_size()];
            circuit.stamp_dc_direct(&mut matrix, &mut rhs);
            circuit.stamp_xspice(&mut matrix, &mut rhs).unwrap();
            let dc = matrix.solve(&rhs).unwrap();
            let default_gain = if default == PortType::Voltage {
                8.0
            } else {
                -16.0
            };
            for (row, expected) in [(a, 2.0), (b, 6.0), (c, -12.0), (d, default_gain)] {
                assert!((dc[row] - expected).abs() < 1e-10, "{default:?}: {dc:?}");
            }
            circuit
                .try_evaluate_xspice_with_analysis(0.0, 1e-9, &dc, AnalysisType::Ac)
                .unwrap();
            let mut ac_matrix =
                Engine::try_build_small_signal_ac_matrix(&circuit, &matrix, &dc, 1.0).unwrap();
            let ac = ac_matrix
                .solve(&Engine::build_ac_excitation_rhs(&circuit))
                .unwrap();
            for (row, expected) in [(a, 2.0), (b, -4.0), (c, -12.0), (d, default_gain)] {
                assert!(
                    (ac[row].re - expected).abs() < 1e-10 && ac[row].im.abs() < 1e-10,
                    "{default:?}: {ac:?}"
                );
            }

            let pairs = circuit.ideal_voltage_output_pairs();
            assert!(pairs.contains(&(reference + 1, b + 1)));
            assert!(
                !pairs.contains(&(c + 1, reference + 1)),
                "a current source is not an ideal voltage constraint"
            );
            let protected = circuit.force_accept_protected_nodes();
            assert!(protected[a] && protected[b]);
            circuit
                .try_evaluate_xspice_with_analysis(0.0, 1e-9, &dc, AnalysisType::Transient)
                .unwrap();
            let mut projected = dc.clone();
            projected[a] += 1.0;
            projected[b] += 1.0;
            projected[c] += 1.0;
            projected[d] += 1.0;
            let (_, result) = circuit.project_xspice_voltage_outputs(
                &mut projected,
                circuit.num_nodes(),
                Some(0.0),
            );
            result.unwrap();
            assert!((projected[a] - 2.0).abs() < 1e-10);
            assert!((projected[reference] - projected[b] - 4.0).abs() < 1e-10);
            assert!((projected[c] - (dc[c] + 1.0)).abs() < 1e-10);
            let expected_d = dc[d]
                + if default == PortType::Voltage {
                    0.0
                } else {
                    1.0
                };
            assert!((projected[d] - expected_d).abs() < 1e-10);
        }
    }
}
