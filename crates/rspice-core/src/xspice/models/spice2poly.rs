//! SPICE2-compatible polynomial controlled source.
//!
//! This ports ngspice's official `spice2poly` XSPICE code model. The
//! coefficient exponent order intentionally follows the SPICE 2G6 `NXTPWR`
//! sequence instead of a rewritten polynomial ordering.

use crate::Value;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModelDeclaration, ParamSpec, PortDirection, PortSpec,
    PortType,
};

fn ports() -> Vec<PortSpec> {
    vec![
        PortSpec {
            name: "in".to_string(),
            direction: PortDirection::In,
            default_type: PortType::DifferentialVoltage,
            allowed_types: vec![
                PortType::DifferentialVoltage,
                PortType::DifferentialCurrent,
                PortType::VoltageName,
            ],
            is_vector: true,
            null_allowed: false,
            vector_min_len: Some(1),
            vector_max_len: None,
            description: "Input vector".to_string(),
        },
        PortSpec {
            name: "out".to_string(),
            direction: PortDirection::Out,
            default_type: PortType::DifferentialVoltage,
            allowed_types: vec![PortType::DifferentialVoltage, PortType::DifferentialCurrent],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Polynomial output".to_string(),
        },
    ]
}

fn parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real_vector("coef", Vec::new())
            .required()
            .with_vector_min_len(2)
            .with_description("SPICE2-compatible polynomial coefficient list"),
        ParamSpec::real("m", 1.0).with_description("Output multiplier"),
    ]
}

fn invalid_param(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn validate_coef(coef: &[Value]) -> CmResult<()> {
    if coef.len() < 2 {
        return Err(invalid_param(
            "coef",
            format!(
                "coefficient vector requires at least 2 values, got {}",
                coef.len()
            ),
        ));
    }
    for (index, value) in coef.iter().enumerate() {
        if !value.is_finite() {
            return Err(invalid_param(
                "coef",
                format!("coefficient {index} must be finite, got {value}"),
            ));
        }
    }
    Ok(())
}

fn checked_coef(ctx: &CmContext) -> CmResult<()> {
    let coef = ctx
        .real_vector_param("coef")
        .ok_or_else(|| CmError::MissingParameter("coef".to_string()))?;
    validate_coef(coef)
}

fn checked_multiplier(ctx: &CmContext) -> CmResult<()> {
    let multiplier = ctx.param_or("m", 1.0);
    if !multiplier.is_finite() {
        return Err(invalid_param(
            "m",
            format!("multiplier must be finite, got {multiplier}"),
        ));
    }
    Ok(())
}

pub(super) fn spice2poly() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "spice2poly",
        description: "SPICE 2G6-compatible polynomial controlled source",
        ports: ports(),
        parameters: parameters(),
        check: |ctx| {
            checked_coef(ctx)?;
            checked_multiplier(ctx)
        },
    }
}
