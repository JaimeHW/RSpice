use super::*;
use crate::Value;

pub(in crate::engine::builder) fn resolved_source_multiplicity(
    element_name: &str,
    multiplicity: &crate::netlist::SourceMultiplicity,
    xyce_semantics: bool,
) -> Result<Value, SimulationError> {
    if let Some(expression) = &multiplicity.value_expr {
        return Err(SimulationError::Circuit(format!(
            "Source '{}' has unresolved multiplicity expression '{}'",
            element_name, expression
        )));
    }
    let value = multiplicity.value;
    if !value.is_finite() || xyce_semantics && value <= 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Source '{}' has invalid multiplicity M={}",
            element_name, value
        )));
    }
    Ok(value)
}

pub(in crate::engine::builder) fn scale_behavioral_expression(
    expression: String,
    multiplicity: Value,
) -> String {
    if multiplicity == 1.0 {
        expression
    } else {
        format!("(({})*{})", expression, multiplicity)
    }
}

pub(in crate::engine::builder) fn expression_references_circuit_state(expression: &str) -> bool {
    crate::netlist::expr::behavioral_expression_references_runtime_quantity(expression)
}

pub(in crate::engine::builder) fn temperature_scale_factor(
    current_temp_c: f64,
    tnom_c: f64,
    tc1: f64,
    tc2: f64,
) -> f64 {
    let delta_t = current_temp_c - tnom_c;
    1.0 + tc1 * delta_t + tc2 * delta_t * delta_t
}

pub(in crate::engine::builder) fn prepare_temperature_scaled_behavioral_expression(
    expression: &str,
    params: &crate::netlist::ParamContext,
    temperature_kelvin: f64,
    tnom_c: f64,
    tc1: f64,
    tc2: f64,
) -> Result<String, SimulationError> {
    let prepared = prepare_behavioral_expression(expression, params)
        .map_err(|e| SimulationError::Circuit(format!("Behavioral expression: {e}")))?;
    if tc1 == 0.0 && tc2 == 0.0 {
        return Ok(prepared);
    }

    let current_temp_c = crate::constants::kelvin_to_celsius(temperature_kelvin);
    let scale = temperature_scale_factor(current_temp_c, tnom_c, tc1, tc2);
    Ok(format!("(({})*{})", prepared, scale))
}

/// The model card a behavioural resistor resolves against.
#[derive(Clone, Copy)]
pub(in crate::engine::builder) struct BehavioralResistorModel<'a> {
    pub model_name: Option<&'a str>,
    pub instance_params: &'a [(String, f64)],
    pub temperature_kelvin: f64,
}

/// How its expression is evaluated: the conductance floor stamped alongside
/// it, the resource ceiling the expression is evaluated under, and the dialect
/// whose expression semantics apply.
#[derive(Clone, Copy)]
pub(in crate::engine::builder) struct BehavioralResistorPolicy {
    pub expression_gmin: Value,
    pub resource_limits: ResourceLimits,
    pub spice_dialect: SpiceDialect,
}

pub(in crate::engine::builder) fn add_behavioral_resistor(
    circuit: &mut CircuitData,
    netlist: &ModelResolution<'_>,
    element: &crate::netlist::Element,
    expression: &str,
    model: BehavioralResistorModel<'_>,
    policy: BehavioralResistorPolicy,
) -> Result<(), SimulationError> {
    let BehavioralResistorPolicy {
        expression_gmin,
        resource_limits,
        spice_dialect,
    } = policy;
    let BehavioralResistorModel {
        model_name,
        instance_params,
        temperature_kelvin,
    } = model;
    let np = circuit.get_or_create_node(&element.nodes[0]);
    let nn = circuit.get_or_create_node(&element.nodes[1]);
    let policy = resolve_behavioral_resistor_policy(
        netlist,
        &element.name,
        ResistorResolutionContext {
            model_name,
            instance_params,
            temperature_kelvin,
            spice_dialect,
        },
    )?;
    if !policy.scale.is_finite() || policy.scale == 0.0 {
        return Err(SimulationError::Circuit(format!(
            "Resistor '{}' resolved to unsupported zero or non-finite behavioral resistance scale {}",
            element.name, policy.scale
        )));
    }

    let params = base_eval_context(netlist);
    let prepared = prepare_behavioral_expression(expression, &params).map_err(|e| {
        SimulationError::Circuit(format!(
            "Resistor '{}' behavioral value expression could not be prepared: {}",
            element.name, e
        ))
    })?;
    let current_expression = format!(
        "(V({},{})/(({})*{}))",
        element.nodes[0], element.nodes[1], prepared, policy.scale
    );

    let compile = |law: &str| -> Result<_, SimulationError> {
        let mut source = crate::device::BehavioralCurrentSource::new_with_source_path_and_limits(
            element.name.clone(),
            np,
            nn,
            law,
            netlist.source_path.as_deref(),
            resource_limits,
        )
        .map_err(SimulationError::Circuit)?;
        source.set_expression_dialect(netlist.params.expression_dialect());
        source.set_temperature(policy.temperature_celsius);
        source.set_gmin(expression_gmin);
        source.validate_phases().map_err(SimulationError::Circuit)?;
        Ok(source)
    };
    let mut bcs = compile(&current_expression)?;
    if policy.ac_resistance.is_some() || policy.noise.enabled {
        let conductance = compile(&format!("1/(({})*{})", prepared, policy.scale))?;
        circuit.behavioral_resistors.insert(
            circuit.behavioral_sources.current_sources.len(),
            crate::circuit::BehavioralResistor::new(
                conductance,
                policy.ac_resistance,
                policy.noise,
            ),
        );
    }
    bcs.enable_two_terminal_observables();
    circuit.behavioral_sources.add_current(bcs);
    Ok(())
}
