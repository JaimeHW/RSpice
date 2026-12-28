//! XSPICE Instance
//!
//! Represents an instantiated code model in a circuit.
//! Handles port connections, parameter binding, and matrix stamping.

use super::context::{
    AnalogTransition, AnalogValue, CmContextCheckpoint, PendingDigitalEvent, PendingRealEvent,
};
use super::copy_on_write::CopyOnWrite;
use super::{
    AnalysisType, CallType, CmContext, CmError, CmResult, CodeModel, DigitalValue, EvaluationPhase,
    ParamSpec, ParamType, PortSpec, PortType, XspiceCheckpointSupport, XspiceEventScheduler,
};
use crate::{Complex64, Value};

#[doc(hidden)]
pub mod checkpoint;

/// The non-scalar instance parameters a code model can be given. Each list is
/// keyed by parameter name, and passing five of them positionally made a
/// swapped pair a runtime type error inside the model instead of a compile
/// error here.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct CodeModelVectorParams<'a> {
    pub string_params: &'a [(String, String)],
    pub string_vector_params: &'a [(String, Vec<String>)],
    pub real_vector_params: &'a [(String, Vec<Value>)],
    pub integer_vector_params: &'a [(String, Vec<i64>)],
}

/// The event-driven inputs one XSPICE instance reads for a step: the digital
/// and real port values, the times they last changed, and the total load each
/// event node presents.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct XspiceEventInputs<'a> {
    pub digital_values: &'a super::EventNodeMap<DigitalValue>,
    pub digital_event_times: &'a super::EventNodeMap<Value>,
    pub event_total_loads: &'a super::EventLoads,
    pub real_values: &'a super::EventNodeMap<Value>,
    pub real_event_times: &'a super::EventNodeMap<Value>,
}

/// The analog output transitions an active wave has published so far, keyed
/// by the output's terminal pair. Read by every later instance of the wave,
/// so on the Newton path; nothing walks it in iteration order.
#[doc(hidden)]
pub type AnalogTransitionMap = rustc_hash::FxHashMap<(usize, usize), AnalogTransition>;
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

fn canonical_param_key(name: &str) -> String {
    name.to_ascii_lowercase()
}

fn sanitize_checkpoint_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn validate_numeric_param(spec: &ParamSpec, value: Value) -> CmResult<()> {
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("value must be finite, got {value}"),
        });
    }

    let checked_value = if matches!(
        spec.param_type,
        ParamType::Integer | ParamType::IntegerVector
    ) {
        value.round()
    } else {
        value
    };

    if let Some(min) = spec.min
        && checked_value < min
        && !spec.min_is_soft
    {
        return Err(CmError::ParameterDomain {
            name: spec.name.clone(),
            message: format!("value {value} is below minimum {min}"),
        });
    }

    if let Some(max) = spec.max
        && checked_value > max
        && !spec.max_is_soft
    {
        return Err(CmError::ParameterDomain {
            name: spec.name.clone(),
            message: format!("value {value} is above maximum {max}"),
        });
    }

    Ok(())
}

fn validate_vector_param_len(spec: &ParamSpec, len: usize) -> CmResult<()> {
    if let Some(min_len) = spec.vector_min_len
        && len < min_len
    {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected at least {min_len} value(s), got {len}"),
        });
    }

    if let Some(max_len) = spec.vector_max_len
        && len > max_len
    {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected at most {max_len} value(s), got {len}"),
        });
    }

    Ok(())
}

fn validate_vector_default_len(spec: &ParamSpec, len: usize) -> CmResult<()> {
    if !spec.required {
        return Ok(());
    }
    validate_vector_param_len(spec, len)
}

fn invalid_param_channel_type(spec: &ParamSpec, actual: &str) -> CmError {
    CmError::InvalidParameter {
        name: spec.name.clone(),
        message: format!(
            "expected {:?} parameter, got {} parameter",
            spec.param_type, actual
        ),
    }
}

fn validate_complex_param(spec: &ParamSpec, value: Complex64) -> CmResult<()> {
    if value.re.is_finite() && value.im.is_finite() {
        Ok(())
    } else {
        Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!(
                "complex value must be finite, got <{} {}>",
                value.re, value.im
            ),
        })
    }
}

fn parse_complex_param(spec: &ParamSpec, value: &str) -> CmResult<Complex64> {
    let trimmed = value.trim();
    let Some(inner) = trimmed
        .strip_prefix('<')
        .and_then(|value| value.strip_suffix('>'))
    else {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected complex literal '<real imag>', got '{value}'"),
        });
    };

    let normalized = inner.replace(',', " ");
    let mut parts = normalized.split_whitespace();
    let Some(real_token) = parts.next() else {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected complex literal '<real imag>', got '{value}'"),
        });
    };
    let Some(imag_token) = parts.next() else {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected complex literal '<real imag>', got '{value}'"),
        });
    };
    if parts.next().is_some() {
        return Err(CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("expected exactly two complex components, got '{value}'"),
        });
    }

    let real = crate::netlist::lexer::parse_spice_value(real_token).map_err(|err| {
        CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("invalid complex real component '{real_token}': {err}"),
        }
    })?;
    let imag = crate::netlist::lexer::parse_spice_value(imag_token).map_err(|err| {
        CmError::InvalidParameter {
            name: spec.name.clone(),
            message: format!("invalid complex imaginary component '{imag_token}': {err}"),
        }
    })?;
    let value = Complex64::new(real, imag);
    validate_complex_param(spec, value)?;
    Ok(value)
}

fn push_non_ground_node_index(nodes: &mut Vec<usize>, node: usize) {
    if let Some(index) = node.checked_sub(1) {
        nodes.push(index);
    }
}

fn port_declares_type(port: &PortSpec, predicate: impl Fn(PortType) -> bool) -> bool {
    if port.allowed_types.is_empty() {
        predicate(port.default_type)
    } else {
        port.allowed_types.iter().copied().any(predicate)
    }
}

fn analog_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| port_type.is_analog())
        || port_declares_type(port, |port_type| port_type == PortType::VoltageName)
}

fn scalar_analog_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(
            port_type,
            PortType::Voltage
                | PortType::DifferentialVoltage
                | PortType::Conductance
                | PortType::Current
                | PortType::VoltageName
        )
    })
}

fn differential_analog_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(
            port_type,
            PortType::DifferentialVoltage | PortType::DifferentialConductance
        )
    })
}

fn current_probe_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(port_type, PortType::DifferentialCurrent)
    })
}

fn branch_current_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(port_type, PortType::Current | PortType::VoltageName)
    })
}

fn current_output_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(port_type, PortType::Current | PortType::DifferentialCurrent)
    })
}

fn voltage_output_connection_allowed(port: &PortSpec) -> bool {
    port.direction == super::PortDirection::Out
        && port_declares_type(port, |port_type| {
            matches!(port_type, PortType::Voltage | PortType::DifferentialVoltage)
        })
}

fn hybrid_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| {
        matches!(port_type, PortType::Hybrid | PortType::DifferentialHybrid)
    })
}

fn digital_event_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| port_type == PortType::Digital)
}

fn real_event_connection_allowed(port: &PortSpec) -> bool {
    port_declares_type(port, |port_type| port_type == PortType::Real)
}

fn typed_analog_vector_connection_allowed(
    port: &PortSpec,
    elements: &[AnalogInputConnection],
) -> bool {
    elements.iter().all(|element| match element {
        AnalogInputConnection::Node(_) => scalar_analog_connection_allowed(port),
        AnalogInputConnection::Differential(_, _) => differential_analog_connection_allowed(port),
        AnalogInputConnection::CurrentProbe { .. } => current_probe_connection_allowed(port),
        AnalogInputConnection::BranchCurrent { .. }
        | AnalogInputConnection::NamedBranchCurrent { .. }
        | AnalogInputConnection::NamedCurrentSource { .. } => {
            branch_current_connection_allowed(port)
        }
        AnalogInputConnection::CurrentOutput { .. } => current_output_connection_allowed(port),
        AnalogInputConnection::VoltageOutput { .. } => voltage_output_connection_allowed(port),
        AnalogInputConnection::Hybrid { .. } => hybrid_connection_allowed(port),
    })
}

fn vector_connection_len(connection: &PortConnection) -> Option<usize> {
    match connection {
        PortConnection::AnalogVector(nodes)
        | PortConnection::DigitalVector(nodes)
        | PortConnection::RealVector(nodes) => Some(nodes.len()),
        PortConnection::DigitalVectorMapped(nodes) => Some(nodes.len()),
        PortConnection::TypedAnalogVector(elements) => Some(elements.len()),
        _ => None,
    }
}

/// Whether an output of this type drives a current between its terminals.
fn is_current_output(port_type: PortType) -> bool {
    matches!(
        port_type,
        PortType::Current
            | PortType::DifferentialCurrent
            | PortType::Conductance
            | PortType::DifferentialConductance
    )
}

/// One current output of a memoryless instance at one sample: the current it
/// drives from node `pos` through the instance to node `neg` (zero is
/// ground), and that current's partials by zero-based solution column.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MemorylessCurrent {
    pub(crate) pos: usize,
    pub(crate) neg: usize,
    pub(crate) current: Value,
    pub(crate) partials: Vec<(usize, Value)>,
}

fn port_declares_event_type(port: &PortSpec) -> bool {
    if port.allowed_types.is_empty() {
        port.default_type.is_event_driven()
    } else {
        port.allowed_types
            .iter()
            .copied()
            .any(|port_type| port_type.is_event_driven())
    }
}

fn param_name_matches_port_load(param_name: &str, port_name: &str) -> bool {
    const LOAD_SUFFIX: &str = "_load";
    if param_name.len() != port_name.len() + LOAD_SUFFIX.len() {
        return false;
    }

    let Some(prefix) = param_name.get(..port_name.len()) else {
        return false;
    };
    let Some(suffix) = param_name.get(port_name.len()..) else {
        return false;
    };

    prefix.eq_ignore_ascii_case(port_name) && suffix.eq_ignore_ascii_case(LOAD_SUFFIX)
}

fn event_load_alias_for_port(port_name: &str) -> Option<&'static str> {
    if port_name.eq_ignore_ascii_case("in")
        || port_name.eq_ignore_ascii_case("d")
        || port_name.eq_ignore_ascii_case("dir")
    {
        Some("input_load")
    } else if port_name.eq_ignore_ascii_case("data") || port_name.eq_ignore_ascii_case("data_in") {
        Some("data_load")
    } else if port_name.eq_ignore_ascii_case("j") || port_name.eq_ignore_ascii_case("k") {
        Some("jk_load")
    } else if port_name.eq_ignore_ascii_case("s") || port_name.eq_ignore_ascii_case("r") {
        Some("sr_load")
    } else if port_name.eq_ignore_ascii_case("write_en") {
        Some("enable_load")
    } else if port_name.eq_ignore_ascii_case("out") {
        Some("load")
    } else {
        None
    }
}

fn for_each_event_connection_node(
    connection: &PortConnection,
    mut visit: impl FnMut(usize, usize),
) {
    match connection {
        PortConnection::Digital(node)
        | PortConnection::DigitalInverted(node)
        | PortConnection::Real(node) => visit(0, *node),
        PortConnection::DigitalVector(nodes) | PortConnection::RealVector(nodes) => {
            for (index, node) in nodes.iter().copied().enumerate() {
                visit(index, node);
            }
        }
        PortConnection::DigitalVectorMapped(nodes) => {
            for (index, node) in nodes.iter().enumerate() {
                visit(index, node.node);
            }
        }
        _ => {}
    }
}

fn set_context_event_total_load(
    context: &mut CmContext,
    port_name: &str,
    connection: &PortConnection,
    event_total_loads: &super::EventLoads,
) -> CmResult<()> {
    match connection {
        PortConnection::Digital(node)
        | PortConnection::DigitalInverted(node)
        | PortConnection::Real(node) => {
            context.set_port_total_load(port_name, event_total_loads.get(*node).unwrap_or(0.0));
        }
        PortConnection::DigitalVector(nodes) | PortConnection::RealVector(nodes) => {
            context.set_port_vector_total_loads_from_fn(port_name, nodes.len(), |index| {
                event_total_loads.get(nodes[index]).unwrap_or(0.0)
            })?;
        }
        PortConnection::DigitalVectorMapped(nodes) => {
            context.set_port_vector_total_loads_from_fn(port_name, nodes.len(), |index| {
                event_total_loads.get(nodes[index].node).unwrap_or(0.0)
            })?;
        }
        _ => {}
    }
    Ok(())
}

fn validate_branch_ordinal(
    instance_name: &str,
    port_name: &str,
    branch_ordinal: usize,
) -> CmResult<()> {
    if branch_ordinal == 0 {
        return Err(CmError::InvalidPortConnection(format!(
            "Port '{port_name}' on instance '{instance_name}' uses branch ordinal 0; branch ordinals are 1-based"
        )));
    }
    Ok(())
}

fn validate_connection_branch_ordinals(
    instance_name: &str,
    port: &PortSpec,
    connection: &PortConnection,
) -> CmResult<()> {
    match connection {
        PortConnection::CurrentProbe { branch_ordinal, .. }
        | PortConnection::Hybrid { branch_ordinal, .. }
        | PortConnection::BranchCurrent { branch_ordinal } => {
            validate_branch_ordinal(instance_name, &port.name, *branch_ordinal)?;
        }
        PortConnection::NamedBranchCurrent {
            branch_ordinal: Some(branch_ordinal),
            ..
        } => {
            validate_branch_ordinal(instance_name, &port.name, *branch_ordinal)?;
        }
        PortConnection::TypedAnalogVector(elements) => {
            for element in elements {
                if let Some(branch_ordinal) = element.branch_ordinal() {
                    validate_branch_ordinal(instance_name, &port.name, branch_ordinal)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_port_connection(
    instance_name: &str,
    port: &PortSpec,
    connection: &PortConnection,
) -> CmResult<()> {
    if connection.is_null() {
        if port.null_allowed {
            return Ok(());
        }
        return Err(CmError::InvalidPortConnection(format!(
            "Port '{}' on instance '{}' does not allow null connection",
            port.name, instance_name
        )));
    }

    let connection_is_vector = matches!(
        connection,
        PortConnection::AnalogVector(_)
            | PortConnection::TypedAnalogVector(_)
            | PortConnection::DigitalVector(_)
            | PortConnection::DigitalVectorMapped(_)
            | PortConnection::RealVector(_)
    );
    if port.is_vector != connection_is_vector {
        let expected = if port.is_vector { "vector" } else { "scalar" };
        let actual = if connection_is_vector {
            "vector"
        } else {
            "scalar"
        };
        return Err(CmError::InvalidPortConnection(format!(
            "Port '{}' on instance '{}' expects {} connection, got {} connection",
            port.name, instance_name, expected, actual
        )));
    }

    if let Some(len) = vector_connection_len(connection) {
        if let Some(min_len) = port.vector_min_len
            && len < min_len
        {
            return Err(CmError::InvalidPortConnection(format!(
                "Port '{}' on instance '{}' expects at least {min_len} connection(s), got {len}",
                port.name, instance_name
            )));
        }
        if let Some(max_len) = port.vector_max_len
            && len > max_len
        {
            return Err(CmError::InvalidPortConnection(format!(
                "Port '{}' on instance '{}' expects at most {max_len} connection(s), got {len}",
                port.name, instance_name
            )));
        }
    }

    validate_connection_branch_ordinals(instance_name, port, connection)?;

    let category_allowed = match connection {
        PortConnection::Analog(_) => scalar_analog_connection_allowed(port),
        PortConnection::Differential(_, _) => differential_analog_connection_allowed(port),
        PortConnection::CurrentProbe { .. } => current_probe_connection_allowed(port),
        PortConnection::BranchCurrent { .. }
        | PortConnection::NamedBranchCurrent { .. }
        | PortConnection::NamedCurrentSource { .. } => branch_current_connection_allowed(port),
        PortConnection::CurrentOutput { .. } => current_output_connection_allowed(port),
        PortConnection::VoltageOutput { .. } => voltage_output_connection_allowed(port),
        PortConnection::Hybrid { .. } => hybrid_connection_allowed(port),
        PortConnection::AnalogVector(_) => analog_connection_allowed(port),
        PortConnection::TypedAnalogVector(elements) => {
            typed_analog_vector_connection_allowed(port, elements)
        }
        PortConnection::Digital(_)
        | PortConnection::DigitalInverted(_)
        | PortConnection::DigitalVector(_)
        | PortConnection::DigitalVectorMapped(_) => digital_event_connection_allowed(port),
        PortConnection::Real(_) | PortConnection::RealVector(_) => {
            real_event_connection_allowed(port)
        }
        PortConnection::Null => true,
    };
    if !category_allowed {
        return Err(CmError::InvalidPortConnection(format!(
            "Port '{}' on instance '{}' with default type {:?} does not allow {:?} connection",
            port.name, instance_name, port.default_type, connection
        )));
    }

    Ok(())
}

//=============================================================================
// Port Connection
//=============================================================================

/// Element of an analog vector connection whose resolved input type must be
/// preserved for current-sense and named-branch inputs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum AnalogInputConnection {
    /// Single-ended voltage-style input.
    Node(usize),
    /// Differential voltage-style input.
    Differential(usize, usize),
    /// Current through an inserted zero-volt probe branch.
    CurrentProbe {
        pos: usize,
        neg: usize,
        branch_ordinal: usize,
    },
    /// Explicit differential current-source output element. Positive output
    /// current flows from `pos` to `neg`.
    CurrentOutput { pos: usize, neg: usize },
    /// Explicit voltage-source output imposing V(pos) - V(neg).
    VoltageOutput { pos: usize, neg: usize },
    /// Hybrid/resistance port element. The branch current is the input and the
    /// same branch imposes the model's output voltage.
    Hybrid {
        pos: usize,
        neg: usize,
        branch_ordinal: usize,
    },
    /// Current through an existing branch-bearing element.
    BranchCurrent { branch_ordinal: usize },
    /// Existing branch current to be resolved after all branch-bearing
    /// elements have been built.
    NamedBranchCurrent {
        source_name: String,
        branch_ordinal: Option<usize>,
    },
    /// Current through a named independent current source.
    NamedCurrentSource {
        source_name: String,
        source_index: usize,
    },
}

impl AnalogInputConnection {
    /// Terminals whose difference supplies a voltage control sample.
    #[doc(hidden)]
    pub fn voltage_control_nodes(&self) -> Option<(usize, usize)> {
        match self {
            Self::Node(node) => Some((*node, 0)),
            Self::Differential(pos, neg) | Self::VoltageOutput { pos, neg } => Some((*pos, *neg)),
            _ => None,
        }
    }

    /// Terminals of an analog output; branch-current inputs have no output terminals.
    #[doc(hidden)]
    pub fn output_nodes(&self) -> Option<(usize, usize)> {
        match self {
            Self::CurrentOutput { pos, neg } | Self::Hybrid { pos, neg, .. } => Some((*pos, *neg)),
            _ => self.voltage_control_nodes(),
        }
    }

    /// Resolve explicit output selections without changing the model's defaults.
    #[doc(hidden)]
    pub fn output_type(&self, default: PortType) -> PortType {
        match self {
            Self::VoltageOutput { .. } => PortType::Voltage,
            Self::CurrentOutput { .. } => PortType::Current,
            Self::Hybrid { .. } => PortType::Hybrid,
            _ => default,
        }
    }

    pub(crate) fn primary_node(&self) -> Option<usize> {
        match self {
            AnalogInputConnection::Node(node) => Some(*node),
            AnalogInputConnection::Differential(pos, _) => Some(*pos),
            AnalogInputConnection::CurrentProbe { pos, .. }
            | AnalogInputConnection::CurrentOutput { pos, .. }
            | AnalogInputConnection::VoltageOutput { pos, .. }
            | AnalogInputConnection::Hybrid { pos, .. } => Some(*pos),
            AnalogInputConnection::BranchCurrent { .. }
            | AnalogInputConnection::NamedBranchCurrent { .. }
            | AnalogInputConnection::NamedCurrentSource { .. } => None,
        }
    }

    fn value_from_solution(
        &self,
        solution: &[Value],
        num_nodes: usize,
        current_source_values: &[Value],
    ) -> Value {
        fn node_voltage(solution: &[Value], node: usize) -> Value {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(0.0)
            }
        }

        fn branch_current(solution: &[Value], num_nodes: usize, branch_ordinal: usize) -> Value {
            branch_ordinal
                .checked_sub(1)
                .and_then(|branch_index| solution.get(num_nodes + branch_index))
                .copied()
                .unwrap_or(0.0)
        }

        match self {
            AnalogInputConnection::Node(node) => node_voltage(solution, *node),
            AnalogInputConnection::Differential(pos, neg)
            | AnalogInputConnection::VoltageOutput { pos, neg } => {
                node_voltage(solution, *pos) - node_voltage(solution, *neg)
            }
            AnalogInputConnection::CurrentProbe { branch_ordinal, .. }
            | AnalogInputConnection::BranchCurrent { branch_ordinal } => {
                branch_current(solution, num_nodes, *branch_ordinal)
            }
            AnalogInputConnection::Hybrid { branch_ordinal, .. } => {
                branch_current(solution, num_nodes, *branch_ordinal)
            }
            AnalogInputConnection::CurrentOutput { .. } => 0.0,
            AnalogInputConnection::NamedBranchCurrent {
                branch_ordinal: Some(branch_ordinal),
                ..
            } => branch_current(solution, num_nodes, *branch_ordinal),
            AnalogInputConnection::NamedBranchCurrent {
                branch_ordinal: None,
                ..
            } => 0.0,
            AnalogInputConnection::NamedCurrentSource { source_index, .. } => current_source_values
                .get(*source_index)
                .copied()
                .unwrap_or(0.0),
        }
    }

    fn current_probe(&self) -> Option<(usize, usize, usize)> {
        match self {
            AnalogInputConnection::CurrentProbe {
                pos,
                neg,
                branch_ordinal,
            } => Some((*pos, *neg, *branch_ordinal)),
            _ => None,
        }
    }

    #[doc(hidden)]
    pub fn branch_ordinal(&self) -> Option<usize> {
        match self {
            AnalogInputConnection::CurrentProbe { branch_ordinal, .. }
            | AnalogInputConnection::BranchCurrent { branch_ordinal }
            | AnalogInputConnection::Hybrid { branch_ordinal, .. } => Some(*branch_ordinal),
            AnalogInputConnection::NamedBranchCurrent { branch_ordinal, .. } => *branch_ordinal,
            _ => None,
        }
    }
}

/// Resolved digital event-node reference with ngspice-compatible inversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DigitalPortConnection {
    pub node: usize,
    pub inverted: bool,
}

impl DigitalPortConnection {
    pub fn new(node: usize, inverted: bool) -> Self {
        Self { node, inverted }
    }

    fn input_value(&self, values: &super::EventNodeMap<DigitalValue>) -> DigitalValue {
        let value = values.get(&self.node).copied().unwrap_or_default();
        if self.inverted { value.invert() } else { value }
    }

    fn output_value(&self, value: DigitalValue) -> DigitalValue {
        if self.inverted { value.invert() } else { value }
    }
}

/// Which of the two event-value families a port reads from a net.
///
/// The settle loop keeps digital and real event values in separate maps and
/// drains them into separate touched-node lists, so a net number alone does
/// not identify what changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum EventInputKind {
    /// Digital state and strength.
    Digital,
    /// Real-valued event.
    Real,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum EventInputSignatureValue {
    Digital(DigitalValue),
    Real(u64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct EventInputSignatureEntry {
    event_time: Option<Value>,
    value: EventInputSignatureValue,
}

/// Connection for a single port
#[derive(Debug, Clone, serde::Serialize)]
pub enum PortConnection {
    /// Analog node connection (circuit node index, 0 = ground)
    Analog(usize),
    /// Differential analog connection (positive node, negative node)
    Differential(usize, usize),
    /// Digital node connection
    Digital(usize),
    /// Inverted digital node connection
    DigitalInverted(usize),
    /// Real-valued event node connection
    Real(usize),
    /// Vector of analog nodes
    AnalogVector(Vec<usize>),
    /// Vector of typed analog inputs.
    TypedAnalogVector(Vec<AnalogInputConnection>),
    /// Vector of digital nodes
    DigitalVector(Vec<usize>),
    /// Vector of digital nodes with per-entry inversion
    DigitalVectorMapped(Vec<DigitalPortConnection>),
    /// Vector of real-valued event nodes
    RealVector(Vec<usize>),
    /// Current through an inserted zero-volt probe branch.
    CurrentProbe {
        pos: usize,
        neg: usize,
        branch_ordinal: usize,
    },
    /// Explicit differential current-source output. Positive output current
    /// flows from `pos` to `neg`.
    CurrentOutput { pos: usize, neg: usize },
    /// Explicit voltage-source output imposing V(pos) - V(neg).
    VoltageOutput { pos: usize, neg: usize },
    /// Hybrid/resistance port. The branch current is the input and the same
    /// branch imposes the model's output voltage.
    Hybrid {
        pos: usize,
        neg: usize,
        branch_ordinal: usize,
    },
    /// Current through an existing branch-bearing element.
    BranchCurrent { branch_ordinal: usize },
    /// Existing branch current to be resolved after all branch-bearing
    /// elements have been built.
    NamedBranchCurrent {
        source_name: String,
        branch_ordinal: Option<usize>,
    },
    /// Current through a named independent current source.
    NamedCurrentSource {
        source_name: String,
        source_index: usize,
    },
    /// Null connection (unconnected)
    Null,
}

impl PortConnection {
    /// The digital nodes the port connects, in element order.
    pub(crate) fn digital_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        let (single, plain, mapped) = match self {
            Self::Digital(node) | Self::DigitalInverted(node) => (Some(*node), &[][..], &[][..]),
            Self::DigitalVector(nodes) => (None, &nodes[..], &[][..]),
            Self::DigitalVectorMapped(elements) => (None, &[][..], &elements[..]),
            // Named one by one, so that a new kind of connection is decided on.
            Self::Real(_)
            | Self::RealVector(_)
            | Self::Analog(_)
            | Self::Differential(_, _)
            | Self::AnalogVector(_)
            | Self::TypedAnalogVector(_)
            | Self::CurrentProbe { .. }
            | Self::CurrentOutput { .. }
            | Self::VoltageOutput { .. }
            | Self::Hybrid { .. }
            | Self::BranchCurrent { .. }
            | Self::NamedBranchCurrent { .. }
            | Self::NamedCurrentSource { .. }
            | Self::Null => (None, &[][..], &[][..]),
        };
        single
            .into_iter()
            .chain(plain.iter().copied())
            .chain(mapped.iter().map(|element| element.node))
    }

    /// The real-valued event nodes the port connects, in element order.
    pub(crate) fn real_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        let nodes = match self {
            Self::Real(node) => std::slice::from_ref(node),
            Self::RealVector(nodes) => &nodes[..],
            _ => &[],
        };
        nodes.iter().copied()
    }

    /// The event nodes the port connects, digital or real, in element order.
    pub(crate) fn event_nodes(&self) -> impl Iterator<Item = usize> + '_ {
        self.digital_nodes().chain(self.real_nodes())
    }

    /// Terminals of an analog output; branch-current inputs have no output terminals.
    #[doc(hidden)]
    pub fn output_nodes(&self) -> Option<(usize, usize)> {
        match self {
            Self::Analog(node) => Some((*node, 0)),
            Self::Differential(pos, neg)
            | Self::VoltageOutput { pos, neg }
            | Self::CurrentOutput { pos, neg }
            | Self::Hybrid { pos, neg, .. } => Some((*pos, *neg)),
            _ => None,
        }
    }

    /// Resolve explicit output selections without changing the model's defaults.
    #[doc(hidden)]
    pub fn output_type(&self, default: PortType) -> PortType {
        match self {
            Self::VoltageOutput { .. } => PortType::Voltage,
            Self::CurrentOutput { .. } => PortType::Current,
            Self::Hybrid { .. } => PortType::Hybrid,
            _ => default,
        }
    }

    /// Get the primary node (for single connections)
    pub fn primary_node(&self) -> Option<usize> {
        match self {
            PortConnection::Analog(n) => Some(*n),
            PortConnection::Differential(p, _) => Some(*p),
            PortConnection::Digital(n) => Some(*n),
            PortConnection::DigitalInverted(n) => Some(*n),
            PortConnection::Real(n) => Some(*n),
            PortConnection::AnalogVector(v) => v.first().copied(),
            PortConnection::TypedAnalogVector(v) => {
                v.first().and_then(AnalogInputConnection::primary_node)
            }
            PortConnection::DigitalVector(v) => v.first().copied(),
            PortConnection::DigitalVectorMapped(v) => v.first().map(|connection| connection.node),
            PortConnection::RealVector(v) => v.first().copied(),
            PortConnection::CurrentProbe { pos, .. }
            | PortConnection::CurrentOutput { pos, .. }
            | PortConnection::VoltageOutput { pos, .. }
            | PortConnection::Hybrid { pos, .. } => Some(*pos),
            PortConnection::BranchCurrent { .. }
            | PortConnection::NamedBranchCurrent { .. }
            | PortConnection::NamedCurrentSource { .. } => None,
            PortConnection::Null => None,
        }
    }

    /// Check if this is a null connection
    pub fn is_null(&self) -> bool {
        matches!(self, PortConnection::Null)
    }

    /// Whether this connection carries event values or nothing: it reaches no
    /// analog node, branch or source.
    #[doc(hidden)]
    pub fn is_event_or_null_connection(&self) -> bool {
        matches!(
            self,
            PortConnection::Digital(_)
                | PortConnection::DigitalInverted(_)
                | PortConnection::DigitalVector(_)
                | PortConnection::DigitalVectorMapped(_)
                | PortConnection::Real(_)
                | PortConnection::RealVector(_)
                | PortConnection::Null
        )
    }
}

//=============================================================================
// XSPICE Instance
//=============================================================================

/// An instantiated XSPICE code model in a circuit
#[derive(Clone)]
pub struct XspiceInstance {
    /// Instance name (e.g., "A1")
    pub name: String,
    /// Reference to the code model
    model: Arc<dyn CodeModel>,
    // The port contract, connections and branch assignments are fixed once
    // the circuit is elaborated, so an instance copy shares them
    // (`super::copy_on_write`) instead of re-allocating every port's strings.
    /// Immutable port contract captured when the instance is constructed.
    ports: CopyOnWrite<Vec<PortSpec>>,
    /// Port connections (indexed by port spec order)
    connections: CopyOnWrite<Vec<PortConnection>>,
    /// Port name to index mapping
    /// Fx-hashed like the context's own name-keyed maps: stamping looks every
    /// control port up here by name at each Newton iterate.
    port_indices: CopyOnWrite<rustc_hash::FxHashMap<String, usize>>,
    /// Execution context
    context: CmContext,
    /// Optional MNA branch variable per port (for voltage-type outputs)
    output_branches: CopyOnWrite<Vec<Option<usize>>>,
    /// Optional MNA branch variable per vector output element.
    output_vector_branches: CopyOnWrite<rustc_hash::FxHashMap<(usize, usize), usize>>,
    /// Node-voltage count for the most recently supplied MNA solution.
    solution_num_nodes: usize,
    /// Node-voltage count used to build the current context port bindings.
    port_context_solution_num_nodes: Option<usize>,
    /// Last accepted event-input signature for combinational event models.
    last_event_input_signature: Option<Vec<EventInputSignatureEntry>>,
    /// Reusable scratch signature for transient event-input skip checks.
    event_input_signature_scratch: Vec<EventInputSignatureEntry>,
    /// Whether an event has reached one of this instance's input nets since
    /// [`Self::last_event_input_signature`] was last found to describe them.
    ///
    /// This is the cheap, net-granular precondition of the signature check
    /// below it: clear means the signature comparison in [`Self::evaluate`]
    /// is guaranteed to match, so the caller may skip the instance without
    /// building the signature at all. It is deliberately conservative in one
    /// direction only — set when in doubt — and it is maintained in lockstep
    /// with `last_event_input_signature` so the two never disagree.
    event_inputs_dirty: bool,
    /// The model's [`super::CodeModel::probe_writes_only_outputs`], read once:
    /// a transient probe of this instance may run on the live instance.
    probe_writes_only_outputs: bool,
    /// The model's [`super::CodeModel::limits_output_rate`], read once.
    limits_output_rate: bool,
    /// See [`Self::has_analog_stamp_surface`].
    analog_stamp_surface: bool,
    /// Has been initialized
    initialized: bool,
    /// A coupled trial has bound this instance's declared input thresholds.
    mixed_input_thresholds_bound: bool,
    /// An input port whose elements each read one driver of their net rather
    /// than the net's resolved value; see [`Self::tap_digital_drivers`].
    #[cfg(feature = "veriloga")]
    driver_taps: Option<Arc<DigitalDriverTaps>>,
    /// A digital input port whose elements read the design's drive at an
    /// HDL port; see [`Self::read_hdl_drives`].
    #[cfg(feature = "veriloga")]
    hdl_drive_port: Option<Arc<str>>,
}

/// One input port's per-element drivers: element `i` reads `drivers[i]`.
#[cfg(feature = "veriloga")]
#[derive(Debug)]
struct DigitalDriverTaps {
    port: String,
    drivers: Vec<super::event::XspiceDriverId>,
}

#[cfg(feature = "veriloga")]
impl DigitalDriverTaps {
    fn sample(
        &self,
        index: usize,
        node: usize,
        drivers: &super::event::XspiceDigitalDrivers,
    ) -> DigitalValue {
        self.drivers
            .get(index)
            .and_then(|driver| drivers.get(&node)?.get(driver).copied())
            .unwrap_or_else(DigitalValue::high_z)
    }
}

/// Who puts a failed evaluation's context back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EvaluationRecovery {
    /// The evaluation backs up the context before the model call and restores
    /// it if the model fails, so the instance is left as the failure found it.
    Instance,
    /// The caller holds an image of this instance, replaces the instance with
    /// it when the evaluation fails, and reads nothing from the instance in
    /// between that the failed call could have touched. A backup taken here
    /// would be overwritten unread.
    Caller,
}

/// A circuit's handle on one instance, shared with rollback snapshots until
/// something writes through it.
///
/// Rollback capture used to deep-copy every registered instance, so a
/// gate-level design paid for 288 `CmContext`s — string-keyed maps and all —
/// at every attempted timestep and merit checkpoint, whether or not any of
/// them had moved. Sharing the instance behind an [`Arc`] turns that capture
/// into a reference-count bump and defers the copy to the first write after
/// it, which the event dispatch has already narrowed to the handful of gates
/// an event actually reached.
///
/// The rollback image this produces is the same image the deep copy produced.
/// [`Arc::make_mut`] copies whenever the pointer is shared, so a snapshot that
/// aliases an instance observes every subsequent write on a fresh allocation
/// and never on its own; and writing is the only way to reach that path,
/// because the only mutable view of the instance is [`Self::make_mut`].
/// `DerefMut` is deliberately not implemented: shared reads go through
/// [`Deref`] unchanged, and every mutation site is spelled out.
///
/// The copy a write takes is the one cost a rolled-back trial pays per
/// instance it writes, and it used to be a fresh allocation, filled and then
/// freed again when the trial was put back. [`Self::restore`] keeps that
/// copy instead, as `spare`, and the next write refills it in place
/// ([`XspiceInstance::refill_from`]): the same copy of the same instance,
/// without allocating or freeing. A clone never carries the spare, so the
/// spare stays this handle's alone.
#[doc(hidden)]
pub struct SharedXspiceInstance {
    live: Arc<XspiceInstance>,
    spare: Option<Arc<XspiceInstance>>,
}

impl Clone for SharedXspiceInstance {
    fn clone(&self) -> Self {
        Self {
            live: Arc::clone(&self.live),
            spare: None,
        }
    }
}

/// An [`super::XspiceEventSource`] with the nodes `(positive, negative)`
/// each port it drives is across with that port's conductance, and those
/// each input it reads is across with its partials there.
#[derive(Debug, Clone)]
pub(crate) struct EventSourceNodes {
    pub(crate) drives: Vec<((usize, usize), Value)>,
    pub(crate) inputs: Vec<((usize, usize), Value, Value)>,
    pub(crate) source: super::XspiceEventSource,
}

impl XspiceInstance {
    /// Make this instance a copy of `source`, reusing the buffers it already
    /// holds; see [`CmContext::refill_from`]. Every field is named, so a
    /// field added and not copied here does not compile.
    fn refill_from(&mut self, source: &Self) {
        let Self {
            solution_num_nodes,
            port_context_solution_num_nodes,
            event_inputs_dirty,
            probe_writes_only_outputs,
            limits_output_rate,
            analog_stamp_surface,
            initialized,
            mixed_input_thresholds_bound,
            name,
            model,
            ports,
            connections,
            port_indices,
            output_branches,
            output_vector_branches,
            last_event_input_signature,
            event_input_signature_scratch,
            context,
            #[cfg(feature = "veriloga")]
            driver_taps,
            #[cfg(feature = "veriloga")]
            hdl_drive_port,
        } = source;
        self.solution_num_nodes = *solution_num_nodes;
        self.port_context_solution_num_nodes = *port_context_solution_num_nodes;
        self.event_inputs_dirty = *event_inputs_dirty;
        self.probe_writes_only_outputs = *probe_writes_only_outputs;
        self.limits_output_rate = *limits_output_rate;
        self.analog_stamp_surface = *analog_stamp_surface;
        self.initialized = *initialized;
        self.mixed_input_thresholds_bound = *mixed_input_thresholds_bound;
        self.name.clone_from(name);
        self.model.clone_from(model);
        self.ports.clone_from(ports);
        self.connections.clone_from(connections);
        self.port_indices.clone_from(port_indices);
        self.output_branches.clone_from(output_branches);
        self.output_vector_branches
            .clone_from(output_vector_branches);
        self.last_event_input_signature
            .clone_from(last_event_input_signature);
        self.event_input_signature_scratch
            .clone_from(event_input_signature_scratch);
        self.context.refill_from(context);
        #[cfg(feature = "veriloga")]
        self.driver_taps.clone_from(driver_taps);
        #[cfg(feature = "veriloga")]
        self.hdl_drive_port.clone_from(hdl_drive_port);
    }
}

impl SharedXspiceInstance {
    /// Register an instance the circuit has just built.
    #[doc(hidden)]
    pub fn new(instance: XspiceInstance) -> Self {
        Self {
            live: Arc::new(instance),
            spare: None,
        }
    }

    /// Put `image`, a handle captured before a trial, back in place of this
    /// one. A copy the trial wrote is kept as the spare the next write
    /// refills; otherwise the spare this handle had is kept.
    pub(crate) fn restore(&mut self, image: Self) {
        let Self {
            live: written,
            spare,
        } = std::mem::replace(self, image);
        self.spare = spare;
        if Arc::ptr_eq(&written, &self.live) {
            return;
        }
        let mut written = written;
        if let Some(copy) = Arc::get_mut(&mut written) {
            copy.context.release_resources();
            self.spare = Some(written);
        }
    }

    /// Take a mutable view, copying the instance first if a snapshot still
    /// shares it.
    ///
    /// Callers on a per-step path should ask a cheap shared-borrow predicate
    /// whether the write would change anything before calling this — a write
    /// that stores what is already there still costs a copy.
    ///
    /// Each copy this actually takes is counted, so
    /// `engine::xspice_settle_ratchet` can fail a change that puts the deep
    /// copies back.
    #[inline]
    #[doc(hidden)]
    pub fn make_mut(&mut self) -> &mut XspiceInstance {
        if Arc::get_mut(&mut self.live).is_none()
            && let Some(mut spare) = self.spare.take()
            && let Some(copy) = Arc::get_mut(&mut spare)
        {
            copy.refill_from(&self.live);
            self.live = spare;
            crate::xspice::settle_cost::note_instance_deep_copy();
        }
        let (instance, copied) =
            crate::xspice::settle_cost::make_mut_reporting_copy(&mut self.live);
        if copied {
            crate::xspice::settle_cost::note_instance_deep_copy();
        }
        instance
    }
}

impl std::ops::Deref for SharedXspiceInstance {
    type Target = XspiceInstance;

    #[inline]
    fn deref(&self) -> &XspiceInstance {
        &self.live
    }
}

impl std::fmt::Debug for SharedXspiceInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.live, f)
    }
}

/// Serializable state for one XSPICE code-model instance.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub struct XspiceInstanceCheckpoint {
    pub name: String,
    pub model: String,
    pub context: CmContextCheckpoint,
}

impl std::fmt::Debug for XspiceInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XspiceInstance")
            .field("name", &self.name)
            .field("model", &self.model.name())
            .field("ports", &self.ports)
            .field("connections", &self.connections)
            .field("output_branches", &self.output_branches)
            .field("output_vector_branches", &self.output_vector_branches)
            .field("initialized", &self.initialized)
            .finish()
    }
}

/// The context of one instance of a model that declares `ports` and
/// `parameters`: its connections checked against the ports, every parameter
/// defaulted and checked against its declaration, and every port's width.
pub(super) fn declared_context(
    name: &str,
    ports: &[PortSpec],
    parameters: &[ParamSpec],
    connections: &[PortConnection],
    params: &[(String, Value)],
    vectors: CodeModelVectorParams<'_>,
) -> CmResult<CmContext> {
    let CodeModelVectorParams {
        string_params,
        string_vector_params,
        real_vector_params,
        integer_vector_params,
    } = vectors;
    // Validate connection count
    if connections.len() != ports.len() {
        return Err(CmError::PortCountMismatch {
            expected: ports.len(),
            actual: connections.len(),
        });
    }

    for (port, connection) in ports.iter().zip(connections.iter()) {
        validate_port_connection(name, port, connection)?;
    }

    // Create context and initialize parameters
    let mut context = CmContext::new();
    context.set_element_name(name);

    // Set default parameter values
    for param_spec in parameters {
        if param_spec.required {
            continue;
        }

        match param_spec.param_type {
            super::ParamType::Complex => {
                if let Some(default) = param_spec.complex_default {
                    validate_complex_param(param_spec, default)?;
                    context.set_complex_param(&param_spec.name, default);
                }
            }
            super::ParamType::String => {
                if let Some(default) = &param_spec.string_default {
                    context.set_string_param(&param_spec.name, default);
                }
            }
            super::ParamType::ComplexVector => {
                if let Some(default) = &param_spec.complex_vector_default {
                    validate_vector_default_len(param_spec, default.len())?;
                    for value in default {
                        validate_complex_param(param_spec, *value)?;
                    }
                    context.set_complex_vector_param(&param_spec.name, default.clone());
                }
            }
            super::ParamType::StringVector => {
                if let Some(default) = &param_spec.string_vector_default {
                    validate_vector_default_len(param_spec, default.len())?;
                    context.set_string_vector_param(&param_spec.name, default.clone());
                }
            }
            super::ParamType::RealVector => {
                if let Some(default) = &param_spec.real_vector_default {
                    validate_vector_default_len(param_spec, default.len())?;
                    for value in default {
                        validate_numeric_param(param_spec, *value)?;
                    }
                    context.set_real_vector_param(&param_spec.name, default.clone());
                }
            }
            super::ParamType::IntegerVector => {
                if let Some(default) = &param_spec.integer_vector_default {
                    validate_vector_default_len(param_spec, default.len())?;
                    for value in default {
                        validate_numeric_param(param_spec, *value as Value)?;
                    }
                    context.set_integer_vector_param(&param_spec.name, default.clone());
                }
            }
            _ => context.set_param(&param_spec.name, param_spec.default),
        }
    }

    let param_specs: HashMap<String, &ParamSpec> = parameters
        .iter()
        .map(|spec| (canonical_param_key(&spec.name), spec))
        .collect();
    let provided_param_keys: HashSet<String> = params
        .iter()
        .map(|(name, _)| canonical_param_key(name))
        .chain(
            string_params
                .iter()
                .map(|(name, _)| canonical_param_key(name)),
        )
        .chain(
            string_vector_params
                .iter()
                .map(|(name, _)| canonical_param_key(name)),
        )
        .chain(
            real_vector_params
                .iter()
                .map(|(name, _)| canonical_param_key(name)),
        )
        .chain(
            integer_vector_params
                .iter()
                .map(|(name, _)| canonical_param_key(name)),
        )
        .collect();
    for key in &provided_param_keys {
        context.mark_param_provided(key);
    }

    // Override with instance parameters
    for (name, value) in params {
        if let Some(spec) = param_specs.get(&canonical_param_key(name)) {
            match spec.param_type {
                ParamType::Real | ParamType::Integer | ParamType::Boolean => {
                    validate_numeric_param(spec, *value)?;
                }
                ParamType::Complex | ParamType::String => {
                    return Err(invalid_param_channel_type(spec, "scalar"));
                }
                ParamType::StringVector
                | ParamType::RealVector
                | ParamType::IntegerVector
                | ParamType::ComplexVector => {
                    return Err(CmError::InvalidParameter {
                        name: spec.name.clone(),
                        message: "expected vector parameter, got scalar parameter".to_string(),
                    });
                }
            }
        }
        let value = if param_specs
            .get(&canonical_param_key(name))
            .is_some_and(|spec| matches!(spec.param_type, ParamType::Integer))
        {
            value.round()
        } else {
            *value
        };
        context.set_param(name, value);
    }
    for (name, value) in string_params {
        if let Some(spec) = param_specs.get(&canonical_param_key(name)) {
            match spec.param_type {
                ParamType::String => {}
                ParamType::Complex => {
                    let value = parse_complex_param(spec, value)?;
                    context.set_complex_param(name, value);
                    continue;
                }
                ParamType::StringVector
                | ParamType::RealVector
                | ParamType::IntegerVector
                | ParamType::ComplexVector => {
                    return Err(CmError::InvalidParameter {
                        name: spec.name.clone(),
                        message: "expected vector parameter, got string parameter".to_string(),
                    });
                }
                ParamType::Real | ParamType::Integer | ParamType::Boolean => {
                    return Err(invalid_param_channel_type(spec, "string"));
                }
            }
        }
        context.set_string_param(name, value);
    }
    for (name, values) in string_vector_params {
        if let Some(spec) = param_specs.get(&canonical_param_key(name)) {
            match spec.param_type {
                ParamType::StringVector => {
                    validate_vector_param_len(spec, values.len())?;
                }
                ParamType::ComplexVector => {
                    validate_vector_param_len(spec, values.len())?;
                    let mut complex_values = Vec::new();
                    complex_values
                        .try_reserve_exact(values.len())
                        .map_err(|err| CmError::InvalidParameter {
                            name: spec.name.clone(),
                            message: format!(
                                "unable to reserve {} complex vector value(s): {err}",
                                values.len()
                            ),
                        })?;
                    for value in values {
                        complex_values.push(parse_complex_param(spec, value)?);
                    }
                    context.set_complex_vector_param(name, complex_values);
                    continue;
                }
                _ => return Err(invalid_param_channel_type(spec, "string-vector")),
            }
        }
        context.set_string_vector_param(name, values.clone());
    }
    for (name, values) in real_vector_params {
        if let Some(spec) = param_specs.get(&canonical_param_key(name)) {
            match spec.param_type {
                ParamType::RealVector => {
                    validate_vector_param_len(spec, values.len())?;
                    for value in values {
                        validate_numeric_param(spec, *value)?;
                    }
                }
                ParamType::IntegerVector => {
                    validate_vector_param_len(spec, values.len())?;
                    let mut integer_values = Vec::new();
                    integer_values
                        .try_reserve_exact(values.len())
                        .map_err(|err| CmError::InvalidParameter {
                            name: spec.name.clone(),
                            message: format!(
                                "unable to reserve {} integer vector value(s): {err}",
                                values.len()
                            ),
                        })?;
                    for value in values {
                        validate_numeric_param(spec, *value)?;
                        integer_values.push(value.round() as i64);
                    }
                    context.set_integer_vector_param(name, integer_values);
                    continue;
                }
                ParamType::StringVector => {
                    return Err(invalid_param_channel_type(spec, "real-vector"));
                }
                ParamType::ComplexVector => {
                    return Err(invalid_param_channel_type(spec, "real-vector"));
                }
                _ => return Err(invalid_param_channel_type(spec, "real-vector")),
            }
        }
        context.set_real_vector_param(name, values.clone());
    }
    for (name, values) in integer_vector_params {
        if let Some(spec) = param_specs.get(&canonical_param_key(name)) {
            match spec.param_type {
                ParamType::IntegerVector => {
                    validate_vector_param_len(spec, values.len())?;
                    for value in values {
                        validate_numeric_param(spec, *value as Value)?;
                    }
                }
                ParamType::RealVector => {
                    validate_vector_param_len(spec, values.len())?;
                    let real_values: Vec<Value> =
                        values.iter().map(|value| *value as Value).collect();
                    for value in &real_values {
                        validate_numeric_param(spec, *value)?;
                    }
                    context.set_real_vector_param(name, real_values);
                    continue;
                }
                ParamType::StringVector => {
                    return Err(invalid_param_channel_type(spec, "integer-vector"));
                }
                ParamType::ComplexVector => {
                    return Err(invalid_param_channel_type(spec, "integer-vector"));
                }
                _ => return Err(invalid_param_channel_type(spec, "integer-vector")),
            }
        }
        context.set_integer_vector_param(name, values.clone());
    }
    for spec in parameters {
        if spec.required && !provided_param_keys.contains(&canonical_param_key(&spec.name)) {
            return Err(CmError::MissingParameter(spec.name.clone()));
        }
    }

    for (port, connection) in ports.iter().zip(connections.iter()) {
        let width = match connection {
            PortConnection::AnalogVector(nodes)
            | PortConnection::DigitalVector(nodes)
            | PortConnection::RealVector(nodes) => nodes.len(),
            PortConnection::DigitalVectorMapped(nodes) => nodes.len(),
            PortConnection::TypedAnalogVector(elements) => elements.len(),
            PortConnection::Null => 0,
            _ => 1,
        };
        context.set_port_width(&port.name, width);
    }
    Ok(context)
}

/// The error for a model that panicked in `phase` on the instance `name`.
pub(super) fn model_panic_error(
    model: &str,
    name: &str,
    phase: &str,
    payload: Box<dyn Any + Send + 'static>,
) -> CmError {
    CmError::EvaluationError(format!(
        "code model '{model}' on instance '{name}' panicked during {phase}: {}",
        panic_payload_message(payload.as_ref())
    ))
}

impl XspiceInstance {
    /// Create a new XSPICE instance
    ///
    /// # Arguments
    /// * `name` - Instance name
    /// * `model` - Code model reference
    /// * `connections` - Port connections (must match model port count)
    /// * `params` - Numeric instance/model parameter overrides
    /// * `string_params` - String instance/model parameter overrides
    /// * `real_vector_params` - Real-vector instance/model parameter overrides
    /// * `integer_vector_params` - Integer-vector instance/model parameter overrides
    pub fn new(
        name: impl Into<String>,
        model: Arc<dyn CodeModel>,
        connections: Vec<PortConnection>,
        params: &[(String, Value)],
        string_params: &[(String, String)],
        real_vector_params: &[(String, Vec<Value>)],
        integer_vector_params: &[(String, Vec<i64>)],
    ) -> CmResult<Self> {
        Self::new_with_string_vectors(
            name,
            model,
            connections,
            params,
            CodeModelVectorParams {
                string_params,
                string_vector_params: &[],
                real_vector_params,
                integer_vector_params,
            },
        )
    }

    /// Create a new XSPICE instance with all supported parameter channels.
    #[doc(hidden)]
    pub fn new_with_string_vectors(
        name: impl Into<String>,
        model: Arc<dyn CodeModel>,
        connections: Vec<PortConnection>,
        params: &[(String, Value)],
        vectors: CodeModelVectorParams<'_>,
    ) -> CmResult<Self> {
        let name = name.into();
        let ports = model.ports().to_vec();
        let port_count = ports.len();
        let mut context = declared_context(
            &name,
            &ports,
            model.parameters(),
            &connections,
            params,
            vectors,
        )?;

        // Build port index map
        let mut port_indices = rustc_hash::FxHashMap::default();
        for (i, port) in ports.iter().enumerate() {
            port_indices.insert(port.name.clone(), i);
        }

        // Initialize output ports in context
        for port in &ports {
            if port.direction == super::PortDirection::Out
                || port.direction == super::PortDirection::InOut
            {
                let width = context.port_width(&port.name);
                if port.is_vector {
                    context.init_output_vector(&port.name, port.default_type, width);
                } else {
                    context.init_output(&port.name, port.default_type);
                }
            }
        }

        let probe_writes_only_outputs = model.probe_writes_only_outputs();
        let limits_output_rate = model.limits_output_rate();
        let analog_stamp_surface = Self::compute_analog_stamp_surface(&ports, &connections);
        Ok(Self {
            name,
            model,
            ports: ports.into(),
            connections: connections.into(),
            port_indices: port_indices.into(),
            context,
            output_branches: vec![None; port_count].into(),
            output_vector_branches: CopyOnWrite::default(),
            solution_num_nodes: 0,
            port_context_solution_num_nodes: None,
            last_event_input_signature: None,
            event_input_signature_scratch: Vec::new(),
            // No signature has been recorded, so the first evaluation must
            // happen. Nothing else establishes that base case.
            event_inputs_dirty: true,
            probe_writes_only_outputs,
            limits_output_rate,
            analog_stamp_surface,
            initialized: false,
            mixed_input_thresholds_bound: false,
            #[cfg(feature = "veriloga")]
            driver_taps: None,
            #[cfg(feature = "veriloga")]
            hdl_drive_port: None,
        })
    }

    /// Get the model name
    pub fn model_name(&self) -> &str {
        self.model.name()
    }

    /// How this instance's digital vector port `port` reads as one word.
    pub fn digital_word(&self, port: &str) -> Option<super::DigitalWord> {
        self.model.digital_word(&self.context, port)
    }

    /// This instance's operating-point report, where its model gives one:
    /// its family and the quantities its bias shows, in display order.
    pub fn op_report(
        &self,
    ) -> Option<(
        crate::op_label::OpLabel,
        Vec<(crate::op_label::OpLabel, Value)>,
    )> {
        let current_output = |port: &str| {
            matches!(
                self.connection(port),
                Some(PortConnection::CurrentOutput { .. })
            )
        };
        self.model.op_report(&self.context, &current_output)
    }

    /// The model's converter output conductances at this instance's present
    /// state; see [`super::CodeModel::converter_noise_conductances`].
    #[doc(hidden)]
    pub fn converter_noise_conductances(&self) -> Vec<(usize, Value)> {
        self.model.converter_noise_conductances(&self.context)
    }

    /// The terminal pair one element of the model's analog output drives.
    pub(crate) fn output_element_nodes(&self, element: usize) -> Option<(usize, usize)> {
        self.ports
            .iter()
            .enumerate()
            .filter(|(_, port)| {
                port.direction != super::PortDirection::In && port.default_type.is_analog()
            })
            .find_map(|(index, _)| match self.connection_at(index)? {
                PortConnection::Analog(node) => (element == 0).then_some((*node, 0)),
                PortConnection::Differential(pos, neg) => (element == 0).then_some((*pos, *neg)),
                PortConnection::AnalogVector(nodes) => nodes.get(element).map(|node| (*node, 0)),
                PortConnection::TypedAnalogVector(elements) => match elements.get(element)? {
                    AnalogInputConnection::Node(node) => Some((*node, 0)),
                    AnalogInputConnection::Differential(pos, neg)
                    | AnalogInputConnection::CurrentOutput { pos, neg }
                    | AnalogInputConnection::VoltageOutput { pos, neg }
                    | AnalogInputConnection::Hybrid { pos, neg, .. } => Some((*pos, *neg)),
                    _ => None,
                },
                _ => None,
            })
    }

    /// See [`super::CodeModel::unknown_outputs`].
    #[cfg(feature = "veriloga")]
    pub(crate) fn unknown_outputs(&self) -> Vec<super::UnknownOutput> {
        self.model.unknown_outputs(&self.context)
    }

    /// See [`super::CodeModel::port_noise_currents`].
    #[doc(hidden)]
    pub fn port_noise_currents(&self) -> Vec<super::PortNoiseCurrent> {
        self.model.port_noise_currents(&self.context)
    }

    /// See [`super::CodeModel::expressions`].
    pub(crate) fn expressions(&self) -> Vec<&crate::expr::CompiledExpr> {
        self.model.expressions()
    }

    /// See [`super::CodeModel::receives_real_output`].
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn receives_real_output(&self, port: &str) -> bool {
        self.model.receives_real_output(port)
    }

    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn analog_input_thresholds(&self) -> CmResult<Vec<super::AnalogInputThreshold>> {
        let thresholds = self.model.analog_input_thresholds(&self.context)?;
        for threshold in &thresholds {
            let port_index = self.port_indices.get(&threshold.port).copied();
            let port = port_index.and_then(|index| self.ports.get(index));
            let analog = port_index
                .and_then(|index| self.connections.get(index))
                .is_some_and(|connection| {
                    matches!(
                        connection,
                        PortConnection::Analog(_)
                            | PortConnection::Differential(_, _)
                            | PortConnection::AnalogVector(_)
                            | PortConnection::TypedAnalogVector(_)
                            | PortConnection::CurrentProbe { .. }
                            | PortConnection::BranchCurrent { .. }
                            | PortConnection::NamedBranchCurrent { .. }
                            | PortConnection::NamedCurrentSource { .. }
                    )
                });
            if !analog
                || !threshold.low.is_finite()
                || !threshold.high.is_finite()
                || threshold.low > threshold.high
                || port.is_none_or(|port| {
                    port.direction != super::PortDirection::In
                        || (!port.is_vector && threshold.element != 0)
                })
                || threshold.element >= self.context.port_width(&threshold.port)
            {
                return Err(CmError::InvalidPortConnection(format!(
                    "{} declares an invalid input threshold for {}[{}]",
                    self.name, threshold.port, threshold.element
                )));
            }
        }
        Ok(thresholds)
    }

    /// Make each element of the digital input `port` read one driver of its
    /// net, `drivers[i]` for element `i`, instead of the net's resolved value.
    ///
    /// A driver-sensitive D/A converts every driver of a net separately, so
    /// that a weak 1 against a strong 0 is two Thevenin branches the analog
    /// solution divides between rather than one resolved strong 0. The model
    /// reads the tapped driver through [`CmContext::other_digital_drivers`],
    /// the same per-element driver view an inout port receives.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn tap_digital_drivers(&mut self, port: &str, drivers: Vec<super::event::XspiceDriverId>) {
        self.driver_taps = Some(Arc::new(DigitalDriverTaps {
            port: port.to_string(),
            drivers,
        }));
    }

    /// Make each element of the digital input `port` read, beside its XSPICE
    /// value, the design's drive at the HDL port its event node carries: the
    /// value with its strongest 0-side and 1-side strength levels, which the
    /// XSPICE value carries only as a class. A D/A converts a supply or weak
    /// drive through its own resistance by it. The model reads it through
    /// [`CmContext::input_hdl_drive`]; the circuit refreshes it before every
    /// evaluation ([`Self::refresh_hdl_drives`]), so no image carries it.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn read_hdl_drives(&mut self, port: &str) {
        self.hdl_drive_port = Some(Arc::from(port));
    }

    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn reads_hdl_drives(&self) -> bool {
        self.hdl_drive_port.is_some()
    }

    /// Set the drive each element of the [`Self::read_hdl_drives`] port reads
    /// to `drive` of the element's event node.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn refresh_hdl_drives(
        &mut self,
        drive: impl Fn(usize) -> Option<super::verilog::store::BitDrive>,
    ) {
        let Some(port) = self.hdl_drive_port.clone() else {
            return;
        };
        let Some(connection) = self
            .port_indices
            .get(&*port)
            .and_then(|&index| self.connections.get(index))
        else {
            return;
        };
        let context = &mut self.context;
        for_each_event_connection_node(connection, |index, node| {
            context.set_input_hdl_drive(&port, index, drive(node));
        });
    }

    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn bind_mixed_input_thresholds(&mut self) {
        self.mixed_input_thresholds_bound = true;
        self.context.bind_coupled_crossing_root();
    }

    #[doc(hidden)]
    pub fn has_mixed_input_thresholds(&self) -> bool {
        self.mixed_input_thresholds_bound
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn last_adc_arrival_near(&self, at: Value, window: Value) -> Option<Value> {
        self.context.last_adc_arrival_near(at, window)
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn align_adc_arrival(
        &mut self,
        at: Value,
        grid: super::event_scheduler::EventLattice,
    ) {
        let stock_adc = self.model_name() == "adc_bridge";
        self.context.align_adc_arrival(at, grid, stock_adc);
    }

    /// The crossing function of the `threshold`-th threshold declared on
    /// `port[element]`, at the connected input's present value; see
    /// [`super::CodeModel::analog_threshold_input_at`].
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn analog_threshold_sample(
        &self,
        port: &str,
        element: usize,
        threshold: usize,
    ) -> Option<Value> {
        let input = self.analog_threshold_input(port, element)?;
        Some(
            self.model
                .analog_threshold_input_at(&self.context, port, element, threshold, input),
        )
    }

    /// Hand this converter the crossing a coupled run's root located on the
    /// `threshold`-th threshold of `port[element]`, or take it back; see
    /// [`super::LocatedCrossing`]. Whether it changes anything is asked first,
    /// so a candidate that carries none does not copy a shared instance.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn located_crossing_differs(
        &self,
        port: &str,
        element: usize,
        threshold: usize,
        crossing: Option<super::LocatedCrossing>,
    ) -> bool {
        self.context.located_crossing(port, element, threshold) != crossing
    }

    /// Whether this model decides its declared thresholds by a crossing the
    /// root located on them; see [`super::CodeModel::decides_by_located_crossing`].
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn decides_by_located_crossing(&self) -> bool {
        self.model.decides_by_located_crossing()
    }

    /// See [`Self::located_crossing_differs`].
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn set_located_crossing(
        &mut self,
        port: &str,
        element: usize,
        threshold: usize,
        crossing: Option<super::LocatedCrossing>,
    ) {
        self.set_located_crossing_with_roundoff(port, element, threshold, crossing, 0.0);
    }

    #[cfg(feature = "veriloga")]
    pub(crate) fn set_located_crossing_with_roundoff(
        &mut self,
        port: &str,
        element: usize,
        threshold: usize,
        crossing: Option<super::LocatedCrossing>,
        roundoff: Value,
    ) {
        self.context
            .set_located_crossing(port, element, threshold, crossing, roundoff);
    }

    /// The present value of the connected input `port[element]` itself, in
    /// volts, before any crossing function is applied to it.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn analog_threshold_input(&self, port: &str, element: usize) -> Option<Value> {
        let spec = self
            .port_indices
            .get(port)
            .and_then(|index| self.ports.get(*index))?;
        if spec.is_vector {
            self.context
                .input_analog_vector_values(port)?
                .get(element)
                .map(|input| input.value)
        } else {
            (element == 0)
                .then(|| self.context.input_analog(port))
                .flatten()
        }
    }

    /// Whether this instance can be resumed from its context-only checkpoint.
    /// Event models instead need the circuit's complete runtime image.
    pub fn checkpoint_support(&self) -> XspiceCheckpointSupport {
        if self.ports.iter().any(port_declares_event_type) {
            return XspiceCheckpointSupport::unsupported(
                "event models require a complete circuit runtime checkpoint",
            );
        }
        if let Some(summary) = self
            .context
            .checkpoint_nonserializable_runtime_state_summary()
        {
            return XspiceCheckpointSupport::unsupported(format!(
                "context contains non-serialized runtime state ({summary})"
            ));
        }
        let support = self.model.checkpoint_support(&self.context);
        if matches!(support, XspiceCheckpointSupport::Stateless)
            && self.context.has_serializable_checkpoint_state()
        {
            return XspiceCheckpointSupport::unsupported(
                "model declared stateless checkpoint support but owns context state",
            );
        }
        support
    }

    /// Human-readable checkpoint resume blocker, when this instance is unsafe.
    #[doc(hidden)]
    pub fn checkpoint_resume_blocker(&self) -> Option<String> {
        match self.checkpoint_support() {
            XspiceCheckpointSupport::Stateless | XspiceCheckpointSupport::Serializable => None,
            XspiceCheckpointSupport::Unsupported { reason } => {
                let reason = sanitize_checkpoint_text(&reason);
                Some(format!("{}({}): {reason}", self.name, self.model_name()))
            }
        }
    }

    /// The value the last evaluation left in state slot `index`, or zero for
    /// a slot the model never allocated.
    pub(crate) fn state_value(&self, index: usize) -> Value {
        self.context.state(index)
    }

    /// Serializable state to store in transient checkpoint files.
    #[doc(hidden)]
    pub fn checkpoint_state(&self) -> XspiceInstanceCheckpoint {
        XspiceInstanceCheckpoint {
            name: self.name.clone(),
            model: self.model_name().to_string(),
            context: self.context.checkpoint_state(),
        }
    }

    /// Restore serializable state from a transient checkpoint.
    #[doc(hidden)]
    pub fn validate_checkpoint_state(
        &self,
        checkpoint: &XspiceInstanceCheckpoint,
    ) -> Result<(), String> {
        if self.name != checkpoint.name || self.model_name() != checkpoint.model {
            return Err(format!(
                "checkpoint code-model instance mismatch: checkpoint has {}({}), \
                 circuit has {}({})",
                checkpoint.name,
                checkpoint.model,
                self.name,
                self.model_name()
            ));
        }
        self.context
            .validate_checkpoint_state(&checkpoint.context)
            .map_err(|err| format!("{}({}): {err}", self.name, self.model_name()))
    }

    /// Restore serializable state from a transient checkpoint.
    #[doc(hidden)]
    pub fn restore_checkpoint_state(
        &mut self,
        checkpoint: &XspiceInstanceCheckpoint,
    ) -> Result<(), String> {
        self.validate_checkpoint_state(checkpoint)?;
        // A restored context is not the one the recorded signature was taken
        // against, so the net-granular precondition may not be trusted across
        // a resume. Only the fast path is given up: the signature check inside
        // `evaluate` still decides, exactly as it did before this flag existed.
        self.event_inputs_dirty = true;
        self.context
            .restore_checkpoint_state(&checkpoint.context)
            .map_err(|err| format!("{}({}): {err}", self.name, self.model_name()))
    }

    /// Why this instance cannot take part in a periodic steady state, or
    /// `None` when its model is memoryless and every port is a scalar analog
    /// terminal: such an instance stamps the same at every point of an orbit
    /// that has the same port values, and keeps nothing between them.
    pub fn periodic_refusal(&self) -> Option<String> {
        if let super::XspicePeriodicSupport::Unsupported(reason) =
            self.model.periodic_support(&self.context)
        {
            return Some(reason.to_string());
        }
        let scalar_analog = self
            .ports
            .iter()
            .zip(&self.connections)
            .all(|(port, connection)| {
                !port.is_vector
                    && !port_declares_event_type(port)
                    && matches!(
                        connection,
                        PortConnection::Analog(_)
                            | PortConnection::Differential(..)
                            | PortConnection::VoltageOutput { .. }
                            | PortConnection::CurrentOutput { .. }
                            | PortConnection::CurrentProbe { .. }
                            | PortConnection::BranchCurrent { .. }
                            | PortConnection::NamedBranchCurrent {
                                branch_ordinal: Some(_),
                                ..
                            }
                            | PortConnection::Null
                    )
            });
        (!scalar_analog).then(|| {
            "a port that is not a scalar analog terminal carries values no period map holds"
                .to_string()
        })
    }

    /// Whether a transient segment carries this instance as a function of
    /// the node voltages alone, with partials that are its exact derivatives:
    /// it is a memoryless instance the sampler reads
    /// ([`Self::memoryless_sampling_refusal`] is `None`), and its model says
    /// its partials are exact ([`super::CodeModel::partials_are_exact`]).
    pub(crate) fn is_differentiable_memoryless(&self) -> bool {
        self.model.partials_are_exact() && self.memoryless_sampling_refusal().is_none()
    }

    /// Why periodic noise cannot fold this instance's port noise over an
    /// orbit, or `None`: the instance must be one the collocation sampler
    /// reads, and each port noise density white with a flicker corner.
    pub fn periodic_noise_refusal(&self) -> Option<String> {
        if let Some(refusal) = self.memoryless_sampling_refusal() {
            return Some(refusal);
        }
        self.port_noise_currents()
            .iter()
            .any(|noise| noise.spectrum.is_some())
            .then(|| {
                "a port noise density written as an expression of frequency, which is not \
                 white with a flicker corner"
                    .to_string()
            })
    }

    /// Why this instance cannot be sampled as memoryless currents
    /// ([`Self::sample_memoryless_currents`]), or `None`. Beside
    /// [`Self::periodic_refusal`], a sample reads each input as a node voltage
    /// and gives each output as a current between two nodes, so the instance
    /// needs no branch of its own.
    pub fn memoryless_sampling_refusal(&self) -> Option<String> {
        if let Some(refusal) = self.periodic_refusal() {
            return Some(refusal);
        }
        for (port, connection) in self.ports.iter().zip(&self.connections) {
            let output = port.direction != super::PortDirection::In;
            let sampled = match connection {
                PortConnection::Null => true,
                PortConnection::Analog(_) | PortConnection::Differential(..) => {
                    !output || is_current_output(connection.output_type(port.default_type))
                }
                PortConnection::VoltageOutput { .. } => !output,
                PortConnection::CurrentOutput { .. } => output,
                _ => false,
            };
            if !sampled {
                return Some(format!(
                    "port '{}' is a branch current or a voltage output, which a memoryless \
                     sample has no branch row for",
                    port.name
                ));
            }
        }
        None
    }

    /// The current outputs of a memoryless instance at `solution`, the
    /// complete circuit solution with node voltages first: for each, the
    /// current it drives from its `pos` node through the instance to its
    /// `neg` node and that current's partials by zero-based solution column.
    /// The current and partials are the ones the transient stamp linearizes,
    /// with the output's self-conductance included. Only an instance
    /// [`Self::memoryless_sampling_refusal`] admits may be sampled.
    pub(crate) fn sample_memoryless_currents(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> CmResult<Vec<MemorylessCurrent>> {
        let voltage = |node: usize| {
            node.checked_sub(1)
                .and_then(|index| solution.get(index))
                .copied()
                .unwrap_or(0.0)
        };
        self.evaluate_memoryless_at(solution, time)?;
        if self.context.has_deferred_contributions()
            || self.context.has_static_deferred_contributions()
        {
            return Err(CmError::EvaluationError(format!(
                "{} queued an explicit matrix stamp, which a memoryless model publishes \
                 through its outputs and partials instead",
                self.name
            )));
        }
        let mut currents = Vec::new();
        for (index, port) in self.ports.iter().enumerate() {
            if port.direction == super::PortDirection::In {
                continue;
            }
            let (pos, neg) = match &self.connections[index] {
                PortConnection::Analog(node) => (*node, 0),
                PortConnection::Differential(pos, neg)
                | PortConnection::CurrentOutput { pos, neg } => (*pos, *neg),
                _ => continue,
            };
            let Some((conductance, value)) = self.get_analog_contribution(index) else {
                continue;
            };
            let conductance = if is_current_output(port.default_type) {
                conductance
            } else {
                0.0
            };
            let mut partials = Vec::new();
            let mut column = |node: usize, partial: Value| {
                if node > 0 && partial != 0.0 {
                    partials.push((node - 1, partial));
                }
            };
            column(pos, conductance);
            column(neg, -conductance);
            for (control, partial) in self.output_input_partials(&port.name) {
                match self.connection(&control) {
                    Some(PortConnection::Analog(node)) => column(*node, partial),
                    Some(
                        PortConnection::Differential(cpos, cneg)
                        | PortConnection::VoltageOutput {
                            pos: cpos,
                            neg: cneg,
                        },
                    ) => {
                        column(*cpos, partial);
                        column(*cneg, -partial);
                    }
                    _ => {}
                }
            }
            currents.push(MemorylessCurrent {
                pos,
                neg,
                current: value + conductance * (voltage(pos) - voltage(neg)),
                partials,
            });
        }
        Ok(currents)
    }

    /// The state event shooting carries for this instance, read from its
    /// accepted state ([`super::CodeModel::event_state`]).
    pub(crate) fn event_state(&self) -> Option<super::XspiceEventState> {
        self.model.event_state(&self.context)
    }

    /// The accepted state's slot `slot`.
    pub(crate) fn accepted_state(&self, slot: usize) -> Value {
        self.context.state_prev(slot)
    }

    /// Set the accepted state's slot `slot`, and the candidate's with it.
    pub(crate) fn set_accepted_state(&mut self, slot: usize, value: Value) {
        self.context.set_initial_state(slot, value);
    }

    /// Read this instance's inputs from `solution`, the solution a period
    /// starts from, into its record of them
    /// ([`super::CodeModel::restart_event_inputs`]).
    pub(crate) fn restart_event_inputs(&mut self, solution: &[Value]) {
        self.set_inputs_from(solution);
        self.model.restart_event_inputs(&mut self.context);
    }

    /// The input thresholds whose crossing would change what this instance
    /// decides ([`super::CodeModel::event_thresholds`]), each as the nodes
    /// whose difference is the input, its level and the way it must cross.
    pub(crate) fn event_controls(&self) -> Vec<((usize, usize), Value, Option<bool>)> {
        self.model
            .event_thresholds(&self.context)
            .into_iter()
            .filter_map(|threshold| {
                Some((
                    self.port_nodes(threshold.port)?,
                    threshold.level,
                    threshold.rising,
                ))
            })
            .collect()
    }

    /// The nodes `(positive, negative)` port `name` is connected across: an
    /// output's current leaves the positive one.
    fn port_nodes(&self, name: &str) -> Option<(usize, usize)> {
        let index = self
            .ports
            .iter()
            .position(|port| port.name.eq_ignore_ascii_case(name))?;
        match &self.connections[index] {
            PortConnection::Analog(node) => Some((*node, 0)),
            PortConnection::Differential(pos, neg)
            | PortConnection::VoltageOutput { pos, neg }
            | PortConnection::CurrentOutput { pos, neg } => Some((*pos, *neg)),
            _ => None,
        }
    }

    /// The accepted state, every slot.
    pub(crate) fn accepted_states(&self) -> Vec<Value> {
        self.context.accepted_states().to_vec()
    }

    /// The sources this instance drives its outputs from over the accepted
    /// step between the accepted states `start` and `end`, at the times
    /// `times` ([`super::CodeModel::event_sources`]), each with the nodes
    /// its port drives and those each input it reads is across.
    pub(crate) fn event_sources(
        &self,
        start: &[Value],
        end: &[Value],
        times: (Value, Value),
    ) -> Option<Vec<EventSourceNodes>> {
        self.model
            .event_sources(start, end, times)
            .into_iter()
            .map(|source| {
                let drives = source
                    .drives
                    .iter()
                    .map(|&(port, conductance)| Some((self.port_nodes(port)?, conductance)))
                    .collect::<Option<Vec<_>>>()?;
                let inputs = source
                    .inputs
                    .iter()
                    .map(|&(port, at_start, at_end)| {
                        Some((self.port_nodes(port)?, at_start, at_end))
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(EventSourceNodes {
                    drives,
                    inputs,
                    source,
                })
            })
            .collect()
    }

    /// The instant the accepted point at `time`, with accepted state
    /// `state`, moves with, where it is a breakpoint this instance asked for
    /// a fixed interval after one ([`super::CodeModel::event_moves`]).
    pub(crate) fn event_moves(&self, state: &[Value], time: Value) -> Option<Value> {
        self.model.event_moves(state, time)
    }

    /// The output level this instance's inputs asked for at its last
    /// operating-point load ([`super::CodeModel::asked_level`]).
    pub(crate) fn asked_level(&self) -> Option<Value> {
        self.model.asked_level(&self.context)
    }

    /// The level an operating-point solve holds this instance at.
    pub(crate) fn held_level(&self) -> Option<Value> {
        self.context.held_level()
    }

    /// Hold this instance at `level` in the operating-point loads that follow.
    pub(crate) fn hold_level(&mut self, level: Option<Value>) {
        self.context.hold_level(level);
    }

    /// Whether the period map's recurrence can carry this instance
    /// ([`super::CodeModel::event_sources_are_complete`]).
    pub(crate) fn event_sources_are_complete(&self) -> bool {
        self.model.event_sources_are_complete()
    }

    /// Read this instance's inputs from `solution`, its state left as it is.
    pub(crate) fn read_inputs(&mut self, solution: &[Value]) {
        self.set_inputs_from(solution);
    }

    /// Set every input to its value in `solution`, the complete circuit
    /// solution with node voltages first.
    fn set_inputs_from(&mut self, solution: &[Value]) {
        let voltage = |node: usize| {
            node.checked_sub(1)
                .and_then(|index| solution.get(index))
                .copied()
                .unwrap_or(0.0)
        };
        for (port, connection) in self.ports.iter().zip(&self.connections) {
            if port.direction == super::PortDirection::Out {
                continue;
            }
            match connection {
                PortConnection::Analog(node) => {
                    self.context.set_input_analog(&port.name, voltage(*node));
                }
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg } => {
                    self.context
                        .set_input_analog(&port.name, voltage(*pos) - voltage(*neg));
                }
                _ => {}
            }
        }
    }

    /// Evaluate a memoryless instance at `solution`, the complete circuit
    /// solution with node voltages first, reading each input as a node
    /// voltage: its outputs and partials are then the ones the transient
    /// stamp linearizes there.
    pub(crate) fn evaluate_memoryless_at(
        &mut self,
        solution: &[Value],
        time: Value,
    ) -> CmResult<()> {
        self.set_inputs_from(solution);
        self.evaluate(
            time,
            0.0,
            AnalysisType::Transient,
            EvaluationPhase::RollbackableProbe,
        )
    }

    /// Whether this instance needs global conservative Newton damping.
    #[inline]
    pub fn requires_conservative_newton_damping(&self) -> bool {
        self.model.requires_conservative_newton_damping()
    }

    /// Whether this instance can participate in the direct linear transient
    /// solve path.
    #[inline]
    pub fn has_memoryless_linear_transient_stamp(&self) -> bool {
        self.model.has_memoryless_linear_transient_stamp()
    }

    /// Get port specifications
    pub fn ports(&self) -> &[PortSpec] {
        &self.ports
    }

    /// Get connection for a port by name
    pub fn connection(&self, port_name: &str) -> Option<&PortConnection> {
        self.port_indices
            .get(port_name)
            .and_then(|&i| self.connections.get(i))
    }

    /// Get connection for a port by index
    pub fn connection_at(&self, index: usize) -> Option<&PortConnection> {
        self.connections.get(index)
    }

    /// Get parameter value
    pub fn param(&self, name: &str) -> Value {
        self.context.param(name)
    }

    /// Whether the A-card or its model card gives a parameter.
    pub fn param_was_provided(&self, name: &str) -> bool {
        self.context.param_was_provided(name)
    }

    /// Get string parameter value
    pub fn string_param(&self, name: &str) -> Option<&str> {
        self.context.string_param(name)
    }

    /// Get real-vector parameter value
    pub fn real_vector_param(&self, name: &str) -> Option<&[Value]> {
        self.context.real_vector_param(name)
    }

    /// Get integer-vector parameter value
    pub fn integer_vector_param(&self, name: &str) -> Option<&[i64]> {
        self.context.integer_vector_param(name)
    }

    /// Set parameter value
    pub fn set_param(&mut self, name: &str, value: Value) {
        self.context.set_param(name, value);
    }

    fn declared_param_spec(&self, name: &str) -> Option<&ParamSpec> {
        self.model
            .parameters()
            .iter()
            .find(|spec| spec.name.eq_ignore_ascii_case(name))
    }

    fn event_load_from_spec(&self, spec: &ParamSpec, element_index: usize) -> Option<Value> {
        match spec.param_type {
            ParamType::Real => Some(self.context.param(&spec.name)),
            ParamType::RealVector => {
                let values = self.context.real_vector_param(&spec.name).unwrap_or(&[]);
                values
                    .get(element_index)
                    .or_else(|| values.last())
                    .copied()
                    .or(Some(1.0e-12))
            }
            _ => None,
        }
        .filter(|value| value.is_finite())
    }

    fn event_load_from_param(&self, name: &str, element_index: usize) -> Option<Value> {
        self.declared_param_spec(name)
            .and_then(|spec| self.event_load_from_spec(spec, element_index))
    }

    fn event_load_from_port_named_param(
        &self,
        port_name: &str,
        element_index: usize,
    ) -> Option<Value> {
        self.model
            .parameters()
            .iter()
            .find(|spec| param_name_matches_port_load(&spec.name, port_name))
            .and_then(|spec| self.event_load_from_spec(spec, element_index))
    }

    fn event_load_for_port(&self, port_name: &str, element_index: usize) -> Option<Value> {
        self.event_load_from_port_named_param(port_name, element_index)
            .or_else(|| {
                event_load_alias_for_port(port_name)
                    .and_then(|name| self.event_load_from_param(name, element_index))
            })
    }

    /// Visit event-node load contributions declared by ngspice-style LOAD(port)
    /// model parameters.
    #[doc(hidden)]
    pub fn for_each_event_load_contribution(&self, mut visit: impl FnMut(usize, Value)) {
        for (port, connection) in self.ports.iter().zip(self.connections.iter()) {
            if !port_declares_event_type(port) {
                continue;
            }

            for_each_event_connection_node(connection, |element_index, node| {
                if let Some(load) = self.event_load_for_port(&port.name, element_index) {
                    visit(node, load);
                }
            });
        }
    }

    /// Set transient run context for code models with ngspice run-context defaults.
    #[doc(hidden)]
    pub fn set_transient_run_context(&mut self, tstep: Option<Value>, tstop: Option<Value>) {
        self.context.set_transient_run_context(tstep, tstop);
    }

    /// Whether the run evaluating this instance is a segment continued from
    /// a captured image over a locked mesh
    /// ([`super::CmContext::is_segment_from_image`]).
    pub(crate) fn segment_from_image(&self) -> bool {
        self.context.is_segment_from_image()
    }

    /// Mark the run evaluating this instance as a segment continued from a
    /// captured image over a locked mesh, or not.
    pub(crate) fn set_segment_from_image(&mut self, segment: bool) {
        self.context.set_segment_from_image(segment);
    }

    /// Set the transient companion coefficients supplied by the owning engine.
    #[doc(hidden)]
    pub fn set_transient_companion_coefficients(
        &mut self,
        coefficients: crate::numerics::integration::CompanionCoefficients,
    ) {
        self.context
            .set_transient_companion_coefficients(coefficients);
    }

    #[doc(hidden)]
    pub fn set_xyce_one_step_order2(&mut self, enabled: bool) {
        self.context.set_xyce_one_step_order2(enabled);
    }

    /// Set the window the model counts as the current instant
    /// ([`super::CmContext::is_due`]) for the evaluations that follow.
    #[doc(hidden)]
    pub fn set_code_model_coincidence(&mut self, window: Value) {
        self.context.coincidence = window;
    }

    pub(crate) fn set_event_stop(&mut self, stop: Value) {
        self.context.event_stop = stop;
    }

    /// Mark the evaluations that follow as Newton loads of an operating-point
    /// solve ([`super::CmContext::is_dc_operating_point`]), or as not.
    #[doc(hidden)]
    pub fn set_operating_point_load(&mut self, operating_point_load: bool) {
        self.context.set_operating_point_load(operating_point_load);
    }

    /// Apply the owning engine's resource policy before model initialization.
    #[doc(hidden)]
    pub fn set_resource_limits(&mut self, resource_limits: crate::resource::ResourceLimits) {
        self.context.set_resource_limits(resource_limits);
    }

    /// Initialize the instance
    ///
    /// Called once at simulation start.
    pub fn init(&mut self) -> CmResult<()> {
        self.init_with_port_binding(|model, context, _| model.init(context).map(|()| None))
    }

    /// Resolve an ambiguous pair of event outputs from a stimulus declaration
    /// during initialization. Install the selected connections only on success.
    pub(crate) fn init_with_port_binding(
        &mut self,
        initialize: impl FnOnce(
            &dyn CodeModel,
            &mut CmContext,
            &[PortConnection],
        ) -> CmResult<Option<Vec<PortConnection>>>,
    ) -> CmResult<()> {
        if self.initialized {
            return Ok(());
        }

        self.context.call_type = CallType::Init;
        let context_before_init = self.context.clone();
        match catch_unwind(AssertUnwindSafe(|| {
            initialize(self.model.as_ref(), &mut self.context, &self.connections)
        })) {
            Ok(Ok(Some(connections))) => self.connections = connections.into(),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                self.context = context_before_init;
                return Err(err);
            }
            Err(payload) => {
                self.context = context_before_init;
                return Err(self.model_panic_error("initialization", payload));
            }
        }
        self.initialized = true;
        Ok(())
    }

    /// Update input values from circuit solution
    ///
    /// The dispatcher calls `update_inputs_with_analog_transitions` so a
    /// transition set travels with the values; this no-transition form is how
    /// the instance tests drive one update in isolation.
    ///
    /// # Arguments
    /// * `voltages` - Circuit node voltages (index 0 = node 1)
    /// * `digital_values` - Digital node values
    /// * `event_total_loads` - ngspice-style total LOAD() per event node
    /// * `real_values` - Real-valued event node values
    #[cfg(test)]
    pub(crate) fn update_inputs(
        &mut self,
        solution: &[Value],
        num_nodes: usize,
        events: XspiceEventInputs<'_>,
        current_source_values: &[Value],
    ) -> CmResult<()> {
        let XspiceEventInputs {
            digital_values,
            digital_event_times,
            event_total_loads,
            real_values,
            real_event_times,
        } = events;
        self.update_inputs_with_analog_transitions(
            solution,
            num_nodes,
            XspiceEventInputs {
                digital_values,
                digital_event_times,
                event_total_loads,
                real_values,
                real_event_times,
            },
            current_source_values,
            &AnalogTransitionMap::default(),
        )
    }

    /// Sample each inout port's executed driver, without substituting the
    /// node's resolved value or this model's future output target.
    #[doc(hidden)]
    pub fn update_committed_digital_outputs(
        &mut self,
        drivers: &super::event::XspiceDigitalDrivers,
        time: Value,
        shared: impl Fn(usize) -> bool,
    ) {
        #[cfg(feature = "veriloga")]
        if let Some(taps) = self.driver_taps.clone()
            && let Some(connection) = self
                .port_indices
                .get(&taps.port)
                .and_then(|&port| self.connections.get(port))
        {
            let context = &mut self.context;
            for_each_event_connection_node(connection, |index, node| {
                let value = taps.sample(index, node, drivers);
                context.set_other_digital_drivers(&taps.port, index, value, time);
            });
        }
        for (port, connection) in self.ports.iter().zip(&self.connections) {
            if port.direction != super::PortDirection::InOut
                || !matches!(
                    connection,
                    PortConnection::Digital(_)
                        | PortConnection::DigitalInverted(_)
                        | PortConnection::DigitalVector(_)
                        | PortConnection::DigitalVectorMapped(_)
                )
            {
                continue;
            }
            for_each_event_connection_node(connection, |index, node| {
                let value = drivers
                    .get(&node)
                    .and_then(|drivers| {
                        drivers
                            .iter()
                            .find_map(|((instance, name, element), value)| {
                                (instance == &self.name && name == &port.name && *element == index)
                                    .then_some(*value)
                            })
                    })
                    .unwrap_or_else(DigitalValue::high_z);
                let inverted = match connection {
                    PortConnection::DigitalInverted(_) => true,
                    PortConnection::DigitalVectorMapped(nodes) => nodes[index].inverted,
                    _ => false,
                };
                self.context.set_committed_digital_output(
                    &port.name,
                    index,
                    if inverted { value.invert() } else { value },
                );
                if !shared(node) {
                    let other = drivers
                        .get(&node)
                        .into_iter()
                        .flat_map(|drivers| drivers.iter())
                        .filter(|((instance, name, element), _)| {
                            !(instance == &self.name && name == &port.name && *element == index)
                        })
                        .fold(DigitalValue::high_z(), |resolved, (_, value)| {
                            resolved.resolve(value)
                        });
                    self.context.set_other_digital_drivers(
                        &port.name,
                        index,
                        if inverted { other.invert() } else { other },
                        time,
                    );
                }
            });
        }
    }

    /// Whether what an inout port element on a net `counts` admits reads of
    /// the net's other drivers last changed at or after `since`.
    #[cfg(feature = "veriloga")]
    pub(crate) fn other_digital_drivers_dated_since(
        &self,
        since: Value,
        counts: &impl Fn(usize) -> bool,
    ) -> bool {
        let dated = |port: &str, index: usize, node: usize| {
            counts(node)
                && self
                    .context
                    .other_digital_drivers(port, index)
                    .is_some_and(|(_, time)| time >= since)
        };
        self.ports
            .iter()
            .zip(self.connections.iter())
            .filter(|(port, _)| port.direction == super::PortDirection::InOut)
            .any(|(port, connection)| match connection {
                PortConnection::Digital(node) | PortConnection::DigitalInverted(node) => {
                    dated(&port.name, 0, *node)
                }
                PortConnection::DigitalVector(nodes) => nodes
                    .iter()
                    .enumerate()
                    .any(|(index, node)| dated(&port.name, index, *node)),
                PortConnection::DigitalVectorMapped(nodes) => nodes
                    .iter()
                    .enumerate()
                    .any(|(index, connection)| dated(&port.name, index, connection.node)),
                _ => false,
            })
    }

    #[cfg(any(feature = "veriloga", test))]
    #[doc(hidden)]
    pub fn observe_other_digital_drivers(
        &mut self,
        port_name: &str,
        index: usize,
        value: DigitalValue,
        time: Value,
    ) -> bool {
        let connection = self
            .port_indices
            .get(port_name)
            .and_then(|&port| self.connections.get(port));
        let inverted = match connection {
            Some(PortConnection::DigitalInverted(_)) => true,
            Some(PortConnection::DigitalVectorMapped(nodes)) => nodes[index].inverted,
            _ => false,
        };
        let changed = self.context.set_other_digital_drivers(
            port_name,
            index,
            if inverted { value.invert() } else { value },
            time,
        );
        if changed {
            self.mark_event_inputs_dirty();
        }
        changed
    }

    /// Update inputs and attach finite-output analog transition metadata from
    /// upstream XSPICE instances.
    #[doc(hidden)]
    pub fn update_inputs_with_analog_transitions(
        &mut self,
        solution: &[Value],
        num_nodes: usize,
        events: XspiceEventInputs<'_>,
        current_source_values: &[Value],
        analog_transitions: &AnalogTransitionMap,
    ) -> CmResult<()> {
        let XspiceEventInputs {
            digital_values,
            digital_event_times,
            event_total_loads,
            real_values,
            real_event_times,
        } = events;
        if self.solution_num_nodes != num_nodes {
            self.port_context_solution_num_nodes = None;
            self.solution_num_nodes = num_nodes;
        }

        fn node_voltage(solution: &[Value], node: usize) -> Value {
            if node == 0 {
                0.0
            } else {
                solution.get(node - 1).copied().unwrap_or(0.0)
            }
        }

        fn branch_current(solution: &[Value], num_nodes: usize, branch_ordinal: usize) -> Value {
            branch_ordinal
                .checked_sub(1)
                .and_then(|branch_index| solution.get(num_nodes + branch_index))
                .copied()
                .unwrap_or(0.0)
        }

        let ports = &self.ports;
        // The loads change only when the circuit's instances or this
        // instance's connections do; see `super::EventLoads`.
        let copy_loads = self.context.event_loads_revision() != event_total_loads.revision();

        for (i, port) in ports.iter().enumerate() {
            if copy_loads {
                set_context_event_total_load(
                    &mut self.context,
                    &port.name,
                    &self.connections[i],
                    event_total_loads,
                )?;
            }

            if port.direction != super::PortDirection::In
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }

            match &self.connections[i] {
                PortConnection::Analog(node) => {
                    let v = node_voltage(solution, *node);
                    self.context.set_input_analog(&port.name, v);
                }
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg } => {
                    self.context.set_input_analog(
                        &port.name,
                        node_voltage(solution, *pos) - node_voltage(solution, *neg),
                    );
                }
                PortConnection::CurrentProbe { branch_ordinal, .. }
                | PortConnection::BranchCurrent { branch_ordinal } => {
                    self.context.set_input_analog(
                        &port.name,
                        branch_current(solution, num_nodes, *branch_ordinal),
                    );
                }
                PortConnection::Hybrid { branch_ordinal, .. } => {
                    self.context.set_input_analog(
                        &port.name,
                        branch_current(solution, num_nodes, *branch_ordinal),
                    );
                }
                PortConnection::CurrentOutput { .. } => {}
                PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    self.context.set_input_analog(
                        &port.name,
                        branch_current(solution, num_nodes, *branch_ordinal),
                    );
                }
                PortConnection::NamedBranchCurrent {
                    branch_ordinal: None,
                    ..
                } => {
                    self.context.set_input_analog(&port.name, 0.0);
                }
                PortConnection::NamedCurrentSource { source_index, .. } => {
                    self.context.set_input_analog(
                        &port.name,
                        current_source_values
                            .get(*source_index)
                            .copied()
                            .unwrap_or(0.0),
                    );
                }
                PortConnection::Digital(node) => {
                    let val = digital_values.get(node).copied().unwrap_or_default();
                    self.context.set_input_digital(&port.name, val);
                    if let Some(time) = digital_event_times.get(node).copied() {
                        self.context.set_input_digital_event_time(&port.name, time);
                    }
                }
                PortConnection::DigitalInverted(node) => {
                    let val = digital_values
                        .get(node)
                        .copied()
                        .unwrap_or_default()
                        .invert();
                    self.context.set_input_digital(&port.name, val);
                    if let Some(time) = digital_event_times.get(node).copied() {
                        self.context.set_input_digital_event_time(&port.name, time);
                    }
                }
                PortConnection::Real(node) => {
                    let value = real_values.get(node).copied().unwrap_or(0.0);
                    self.context.set_input_real(&port.name, value);
                    if let Some(time) = real_event_times.get(node).copied() {
                        self.context.set_input_real_event_time(&port.name, time);
                    }
                }
                PortConnection::AnalogVector(nodes) => {
                    self.context.set_input_analog_vector_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| AnalogValue::new(node_voltage(solution, nodes[index])),
                    )?;
                    self.context.set_input_analog_vector_transitions_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| analog_transitions.get(&(nodes[index], 0)).copied(),
                    )?;
                }
                PortConnection::TypedAnalogVector(elements) => {
                    self.context.set_input_analog_vector_from_fn(
                        &port.name,
                        elements.len(),
                        |index| {
                            AnalogValue::new(elements[index].value_from_solution(
                                solution,
                                num_nodes,
                                current_source_values,
                            ))
                        },
                    )?;
                    self.context.set_input_analog_vector_transitions_from_fn(
                        &port.name,
                        elements.len(),
                        |index| {
                            elements[index]
                                .primary_node()
                                .and_then(|node| analog_transitions.get(&(node, 0)).copied())
                        },
                    )?;
                }
                PortConnection::DigitalVector(nodes) => {
                    self.context.set_input_digital_vector_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| {
                            digital_values
                                .get(&nodes[index])
                                .copied()
                                .unwrap_or_default()
                        },
                    )?;
                    self.context.set_input_digital_vector_event_times_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| digital_event_times.get(&nodes[index]).copied(),
                    )?;
                }
                PortConnection::DigitalVectorMapped(nodes) => {
                    self.context.set_input_digital_vector_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| nodes[index].input_value(digital_values),
                    )?;
                    self.context.set_input_digital_vector_event_times_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| digital_event_times.get(&nodes[index].node).copied(),
                    )?;
                }
                PortConnection::RealVector(nodes) => {
                    self.context.set_input_real_vector_from_fn(
                        &port.name,
                        nodes.len(),
                        |index| real_values.get(&nodes[index]).copied().unwrap_or(0.0),
                    )?;
                }
                PortConnection::Null => {}
            }
        }
        if copy_loads {
            self.context
                .set_event_loads_revision(event_total_loads.revision());
        }
        Ok(())
    }

    /// Whether a trial evaluation of this instance needs its last iterate
    /// ([`super::CodeModel::limits_output_rate`]).
    #[inline]
    pub(crate) fn limits_output_rate(&self) -> bool {
        self.limits_output_rate
    }

    /// See [`CmContext::rate_limit_iterates_mut`].
    pub(crate) fn rate_limit_iterates_mut(&mut self) -> &mut Option<super::LentRateLimitIterates> {
        self.context.rate_limit_iterates_mut()
    }

    /// Evaluate the code model
    ///
    /// # Arguments
    /// * `time` - Current simulation time
    /// * `timestep` - Current timestep
    /// * `analysis` - Type of analysis
    /// * `phase` - Rollback/commit phase of this evaluation
    pub fn evaluate(
        &mut self,
        time: Value,
        timestep: Value,
        analysis: AnalysisType,
        phase: EvaluationPhase,
    ) -> CmResult<()> {
        self.evaluate_with_recovery(
            time,
            timestep,
            analysis,
            phase,
            EvaluationRecovery::Instance,
        )
    }

    /// [`Self::evaluate`], with `recovery` naming who puts the context back
    /// when the model fails.
    pub(crate) fn evaluate_with_recovery(
        &mut self,
        time: Value,
        timestep: Value,
        analysis: AnalysisType,
        phase: EvaluationPhase,
        recovery: EvaluationRecovery,
    ) -> CmResult<()> {
        if phase == EvaluationPhase::CircuitTrial && recovery == EvaluationRecovery::Instance {
            return Err(CmError::EvaluationError(
                "a circuit trial must be evaluated by the circuit that restores it".into(),
            ));
        }
        self.context.clear_stamps();
        self.refresh_port_context_bindings();
        self.context.time = time;
        self.context.timestep = timestep;
        self.context.analysis = analysis;
        self.context.set_evaluation_phase(phase);
        self.context.call_type = match analysis {
            AnalysisType::DcOp | AnalysisType::DcSweep => CallType::DcAnalysis,
            AnalysisType::Ac => CallType::AcAnalysis,
            AnalysisType::Transient => CallType::TransientAnalysis,
            _ => CallType::DcAnalysis,
        };

        let track_event_input_signature = self.should_track_event_input_signature(analysis);
        if track_event_input_signature {
            self.refresh_event_input_signature();
            if self.last_event_input_signature.as_deref()
                == Some(self.event_input_signature_scratch.as_slice())
            {
                // Observed, not assumed: the recorded signature still
                // describes the inputs, so a dispatcher may skip this
                // instance until an event reaches one of its input nets.
                self.event_inputs_dirty = false;
                return Ok(());
            }
        }

        if self.runs_probe_on_live_instance(analysis, phase) {
            return self.evaluate_output_only_probe();
        }

        let context_before_evaluate =
            (recovery == EvaluationRecovery::Instance).then(|| self.context.clone());
        match catch_unwind(AssertUnwindSafe(|| self.model.evaluate(&mut self.context))) {
            Ok(Ok(())) => {
                if track_event_input_signature && phase != EvaluationPhase::RollbackableProbe {
                    // Reuse the recorded signature's buffer.
                    match &mut self.last_event_input_signature {
                        Some(last) => last.clone_from(&self.event_input_signature_scratch),
                        None => {
                            self.last_event_input_signature =
                                Some(self.event_input_signature_scratch.clone());
                        }
                    }
                    self.event_inputs_dirty = false;
                }
                Ok(())
            }
            Ok(Err(err)) => {
                if let Some(context) = context_before_evaluate {
                    self.context = context;
                }
                self.port_context_solution_num_nodes = None;
                Err(err)
            }
            Err(payload) => {
                if let Some(context) = context_before_evaluate {
                    self.context = context;
                }
                Err(self.model_panic_error("evaluation", payload))
            }
        }
    }

    /// Whether an evaluation in `phase` may run on this live instance rather
    /// than on a copy a rollback discards: a transient probe of a model that
    /// declares [`super::CodeModel::probe_writes_only_outputs`]. Such a probe
    /// leaves nothing the next evaluation of the instance does not overwrite,
    /// so the circuit's probe image need not hold the instance at all.
    #[inline]
    pub(crate) fn runs_probe_on_live_instance(
        &self,
        analysis: AnalysisType,
        phase: EvaluationPhase,
    ) -> bool {
        self.probe_writes_only_outputs
            && analysis == AnalysisType::Transient
            && phase == EvaluationPhase::RollbackableProbe
    }

    /// Whether this instance's transient probes run on the live instance; see
    /// [`Self::runs_probe_on_live_instance`].
    #[inline]
    #[doc(hidden)]
    pub fn probes_on_live_instance(&self) -> bool {
        self.probe_writes_only_outputs
    }

    /// [`super::CodeModel::candidate_event_time`] for the transient candidate
    /// at `candidate`, when this instance's last probe was of it.
    #[doc(hidden)]
    pub fn candidate_event_time(&self, candidate: Value) -> Option<Value> {
        (self.probe_writes_only_outputs && self.context.time == candidate)
            .then(|| self.model.candidate_event_time(&self.context))
            .flatten()
    }

    /// The model call of [`Self::evaluate`] for a probe that writes only its
    /// outputs. A failing call puts back the outputs and drops the stamps it
    /// queued, which by the model's declaration is the whole of what it could
    /// have written; the full-context backup an ordinary evaluation takes
    /// would restore the same image at the cost of copying every part of the
    /// context.
    fn evaluate_output_only_probe(&mut self) -> CmResult<()> {
        let outputs_before_evaluate = self.context.capture_outputs();
        #[cfg(debug_assertions)]
        let context_before_evaluate = self.context.clone();
        let result = catch_unwind(AssertUnwindSafe(|| self.model.evaluate(&mut self.context)));
        #[cfg(debug_assertions)]
        self.context
            .debug_assert_only_outputs_written(&context_before_evaluate, self.model.name());
        match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                self.context.restore_outputs(outputs_before_evaluate);
                self.context.clear_stamps();
                self.port_context_solution_num_nodes = None;
                Err(err)
            }
            Err(payload) => {
                self.context.restore_outputs(outputs_before_evaluate);
                self.context.clear_stamps();
                Err(self.model_panic_error("evaluation", payload))
            }
        }
    }

    fn should_track_event_input_signature(&self, analysis: AnalysisType) -> bool {
        analysis == AnalysisType::Transient && self.model.can_skip_unchanged_event_inputs()
    }

    /// Whether a dispatcher may skip this instance while its input nets are
    /// quiet, instead of relying on the signature check inside
    /// [`Self::evaluate`].
    ///
    /// Two conditions, both necessary:
    ///
    /// 1. The model declares [`CodeModel::can_skip_unchanged_event_inputs`].
    ///    Without it [`Self::evaluate`] would run the model body even for
    ///    identical inputs, so skipping would not be equivalent.
    /// 2. Every port is wired to an event net or to nothing. This rules out
    ///    an analog input, whose value can move with the MNA solution and is
    ///    *not* part of the event-input signature; and it rules out an analog
    ///    output, whose stamps and
    ///    [`Self::analog_output_transitions`] the caller would otherwise stop
    ///    collecting.
    ///
    /// Condition 2 is redundant for every model that opts into condition 1
    /// today — none of them declare an analog port — and it is kept so that a
    /// future opt-in cannot silently make the skip unsound.
    #[doc(hidden)]
    pub fn supports_event_dirty_dispatch(&self) -> bool {
        self.model.can_skip_unchanged_event_inputs() && self.has_only_event_connections()
    }

    /// Whether [`Self::collect_output_iterate`] can append anything but zeros:
    /// some driven port is not a digital or real event port. An event port's
    /// output entry is created with its event kind and no setter changes the
    /// kind of an existing entry, so it always reads as zero there.
    #[doc(hidden)]
    pub fn drives_continuous_outputs(&self) -> bool {
        self.ports.iter().any(|port| {
            matches!(
                port.direction,
                super::PortDirection::Out | super::PortDirection::InOut
            ) && !matches!(port.default_type, PortType::Digital | PortType::Real)
        })
    }

    /// The event outputs this instance drives: one per connected scalar
    /// digital or real output port, and one per element of a vector one.
    ///
    /// This is what ngspice counts as an output of the event-driven circuit
    /// (`EVToutput_insert`, xspice/evt/evttermi.c), and what bounds how many
    /// passes an event settle may take.
    #[doc(hidden)]
    pub fn event_output_count(&self) -> usize {
        self.ports
            .iter()
            .zip(self.connections.iter())
            .filter(|(port, _)| {
                matches!(
                    port.direction,
                    super::PortDirection::Out | super::PortDirection::InOut
                )
            })
            .map(|(_, connection)| match connection {
                PortConnection::Digital(_)
                | PortConnection::DigitalInverted(_)
                | PortConnection::Real(_) => 1,
                PortConnection::DigitalVector(nodes) | PortConnection::RealVector(nodes) => {
                    nodes.len()
                }
                PortConnection::DigitalVectorMapped(elements) => elements.len(),
                _ => 0,
            })
            .sum()
    }

    /// Whether the XSPICE matrix stamp can read anything from this instance
    /// besides explicitly queued stamps: it has an analog connection or an
    /// analog port. An instance with neither has no current probe, no analog
    /// output contribution and no terminal to stamp. Ports and connections
    /// are fixed at construction, which is where this is decided.
    #[inline]
    #[doc(hidden)]
    pub fn has_analog_stamp_surface(&self) -> bool {
        self.analog_stamp_surface
    }

    fn compute_analog_stamp_surface(ports: &[PortSpec], connections: &[PortConnection]) -> bool {
        !connections
            .iter()
            .all(PortConnection::is_event_or_null_connection)
            || ports.iter().any(|port| port.default_type.is_analog())
    }

    /// Event-only models can execute inside an interpolated analog interval.
    /// Models with a physical connection require a solved analog boundary.
    #[doc(hidden)]
    pub fn has_only_event_connections(&self) -> bool {
        self.connections
            .iter()
            .all(PortConnection::is_event_or_null_connection)
    }

    /// Visit every circuit net this instance reads event values from, with the
    /// kind of value the port reads from it.
    ///
    /// The walk matches the one the settle loop's dispatch filter performs,
    /// kind for kind, so a net-to-instance index built from this is exactly
    /// the inverse of that filter. The kind is carried rather than dropped
    /// because a digital drain and a real drain report separate touched-node
    /// lists: collapsing them into one index would wake an instance on a net
    /// number it reads a different kind of value from.
    #[doc(hidden)]
    pub fn for_each_event_input_net(&self, mut visit: impl FnMut(EventInputKind, usize)) {
        for (port, connection) in self.ports.iter().zip(self.connections.iter()) {
            if port.direction != super::PortDirection::In
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }
            match connection {
                PortConnection::Digital(node) | PortConnection::DigitalInverted(node) => {
                    visit(EventInputKind::Digital, *node);
                }
                PortConnection::Real(node) => visit(EventInputKind::Real, *node),
                PortConnection::DigitalVector(nodes) => {
                    nodes
                        .iter()
                        .for_each(|node| visit(EventInputKind::Digital, *node));
                }
                PortConnection::RealVector(nodes) => {
                    nodes
                        .iter()
                        .for_each(|node| visit(EventInputKind::Real, *node));
                }
                PortConnection::DigitalVectorMapped(nodes) => {
                    nodes
                        .iter()
                        .for_each(|connection| visit(EventInputKind::Digital, connection.node));
                }
                _ => {}
            }
        }
    }

    /// Enumerate the circuit nodes this instance reads a *voltage* from.
    ///
    /// The analog counterpart of [`Self::for_each_event_input_net`], and it
    /// answers the same question for the same reason: which instances can a
    /// change to this net have reached. Only node potentials are reported —
    /// branch currents, named sources and null connections are omitted —
    /// because the one writer that asks, the accepted step's voltage
    /// projection, writes node rows and nothing else.
    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn for_each_analog_input_net(&self, mut visit: impl FnMut(usize)) {
        fn typed_element(element: &AnalogInputConnection, visit: &mut impl FnMut(usize)) {
            match element {
                AnalogInputConnection::Node(node) => visit(*node),
                AnalogInputConnection::Differential(pos, neg)
                | AnalogInputConnection::VoltageOutput { pos, neg } => {
                    visit(*pos);
                    visit(*neg);
                }
                _ => {}
            }
        }

        for (port, connection) in self.ports.iter().zip(self.connections.iter()) {
            if port.direction != super::PortDirection::In
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }
            match connection {
                PortConnection::Analog(node) => visit(*node),
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg } => {
                    visit(*pos);
                    visit(*neg);
                }
                PortConnection::AnalogVector(nodes) => nodes.iter().for_each(|node| visit(*node)),
                PortConnection::TypedAnalogVector(elements) => elements
                    .iter()
                    .for_each(|element| typed_element(element, &mut visit)),
                _ => {}
            }
        }
    }

    /// Enumerate original digital output identities, including vector element
    /// indices and inverted connections. Inversion belongs to schedule_events;
    /// an observer or an input alias is never an additional driver.
    #[doc(hidden)]
    pub fn for_each_digital_output_driver(
        &self,
        visit: impl FnMut(super::event_scheduler::EventTarget),
    ) {
        self.for_each_typed_event_output_driver(false, visit);
    }

    #[doc(hidden)]
    pub fn for_each_real_output_driver(
        &self,
        visit: impl FnMut(super::event_scheduler::EventTarget),
    ) {
        self.for_each_typed_event_output_driver(true, visit);
    }

    fn for_each_typed_event_output_driver(
        &self,
        real: bool,
        mut visit: impl FnMut(super::event_scheduler::EventTarget),
    ) {
        for (port, connection) in self.ports.iter().zip(&self.connections) {
            if !matches!(
                port.direction,
                super::PortDirection::Out | super::PortDirection::InOut
            ) || !(if real {
                matches!(
                    connection,
                    PortConnection::Real(_) | PortConnection::RealVector(_)
                )
            } else {
                matches!(
                    connection,
                    PortConnection::Digital(_)
                        | PortConnection::DigitalInverted(_)
                        | PortConnection::DigitalVector(_)
                        | PortConnection::DigitalVectorMapped(_)
                )
            }) {
                continue;
            }
            for_each_event_connection_node(connection, |driver_index, node_id| {
                visit(super::event_scheduler::EventTarget {
                    node_id,
                    instance: self.name.clone(),
                    port_name: port.name.clone(),
                    driver_index,
                });
            });
        }
    }

    /// Whether an event has reached an input net since the recorded
    /// event-input signature was last confirmed.
    #[inline]
    #[doc(hidden)]
    pub fn event_inputs_dirty(&self) -> bool {
        self.event_inputs_dirty
    }

    /// Record that an event reached one of this instance's input nets.
    #[inline]
    #[doc(hidden)]
    pub fn mark_event_inputs_dirty(&mut self) {
        self.event_inputs_dirty = true;
    }

    /// Debug-build check that a skipped instance really was quiet.
    ///
    /// The dispatcher skips an instance on the strength of a claim — that no
    /// event reached its input nets, so the recorded event-input signature
    /// still describes them. This re-derives the signature the expensive way
    /// and panics if the claim was false, which is what a net missing from the
    /// sensitivity map would look like. Compiled out of release builds; in
    /// debug builds every deck in the suite exercises it.
    #[cfg(debug_assertions)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn debug_assert_event_inputs_quiet(
        &self,
        solution: &[Value],
        num_nodes: usize,
        events: XspiceEventInputs<'_>,
        current_source_values: &[Value],
        analog_transitions: &AnalogTransitionMap,
        analysis: AnalysisType,
    ) {
        let XspiceEventInputs {
            digital_values,
            digital_event_times,
            event_total_loads,
            real_values,
            real_event_times,
        } = events;
        if !self.should_track_event_input_signature(analysis) {
            return;
        }
        // Before the first evaluation there is no recorded signature, and the
        // dispatcher does not skip on one either.
        if self.last_event_input_signature.is_none() {
            return;
        }
        // Rebuilding the signature is itself a write, and the instance this
        // runs on is one the dispatch just declined to touch — the whole point
        // of the skip is that it stays shared with the rollback snapshot. So
        // the check takes its own copy, which also makes it what an assertion
        // should be: an observation that cannot perturb what it observes.
        let mut probe = self.clone();
        if probe
            .update_inputs_with_analog_transitions(
                solution,
                num_nodes,
                XspiceEventInputs {
                    digital_values,
                    digital_event_times,
                    event_total_loads,
                    real_values,
                    real_event_times,
                },
                current_source_values,
                analog_transitions,
            )
            .is_err()
        {
            return;
        }
        probe.refresh_event_input_signature();
        assert_eq!(
            probe.last_event_input_signature.as_deref(),
            Some(probe.event_input_signature_scratch.as_slice()),
            "code-model dispatch skipped {} ({}) as quiet, but its event inputs moved; \
             the net-to-instance sensitivity map is missing one of its input nets",
            self.name,
            self.model.name(),
        );
    }

    fn refresh_event_input_signature(&mut self) {
        self.event_input_signature_scratch.clear();
        for (port, connection) in self.ports.iter().zip(self.connections.iter()) {
            if port.direction != super::PortDirection::In
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }

            if port.direction == super::PortDirection::InOut {
                let width = match connection {
                    PortConnection::Digital(_) | PortConnection::DigitalInverted(_) => 1,
                    PortConnection::DigitalVector(nodes) => nodes.len(),
                    PortConnection::DigitalVectorMapped(nodes) => nodes.len(),
                    _ => 0,
                };
                for index in 0..width {
                    if let Some((value, time)) =
                        self.context.other_digital_drivers(&port.name, index)
                    {
                        self.event_input_signature_scratch
                            .push(EventInputSignatureEntry {
                                event_time: Some(time),
                                value: EventInputSignatureValue::Digital(value),
                            });
                    }
                }
            }

            match connection {
                PortConnection::Digital(_) | PortConnection::DigitalInverted(_) => {
                    self.event_input_signature_scratch
                        .push(EventInputSignatureEntry {
                            event_time: self.context.input_digital_event_time(&port.name),
                            value: EventInputSignatureValue::Digital(
                                self.context.input_digital(&port.name).unwrap_or_default(),
                            ),
                        });
                }
                PortConnection::DigitalVector(nodes) => {
                    let values = self.context.input_digital_vector_values(&port.name);
                    for index in 0..nodes.len() {
                        self.event_input_signature_scratch
                            .push(EventInputSignatureEntry {
                                event_time: self
                                    .context
                                    .input_digital_vector_event_time(&port.name, index),
                                value: EventInputSignatureValue::Digital(
                                    values
                                        .and_then(|values| values.get(index))
                                        .copied()
                                        .unwrap_or_default(),
                                ),
                            });
                    }
                }
                PortConnection::DigitalVectorMapped(nodes) => {
                    let values = self.context.input_digital_vector_values(&port.name);
                    for index in 0..nodes.len() {
                        self.event_input_signature_scratch
                            .push(EventInputSignatureEntry {
                                event_time: self
                                    .context
                                    .input_digital_vector_event_time(&port.name, index),
                                value: EventInputSignatureValue::Digital(
                                    values
                                        .and_then(|values| values.get(index))
                                        .copied()
                                        .unwrap_or_default(),
                                ),
                            });
                    }
                }
                PortConnection::Real(_) => {
                    self.event_input_signature_scratch
                        .push(EventInputSignatureEntry {
                            event_time: self.context.input_real_event_time(&port.name),
                            value: EventInputSignatureValue::Real(
                                self.context.input_real(&port.name).unwrap_or(0.0).to_bits(),
                            ),
                        });
                }
                PortConnection::RealVector(nodes) => {
                    let values = self.context.input_real_vector_values(&port.name);
                    for index in 0..nodes.len() {
                        self.event_input_signature_scratch
                            .push(EventInputSignatureEntry {
                                event_time: None,
                                value: EventInputSignatureValue::Real(
                                    values
                                        .and_then(|values| values.get(index))
                                        .copied()
                                        .unwrap_or(0.0)
                                        .to_bits(),
                                ),
                            });
                    }
                }
                _ => {}
            }
        }
    }

    fn refresh_port_context_bindings(&mut self) {
        if self.port_context_solution_num_nodes == Some(self.solution_num_nodes) {
            return;
        }

        self.context.clear_port_nodes();
        for (port, connection) in self.ports.iter().zip(self.connections.iter()) {
            match connection {
                PortConnection::Analog(node) => {
                    self.context.set_port_node(&port.name, *node);
                }
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg } => {
                    self.context.set_port_terminals(&port.name, *pos, *neg);
                }
                PortConnection::CurrentProbe {
                    pos,
                    neg,
                    branch_ordinal,
                } => {
                    self.context.set_port_terminals(&port.name, *pos, *neg);
                    self.context.set_port_control_column(
                        &port.name,
                        self.solution_num_nodes + *branch_ordinal - 1,
                    );
                }
                PortConnection::Hybrid {
                    pos,
                    neg,
                    branch_ordinal,
                } => {
                    self.context.set_port_terminals(&port.name, *pos, *neg);
                    self.context.set_port_control_column(
                        &port.name,
                        self.solution_num_nodes + *branch_ordinal - 1,
                    );
                }
                PortConnection::BranchCurrent { branch_ordinal } => {
                    self.context.set_port_control_column(
                        &port.name,
                        self.solution_num_nodes + *branch_ordinal - 1,
                    );
                }
                PortConnection::NamedBranchCurrent {
                    branch_ordinal: Some(branch_ordinal),
                    ..
                } => {
                    self.context.set_port_control_column(
                        &port.name,
                        self.solution_num_nodes + *branch_ordinal - 1,
                    );
                }
                PortConnection::CurrentOutput { pos, neg } => {
                    self.context.set_port_terminals(&port.name, *pos, *neg);
                }
                PortConnection::AnalogVector(nodes) => {
                    self.context.set_port_vector_terminals(
                        &port.name,
                        nodes.iter().copied().map(|node| (node, 0)).collect(),
                    );
                }
                PortConnection::TypedAnalogVector(elements) => {
                    self.context.set_port_vector_terminals(
                        &port.name,
                        elements
                            .iter()
                            .map(|element| match element {
                                AnalogInputConnection::Node(node) => (*node, 0),
                                AnalogInputConnection::Differential(pos, neg)
                                | AnalogInputConnection::VoltageOutput { pos, neg }
                                | AnalogInputConnection::CurrentOutput { pos, neg }
                                | AnalogInputConnection::CurrentProbe { pos, neg, .. }
                                | AnalogInputConnection::Hybrid { pos, neg, .. } => (*pos, *neg),
                                _ => (0, 0),
                            })
                            .collect(),
                    );
                }
                _ => {}
            }
        }

        self.port_context_solution_num_nodes = Some(self.solution_num_nodes);
    }

    /// Get output value for stamping
    pub fn output(&self, port_name: &str) -> Value {
        self.context.output(port_name)
    }

    /// Get vector output values for stamping.
    pub fn output_vector(&self, port_name: &str) -> Vec<Value> {
        self.context.output_vector(port_name)
    }

    /// Get the last analog input value supplied to a port.
    pub fn analog_input_value(&self, port_name: &str) -> Value {
        self.context.input(port_name)
    }

    /// Get one element from the last analog vector input supplied to a port.
    pub fn analog_vector_input_value(&self, port_name: &str, index: usize) -> Value {
        self.context
            .input_analog_vector_values(port_name)
            .and_then(|values| values.get(index))
            .map(|value| value.value)
            .unwrap_or(0.0)
    }

    /// Get model-provided control partials for a voltage output port.
    pub fn output_input_partials(&self, output_port: &str) -> Vec<(String, Value)> {
        self.model.output_input_partials(&self.context, output_port)
    }

    pub(crate) fn voltage_output_released(&self, output_port: &str) -> bool {
        self.model
            .voltage_output_released(&self.context, output_port)
    }

    /// Complete model equations for continuous-time natural-pole extraction.
    pub fn small_signal_descriptor(&self) -> CmResult<super::XspiceSmallSignalDescriptor> {
        self.model.small_signal_descriptor(&self.context)
    }

    /// Get model-provided complex AC control partials for an analog output.
    pub fn output_input_ac_partials(
        &self,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, crate::Complex64)> {
        self.model
            .output_input_ac_partials(&self.context, output_port, frequency)
    }

    /// Get model-provided vector control partials for a voltage output port.
    pub fn output_input_vector_partials(&self, output_port: &str) -> Vec<(String, usize, Value)> {
        self.model
            .output_input_vector_partials(&self.context, output_port)
    }

    /// Get model-provided complex AC vector control partials for an analog output.
    pub fn output_input_vector_ac_partials(
        &self,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, usize, crate::Complex64)> {
        self.model
            .output_input_vector_ac_partials(&self.context, output_port, frequency)
    }

    /// Get model-provided scalar control partials for one vector output
    /// element.
    pub fn output_vector_input_partials(
        &self,
        output_port: &str,
        output_index: usize,
    ) -> Vec<(String, Value)> {
        self.model
            .output_vector_input_partials(&self.context, output_port, output_index)
    }

    /// Get model-provided complex AC scalar control partials for one vector
    /// output element.
    pub fn output_vector_input_ac_partials(
        &self,
        output_port: &str,
        output_index: usize,
        frequency: Value,
    ) -> Vec<(String, crate::Complex64)> {
        self.model.output_vector_input_ac_partials(
            &self.context,
            output_port,
            output_index,
            frequency,
        )
    }

    /// Get model-provided vector control partials for one vector output
    /// element.
    pub fn output_vector_input_vector_partials(
        &self,
        output_port: &str,
        output_index: usize,
    ) -> Vec<(String, usize, Value)> {
        self.model
            .output_vector_input_vector_partials(&self.context, output_port, output_index)
    }

    /// Get model-provided complex AC vector control partials for one vector
    /// output element.
    pub fn output_vector_input_vector_ac_partials(
        &self,
        output_port: &str,
        output_index: usize,
        frequency: Value,
    ) -> Vec<(String, usize, crate::Complex64)> {
        self.model.output_vector_input_vector_ac_partials(
            &self.context,
            output_port,
            output_index,
            frequency,
        )
    }

    /// Absolute transient breakpoints contributed by this code model.
    #[doc(hidden)]
    pub fn transient_breakpoints(&self) -> CmResult<Vec<Value>> {
        self.model.transient_breakpoints(&self.context)
    }

    /// Zero-based circuit node indices for voltage outputs that should not
    /// participate in generic transient voltage LTE control.
    pub fn transient_voltage_lte_excluded_nodes(&self) -> Vec<usize> {
        let mut nodes = Vec::new();
        for (port_idx, port) in self.ports.iter().enumerate() {
            if !matches!(
                port.direction,
                super::PortDirection::Out | super::PortDirection::InOut
            ) || !port.default_type.is_analog()
                || !self
                    .model
                    .excludes_output_from_transient_voltage_lte(&port.name)
            {
                continue;
            }

            match self.connections.get(port_idx) {
                Some(PortConnection::Analog(node)) => {
                    push_non_ground_node_index(&mut nodes, *node);
                }
                Some(
                    PortConnection::Differential(pos, neg)
                    | PortConnection::VoltageOutput { pos, neg },
                )
                | Some(PortConnection::CurrentOutput { pos, neg })
                | Some(PortConnection::Hybrid { pos, neg, .. }) => {
                    push_non_ground_node_index(&mut nodes, *pos);
                    push_non_ground_node_index(&mut nodes, *neg);
                }
                Some(PortConnection::AnalogVector(output_nodes)) => {
                    for node in output_nodes {
                        push_non_ground_node_index(&mut nodes, *node);
                    }
                }
                Some(PortConnection::TypedAnalogVector(elements)) => {
                    for element in elements {
                        match element {
                            AnalogInputConnection::Node(node) => {
                                push_non_ground_node_index(&mut nodes, *node);
                            }
                            AnalogInputConnection::Differential(pos, neg)
                            | AnalogInputConnection::VoltageOutput { pos, neg }
                            | AnalogInputConnection::CurrentOutput { pos, neg }
                            | AnalogInputConnection::Hybrid { pos, neg, .. } => {
                                push_non_ground_node_index(&mut nodes, *pos);
                                push_non_ground_node_index(&mut nodes, *neg);
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        nodes
    }

    /// Stamp the instance into the circuit matrix
    ///
    /// # Arguments
    /// * `matrix_add` - Callback to add conductance at (row, col)
    /// * `rhs_add` - Callback to add current/voltage to RHS at node
    pub fn stamp<M, R>(&mut self, mut matrix_add: M, mut rhs_add: R)
    where
        M: FnMut(usize, usize, Value),
        R: FnMut(usize, Value),
    {
        fn current_output_self_conductance(port: &PortSpec, conductance: Value) -> Value {
            match port.default_type {
                PortType::Current
                | PortType::DifferentialCurrent
                | PortType::Conductance
                | PortType::DifferentialConductance => conductance,
                _ => 0.0,
            }
        }

        fn stamp_current_output<M, R>(
            matrix_add: &mut M,
            rhs_add: &mut R,
            pos: usize,
            neg: usize,
            conductance: Value,
            current: Value,
        ) where
            M: FnMut(usize, usize, Value),
            R: FnMut(usize, Value),
        {
            if pos > 0 {
                let pos_row = pos - 1;
                matrix_add(pos_row, pos_row, conductance);
                if neg > 0 {
                    matrix_add(pos_row, neg - 1, -conductance);
                }
                rhs_add(pos_row, -current);
            }
            if neg > 0 {
                let neg_row = neg - 1;
                if pos > 0 {
                    matrix_add(neg_row, pos - 1, -conductance);
                }
                matrix_add(neg_row, neg_row, conductance);
                rhs_add(neg_row, current);
            }
        }

        fn stamp_voltage_output<M, R>(
            matrix_add: &mut M,
            rhs_add: &mut R,
            branch_row: usize,
            pos: usize,
            neg: usize,
            value: Value,
        ) where
            M: FnMut(usize, usize, Value),
            R: FnMut(usize, Value),
        {
            if pos > 0 {
                let pos_row = pos - 1;
                matrix_add(branch_row, pos_row, 1.0);
                matrix_add(pos_row, branch_row, 1.0);
            }
            if neg > 0 {
                let neg_row = neg - 1;
                matrix_add(branch_row, neg_row, -1.0);
                matrix_add(neg_row, branch_row, -1.0);
            }
            rhs_add(branch_row, value);
        }

        let ports = &self.ports;

        for (i, port) in ports.iter().enumerate() {
            if port.direction != super::PortDirection::Out
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }

            let Some((conductance, value)) = self.get_analog_contribution(i) else {
                continue;
            };
            if let Some(branch) = self.branch_ordinal_at(i)
                && self.solution_num_nodes > 0
                && self.voltage_output_released(&port.name)
            {
                let row = self.solution_num_nodes + branch - 1;
                matrix_add(row, row, 1.0);
                continue;
            }

            match (
                self.connections[i].output_type(port.default_type),
                &self.connections[i],
            ) {
                (
                    PortType::Voltage | PortType::DifferentialVoltage,
                    PortConnection::Analog(node),
                ) => {
                    if let Some(branch_ordinal) = self.branch_ordinal_at(i)
                        && self.solution_num_nodes > 0
                    {
                        let branch_row = self.solution_num_nodes + branch_ordinal - 1;
                        stamp_voltage_output(
                            &mut matrix_add,
                            &mut rhs_add,
                            branch_row,
                            *node,
                            0,
                            value,
                        );
                    }
                }
                (
                    PortType::Voltage | PortType::DifferentialVoltage,
                    PortConnection::Differential(pos, neg)
                    | PortConnection::VoltageOutput { pos, neg },
                )
                | (
                    PortType::Voltage
                    | PortType::DifferentialVoltage
                    | PortType::Hybrid
                    | PortType::DifferentialHybrid,
                    PortConnection::Hybrid { pos, neg, .. },
                ) => {
                    if let Some(branch_ordinal) = self.branch_ordinal_at(i)
                        && self.solution_num_nodes > 0
                    {
                        let branch_row = self.solution_num_nodes + branch_ordinal - 1;
                        stamp_voltage_output(
                            &mut matrix_add,
                            &mut rhs_add,
                            branch_row,
                            *pos,
                            *neg,
                            value,
                        );
                    }
                }
                (
                    PortType::Current
                    | PortType::DifferentialCurrent
                    | PortType::Conductance
                    | PortType::DifferentialConductance,
                    PortConnection::Analog(node),
                ) => stamp_current_output(
                    &mut matrix_add,
                    &mut rhs_add,
                    *node,
                    0,
                    current_output_self_conductance(port, conductance),
                    value,
                ),
                (
                    PortType::Current
                    | PortType::DifferentialCurrent
                    | PortType::Conductance
                    | PortType::DifferentialConductance,
                    PortConnection::Differential(pos, neg)
                    | PortConnection::VoltageOutput { pos, neg }
                    | PortConnection::CurrentOutput { pos, neg },
                ) => stamp_current_output(
                    &mut matrix_add,
                    &mut rhs_add,
                    *pos,
                    *neg,
                    current_output_self_conductance(port, conductance),
                    value,
                ),
                _ => {}
            }
        }

        // Process any queued stamps from the model
        for (row, col, value) in self.context.drain_stamps() {
            matrix_add(row, col, value);
        }
        for (node, value) in self.context.drain_rhs() {
            rhs_add(node, value);
        }
    }

    /// Whether [`Self::drain_requested_breakpoints`] would yield anything.
    ///
    /// The breakpoint sweep visits every registered instance once per step, so
    /// it asks this before taking the mutable view that would copy a shared
    /// instance to drain an empty queue.
    #[inline]
    #[doc(hidden)]
    pub fn has_requested_breakpoints(&self) -> bool {
        self.context.has_requested_breakpoints()
    }

    /// Drain transient breakpoint requests while preserving context storage.
    #[doc(hidden)]
    pub fn drain_requested_breakpoints(&mut self) -> impl Iterator<Item = Value> + '_ {
        self.context.drain_requested_breakpoints()
    }

    /// Drain which of the breakpoint requests complete a zero-duration edge.
    #[doc(hidden)]
    pub fn drain_requested_edge_completions(&mut self) -> impl Iterator<Item = Value> + '_ {
        self.context.drain_requested_edge_completions()
    }

    /// Drain the temporary breakpoint requests, the instants to land on
    /// without restarting.
    #[doc(hidden)]
    pub fn drain_requested_landings(&mut self) -> impl Iterator<Item = Value> + '_ {
        self.context.drain_requested_landings()
    }

    /// Whether [`Self::schedule_events`] would place anything in the queue.
    ///
    /// The settle loop visits every dispatched instance and asks this before
    /// taking the mutable view that would copy a circuit event queue still
    /// shared with a rollback snapshot. An instance whose evaluation queued no
    /// output — which is most of them once a gate network is settling —
    /// contributes nothing to schedule.
    #[inline]
    #[doc(hidden)]
    pub fn has_pending_events(&self) -> bool {
        self.context.has_pending_events()
    }

    /// Process digital events scheduled by this instance
    #[doc(hidden)]
    pub fn schedule_events(&mut self, event_queue: &mut XspiceEventScheduler, current_time: Value) {
        let current_time = self.context.output_time_origin(current_time);
        let mut moved_keys = Vec::new();
        for PendingDigitalEvent {
            port_name,
            start_index,
            values,
            delay,
        } in self.context.drain_pending_events()
        {
            let Some(&port_idx) = self.port_indices.get(&port_name) else {
                continue;
            };
            let Some(connection) = self.connections.get(port_idx) else {
                continue;
            };

            match connection {
                PortConnection::Digital(node) => {
                    if let Some(value) = values.first().copied() {
                        event_queue.schedule_delayed(
                            current_time,
                            delay,
                            *node,
                            &port_name,
                            &self.name,
                            value,
                        );
                    }
                }
                PortConnection::DigitalInverted(node) => {
                    if let Some(value) = values.first().copied() {
                        event_queue.schedule_delayed(
                            current_time,
                            delay,
                            *node,
                            &port_name,
                            &self.name,
                            value.invert(),
                        );
                    }
                }
                PortConnection::DigitalVector(nodes) => {
                    for (offset, (node, value)) in
                        nodes.iter().skip(start_index).zip(values).enumerate()
                    {
                        event_queue.schedule_delayed_with_driver_index(
                            current_time,
                            delay,
                            *node,
                            &port_name,
                            &self.name,
                            start_index + offset,
                            value,
                        );
                    }
                }
                PortConnection::DigitalVectorMapped(nodes) => {
                    for (offset, (connection, value)) in
                        nodes.iter().skip(start_index).zip(values).enumerate()
                    {
                        event_queue.schedule_delayed_with_driver_index(
                            current_time,
                            delay,
                            connection.node,
                            &port_name,
                            &self.name,
                            start_index + offset,
                            connection.output_value(value),
                        );
                    }
                }
                _ => continue,
            }
            if let Some(moved) = event_queue.moved_output_key(current_time, delay) {
                moved_keys.push((port_name, moved));
            }
        }
        // An inertial output is next evaluated at the key its transition was
        // filed under, so that key is the time it must remember.
        for (port_name, (sum, key)) in moved_keys {
            self.context.date_inertial_output_at(&port_name, sum, key);
        }

        for PendingRealEvent {
            port_name,
            start_index,
            values,
            delay,
        } in self.context.drain_pending_real_events()
        {
            let Some(&port_idx) = self.port_indices.get(&port_name) else {
                continue;
            };
            let Some(connection) = self.connections.get(port_idx) else {
                continue;
            };

            match connection {
                PortConnection::Real(node) => {
                    if let Some(value) = values.first().copied() {
                        event_queue.schedule_real_delayed(
                            current_time,
                            delay,
                            *node,
                            &port_name,
                            &self.name,
                            value,
                        );
                    }
                }
                PortConnection::RealVector(nodes) => {
                    for (offset, (node, value)) in
                        nodes.iter().skip(start_index).zip(values).enumerate()
                    {
                        event_queue.schedule_real_delayed_with_driver_index(
                            current_time,
                            delay,
                            *node,
                            &port_name,
                            &self.name,
                            start_index + offset,
                            value,
                        );
                    }
                }
                _ => {}
            }
        }
    }

    /// Advance state for new timestep
    pub fn advance_state(&mut self) {
        self.context.advance_state();
    }

    /// Set simulation temperature
    pub fn set_temperature(&mut self, temp_k: Value) {
        self.context.temperature = temp_k;
    }

    /// Set ngspice-compatible transient ramp time in seconds.
    pub fn set_ramptime(&mut self, ramptime: Value) {
        self.context.set_ramptime(ramptime);
    }

    /// Set ngspice-compatible XSPICE digital delay policy.
    pub fn set_digital_delay_type(&mut self, digital_delay_type: Option<i64>) {
        self.context.set_digital_delay_type(digital_delay_type);
    }

    pub(crate) fn set_xyce_tff_step_sampling(&mut self, enabled: bool) {
        self.context.xyce_tff_step_sampling = enabled;
    }

    //=========================================================================
    // Circuit Integration Methods
    //=========================================================================

    /// Get port connections
    #[inline]
    pub fn connections(&self) -> &[PortConnection] {
        &self.connections
    }

    /// Return finite-output analog transition metadata keyed by the connected
    /// differential node pair.  The circuit evaluator uses this ephemeral
    /// map to make upstream legacy Y-device transitions visible to downstream
    /// analog code models during the same nonlinear evaluation.
    #[doc(hidden)]
    pub fn analog_output_transitions(&self) -> Vec<((usize, usize), AnalogTransition)> {
        let mut transitions = Vec::new();
        for (index, port) in self.ports.iter().enumerate() {
            if port.direction != super::PortDirection::Out
                && port.direction != super::PortDirection::InOut
            {
                continue;
            }
            let Some(transition) = self.context.output_analog_transition(&port.name) else {
                continue;
            };
            let Some(connection) = self.connections.get(index) else {
                continue;
            };
            match connection {
                PortConnection::Analog(node) => transitions.push(((*node, 0), transition)),
                PortConnection::Differential(pos, neg)
                | PortConnection::VoltageOutput { pos, neg }
                | PortConnection::CurrentOutput { pos, neg }
                | PortConnection::Hybrid { pos, neg, .. } => {
                    transitions.push(((*pos, *neg), transition));
                }
                _ => {}
            }
        }
        transitions
    }

    /// Zero-volt probe branches that must be stamped so current input ports
    /// expose branch current to the code model.
    pub fn current_probe_branches(&self) -> Vec<(usize, usize, usize)> {
        let mut probes = Vec::new();
        for connection in &self.connections {
            match connection {
                PortConnection::CurrentProbe {
                    pos,
                    neg,
                    branch_ordinal,
                } => probes.push((*pos, *neg, *branch_ordinal)),
                PortConnection::TypedAnalogVector(elements) => {
                    probes.extend(
                        elements
                            .iter()
                            .filter_map(AnalogInputConnection::current_probe),
                    );
                }
                _ => {}
            }
        }
        probes
    }

    /// Branch ordinal for one element of an analog vector control port.
    pub fn branch_vector_control_ordinal(&self, port_name: &str, index: usize) -> Option<usize> {
        let port_index = *self.port_indices.get(port_name)?;
        match self.connections.get(port_index)? {
            PortConnection::TypedAnalogVector(elements) => elements
                .get(index)
                .and_then(AnalogInputConnection::branch_ordinal),
            _ => None,
        }
    }

    /// Resolve `%vnam` inputs after branch-bearing elements and independent
    /// current sources have been allocated.
    pub fn resolve_branch_references(
        &mut self,
        mut branch_lookup: impl FnMut(&str) -> Option<usize>,
        mut current_source_lookup: impl FnMut(&str) -> Option<usize>,
    ) -> CmResult<()> {
        fn resolve_one(
            instance_name: &str,
            element: &mut AnalogInputConnection,
            branch_lookup: &mut impl FnMut(&str) -> Option<usize>,
            current_source_lookup: &mut impl FnMut(&str) -> Option<usize>,
        ) -> CmResult<()> {
            let AnalogInputConnection::NamedBranchCurrent {
                source_name,
                branch_ordinal,
            } = element
            else {
                return Ok(());
            };
            if branch_ordinal.is_some() {
                return Ok(());
            }
            if let Some(branch) = branch_lookup(source_name) {
                *branch_ordinal = Some(branch);
                return Ok(());
            }
            if let Some(source_index) = current_source_lookup(source_name) {
                *element = AnalogInputConnection::NamedCurrentSource {
                    source_name: source_name.clone(),
                    source_index,
                };
                return Ok(());
            }
            Err(CmError::InvalidPortConnection(format!(
                "code-model instance '{instance_name}' references unknown branch or current source '{source_name}'"
            )))
        }

        for connection in self.connections.iter_mut() {
            match connection {
                PortConnection::NamedBranchCurrent {
                    source_name,
                    branch_ordinal,
                } if branch_ordinal.is_none() => {
                    if let Some(branch) = branch_lookup(source_name) {
                        *branch_ordinal = Some(branch);
                    } else if let Some(source_index) = current_source_lookup(source_name) {
                        *connection = PortConnection::NamedCurrentSource {
                            source_name: source_name.clone(),
                            source_index,
                        };
                    } else {
                        return Err(CmError::InvalidPortConnection(format!(
                            "code-model instance '{}' references unknown branch or current source '{}'",
                            self.name, source_name
                        )));
                    }
                }
                PortConnection::TypedAnalogVector(elements) => {
                    for element in elements {
                        resolve_one(
                            &self.name,
                            element,
                            &mut branch_lookup,
                            &mut current_source_lookup,
                        )?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[cfg(feature = "veriloga")]
    #[doc(hidden)]
    pub fn rebind_event_node(&mut self, from: usize, to: usize) {
        let rebind = |node: &mut usize| {
            if *node == from {
                *node = to;
            }
        };
        // The context's port loads were looked up through the old nodes.
        self.context.set_event_loads_revision(0);
        for connection in self.connections.iter_mut() {
            match connection {
                PortConnection::Digital(node)
                | PortConnection::DigitalInverted(node)
                | PortConnection::Real(node) => rebind(node),
                PortConnection::DigitalVector(nodes) | PortConnection::RealVector(nodes) => {
                    nodes.iter_mut().for_each(rebind)
                }
                PortConnection::DigitalVectorMapped(nodes) => {
                    for connection in nodes {
                        rebind(&mut connection.node);
                    }
                }
                _ => {}
            }
        }
    }

    /// Set analog input value for a port
    ///
    /// Called by CircuitData::evaluate_xspice_with_analysis to provide node voltages.
    pub fn set_input_analog(&mut self, port_idx: usize, value: Value) {
        if let Some(port) = self.ports.get(port_idx) {
            self.context.set_input_analog(&port.name, value);
        }
    }

    #[doc(hidden)]
    pub fn for_each_analog_output(&self, mut visit: impl FnMut(&PortSpec, PortType, usize, usize)) {
        for (port, connection) in self.ports.iter().zip(&self.connections) {
            if port.direction != super::PortDirection::Out {
                continue;
            }
            let mut visit_selected = |kind, nodes: Option<(usize, usize)>| {
                if let Some((pos, neg)) = nodes {
                    visit(port, kind, pos, neg);
                }
            };
            match connection {
                PortConnection::AnalogVector(nodes) => {
                    for node in nodes {
                        visit_selected(port.default_type, Some((*node, 0)));
                    }
                }
                PortConnection::TypedAnalogVector(elements) => {
                    for element in elements {
                        visit_selected(
                            element.output_type(port.default_type),
                            element.output_nodes(),
                        );
                    }
                }
                _ => visit_selected(
                    connection.output_type(port.default_type),
                    connection.output_nodes(),
                ),
            }
        }
    }

    /// Assign an MNA branch ordinal to a voltage-type output port.
    pub fn set_output_branch(&mut self, port_idx: usize, branch_ordinal: usize) -> CmResult<()> {
        let ports = &self.ports;
        let Some(port) = ports.get(port_idx) else {
            return Err(CmError::Internal(format!(
                "Invalid port index {} for instance {}",
                port_idx, self.name
            )));
        };
        let is_output = port.direction == super::PortDirection::Out;
        let is_voltage_port = matches!(
            self.connections[port_idx].output_type(port.default_type),
            PortType::Voltage | PortType::DifferentialVoltage
        );
        if !is_output || port.is_vector || !is_voltage_port {
            return Err(CmError::Internal(format!(
                "Port '{}' on instance {} is not a voltage output",
                port.name, self.name
            )));
        }
        if port_idx >= self.output_branches.len() {
            return Err(CmError::Internal(format!(
                "Branch storage out of bounds for port {} on instance {}",
                port_idx, self.name
            )));
        }
        validate_branch_ordinal(&self.name, &port.name, branch_ordinal)?;
        self.output_branches[port_idx] = Some(branch_ordinal);
        Ok(())
    }

    /// Assign an MNA branch ordinal to one element of a voltage-type vector
    /// output port.
    pub fn set_output_vector_branch(
        &mut self,
        port_idx: usize,
        element_idx: usize,
        branch_ordinal: usize,
    ) -> CmResult<()> {
        let ports = &self.ports;
        let Some(port) = ports.get(port_idx) else {
            return Err(CmError::Internal(format!(
                "Invalid port index {} for instance {}",
                port_idx, self.name
            )));
        };
        let is_output = port.direction == super::PortDirection::Out;
        let selected_type = match &self.connections[port_idx] {
            PortConnection::TypedAnalogVector(elements) => elements
                .get(element_idx)
                .map(|element| element.output_type(port.default_type))
                .unwrap_or(port.default_type),
            _ => port.default_type,
        };
        let is_voltage_port = matches!(
            selected_type,
            PortType::Voltage | PortType::DifferentialVoltage
        );
        if !is_output || !port.is_vector || !is_voltage_port {
            return Err(CmError::Internal(format!(
                "Port '{}' on instance {} is not a voltage vector output",
                port.name, self.name
            )));
        }
        let width = self.context.port_width(&port.name);
        if element_idx >= width {
            return Err(CmError::Internal(format!(
                "Vector output element {} is out of bounds for port '{}' on instance {} with width {}",
                element_idx, port.name, self.name, width
            )));
        }
        validate_branch_ordinal(&self.name, &port.name, branch_ordinal)?;
        self.output_vector_branches
            .insert((port_idx, element_idx), branch_ordinal);
        Ok(())
    }

    /// Get assigned branch ordinal for a port, if any.
    #[inline]
    pub fn branch_ordinal_at(&self, port_idx: usize) -> Option<usize> {
        if let Some(PortConnection::Hybrid { branch_ordinal, .. }) = self.connections.get(port_idx)
        {
            return Some(*branch_ordinal);
        }
        self.output_branches
            .get(port_idx)
            .and_then(|entry| entry.as_ref().copied())
    }

    /// Get assigned branch ordinal for one vector output element, if any.
    #[inline]
    pub fn branch_vector_output_ordinal(
        &self,
        port_idx: usize,
        element_idx: usize,
    ) -> Option<usize> {
        if let Some(PortConnection::TypedAnalogVector(elements)) = self.connections.get(port_idx)
            && let Some(AnalogInputConnection::Hybrid { branch_ordinal, .. }) =
                elements.get(element_idx)
        {
            return Some(*branch_ordinal);
        }
        self.output_vector_branches
            .get(&(port_idx, element_idx))
            .copied()
    }

    /// Get analog contribution (conductance, current) for stamping
    ///
    /// Returns Some((conductance, current)) for output ports that produce
    /// analog contributions, None for inputs or digital ports.
    pub fn get_analog_contribution(&self, port_idx: usize) -> Option<(Value, Value)> {
        let ports = &self.ports;
        if let Some(port) = ports.get(port_idx) {
            let is_output = port.direction == super::PortDirection::Out
                || matches!(
                    self.connections.get(port_idx),
                    Some(PortConnection::Hybrid { .. })
                );
            if is_output && !port.is_vector && port.default_type.is_analog() {
                // Get output value and partial derivative
                let output = self.context.output(&port.name);
                let partial = self.context.partial(&port.name);

                // Return linearized contribution terms consumed by circuit stamping.
                Some((partial, output))
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Whether a port produces analog vector contributions for stamping.
    pub fn has_analog_vector_contributions(&self, port_idx: usize) -> bool {
        self.ports.get(port_idx).is_some_and(|port| {
            port.direction == super::PortDirection::Out
                && port.is_vector
                && port.default_type.is_analog()
        })
    }

    /// Whether a port has analog vector small-signal output data available.
    ///
    /// DC stamping intentionally limits `has_analog_vector_contributions` to
    /// output ports because inout conductance models may already queue
    /// explicit matrix stamps. AC matrix assembly uses this broader predicate
    /// to read the converged linearization without re-evaluating the model.
    pub fn has_analog_vector_small_signal_contributions(&self, port_idx: usize) -> bool {
        self.ports.get(port_idx).is_some_and(|port| {
            matches!(
                port.direction,
                super::PortDirection::Out | super::PortDirection::InOut
            ) && port.is_vector
                && port.default_type.is_analog()
        })
    }

    /// Get one analog vector contribution without allocating the full vector.
    pub fn analog_vector_contribution_at(
        &self,
        port_idx: usize,
        output_index: usize,
    ) -> (Value, Value) {
        let Some(port) = self.ports.get(port_idx) else {
            return (0.0, 0.0);
        };
        if !self.has_analog_vector_contributions(port_idx) {
            return (0.0, 0.0);
        }

        (
            self.context.partial_vector_value(&port.name, output_index),
            self.context.output_vector_value(&port.name, output_index),
        )
    }

    /// Get one analog vector small-signal contribution for AC assembly.
    pub fn analog_vector_small_signal_contribution_at(
        &self,
        port_idx: usize,
        output_index: usize,
    ) -> (Value, Value) {
        let Some(port) = self.ports.get(port_idx) else {
            return (0.0, 0.0);
        };
        if !self.has_analog_vector_small_signal_contributions(port_idx) {
            return (0.0, 0.0);
        }

        (
            self.context.partial_vector_value(&port.name, output_index),
            self.context.output_vector_value(&port.name, output_index),
        )
    }

    /// Whether the code model queued any deferred matrix or RHS contribution.
    ///
    /// The analog stamping walk visits every registered instance on every
    /// matrix load; asking first keeps an instance that queued nothing out of
    /// the copy-on-write path.
    #[inline]
    #[doc(hidden)]
    pub fn has_deferred_contributions(&self) -> bool {
        self.context.has_deferred_contributions()
    }

    /// The same question for the static-only stamps retained for Xyce OneStep.
    #[inline]
    #[doc(hidden)]
    pub fn has_static_deferred_contributions(&self) -> bool {
        self.context.has_static_deferred_contributions()
    }

    /// Drain deferred matrix stamps queued by the code model.
    pub fn take_deferred_stamps(&mut self) -> Vec<(usize, usize, Value)> {
        self.context.take_stamps()
    }

    /// Drain deferred RHS contributions queued by the code model.
    pub fn take_deferred_rhs(&mut self) -> Vec<(usize, Value)> {
        self.context.take_rhs()
    }

    /// Drain static-only matrix stamps queued by the code model.
    #[doc(hidden)]
    pub fn take_static_deferred_stamps(&mut self) -> Vec<(usize, usize, Value)> {
        self.context.drain_static_stamps().collect()
    }

    /// Drain static-only RHS contributions queued by the code model.
    #[doc(hidden)]
    pub fn take_static_deferred_rhs(&mut self) -> Vec<(usize, Value)> {
        self.context.drain_static_rhs().collect()
    }

    /// Whether [`Self::accept_timestep`] would leave the instance byte-for-byte
    /// as it is.
    ///
    /// An instance the settle pass skipped keeps the time and state it carried
    /// out of its last evaluation, and the accept that followed that
    /// evaluation already equalised them — so for every gate quiet since, this
    /// answers yes and the per-step accept sweep leaves it shared.
    #[inline]
    #[doc(hidden)]
    pub fn accept_timestep_is_noop(&self) -> bool {
        self.context.advance_state_is_noop()
    }

    pub(crate) fn needs_initial_acceptance(&self, uic: bool) -> bool {
        (self.model.starts_from_initial_sample()
            || (!uic && self.model.starts_from_operating_point()))
            && !self.accept_timestep_is_noop()
    }

    /// Accept the current timestep
    ///
    /// Called after successful convergence to commit state changes.
    pub fn accept_timestep(&mut self) {
        self.context.advance_state();
    }

    /// Append this instance's driven output values to `out`, port by port in
    /// declaration order, as one Newton iterate's contribution to the XSPICE
    /// convergence criterion.
    ///
    /// The set is every port the model drives, which is the set that criterion
    /// has always read. An event-valued output reads as zero through these
    /// accessors and so contributes a constant: its settling is the event
    /// kernel's question, not Newton's.
    ///
    /// The caller keeps the recorded vector outside the transient rollback
    /// image; see `circuit::external_models::XspiceOutputIterates` for why the
    /// instance cannot hold it itself.
    #[doc(hidden)]
    pub fn collect_output_iterate(&self, out: &mut Vec<Value>) {
        for port in self.ports.iter().filter(|port| {
            port.direction == super::PortDirection::Out
                || port.direction == super::PortDirection::InOut
        }) {
            if port.is_vector {
                let width = self.context.port_width(&port.name);
                out.extend(
                    (0..width).map(|index| self.context.output_vector_value(&port.name, index)),
                );
            } else {
                out.push(self.context.output(&port.name));
            }
        }
    }

    fn model_panic_error(&self, phase: &str, payload: Box<dyn Any + Send + 'static>) -> CmError {
        model_panic_error(self.model.name(), &self.name, phase, payload)
    }
}

fn panic_payload_message(payload: &(dyn Any + Send + 'static)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

//=============================================================================
// Tests
//=============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::{DigitalState, DigitalStrength, EventValue, ParamSpec, PortDirection};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct PanicModel {
        panic_in_init: bool,
        panic_in_evaluate: bool,
        panic_via_context_accessor: bool,
        ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    #[test]
    fn inout_observer_changes_bypass_unchanged_event_input_skip() {
        struct Observer {
            ports: [PortSpec; 1],
            values: Arc<Mutex<Vec<DigitalValue>>>,
        }
        impl CodeModel for Observer {
            fn name(&self) -> &str {
                "inout_observer"
            }
            fn ports(&self) -> &[PortSpec] {
                &self.ports
            }
            fn parameters(&self) -> &[ParamSpec] {
                &[]
            }
            fn init(&self, _: &mut CmContext) -> CmResult<()> {
                Ok(())
            }
            fn can_skip_unchanged_event_inputs(&self) -> bool {
                true
            }
            fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
                self.values
                    .lock()
                    .unwrap()
                    .push(ctx.other_digital_drivers("io", 0).unwrap().0);
                Ok(())
            }
        }
        let values = Arc::new(Mutex::new(Vec::new()));
        let mut port = PortSpec::input("io", PortType::Digital);
        port.direction = PortDirection::InOut;
        let mut instance = XspiceInstance::new(
            "Aobserver",
            Arc::new(Observer {
                ports: [port],
                values: values.clone(),
            }),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap();
        instance
            .context
            .set_input_digital("io", DigitalValue::one());
        instance.context.set_input_digital_event_time("io", 0.0);
        for (time, value) in [
            (0.0, DigitalValue::high_z()),
            (1e-9, DigitalValue::one()),
            (1e-9, DigitalValue::one()),
            (2e-9, DigitalValue::high_z()),
        ] {
            instance.observe_other_digital_drivers("io", 0, value, time);
            instance
                .evaluate(
                    time,
                    1e-9,
                    AnalysisType::Transient,
                    EvaluationPhase::DirectEvaluation,
                )
                .unwrap();
        }
        assert_eq!(
            *values.lock().unwrap(),
            [
                DigitalValue::high_z(),
                DigitalValue::one(),
                DigitalValue::high_z()
            ]
        );
    }

    struct MutablePortsModel {
        expanded: Arc<AtomicBool>,
        initial_ports: Vec<PortSpec>,
        expanded_ports: Vec<PortSpec>,
        params: Vec<ParamSpec>,
    }

    struct ControlColumnModel {
        observed_columns: Arc<Mutex<Vec<Option<usize>>>>,
        ports: Vec<PortSpec>,
    }

    struct ErrorAfterPortMutationModel {
        observed_columns: Arc<Mutex<Vec<Option<usize>>>>,
        fail_next: AtomicBool,
        ports: Vec<PortSpec>,
    }

    impl ControlColumnModel {
        fn new(observed_columns: Arc<Mutex<Vec<Option<usize>>>>) -> Self {
            Self {
                observed_columns,
                ports: vec![PortSpec::input("sense", PortType::DifferentialCurrent)],
            }
        }
    }

    impl CodeModel for ControlColumnModel {
        fn name(&self) -> &str {
            "control_column_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            self.observed_columns
                .lock()
                .expect("observed column lock should not be poisoned")
                .push(ctx.port_control_column("sense"));
            Ok(())
        }
    }

    impl ErrorAfterPortMutationModel {
        fn new(observed_columns: Arc<Mutex<Vec<Option<usize>>>>) -> Self {
            Self {
                observed_columns,
                fail_next: AtomicBool::new(true),
                ports: vec![PortSpec::input("sense", PortType::DifferentialCurrent)],
            }
        }
    }

    impl CodeModel for ErrorAfterPortMutationModel {
        fn name(&self) -> &str {
            "error_after_port_mutation_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &[]
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            self.observed_columns
                .lock()
                .expect("observed column lock should not be poisoned")
                .push(ctx.port_control_column("sense"));
            if self.fail_next.swap(false, Ordering::SeqCst) {
                ctx.set_port_control_column("sense", 999);
                return Err(CmError::EvaluationError("synthetic failure".to_string()));
            }
            Ok(())
        }
    }

    impl MutablePortsModel {
        fn new(expanded: Arc<AtomicBool>) -> Self {
            Self {
                expanded,
                initial_ports: vec![PortSpec {
                    name: "out".to_string(),
                    direction: PortDirection::Out,
                    default_type: PortType::Voltage,
                    allowed_types: vec![PortType::Voltage],
                    is_vector: false,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: String::new(),
                }],
                expanded_ports: vec![
                    PortSpec {
                        name: "out".to_string(),
                        direction: PortDirection::Out,
                        default_type: PortType::Voltage,
                        allowed_types: vec![PortType::Voltage],
                        is_vector: false,
                        null_allowed: false,
                        vector_min_len: None,
                        vector_max_len: None,
                        description: String::new(),
                    },
                    PortSpec {
                        name: "late_input".to_string(),
                        direction: PortDirection::In,
                        default_type: PortType::Voltage,
                        allowed_types: vec![PortType::Voltage],
                        is_vector: false,
                        null_allowed: false,
                        vector_min_len: None,
                        vector_max_len: None,
                        description: String::new(),
                    },
                ],
                params: Vec::new(),
            }
        }
    }

    impl CodeModel for MutablePortsModel {
        fn name(&self) -> &str {
            "mutable_ports_model"
        }

        fn ports(&self) -> &[PortSpec] {
            if self.expanded.load(Ordering::SeqCst) {
                &self.expanded_ports
            } else {
                &self.initial_ports
            }
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            Ok(())
        }

        fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
            ctx.set_output("out", 1.0);
            Ok(())
        }
    }

    impl PanicModel {
        fn new() -> Self {
            Self {
                panic_in_init: false,
                panic_in_evaluate: false,
                panic_via_context_accessor: false,
                ports: vec![PortSpec {
                    name: "out".to_string(),
                    direction: PortDirection::Out,
                    default_type: PortType::Voltage,
                    allowed_types: vec![PortType::Voltage],
                    is_vector: false,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: String::new(),
                }],
                params: Vec::new(),
            }
        }
    }

    impl CodeModel for PanicModel {
        fn name(&self) -> &str {
            "panic_model"
        }

        fn ports(&self) -> &[PortSpec] {
            &self.ports
        }

        fn parameters(&self) -> &[ParamSpec] {
            &self.params
        }

        fn init(&self, _ctx: &mut CmContext) -> CmResult<()> {
            if self.panic_in_init {
                panic!("init exploded");
            }
            Ok(())
        }

        fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
            if self.panic_in_evaluate {
                panic!("evaluate exploded");
            }
            if self.panic_via_context_accessor {
                let digital = super::super::context::InputValue::Digital(DigitalValue::new(
                    DigitalState::One,
                    DigitalStrength::Strong,
                ));
                let _ = digital.analog();
            }
            Ok(())
        }
    }

    #[test]
    fn a_trial_copy_is_kept_refilled_and_never_seen_by_the_image() {
        let mut instance = instance_with(PanicModel::new());
        instance.context.allocate_states(2);
        instance.context.set_state(0, 1.0);
        let mut shared = SharedXspiceInstance::new(instance);

        // A trial writes through a copy and is put back.
        let image = shared.clone();
        shared.make_mut().context.set_state(0, 2.0);
        assert_eq!(image.context.state(0), 1.0);
        let copy = Arc::as_ptr(&shared.live);
        shared.restore(image);
        assert_eq!(shared.context.state(0), 1.0);
        assert!(shared.spare.is_some(), "the written copy is kept");

        // The next trial refills that copy from the image, so nothing the
        // first trial wrote survives into it.
        let image = shared.clone();
        shared.make_mut().context.set_state(1, 3.0);
        assert_eq!(Arc::as_ptr(&shared.live), copy, "the kept copy is reused");
        assert_eq!(shared.context.state(0), 1.0);
        assert_eq!(image.context.state(1), 0.0);
        shared.restore(image);
        assert_eq!(shared.context.state(1), 0.0);

        // A trial that writes nothing keeps the spare, a clone never carries
        // it, and an unshared handle writes in place.
        let image = shared.clone();
        assert!(image.spare.is_none());
        shared.restore(image);
        assert!(shared.spare.is_some());
        let live = Arc::as_ptr(&shared.live);
        shared.make_mut().context.set_state(0, 4.0);
        assert_eq!(Arc::as_ptr(&shared.live), live);
    }

    fn instance_with(model: PanicModel) -> XspiceInstance {
        XspiceInstance::new(
            "Apanic",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("panic-model instance should construct")
    }

    fn model_with_params(params: Vec<ParamSpec>) -> PanicModel {
        let mut model = PanicModel::new();
        model.params = params;
        model
    }

    fn model_with_ports(ports: Vec<PortSpec>) -> PanicModel {
        let mut model = PanicModel::new();
        model.ports = ports;
        model
    }

    #[test]
    fn event_load_contributions_feed_port_total_loads() {
        let mut model = model_with_ports(vec![
            PortSpec::vector_input("in", PortType::Digital),
            PortSpec::input("enable", PortType::Digital),
            PortSpec::output("out", PortType::Digital),
        ]);
        model.params = vec![
            ParamSpec::real("input_load", 1.0e-12),
            ParamSpec::real("enable_load", 1.0e-12),
            ParamSpec::real("load", 1.0e-12),
        ];
        let mut instance = XspiceInstance::new(
            "Aload",
            Arc::new(model),
            vec![
                PortConnection::DigitalVector(vec![1, 2]),
                PortConnection::Digital(1),
                PortConnection::Digital(3),
            ],
            &[
                ("input_load".to_string(), 2.0e-12),
                ("enable_load".to_string(), 4.0e-12),
                ("load".to_string(), 8.0e-12),
            ],
            &[],
            &[],
            &[],
        )
        .expect("event-load instance constructs");

        let mut event_total_loads = crate::xspice::EventLoads::default();
        instance.for_each_event_load_contribution(|node, load| {
            event_total_loads.add(node, load);
        });

        assert_eq!(event_total_loads.get(1), Some(6.0e-12));
        assert_eq!(event_total_loads.get(2), Some(2.0e-12));
        assert_eq!(event_total_loads.get(3), Some(8.0e-12));

        instance
            .update_inputs(
                &[],
                0,
                XspiceEventInputs {
                    digital_values: &Default::default(),
                    digital_event_times: &Default::default(),
                    event_total_loads: &event_total_loads,
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");

        assert_eq!(instance.context.port_vector_total_load("in", 0), 6.0e-12);
        assert_eq!(instance.context.port_vector_total_load("in", 1), 2.0e-12);
        assert_eq!(instance.context.port_total_load("enable"), 6.0e-12);
        assert_eq!(instance.context.port_total_load("out"), 8.0e-12);
    }

    #[test]
    fn instance_converts_string_channels_to_complex_parameters() {
        let instance = XspiceInstance::new_with_string_vectors(
            "Acomplex",
            Arc::new(model_with_params(vec![
                ParamSpec::complex("pole", Complex64::new(0.0, 0.0)),
                ParamSpec::complex_vector("zeros", Vec::new()),
            ])),
            vec![PortConnection::Analog(1)],
            &[],
            CodeModelVectorParams {
                string_params: &[("pole".to_string(), "<1k -2meg>".to_string())],
                string_vector_params: &[(
                    "zeros".to_string(),
                    vec!["<3 4>".to_string(), "<5, -6>".to_string()],
                )],
                real_vector_params: &[],
                integer_vector_params: &[],
            },
        )
        .expect("complex parameters should be parsed from string channels");

        assert_eq!(
            instance.context.complex_param("POLE"),
            Some(Complex64::new(1.0e3, -2.0e6))
        );
        assert_eq!(
            instance.context.complex_vector_param("zeros"),
            Some([Complex64::new(3.0, 4.0), Complex64::new(5.0, -6.0)].as_slice())
        );
    }

    #[test]
    fn numeric_parameter_domains_distinguish_hard_bounds_soft_bounds_and_nonfinite_values() {
        let mut spec = ParamSpec::real("gain", 0.0).with_range(0.0, 1.0);
        for value in [-1.0, 2.0] {
            assert!(matches!(
                validate_numeric_param(&spec, value),
                Err(CmError::ParameterDomain { .. })
            ));
        }
        spec.min_is_soft = true;
        spec.max_is_soft = true;
        for value in [-1.0, 0.0, 1.0, 2.0] {
            validate_numeric_param(&spec, value).unwrap();
        }
        for value in [Value::NAN, Value::NEG_INFINITY, Value::INFINITY] {
            assert!(matches!(
                validate_numeric_param(&spec, value),
                Err(CmError::InvalidParameter { .. })
            ));
        }
    }

    #[test]
    fn instance_rejects_out_of_range_known_numeric_parameter() {
        let rounded = XspiceInstance::new(
            "AparamRounded",
            Arc::new(model_with_params(vec![
                ParamSpec::integer("ic", 2).with_range(0.0, 2.0),
            ])),
            vec![PortConnection::Analog(1)],
            &[("ic".to_string(), 2.4)],
            &[],
            &[],
            &[],
        )
        .expect("integer parameter range should apply after rounding");
        assert_eq!(rounded.context.param("ic"), 2.0);

        let model = model_with_params(vec![ParamSpec::integer("ic", 2).with_range(0.0, 2.0)]);
        let err = XspiceInstance::new(
            "Aparam",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[("ic".to_string(), 3.0)],
            &[],
            &[],
            &[],
        )
        .expect_err("known integer parameter outside its range must be rejected");

        assert!(matches!(
            err,
            CmError::ParameterDomain { ref name, .. } if name == "ic"
        ));
    }

    #[test]
    fn instance_rounds_fractional_known_integer_parameter_like_ngspice() {
        let model = model_with_params(vec![ParamSpec::integer("select_value", 1)]);
        let instance = XspiceInstance::new(
            "Aparam",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[("select_value".to_string(), 1.5)],
            &[],
            &[],
            &[],
        )
        .expect("known integer parameter should round fractional values");

        assert_eq!(instance.context.param("select_value"), 2.0);
    }

    #[test]
    fn instance_preserves_unknown_numeric_parameters_for_compatibility() {
        let model = PanicModel::new();
        let instance = XspiceInstance::new(
            "Aparam",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[("vendor_extra".to_string(), -1.25)],
            &[],
            &[],
            &[],
        )
        .expect("unknown compatibility parameters should still be stored");

        assert_eq!(instance.param("vendor_extra"), -1.25);
    }

    #[test]
    fn instance_uses_real_vector_parameter_default() {
        let model = model_with_params(vec![ParamSpec::real_vector("points", vec![1.0, 2.5])]);
        let instance = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("real-vector default should construct");

        assert_eq!(instance.real_vector_param("POINTS").unwrap(), &[1.0, 2.5]);
    }

    #[test]
    fn instance_applies_real_vector_parameter_override() {
        let model = model_with_params(vec![ParamSpec::real_vector("points", vec![1.0, 2.0])]);
        let instance = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[("points".to_string(), vec![3.0, 4.0, 5.0])],
            &[],
        )
        .expect("real-vector override should construct");

        assert_eq!(
            instance.real_vector_param("points").unwrap(),
            &[3.0, 4.0, 5.0]
        );
    }

    #[test]
    fn instance_accepts_required_real_vector_override_with_bounded_placeholder_default() {
        let model = model_with_params(vec![
            ParamSpec::real_vector("points", Vec::new())
                .required()
                .with_vector_min_len(2),
        ]);
        let instance = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[("points".to_string(), vec![3.0, 4.0])],
            &[],
        )
        .expect("required bounded vector override should construct");

        assert_eq!(instance.real_vector_param("points").unwrap(), &[3.0, 4.0]);
    }

    #[test]
    fn instance_accepts_optional_empty_real_vector_default_with_bounded_overrides() {
        let model = model_with_params(vec![
            ParamSpec::real_vector("points", Vec::new()).with_vector_min_len(2),
        ]);
        let instance = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("optional empty vector default should not trigger supplied-value bounds");

        assert!(instance.real_vector_param("points").unwrap().is_empty());
    }

    #[test]
    fn instance_applies_integer_vector_parameter_override() {
        let model = model_with_params(vec![ParamSpec::integer_vector("bits", vec![1, 0])]);
        let instance = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[("bits".to_string(), vec![1, 1, 0, 1])],
        )
        .expect("integer-vector override should construct");

        assert_eq!(
            instance.integer_vector_param("bits").unwrap(),
            &[1, 1, 0, 1]
        );
    }

    #[test]
    fn instance_rejects_scalar_override_for_known_vector_parameter() {
        let model = model_with_params(vec![ParamSpec::real_vector("points", vec![1.0, 2.0])]);
        let err = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[("points".to_string(), 3.0)],
            &[],
            &[],
            &[],
        )
        .expect_err("known vector parameter must not accept scalar override");

        assert!(matches!(
            err,
            CmError::InvalidParameter { ref name, .. } if name.eq_ignore_ascii_case("points")
        ));
    }

    #[test]
    fn instance_rejects_string_override_for_known_vector_parameter() {
        let model = model_with_params(vec![ParamSpec::real_vector("points", vec![1.0, 2.0])]);
        let err = XspiceInstance::new(
            "Avec",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[("points".to_string(), "bad".to_string())],
            &[],
            &[],
        )
        .expect_err("known vector parameter must not accept string override");

        assert!(matches!(
            err,
            CmError::InvalidParameter { ref name, .. } if name.eq_ignore_ascii_case("points")
        ));
    }

    #[test]
    fn instance_rejects_string_override_for_known_numeric_parameter() {
        let model = model_with_params(vec![ParamSpec::real("gain", 2.0)]);
        let err = XspiceInstance::new(
            "Aparam",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[("gain".to_string(), "bad".to_string())],
            &[],
            &[],
        )
        .expect_err("known numeric parameter must not accept string override");

        assert!(matches!(
            err,
            CmError::InvalidParameter { ref name, .. } if name.eq_ignore_ascii_case("gain")
        ));
    }

    #[test]
    fn instance_rejects_numeric_override_for_known_string_parameter() {
        let model = model_with_params(vec![ParamSpec::string("file", "default.txt")]);
        let err = XspiceInstance::new(
            "Aparam",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[("file".to_string(), 1.0)],
            &[],
            &[],
            &[],
        )
        .expect_err("known string parameter must not accept numeric override");

        assert!(matches!(
            err,
            CmError::InvalidParameter { ref name, .. } if name.eq_ignore_ascii_case("file")
        ));
    }

    #[test]
    fn instance_rejects_null_connection_for_required_port() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Voltage)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Null],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("required port must not accept null connection");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("in"));
    }

    #[test]
    fn instance_accepts_null_connection_for_nullable_port() {
        let model = model_with_ports(vec![
            PortSpec::input("optional", PortType::Voltage).nullable(),
        ]);
        let instance = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Null],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("nullable port should accept null connection");

        assert!(matches!(
            instance.connection("optional"),
            Some(PortConnection::Null)
        ));
    }

    #[test]
    fn instance_rejects_scalar_connection_for_vector_port() {
        let model = model_with_ports(vec![PortSpec::vector_input("bus", PortType::Digital)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("vector port must not accept scalar connection");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("bus"));
    }

    #[test]
    fn instance_rejects_vector_connection_for_scalar_port() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Voltage)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::AnalogVector(vec![1, 2])],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("scalar port must not accept vector connection");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("in"));
    }

    #[test]
    fn instance_rejects_typed_vector_element_not_allowed_by_port_contract() {
        let model = model_with_ports(vec![PortSpec::vector_output("out", PortType::Voltage)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::TypedAnalogVector(vec![
                AnalogInputConnection::CurrentOutput { pos: 1, neg: 0 },
            ])],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("voltage-only vector port must not accept current-output elements");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("out"));
    }

    #[test]
    fn standalone_stamp_uses_current_output_sign_convention() {
        let model = model_with_ports(vec![PortSpec::output("out", PortType::Current)]);
        let mut instance = XspiceInstance::new(
            "Acurrent",
            Arc::new(model),
            vec![PortConnection::Analog(2)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("current output should construct");
        instance.context.set_output_with_partial("out", 5.0, 0.25);

        let mut stamps = Vec::new();
        let mut rhs = Vec::new();
        instance.stamp(
            |row, col, value| stamps.push((row, col, value)),
            |row, value| rhs.push((row, value)),
        );

        assert_eq!(stamps, vec![(1, 1, 0.25)]);
        assert_eq!(rhs, vec![(1, -5.0)]);
    }

    #[test]
    fn standalone_stamp_uses_assigned_voltage_output_branch() {
        let model = model_with_ports(vec![PortSpec::output("out", PortType::Voltage)]);
        let mut instance = XspiceInstance::new(
            "Avoltage",
            Arc::new(model),
            vec![PortConnection::Analog(2)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("voltage output should construct");
        instance
            .set_output_branch(0, 3)
            .expect("voltage output branch assignment");
        instance
            .update_inputs(
                &[0.0, 0.0, 0.0, 0.0],
                4,
                XspiceEventInputs {
                    digital_values: &Default::default(),
                    digital_event_times: &Default::default(),
                    event_total_loads: &Default::default(),
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");
        instance.context.set_output("out", 7.0);

        let mut stamps = Vec::new();
        let mut rhs = Vec::new();
        instance.stamp(
            |row, col, value| stamps.push((row, col, value)),
            |row, value| rhs.push((row, value)),
        );

        assert_eq!(stamps, vec![(6, 1, 1.0), (1, 6, 1.0)]);
        assert_eq!(rhs, vec![(6, 7.0)]);
    }

    #[test]
    fn vector_output_iterate_uses_element_accessors() {
        let model = model_with_ports(vec![PortSpec::vector_output("out", PortType::Voltage)]);
        let mut instance = XspiceInstance::new(
            "Avecout",
            Arc::new(model),
            vec![PortConnection::AnalogVector(vec![1, 2])],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("analog vector output should construct");

        instance
            .context
            .set_output_vector("out", vec![1.0, 2.0])
            .expect("set vector output");
        let mut iterate = Vec::new();
        instance.collect_output_iterate(&mut iterate);
        assert_eq!(
            iterate,
            vec![1.0, 2.0],
            "a vector port must contribute one entry per element"
        );

        instance
            .context
            .set_output_vector("out", vec![1.1, 2.0])
            .expect("set vector output");
        iterate.clear();
        instance.collect_output_iterate(&mut iterate);
        assert_eq!(
            iterate,
            vec![1.1, 2.0],
            "the iterate must read the element the model just wrote, not the \
             value it displaced"
        );
    }

    #[test]
    fn instance_rejects_digital_connection_for_analog_port() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Voltage)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("analog port must not accept digital connection");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("in"));
    }

    #[test]
    fn instance_rejects_analog_connection_for_digital_port() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Digital)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("digital port must not accept analog connection");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("in"));
    }

    #[test]
    fn instance_rejects_digital_connection_for_integer_event_port() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Integer)]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("integer event ports must not be treated as digital ports");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("Integer"));
    }

    #[test]
    fn inverted_digital_input_connection_feeds_inverted_value() {
        let model = model_with_ports(vec![PortSpec::input("in", PortType::Digital)]);
        let mut instance = XspiceInstance::new(
            "Ain",
            Arc::new(model),
            vec![PortConnection::DigitalInverted(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("inverted digital input should construct");
        let mut digital_values = HashMap::default();
        digital_values.insert(1, DigitalValue::zero());

        instance
            .update_inputs(
                &[],
                0,
                XspiceEventInputs {
                    digital_values: &digital_values,
                    digital_event_times: &Default::default(),
                    event_total_loads: &Default::default(),
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");

        assert_eq!(
            instance.context.input_digital("in"),
            Some(DigitalValue::one())
        );
    }

    #[test]
    fn update_inputs_reuses_vector_input_buffers() {
        let model = model_with_ports(vec![
            PortSpec::vector_input("ain", PortType::Voltage),
            PortSpec::vector_input("din", PortType::Digital),
            PortSpec::vector_input("rin", PortType::Real),
        ]);
        let mut instance = XspiceInstance::new(
            "Avecin",
            Arc::new(model),
            vec![
                PortConnection::AnalogVector(vec![1, 2]),
                PortConnection::DigitalVector(vec![3, 4]),
                PortConnection::RealVector(vec![5, 6]),
            ],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("vector input instance should construct");

        let mut digital_values = HashMap::default();
        digital_values.insert(3, DigitalValue::zero());
        digital_values.insert(4, DigitalValue::one());
        let mut digital_event_times = HashMap::default();
        digital_event_times.insert(4, 2.0e-9);
        let mut real_values = HashMap::default();
        real_values.insert(5, 10.0);
        real_values.insert(6, 11.0);

        instance
            .update_inputs(
                &[1.0, 2.0],
                2,
                XspiceEventInputs {
                    digital_values: &digital_values,
                    digital_event_times: &digital_event_times,
                    event_total_loads: &Default::default(),
                    real_values: &real_values,
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");

        let analog_ptr = instance
            .context
            .input_analog_vector_values("ain")
            .unwrap()
            .as_ptr();
        let digital_ptr = instance
            .context
            .input_digital_vector_values("din")
            .unwrap()
            .as_ptr();
        let real_ptr = instance
            .context
            .input_real_vector_values("rin")
            .unwrap()
            .as_ptr();

        digital_values.insert(3, DigitalValue::one());
        digital_values.insert(4, DigitalValue::zero());
        digital_event_times.clear();
        digital_event_times.insert(3, 3.0e-9);
        real_values.insert(5, 20.0);
        real_values.insert(6, 21.0);

        instance
            .update_inputs(
                &[3.0, 4.0],
                2,
                XspiceEventInputs {
                    digital_values: &digital_values,
                    digital_event_times: &digital_event_times,
                    event_total_loads: &Default::default(),
                    real_values: &real_values,
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");

        let analog = instance.context.input_analog_vector_values("ain").unwrap();
        assert_eq!(analog.as_ptr(), analog_ptr);
        assert_eq!(
            analog.iter().map(|value| value.value).collect::<Vec<_>>(),
            vec![3.0, 4.0]
        );

        let digital = instance.context.input_digital_vector_values("din").unwrap();
        assert_eq!(digital.as_ptr(), digital_ptr);
        assert_eq!(digital, &[DigitalValue::one(), DigitalValue::zero()]);
        assert_eq!(
            instance.context.input_digital_vector_event_time("din", 0),
            Some(3.0e-9)
        );
        assert_eq!(
            instance.context.input_digital_vector_event_time("din", 1),
            None
        );

        let real = instance.context.input_real_vector_values("rin").unwrap();
        assert_eq!(real.as_ptr(), real_ptr);
        assert_eq!(real, &[20.0, 21.0]);
    }

    #[test]
    fn inverted_digital_output_connection_schedules_inverted_value() {
        let model = model_with_ports(vec![PortSpec::output("out", PortType::Digital)]);
        let mut instance = XspiceInstance::new(
            "Aout",
            Arc::new(model),
            vec![PortConnection::DigitalInverted(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("inverted digital output should construct");
        instance
            .context
            .set_output_digital("out", DigitalValue::one(), 0.0);

        let mut event_queue = XspiceEventScheduler::new();
        instance.schedule_events(&mut event_queue, 0.0);
        let mut events = Vec::new();
        event_queue
            .run_due_events(0.0, |event| events.push(event))
            .expect("a queue nothing feeds back into settles");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].node_id, 1);
        assert_eq!(events[0].value, EventValue::Digital(DigitalValue::zero()));
    }

    /// A coupled queue can file an inertial output's transition a few ulps
    /// below the sum the model computed, and the model is next evaluated at
    /// that key. The transition has fallen there: asking for the old value
    /// again schedules a new transition one delay later, and neither cancels
    /// the one just delivered nor reverts it at the same instant.
    #[cfg(feature = "veriloga")]
    #[test]
    fn a_coupled_inertial_output_has_fallen_at_the_key_it_was_filed_under() {
        use crate::xspice::event_scheduler::{EventLattice, TimeResolution};
        let resolution = TimeResolution::new(-12).expect("1 ps");
        let edge = 1.000102e-3_f64.next_up().next_up();
        let delay = 1.0e-9;
        let key = resolution
            .ticks_to_seconds(1_000_103_000)
            .expect("in range");
        assert!(key < edge + delay, "the tick image is below the sum");

        let model = model_with_ports(vec![PortSpec::output("out", PortType::Digital)]);
        let mut instance = XspiceInstance::new(
            "Abuf",
            Arc::new(model),
            vec![PortConnection::Digital(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("digital output should construct");
        instance.context.analysis = AnalysisType::Transient;
        let mut event_queue = XspiceEventScheduler::new();
        let floor = crate::numerics::integration::clock_resolution(key);
        event_queue.set_lattice(Some(EventLattice::new(resolution, floor)));

        instance.context.time = edge;
        instance.context.set_output_digital_inertial(
            "out",
            DigitalValue::one(),
            delay,
            DigitalValue::zero(),
            None,
        );
        instance.schedule_events(&mut event_queue, edge);
        assert_eq!(
            event_queue.next_event_time().map(f64::to_bits),
            Some(key.to_bits()),
            "the transition is filed at the tick image"
        );
        let mut delivered = Vec::new();
        event_queue
            .run_due_events(key, |event| delivered.push(event.value))
            .expect("a queue nothing feeds back into settles");
        assert_eq!(delivered, vec![EventValue::Digital(DigitalValue::one())]);

        instance.context.time = key;
        instance.context.set_output_digital_inertial(
            "out",
            DigitalValue::zero(),
            delay,
            DigitalValue::one(),
            None,
        );
        instance.schedule_events(&mut event_queue, key);
        assert_eq!(event_queue.len(), 1, "one new transition and no reversion");
        let next = event_queue.next_event_time().expect("the new transition");
        assert!(
            (next - (key + delay)).abs() < 1.0e-15,
            "the new transition falls one delay after the key, not at {next:e}"
        );
    }

    #[test]
    fn vector_output_elements_on_same_node_schedule_distinct_driver_indices() {
        let model = model_with_ports(vec![PortSpec::vector_output("out", PortType::Digital)]);
        let mut instance = XspiceInstance::new(
            "Avecout",
            Arc::new(model),
            vec![PortConnection::DigitalVector(vec![1, 1])],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("vector output instance should construct");
        instance.context.set_output_digital_vector_from_slice(
            "out",
            &[DigitalValue::zero(), DigitalValue::one()],
            0.0,
        );

        let mut event_queue = XspiceEventScheduler::new();
        instance.schedule_events(&mut event_queue, 0.0);
        let mut events = Vec::new();
        event_queue
            .run_due_events(0.0, |event| events.push(event))
            .expect("a queue nothing feeds back into settles");
        let driver_values: Vec<_> = events
            .iter()
            .map(|event| (event.driver_index, event.value))
            .collect();

        assert_eq!(events.len(), 2);
        assert!(driver_values.contains(&(0, EventValue::Digital(DigitalValue::zero()))));
        assert!(driver_values.contains(&(1, EventValue::Digital(DigitalValue::one()))));
    }

    #[test]
    fn instance_rejects_zero_branch_ordinal_connections() {
        let model = model_with_ports(vec![PortSpec::input(
            "sense",
            PortType::DifferentialCurrent,
        )]);
        let err = XspiceInstance::new(
            "Aport",
            Arc::new(model),
            vec![PortConnection::CurrentProbe {
                pos: 1,
                neg: 0,
                branch_ordinal: 0,
            }],
            &[],
            &[],
            &[],
            &[],
        )
        .expect_err("branch ordinals are one-based and zero must be rejected");

        assert!(matches!(err, CmError::InvalidPortConnection(_)));
        assert!(err.to_string().contains("branch ordinal 0"));
    }

    #[test]
    fn cached_port_context_updates_control_columns_when_node_count_changes() {
        let observed_columns = Arc::new(Mutex::new(Vec::new()));
        let model = ControlColumnModel::new(Arc::clone(&observed_columns));
        let mut instance = XspiceInstance::new(
            "Acolumn",
            Arc::new(model),
            vec![PortConnection::CurrentProbe {
                pos: 1,
                neg: 0,
                branch_ordinal: 2,
            }],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("current-probe instance should construct");

        instance
            .update_inputs(
                &[0.0; 8],
                5,
                XspiceEventInputs {
                    digital_values: &Default::default(),
                    digital_event_times: &Default::default(),
                    event_total_loads: &Default::default(),
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");
        instance
            .evaluate(
                0.0,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
            .expect("first evaluation should succeed");
        instance
            .evaluate(
                1e-9,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
            .expect("cached-port evaluation should succeed");
        instance
            .update_inputs(
                &[0.0; 10],
                7,
                XspiceEventInputs {
                    digital_values: &Default::default(),
                    digital_event_times: &Default::default(),
                    event_total_loads: &Default::default(),
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");
        instance
            .evaluate(
                2e-9,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
            .expect("evaluation after node-count change should succeed");

        let observed_columns = observed_columns
            .lock()
            .expect("observed column lock should not be poisoned");
        assert_eq!(&*observed_columns, &[Some(6), Some(6), Some(8)]);
        assert_eq!(instance.port_context_solution_num_nodes, Some(7));
    }

    #[test]
    fn model_error_invalidates_cached_port_context_bindings() {
        let observed_columns = Arc::new(Mutex::new(Vec::new()));
        let model = ErrorAfterPortMutationModel::new(Arc::clone(&observed_columns));
        let mut instance = XspiceInstance::new(
            "Acolumn",
            Arc::new(model),
            vec![PortConnection::CurrentProbe {
                pos: 1,
                neg: 0,
                branch_ordinal: 2,
            }],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("current-probe instance should construct");

        instance
            .update_inputs(
                &[0.0; 8],
                5,
                XspiceEventInputs {
                    digital_values: &Default::default(),
                    digital_event_times: &Default::default(),
                    event_total_loads: &Default::default(),
                    real_values: &Default::default(),
                    real_event_times: &Default::default(),
                },
                &[],
            )
            .expect("update inputs");
        let err = instance
            .evaluate(
                0.0,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
            .expect_err("first evaluation should fail");
        assert!(err.to_string().contains("synthetic failure"));
        assert_eq!(instance.port_context_solution_num_nodes, None);

        instance
            .evaluate(
                1e-9,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
            .expect("second evaluation should rebuild cached port context");

        let observed_columns = observed_columns
            .lock()
            .expect("observed column lock should not be poisoned");
        assert_eq!(&*observed_columns, &[Some(6), Some(6)]);
        assert_eq!(instance.port_context_solution_num_nodes, Some(5));
    }

    fn assert_evaluation_error(result: CmResult<()>, expected: &str) {
        match result {
            Err(CmError::EvaluationError(message)) => {
                assert!(
                    message.contains(expected),
                    "expected message containing `{expected}`, got `{message}`"
                );
            }
            other => panic!("expected evaluation error, got {other:?}"),
        }
    }

    #[test]
    fn evaluate_converts_code_model_panic_to_error() {
        let mut model = PanicModel::new();
        model.panic_in_evaluate = true;
        let mut instance = instance_with(model);

        let result = catch_unwind(AssertUnwindSafe(|| {
            instance.evaluate(
                0.0,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
        }));

        let result = result.expect("XSPICE evaluate panic must not unwind past instance");
        assert_evaluation_error(result, "evaluate exploded");
    }

    #[test]
    fn init_converts_code_model_panic_to_error() {
        let mut model = PanicModel::new();
        model.panic_in_init = true;
        let mut instance = instance_with(model);

        let result = catch_unwind(AssertUnwindSafe(|| instance.init()));

        let result = result.expect("XSPICE init panic must not unwind past instance");
        assert_evaluation_error(result, "init exploded");
    }

    #[test]
    fn evaluate_converts_context_accessor_panic_to_error() {
        let mut model = PanicModel::new();
        model.panic_via_context_accessor = true;
        let mut instance = instance_with(model);

        let result = catch_unwind(AssertUnwindSafe(|| {
            instance.evaluate(
                0.0,
                1e-9,
                AnalysisType::Transient,
                EvaluationPhase::DirectEvaluation,
            )
        }));

        let result = result.expect("XSPICE context helper panic must not unwind past instance");
        assert_evaluation_error(result, "Expected analog value");
    }

    #[test]
    fn instance_uses_construction_time_port_contract() {
        let expanded = Arc::new(AtomicBool::new(false));
        let model = MutablePortsModel::new(Arc::clone(&expanded));
        let mut instance = XspiceInstance::new(
            "Amutable",
            Arc::new(model),
            vec![PortConnection::Analog(1)],
            &[],
            &[],
            &[],
            &[],
        )
        .expect("mutable-ports instance should construct from initial port contract");

        assert_eq!(instance.ports().len(), 1);

        expanded.store(true, Ordering::SeqCst);

        assert_eq!(
            instance.ports().len(),
            1,
            "the instance must not observe model port mutations after construction"
        );
        let result = catch_unwind(AssertUnwindSafe(|| {
            instance
                .update_inputs(
                    &[0.0],
                    1,
                    XspiceEventInputs {
                        digital_values: &Default::default(),
                        digital_event_times: &Default::default(),
                        event_total_loads: &Default::default(),
                        real_values: &Default::default(),
                        real_event_times: &Default::default(),
                    },
                    &[],
                )
                .expect("update inputs");
            instance
                .evaluate(
                    0.0,
                    1e-9,
                    AnalysisType::Transient,
                    EvaluationPhase::DirectEvaluation,
                )
                .expect("evaluation should use the stable port contract");
            instance.stamp(|_, _, _| {}, |_, _| {});
        }));
        result.expect("stable port contract must avoid connection/index panics");
    }
}
