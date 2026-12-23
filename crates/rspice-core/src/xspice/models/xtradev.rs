//! XSPICE xtradev code models.

use super::analog::smooth_corner;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, CodeModelDeclaration, EvaluationPhase, ParamSpec,
    PortDirection, PortSpec, PortType,
};
use crate::{Complex64, Value};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

const CORE_TABLE_RESOURCE: &str = "xspice.xtradev.core.table";
const CORE_TABLE_UNSET_MIDPOINT_INDEX: usize = usize::MAX;
const CORE_TABLE_CURSOR_LINEAR_STEPS: usize = 8;

#[derive(Debug, Default)]
pub struct Core;

#[derive(Debug, Default)]
pub struct CapacitorIc;

#[derive(Debug, Default)]
pub struct InductorIc;

#[derive(Debug, Default)]
pub struct SeeGenerator;

#[derive(Debug, Clone, Copy)]
struct CorePoint {
    h: Value,
    b: Value,
}

#[derive(Debug)]
struct CoreTable {
    points: Vec<CorePoint>,
    midpoints: Vec<Value>,
    strictly_increasing_h: bool,
    last_midpoint_index: AtomicUsize,
}

impl Clone for CoreTable {
    fn clone(&self) -> Self {
        Self {
            points: self.points.clone(),
            midpoints: self.midpoints.clone(),
            strictly_increasing_h: self.strictly_increasing_h,
            last_midpoint_index: AtomicUsize::new(CORE_TABLE_UNSET_MIDPOINT_INDEX),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CoreTableSignature {
    h_revision: Option<u64>,
    b_revision: Option<u64>,
}

#[derive(Debug, Clone)]
struct CoreTableResource {
    signature: CoreTableSignature,
    data: CmResult<Arc<CoreTable>>,
}

#[derive(Debug, Clone, Copy)]
struct CoreEval {
    current: Value,
    derivative: Value,
}

#[derive(Debug, Clone, Copy)]
struct CoreHysteresisParams {
    in_low: Value,
    in_high: Value,
    hyst: Value,
    out_lower_limit: Value,
    out_upper_limit: Value,
    input_domain: Value,
}

#[derive(Debug, Clone, Copy)]
struct SeeGeneratorParams {
    tfall: Value,
    trise: Value,
    tdelay: Value,
    tperiod: Value,
    inull: Value,
    let_value: Value,
    cdepth: Value,
    angle: Value,
    ctrlthres: Value,
    perlim: bool,
}

fn invalid_param(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn reserve_core_points(point_count: usize) -> CmResult<Vec<CorePoint>> {
    let mut points = Vec::new();
    points.try_reserve_exact(point_count).map_err(|err| {
        invalid_param(
            "h_array/b_array",
            format!("unable to reserve {point_count} core table point(s): {err}"),
        )
    })?;
    Ok(points)
}

fn inout_conductance_port(name: &str, description: &str) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction: PortDirection::InOut,
        default_type: PortType::Conductance,
        allowed_types: vec![PortType::Conductance],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: description.to_string(),
    }
}

fn gd_port(
    name: &str,
    description: &str,
    allowed_types: Vec<PortType>,
    default_type: PortType,
) -> PortSpec {
    PortSpec {
        name: name.to_string(),
        direction: PortDirection::InOut,
        default_type,
        allowed_types,
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: description.to_string(),
    }
}

fn capacitoric_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![PortSpec {
            name: "cap".to_string(),
            direction: PortDirection::InOut,
            default_type: PortType::DifferentialHybrid,
            allowed_types: vec![PortType::DifferentialHybrid],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Capacitor terminals".to_string(),
        }]
    })
}

fn inductoric_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![PortSpec {
            name: "ind".to_string(),
            direction: PortDirection::InOut,
            default_type: PortType::DifferentialConductance,
            allowed_types: vec![PortType::DifferentialConductance],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Inductor terminals".to_string(),
        }]
    })
}

fn capacitoric_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("c", 0.0)
                .required()
                .with_description("Capacitance"),
            ParamSpec::real("ic", 0.0).with_description("Voltage initial condition"),
        ]
    })
}

fn inductoric_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("l", 0.0)
                .required()
                .with_description("Inductance"),
            ParamSpec::real("ic", 0.0).with_description("Current initial condition"),
        ]
    })
}

fn potentiometer_ports() -> Vec<PortSpec> {
    vec![
        inout_conductance_port("r0", "Potentiometer connection 0"),
        inout_conductance_port("wiper", "Wiper contact"),
        inout_conductance_port("r1", "Potentiometer connection 1"),
    ]
}

fn aswitch_ports() -> Vec<PortSpec> {
    vec![
        PortSpec {
            name: "cntl_in".to_string(),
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
            description: "Control input".to_string(),
        },
        gd_port(
            "out",
            "Resistive output conductance port",
            vec![PortType::DifferentialConductance],
            PortType::DifferentialConductance,
        ),
    ]
}

fn pswitch_ports() -> Vec<PortSpec> {
    vec![
        gd_port(
            "cntl_in",
            "Control input conductance port",
            vec![PortType::Conductance, PortType::DifferentialConductance],
            PortType::DifferentialConductance,
        ),
        gd_port(
            "out",
            "Resistive output conductance port",
            vec![PortType::DifferentialConductance],
            PortType::DifferentialConductance,
        ),
    ]
}

fn sidiode_ports() -> Vec<PortSpec> {
    vec![gd_port(
        "ds",
        "Diode conductance port",
        vec![PortType::DifferentialConductance],
        PortType::DifferentialConductance,
    )]
}

fn zener_ports() -> Vec<PortSpec> {
    vec![gd_port(
        "z",
        "Zener conductance port",
        vec![PortType::DifferentialConductance],
        PortType::DifferentialConductance,
    )]
}

fn memristor_ports() -> Vec<PortSpec> {
    vec![gd_port(
        "memris",
        "Memristor conductance port",
        vec![PortType::DifferentialConductance],
        PortType::DifferentialConductance,
    )]
}

fn core_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![gd_port(
            "mc",
            "Magnetic core conductance port",
            vec![PortType::Conductance, PortType::DifferentialConductance],
            PortType::DifferentialConductance,
        )]
    })
}

fn meter_ports() -> Vec<PortSpec> {
    vec![
        PortSpec {
            name: "in".to_string(),
            direction: PortDirection::In,
            default_type: PortType::Voltage,
            allowed_types: vec![PortType::Voltage, PortType::DifferentialVoltage],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Meter input node".to_string(),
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
            description: "Meter output".to_string(),
        },
    ]
}

fn lcouple_ports() -> Vec<PortSpec> {
    vec![
        PortSpec {
            name: "l".to_string(),
            direction: PortDirection::InOut,
            default_type: PortType::DifferentialHybrid,
            allowed_types: vec![PortType::Hybrid, PortType::DifferentialHybrid],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Inductor winding hybrid port".to_string(),
        },
        PortSpec {
            name: "mmf_out".to_string(),
            direction: PortDirection::InOut,
            default_type: PortType::DifferentialHybrid,
            allowed_types: vec![PortType::DifferentialHybrid],
            is_vector: false,
            null_allowed: false,
            vector_min_len: None,
            vector_max_len: None,
            description: "Magnetic core MMF hybrid port".to_string(),
        },
    ]
}

fn ilimit_ports() -> Vec<PortSpec> {
    vec![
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
            description: "Input".to_string(),
        },
        gd_port(
            "pos_pwr",
            "Positive power supply",
            vec![PortType::Conductance, PortType::DifferentialConductance],
            PortType::Conductance,
        )
        .nullable(),
        gd_port(
            "neg_pwr",
            "Negative power supply",
            vec![PortType::Conductance, PortType::DifferentialConductance],
            PortType::Conductance,
        )
        .nullable(),
        gd_port(
            "out",
            "Current-limited output",
            vec![PortType::Conductance, PortType::DifferentialConductance],
            PortType::Conductance,
        ),
    ]
}

fn seegen_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec {
                name: "ctrl".to_string(),
                direction: PortDirection::In,
                default_type: PortType::Voltage,
                allowed_types: vec![
                    PortType::Voltage,
                    PortType::DifferentialVoltage,
                    PortType::Current,
                    PortType::DifferentialCurrent,
                ],
                is_vector: false,
                null_allowed: true,
                vector_min_len: None,
                vector_max_len: None,
                description: "Control input".to_string(),
            },
            PortSpec {
                name: "mon".to_string(),
                direction: PortDirection::Out,
                default_type: PortType::Voltage,
                allowed_types: vec![PortType::Voltage],
                is_vector: false,
                null_allowed: true,
                vector_min_len: None,
                vector_max_len: None,
                description: "Monitor output".to_string(),
            },
            PortSpec {
                name: "out".to_string(),
                direction: PortDirection::Out,
                default_type: PortType::Current,
                allowed_types: vec![PortType::Current, PortType::DifferentialCurrent],
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(1),
                vector_max_len: None,
                description: "Vector current pulse outputs".to_string(),
            },
        ]
    })
}

fn potentiometer_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("position", 0.5)
            .with_description("Wiper position, clamped to the official 0.0 to 1.0 guard range"),
        ParamSpec::boolean("log", false).with_description("Use logarithmic resistance split"),
        ParamSpec::real("r", 1.0e5).with_description("Total resistance"),
        ParamSpec::real("log_multiplier", 1.0)
            .with_description("Logarithmic resistance multiplier"),
    ]
}

fn aswitch_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("cntl_off", 0.0).with_description("Control off threshold"),
        ParamSpec::real("cntl_on", 1.0).with_description("Control on threshold"),
        ParamSpec::boolean("log", true).with_description("Use logarithmic resistance law"),
        ParamSpec::real("r_off", 1.0e12).with_description("Off resistance"),
        ParamSpec::real("r_on", 1.0).with_description("On resistance"),
        ParamSpec::boolean("limit", false).with_description("Clamp resistance to r_on/r_off"),
    ]
}

fn pswitch_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("cntl_off", 0.0).with_description("Control off threshold"),
        ParamSpec::real("cntl_on", 1.0).with_description("Control on threshold"),
        ParamSpec::boolean("log", true).with_description("Use logarithmic resistance law"),
        ParamSpec::real("r_off", 1.0e12).with_description("Off resistance"),
        ParamSpec::real("r_on", 1.0).with_description("On resistance"),
        ParamSpec::real("r_cntl_in", 1.0e12)
            .with_description("Input resistance for the control terminal"),
    ]
}

fn sidiode_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("ron", 1.0)
            .with_description("On-state resistance, clamped to official lower limit"),
        ParamSpec::real("roff", 1.0)
            .with_description("Off-state resistance, clamped to official lower limit"),
        ParamSpec::real("vfwd", 0.0)
            .with_description("Forward voltage threshold, clamped to official lower limit"),
        ParamSpec::real("vrev", 1.0e30).with_description(
            "Reverse breakdown voltage magnitude, clamped to official lower limit",
        ),
        ParamSpec::real("ilimit", 1.0e30)
            .with_description("Forward current limit, clamped to official lower limit"),
        ParamSpec::real("revilimit", 1.0e30).with_description(
            "Reverse breakdown current limit magnitude, clamped to official lower limit",
        ),
        ParamSpec::real("epsilon", 0.0).with_description(
            "Forward quadratic transition width, clamped to official lower limit",
        ),
        ParamSpec::real("revepsilon", 0.0).with_description(
            "Reverse quadratic transition width, clamped to official lower limit",
        ),
        ParamSpec::real("rrev", 0.0).with_description("Reverse breakdown resistance"),
    ]
}

fn zener_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("v_breakdown", 0.0)
            .required()
            .with_description("Breakdown voltage magnitude, clamped to official limits"),
        ParamSpec::real("i_breakdown", 2.0e-2)
            .with_description("Breakdown current, clamped to official lower limit"),
        ParamSpec::real("r_breakdown", 1.0)
            .with_description("Breakdown resistance, clamped to official lower limit"),
        ParamSpec::real("i_rev", 1.0e-6)
            .with_description("Reverse leakage current, clamped to official lower limit"),
        ParamSpec::real("i_sat", 1.0e-12)
            .with_description("Forward saturation current, clamped to official lower limit"),
        ParamSpec::real("n_forward", 1.0)
            .with_description("Forward emission coefficient, clamped to official limits"),
        ParamSpec::boolean("limit_switch", false).with_description("Enable voltage limiting"),
    ]
}

fn memristor_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("rmin", 10.0).with_description("Minimum resistance"),
        ParamSpec::real("rmax", 10_000.0).with_description("Maximum resistance"),
        ParamSpec::real("rinit", 7_000.0).with_description("Initial resistance"),
        ParamSpec::real("alpha", 0.0).with_description("Below-threshold resistance rate"),
        ParamSpec::real("beta", 1.0).with_description("Above-threshold resistance rate"),
        ParamSpec::real("vt", 0.0).with_description("Voltage threshold"),
    ]
}

fn core_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real_vector("h_array", Vec::new())
                .required()
                .with_vector_min_len(2)
                .with_description("Magnetic field lookup points"),
            ParamSpec::real_vector("b_array", Vec::new())
                .required()
                .with_vector_min_len(2)
                .with_description("Flux density lookup points"),
            ParamSpec::real("area", 0.0)
                .required()
                .with_description("Core cross-sectional area"),
            ParamSpec::real("length", 0.0)
                .required()
                .with_description("Core magnetic path length"),
            ParamSpec::real("input_domain", 0.01)
                .with_description("Smoothing range, clamped to the official [1e-12, 0.5] limits"),
            ParamSpec::boolean("fraction", true)
                .with_description("Treat input_domain as a fraction of adjacent spacing"),
            ParamSpec::integer("mode", 1)
                .with_description("1 = PWL, 2 = hysteresis; out-of-range values clamp"),
            ParamSpec::real("in_low", 0.0).with_description("Hysteresis lower input value"),
            ParamSpec::real("in_high", 1.0).with_description("Hysteresis upper input value"),
            ParamSpec::real("hyst", 0.1).with_description("Nonnegative hysteresis width"),
            ParamSpec::real("out_lower_limit", 0.0)
                .with_description("Hysteresis lower output limit"),
            ParamSpec::real("out_upper_limit", 1.0)
                .with_description("Hysteresis upper output limit"),
        ]
    })
}

fn meter_parameters() -> Vec<ParamSpec> {
    vec![ParamSpec::real("gain", 1.0).with_description("Meter conversion gain")]
}

fn lcouple_parameters() -> Vec<ParamSpec> {
    vec![ParamSpec::real("num_turns", 1.0).with_description("Number of winding turns")]
}

fn ilimit_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("in_offset", 0.0).with_description("Input offset"),
        ParamSpec::real("gain", 1.0).with_description("Input gain"),
        ParamSpec::real("r_out_source", 1.0)
            .with_description("Sourcing output resistance, clamped to official limits"),
        ParamSpec::real("r_out_sink", 1.0)
            .with_description("Sinking output resistance, clamped to official limits"),
        ParamSpec::real("i_limit_source", 10.0e-3)
            .with_description("Sourcing current limit, clamped to official lower limit"),
        ParamSpec::real("i_limit_sink", 10.0e-3)
            .with_description("Sinking current limit, clamped to official lower limit"),
        ParamSpec::real("v_pwr_range", 1.0e-6)
            .with_description("Power-rail smoothing range, clamped to official lower limit"),
        ParamSpec::real("i_source_range", 1.0e-9)
            .with_description("Sourcing current smoothing range, clamped to official lower limit"),
        ParamSpec::real("i_sink_range", 1.0e-9)
            .with_description("Sinking current smoothing range, clamped to official lower limit"),
        ParamSpec::real("r_out_domain", 1.0e-9).with_description(
            "Output resistance transition domain, clamped to official lower limit",
        ),
    ]
}

fn seegen_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("tfall", 500.0e-12).with_description("Pulse fall time"),
            ParamSpec::real("trise", 20.0e-12).with_description("Pulse rise time"),
            ParamSpec::real("tdelay", 0.0).with_description("Pulse delay"),
            ParamSpec::real("inull", 0.0).with_description("Maximum pulse current"),
            ParamSpec::real("tperiod", 0.0).with_description("Pulse repetition period"),
            ParamSpec::real("ctrlthres", 0.5).with_description("Control voltage threshold"),
            ParamSpec::real("let", 10.0).with_description("Linear energy transfer"),
            ParamSpec::real("cdepth", 1.0).with_description("Charge collection depth"),
            ParamSpec::real("angle", 0.0)
                .with_description("Particle entrance angle, clamped to official limits"),
            ParamSpec::boolean("perlim", true)
                .with_description("Stop after the last vector output"),
        ]
    })
}

fn finite_param(ctx: &CmContext, name: &str, default: Value) -> CmResult<Value> {
    let value = ctx.param_or(name, default);
    if !value.is_finite() {
        return Err(invalid_param(
            name,
            format!("value must be finite, got {value}"),
        ));
    }
    Ok(value)
}

fn positive_param(ctx: &CmContext, name: &str, default: Value) -> CmResult<Value> {
    let value = finite_param(ctx, name, default)?;
    if value <= 0.0 {
        return Err(invalid_param(
            name,
            format!("value must be positive, got {value}"),
        ));
    }
    Ok(value)
}

fn boolean_param(ctx: &CmContext, name: &str, default: bool) -> CmResult<bool> {
    let default = if default { 1.0 } else { 0.0 };
    Ok(finite_param(ctx, name, default)? > 0.5)
}

fn guarded_position(ctx: &CmContext) -> CmResult<Value> {
    let mut position = finite_param(ctx, "position", 0.5)?;
    if position <= 0.0 {
        position = 1.0e-9;
    } else if position >= 1.0 {
        position = 0.999_999_999;
    }
    Ok(position)
}

fn potentiometer_check(ctx: &CmContext) -> CmResult<()> {
    let position = guarded_position(ctx)?;
    let resistance = finite_param(ctx, "r", 1.0e5)?;

    let log = boolean_param(ctx, "log", false)?;
    let r_lower = if log {
        let log_multiplier = finite_param(ctx, "log_multiplier", 1.0)?;
        let divisor = 10.0_f64.powf(position * log_multiplier);
        if !divisor.is_finite() || divisor <= 0.0 {
            return Err(invalid_param(
                "log_multiplier",
                format!(
                    "logarithmic resistance divisor must be positive and finite, got {divisor}"
                ),
            ));
        }
        resistance / divisor
    } else {
        position * resistance
    };
    let r_upper = resistance - r_lower;

    if !r_lower.is_finite() || !r_upper.is_finite() || r_lower == 0.0 || r_upper == 0.0 {
        return Err(invalid_param(
            "position",
            format!(
                "resistance split must be nonzero and finite, got r_lower={r_lower}, r_upper={r_upper}"
            ),
        ));
    }

    Ok(())
}

fn aswitch_check(ctx: &CmContext) -> CmResult<()> {
    finite_param(ctx, "cntl_on", 1.0)?;
    finite_param(ctx, "cntl_off", 0.0)?;
    let limit = boolean_param(ctx, "limit", false)?;
    let log_mode = boolean_param(ctx, "log", true)?;
    if log_mode || limit {
        positive_param(ctx, "r_off", 1.0e12)?;
    } else {
        finite_param(ctx, "r_off", 1.0e12)?;
    }
    finite_param(ctx, "r_on", 1.0).map(drop)
}

fn pswitch_check(ctx: &CmContext) -> CmResult<()> {
    finite_param(ctx, "r_on", 1.0)?;
    let r_off = finite_param(ctx, "r_off", 1.0e12)?;
    let r_cntl_in = finite_param(ctx, "r_cntl_in", 1.0e12)?;
    if boolean_param(ctx, "log", true)? && r_off <= 0.0 {
        return Err(invalid_param(
            "r_off",
            format!("logarithmic pswitch off resistance must be positive, got {r_off}"),
        ));
    }
    if r_cntl_in == 0.0 {
        return Err(invalid_param(
            "r_cntl_in",
            "control input resistance must be nonzero",
        ));
    }
    finite_param(ctx, "cntl_on", 1.0)?;
    finite_param(ctx, "cntl_off", 0.0)?;
    let control_conductance = 1.0 / r_cntl_in;
    if !control_conductance.is_finite() {
        return Err(invalid_param(
            "r_cntl_in",
            format!("control conductance must be finite, got {control_conductance}"),
        ));
    }
    Ok(())
}

fn sidiode_check(ctx: &CmContext) -> CmResult<()> {
    for (name, default) in [
        ("ron", 1.0),
        ("roff", 1.0),
        ("vfwd", 0.0),
        ("vrev", 1.0e30),
        ("ilimit", 1.0e30),
        ("revilimit", 1.0e30),
        ("epsilon", 0.0),
        ("revepsilon", 0.0),
        ("rrev", 0.0),
    ] {
        finite_param(ctx, name, default)?;
    }
    Ok(())
}

fn zener_check(ctx: &CmContext) -> CmResult<()> {
    for (name, default) in [
        ("v_breakdown", 0.0),
        ("i_breakdown", 2.0e-2),
        ("r_breakdown", 1.0),
        ("i_rev", 1.0e-6),
        ("i_sat", 1.0e-12),
        ("n_forward", 1.0),
    ] {
        finite_param(ctx, name, default)?;
    }
    Ok(())
}

fn memristor_check(ctx: &CmContext) -> CmResult<()> {
    for (name, default) in [
        ("rmin", 10.0),
        ("rmax", 10_000.0),
        ("rinit", 7_000.0),
        ("alpha", 0.0),
        ("beta", 1.0),
        ("vt", 0.0),
    ] {
        finite_param(ctx, name, default)?;
    }
    Ok(())
}

const CORE_MODE_PWL: i64 = 1;
const CORE_MODE_HYSTERESIS: i64 = 2;
const CORE_HYSTERESIS_UNINITIALIZED: i64 = -1;
const CORE_HYSTERESIS_FALLING: i64 = 0;
const CORE_HYSTERESIS_RISING: i64 = 1;

fn core_mode(ctx: &CmContext) -> CmResult<i64> {
    let raw = finite_param(ctx, "mode", CORE_MODE_PWL as Value)?;
    let mode = raw.round() as i64;
    if (raw - mode as Value).abs() > f64::EPSILON {
        return Err(invalid_param(
            "mode",
            format!("mode must be an integer, got {raw}"),
        ));
    }
    Ok(mode.clamp(CORE_MODE_PWL, CORE_MODE_HYSTERESIS))
}

fn core_input_domain(ctx: &CmContext) -> CmResult<Value> {
    let input_domain = finite_param(ctx, "input_domain", 0.01)?;
    Ok(input_domain.clamp(1.0e-12, 0.5))
}

fn core_area(ctx: &CmContext) -> CmResult<Value> {
    finite_param(ctx, "area", 0.0)
}

fn core_length(ctx: &CmContext) -> CmResult<Value> {
    let length = finite_param(ctx, "length", 0.0)?;
    if length == 0.0 {
        return Err(invalid_param("length", "length must be nonzero"));
    }
    Ok(length)
}

fn core_table_signature(ctx: &CmContext) -> CoreTableSignature {
    CoreTableSignature {
        h_revision: ctx.real_vector_param_revision("h_array"),
        b_revision: ctx.real_vector_param_revision("b_array"),
    }
}

fn core_table_signature_matches(ctx: &CmContext, signature: &CoreTableSignature) -> bool {
    core_table_signature(ctx) == *signature
}

fn core_table_from_points(points: Vec<CorePoint>) -> CoreTable {
    let midpoints = points
        .windows(2)
        .map(|window| (window[0].h + window[1].h) * 0.5)
        .collect();
    let strictly_increasing_h = points.windows(2).all(|window| window[0].h < window[1].h);
    CoreTable {
        points,
        midpoints,
        strictly_increasing_h,
        last_midpoint_index: AtomicUsize::new(CORE_TABLE_UNSET_MIDPOINT_INDEX),
    }
}

fn core_table_uncached(ctx: &CmContext) -> CmResult<CoreTable> {
    let h_values = ctx
        .real_vector_param("h_array")
        .ok_or_else(|| CmError::MissingParameter("h_array".to_string()))?;
    let b_values = ctx
        .real_vector_param("b_array")
        .ok_or_else(|| CmError::MissingParameter("b_array".to_string()))?;

    if h_values.len() != b_values.len() {
        return Err(invalid_param(
            "h_array/b_array",
            format!(
                "h_array length {} must match b_array length {}",
                h_values.len(),
                b_values.len()
            ),
        ));
    }
    if h_values.len() < 2 {
        return Err(invalid_param(
            "h_array/b_array",
            format!(
                "h_array and b_array require at least 2 points, got {}",
                h_values.len()
            ),
        ));
    }

    let mut points = reserve_core_points(h_values.len())?;
    for (index, (&h, &b)) in h_values.iter().zip(b_values).enumerate() {
        if !h.is_finite() {
            return Err(invalid_param(
                "h_array",
                format!("point {index} must be finite, got {h}"),
            ));
        }
        if !b.is_finite() {
            return Err(invalid_param(
                "b_array",
                format!("point {index} must be finite, got {b}"),
            ));
        }
        points.push(CorePoint { h, b });
    }

    Ok(core_table_from_points(points))
}

fn cache_core_table(ctx: &mut CmContext) -> CmResult<Arc<CoreTable>> {
    if let Some(resource) = ctx.resource::<CoreTableResource>(CORE_TABLE_RESOURCE)
        && core_table_signature_matches(ctx, &resource.signature)
    {
        return resource.data.clone();
    }

    let signature = core_table_signature(ctx);
    let data = core_table_uncached(ctx).map(Arc::new);
    ctx.set_resource(
        CORE_TABLE_RESOURCE,
        Arc::new(CoreTableResource {
            signature,
            data: data.clone(),
        }),
    );
    data
}

fn core_validate_common(ctx: &mut CmContext) -> CmResult<()> {
    core_mode(ctx)?;
    cache_core_table(ctx)?;
    core_area(ctx)?;
    core_length(ctx)?;
    core_input_domain(ctx)?;
    Ok(())
}

fn core_pwl_smoothing_allowed(table: &CoreTable, input_domain: Value, fraction: bool) -> bool {
    if fraction {
        return true;
    }

    for window in table.points.windows(2) {
        let spacing = window[1].h - window[0].h;
        if spacing < 2.0 * input_domain {
            return false;
        }
    }
    true
}

fn core_segment_slope(left: CorePoint, right: CorePoint) -> Value {
    (right.b - left.b) / (right.h - left.h)
}

fn core_linear_value(point: CorePoint, slope: Value, h_input: Value) -> (Value, Value) {
    (point.b + (h_input - point.h) * slope, slope)
}

fn core_midpoint_index_contains(table: &CoreTable, index: usize, h_input: Value) -> bool {
    let last_index = table.points.len() - 1;
    debug_assert!(index > 0);
    debug_assert!(index < last_index);
    table.midpoints[index - 1] <= h_input && h_input < table.midpoints[index]
}

fn core_midpoint_index_binary(table: &CoreTable, h_input: Value) -> usize {
    let last_index = table.points.len() - 1;
    table.midpoints[1..last_index].partition_point(|midpoint| h_input >= *midpoint) + 1
}

fn core_midpoint_index_with_cursor(table: &CoreTable, h_input: Value) -> usize {
    let last_index = table.points.len() - 1;
    let mut index = table.last_midpoint_index.load(Ordering::Relaxed);

    if index == CORE_TABLE_UNSET_MIDPOINT_INDEX || index == 0 || index >= last_index {
        index = core_midpoint_index_binary(table, h_input);
        table.last_midpoint_index.store(index, Ordering::Relaxed);
        return index;
    }

    if core_midpoint_index_contains(table, index, h_input) {
        return index;
    }

    let mut steps = 0;
    if h_input >= table.midpoints[index] {
        while index + 1 < last_index
            && h_input >= table.midpoints[index]
            && steps < CORE_TABLE_CURSOR_LINEAR_STEPS
        {
            index += 1;
            steps += 1;
        }
    } else {
        while index > 1
            && h_input < table.midpoints[index - 1]
            && steps < CORE_TABLE_CURSOR_LINEAR_STEPS
        {
            index -= 1;
            steps += 1;
        }
    }

    if !core_midpoint_index_contains(table, index, h_input) {
        index = core_midpoint_index_binary(table, h_input);
    }
    table.last_midpoint_index.store(index, Ordering::Relaxed);
    index
}

fn core_pwl_flux_density(
    table: &CoreTable,
    h_input: Value,
    input_domain: Value,
    fraction: bool,
) -> (Value, Value) {
    let points = table.points.as_slice();
    let last_index = points.len() - 1;
    let lower_midpoint = table.midpoints[0];
    if h_input <= lower_midpoint {
        let slope = core_segment_slope(points[0], points[1]);
        return core_linear_value(points[0], slope, h_input);
    }

    let upper_midpoint = table.midpoints[last_index - 1];
    if h_input >= upper_midpoint {
        let slope = core_segment_slope(points[last_index - 1], points[last_index]);
        return core_linear_value(points[last_index], slope, h_input);
    }

    let index = if table.strictly_increasing_h {
        core_midpoint_index_with_cursor(table, h_input)
    } else {
        let mut index = 1;
        while index < last_index && h_input >= table.midpoints[index] {
            index += 1;
        }
        index
    };

    if index < last_index {
        let lower_seg = points[index].h - points[index - 1].h;
        let upper_seg = points[index + 1].h - points[index].h;
        let domain = if fraction {
            input_domain * lower_seg.min(upper_seg)
        } else {
            input_domain
        };
        let threshold_lower = points[index].h - domain;
        let threshold_upper = points[index].h + domain;

        if h_input < threshold_lower {
            let slope = core_segment_slope(points[index - 1], points[index]);
            return core_linear_value(points[index], slope, h_input);
        }
        if h_input < threshold_upper {
            return smooth_corner(
                h_input,
                points[index].h,
                points[index].b,
                domain,
                core_segment_slope(points[index - 1], points[index]),
                core_segment_slope(points[index], points[index + 1]),
            );
        }

        let slope = core_segment_slope(points[index], points[index + 1]);
        return core_linear_value(points[index], slope, h_input);
    }

    let slope = core_segment_slope(points[last_index - 1], points[last_index]);
    core_linear_value(points[last_index], slope, h_input)
}

fn core_pwl_eval_from_table(ctx: &CmContext, table: &CoreTable) -> CmResult<CoreEval> {
    let input_domain = core_input_domain(ctx)?;
    let fraction = boolean_param(ctx, "fraction", true)?;
    if !core_pwl_smoothing_allowed(table, input_domain, fraction) {
        return Ok(CoreEval {
            current: 0.0,
            derivative: 0.0,
        });
    }

    let area = core_area(ctx)?;
    let length = core_length(ctx)?;
    let h_input = ctx.input("mc") / length;
    let (flux_density, dflux_density_dh) =
        core_pwl_flux_density(table, h_input, input_domain, fraction);

    Ok(CoreEval {
        current: flux_density * area,
        derivative: dflux_density_dh * area / length,
    })
}

fn core_pwl_eval(ctx: &mut CmContext) -> CmResult<CoreEval> {
    let table = cache_core_table(ctx)?;
    core_pwl_eval_from_table(ctx, &table)
}

fn core_pwl_eval_for_context(ctx: &CmContext) -> CmResult<CoreEval> {
    if let Some(resource) = ctx.resource::<CoreTableResource>(CORE_TABLE_RESOURCE)
        && core_table_signature_matches(ctx, &resource.signature)
    {
        let table = resource.data.clone()?;
        return core_pwl_eval_from_table(ctx, &table);
    }

    let table = core_table_uncached(ctx)?;
    core_pwl_eval_from_table(ctx, &table)
}

fn core_hysteresis_params(ctx: &CmContext) -> CmResult<CoreHysteresisParams> {
    let in_low = finite_param(ctx, "in_low", 0.0)?;
    let in_high = finite_param(ctx, "in_high", 1.0)?;
    let hyst = finite_param(ctx, "hyst", 0.1)?.max(0.0);
    if in_high == in_low {
        return Err(invalid_param(
            "in_high",
            format!("in_high must differ from in_low, got in_low={in_low}, in_high={in_high}"),
        ));
    }

    let input_domain = core_input_domain(ctx)?;
    let fraction = boolean_param(ctx, "fraction", true)?;
    Ok(CoreHysteresisParams {
        in_low,
        in_high,
        hyst,
        out_lower_limit: finite_param(ctx, "out_lower_limit", 0.0)?,
        out_upper_limit: finite_param(ctx, "out_upper_limit", 1.0)?,
        input_domain: if fraction {
            input_domain * (in_high - in_low)
        } else {
            input_domain
        },
    })
}

fn core_hysteresis_eval_for_context(ctx: &CmContext) -> CmResult<(CoreEval, i64)> {
    let params = core_hysteresis_params(ctx)?;
    let slope =
        (params.out_upper_limit - params.out_lower_limit) / (params.in_high - params.in_low);
    let x_rise_linear = params.in_low + params.hyst;
    let x_rise_zero = params.in_high + params.hyst;
    let x_fall_linear = params.in_high - params.hyst;
    let x_fall_zero = params.in_low - params.hyst;
    let input = ctx.input("mc");
    let old_state = ctx.int_state(0);
    let old_rising = if old_state == CORE_HYSTERESIS_UNINITIALIZED {
        input < x_rise_zero + params.input_domain
    } else {
        old_state == CORE_HYSTERESIS_RISING
    };

    let mut rising = old_rising;
    let (current, derivative) = if old_rising {
        if input <= x_rise_linear - params.input_domain {
            (params.out_lower_limit, 0.0)
        } else if input <= x_rise_linear + params.input_domain {
            smooth_corner(
                input,
                x_rise_linear,
                params.out_lower_limit,
                params.input_domain,
                0.0,
                slope,
            )
        } else if input <= x_rise_zero - params.input_domain {
            (
                (input - x_rise_linear) * slope + params.out_lower_limit,
                slope,
            )
        } else if input <= x_rise_zero + params.input_domain {
            smooth_corner(
                input,
                x_rise_zero,
                params.out_upper_limit,
                params.input_domain,
                slope,
                0.0,
            )
        } else {
            rising = false;
            (params.out_upper_limit, 0.0)
        }
    } else if input >= x_fall_linear + params.input_domain {
        (params.out_upper_limit, 0.0)
    } else if input >= x_fall_linear - params.input_domain {
        smooth_corner(
            input,
            x_fall_linear,
            params.out_upper_limit,
            params.input_domain,
            slope,
            0.0,
        )
    } else if input >= x_fall_zero + params.input_domain {
        (
            (input - x_fall_zero) * slope + params.out_lower_limit,
            slope,
        )
    } else if input >= x_fall_zero - params.input_domain {
        smooth_corner(
            input,
            x_fall_zero,
            params.out_lower_limit,
            params.input_domain,
            0.0,
            slope,
        )
    } else {
        rising = true;
        (params.out_lower_limit, 0.0)
    };

    let next_state = if rising {
        CORE_HYSTERESIS_RISING
    } else {
        CORE_HYSTERESIS_FALLING
    };

    Ok((
        CoreEval {
            current,
            derivative,
        },
        next_state,
    ))
}

fn core_hysteresis_eval(ctx: &mut CmContext) -> CmResult<CoreEval> {
    let (eval, next_state) = core_hysteresis_eval_for_context(ctx)?;
    xtradev_set_int_state(ctx, 0, next_state);
    Ok(eval)
}

fn core_eval(ctx: &mut CmContext) -> CmResult<CoreEval> {
    match core_mode(ctx)? {
        CORE_MODE_PWL => core_pwl_eval(ctx),
        CORE_MODE_HYSTERESIS => core_hysteresis_eval(ctx),
        _ => unreachable!("core_mode validates the mode range"),
    }
}

fn core_eval_for_context(ctx: &CmContext) -> CmResult<CoreEval> {
    match core_mode(ctx)? {
        CORE_MODE_PWL => core_pwl_eval_for_context(ctx),
        CORE_MODE_HYSTERESIS => core_hysteresis_eval_for_context(ctx).map(|(eval, _)| eval),
        _ => unreachable!("core_mode validates the mode range"),
    }
}

fn ilimit_check(ctx: &CmContext) -> CmResult<()> {
    finite_param(ctx, "in_offset", 0.0)?;
    finite_param(ctx, "gain", 1.0)?;
    finite_param(ctx, "r_out_source", 1.0)?;
    finite_param(ctx, "r_out_sink", 1.0)?;
    finite_param(ctx, "i_limit_source", 10.0e-3)?;
    finite_param(ctx, "i_limit_sink", 10.0e-3)?;
    finite_param(ctx, "v_pwr_range", 1.0e-6)?;
    finite_param(ctx, "i_source_range", 1.0e-9)?;
    finite_param(ctx, "i_sink_range", 1.0e-9)?;
    finite_param(ctx, "r_out_domain", 1.0e-9)?;
    Ok(())
}

// 1.57079 rad is XSPICE's published `angle` ceiling for `seegen`, not a
// rounded FRAC_PI_2; substituting the constant would change the clamp.
#[allow(clippy::approx_constant)]
fn seegen_params(ctx: &CmContext) -> CmResult<SeeGeneratorParams> {
    let tfall = finite_param(ctx, "tfall", 500.0e-12)?;
    let trise = finite_param(ctx, "trise", 20.0e-12)?;

    let tdelay = finite_param(ctx, "tdelay", 0.0)?;
    let tperiod = finite_param(ctx, "tperiod", 0.0)?;
    let inull = finite_param(ctx, "inull", 0.0)?;
    let let_value = finite_param(ctx, "let", 10.0)?;
    let cdepth = finite_param(ctx, "cdepth", 1.0)?;
    let angle = finite_param(ctx, "angle", 0.0)?.clamp(0.0, 1.57079);
    let ctrlthres = finite_param(ctx, "ctrlthres", 0.5)?;
    let perlim = boolean_param(ctx, "perlim", true)?;

    Ok(SeeGeneratorParams {
        tfall,
        trise,
        tdelay,
        tperiod,
        inull,
        let_value,
        cdepth,
        angle,
        ctrlthres,
        perlim,
    })
}

fn seegen_peak_time(start: Value, params: SeeGeneratorParams) -> Value {
    start
        + params.tfall * params.trise * (params.trise / params.tfall).ln()
            / (params.trise - params.tfall)
}

fn seegen_channel_advance_time(start: Value, params: SeeGeneratorParams) -> Option<Value> {
    (params.tperiod > 0.0).then_some(start + params.tperiod * 0.9)
}

fn seegen_request_pulse_breakpoints(ctx: &mut CmContext, start: Value, params: SeeGeneratorParams) {
    if !xtradev_commits_state(ctx) {
        return;
    }
    if start.is_finite() && start >= ctx.time {
        ctx.request_breakpoint(start);
    }
    let peak = seegen_peak_time(start, params);
    if peak.is_finite() && peak >= ctx.time {
        ctx.request_breakpoint(peak);
    }
    if let Some(advance) = seegen_channel_advance_time(start, params)
        && advance.is_finite()
        && advance >= ctx.time
    {
        ctx.request_breakpoint(advance);
    }
}

fn seegen_push_pulse_breakpoints(
    breakpoints: &mut Vec<Value>,
    start: Value,
    params: SeeGeneratorParams,
) {
    if start.is_finite() && start >= 0.0 {
        breakpoints.push(start);
    }
    let peak = seegen_peak_time(start, params);
    if peak.is_finite() && peak >= 0.0 {
        breakpoints.push(peak);
    }
    if let Some(advance) = seegen_channel_advance_time(start, params)
        && advance.is_finite()
        && advance >= 0.0
    {
        breakpoints.push(advance);
    }
}

fn seegen_effective_inull(params: SeeGeneratorParams) -> Value {
    if params.inull != 0.0 {
        return params.inull;
    }

    let let_eff = params.let_value / params.angle.cos();
    let collected_charge = 1.035e-14 * let_eff * params.cdepth;
    collected_charge / (params.tfall - params.trise)
}

fn seegen_current(time: Value, pulse_start: Value, params: SeeGeneratorParams) -> Value {
    if time < pulse_start {
        return 0.0;
    }

    let elapsed = time - pulse_start;
    let inull = seegen_effective_inull(params);
    inull * (-(elapsed / params.tfall)).exp() - inull * (-(elapsed / params.trise)).exp()
}

fn seegen_ctrl_connected(ctx: &CmContext) -> bool {
    ctx.port_width("ctrl") > 0
}

fn seegen_mon_connected(ctx: &CmContext) -> bool {
    ctx.port_width("mon") > 0
}

const SEEGEN_STATE_LAST_START: usize = 0;
const SEEGEN_STATE_LAST_CTRL: usize = 1;
const SEEGEN_INT_INITIALIZED: usize = 0;
const SEEGEN_INT_PULSE_NUMBER: usize = 1;

fn seegen_output_window_elapsed(
    time: Value,
    pulse_start: Value,
    params: SeeGeneratorParams,
) -> bool {
    time > pulse_start + params.tperiod * 0.9
}

fn seegen_initial_runtime(ctx: &CmContext, params: SeeGeneratorParams) -> (Value, Value, i64) {
    let ctrl_connected = seegen_ctrl_connected(ctx);
    let ctrl = if ctrl_connected {
        ctx.input("ctrl")
    } else {
        1.0
    };
    let first_start = if ctrl_connected {
        1.0e12
    } else {
        params.tdelay
    };

    (first_start, ctrl, 1)
}

fn node_row(node: usize) -> Option<usize> {
    node.checked_sub(1)
}

fn stamp_pair_conductance(ctx: &mut CmContext, pair: (usize, usize), conductance: Value) {
    let (pos, neg) = pair;
    let pos = node_row(pos);
    let neg = node_row(neg);

    if let Some(row) = pos {
        ctx.stamp_conductance(row, row, conductance);
    }
    if let Some(row) = neg {
        ctx.stamp_conductance(row, row, conductance);
    }
    if let (Some(row_pos), Some(row_neg)) = (pos, neg) {
        ctx.stamp_conductance(row_pos, row_neg, -conductance);
        ctx.stamp_conductance(row_neg, row_pos, -conductance);
    }
}

fn stamp_pair_current_rhs(ctx: &mut CmContext, pair: (usize, usize), equivalent: Value) {
    if let Some(row) = node_row(pair.0) {
        ctx.stamp_rhs(row, -equivalent);
    }
    if let Some(row) = node_row(pair.1) {
        ctx.stamp_rhs(row, equivalent);
    }
}

fn finite_reactive_param(ctx: &CmContext, name: &str, model: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid_param(
            name,
            format!("{model}: {name} must be finite, got {value}"),
        ))
    }
}

fn transient_integrator_partial(ctx: &CmContext) -> Value {
    if ctx.is_transient() && ctx.timestep.is_finite() && ctx.timestep > 0.0 {
        ctx.timestep
    } else {
        0.0
    }
}

fn xtradev_commits_state(ctx: &CmContext) -> bool {
    ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe
}

fn xtradev_set_state(ctx: &mut CmContext, index: usize, value: Value) {
    if xtradev_commits_state(ctx) {
        ctx.set_state(index, value);
    }
}

fn xtradev_set_int_state(ctx: &mut CmContext, index: usize, value: i64) {
    if xtradev_commits_state(ctx) {
        ctx.set_int_state(index, value);
    }
}

fn transient_partial(ctx: &CmContext, scale: Value) -> Value {
    if ctx.is_transient()
        && ctx.analog_ramp_factor() >= 1.0
        && ctx.timestep.is_finite()
        && ctx.timestep > 0.0
        && scale.is_finite()
        && scale != 0.0
    {
        transient_integrator_partial(ctx) / scale
    } else {
        0.0
    }
}

impl CodeModel for CapacitorIc {
    fn name(&self) -> &str {
        "capacitoric"
    }

    fn description(&self) -> &str {
        "XSPICE capacitor with voltage initial condition"
    }

    fn ports(&self) -> &[PortSpec] {
        capacitoric_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        capacitoric_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        finite_reactive_param(ctx, "c", "capacitoric")?;
        let ic = finite_reactive_param(ctx, "ic", "capacitoric")?;
        ctx.allocate_states(1);
        ctx.set_initial_state(0, ic);
        Ok(())
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        let ramptime = ctx.ramptime();
        if ramptime.is_finite() && ramptime > 0.0 {
            Ok(vec![ramptime])
        } else {
            Ok(Vec::new())
        }
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let capacitance = finite_reactive_param(ctx, "c", "capacitoric")?;
        let ic = finite_reactive_param(ctx, "ic", "capacitoric")?;
        if ctx.is_dc() {
            ctx.set_output_with_partial("cap", ic, 0.0);
            return Ok(());
        }

        let ramp_factor = ctx.analog_ramp_factor();
        if ctx.is_transient() && ramp_factor < 1.0 {
            let output = ic * ramp_factor;
            xtradev_set_state(ctx, 0, output);
            ctx.set_output_with_partial("cap", output, 0.0);
            return Ok(());
        }

        let partial = transient_partial(ctx, capacitance);
        let output = if partial != 0.0 {
            ctx.state_prev(0) + partial * ctx.input("cap")
        } else {
            ctx.state_prev(0)
        };
        xtradev_set_state(ctx, 0, output);
        ctx.set_output_with_partial("cap", output, partial);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("cap") {
            return Vec::new();
        }
        let Ok(capacitance) = finite_reactive_param(ctx, "c", "capacitoric") else {
            return Vec::new();
        };
        let partial = transient_partial(ctx, capacitance);
        if partial != 0.0 {
            vec![("cap".to_string(), partial)]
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
        if !output_port.eq_ignore_ascii_case("cap") {
            return Vec::new();
        }
        let Ok(capacitance) = finite_reactive_param(ctx, "c", "capacitoric") else {
            return Vec::new();
        };
        let omega = 2.0 * std::f64::consts::PI * frequency;
        if !omega.is_finite() || omega == 0.0 {
            return Vec::new();
        }
        let denominator = omega * capacitance;
        if !denominator.is_finite() || denominator == 0.0 {
            return Vec::new();
        }
        let partial = Complex64::new(0.0, -1.0 / denominator);
        if partial.im.is_finite() {
            vec![("cap".to_string(), partial)]
        } else {
            Vec::new()
        }
    }
}

impl CodeModel for InductorIc {
    fn name(&self) -> &str {
        "inductoric"
    }

    fn description(&self) -> &str {
        "XSPICE inductor with current initial condition"
    }

    fn ports(&self) -> &[PortSpec] {
        inductoric_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        inductoric_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        finite_reactive_param(ctx, "l", "inductoric")?;
        let ic = finite_reactive_param(ctx, "ic", "inductoric")?;
        ctx.allocate_states(1);
        ctx.set_initial_state(0, ic);
        Ok(())
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        let ramptime = ctx.ramptime();
        if ramptime.is_finite() && ramptime > 0.0 {
            Ok(vec![ramptime])
        } else {
            Ok(Vec::new())
        }
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let inductance = finite_reactive_param(ctx, "l", "inductoric")?;
        let ic = finite_reactive_param(ctx, "ic", "inductoric")?;
        let pair = ctx.port_node_pair("ind").unwrap_or((0, 0));

        let (current, partial) = if ctx.is_dc() {
            (ic, 0.0)
        } else if ctx.is_transient() && ctx.analog_ramp_factor() < 1.0 {
            let current = ic * ctx.analog_ramp_factor();
            xtradev_set_state(ctx, 0, current);
            (current, 0.0)
        } else {
            let partial = transient_partial(ctx, inductance);
            let current = if partial != 0.0 {
                ctx.state_prev(0) + partial * ctx.input("ind")
            } else {
                ctx.state_prev(0)
            };
            xtradev_set_state(ctx, 0, current);
            (current, partial)
        };

        if partial != 0.0 {
            stamp_pair_conductance(ctx, pair, partial);
        }
        if !ctx.is_ac() {
            stamp_pair_current_rhs(ctx, pair, current - partial * ctx.input("ind"));
        }
        ctx.set_output_with_partial("ind", current, partial);
        Ok(())
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        if !output_port.eq_ignore_ascii_case("ind") {
            return Vec::new();
        }
        let Ok(inductance) = finite_reactive_param(ctx, "l", "inductoric") else {
            return Vec::new();
        };
        let omega = 2.0 * std::f64::consts::PI * frequency;
        if !omega.is_finite() {
            return Vec::new();
        }
        // An inductor's admittance, 1/(jωL). ngspice-46 stamps jωL, a
        // capacitor's form; LTspice's AC of the native inductor decides. At
        // DC the inductor is a short no conductance port holds: the
        // admittance is infinite, and AC refuses it by name. Where ωL
        // overflows, the inductor is open.
        let reactance = omega * inductance;
        if reactance.is_infinite() {
            return Vec::new();
        }
        vec![("ind".to_string(), Complex64::new(0.0, -1.0 / reactance))]
    }
}

pub(super) fn potentiometer() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "potentiometer",
        description: "Three-terminal analog potentiometer",
        ports: potentiometer_ports(),
        parameters: potentiometer_parameters(),
        check: potentiometer_check,
    }
}

pub(super) fn aswitch() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "aswitch",
        description: "Official XSPICE analog switch",
        ports: aswitch_ports(),
        parameters: aswitch_parameters(),
        check: aswitch_check,
    }
}

pub(super) fn pswitch() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "pswitch",
        description: "PSPICE-compatible analog switch",
        ports: pswitch_ports(),
        parameters: pswitch_parameters(),
        check: pswitch_check,
    }
}

pub(super) fn sidiode() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "sidiode",
        description: "Simple diode",
        ports: sidiode_ports(),
        parameters: sidiode_parameters(),
        check: sidiode_check,
    }
}

pub(super) fn zener() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "zener",
        description: "Zener diode",
        ports: zener_ports(),
        parameters: zener_parameters(),
        check: zener_check,
    }
}

pub(super) fn memristor() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "memristor",
        description: "Threshold memristive device",
        ports: memristor_ports(),
        parameters: memristor_parameters(),
        check: memristor_check,
    }
}

impl CodeModel for Core {
    fn name(&self) -> &str {
        "core"
    }

    fn description(&self) -> &str {
        "Magnetic core"
    }

    fn ports(&self) -> &[PortSpec] {
        core_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        core_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        core_validate_common(ctx)?;
        if core_mode(ctx)? == CORE_MODE_HYSTERESIS {
            core_hysteresis_params(ctx)?;
        }
        ctx.allocate_int_states(1);
        ctx.set_int_state(0, CORE_HYSTERESIS_UNINITIALIZED);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let eval = core_eval(ctx)?;
        let pair = ctx.port_node_pair("mc").unwrap_or((0, 0));

        stamp_pair_conductance(ctx, pair, eval.derivative);
        if !ctx.is_ac() {
            let equivalent = eval.current - eval.derivative * ctx.input("mc");
            stamp_pair_current_rhs(ctx, pair, equivalent);
        }
        ctx.set_output("mc", eval.current);

        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("mc") {
            return Vec::new();
        }
        let Ok(eval) = core_eval_for_context(ctx) else {
            return Vec::new();
        };
        vec![("mc".to_string(), eval.derivative)]
    }
}

pub(super) fn cmeter() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "cmeter",
        description: "ATESSE-compatible capacitance meter",
        ports: meter_ports(),
        parameters: meter_parameters(),
        check: |_| Ok(()),
    }
}

pub(super) fn lmeter() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "lmeter",
        description: "ATESSE-compatible inductance meter",
        ports: meter_ports(),
        parameters: meter_parameters(),
        check: |_| Ok(()),
    }
}

pub(super) fn lcouple() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "lcouple",
        description: "Inductive coupling for magnetic core models",
        ports: lcouple_ports(),
        parameters: lcouple_parameters(),
        check: |ctx| finite_param(ctx, "num_turns", 1.0).map(drop),
    }
}

pub(super) fn ilimit() -> CodeModelDeclaration {
    CodeModelDeclaration {
        name: "ilimit",
        description: "Current-limited analog output driver",
        ports: ilimit_ports(),
        parameters: ilimit_parameters(),
        check: ilimit_check,
    }
}

impl CodeModel for SeeGenerator {
    fn name(&self) -> &str {
        "seegen"
    }

    fn description(&self) -> &str {
        "Single-event-effect current generator"
    }

    fn ports(&self) -> &[PortSpec] {
        seegen_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        seegen_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        ctx.allocate_states(2);
        ctx.allocate_int_states(2);
        ctx.set_initial_state(SEEGEN_STATE_LAST_START, 1.0e12);
        ctx.set_initial_state(SEEGEN_STATE_LAST_CTRL, 0.0);
        ctx.set_int_state(SEEGEN_INT_INITIALIZED, 0);
        ctx.set_int_state(SEEGEN_INT_PULSE_NUMBER, 1);
        seegen_params(ctx)?;
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let params = seegen_params(ctx)?;
        let width = ctx.port_width("out").max(1);

        if ctx.is_ac() {
            return Ok(());
        }
        if !ctx.is_transient() {
            ctx.set_output_vector_from_fn("out", width, |_| 0.0)?;
            ctx.set_output("mon", 0.0);
            return Ok(());
        }

        let ctrl_connected = seegen_ctrl_connected(ctx);
        let ctrl = if ctrl_connected {
            ctx.input("ctrl")
        } else {
            1.0
        };

        let initial_runtime = (ctx.int_state(SEEGEN_INT_INITIALIZED) == 0)
            .then(|| seegen_initial_runtime(ctx, params));
        let mut pulse_start = initial_runtime
            .map(|(start, _, _)| start)
            .unwrap_or_else(|| ctx.state(SEEGEN_STATE_LAST_START));
        let mut pulse_number = initial_runtime
            .map(|(_, _, number)| number)
            .unwrap_or_else(|| ctx.int_state(SEEGEN_INT_PULSE_NUMBER).max(1));
        let last_ctrl = initial_runtime
            .map(|(_, last_ctrl, _)| last_ctrl)
            .unwrap_or_else(|| ctx.state(SEEGEN_STATE_LAST_CTRL));
        let mut assign_outputs = true;

        if ctrl_connected && last_ctrl < params.ctrlthres && ctrl >= params.ctrlthres {
            pulse_start = ctx.time + params.tdelay;
            pulse_number = 1;
            assign_outputs = true;
            seegen_request_pulse_breakpoints(ctx, pulse_start, params);
        }

        let current = if (1..=width as i64).contains(&pulse_number) {
            seegen_current(ctx.time, pulse_start, params)
        } else {
            0.0
        };

        if seegen_output_window_elapsed(ctx.time, pulse_start, params) {
            let next_pulse_number = pulse_number + 1;
            if next_pulse_number > width as i64 && params.perlim {
                pulse_start = 1.0e12;
                pulse_number = next_pulse_number;
                assign_outputs = false;
            } else {
                pulse_start += params.tperiod;
                pulse_number = if next_pulse_number > width as i64 {
                    1
                } else {
                    next_pulse_number
                };
                seegen_request_pulse_breakpoints(ctx, pulse_start, params);
            }
        }

        if assign_outputs && (1..=width as i64).contains(&pulse_number) {
            let active_index = pulse_number as usize - 1;
            ctx.set_output_vector_from_fn("out", width, |index| {
                if index == active_index { current } else { 0.0 }
            })?;
            if seegen_mon_connected(ctx) {
                ctx.set_output("mon", current);
            } else {
                ctx.set_output("mon", 0.0);
            }
        }
        xtradev_set_state(ctx, SEEGEN_STATE_LAST_START, pulse_start);
        xtradev_set_state(ctx, SEEGEN_STATE_LAST_CTRL, ctrl);
        xtradev_set_int_state(ctx, SEEGEN_INT_INITIALIZED, 1);
        xtradev_set_int_state(ctx, SEEGEN_INT_PULSE_NUMBER, pulse_number);

        Ok(())
    }

    fn ac_gain(&self, _ctx: &CmContext) -> Vec<Value> {
        Vec::new()
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        let params = seegen_params(ctx)?;
        if seegen_ctrl_connected(ctx) {
            return Ok(Vec::new());
        }

        let width = ctx.port_width("out").max(1);
        let pulse_count = if params.tperiod > 0.0 && params.perlim {
            width
        } else {
            1
        };

        let breakpoint_capacity = pulse_count.checked_mul(3).ok_or_else(|| {
            CmError::EvaluationError(format!(
                "seegen breakpoint count for {pulse_count} pulses exceeds addressable memory"
            ))
        })?;
        let mut breakpoints = Vec::new();
        breakpoints
            .try_reserve_exact(breakpoint_capacity)
            .map_err(|err| {
                CmError::EvaluationError(format!(
                    "seegen unable to reserve storage for {breakpoint_capacity} breakpoints: {err}"
                ))
            })?;
        for index in 0..pulse_count {
            let start = params.tdelay + params.tperiod.max(0.0) * index as Value;
            seegen_push_pulse_breakpoints(&mut breakpoints, start, params);
        }
        Ok(breakpoints)
    }
}

macro_rules! xtradev_model_alias {
    ($alias:ident, $target:ident, $name:literal) => {
        #[derive(Debug, Default)]
        pub struct $alias;

        impl CodeModel for $alias {
            fn name(&self) -> &str {
                $name
            }

            fn description(&self) -> &str {
                $target.description()
            }

            fn ports(&self) -> &[PortSpec] {
                $target.ports()
            }

            fn parameters(&self) -> &[ParamSpec] {
                $target.parameters()
            }

            fn requires_conservative_newton_damping(&self) -> bool {
                $target.requires_conservative_newton_damping()
            }

            fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
                $target.init(ctx)
            }

            fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
                $target.evaluate(ctx)
            }

            fn ac_gain(&self, ctx: &CmContext) -> Vec<Value> {
                $target.ac_gain(ctx)
            }

            fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
                $target.excludes_output_from_transient_voltage_lte(output_port)
            }

            fn output_input_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
            ) -> Vec<(String, Value)> {
                $target.output_input_partials(ctx, output_port)
            }

            fn output_input_vector_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
            ) -> Vec<(String, usize, Value)> {
                $target.output_input_vector_partials(ctx, output_port)
            }

            fn output_vector_input_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                output_index: usize,
            ) -> Vec<(String, Value)> {
                $target.output_vector_input_partials(ctx, output_port, output_index)
            }

            fn output_vector_input_vector_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                output_index: usize,
            ) -> Vec<(String, usize, Value)> {
                $target.output_vector_input_vector_partials(ctx, output_port, output_index)
            }

            fn output_input_ac_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                frequency: Value,
            ) -> Vec<(String, Complex64)> {
                $target.output_input_ac_partials(ctx, output_port, frequency)
            }

            fn output_input_vector_ac_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                frequency: Value,
            ) -> Vec<(String, usize, Complex64)> {
                $target.output_input_vector_ac_partials(ctx, output_port, frequency)
            }

            fn output_vector_input_ac_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                output_index: usize,
                frequency: Value,
            ) -> Vec<(String, Complex64)> {
                $target.output_vector_input_ac_partials(ctx, output_port, output_index, frequency)
            }

            fn output_vector_input_vector_ac_partials(
                &self,
                ctx: &CmContext,
                output_port: &str,
                output_index: usize,
                frequency: Value,
            ) -> Vec<(String, usize, Complex64)> {
                $target.output_vector_input_vector_ac_partials(
                    ctx,
                    output_port,
                    output_index,
                    frequency,
                )
            }

            fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
                $target.transient_breakpoints(ctx)
            }
        }
    };
}

xtradev_model_alias!(CapacitorAlias, CapacitorIc, "capacitor");
xtradev_model_alias!(InductorAlias, InductorIc, "inductor");
xtradev_model_alias!(SeeGeneratorAlias, SeeGenerator, "seegenerator");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacitoric_rollbackable_probe_does_not_commit_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("c", 2.0);
        ctx.set_param("ic", 1.0);
        ctx.set_input_analog("cap", 4.0);
        ctx.time = 0.5;
        ctx.timestep = 0.5;

        CapacitorIc.init(&mut ctx).expect("capacitoric init");
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        CapacitorIc.evaluate(&mut ctx).expect("probes capacitoric");
        assert_eq!(
            ctx.state(0),
            1.0,
            "rollbackable capacitoric probe must not commit stored voltage"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        CapacitorIc.evaluate(&mut ctx).expect("commits capacitoric");
        assert_eq!(ctx.state(0), 2.0);
    }

    #[test]
    fn capacitoric_ramptime_ramps_initial_condition_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("c", 2.0);
        ctx.set_param("ic", 4.0);
        ctx.set_ramptime(2.0);
        ctx.set_input_analog("cap", 100.0);
        ctx.time = 0.5;
        ctx.timestep = 0.5;

        CapacitorIc.init(&mut ctx).expect("capacitoric init");
        CapacitorIc.evaluate(&mut ctx).expect("ramps capacitoric");

        assert_eq!(ctx.output("cap"), 1.0);
        assert_eq!(ctx.partial("cap"), 0.0);
        assert_eq!(ctx.state(0), 1.0);
        assert_eq!(
            CapacitorIc
                .transient_breakpoints(&ctx)
                .expect("breakpoints"),
            vec![2.0]
        );
    }

    #[test]
    fn inductoric_rollbackable_probe_does_not_commit_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("l", 2.0);
        ctx.set_param("ic", 1.0);
        ctx.set_input_analog("ind", 4.0);
        ctx.time = 0.5;
        ctx.timestep = 0.5;

        InductorIc.init(&mut ctx).expect("inductoric init");
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        InductorIc.evaluate(&mut ctx).expect("probes inductoric");
        assert_eq!(
            ctx.state(0),
            1.0,
            "rollbackable inductoric probe must not commit stored current"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        InductorIc.evaluate(&mut ctx).expect("commits inductoric");
        assert_eq!(ctx.state(0), 2.0);
    }

    #[test]
    fn inductoric_ramptime_ramps_initial_condition_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_param("l", 2.0);
        ctx.set_param("ic", 4.0);
        ctx.set_ramptime(2.0);
        ctx.set_input_analog("ind", 100.0);
        ctx.time = 0.5;
        ctx.timestep = 0.5;

        InductorIc.init(&mut ctx).expect("inductoric init");
        InductorIc.evaluate(&mut ctx).expect("ramps inductoric");

        assert_eq!(ctx.output("ind"), 1.0);
        assert_eq!(ctx.partial("ind"), 0.0);
        assert_eq!(ctx.state(0), 1.0);
        assert_eq!(
            InductorIc.transient_breakpoints(&ctx).expect("breakpoints"),
            vec![2.0]
        );
    }

    #[test]
    fn reactive_initial_conditions_and_lcouple_turns_reject_nonfinite_params() {
        let mut cap_ctx = CmContext::new();
        cap_ctx.set_param("c", 1.0);
        cap_ctx.set_param("ic", f64::NAN);
        assert!(matches!(
            CapacitorIc.init(&mut cap_ctx),
            Err(CmError::InvalidParameter { .. })
        ));

        let mut ind_ctx = CmContext::new();
        ind_ctx.set_param("l", 1.0);
        ind_ctx.set_param("ic", f64::INFINITY);
        assert!(matches!(
            InductorIc.init(&mut ind_ctx),
            Err(CmError::InvalidParameter { .. })
        ));

        let mut coupling_ctx = CmContext::new();
        coupling_ctx.set_param("num_turns", f64::NAN);
        assert!(matches!(
            (lcouple().check)(&coupling_ctx),
            Err(CmError::InvalidParameter { .. })
        ));
    }

    #[test]
    fn reactive_ac_partials_suppress_nonfinite_values() {
        let mut cap_ctx = CmContext::new();
        cap_ctx.set_param("c", 0.0);
        assert!(
            CapacitorIc
                .output_input_ac_partials(&cap_ctx, "cap", 1.0)
                .is_empty(),
            "zero capacitance must not produce an infinite AC partial"
        );

        cap_ctx.set_param("c", 1.0);
        assert!(
            !CapacitorIc
                .output_input_ac_partials(&cap_ctx, "cap", 1.0)
                .is_empty(),
            "finite capacitance should still produce an AC partial"
        );

        let mut ind_ctx = CmContext::new();
        ind_ctx.set_param("l", f64::MAX);
        assert!(
            InductorIc
                .output_input_ac_partials(&ind_ctx, "ind", f64::MAX)
                .is_empty(),
            "overflowing inductor reactance must not produce an infinite AC partial"
        );
    }

    #[test]
    fn xtradev_boolean_params_reject_nonfinite_values() {
        for (name, default) in [
            ("log", false),
            ("limit", false),
            ("limit_switch", false),
            ("fraction", true),
            ("perlim", true),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_param(name, f64::NAN);
            assert_invalid_param_name(boolean_param(&ctx, name, default), name);
        }

        let mut potentiometer_ctx = CmContext::new();
        potentiometer_ctx.set_param("log", f64::NAN);
        assert_invalid_param_name((potentiometer().check)(&potentiometer_ctx), "log");
    }

    fn assert_invalid_param_name<T: std::fmt::Debug>(result: CmResult<T>, expected_name: &str) {
        match result {
            Err(CmError::InvalidParameter { name, .. }) => assert_eq!(name, expected_name),
            other => panic!("expected InvalidParameter for {expected_name}, got {other:?}"),
        }
    }

    #[test]
    fn seegen_rollbackable_probe_does_not_commit_runtime_or_breakpoints() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_port_width("ctrl", 0);
        ctx.set_port_width("mon", 0);
        ctx.set_port_width("out", 2);
        ctx.set_param("tfall", 2.0e-9);
        ctx.set_param("trise", 0.2e-9);
        ctx.set_param("tdelay", 0.0);
        ctx.set_param("tperiod", 1.0e-9);
        ctx.set_param("inull", 1.0);
        ctx.time = 0.9e-9 + 5.0e-19;

        SeeGenerator.init(&mut ctx).expect("seegen init");
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        SeeGenerator.evaluate(&mut ctx).expect("probes seegen");
        assert_eq!(
            ctx.int_state(SEEGEN_INT_INITIALIZED),
            0,
            "rollbackable seegen probe must not mark runtime initialized"
        );
        assert_eq!(
            ctx.int_state(SEEGEN_INT_PULSE_NUMBER),
            1,
            "rollbackable seegen probe must not commit pulse channel"
        );
        assert!(
            ctx.take_requested_breakpoints().is_empty(),
            "rollbackable seegen probe must not queue dynamic breakpoints"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        SeeGenerator.evaluate(&mut ctx).expect("commits seegen");
        assert_eq!(ctx.int_state(SEEGEN_INT_INITIALIZED), 1);
        assert_eq!(ctx.int_state(SEEGEN_INT_PULSE_NUMBER), 2);
    }

    #[test]
    fn seegen_advances_output_channel_at_official_window_boundary() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_port_width("ctrl", 0);
        ctx.set_port_width("mon", 0);
        ctx.set_port_width("out", 2);
        ctx.set_param("tfall", 2.0e-9);
        ctx.set_param("trise", 0.2e-9);
        ctx.set_param("tdelay", 0.0);
        ctx.set_param("tperiod", 1.0e-9);
        ctx.set_param("inull", 1.0);

        SeeGenerator.init(&mut ctx).expect("seegen init");
        SeeGenerator
            .evaluate(&mut ctx)
            .expect("initial seegen evaluation");

        ctx.time = 0.9e-9 + 5.0e-19;
        SeeGenerator
            .evaluate(&mut ctx)
            .expect("boundary seegen evaluation");

        let out = ctx.output_vector("out");
        assert_eq!(ctx.int_state(SEEGEN_INT_PULSE_NUMBER), 2);
        assert!(
            out[0].abs() <= 1.0e-15 && out[1] > 0.0,
            "ngspice advances seegen output channel for TIME > start + 0.9*tperiod; got {out:?}"
        );
    }

    #[test]
    fn seegen_large_timestep_advances_only_one_channel_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        ctx.set_port_width("ctrl", 0);
        ctx.set_port_width("mon", 0);
        ctx.set_port_width("out", 3);
        ctx.set_param("tfall", 1.0e-9);
        ctx.set_param("trise", 0.2e-9);
        ctx.set_param("tdelay", 0.5e-9);
        ctx.set_param("tperiod", 1.0e-9);
        ctx.set_param("inull", 1.0e-3);
        ctx.set_param("perlim", 0.0);

        SeeGenerator.init(&mut ctx).expect("seegen init");
        SeeGenerator
            .evaluate(&mut ctx)
            .expect("initial seegen evaluation");

        ctx.time = 5.0e-9;
        SeeGenerator
            .evaluate(&mut ctx)
            .expect("large-step seegen evaluation");
        assert_eq!(ctx.int_state(SEEGEN_INT_PULSE_NUMBER), 2);
        assert!(
            (ctx.state(SEEGEN_STATE_LAST_START) - 1.5e-9).abs() < 1.0e-21,
            "ngspice advances seegen by one period per call, got start={:e}",
            ctx.state(SEEGEN_STATE_LAST_START)
        );

        ctx.time = 5.1e-9;
        SeeGenerator
            .evaluate(&mut ctx)
            .expect("follow-up seegen evaluation");
        let out = ctx.output_vector("out");
        let expected = 1.0e-3 * (-3.6_f64).exp() - 1.0e-3 * (-18.0_f64).exp();
        assert_eq!(ctx.int_state(SEEGEN_INT_PULSE_NUMBER), 3);
        assert!(
            out[0].abs() <= 1.0e-15
                && out[1].abs() <= 1.0e-15
                && (out[2] - expected).abs() <= 1.0e-12,
            "ngspice computes one delayed pulse tail and assigns it after one channel advance; expected out[2]={expected:e}, got {out:?}"
        );
    }

    #[test]
    fn core_table_cache_reloads_when_h_or_b_vectors_change() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("h_array", vec![0.0, 1.0, 2.0]);
        ctx.set_real_vector_param("b_array", vec![0.0, 1.0, 4.0]);

        let first = cache_core_table(&mut ctx).expect("core table caches");
        let second = cache_core_table(&mut ctx).expect("core table reuses cache");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(first.strictly_increasing_h);
        assert_eq!(first.midpoints, vec![0.5, 1.5]);
        assert_eq!(
            first.last_midpoint_index.load(Ordering::Relaxed),
            CORE_TABLE_UNSET_MIDPOINT_INDEX
        );

        ctx.set_real_vector_param("unrelated", vec![9.0, 10.0]);
        let after_unrelated =
            cache_core_table(&mut ctx).expect("unrelated vector preserves core table");
        assert!(Arc::ptr_eq(&first, &after_unrelated));

        ctx.set_real_vector_param("b_array", vec![0.0, 2.0, 8.0]);
        let updated = cache_core_table(&mut ctx).expect("updated core table caches");
        assert!(!Arc::ptr_eq(&first, &updated));
        assert_eq!(updated.points[1].b, 2.0);
    }

    #[test]
    fn core_pwl_binary_midpoint_lookup_matches_legacy_scan_path() {
        let table = core_table_from_points(vec![
            CorePoint { h: 0.0, b: 0.0 },
            CorePoint { h: 1.0, b: 1.0 },
            CorePoint { h: 2.0, b: 4.0 },
            CorePoint { h: 3.0, b: 9.0 },
            CorePoint { h: 4.0, b: 16.0 },
        ]);
        assert!(table.strictly_increasing_h);

        let mut legacy = table.clone();
        legacy.strictly_increasing_h = false;

        for h_input in [0.25, 0.5, 1.25, 1.5, 1.9, 2.5, 3.6] {
            let fast = core_pwl_flux_density(&table, h_input, 0.2, false);
            let scanned = core_pwl_flux_density(&legacy, h_input, 0.2, false);
            assert_eq!(fast, scanned, "h_input={h_input}");
        }
    }

    #[test]
    fn core_pwl_midpoint_cursor_falls_back_for_large_h_jumps() {
        let table = core_table_from_points(
            (0..=24)
                .map(|h| CorePoint {
                    h: h as Value,
                    b: (h * h) as Value,
                })
                .collect(),
        );
        assert!(table.strictly_increasing_h);

        let mut legacy = table.clone();
        legacy.strictly_increasing_h = false;

        let low = core_pwl_flux_density(&table, 2.25, 0.2, false);
        assert_eq!(low, core_pwl_flux_density(&legacy, 2.25, 0.2, false));
        assert_eq!(table.last_midpoint_index.load(Ordering::Relaxed), 2);

        let high = core_pwl_flux_density(&table, 22.25, 0.2, false);
        assert_eq!(high, core_pwl_flux_density(&legacy, 22.25, 0.2, false));
        assert_eq!(
            table.last_midpoint_index.load(Ordering::Relaxed),
            22,
            "large non-local h jumps should land on the binary-search midpoint index"
        );
    }

    #[test]
    fn core_pwl_partials_match_flux_derivative() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("h_array", vec![0.0, 1.0, 2.0]);
        ctx.set_real_vector_param("b_array", vec![0.0, 2.0, 5.0]);
        ctx.set_param("area", 2.0);
        ctx.set_param("length", 4.0);
        ctx.set_param("mode", CORE_MODE_PWL as Value);
        ctx.set_param("input_domain", 0.1);
        ctx.set_param("fraction", 0.0);
        ctx.set_input_analog("mc", 6.4);

        Core.init(&mut ctx).expect("core init");
        let eval = core_eval_for_context(&ctx).expect("read-only core eval");
        let partials = Core.output_input_partials(&ctx, "mc");

        assert_eq!(partials.len(), 1);
        assert_eq!(partials[0].0, "mc");
        assert!((eval.derivative - 1.5).abs() < 1.0e-15);
        assert!((partials[0].1 - eval.derivative).abs() < 1.0e-15);
    }

    #[test]
    fn core_hysteresis_clamps_negative_hysteresis_width() {
        let mut ctx = CmContext::new();
        ctx.set_input_analog("mc", 0.5);
        ctx.set_real_vector_param("h_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("b_array", vec![0.0, 1.0]);
        ctx.set_param("area", 1.0);
        ctx.set_param("length", 1.0);
        ctx.set_param("mode", CORE_MODE_HYSTERESIS as Value);
        ctx.set_param("in_low", 0.0);
        ctx.set_param("in_high", 1.0);
        ctx.set_param("hyst", -0.1);

        Core.init(&mut ctx)
            .expect("negative core hyst clamps to the official lower limit");

        ctx.set_param("hyst", 0.1);
        Core.init(&mut ctx)
            .expect("nonnegative core hyst initializes");
        ctx.set_param("hyst", -0.1);
        Core.evaluate(&mut ctx)
            .expect("mutated negative core hyst clamps during evaluation");

        let out = ctx.output("mc");
        assert!(
            (out - 0.5).abs() < 1.0e-12,
            "core hyst=-0.1 should behave like hyst=0 after clamping, got {out}"
        );
    }

    #[test]
    fn core_hysteresis_does_not_commit_rollbackable_probe_branch_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_real_vector_param("h_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("b_array", vec![0.0, 1.0]);
        ctx.set_param("area", 1.0);
        ctx.set_param("length", 1.0);
        ctx.set_param("mode", CORE_MODE_HYSTERESIS as Value);
        ctx.set_param("in_low", 0.0);
        ctx.set_param("in_high", 1.0);
        ctx.set_param("hyst", 0.2);
        ctx.set_param("out_lower_limit", 0.0);
        ctx.set_param("out_upper_limit", 1.0);
        ctx.set_param("input_domain", 0.0);
        ctx.set_param("fraction", 0.0);

        Core.init(&mut ctx).expect("core init");

        ctx.set_input_analog("mc", 0.0);
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        Core.evaluate(&mut ctx)
            .expect("records initial rising branch");
        assert_eq!(ctx.int_state(0), CORE_HYSTERESIS_RISING);

        ctx.set_input_analog("mc", 1.3);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        Core.evaluate(&mut ctx).expect("probes falling branch");
        assert_eq!(
            ctx.int_state(0),
            CORE_HYSTERESIS_RISING,
            "rollbackable core probe must not advance remembered hysteresis branch"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        Core.evaluate(&mut ctx)
            .expect("commits accepted falling branch");
        assert_eq!(ctx.int_state(0), CORE_HYSTERESIS_FALLING);
    }

    #[test]
    fn core_hysteresis_partials_do_not_commit_branch_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_real_vector_param("h_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("b_array", vec![0.0, 1.0]);
        ctx.set_param("area", 1.0);
        ctx.set_param("length", 1.0);
        ctx.set_param("mode", CORE_MODE_HYSTERESIS as Value);
        ctx.set_param("in_low", 0.0);
        ctx.set_param("in_high", 1.0);
        ctx.set_param("hyst", 0.2);
        ctx.set_param("out_lower_limit", 0.0);
        ctx.set_param("out_upper_limit", 1.0);
        ctx.set_param("input_domain", 0.0);
        ctx.set_param("fraction", 0.0);

        Core.init(&mut ctx).expect("core init");

        ctx.set_input_analog("mc", 0.0);
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        Core.evaluate(&mut ctx)
            .expect("records initial rising branch");
        assert_eq!(ctx.int_state(0), CORE_HYSTERESIS_RISING);

        ctx.set_input_analog("mc", 1.3);
        let partials = Core.output_input_partials(&ctx, "mc");

        assert_eq!(partials.len(), 1);
        assert_eq!(
            ctx.int_state(0),
            CORE_HYSTERESIS_RISING,
            "querying core partials must not advance remembered hysteresis branch"
        );
    }
}
