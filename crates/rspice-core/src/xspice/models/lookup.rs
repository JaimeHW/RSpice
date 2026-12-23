//! XSPICE lookup-table code models.
//!
//! Implements the official `pwl` and `pwlts` analog lookup blocks.

use crate::Value;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModelDeclaration, ParamSpec, PortDirection, PortSpec,
    PortType,
};

fn lookup_params() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real_vector("x_array", Vec::new())
            .required()
            .with_vector_min_len(2)
            .with_description("Monotonically increasing x-axis lookup points"),
        ParamSpec::real_vector("y_array", Vec::new())
            .required()
            .with_vector_min_len(2)
            .with_description("Lookup output values"),
        ParamSpec::real("input_domain", 0.01).with_description(
            "Smoothing domain around internal breakpoints, clamped to official limits",
        ),
        ParamSpec::boolean("fraction", true)
            .with_description("Treat input_domain as a fraction of adjacent x spacing"),
        ParamSpec::boolean("limit", false)
            .with_description("Clamp outside the table instead of extrapolating"),
    ]
}

fn pwl_input_port() -> PortSpec {
    PortSpec {
        name: "in".to_string(),
        direction: PortDirection::In,
        default_type: PortType::Voltage,
        allowed_types: vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
            PortType::VoltageName,
        ],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: "Lookup input".to_string(),
    }
}

fn pwl_output_port() -> PortSpec {
    PortSpec {
        name: "out".to_string(),
        direction: PortDirection::Out,
        default_type: PortType::Voltage,
        allowed_types: vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: "Lookup output".to_string(),
    }
}

fn missing_param(name: &str) -> CmError {
    CmError::MissingParameter(name.to_string())
}

fn invalid_param(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

/// Refuses a table that is not two finite arrays of one length with strictly
/// increasing x, or a smoothing parameter that is not finite.
fn lookup_check(ctx: &CmContext) -> CmResult<()> {
    let x_values = ctx
        .real_vector_param("x_array")
        .ok_or_else(|| missing_param("x_array"))?;
    let y_values = ctx
        .real_vector_param("y_array")
        .ok_or_else(|| missing_param("y_array"))?;
    check_lookup_table(x_values, y_values)?;
    lookup_bool_param(ctx, "fraction")?;
    lookup_bool_param(ctx, "limit")?;
    let input_domain = ctx.param("input_domain");
    if !input_domain.is_finite() {
        return Err(invalid_param(
            "input_domain",
            format!("value must be finite, got {input_domain}"),
        ));
    }
    Ok(())
}

fn check_lookup_table(x_values: &[Value], y_values: &[Value]) -> CmResult<()> {
    if x_values.len() != y_values.len() {
        return Err(invalid_param(
            "x_array/y_array",
            format!(
                "x_array length {} must match y_array length {}",
                x_values.len(),
                y_values.len()
            ),
        ));
    }
    if x_values.len() < 2 {
        return Err(invalid_param(
            "x_array/y_array",
            format!(
                "x_array and y_array require at least 2 points, got {}",
                x_values.len()
            ),
        ));
    }

    for (idx, (&x, &y)) in x_values.iter().zip(y_values).enumerate() {
        if !x.is_finite() {
            return Err(invalid_param(
                "x_array",
                format!("point {idx} must be finite, got {x}"),
            ));
        }
        if !y.is_finite() {
            return Err(invalid_param(
                "y_array",
                format!("point {idx} must be finite, got {y}"),
            ));
        }
        if idx > 0 && x <= x_values[idx - 1] {
            return Err(invalid_param(
                "x_array",
                format!("points must be strictly increasing; point {idx} has x={x}"),
            ));
        }
    }
    Ok(())
}

fn lookup_bool_param(ctx: &CmContext, name: &str) -> CmResult<bool> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(invalid_param(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value > 0.5)
}

/// Piecewise-linear controlled source.
pub(super) fn pwl() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "pwl",
        description: "Piecewise-linear controlled source",
        ports: vec![pwl_input_port(), pwl_output_port()],
        parameters: lookup_params(),
        check: lookup_check,
    }
}

/// Piecewise-linear time-series source.
pub(super) fn pwlts() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "pwlts",
        description: "Piecewise-linear source driven by simulation time",
        ports: vec![pwl_output_port()],
        parameters: lookup_params(),
        check: lookup_check,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::ParamType;

    fn lookup_context() -> CmContext {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("x_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("y_array", vec![0.0, 10.0]);
        ctx.set_param("input_domain", 0.01);
        ctx.set_param("fraction", 1.0);
        ctx.set_param("limit", 0.0);
        ctx
    }

    /// One row of a port declaration as these tests compare it: name,
    /// direction, default type, the types it accepts, whether it is a vector,
    /// whether a null connection is allowed, and the vector length bounds.
    type PortShape<'a> = (
        &'a str,
        PortDirection,
        PortType,
        Vec<PortType>,
        bool,
        bool,
        Option<usize>,
        Option<usize>,
    );

    fn port_summary(ports: &[PortSpec]) -> Vec<PortShape<'_>> {
        ports
            .iter()
            .map(|port| {
                (
                    port.name.as_str(),
                    port.direction,
                    port.default_type,
                    port.allowed_types.clone(),
                    port.is_vector,
                    port.null_allowed,
                    port.vector_min_len,
                    port.vector_max_len,
                )
            })
            .collect()
    }

    /// One row of a parameter declaration: name, type, default, whether it
    /// is a vector, its length bounds, and any enumerated legal values.
    type ParamShape<'a> = (
        &'a str,
        ParamType,
        Value,
        bool,
        Option<usize>,
        Option<usize>,
        Option<Vec<Value>>,
    );

    fn param_summary(parameters: &[ParamSpec]) -> Vec<ParamShape<'_>> {
        parameters
            .iter()
            .map(|param| {
                (
                    param.name.as_str(),
                    param.param_type,
                    param.default,
                    param.required,
                    param.vector_min_len,
                    param.vector_max_len,
                    param.real_vector_default.clone(),
                )
            })
            .collect()
    }

    fn analog_input_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
            PortType::VoltageName,
        ]
    }

    fn analog_output_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ]
    }

    fn lookup_param_summary() -> Vec<ParamShape<'static>> {
        vec![
            (
                "x_array",
                ParamType::RealVector,
                0.0,
                true,
                Some(2),
                None,
                Some(Vec::new()),
            ),
            (
                "y_array",
                ParamType::RealVector,
                0.0,
                true,
                Some(2),
                None,
                Some(Vec::new()),
            ),
            (
                "input_domain",
                ParamType::Real,
                0.01,
                false,
                None,
                None,
                None,
            ),
            ("fraction", ParamType::Boolean, 1.0, false, None, None, None),
            ("limit", ParamType::Boolean, 0.0, false, None, None, None),
        ]
    }

    #[test]
    fn lookup_metadata_matches_ngspice46_interfaces() {
        assert_eq!(
            port_summary(&pwl().ports),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    analog_input_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    analog_output_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(param_summary(&pwl().parameters), lookup_param_summary());

        assert_eq!(
            port_summary(&pwlts().ports),
            vec![(
                "out",
                PortDirection::Out,
                PortType::Voltage,
                analog_output_types(),
                false,
                false,
                None,
                None,
            )]
        );
        assert_eq!(param_summary(&pwlts().parameters), lookup_param_summary());
    }

    #[test]
    fn lookup_models_reject_nonfinite_boolean_params() {
        for (model, param, value) in [
            (pwl(), "fraction", f64::NAN),
            (pwl(), "limit", f64::INFINITY),
            (pwlts(), "fraction", f64::NAN),
            (pwlts(), "limit", f64::INFINITY),
        ] {
            let mut ctx = lookup_context();
            ctx.set_param(param, value);

            let err =
                (model.check)(&ctx).expect_err("a lookup must reject nonfinite boolean parameters");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "{} {param} produced {err:?}",
                model.name
            );
            assert!(
                err.to_string().contains(param),
                "{} error should name rejected parameter {param}: {err}",
                model.name
            );
        }
    }
}
