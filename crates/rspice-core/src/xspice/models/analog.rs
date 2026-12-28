//! Analog Behavioral Code Models
//!
//! Implements fundamental analog behavioral blocks used in mixed-signal simulation.

use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, CodeModelDeclaration, EvaluationPhase, ParamSpec,
    PortDirection, PortSpec, PortType, XspiceCheckpointSupport,
};
use crate::{Complex64, Value};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn scalar_analog_port(
    name: &str,
    direction: PortDirection,
    default_type: PortType,
    allowed_types: Vec<PortType>,
    null_allowed: bool,
    description: &str,
) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction,
        default_type,
        allowed_types,
        is_vector: false,
        null_allowed,
        vector_min_len: None,
        vector_max_len: None,
        description: description.to_string(),
    }
}

fn broad_scalar_analog_input_port(name: &str, description: &str) -> PortSpec {
    scalar_analog_port(
        name,
        PortDirection::In,
        PortType::Voltage,
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
            PortType::VoltageName,
        ],
        false,
        description,
    )
}

fn scalar_analog_output_port(name: &str, description: &str) -> PortSpec {
    scalar_analog_port(
        name,
        PortDirection::Out,
        PortType::Voltage,
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ],
        false,
        description,
    )
}

fn finite_analog_scalar_param(ctx: &CmContext, model_name: &str, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("{model_name} parameter must be finite, got {value}"),
        });
    }
    Ok(value)
}

fn validate_analog_scalar_params(
    ctx: &CmContext,
    model_name: &str,
    names: &[&str],
) -> CmResult<()> {
    for name in names {
        finite_analog_scalar_param(ctx, model_name, name)?;
    }
    Ok(())
}

fn analog_boolean_param(ctx: &CmContext, model_name: &str, name: &str) -> CmResult<bool> {
    Ok(finite_analog_scalar_param(ctx, model_name, name)? > 0.5)
}

//=============================================================================
// Gain Block
//=============================================================================

/// Gain code model: out = gain * (in + in_offset) + out_offset
///
/// # Parameters
/// - `gain` - Voltage gain (default: 1.0)
/// - `in_offset` - Input offset voltage (default: 0.0)
/// - `out_offset` - Output offset voltage (default: 0.0)
///
/// # Ports
/// - `in` - Analog voltage input
/// - `out` - Analog voltage output
pub(super) fn gain() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "gain",
        description: "Voltage gain block: out = gain * (in + in_offset) + out_offset",
        ports: vec![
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
                description: "Analog input".to_string(),
            },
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
                description: "Analog output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real("in_offset", 0.0).with_description("Input offset voltage"),
            ParamSpec::real("gain", 1.0).with_description("Voltage gain factor"),
            ParamSpec::real("out_offset", 0.0).with_description("Output offset voltage"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(ctx, "gain", &["in_offset", "gain", "out_offset"])
        },
    }
}

//=============================================================================
// Summer
//=============================================================================

/// Analog summer: `out = out_gain * sum(in_gain[i] * (in[i] + in_offset[i])) + out_offset`
///
/// # Parameters
/// - `in_offset` - Offset for each input (default: 0.0)
/// - `in_gain` - Gain for each input (default: 1.0)
/// - `out_gain` - Output gain (default: 1.0)
/// - `out_offset` - Output offset (default: 0.0)
///
/// # Ports
/// - `in` - Vector analog voltage input
/// - `out` - Analog voltage output
pub(super) fn summer() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "summer",
        description: "Analog summer with per-input offsets/gains and output gain",
        ports: vec![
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
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(2),
                vector_max_len: None,
                description: "Vector of analog inputs".to_string(),
            },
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
                description: "Summed analog output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real_vector("in_offset", Vec::new())
                .with_description("Offset applied to each input, defaulting each input to 0.0"),
            ParamSpec::real_vector("in_gain", Vec::new())
                .with_description("Gain applied to each input, defaulting each input to 1.0"),
            ParamSpec::real("out_gain", 1.0).with_description("Output gain factor"),
            ParamSpec::real("out_offset", 0.0).with_description("Output offset voltage"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(ctx, "summer", &["out_gain", "out_offset"])?;
            validate_analog_vector_params(ctx, "summer")
        },
    }
}

fn validate_analog_vector_param_width(
    name: &str,
    len: usize,
    width: usize,
    model_name: &str,
) -> CmResult<()> {
    if len != width {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("vector length {len} must match {model_name} input width {width}"),
        });
    }
    Ok(())
}

fn validate_analog_vector_params(ctx: &CmContext, model_name: &str) -> CmResult<()> {
    let width = ctx.port_width("in");
    for name in ["in_offset", "in_gain"] {
        if !ctx.param_was_provided(name) {
            continue;
        }
        let supplied = ctx.real_vector_param(name).unwrap_or(&[]);
        if !supplied.is_empty() {
            validate_analog_vector_param_width(name, supplied.len(), width, model_name)?;
        }
    }
    Ok(())
}

//=============================================================================
// Multiplier
//=============================================================================

/// Analog multiplier: `out = out_gain * product(in_gain[i] * (in[i] + in_offset[i])) + out_offset`
///
/// # Parameters
/// - `in_offset` - Offset for each input (default: 0.0)
/// - `in_gain` - Gain for each input (default: 1.0)
/// - `out_gain` - Output gain factor (default: 1.0)
/// - `out_offset` - Output offset (default: 0.0)
///
/// # Ports
/// - `in` - Vector analog input
/// - `out` - Analog voltage output
pub(super) fn mult() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "mult",
        description: "Analog vector-input multiplier with per-input offsets/gains",
        ports: vec![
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
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(2),
                vector_max_len: None,
                description: "Vector of analog inputs".to_string(),
            },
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
                description: "Product output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real_vector("in_offset", Vec::new())
                .with_description("Offset applied to each input, defaulting each input to 0.0"),
            ParamSpec::real_vector("in_gain", Vec::new())
                .with_description("Gain applied to each input, defaulting each input to 1.0"),
            ParamSpec::real("out_gain", 1.0).with_description("Output gain factor"),
            ParamSpec::real("out_offset", 0.0).with_description("Output offset voltage"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(ctx, "mult", &["out_gain", "out_offset"])?;
            validate_analog_vector_params(ctx, "mult")
        },
    }
}

//=============================================================================
// Divider
//=============================================================================

/// Analog divider: out = out_offset + out_gain * ((num + num_offset) * num_gain) /
/// ((den + den_offset) * den_gain), with ngspice-compatible denominator limiting.
///
/// # Parameters
/// - `num_offset` - Numerator offset (default: 0.0)
/// - `num_gain` - Numerator gain (default: 1.0)
/// - `den_offset` - Denominator offset (default: 0.0)
/// - `den_gain` - Denominator gain (default: 1.0)
/// - `den_lower_limit` - Minimum denominator magnitude (default: 1e-10)
/// - `den_domain` - Denominator smoothing domain (default: 1e-16)
/// - `fraction` - Treat `den_domain` as a fraction of `den_lower_limit` (default: false)
/// - `out_gain` - Output gain (default: 1.0)
/// - `out_offset` - Output offset (default: 0.0)
///
/// # Ports
/// - `num` - Numerator input
/// - `den` - Denominator input
/// - `out` - Quotient output
pub(super) fn divide() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "divide",
        description: "Analog divider with input offsets/gains and smoothed denominator limiting",
        ports: vec![
            PortSpec {
                name: "num".to_string(),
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
                description: "Numerator input".to_string(),
            },
            PortSpec {
                name: "den".to_string(),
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
                description: "Denominator input".to_string(),
            },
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
                description: "Quotient output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real("num_offset", 0.0).with_description("Numerator offset"),
            ParamSpec::real("num_gain", 1.0).with_description("Numerator gain"),
            ParamSpec::real("den_offset", 0.0).with_description("Denominator offset"),
            ParamSpec::real("den_gain", 1.0).with_description("Denominator gain"),
            ParamSpec::real("den_lower_limit", 1.0e-10)
                .with_description("Minimum denominator magnitude, clamped to 1e-10"),
            ParamSpec::real("den_domain", 1.0e-16).with_description("Denominator smoothing domain"),
            ParamSpec::boolean("fraction", false)
                .with_description("Treat den_domain as a fraction of den_lower_limit"),
            ParamSpec::real("out_gain", 1.0).with_description("Output gain factor"),
            ParamSpec::real("out_offset", 0.0).with_description("Output offset voltage"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(
                ctx,
                "divide",
                &[
                    "num_offset",
                    "num_gain",
                    "den_offset",
                    "den_gain",
                    "den_lower_limit",
                    "den_domain",
                    "out_gain",
                    "out_offset",
                ],
            )?;
            analog_boolean_param(ctx, "divide", "fraction").map(drop)
        },
    }
}

//=============================================================================
// Limiter
//=============================================================================

/// Limiter with gain: out = clamp(gain * (in + in_offset), out_lower, out_upper)
/// with ngspice-compatible parabolic smoothing at both limits.
///
/// # Parameters
/// - `gain` - Gain in linear region (default: 1.0)
/// - `in_offset` - Input offset (default: 0.0)
/// - `out_lower_limit` - Lower output limit (default: -1e12)
/// - `out_upper_limit` - Upper output limit (default: 1e12)
/// - `limit_range` - Smoothing range (default: 1e-6)
/// - `fraction` - Treat `limit_range` as a fraction of the output span (default: false)
///
/// # Ports
/// - `in` - Analog voltage input
/// - `out` - Analog voltage output (limited)
pub(super) fn limit() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "limit",
        description: "Limiter with gain and ngspice-compatible smoothing",
        ports: vec![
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
                description: "Analog input".to_string(),
            },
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
                description: "Limited analog output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real("in_offset", 0.0).with_description("Input offset voltage"),
            ParamSpec::real("gain", 1.0).with_description("Gain in linear region"),
            ParamSpec::real("out_lower_limit", -1e12)
                .required()
                .with_description("Lower output limit"),
            ParamSpec::real("out_upper_limit", 1e12)
                .required()
                .with_description("Upper output limit"),
            ParamSpec::real("limit_range", 1.0e-6)
                .with_description("Smoothing range for limit transitions"),
            ParamSpec::boolean("fraction", false)
                .with_description("Treat limit_range as a fraction of the output span"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(
                ctx,
                "limit",
                &[
                    "in_offset",
                    "gain",
                    "out_lower_limit",
                    "out_upper_limit",
                    "limit_range",
                ],
            )?;
            analog_boolean_param(ctx, "limit", "fraction").map(drop)
        },
    }
}

//=============================================================================
// Controlled Limiter
//=============================================================================

/// Controlled limiter: out = clamp(gain * (in + in_offset), lower, upper)
///
/// The lower and upper limits are controlled by analog input ports, matching
/// ngspice's XSPICE `climit` code model.
pub(super) fn climit() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "climit",
        description: "Controlled limiter block with analog upper and lower limit inputs",
        ports: vec![
            broad_scalar_analog_input_port("in", "Analog input"),
            broad_scalar_analog_input_port("cntl_upper", "Upper limit control input"),
            broad_scalar_analog_input_port("cntl_lower", "Lower limit control input"),
            scalar_analog_output_port("out", "Controlled limited output"),
        ],
        parameters: vec![
            ParamSpec::real("in_offset", 0.0).with_description("Input offset voltage"),
            ParamSpec::real("gain", 1.0).with_description("Linear-region gain"),
            ParamSpec::real("upper_delta", 0.0)
                .with_description("Delta subtracted from the upper control input"),
            ParamSpec::real("lower_delta", 0.0)
                .with_description("Delta added to the lower control input"),
            ParamSpec::real("limit_range", 1.0e-6)
                .with_description("Smoothing range near the controlled limits"),
            ParamSpec::boolean("fraction", false)
                .with_description("Treat limit_range as a fraction of the limit span"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(
                ctx,
                "climit",
                &[
                    "in_offset",
                    "gain",
                    "upper_delta",
                    "lower_delta",
                    "limit_range",
                ],
            )?;
            analog_boolean_param(ctx, "climit", "fraction").map(drop)
        },
    }
}

//=============================================================================
// Hysteresis Block
//=============================================================================

fn hyst_error(message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("hyst: {}", message.into()))
}

fn hyst_check(ctx: &CmContext) -> CmResult<()> {
    let in_low = ctx.param("in_low");
    let in_high = ctx.param("in_high");
    let raw_hyst = ctx.param("hyst");
    let out_lower_limit = ctx.param("out_lower_limit");
    let out_upper_limit = ctx.param("out_upper_limit");
    let input_domain = ctx.param("input_domain");

    for (name, value) in [
        ("in_low", in_low),
        ("in_high", in_high),
        ("hyst", raw_hyst),
        ("out_lower_limit", out_lower_limit),
        ("out_upper_limit", out_upper_limit),
        ("input_domain", input_domain),
    ] {
        if !value.is_finite() {
            return Err(hyst_error(format!("{name} must be finite, got {value}")));
        }
    }
    if in_high == in_low {
        return Err(hyst_error(format!(
            "in_high must differ from in_low, got in_low={in_low}, in_high={in_high}"
        )));
    }

    analog_boolean_param(ctx, "hyst", "fraction").map(drop)
}

/// Official XSPICE `hyst` code model.
pub(super) fn hyst() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "hyst",
        description: "Hysteresis block",
        ports: vec![
            broad_scalar_analog_input_port("in", "Analog input"),
            scalar_analog_output_port("out", "Analog output"),
        ],
        parameters: vec![
            ParamSpec::real("in_low", 0.0).with_description("Input low value"),
            ParamSpec::real("in_high", 1.0).with_description("Input high value"),
            ParamSpec::real("hyst", 0.1).with_description("Nonnegative hysteresis width"),
            ParamSpec::real("out_lower_limit", 0.0).with_description("Output lower limit"),
            ParamSpec::real("out_upper_limit", 1.0).with_description("Output upper limit"),
            ParamSpec::real("input_domain", 0.01).with_description("Input smoothing domain"),
            ParamSpec::boolean("fraction", true)
                .with_description("Treat input_domain as a fraction of input range"),
        ],
        check: hyst_check,
    }
}

//=============================================================================
// Slew-Rate Follower
//=============================================================================

/// Official XSPICE `slew` code model.
#[derive(Debug, Default)]
pub struct SlewRateFollower;

const SLEW_INPUT: usize = 0;
const SLEW_OUTPUT: usize = 1;

fn slew_rate_param(ctx: &CmContext, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(CmError::EvaluationError(format!(
            "slew: {name} must be finite, got {value}"
        )));
    }
    Ok(value)
}

fn slew_step(
    input: Value,
    old_input: Value,
    old_output: Value,
    dt: Value,
    rise_slope: Value,
    fall_slope: Value,
) -> (Value, Value) {
    if dt <= 0.0 || !dt.is_finite() {
        return (input, 1.0);
    }

    let slope = (input - old_input) / dt;
    if slope >= 0.0 {
        let out_slew = old_output + rise_slope * dt;
        if input < old_output - fall_slope * dt {
            (old_output - fall_slope * dt, 0.0)
        } else if slope > rise_slope || (slope < rise_slope && out_slew <= input) {
            (out_slew, 0.0)
        } else {
            (input, 1.0)
        }
    } else {
        let out_slew = old_output - fall_slope * dt;
        if input > old_output + rise_slope * dt {
            (old_output + rise_slope * dt, 0.0)
        } else if -slope > fall_slope || (-slope < fall_slope && out_slew > input) {
            (out_slew, 0.0)
        } else {
            (input, 1.0)
        }
    }
}

impl CodeModel for SlewRateFollower {
    fn name(&self) -> &str {
        "slew"
    }

    fn description(&self) -> &str {
        "Slew-rate limited follower"
    }

    fn limits_output_rate(&self) -> bool {
        true
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                broad_scalar_analog_input_port("in", "Analog input"),
                scalar_analog_output_port("out", "Slewed output"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("rise_slope", 1.0e-9).with_description("Rising slew limit"),
                ParamSpec::real("fall_slope", 1.0e-9).with_description("Falling slew limit"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        slew_rate_param(ctx, "rise_slope")?;
        slew_rate_param(ctx, "fall_slope")?;
        ctx.allocate_states(2);
        ctx.set_initial_state(SLEW_INPUT, 0.0);
        ctx.set_initial_state(SLEW_OUTPUT, 0.0);
        Ok(())
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let input = ctx.input("in");
        let rise_slope = slew_rate_param(ctx, "rise_slope")?;
        let fall_slope = slew_rate_param(ctx, "fall_slope")?;

        let (output, partial) = if ctx.is_dc() || ctx.time == 0.0 {
            (input, 1.0)
        } else {
            slew_step(
                input,
                ctx.state_prev(SLEW_INPUT),
                ctx.state_prev(SLEW_OUTPUT),
                (ctx.time - ctx.time_prev).max(0.0),
                rise_slope,
                fall_slope,
            )
        };
        // The follower's line is its input.
        let tangent = ctx.rate_limited_tangent(0, (output, partial), (input, 1.0));

        if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
            if ctx.is_dc() || ctx.time == 0.0 {
                ctx.set_initial_state(SLEW_INPUT, input);
                ctx.set_initial_state(SLEW_OUTPUT, output);
            } else {
                ctx.set_state(SLEW_INPUT, input);
                ctx.set_state(SLEW_OUTPUT, output);
            }
        }
        ctx.set_output_with_partial("out", tangent.0, tangent.1);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if output_port.eq_ignore_ascii_case("out") {
            vec![("in".to_string(), ctx.partial("out"))]
        } else {
            Vec::new()
        }
    }
}

//=============================================================================
// Analog Delay Line
//=============================================================================

/// Analog delay line compatible with the official XSPICE `delay` interface.
#[derive(Debug, Default)]
pub struct AnalogDelayLine;

const DELAY_HISTORY: &str = "delay";
const DELAY_CONTROL_PARTIAL: usize = 0;
const DELAY_EVICTED: usize = 0;

fn delay_buffer_size(ctx: &CmContext) -> CmResult<usize> {
    if !ctx.param_was_provided("buffer_size") {
        return Ok(usize::MAX);
    }
    Ok(finite_analog_scalar_param(ctx, "delay", "buffer_size")?
        .round()
        .max(1.0) as usize)
}

#[derive(Clone, Copy)]
struct Delay {
    seconds: Value,
    maximum: Value,
    control_slope: Value,
}

impl Delay {
    /// Delay the signal and return the input and control partials. A trial
    /// reads its own present input if it brackets the target, without
    /// writing that trial point into accepted history.
    fn interpolate(
        self,
        ctx: &CmContext,
        input: Value,
        capacity: usize,
    ) -> CmResult<(Value, Value, Value)> {
        if self.seconds == 0.0 || ctx.time == 0.0 {
            return Ok((input, 1.0, 0.0));
        }
        let target = (ctx.time - self.seconds).max(0.0);
        let [earlier, later] = ctx.delay_bracket(DELAY_HISTORY, target);
        let Some((start, left)) = earlier else {
            let Some((time, first)) = later else {
                return Ok((input, 1.0, 0.0));
            };
            if ctx.int_state(DELAY_EVICTED) != 0 && time - target > Value::EPSILON * ctx.time.abs()
            {
                return Err(CmError::EvaluationError(format!(
                    "delay: buffer_size={capacity} lost the sample at {target:e} s. \
                     increase buffer_size or omit it to retain the full delay window"
                )));
            }
            return Ok((first, 0.0, 0.0));
        };
        let (end, right) = later.unwrap_or((ctx.time, input));
        let fraction = (target - start) / (end - start);
        let (output, control) =
            CmContext::delay_segment(left, right, fraction, end - start, self.control_slope);
        let present = if end == ctx.time { fraction } else { 0.0 };
        Ok((output, present, control))
    }
}

fn controlled_delay_bound(stop: Option<Value>, value: Value) -> Value {
    let mut bound = value.max(0.0);
    if let Some(tstop) = stop
        && bound > tstop
    {
        bound = tstop;
    }
    bound
}

fn delay_seconds(ctx: &CmContext, stop: Option<Value>) -> CmResult<Delay> {
    let delay = if analog_boolean_param(ctx, "delay", "has_delay_cnt")? {
        let raw_delmax_provided = ctx.param_was_provided("delmax");
        let raw_delmax = if raw_delmax_provided {
            finite_analog_scalar_param(ctx, "delay", "delmax")?
        } else {
            stop.unwrap_or_else(|| ctx.param("delmax"))
        };
        if !raw_delmax.is_finite() {
            return Err(CmError::InvalidParameter {
                name: "delmax".to_string(),
                message: format!("delay parameter must be finite, got {raw_delmax}"),
            });
        }
        let raw_delmin = finite_analog_scalar_param(ctx, "delay", "delmin")?;
        let delmin = if raw_delmax_provided && raw_delmax < 0.0 {
            // ngspice's cm_delay negative-delmax branch resets tdelmin before
            // reconciling max < min, so both bounds collapse to zero.
            0.0
        } else {
            controlled_delay_bound(stop, raw_delmin)
        };
        let delmax = controlled_delay_bound(stop, raw_delmax).max(delmin);
        let control = ctx.input("cntrl");
        let width = delmax - delmin;
        Delay {
            seconds: delmin + width * control.clamp(0.0, 1.0),
            maximum: delmax,
            control_slope: if control > 0.0 && control < 1.0 {
                width
            } else {
                0.0
            },
        }
    } else {
        let seconds = finite_analog_scalar_param(ctx, "delay", "delay")?.max(0.0);
        Delay {
            seconds,
            maximum: seconds,
            control_slope: 0.0,
        }
    };

    Ok(delay)
}

fn effective_delay(ctx: &CmContext) -> CmResult<Delay> {
    let mut delay = delay_seconds(ctx, ctx.transient_stop_time())?;
    let cutoff_step = ctx.transient_step_hint().unwrap_or(ctx.timestep);
    if cutoff_step.is_finite() && cutoff_step > 0.0 && delay.seconds < cutoff_step {
        delay.seconds = 0.0;
    }
    Ok(delay)
}

impl CodeModel for AnalogDelayLine {
    fn name(&self) -> &str {
        "delay"
    }

    fn description(&self) -> &str {
        "Analog delay line"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                scalar_analog_port(
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    vec![
                        PortType::Voltage,
                        PortType::DifferentialVoltage,
                        PortType::VoltageName,
                    ],
                    false,
                    "Analog input",
                ),
                scalar_analog_port(
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    vec![PortType::Voltage, PortType::DifferentialVoltage],
                    false,
                    "Delayed output",
                ),
                scalar_analog_port(
                    "cntrl",
                    PortDirection::In,
                    PortType::Voltage,
                    vec![
                        PortType::Voltage,
                        PortType::DifferentialVoltage,
                        PortType::Current,
                        PortType::DifferentialCurrent,
                    ],
                    true,
                    "Delay control input",
                ),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("delay", 0.0).with_description("Delay time"),
                ParamSpec::integer("buffer_size", 1024)
                    .with_description("Optional history sample limit, minimum 1. Omit to retain the full delay window"),
                ParamSpec::boolean("has_delay_cnt", false)
                    .with_description("Use the control input for delay time"),
                ParamSpec::real("delmin", 0.0)
                    .with_description("Minimum controlled delay, clamped to nonnegative"),
                ParamSpec::real("delmax", 0.0)
                    .with_description("Maximum controlled delay, clamped to nonnegative"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        validate_analog_scalar_params(ctx, "delay", &["delay", "delmin", "delmax"])?;
        analog_boolean_param(ctx, "delay", "has_delay_cnt")?;
        delay_buffer_size(ctx)?;
        ctx.allocate_states(1);
        ctx.allocate_int_states(1);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let input = ctx.input("in");
        if ctx.is_dc() || ctx.is_ac() {
            ctx.set_state(DELAY_CONTROL_PARTIAL, 0.0);
            ctx.set_output_with_partial("out", input, 1.0);
            return Ok(());
        }

        let delay = effective_delay(ctx)?;
        let capacity = delay_buffer_size(ctx)?;
        if matches!(
            ctx.evaluation_phase(),
            EvaluationPhase::DirectEvaluation | EvaluationPhase::AcceptedStep
        ) && ctx.record_delay_sample(DELAY_HISTORY, input, delay.maximum, capacity)
        {
            ctx.set_int_state(DELAY_EVICTED, 1);
        }
        let (output, partial, control) = delay.interpolate(ctx, input, capacity)?;
        ctx.set_output_with_partial("out", output, partial);
        ctx.set_state(DELAY_CONTROL_PARTIAL, control);
        Ok(())
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if output_port.eq_ignore_ascii_case("out") {
            let mut partials = vec![("in".to_string(), ctx.partial("out"))];
            let control = ctx.state(DELAY_CONTROL_PARTIAL);
            if control != 0.0 {
                partials.push(("cntrl".to_string(), control));
            }
            partials
        } else {
            Vec::new()
        }
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        // The DC input is constant, so varying the control alone contributes
        // no first-order term. AC has no transient step or stop-time cutoff.
        let delay = delay_seconds(ctx, None).map_or(Value::NAN, |delay| delay.seconds);
        let response = crate::numerics::delay_phasor(frequency, delay);
        vec![("in".to_string(), response)]
    }
}

//=============================================================================
// Analog State Return
//=============================================================================

/// Analog state return compatible with the official XSPICE `astate` interface.
#[derive(Debug, Default)]
pub struct AnalogStateReturn;

const ASTATE_HISTORY_DEPTH: usize = 3;
const ASTATE_STATE1: usize = 0;
const ASTATE_STATE2: usize = 1;
const ASTATE_STATE3: usize = 2;
const ASTATE_OUTVAL: usize = 3;
const ASTATE_XVAL1: usize = 4;
const ASTATE_XVAL2: usize = 5;
const ASTATE_XVAL3: usize = 6;
const ASTATE_STATE_COUNT: usize = 7;

fn astate_number(ctx: &CmContext) -> CmResult<usize> {
    let value = ctx.param("astate_no");
    if !value.is_finite() {
        return Err(CmError::EvaluationError(format!(
            "astate: astate_no must be finite, got {value}"
        )));
    }

    let number = value.round().clamp(0.0, ASTATE_HISTORY_DEPTH as Value);
    Ok(number as usize)
}

impl CodeModel for AnalogStateReturn {
    fn name(&self) -> &str {
        "astate"
    }

    fn description(&self) -> &str {
        "Analog state return"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                scalar_analog_port(
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    vec![
                        PortType::Voltage,
                        PortType::DifferentialVoltage,
                        PortType::VoltageName,
                        PortType::Current,
                        PortType::DifferentialCurrent,
                    ],
                    false,
                    "Analog input",
                ),
                scalar_analog_output_port("out", "Selected previous analog input state"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::integer("astate_no", 1)
                    .with_description("Previous input state number to return, clamped to 0..3"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(ASTATE_STATE_COUNT);
        Ok(())
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let input = ctx.input("in");
        let state_number = astate_number(ctx)?;

        if ctx.is_dc() || ctx.is_ac() || state_number == 0 {
            ctx.set_output_with_partial("out", input, 1.0);
            return Ok(());
        }

        let mut state1 = ctx.state(ASTATE_STATE1);
        let mut state2 = ctx.state(ASTATE_STATE2);
        let mut state3 = ctx.state(ASTATE_STATE3);
        let mut outval = ctx.state(ASTATE_OUTVAL);
        let mut xval1 = ctx.state(ASTATE_XVAL1);
        let mut xval2 = ctx.state(ASTATE_XVAL2);
        let mut xval3 = ctx.state(ASTATE_XVAL3);

        if ctx.time == xval1 {
            outval = match state_number {
                1 => state1,
                2 => state2,
                3 => state3,
                _ => input,
            };
        } else if ctx.time > xval1 {
            // Select from the pre-shift accepted history. ngspice reaches
            // the same value on its repeated call at this timepoint; RSpice
            // evaluates rollbackable trials without mutating model state.
            outval = match state_number {
                1 => state1,
                2 => state2,
                3 => state3,
                _ => input,
            };
            state3 = state2;
            state2 = state1;
            state1 = input;

            xval3 = xval2;
            xval2 = xval1;
            xval1 = ctx.time;
        } else if ctx.time == 0.0 {
            state1 = input;
            outval = input;
            xval1 = 0.0;
        } else if ctx.time < xval1 {
            state1 = input;
            xval1 = ctx.time;
        }

        if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
            ctx.set_state(ASTATE_STATE1, state1);
            ctx.set_state(ASTATE_STATE2, state2);
            ctx.set_state(ASTATE_STATE3, state3);
            ctx.set_state(ASTATE_OUTVAL, outval);
            ctx.set_state(ASTATE_XVAL1, xval1);
            ctx.set_state(ASTATE_XVAL2, xval2);
            ctx.set_state(ASTATE_XVAL3, xval3);
        }
        ctx.set_output_with_partial("out", outval, 0.0);
        Ok(())
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if output_port.eq_ignore_ascii_case("out") {
            vec![("in".to_string(), ctx.partial("out"))]
        } else {
            Vec::new()
        }
    }
}

//=============================================================================
// One-Shot Pulse Source
//=============================================================================

/// Analog one-shot compatible with the official XSPICE `oneshot` interface.
#[derive(Debug, Default)]
pub struct AnalogOneShot;

const ONESHOT_T1: usize = 0;
const ONESHOT_T2: usize = 1;
const ONESHOT_T3: usize = 2;
const ONESHOT_T4: usize = 3;
const ONESHOT_SET: usize = 4;
const ONESHOT_STATE: usize = 5;
const ONESHOT_CLOCK: usize = 6;
const ONESHOT_OUTPUT_OLD: usize = 7;
const ONESHOT_LOCKED: usize = 8;
const ONESHOT_TRAN_INIT: usize = 9;
const ONESHOT_STATE_COUNT: usize = 10;
const ONESHOT_MIN_EDGE_TIME: Value = 1.0e-12;
const ONESHOT_TABLE_RESOURCE: &str = "xspice.oneshot.table";
const ONESHOT_TABLE_UNSET_UPPER_INDEX: usize = usize::MAX;
const ONESHOT_TABLE_CURSOR_LINEAR_STEPS: usize = 8;

#[derive(Debug, Clone, Copy)]
struct OneShotPoint {
    control: Value,
    pulse_width: Value,
}

#[derive(Debug)]
struct OneShotTableData {
    points: Vec<OneShotPoint>,
    strictly_increasing_control: bool,
    last_upper_index: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OneShotTableSignature {
    controls_revision: Option<u64>,
    widths_revision: Option<u64>,
}

#[derive(Debug, Clone)]
struct OneShotTableResource {
    signature: OneShotTableSignature,
    result: CmResult<Option<Arc<OneShotTableData>>>,
}

fn analog_signal_port(name: &str, direction: PortDirection, nullable: bool) -> PortSpec {
    let allowed_types = match direction {
        PortDirection::In => vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::VoltageName,
            PortType::Current,
            PortType::DifferentialCurrent,
        ],
        PortDirection::Out => vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ],
        PortDirection::InOut => vec![PortType::Voltage, PortType::DifferentialVoltage],
    };
    scalar_analog_port(
        name,
        direction,
        PortType::Voltage,
        allowed_types,
        nullable,
        "",
    )
}

fn oneshot_ports() -> &'static [PortSpec] {
    use std::sync::OnceLock;
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            analog_signal_port("clk", PortDirection::In, false).with_description("Clock input"),
            scalar_analog_port(
                "cntl_in",
                PortDirection::In,
                PortType::Voltage,
                vec![
                    PortType::Voltage,
                    PortType::VoltageName,
                    PortType::DifferentialVoltage,
                    PortType::Current,
                    PortType::DifferentialCurrent,
                ],
                true,
                "Pulse-width control input",
            ),
            analog_signal_port("clear", PortDirection::In, true).with_description("Clear input"),
            analog_signal_port("out", PortDirection::Out, false).with_description("Pulse output"),
        ]
    })
}

fn oneshot_params() -> &'static [ParamSpec] {
    use std::sync::OnceLock;
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real_vector("cntl_array", vec![0.0, 1.0])
                .with_vector_min_len(2)
                .with_description("Control input table"),
            ParamSpec::real_vector("pw_array", vec![1.0e-6, 0.999_999_9])
                .with_vector_min_len(2)
                .with_description("Pulse-width table"),
            ParamSpec::real("clk_trig", 0.5).with_description("Clock trigger threshold"),
            ParamSpec::boolean("pos_edge_trig", true)
                .with_description("Trigger on positive edge when true"),
            ParamSpec::real("out_low", 0.0).with_description("Low output level"),
            ParamSpec::real("out_high", 1.0).with_description("High output level"),
            ParamSpec::real("rise_time", 1.0e-9).with_description("Output rise time"),
            ParamSpec::real("rise_delay", 1.0e-9)
                .with_description("Delay from trigger to rising edge"),
            ParamSpec::real("fall_delay", 1.0e-9)
                .with_description("Delay from pulse-width end to falling edge"),
            ParamSpec::real("fall_time", 1.0e-9).with_description("Output fall time"),
            ParamSpec::boolean("retrig", false).with_description("Allow retriggering"),
            ParamSpec::boolean("clk_from_op", false).with_description(
                "Take the clock's operating-point value as its level before the first time \
                 point, not 0 V, so a clock resting past clk_trig does not fire at power-up",
            ),
        ]
    })
}

fn oneshot_invalid_param(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn reserve_oneshot_points(point_count: usize) -> CmResult<Vec<OneShotPoint>> {
    let mut table = Vec::new();
    table.try_reserve_exact(point_count).map_err(|err| {
        oneshot_invalid_param(
            "cntl_array/pw_array",
            format!("unable to reserve {point_count} one-shot point(s): {err}"),
        )
    })?;
    Ok(table)
}

fn oneshot_table_signature(ctx: &CmContext) -> OneShotTableSignature {
    OneShotTableSignature {
        controls_revision: ctx.real_vector_param_revision("cntl_array"),
        widths_revision: ctx.real_vector_param_revision("pw_array"),
    }
}

fn oneshot_table_signature_matches(ctx: &CmContext, signature: &OneShotTableSignature) -> bool {
    oneshot_table_signature(ctx) == *signature
}

fn oneshot_table_optional_uncached(ctx: &CmContext) -> CmResult<Option<Vec<OneShotPoint>>> {
    let controls = ctx
        .real_vector_param("cntl_array")
        .ok_or_else(|| CmError::MissingParameter("cntl_array".to_string()))?;
    let widths = ctx
        .real_vector_param("pw_array")
        .ok_or_else(|| CmError::MissingParameter("pw_array".to_string()))?;

    if controls.len() < 2 {
        return Err(oneshot_invalid_param(
            "cntl_array",
            format!(
                "cntl_array and pw_array require at least 2 points, got {}",
                controls.len()
            ),
        ));
    }
    if controls.len() != widths.len() {
        return Err(oneshot_invalid_param(
            "cntl_array/pw_array",
            format!(
                "cntl_array length must match pw_array length, got {}/{}",
                controls.len(),
                widths.len()
            ),
        ));
    }

    let mut table = reserve_oneshot_points(controls.len())?;
    for (idx, (&control, &pulse_width)) in controls.iter().zip(widths).enumerate() {
        if !control.is_finite() {
            return Err(oneshot_invalid_param(
                "cntl_array",
                format!("point {idx} must be finite, got {control}"),
            ));
        }
        if !pulse_width.is_finite() {
            return Err(oneshot_invalid_param(
                "pw_array",
                format!("point {idx} must be finite, got {pulse_width}"),
            ));
        }
        table.push(OneShotPoint {
            control,
            pulse_width: pulse_width.max(0.0),
        });
    }

    Ok(Some(table))
}

fn oneshot_table_data(points: Vec<OneShotPoint>) -> OneShotTableData {
    let strictly_increasing_control = points
        .windows(2)
        .all(|pair| pair[0].control < pair[1].control);
    OneShotTableData {
        points,
        strictly_increasing_control,
        last_upper_index: AtomicUsize::new(ONESHOT_TABLE_UNSET_UPPER_INDEX),
    }
}

fn oneshot_table_optional(ctx: &mut CmContext) -> CmResult<Option<Arc<OneShotTableData>>> {
    if let Some(resource) = ctx.resource::<OneShotTableResource>(ONESHOT_TABLE_RESOURCE)
        && oneshot_table_signature_matches(ctx, &resource.signature)
    {
        return resource.result.clone();
    }

    let signature = oneshot_table_signature(ctx);
    let result = oneshot_table_optional_uncached(ctx)
        .map(|table| table.map(oneshot_table_data).map(Arc::new));
    ctx.set_resource(
        ONESHOT_TABLE_RESOURCE,
        Arc::new(OneShotTableResource {
            signature,
            result: result.clone(),
        }),
    );
    result
}

fn interpolate_oneshot_pulse_width_linear_scan(table: &[OneShotPoint], control: Value) -> Value {
    let first = table[0];
    let last = table[table.len() - 1];
    if control <= first.control {
        interpolate_oneshot_segment(table[0], table[1], control).max(0.0)
    } else if control >= last.control {
        interpolate_oneshot_segment(table[table.len() - 2], last, control)
    } else {
        let mut pulse_width = None;
        for window in table.windows(2) {
            let left = window[0];
            let right = window[1];
            if control >= left.control && control < right.control {
                pulse_width = Some(interpolate_oneshot_segment(left, right, control));
            }
        }
        pulse_width.unwrap_or(last.pulse_width)
    }
}

fn oneshot_interval_contains(points: &[OneShotPoint], upper_index: usize, control: Value) -> bool {
    debug_assert!(upper_index > 0);
    debug_assert!(upper_index < points.len());
    points[upper_index - 1].control <= control && control <= points[upper_index].control
}

fn oneshot_upper_index_binary(points: &[OneShotPoint], control: Value) -> usize {
    points.partition_point(|point| point.control <= control)
}

fn oneshot_upper_index_with_cursor(table: &OneShotTableData, control: Value) -> usize {
    let points = table.points.as_slice();
    let point_count = points.len();
    let mut upper_index = table.last_upper_index.load(Ordering::Relaxed);

    if upper_index == ONESHOT_TABLE_UNSET_UPPER_INDEX
        || upper_index == 0
        || upper_index >= point_count
    {
        upper_index = oneshot_upper_index_binary(points, control);
        table.last_upper_index.store(upper_index, Ordering::Relaxed);
        return upper_index;
    }

    if oneshot_interval_contains(points, upper_index, control) {
        return upper_index;
    }

    let mut steps = 0;
    if control > points[upper_index].control {
        while upper_index + 1 < point_count
            && control > points[upper_index].control
            && steps < ONESHOT_TABLE_CURSOR_LINEAR_STEPS
        {
            upper_index += 1;
            steps += 1;
        }
    } else {
        while upper_index > 1
            && control < points[upper_index - 1].control
            && steps < ONESHOT_TABLE_CURSOR_LINEAR_STEPS
        {
            upper_index -= 1;
            steps += 1;
        }
    }

    if !oneshot_interval_contains(points, upper_index, control) {
        upper_index = oneshot_upper_index_binary(points, control);
    }
    table.last_upper_index.store(upper_index, Ordering::Relaxed);
    upper_index
}

fn interpolate_oneshot_pulse_width(table: &OneShotTableData, control: Value) -> Value {
    let points = table.points.as_slice();
    if !table.strictly_increasing_control {
        return interpolate_oneshot_pulse_width_linear_scan(points, control);
    }

    let first = points[0];
    let last = points[points.len() - 1];
    if control <= first.control {
        interpolate_oneshot_segment(points[0], points[1], control).max(0.0)
    } else if control >= last.control {
        interpolate_oneshot_segment(points[points.len() - 2], last, control)
    } else {
        let upper = oneshot_upper_index_with_cursor(table, control);
        interpolate_oneshot_segment(points[upper - 1], points[upper], control)
    }
}

fn interpolate_oneshot_segment(left: OneShotPoint, right: OneShotPoint, control: Value) -> Value {
    super::interpolate_segment(
        (left.control, left.pulse_width),
        (right.control, right.pulse_width),
        control,
    )
}

fn oneshot_levels(ctx: &CmContext) -> CmResult<(Value, Value)> {
    let low = ctx.param("out_low");
    let high = ctx.param("out_high");
    if !low.is_finite() {
        return Err(oneshot_invalid_param(
            "out_low",
            format!("value must be finite, got {low}"),
        ));
    }
    if !high.is_finite() {
        return Err(oneshot_invalid_param(
            "out_high",
            format!("value must be finite, got {high}"),
        ));
    }
    Ok((low, high))
}

fn oneshot_finite_param(ctx: &CmContext, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(oneshot_invalid_param(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value)
}

fn oneshot_control_input(ctx: &CmContext) -> CmResult<Value> {
    if ctx.port_width("cntl_in") == 0 {
        return Ok(0.0);
    }

    let control = ctx.input("cntl_in");
    if !control.is_finite() {
        return Err(CmError::EvaluationError(format!(
            "oneshot: cntl_in must be finite, got {control}"
        )));
    }
    Ok(control)
}

fn reset_oneshot_state(ctx: &mut CmContext, output_low: Value) {
    ctx.set_state(ONESHOT_T1, -1.0);
    ctx.set_state(ONESHOT_T2, -1.0);
    ctx.set_state(ONESHOT_T3, -1.0);
    ctx.set_state(ONESHOT_T4, -1.0);
    ctx.set_state(ONESHOT_SET, 0.0);
    ctx.set_state(ONESHOT_STATE, 0.0);
    ctx.set_state(ONESHOT_CLOCK, 0.0);
    ctx.set_state(ONESHOT_OUTPUT_OLD, output_low);
    ctx.set_state(ONESHOT_LOCKED, 0.0);
    ctx.set_state(ONESHOT_TRAN_INIT, 0.0);
}

/// Re-issue the one-shot's own timepoints for the next transient advance.
///
/// The stepper's runtime schedule is replaced from accepted model state on
/// every step, so a time requested once at the triggering step is gone by the
/// following one. Every evaluation therefore re-offers whatever the one-shot
/// still needs, and times already behind the solver are dropped: no timepoint
/// can render the past.
fn request_oneshot_breakpoints(ctx: &mut CmContext, times: &[Value]) {
    for &time in times {
        // Behind the clock, not ahead of it: a step landed early moves the
        // clock back, so it never drops a time the one-shot is still owed.
        if time >= ctx.time - 1.0e-18 {
            ctx.request_breakpoint(time);
        }
    }
}

fn oneshot_output_below_or_at_official(value: Value, target: Value) -> bool {
    value - target < 1.0e-20
}

/// Extrapolate the clock's arrival at `trigger` from the last accepted pair of
/// samples.
///
/// Every one-shot edge time is measured from the crossing, so the crossing has
/// to become a timepoint before the solver walks past it. Detected after the
/// fact, the whole rise window can already lie behind the step that found it,
/// leaving the configured `rise_time` unrepresented in the waveform and the
/// apparent firing instant equal to whatever the local timestep happened to be.
/// The estimate is self-correcting: it is recomputed from each accepted step, so
/// a curved clock converges onto its own crossing as it approaches, and a clock
/// that turns away costs one unused timepoint.
fn oneshot_predicted_trigger_time(
    ctx: &CmContext,
    old_clock: Value,
    clock: Value,
    trigger: Value,
    positive_edge: bool,
) -> Option<Value> {
    let dt = ctx.time - ctx.time_prev;
    if !(dt.is_finite() && dt > 0.0 && clock.is_finite() && old_clock.is_finite()) {
        return None;
    }
    let approaching = if positive_edge {
        clock <= trigger && clock > old_clock
    } else {
        clock >= trigger && clock < old_clock
    };
    if !approaching {
        return None;
    }
    let crossing =
        super::interpolate_segment((clock, ctx.time), (old_clock, ctx.time_prev), trigger);
    (crossing.is_finite() && crossing > ctx.time).then_some(crossing)
}

fn oneshot_trigger_crossing_time(
    ctx: &CmContext,
    old_clock: Value,
    clock: Value,
    trigger: Value,
) -> Value {
    crate::xspice::threshold_crossing::threshold_crossing_time(
        ctx.time,
        ctx.time_prev,
        ctx.time - ctx.time_prev,
        old_clock,
        clock,
        trigger,
    )
}

impl CodeModel for AnalogOneShot {
    fn name(&self) -> &str {
        "oneshot"
    }

    fn description(&self) -> &str {
        "Analog one-shot pulse generator"
    }

    fn ports(&self) -> &[PortSpec] {
        oneshot_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        oneshot_params()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        if oneshot_table_optional(ctx)?.is_none() {
            return Ok(());
        }
        let (output_low, _) = oneshot_levels(ctx)?;
        for name in [
            "clk_trig",
            "rise_delay",
            "fall_delay",
            "rise_time",
            "fall_time",
        ] {
            oneshot_finite_param(ctx, name)?;
        }
        analog_boolean_param(ctx, "oneshot", "pos_edge_trig")?;
        analog_boolean_param(ctx, "oneshot", "retrig")?;
        analog_boolean_param(ctx, "oneshot", "clk_from_op")?;
        ctx.allocate_states(ONESHOT_STATE_COUNT);
        reset_oneshot_state(ctx, output_low);
        for index in 0..ONESHOT_STATE_COUNT {
            ctx.set_initial_state(index, ctx.state(index));
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Some(table) = oneshot_table_optional(ctx)? else {
            return Ok(());
        };
        let (output_low, output_high) = oneshot_levels(ctx)?;
        let trigger = oneshot_finite_param(ctx, "clk_trig")?;
        let rise_delay = oneshot_finite_param(ctx, "rise_delay")?;
        let fall_delay = oneshot_finite_param(ctx, "fall_delay")?;
        let rise_time = oneshot_finite_param(ctx, "rise_time")?.max(ONESHOT_MIN_EDGE_TIME);
        let fall_time = oneshot_finite_param(ctx, "fall_time")?.max(ONESHOT_MIN_EDGE_TIME);

        if ctx.is_dc() {
            reset_oneshot_state(ctx, output_low);
            ctx.set_output_with_partial("out", output_low, 0.0);
            return Ok(());
        }
        if ctx.is_ac() {
            ctx.set_output_with_partial("out", 0.0, 0.0);
            return Ok(());
        }

        let mut time1 = ctx.state_prev(ONESHOT_T1);
        let mut time2 = ctx.state_prev(ONESHOT_T2);
        let mut time3 = ctx.state_prev(ONESHOT_T3);
        let mut time4 = ctx.state_prev(ONESHOT_T4);
        let mut set = ctx.state_prev(ONESHOT_SET) > 0.5;
        let mut state = ctx.state_prev(ONESHOT_STATE) > 0.5;
        let mut locked = ctx.state_prev(ONESHOT_LOCKED) > 0.5;
        let previous_output = ctx.state_prev(ONESHOT_OUTPUT_OLD);
        let clock = ctx.input("clk");
        // Before its first accepted point the one-shot has no previous clock.
        // ngspice takes 0 V there, so a clock resting past `clk_trig` fires
        // at power-up. With `clk_from_op` the clock at that point, the
        // operating point's, is its own previous value: a resting clock is
        // no edge, and the first step compares against it.
        let old_clock = if ctx.state_prev(ONESHOT_TRAN_INIT) > 0.5 {
            ctx.state_prev(ONESHOT_CLOCK)
        } else if analog_boolean_param(ctx, "oneshot", "clk_from_op")? {
            clock
        } else {
            0.0
        };
        let commit_state = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
        let mut trigger_time = None;

        let mut output = output_low;
        if ctx.port_width("clear") > 0 && ctx.input("clear") > trigger {
            time1 = -1.0;
            time2 = -1.0;
            time3 = -1.0;
            time4 = -1.0;
            set = false;
            state = false;
            locked = false;
        } else {
            let control = oneshot_control_input(ctx)?;
            let pulse_width = interpolate_oneshot_pulse_width(table.as_ref(), control);
            let positive_edge = analog_boolean_param(ctx, "oneshot", "pos_edge_trig")?;
            let retrigger = analog_boolean_param(ctx, "oneshot", "retrig")?;

            // A clock that reaches `clk_trig` fires on that point. The
            // predicted crossing is offered as a timepoint, so the stepper
            // can land with the clock exactly on the trigger; waiting for it
            // to pass dated the firing back onto that point from the next
            // step, with the whole rise window already behind the solver.
            if positive_edge {
                if !set {
                    if clock > old_clock && clock >= trigger {
                        state = true;
                        set = true;
                        trigger_time = Some(oneshot_trigger_crossing_time(
                            ctx, old_clock, clock, trigger,
                        ));
                    }
                } else if clock < old_clock && clock < trigger {
                    set = false;
                }
            } else if !set {
                if clock < old_clock && clock <= trigger {
                    state = true;
                    set = true;
                    trigger_time = Some(oneshot_trigger_crossing_time(
                        ctx, old_clock, clock, trigger,
                    ));
                }
            } else if clock > old_clock && clock > trigger {
                set = false;
            }

            if state && oneshot_output_below_or_at_official(previous_output, output_low) && !locked
            {
                let edge_time = trigger_time.unwrap_or(ctx.time);
                time1 = edge_time + rise_delay;
                time2 = time1 + rise_time;
                time3 = time2 + pulse_width + fall_delay;
                time4 = time3 + fall_time;
                if !retrigger {
                    locked = true;
                }
                state = false;
            } else if state
                && oneshot_output_below_or_at_official(previous_output, output_high)
                && !locked
            {
                let edge_time = trigger_time.unwrap_or(ctx.time);
                time3 = edge_time + pulse_width + rise_delay + fall_delay + rise_time;
                time4 = time3 + fall_time;
                state = false;
            }

            if state && locked {
                state = false;
            }

            if ctx.time < time1 {
                output = output_low;
            } else if time1 <= ctx.time && ctx.time < time2 {
                output = output_low
                    + ((ctx.time - time1) / (time2 - time1)) * (output_high - output_low);
            } else if time2 <= ctx.time && ctx.time < time3 {
                output = output_high;
            } else if time3 <= ctx.time && ctx.time < time4 {
                output = output_high
                    + ((ctx.time - time3) / (time4 - time3)) * (output_low - output_high);
            } else {
                output = output_low;
                if !retrigger {
                    locked = false;
                }
            }

            if commit_state {
                request_oneshot_breakpoints(ctx, &[time1, time2, time3, time4]);
                // An armed one-shot also needs the crossing itself, which no
                // other device in the deck has a reason to schedule.
                if !set
                    && !locked
                    && let Some(crossing) = oneshot_predicted_trigger_time(
                        ctx,
                        old_clock,
                        clock,
                        trigger,
                        positive_edge,
                    )
                {
                    request_oneshot_breakpoints(ctx, &[crossing]);
                }
            }
        }

        if commit_state {
            ctx.set_state(ONESHOT_T1, time1);
            ctx.set_state(ONESHOT_T2, time2);
            ctx.set_state(ONESHOT_T3, time3);
            ctx.set_state(ONESHOT_T4, time4);
            ctx.set_state(ONESHOT_SET, if set { 1.0 } else { 0.0 });
            ctx.set_state(ONESHOT_STATE, if state { 1.0 } else { 0.0 });
            ctx.set_state(ONESHOT_CLOCK, clock);
            ctx.set_state(ONESHOT_OUTPUT_OLD, output);
            ctx.set_state(ONESHOT_LOCKED, if locked { 1.0 } else { 0.0 });
            ctx.set_state(ONESHOT_TRAN_INIT, 1.0);
        }
        ctx.set_output_with_partial("out", output, 0.0);
        Ok(())
    }

    fn ac_gain(&self, _ctx: &CmContext) -> Vec<Value> {
        vec![0.0]
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }
}

pub(super) fn smooth_corner(
    x_input: Value,
    x_center: Value,
    y_center: Value,
    domain: Value,
    lower_slope: Value,
    upper_slope: Value,
) -> (Value, Value) {
    let x_upper = x_center + domain;
    let y_upper = y_center + upper_slope * domain;
    let a = ((upper_slope - lower_slope) / 4.0) / domain;
    let b = upper_slope - 2.0 * a * x_upper;
    let c = y_upper - a * x_upper * x_upper - b * x_upper;
    let y_output = a * x_input * x_input + b * x_input + c;
    let dy_dx = 2.0 * a * x_input + b;
    (y_output, dy_dx)
}

pub(super) fn smooth_discontinuity(
    x_input: Value,
    x_lower: Value,
    y_lower: Value,
    x_upper: Value,
    y_upper: Value,
) -> (Value, Value) {
    let x_center = (x_upper + x_lower) / 2.0;
    let y_center = (y_upper + y_lower) / 2.0;
    let center_slope = 2.0 * (y_upper - y_lower) / (x_upper - x_lower);

    if x_input < x_lower {
        (y_lower, 0.0)
    } else if x_input < x_center {
        let a = center_slope / (x_upper - x_lower);
        let b = center_slope - 2.0 * a * x_center;
        let c = y_center - a * x_center * x_center - b * x_center;
        (
            a * x_input * x_input + b * x_input + c,
            2.0 * a * x_input + b,
        )
    } else if x_input < x_upper {
        let a = -center_slope / (x_upper - x_lower);
        let b = -2.0 * a * x_upper;
        let c = y_upper - a * x_upper * x_upper - b * x_upper;
        (
            a * x_input * x_input + b * x_input + c,
            2.0 * a * x_input + b,
        )
    } else {
        (y_upper, 0.0)
    }
}

//=============================================================================
// Integrator
//=============================================================================

/// Continuous-time integrator: out = gain * integral(in) + out_ic
///
/// # Parameters
/// - `in_offset` - Input offset (default: 0.0)
/// - `gain` - Integration gain (default: 1.0)
/// - `out_lower_limit` - Lower saturation (default: -1e12)
/// - `out_upper_limit` - Upper saturation (default: 1e12)
/// - `limit_range` - Smoothing range near saturation limits (default: 1e-6)
/// - `out_ic` - Initial condition (default: 0.0)
///
/// # Ports
/// - `in` - Input to integrate
/// - `out` - Integrated output
pub(super) fn int() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "int",
        description: "Continuous-time integrator with saturation limits",
        ports: vec![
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
                description: "Input to integrate".to_string(),
            },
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
                description: "Integrated output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real("in_offset", 0.0).with_description("Input offset"),
            ParamSpec::real("gain", 1.0).with_description("Integration gain (1/time_constant)"),
            ParamSpec::real("out_lower_limit", -1e12)
                .required()
                .with_description("Lower output saturation limit"),
            ParamSpec::real("out_upper_limit", 1e12)
                .required()
                .with_description("Upper output saturation limit"),
            ParamSpec::real("limit_range", 1.0e-6)
                .with_description("Smoothing range near output limits"),
            ParamSpec::real("out_ic", 0.0).with_description("Initial output value"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(
                ctx,
                "int",
                &[
                    "in_offset",
                    "gain",
                    "out_lower_limit",
                    "out_upper_limit",
                    "limit_range",
                    "out_ic",
                ],
            )
        },
    }
}

//=============================================================================
// Differentiator
//=============================================================================

/// Continuous-time differentiator: out = gain * d(in)/dt
///
/// # Parameters
/// - `out_offset` - Output offset (default: 0.0)
/// - `gain` - Differentiation gain (default: 1.0)
/// - `out_lower_limit` - Lower saturation (default: -1e12)
/// - `out_upper_limit` - Upper saturation (default: 1e12)
/// - `limit_range` - Smoothing range near saturation limits (default: 1e-6)
///
/// # Ports
/// - `in` - Input to differentiate
/// - `out` - Differentiated output
pub(super) fn d_dt() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "d_dt",
        description: "Continuous-time differentiator with saturation limits",
        ports: vec![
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
                description: "Input to differentiate".to_string(),
            },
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
                description: "Differentiated output".to_string(),
            },
        ],
        parameters: vec![
            ParamSpec::real("out_offset", 0.0).with_description("Output offset voltage"),
            ParamSpec::real("gain", 1.0).with_description("Differentiation gain"),
            ParamSpec::real("out_lower_limit", -1e12)
                .required()
                .with_description("Lower output saturation limit"),
            ParamSpec::real("out_upper_limit", 1e12)
                .required()
                .with_description("Upper output saturation limit"),
            ParamSpec::real("limit_range", 1.0e-6)
                .with_description("Smoothing range near output limits"),
        ],
        check: |ctx| {
            validate_analog_scalar_params(
                ctx,
                "d_dt",
                &[
                    "out_offset",
                    "gain",
                    "out_lower_limit",
                    "out_upper_limit",
                    "limit_range",
                ],
            )
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::ParamType;

    fn param_summary(parameters: &[ParamSpec]) -> Vec<(&str, ParamType, Value, bool)> {
        parameters
            .iter()
            .map(|param| {
                (
                    param.name.as_str(),
                    param.param_type,
                    param.default,
                    param.required,
                )
            })
            .collect()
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

    fn v_vd_i_id_vnam_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
            PortType::VoltageName,
        ]
    }

    fn v_vd_vnam_i_id_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::VoltageName,
            PortType::Current,
            PortType::DifferentialCurrent,
        ]
    }

    fn v_vnam_vd_i_id_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::VoltageName,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ]
    }

    fn v_vd_i_id_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::Current,
            PortType::DifferentialCurrent,
        ]
    }

    fn v_vd_vnam_types() -> Vec<PortType> {
        vec![
            PortType::Voltage,
            PortType::DifferentialVoltage,
            PortType::VoltageName,
        ]
    }

    fn v_vd_types() -> Vec<PortType> {
        vec![PortType::Voltage, PortType::DifferentialVoltage]
    }

    fn assert_analog_ports(
        ports: &[PortSpec],
        expected: &[(&str, PortDirection, bool, Option<usize>)],
    ) {
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|(name, _, _, _)| *name)
                .collect::<Vec<_>>()
        );
        for (port, (_, direction, is_vector, min_len)) in ports.iter().zip(expected) {
            assert_eq!(port.direction, *direction, "{} direction", port.name);
            assert_eq!(
                port.default_type,
                PortType::Voltage,
                "{} default type",
                port.name
            );
            assert_eq!(port.is_vector, *is_vector, "{} vector flag", port.name);
            assert!(!port.null_allowed, "{} nullability", port.name);
            assert_eq!(port.vector_min_len, *min_len, "{} min length", port.name);
            assert_eq!(port.vector_max_len, None, "{} max length", port.name);

            if *direction == PortDirection::Out {
                assert_eq!(
                    port.allowed_types,
                    vec![
                        PortType::Voltage,
                        PortType::DifferentialVoltage,
                        PortType::Current,
                        PortType::DifferentialCurrent,
                    ],
                    "{} output allowed types",
                    port.name
                );
            } else {
                assert_eq!(
                    port.allowed_types,
                    vec![
                        PortType::Voltage,
                        PortType::DifferentialVoltage,
                        PortType::Current,
                        PortType::DifferentialCurrent,
                        PortType::VoltageName,
                    ],
                    "{} input allowed types",
                    port.name
                );
            }
        }
    }

    #[test]
    fn gain_metadata_matches_ngspice46_interface() {
        assert_analog_ports(
            &gain().ports,
            &[
                ("in", PortDirection::In, false, None),
                ("out", PortDirection::Out, false, None),
            ],
        );
        assert_eq!(
            param_summary(&gain().parameters),
            vec![
                ("in_offset", ParamType::Real, 0.0, false),
                ("gain", ParamType::Real, 1.0, false),
                ("out_offset", ParamType::Real, 0.0, false),
            ]
        );
    }

    #[test]
    fn vector_arithmetic_metadata_matches_ngspice46_interfaces() {
        for model in [summer(), mult()] {
            assert_analog_ports(
                &model.ports,
                &[
                    ("in", PortDirection::In, true, Some(2)),
                    ("out", PortDirection::Out, false, None),
                ],
            );
            assert_eq!(
                param_summary(&model.parameters),
                vec![
                    ("in_offset", ParamType::RealVector, 0.0, false),
                    ("in_gain", ParamType::RealVector, 0.0, false),
                    ("out_gain", ParamType::Real, 1.0, false),
                    ("out_offset", ParamType::Real, 0.0, false),
                ],
                "{}",
                model.name
            );
        }
    }

    #[test]
    fn arithmetic_models_reject_nonfinite_scalar_params() {
        for (model, param, value) in [
            (gain(), "gain", f64::NAN),
            (summer(), "out_gain", f64::INFINITY),
            (mult(), "out_offset", f64::NEG_INFINITY),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(param, value);

            let err = (model.check)(&ctx)
                .expect_err("nonfinite scalar arithmetic parameter must be rejected");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "{} {} produced {err:?}",
                model.name,
                param
            );
            assert!(
                err.to_string().contains(param),
                "{} error should name rejected parameter {param}: {err}",
                model.name
            );
        }
    }

    #[test]
    fn divide_rejects_nonfinite_scalar_params() {
        for (param, value) in [
            ("num_offset", f64::NAN),
            ("num_gain", f64::INFINITY),
            ("den_offset", f64::NEG_INFINITY),
            ("den_gain", f64::NAN),
            ("den_lower_limit", f64::INFINITY),
            ("den_domain", f64::NEG_INFINITY),
            ("out_gain", f64::NAN),
            ("out_offset", f64::INFINITY),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(param, value);

            let err =
                (divide().check)(&ctx).expect_err("divide must reject nonfinite scalar parameters");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "divide {param} produced {err:?}"
            );
            assert!(
                err.to_string().contains(param),
                "divide error should name rejected parameter {param}: {err}"
            );
        }
    }

    #[test]
    fn analog_boolean_params_reject_nonfinite_values() {
        assert_boolean_param_rejected(divide().check, "fraction", CmContext::new());
        assert_boolean_param_rejected(limit().check, "fraction", CmContext::new());
        assert_boolean_param_rejected(climit().check, "fraction", CmContext::new());

        let mut hyst_ctx = CmContext::new();
        hyst_ctx.set_param("in_high", 1.0);
        assert_boolean_param_rejected(hyst().check, "fraction", hyst_ctx);

        assert_boolean_param_rejected(
            |ctx| AnalogDelayLine.init(&mut ctx.clone()),
            "has_delay_cnt",
            CmContext::new(),
        );

        let mut oneshot_ctx = CmContext::new();
        oneshot_ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        oneshot_ctx.set_real_vector_param("pw_array", vec![1.0e-6, 1.0e-6]);
        assert_boolean_param_rejected(
            |ctx| AnalogOneShot.init(&mut ctx.clone()),
            "pos_edge_trig",
            oneshot_ctx,
        );

        let mut oneshot_ctx = CmContext::new();
        oneshot_ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        oneshot_ctx.set_real_vector_param("pw_array", vec![1.0e-6, 1.0e-6]);
        assert_boolean_param_rejected(
            |ctx| AnalogOneShot.init(&mut ctx.clone()),
            "retrig",
            oneshot_ctx,
        );
    }

    fn assert_boolean_param_rejected(
        check: impl Fn(&CmContext) -> CmResult<()>,
        param: &str,
        mut ctx: CmContext,
    ) {
        ctx.set_param(param, f64::NAN);
        let err = check(&ctx).expect_err("nonfinite analog boolean parameter must be rejected");
        assert!(
            matches!(&err, CmError::InvalidParameter { .. }),
            "{param} produced {err:?}"
        );
        assert!(
            err.to_string().contains(param),
            "the error should name rejected boolean parameter {param}: {err}"
        );
    }

    #[test]
    fn divide_metadata_matches_ngspice46_interface() {
        assert_eq!(divide().name, "divide");
        assert_analog_ports(
            &divide().ports,
            &[
                ("num", PortDirection::In, false, None),
                ("den", PortDirection::In, false, None),
                ("out", PortDirection::Out, false, None),
            ],
        );
        assert_eq!(
            param_summary(&divide().parameters),
            vec![
                ("num_offset", ParamType::Real, 0.0, false),
                ("num_gain", ParamType::Real, 1.0, false),
                ("den_offset", ParamType::Real, 0.0, false),
                ("den_gain", ParamType::Real, 1.0, false),
                ("den_lower_limit", ParamType::Real, 1.0e-10, false),
                ("den_domain", ParamType::Real, 1.0e-16, false),
                ("fraction", ParamType::Boolean, 0.0, false),
                ("out_gain", ParamType::Real, 1.0, false),
                ("out_offset", ParamType::Real, 0.0, false),
            ]
        );
    }

    #[test]
    fn limiter_metadata_matches_ngspice46_interfaces() {
        assert_analog_ports(
            &limit().ports,
            &[
                ("in", PortDirection::In, false, None),
                ("out", PortDirection::Out, false, None),
            ],
        );
        assert_eq!(
            param_summary(&limit().parameters),
            vec![
                ("in_offset", ParamType::Real, 0.0, false),
                ("gain", ParamType::Real, 1.0, false),
                ("out_lower_limit", ParamType::Real, -1.0e12, true),
                ("out_upper_limit", ParamType::Real, 1.0e12, true),
                ("limit_range", ParamType::Real, 1.0e-6, false),
                ("fraction", ParamType::Boolean, 0.0, false),
            ]
        );

        assert_analog_ports(
            &climit().ports,
            &[
                ("in", PortDirection::In, false, None),
                ("cntl_upper", PortDirection::In, false, None),
                ("cntl_lower", PortDirection::In, false, None),
                ("out", PortDirection::Out, false, None),
            ],
        );
        assert_eq!(
            param_summary(&climit().parameters),
            vec![
                ("in_offset", ParamType::Real, 0.0, false),
                ("gain", ParamType::Real, 1.0, false),
                ("upper_delta", ParamType::Real, 0.0, false),
                ("lower_delta", ParamType::Real, 0.0, false),
                ("limit_range", ParamType::Real, 1.0e-6, false),
                ("fraction", ParamType::Boolean, 0.0, false),
            ]
        );
    }

    #[test]
    fn analog_dynamic_metadata_matches_ngspice46_interfaces() {
        assert_eq!(
            port_summary(&hyst().ports),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_i_id_vnam_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(&hyst().parameters),
            vec![
                ("in_low", ParamType::Real, 0.0, false),
                ("in_high", ParamType::Real, 1.0, false),
                ("hyst", ParamType::Real, 0.1, false),
                ("out_lower_limit", ParamType::Real, 0.0, false),
                ("out_upper_limit", ParamType::Real, 1.0, false),
                ("input_domain", ParamType::Real, 0.01, false),
                ("fraction", ParamType::Boolean, 1.0, false),
            ]
        );

        assert_eq!(
            port_summary(SlewRateFollower.ports()),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_i_id_vnam_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(SlewRateFollower.parameters()),
            vec![
                ("rise_slope", ParamType::Real, 1.0e-9, false),
                ("fall_slope", ParamType::Real, 1.0e-9, false),
            ]
        );

        assert_eq!(
            port_summary(AnalogDelayLine.ports()),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_vnam_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "cntrl",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    true,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(AnalogDelayLine.parameters()),
            vec![
                ("delay", ParamType::Real, 0.0, false),
                ("buffer_size", ParamType::Integer, 1024.0, false),
                ("has_delay_cnt", ParamType::Boolean, 0.0, false),
                ("delmin", ParamType::Real, 0.0, false),
                ("delmax", ParamType::Real, 0.0, false),
            ]
        );

        assert_eq!(
            port_summary(AnalogStateReturn.ports()),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_vnam_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(AnalogStateReturn.parameters()),
            vec![("astate_no", ParamType::Integer, 1.0, false)]
        );
    }

    #[test]
    fn oneshot_metadata_matches_ngspice46_interface() {
        assert_eq!(
            port_summary(AnalogOneShot.ports()),
            vec![
                (
                    "clk",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_vnam_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "cntl_in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vnam_vd_i_id_types(),
                    false,
                    true,
                    None,
                    None,
                ),
                (
                    "clear",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_vnam_i_id_types(),
                    false,
                    true,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );

        let params = AnalogOneShot.parameters();
        assert_eq!(
            param_summary(AnalogOneShot.parameters()),
            vec![
                ("cntl_array", ParamType::RealVector, 0.0, false),
                ("pw_array", ParamType::RealVector, 0.0, false),
                ("clk_trig", ParamType::Real, 0.5, false),
                ("pos_edge_trig", ParamType::Boolean, 1.0, false),
                ("out_low", ParamType::Real, 0.0, false),
                ("out_high", ParamType::Real, 1.0, false),
                ("rise_time", ParamType::Real, 1.0e-9, false),
                ("rise_delay", ParamType::Real, 1.0e-9, false),
                ("fall_delay", ParamType::Real, 1.0e-9, false),
                ("fall_time", ParamType::Real, 1.0e-9, false),
                ("retrig", ParamType::Boolean, 0.0, false),
                // RSpice's own, after ngspice-46's eleven: off by default, so
                // an ngspice deck keeps ngspice's power-up.
                ("clk_from_op", ParamType::Boolean, 0.0, false),
            ]
        );
        assert_eq!(
            params[0].real_vector_default.as_deref(),
            Some(&[0.0, 1.0][..])
        );
        assert_eq!(params[0].vector_min_len, Some(2));
        assert_eq!(
            params[1].real_vector_default.as_deref(),
            Some(&[1.0e-6, 0.999_999_9][..])
        );
        assert_eq!(params[1].vector_min_len, Some(2));
    }

    #[test]
    fn analog_integrator_metadata_matches_ngspice46_interfaces() {
        assert_eq!(int().name, "int");
        assert_eq!(
            port_summary(&int().ports),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_i_id_vnam_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(&int().parameters),
            vec![
                ("in_offset", ParamType::Real, 0.0, false),
                ("gain", ParamType::Real, 1.0, false),
                ("out_lower_limit", ParamType::Real, -1.0e12, true),
                ("out_upper_limit", ParamType::Real, 1.0e12, true),
                ("limit_range", ParamType::Real, 1.0e-6, false),
                ("out_ic", ParamType::Real, 0.0, false),
            ]
        );

        assert_eq!(d_dt().name, "d_dt");
        assert_eq!(
            port_summary(&d_dt().ports),
            vec![
                (
                    "in",
                    PortDirection::In,
                    PortType::Voltage,
                    v_vd_i_id_vnam_types(),
                    false,
                    false,
                    None,
                    None,
                ),
                (
                    "out",
                    PortDirection::Out,
                    PortType::Voltage,
                    v_vd_i_id_types(),
                    false,
                    false,
                    None,
                    None,
                ),
            ]
        );
        assert_eq!(
            param_summary(&d_dt().parameters),
            vec![
                ("out_offset", ParamType::Real, 0.0, false),
                ("gain", ParamType::Real, 1.0, false),
                ("out_lower_limit", ParamType::Real, -1.0e12, true),
                ("out_upper_limit", ParamType::Real, 1.0e12, true),
                ("limit_range", ParamType::Real, 1.0e-6, false),
            ]
        );
    }

    fn oneshot_point(control: Value, pulse_width: Value) -> OneShotPoint {
        OneShotPoint {
            control,
            pulse_width,
        }
    }

    fn mismatched_oneshot_context() -> CmContext {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("pw_array", vec![1.0e-9, 2.0e-9, 3.0e-9]);
        ctx.set_param("clk_trig", 0.5);
        ctx.set_param("out_low", -2.0);
        ctx.set_param("out_high", 3.0);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.set_param("rise_time", 1.0e-9);
        ctx.set_param("fall_time", 1.0e-9);
        ctx.init_output("out", PortType::Voltage);
        ctx
    }

    #[test]
    fn oneshot_rejects_mismatched_control_tables() {
        let mut ctx = mismatched_oneshot_context();

        let err = AnalogOneShot
            .init(&mut ctx)
            .expect_err("oneshot must reject mismatched control tables");
        let message = err.to_string();

        assert!(
            message.contains("cntl_array length must match pw_array length"),
            "oneshot error should explain mismatched table lengths, got {message}"
        );
    }

    #[test]
    fn oneshot_table_cache_reloads_when_params_change() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("pw_array", vec![1.0e-9, 2.0e-9]);

        let first = oneshot_table_optional(&mut ctx)
            .expect("oneshot table loads")
            .expect("table is present");
        let second = oneshot_table_optional(&mut ctx)
            .expect("oneshot table reloads")
            .expect("table is present");
        assert!(
            Arc::ptr_eq(&first, &second),
            "unchanged oneshot table parameters should reuse the parsed table"
        );
        assert!((interpolate_oneshot_pulse_width(&first, 0.5) - 1.5e-9).abs() < 1.0e-21);

        ctx.set_real_vector_param("unrelated", vec![42.0]);
        let after_unrelated = oneshot_table_optional(&mut ctx)
            .expect("unrelated vector preserves oneshot table")
            .expect("table is present");
        assert!(
            Arc::ptr_eq(&first, &after_unrelated),
            "unrelated vector parameters should not refresh the parsed oneshot table"
        );

        ctx.set_real_vector_param("pw_array", vec![2.0e-9, 4.0e-9]);
        let updated = oneshot_table_optional(&mut ctx)
            .expect("updated oneshot table loads")
            .expect("table is present");
        assert!(
            !Arc::ptr_eq(&first, &updated),
            "changed oneshot table parameters must refresh the parsed table"
        );
        assert!((interpolate_oneshot_pulse_width(&updated, 0.5) - 3.0e-9).abs() < 1.0e-21);
    }

    #[test]
    fn oneshot_resolves_small_controls_and_dates_the_trigger_inside_the_step() {
        let table = oneshot_table_data(vec![oneshot_point(0.0, 1.0), oneshot_point(1e-18, 3.0)]);
        assert_eq!(interpolate_oneshot_pulse_width(&table, 5e-19), 2.0);
        assert_eq!(interpolate_oneshot_pulse_width(&table, 1e-18), 3.0);

        let mut ctx = CmContext::new();
        ctx.time_prev = 1.0;
        ctx.time = 3.0;
        for amplitude in [1e-18, 1e308] {
            for (from, to) in [(-amplitude, amplitude), (amplitude, -amplitude)] {
                assert_eq!(oneshot_trigger_crossing_time(&ctx, from, to, 0.0), 2.0);
                assert_eq!(
                    oneshot_predicted_trigger_time(&ctx, from, to, 1.5 * to, to > from),
                    Some(3.5)
                );
            }
        }
    }

    #[test]
    fn oneshot_interpolation_uses_monotonic_brackets() {
        let table = oneshot_table_data(vec![
            oneshot_point(0.0, 1.0e-9),
            oneshot_point(1.0, 3.0e-9),
            oneshot_point(3.0, 7.0e-9),
        ]);

        assert!(table.strictly_increasing_control);
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            ONESHOT_TABLE_UNSET_UPPER_INDEX
        );
        assert!(
            (interpolate_oneshot_pulse_width(&table, 2.0) - 5.0e-9).abs() < 1.0e-21,
            "strictly increasing oneshot controls should interpolate from the binary-search bracket"
        );
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 2);
        assert_eq!(
            interpolate_oneshot_pulse_width(&table, 1.0),
            3.0e-9,
            "exact interior controls should return the matching row"
        );
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            2,
            "exact controls may reuse the current bracket when the value is unchanged"
        );
    }

    #[test]
    fn oneshot_control_table_cursor_falls_back_for_large_jumps() {
        let table = oneshot_table_data(
            (1..=24)
                .map(|control| oneshot_point(control as Value, control as Value * 1.0e-9))
                .collect(),
        );

        assert!((interpolate_oneshot_pulse_width(&table, 2.5) - 2.5e-9).abs() < 1.0e-21);
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 2);
        assert!((interpolate_oneshot_pulse_width(&table, 22.5) - 22.5e-9).abs() < 1.0e-21);
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            22,
            "large non-local control jumps should land on the binary-search bracket"
        );
    }

    #[test]
    fn oneshot_interpolation_uses_last_matching_segment_like_ngspice() {
        let table = oneshot_table_data(vec![
            oneshot_point(0.0, 0.0),
            oneshot_point(1.0, 100.0e-9),
            oneshot_point(0.5, 50.0e-9),
            oneshot_point(2.0, 300.0e-9),
        ]);

        assert!(!table.strictly_increasing_control);
        let pulse_width = interpolate_oneshot_pulse_width(&table, 0.75);

        assert!(
            (pulse_width - 91.666_666_666_666_66e-9).abs() < 1.0e-21,
            "ngspice scans every matching oneshot segment and keeps the later pulse width, got {pulse_width}"
        );
    }

    #[test]
    fn oneshot_extrapolation_only_clamps_low_control_path_like_ngspice() {
        let falling_table =
            oneshot_table_data(vec![oneshot_point(0.0, 1.0e-9), oneshot_point(1.0, 0.5e-9)]);
        let rising_table =
            oneshot_table_data(vec![oneshot_point(0.0, 0.5e-9), oneshot_point(1.0, 1.0e-9)]);

        assert!(
            (interpolate_oneshot_pulse_width(&falling_table, -3.0) - 2.5e-9).abs() < 1.0e-21,
            "positive low-control extrapolation should be preserved"
        );
        assert_eq!(
            interpolate_oneshot_pulse_width(&rising_table, -2.0),
            0.0,
            "negative low-control extrapolation should clamp to zero"
        );
        assert!(
            (interpolate_oneshot_pulse_width(&falling_table, 4.0) + 1.0e-9).abs() < 1.0e-21,
            "ngspice only clamps the low-control oneshot pulse-width extrapolation path"
        );
    }

    #[test]
    fn oneshot_interpolation_preserves_linear_scan_for_descending_tables() {
        let table =
            oneshot_table_data(vec![oneshot_point(1.0, 1.0e-9), oneshot_point(0.0, 2.0e-9)]);

        assert!(!table.strictly_increasing_control);
        assert!(
            (interpolate_oneshot_pulse_width(&table, 0.5) - 1.5e-9).abs() < 1.0e-21,
            "descending oneshot controls should keep the original endpoint segment behavior"
        );
    }

    #[test]
    fn oneshot_rejects_nonfinite_control_input_before_timing_changes() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.time = 1.0e-9;
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("pw_array", vec![1.0e-9, 2.0e-9]);
        ctx.set_param("clk_trig", 0.5);
        ctx.set_param("pos_edge_trig", 1.0);
        ctx.set_param("retrig", 0.0);
        ctx.set_param("out_low", 0.0);
        ctx.set_param("out_high", 5.0);
        ctx.set_param("rise_delay", 0.2e-9);
        ctx.set_param("rise_time", 0.2e-9);
        ctx.set_param("fall_delay", 0.1e-9);
        ctx.set_param("fall_time", 0.2e-9);
        ctx.init_output("out", PortType::Voltage);

        AnalogOneShot.init(&mut ctx).expect("oneshot init");
        ctx.set_input_analog("clk", 1.0);
        ctx.set_input_analog("cntl_in", f64::NAN);

        let err = AnalogOneShot
            .evaluate(&mut ctx)
            .expect_err("oneshot must reject nonfinite control input");

        assert!(
            err.to_string().contains("cntl_in must be finite"),
            "oneshot error should identify the nonfinite control input, got {err:?}"
        );
        assert_eq!(ctx.state(ONESHOT_T1), -1.0);
        assert_eq!(ctx.state(ONESHOT_T2), -1.0);
        assert_eq!(ctx.state(ONESHOT_CLOCK), 0.0);
        assert!(ctx.take_requested_breakpoints().is_empty());
    }

    #[test]
    fn oneshot_does_not_commit_rollbackable_probe_trigger() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.time = 1.0e-9;
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("pw_array", vec![1.0e-9, 1.0e-9]);
        ctx.set_param("clk_trig", 0.5);
        ctx.set_param("pos_edge_trig", 1.0);
        ctx.set_param("retrig", 0.0);
        ctx.set_param("out_low", 0.0);
        ctx.set_param("out_high", 5.0);
        ctx.set_param("rise_delay", 0.2e-9);
        ctx.set_param("rise_time", 0.2e-9);
        ctx.set_param("fall_delay", 0.1e-9);
        ctx.set_param("fall_time", 0.2e-9);
        ctx.init_output("out", PortType::Voltage);

        AnalogOneShot.init(&mut ctx).expect("oneshot init");
        ctx.set_input_analog("clk", 1.0);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        AnalogOneShot
            .evaluate(&mut ctx)
            .expect("probe oneshot trigger");

        assert_eq!(ctx.state(ONESHOT_T1), -1.0);
        assert_eq!(ctx.state(ONESHOT_T2), -1.0);
        assert_eq!(ctx.state(ONESHOT_CLOCK), 0.0);
        assert_eq!(
            ctx.take_requested_breakpoints(),
            Vec::<Value>::new(),
            "rollbackable oneshot trigger must not leave transient breakpoints behind"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AnalogOneShot
            .evaluate(&mut ctx)
            .expect("accepted oneshot trigger");

        assert!((ctx.state(ONESHOT_T1) - 0.7e-9).abs() < 1.0e-18);
        assert!((ctx.state(ONESHOT_T2) - 0.9e-9).abs() < 1.0e-18);
        assert_eq!(ctx.state(ONESHOT_CLOCK), 1.0);
        let breakpoints = ctx.take_requested_breakpoints();
        assert_eq!(breakpoints.len(), 2);
        assert!((breakpoints[0] - 2.0e-9).abs() < 1.0e-18);
        assert!((breakpoints[1] - 2.2e-9).abs() < 1.0e-18);
    }

    #[test]
    fn delay_does_not_record_rollbackable_probe_samples() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.timestep = 0.5e-9;
        ctx.set_param("delay", 1.0e-9);
        ctx.set_param("buffer_size", 8.0);
        ctx.init_output("out", PortType::Voltage);

        AnalogDelayLine.init(&mut ctx).expect("delay init");

        ctx.time = 0.0;
        ctx.set_input_analog("in", 0.0);
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AnalogDelayLine
            .evaluate(&mut ctx)
            .expect("record first accepted sample");
        ctx.advance_state();

        ctx.time = 2.0e-9;
        ctx.set_input_analog("in", 2.0);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        AnalogDelayLine
            .evaluate(&mut ctx)
            .expect("probe future sample");

        ctx.time = 1.0e-9;
        ctx.set_input_analog("in", 1.0);
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AnalogDelayLine
            .evaluate(&mut ctx)
            .expect("record next accepted sample");

        assert_eq!(
            ctx.delay_bracket(DELAY_HISTORY, 2.0e-9),
            [Some((1.0e-9, 1.0)), None]
        );
    }

    #[test]
    fn delay_keeps_the_interpolation_bracket_across_pruning_and_retries() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("buffer_size", 4.0);
        ctx.mark_param_provided("buffer_size");
        ctx.set_param("delay", 1.5);
        ctx.init_output("out", PortType::Voltage);
        AnalogDelayLine.init(&mut ctx).unwrap();

        let step = |ctx: &mut CmContext, index: usize| {
            ctx.time = index as Value;
            ctx.set_input_analog("in", 10.0 * ctx.time);
            AnalogDelayLine.evaluate(ctx).unwrap();
            ctx.output("out")
        };
        for index in 0..100 {
            assert_eq!(
                step(&mut ctx, index),
                (10.0 * index as Value - 15.0).max(0.0)
            );
        }
        assert_eq!(
            ctx.delay_bracket(DELAY_HISTORY, 0.0),
            [None, Some((97.0, 970.0))]
        );
        let mut retry = ctx.clone();
        retry.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        step(&mut retry, 101);
        retry.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        for index in 100..112 {
            assert_eq!(step(&mut ctx, index), step(&mut retry, index));
        }
    }

    #[test]
    fn controlled_delay_keeps_the_first_sample_and_differentiates_the_trial_interval() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("buffer_size", 4.0);
        ctx.mark_param_provided("buffer_size");
        ctx.set_param("has_delay_cnt", 1.0);
        ctx.set_param("delmax", 1.0);
        ctx.mark_param_provided("delmax");
        ctx.init_output("out", PortType::Voltage);
        AnalogDelayLine.init(&mut ctx).unwrap();
        ctx.set_input_analog("cntrl", 0.75);
        for t in [0.5, 1.0] {
            ctx.time = t;
            ctx.set_input_analog("in", 2.0 * t);
            AnalogDelayLine.evaluate(&mut ctx).unwrap();
            assert_eq!(ctx.output("out"), 1.0);
        }
        ctx.time = 1.5;
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        let mut probe = |input, control| {
            ctx.set_input_analog("in", input);
            ctx.set_input_analog("cntrl", control);
            AnalogDelayLine.evaluate(&mut ctx).unwrap();
            (
                ctx.output("out"),
                ctx.partial("out"),
                ctx.state(DELAY_CONTROL_PARTIAL),
            )
        };
        let h = 1e-6;
        let (value, di, dc) = probe(3.0, 0.25);
        assert_eq!(value, 2.5);
        let fd_in = (probe(3.0 + h, 0.25).0 - probe(3.0 - h, 0.25).0) / (2.0 * h);
        let fd_control = (probe(3.0, 0.25 + h).0 - probe(3.0, 0.25 - h).0) / (2.0 * h);
        assert!((di - fd_in).abs() < 1e-9 && (dc - fd_control).abs() < 1e-9);
    }

    #[test]
    fn delay_does_not_overflow_when_only_the_sample_difference_is_out_of_range() {
        for (control, expected) in [(0.5, -1e308), (1.0, 0.0)] {
            let mut ctx = CmContext::new();
            ctx.analysis = crate::xspice::AnalysisType::Transient;
            ctx.set_param("has_delay_cnt", 1.0);
            ctx.set_param("delmax", 1.0);
            ctx.mark_param_provided("delmax");
            ctx.set_input_analog("cntrl", control);
            ctx.init_output("out", PortType::Voltage);
            AnalogDelayLine.init(&mut ctx).unwrap();
            ctx.set_input_analog("in", -1e308);
            AnalogDelayLine.evaluate(&mut ctx).unwrap();
            ctx.time = 2.0;
            ctx.set_input_analog("in", 1e308);
            AnalogDelayLine.evaluate(&mut ctx).unwrap();
            assert!((ctx.output("out") / 1e308 - (1.0 - control)).abs() < 1e-15);
            assert_eq!(ctx.state(DELAY_CONTROL_PARTIAL), expected);
        }
    }

    #[test]
    fn limiter_models_reject_nonfinite_scalar_params() {
        for (model, param, value) in [
            (limit(), "in_offset", f64::NAN),
            (limit(), "gain", f64::INFINITY),
            (limit(), "out_lower_limit", f64::NEG_INFINITY),
            (limit(), "out_upper_limit", f64::INFINITY),
            (limit(), "limit_range", f64::NAN),
            (climit(), "in_offset", f64::NAN),
            (climit(), "upper_delta", f64::INFINITY),
            (climit(), "lower_delta", f64::NEG_INFINITY),
            (climit(), "limit_range", f64::NAN),
            (climit(), "gain", f64::INFINITY),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(param, value);

            let err = (model.check)(&ctx)
                .expect_err("limiter model must reject nonfinite scalar parameters");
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

    #[test]
    fn hyst_accepts_negative_hysteresis_width() {
        let mut ctx = CmContext::new();
        ctx.set_param("in_high", 1.0);
        ctx.set_param("hyst", -0.1);

        (hyst().check)(&ctx).expect("negative hyst clamps to the official lower limit");
    }

    #[test]
    fn delay_negative_controlled_delmax_collapses_min_bound_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.timestep = 0.1e-9;
        ctx.set_transient_run_context(Some(0.1e-9), Some(2.0e-9));
        ctx.set_param("has_delay_cnt", 1.0);
        ctx.set_param("delmin", 1.0e-9);
        ctx.set_param("delmax", -1.0e-9);
        ctx.mark_param_provided("delmax");
        ctx.set_input_analog("cntrl", 0.5);

        let delay = effective_delay(&ctx).expect("finite negative delmax remains accepted");

        assert_eq!(
            delay.seconds, 0.0,
            "ngspice cm_delay resets tdelmin when a provided delmax is negative"
        );
    }

    #[test]
    fn delay_rejects_nonfinite_scalar_params() {
        for (param, value) in [
            ("delay", f64::NAN),
            ("delmin", f64::INFINITY),
            ("delmax", f64::NEG_INFINITY),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(param, value);

            let err = AnalogDelayLine
                .init(&mut ctx)
                .expect_err("delay must reject nonfinite scalar parameters");
            assert!(
                matches!(&err, CmError::InvalidParameter { .. }),
                "delay {param} produced {err:?}"
            );
            assert!(
                err.to_string().contains(param),
                "delay error should name rejected parameter {param}: {err}"
            );
        }

        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        AnalogDelayLine
            .init(&mut ctx)
            .expect("default delay params are valid");
        ctx.set_param("delay", f64::NAN);
        AnalogDelayLine
            .evaluate(&mut ctx)
            .expect_err("mutated nonfinite delay params must fail at evaluation time");
    }

    #[test]
    fn calculus_models_reject_nonfinite_scalar_params() {
        for (model, param, value) in [
            (int(), "in_offset", f64::NAN),
            (int(), "gain", f64::INFINITY),
            (int(), "out_lower_limit", f64::NEG_INFINITY),
            (int(), "out_upper_limit", f64::INFINITY),
            (int(), "limit_range", f64::NAN),
            (int(), "out_ic", f64::INFINITY),
            (d_dt(), "out_offset", f64::NAN),
            (d_dt(), "gain", f64::INFINITY),
            (d_dt(), "out_lower_limit", f64::NEG_INFINITY),
            (d_dt(), "out_upper_limit", f64::INFINITY),
            (d_dt(), "limit_range", f64::NAN),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(param, value);

            let err = (model.check)(&ctx)
                .expect_err("calculus model must reject nonfinite scalar parameters");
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

    #[test]
    fn slew_does_not_commit_rollbackable_probe_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("rise_slope", 1.0e9);
        ctx.set_param("fall_slope", 1.0e9);
        ctx.init_output("out", PortType::Voltage);

        SlewRateFollower.init(&mut ctx).expect("slew init");
        ctx.time = 0.0;
        ctx.set_input_analog("in", 0.0);
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        SlewRateFollower
            .evaluate(&mut ctx)
            .expect("accepted initial slew sample");
        ctx.advance_state();

        ctx.time = 1.0e-9;
        ctx.set_input_analog("in", 10.0);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        SlewRateFollower
            .evaluate(&mut ctx)
            .expect("probe slew sample");

        assert_eq!(
            (ctx.state(SLEW_INPUT), ctx.state(SLEW_OUTPUT)),
            (0.0, 0.0),
            "rollbackable slew probe must not commit input/output memory"
        );
        assert!((ctx.output("out") - 1.0).abs() < 1.0e-12);

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        SlewRateFollower
            .evaluate(&mut ctx)
            .expect("accepted slew sample");

        assert_eq!((ctx.state(SLEW_INPUT), ctx.state(SLEW_OUTPUT)), (10.0, 1.0));
    }

    #[test]
    fn astate_does_not_commit_rollbackable_probe_history() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("astate_no", 1.0);
        ctx.init_output("out", PortType::Voltage);

        AnalogStateReturn.init(&mut ctx).expect("astate init");
        ctx.set_initial_state(ASTATE_STATE1, 1.0);
        ctx.set_initial_state(ASTATE_STATE2, 0.5);
        ctx.set_initial_state(ASTATE_STATE3, 0.25);
        ctx.set_initial_state(ASTATE_OUTVAL, 1.0);
        ctx.set_initial_state(ASTATE_XVAL1, 0.0);
        ctx.time = 1.0e-9;

        ctx.set_input_analog("in", 2.0);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        AnalogStateReturn
            .evaluate(&mut ctx)
            .expect("probe astate history update");

        assert_eq!(ctx.output("out"), 1.0);
        assert_eq!(
            (
                ctx.state(ASTATE_STATE1),
                ctx.state(ASTATE_STATE2),
                ctx.state(ASTATE_STATE3)
            ),
            (1.0, 0.5, 0.25),
            "rollbackable astate probe must not shift remembered samples"
        );
        assert_eq!(ctx.state(ASTATE_XVAL1), 0.0);

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AnalogStateReturn
            .evaluate(&mut ctx)
            .expect("accepted astate history update");

        assert_eq!(
            (
                ctx.state(ASTATE_STATE1),
                ctx.state(ASTATE_STATE2),
                ctx.state(ASTATE_STATE3)
            ),
            (2.0, 1.0, 0.5)
        );
        assert_eq!(ctx.state(ASTATE_OUTVAL), 1.0);
        assert_eq!(ctx.state(ASTATE_XVAL1), 1.0e-9);
    }
}
