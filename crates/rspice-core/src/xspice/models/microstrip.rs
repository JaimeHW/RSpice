//! The XSPICE microstrip code models: `mlin`, a strip, `cpmlin`, a coupled
//! pair, and `msopen`, the open end of a strip.
//!
//! These are their ports, their parameters and what they refuse. Every
//! instance runs as an N-port known by its published formulas, which the
//! circuit builder puts in its place, so none of them evaluates.

use std::sync::OnceLock;

use crate::Value;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, ParamSpec, PortDirection, PortSpec, PortType,
};

/// Official XSPICE `mlin` microstrip transmission-line model.
pub struct MicrostripLine;

/// Official XSPICE `cpmlin` coupled microstrip transmission-line model.
pub struct CoupledMicrostripLine;

/// Official XSPICE `msopen` microstrip open-end model.
pub struct MicrostripOpenEnd;

fn port(name: &str, direction: PortDirection, port_type: PortType, description: &str) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction,
        default_type: port_type,
        allowed_types: vec![port_type],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: description.to_string(),
    }
}

/// A line's ports: each end's terminals, which carry its current, and then
/// the sense of each end's voltage.
fn line_ports(terminals: &[(&str, &str)], senses: &[(&str, &str)]) -> Vec<PortSpec> {
    let terminal = |&(name, description): &(&str, &str)| {
        port(
            name,
            PortDirection::InOut,
            PortType::DifferentialHybrid,
            description,
        )
    };
    let sense = |&(name, description): &(&str, &str)| {
        port(
            name,
            PortDirection::In,
            PortType::DifferentialVoltage,
            description,
        )
    };
    terminals
        .iter()
        .map(terminal)
        .chain(senses.iter().map(sense))
        .collect()
}

/// The parameters of the substrate and of the metal on it.
fn substrate_parameters() -> [ParamSpec; 6] {
    [
        ParamSpec::real("er", 9.8).with_description("Substrate dielectric permittivity"),
        ParamSpec::real("h", 1.0e-3).with_description("Substrate thickness"),
        ParamSpec::real("t", 35.0e-6).with_description("Metal strip thickness"),
        ParamSpec::real("tand", 2.0e-4).with_description("Substrate dielectric loss"),
        ParamSpec::real("rho", 0.022e-6).with_description("Metal resistivity"),
        ParamSpec::real("d", 0.15e-6).with_description("RMS substrate roughness"),
    ]
}

fn formula_parameters() -> [ParamSpec; 2] {
    [
        ParamSpec::integer("model", 0).with_description("Microstrip substrate model"),
        ParamSpec::integer("disp", 0).with_description("Dispersion model"),
    ]
}

fn transient_parameter() -> ParamSpec {
    ParamSpec::integer("tranmodel", 0).with_description(
        "Read for ngspice's decks; every analysis has the line's delay and losses",
    )
}

/// Refuse a value of `name` that is no number or that `allowed` does not
/// allow.
fn require(
    ctx: &CmContext,
    name: &str,
    expected: &str,
    allowed: fn(Value) -> bool,
) -> CmResult<()> {
    let value = ctx.param(name);
    if value.is_finite() && allowed(value) {
        return Ok(());
    }
    Err(CmError::InvalidParameter {
        name: name.to_string(),
        message: format!("expected {expected}, got {value}"),
    })
}

/// Refuse a geometry that is none: `sizes` are the parameters that have to
/// be above zero beside the strip's width and the substrate's thickness, and
/// `choices` those that choose formulas.
fn require_geometry(ctx: &CmContext, sizes: &[&str], choices: &[&str]) -> CmResult<()> {
    for size in ["w", "h"].iter().chain(sizes) {
        require(ctx, size, "positive finite value", |value| value > 0.0)?;
    }
    require(ctx, "er", "dielectric constant >= 1", |value| value >= 1.0)?;
    for loss in ["t", "tand", "rho", "d"] {
        require(ctx, loss, "non-negative finite value", |value| value >= 0.0)?;
    }
    for choice in ["model", "disp"].iter().chain(choices) {
        require(ctx, choice, "finite integer value", |_| true)?;
    }
    Ok(())
}

/// What evaluating one of these would say, which no circuit does.
fn runs_as_a_network(name: &str) -> CmResult<()> {
    Err(CmError::EvaluationError(format!(
        "{name} runs as an N-port and has no evaluation of its own"
    )))
}

impl CodeModel for MicrostripLine {
    fn name(&self) -> &str {
        "mlin"
    }

    fn description(&self) -> &str {
        "Official XSPICE microstrip transmission line"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            line_ports(
                &[
                    ("port1", "Input microstrip terminal"),
                    ("port2", "Output microstrip terminal"),
                ],
                &[
                    ("V1sens", "Input-side voltage sense"),
                    ("V2sens", "Output-side voltage sense"),
                ],
            )
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMETERS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMETERS.get_or_init(|| {
            [
                ParamSpec::real("l", 1.0e-2).with_description("Length"),
                ParamSpec::real("w", 1.0e-3).with_description("Strip width"),
            ]
            .into_iter()
            .chain(formula_parameters())
            .chain(substrate_parameters())
            .chain([transient_parameter()])
            .collect()
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        require_geometry(ctx, &["l"], &["tranmodel"])
    }

    fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
        runs_as_a_network(self.name())
    }
}

impl CodeModel for CoupledMicrostripLine {
    fn name(&self) -> &str {
        "cpmlin"
    }

    fn description(&self) -> &str {
        "Official XSPICE coupled microstrip transmission line"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            line_ports(
                &[
                    ("p1", "Line 1 input terminal"),
                    ("p2", "Line 1 output terminal"),
                    ("p3", "Line 2 output terminal"),
                    ("p4", "Line 2 input terminal"),
                ],
                &[
                    ("p1s", "Line 1 input voltage sense"),
                    ("p2s", "Line 1 output voltage sense"),
                    ("p3s", "Line 2 output voltage sense"),
                    ("p4s", "Line 2 input voltage sense"),
                ],
            )
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMETERS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMETERS.get_or_init(|| {
            [
                ParamSpec::real("l", 1.0).with_description("Length"),
                ParamSpec::real("w", 1.0e-3).with_description("Strip width"),
                ParamSpec::real("s", 1.0e-3).with_description("Strip gap"),
            ]
            .into_iter()
            .chain(formula_parameters())
            .chain(substrate_parameters())
            .chain([transient_parameter()])
            .collect()
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        require_geometry(ctx, &["l", "s"], &["tranmodel"])
    }

    fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
        runs_as_a_network(self.name())
    }
}

impl CodeModel for MicrostripOpenEnd {
    fn name(&self) -> &str {
        "msopen"
    }

    fn description(&self) -> &str {
        "Official XSPICE microstrip open end"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![port(
                "p1",
                PortDirection::InOut,
                PortType::DifferentialConductance,
                "Microstrip open-end terminal",
            )]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMETERS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMETERS.get_or_init(|| {
            [ParamSpec::real("w", 1.0e-3).with_description("Strip width")]
                .into_iter()
                .chain(formula_parameters())
                .chain([ParamSpec::integer("msopen_model", 0)
                    .with_description("Microstrip open-end model")])
                .chain(substrate_parameters())
                .collect()
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        require_geometry(ctx, &[], &["msopen_model"])
    }

    fn evaluate(&self, _ctx: &mut CmContext) -> CmResult<()> {
        runs_as_a_network(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(model: &dyn CodeModel, name: &str, value: Value) -> bool {
        let mut ctx = CmContext::new();
        for parameter in model.parameters() {
            ctx.set_param(&parameter.name, parameter.default);
        }
        model.init(&mut ctx).expect("the defaults are a microstrip");
        ctx.set_param(name, value);
        matches!(model.init(&mut ctx), Err(CmError::InvalidParameter { name: at, .. }) if at == name)
    }

    #[test]
    fn a_geometry_that_is_none_is_refused() {
        for model in [
            &MicrostripLine as &dyn CodeModel,
            &CoupledMicrostripLine,
            &MicrostripOpenEnd,
        ] {
            let has = |name: &str| model.parameters().iter().any(|spec| spec.name == name);
            for size in ["l", "w", "s", "h"].into_iter().filter(|name| has(name)) {
                assert!(refused(model, size, 0.0), "{} {size}=0", model.name());
            }
            assert!(refused(model, "er", 0.9), "{} er=0.9", model.name());
            for loss in ["t", "tand", "rho", "d"] {
                assert!(refused(model, loss, -1e-6), "{} {loss}<0", model.name());
            }
            for choice in ["model", "disp", "tranmodel", "msopen_model"]
                .into_iter()
                .filter(|name| has(name))
            {
                assert!(
                    refused(model, choice, Value::NAN),
                    "{} {choice}",
                    model.name()
                );
            }
        }
    }
}
