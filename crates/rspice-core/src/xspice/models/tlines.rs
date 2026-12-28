//! XSPICE transmission-line code models.

use crate::{Complex64, Value};
use std::sync::{Arc, Mutex, OnceLock};

use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, ParamSpec, PortDirection, PortSpec, PortType,
};

const C0: Value = 299_792_458.0;
const DB_TO_LOG_AMPLITUDE: Value = std::f64::consts::LN_10 / 20.0;
const COMPLEX_HYPERBOLIC_REAL_LIMIT: Value = 350.0;
const TLINE_AC_IMPEDANCE_RESOURCE: &str = "xspice.tlines.tline_ac_impedance";
const CPLINE_AC_IMPEDANCE_RESOURCE: &str = "xspice.tlines.cpline_ac_impedance";

/// Official XSPICE `tline` generic transmission-line model.
pub struct GenericTransmissionLine;

/// Official XSPICE `cpline` coupled transmission-line model.
pub struct CoupledTransmissionLine;

type TwoPortAcImpedances = (Complex64, Complex64);
type FourPortAcImpedances = (Complex64, Complex64, Complex64, Complex64);

#[derive(Debug, Clone, Copy, PartialEq)]
struct TlineAcImpedanceSignature {
    frequency: Value,
    length: Value,
    impedance: Value,
    attenuation_db: Value,
}

#[derive(Debug, Clone)]
struct TlineAcImpedanceResource {
    signature: TlineAcImpedanceSignature,
    result: CmResult<TwoPortAcImpedances>,
}

type TlineAcImpedanceCache = Mutex<Option<TlineAcImpedanceResource>>;

#[derive(Debug, Clone, Copy, PartialEq)]
struct CplineAcImpedanceSignature {
    frequency: Value,
    length: Value,
    ze: Value,
    zo: Value,
    ere: Value,
    ero: Value,
    ae_db: Value,
    ao_db: Value,
    terminal_senses: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CplineAcCoefficients {
    currents: FourPortAcImpedances,
    remote_voltages: Option<[Complex64; 2]>,
}

#[derive(Debug, Clone)]
struct CplineAcImpedanceResource {
    signature: CplineAcImpedanceSignature,
    result: CmResult<CplineAcCoefficients>,
}

type CplineAcImpedanceCache = Mutex<Option<CplineAcImpedanceResource>>;

#[inline]
fn port_eq(output_port: &str, expected: &str) -> bool {
    output_port.eq_ignore_ascii_case(expected)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputPortKey {
    In,
    Out,
    P1,
    P2,
    P3,
    P4,
    Other,
}

#[inline]
fn output_port_key(output_port: &str) -> OutputPortKey {
    if port_eq(output_port, "in") {
        OutputPortKey::In
    } else if port_eq(output_port, "out") {
        OutputPortKey::Out
    } else if port_eq(output_port, "p1") {
        OutputPortKey::P1
    } else if port_eq(output_port, "p2") {
        OutputPortKey::P2
    } else if port_eq(output_port, "p3") {
        OutputPortKey::P3
    } else if port_eq(output_port, "p4") {
        OutputPortKey::P4
    } else {
        OutputPortKey::Other
    }
}

fn positive_param(ctx: &CmContext, name: &str, default: Value) -> CmResult<Value> {
    let value = ctx.param_or(name, default);
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("expected positive finite value, got {value}"),
        })
    }
}

fn nonnegative_param(ctx: &CmContext, name: &str, default: Value) -> CmResult<Value> {
    let value = ctx.param_or(name, default);
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("expected non-negative finite value, got {value}"),
        })
    }
}

#[inline]
fn finite_complex(value: Complex64) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

fn db_to_log_amplitude(name: &str, db: Value) -> CmResult<Value> {
    let value = db * DB_TO_LOG_AMPLITUDE;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("attenuation conversion must be finite, got {value}"),
        })
    }
}

fn complex_coth(value: Complex64) -> Complex64 {
    if value.re > COMPLEX_HYPERBOLIC_REAL_LIMIT {
        Complex64::new(1.0, 0.0)
    } else if value.re < -COMPLEX_HYPERBOLIC_REAL_LIMIT {
        Complex64::new(-1.0, 0.0)
    } else {
        // A lossless odd quarter wave has zero coth, but tanh has a pole.
        value.cosh() / value.sinh()
    }
}

fn complex_csch(value: Complex64) -> Complex64 {
    if value.re.abs() > COMPLEX_HYPERBOLIC_REAL_LIMIT {
        Complex64::new(0.0, 0.0)
    } else {
        Complex64::new(1.0, 0.0) / value.sinh()
    }
}

fn finite_ac_partials<const N: usize>(items: [(&str, Complex64); N]) -> Vec<(String, Complex64)> {
    items
        .into_iter()
        .filter(|&(_port, partial)| finite_complex(partial))
        .map(|(port, partial)| (port.to_string(), partial))
        .collect()
}

fn finite_two_port_impedances(
    model: &str,
    impedances: TwoPortAcImpedances,
) -> CmResult<TwoPortAcImpedances> {
    if finite_complex(impedances.0) && finite_complex(impedances.1) {
        Ok(impedances)
    } else {
        Err(CmError::EvaluationError(format!(
            "{model} AC impedance is nonfinite"
        )))
    }
}

fn finite_four_port_impedances(
    model: &str,
    impedances: FourPortAcImpedances,
) -> CmResult<FourPortAcImpedances> {
    if finite_complex(impedances.0)
        && finite_complex(impedances.1)
        && finite_complex(impedances.2)
        && finite_complex(impedances.3)
    {
        Ok(impedances)
    } else {
        Err(CmError::EvaluationError(format!(
            "{model} AC impedance is nonfinite"
        )))
    }
}

/// Ask the stepper to land on the next multiple of `delay` after now.
///
/// An edge launched at time zero reaches the far port at every multiple of
/// the line's delay, so the line lands on each of them up to the stop time.
/// The next multiple is worked out from the clock on every evaluation and
/// requested for the next step, so a run of any length holds one request per
/// line rather than a list. ngspice's XSPICE line (`tline/cfunc.mod:111-129`)
/// reads its history at `t - delay` and requests no breakpoint at all.
fn request_next_delay_boundary(ctx: &mut CmContext, delay: Value) {
    if !delay.is_finite() || delay <= 0.0 {
        return;
    }
    let Some(stop) = ctx.transient_stop_time() else {
        return;
    };
    // A multiple the clock has reached to within a millionth of the delay
    // counts as passed, so a step landed early on one asks for the next.
    let passed = ((ctx.time + delay * 1.0e-6) / delay).floor();
    let next = (passed + 1.0) * delay;
    if next.is_finite() && next <= stop {
        ctx.request_breakpoint(next);
    }
}

fn tline_ac_impedance_signature(ctx: &CmContext, frequency: Value) -> TlineAcImpedanceSignature {
    TlineAcImpedanceSignature {
        frequency,
        length: ctx.param_or("l", 1.0),
        impedance: ctx.param_or("z", 50.0),
        attenuation_db: ctx.param_or("a", 0.0),
    }
}

fn cpline_ac_impedance_signature(ctx: &CmContext, frequency: Value) -> CplineAcImpedanceSignature {
    CplineAcImpedanceSignature {
        frequency,
        length: ctx.param_or("l", 1.0),
        ze: ctx.param_or("ze", 50.0),
        zo: ctx.param_or("zo", 50.0),
        ere: ctx.param_or("ere", 1.0),
        ero: ctx.param_or("ero", 1.0),
        ae_db: ctx.param_or("ae", 0.0),
        ao_db: ctx.param_or("ao", 0.0),
        terminal_senses: [("p1", "p1s"), ("p2", "p2s"), ("p3", "p3s"), ("p4", "p4s")]
            .into_iter()
            .all(|(port, sense)| {
                ctx.port_node_pair(port)
                    .is_some_and(|pair| Some(pair) == ctx.port_node_pair(sense))
            }),
    }
}

fn ensure_tline_ac_impedance_cache(ctx: &mut CmContext) {
    if ctx
        .resource::<TlineAcImpedanceCache>(TLINE_AC_IMPEDANCE_RESOURCE)
        .is_none()
    {
        ctx.set_resource(
            TLINE_AC_IMPEDANCE_RESOURCE,
            Arc::new(Mutex::new(None::<TlineAcImpedanceResource>)),
        );
    }
}

fn ensure_cpline_ac_impedance_cache(ctx: &mut CmContext) {
    if ctx
        .resource::<CplineAcImpedanceCache>(CPLINE_AC_IMPEDANCE_RESOURCE)
        .is_none()
    {
        ctx.set_resource(
            CPLINE_AC_IMPEDANCE_RESOURCE,
            Arc::new(Mutex::new(None::<CplineAcImpedanceResource>)),
        );
    }
}

fn tline_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec {
                name: "in".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Input transmission-line terminal".to_string(),
            },
            PortSpec {
                name: "out".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Output transmission-line terminal".to_string(),
            },
            PortSpec {
                name: "V1sens".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Input-side voltage sense".to_string(),
            },
            PortSpec {
                name: "V2sens".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Output-side voltage sense".to_string(),
            },
        ]
    })
}

fn tline_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("l", 1.0).with_description("Length"),
            ParamSpec::real("z", 50.0).with_description("Characteristic impedance"),
            ParamSpec::real("a", 0.0).with_description("Attenuation per length in dB"),
        ]
    })
}

fn tline_length(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "l", 1.0)
}

fn tline_impedance(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "z", 50.0)
}

fn tline_attenuation(ctx: &CmContext) -> CmResult<Value> {
    nonnegative_param(ctx, "a", 0.0)
}

fn tline_ac_impedances_uncached(
    ctx: &CmContext,
    frequency: Value,
) -> CmResult<TwoPortAcImpedances> {
    let length = tline_length(ctx)?;
    let impedance = tline_impedance(ctx)?;
    let alpha = db_to_log_amplitude("a", tline_attenuation(ctx)?)? / 2.0;
    let gamma_l = Complex64::new(
        alpha * length,
        -crate::numerics::delay_phase(frequency, length / C0),
    );
    let z = Complex64::new(impedance, 0.0);
    finite_two_port_impedances(
        "tline",
        (z * complex_coth(gamma_l), z * complex_csch(gamma_l)),
    )
}

fn tline_ac_impedances(ctx: &CmContext, frequency: Value) -> CmResult<TwoPortAcImpedances> {
    let signature = tline_ac_impedance_signature(ctx, frequency);
    let Some(cache) = ctx.resource::<TlineAcImpedanceCache>(TLINE_AC_IMPEDANCE_RESOURCE) else {
        return tline_ac_impedances_uncached(ctx, frequency);
    };
    {
        let guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(resource) = guard.as_ref()
            && resource.signature == signature
        {
            return resource.result.clone();
        }
    }

    let result = tline_ac_impedances_uncached(ctx, frequency);
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(TlineAcImpedanceResource {
        signature,
        result: result.clone(),
    });
    result
}

fn tline_delay(ctx: &CmContext) -> CmResult<Value> {
    Ok(tline_length(ctx)? / C0)
}

fn tline_has_delayed_sample(ctx: &CmContext) -> bool {
    if !ctx.is_transient() {
        return false;
    }
    let Ok(delay) = tline_delay(ctx) else {
        return false;
    };
    ctx.time > delay
        && ctx
            .transient_history_values_at_or_after("tline", ctx.time - delay)
            .is_some()
}

fn tline_instant_outputs(ctx: &CmContext, impedance: Value) -> (Value, Value) {
    let v1 = ctx.input("V1sens");
    let v2 = ctx.input("V2sens");
    let i1 = ctx.input("in");
    let i2 = ctx.input("out");
    let v2_out = v1 + impedance * i1;
    let v1_out = v2 + impedance * i2;
    (v1_out + i1 * impedance, v2_out + i2 * impedance)
}

fn tline_delayed_outputs(
    ctx: &CmContext,
    impedance: Value,
    delay: Value,
) -> Option<(Value, Value)> {
    let i1 = ctx.input("in");
    let i2 = ctx.input("out");
    if let Some(values) = ctx.transient_history_values_at_or_after("tline", ctx.time - delay)
        && values.len() >= 4
    {
        let delayed_v1 = values[0];
        let delayed_v2 = values[1];
        let delayed_i1 = values[2];
        let delayed_i2 = values[3];
        let v2_out = delayed_v1 + impedance * delayed_i1;
        let v1_out = delayed_v2 + impedance * delayed_i2;
        return Some((v1_out + i1 * impedance, v2_out + i2 * impedance));
    }
    None
}

fn cpline_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec {
                name: "p1".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 1 input terminal".to_string(),
            },
            PortSpec {
                name: "p2".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 1 output terminal".to_string(),
            },
            PortSpec {
                name: "p3".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 2 output terminal".to_string(),
            },
            PortSpec {
                name: "p4".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::DifferentialHybrid,
                allowed_types: vec![PortType::DifferentialHybrid],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 2 input terminal".to_string(),
            },
            PortSpec {
                name: "p1s".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 1 input voltage sense".to_string(),
            },
            PortSpec {
                name: "p2s".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 1 output voltage sense".to_string(),
            },
            PortSpec {
                name: "p3s".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 2 output voltage sense".to_string(),
            },
            PortSpec {
                name: "p4s".to_string(),
                direction: PortDirection::In,
                default_type: PortType::DifferentialVoltage,
                allowed_types: vec![PortType::DifferentialVoltage],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Line 2 input voltage sense".to_string(),
            },
        ]
    })
}

fn cpline_parameters() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("l", 1.0).with_description("Length"),
            ParamSpec::real("ze", 50.0).with_description("Even-mode characteristic impedance"),
            ParamSpec::real("zo", 50.0).with_description("Odd-mode characteristic impedance"),
            ParamSpec::real("ae", 0.0).with_description("Even-mode attenuation per length in dB"),
            ParamSpec::real("ao", 0.0).with_description("Odd-mode attenuation per length in dB"),
            ParamSpec::real("ere", 1.0).with_description("Even-mode dielectric constant"),
            ParamSpec::real("ero", 1.0).with_description("Odd-mode dielectric constant"),
        ]
    })
}

fn cpline_length(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "l", 1.0)
}

fn cpline_even_impedance(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "ze", 50.0)
}

fn cpline_odd_impedance(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "zo", 50.0)
}

fn cpline_even_permittivity(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "ere", 1.0)
}

fn cpline_odd_permittivity(ctx: &CmContext) -> CmResult<Value> {
    positive_param(ctx, "ero", 1.0)
}

fn cpline_even_attenuation(ctx: &CmContext) -> CmResult<Value> {
    nonnegative_param(ctx, "ae", 0.0)
}

fn cpline_odd_attenuation(ctx: &CmContext) -> CmResult<Value> {
    nonnegative_param(ctx, "ao", 0.0)
}

fn cpline_reference_impedance(ctx: &CmContext) -> CmResult<Value> {
    Ok((cpline_even_impedance(ctx)? * cpline_odd_impedance(ctx)?).sqrt())
}

fn cpline_ac_impedances_uncached(
    ctx: &CmContext,
    signature: CplineAcImpedanceSignature,
) -> CmResult<CplineAcCoefficients> {
    let frequency = signature.frequency;
    let length = cpline_length(ctx)?;
    let ze = cpline_even_impedance(ctx)?;
    let zo = cpline_odd_impedance(ctx)?;
    let ere = cpline_even_permittivity(ctx)?;
    let ero = cpline_odd_permittivity(ctx)?;
    let ae_log = db_to_log_amplitude("ae", cpline_even_attenuation(ctx)?)?;
    let ao_log = db_to_log_amplitude("ao", cpline_odd_attenuation(ctx)?)?;
    let delay = |er: Value| length / C0 * er.sqrt();
    let (ae, ao) = (ae_log * length / 2.0, ao_log * length / 2.0);
    let ze_c = Complex64::new(ze, 0.0);
    let zo_c = Complex64::new(zo, 0.0);
    if signature.terminal_senses {
        // In each mode V - Z I = exp(-gamma*l) (V_remote + Z I_remote).
        // Recombine the two modes before stamping. This stays finite at DC
        // and at half waves, where a lossless mode has no impedance matrix.
        let he = crate::numerics::delay_phasor(frequency, delay(ere)) * ((-ae).exp() / 2.0);
        let ho = crate::numerics::delay_phasor(frequency, delay(ero)) * ((-ao).exp() / 2.0);
        let currents = (
            ze_c / 2.0 + zo_c / 2.0,
            he * ze + ho * zo,
            he * ze - ho * zo,
            ze_c / 2.0 - zo_c / 2.0,
        );
        return Ok(CplineAcCoefficients {
            currents: finite_four_port_impedances("cpline", currents)?,
            remote_voltages: Some([he + ho, he - ho]),
        });
    }
    // Standalone callers without terminal voltages need the Z matrix.
    let arg_e = Complex64::new(ae, -crate::numerics::delay_phase(frequency, delay(ere)));
    let arg_o = Complex64::new(ao, -crate::numerics::delay_phase(frequency, delay(ero)));
    let coth_e = complex_coth(arg_e);
    let coth_o = complex_coth(arg_o);
    let csch_e = complex_csch(arg_e);
    let csch_o = complex_csch(arg_o);

    let z11 = zo_c * coth_o / 2.0 + ze_c * coth_e / 2.0;
    let z12 = zo_c * csch_o / 2.0 + ze_c * csch_e / 2.0;
    let z13 = ze_c * csch_e / 2.0 - zo_c * csch_o / 2.0;
    let z14 = ze_c * coth_e / 2.0 - zo_c * coth_o / 2.0;
    Ok(CplineAcCoefficients {
        currents: finite_four_port_impedances("cpline", (z11, z12, z13, z14))?,
        remote_voltages: None,
    })
}

fn cpline_ac_impedances(ctx: &CmContext, frequency: Value) -> CmResult<CplineAcCoefficients> {
    let signature = cpline_ac_impedance_signature(ctx, frequency);
    let Some(cache) = ctx.resource::<CplineAcImpedanceCache>(CPLINE_AC_IMPEDANCE_RESOURCE) else {
        return cpline_ac_impedances_uncached(ctx, signature);
    };
    {
        let guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(resource) = guard.as_ref()
            && resource.signature == signature
        {
            return resource.result.clone();
        }
    }

    let result = cpline_ac_impedances_uncached(ctx, signature);
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(CplineAcImpedanceResource {
        signature,
        result: result.clone(),
    });
    result
}

fn cpline_delay(ctx: &CmContext) -> CmResult<Value> {
    Ok(cpline_length(ctx)? / C0)
}

fn cpline_has_delayed_sample(ctx: &CmContext) -> bool {
    if !ctx.is_transient() {
        return false;
    }
    let Ok(delay) = cpline_delay(ctx) else {
        return false;
    };
    ctx.time > delay
        && ctx
            .transient_history_values_at_or_after("cpline", ctx.time - delay)
            .is_some()
}

fn cpline_instant_outputs(ctx: &CmContext, impedance: Value) -> [Value; 4] {
    let v1 = ctx.input("p1s");
    let v2 = ctx.input("p2s");
    let v3 = ctx.input("p3s");
    let v4 = ctx.input("p4s");
    let i1 = ctx.input("p1");
    let i2 = ctx.input("p2");
    let i3 = ctx.input("p3");
    let i4 = ctx.input("p4");

    let v2_out = v1 + impedance * i1;
    let v1_out = v2 + impedance * i2;
    let v3_out = v4 + impedance * i4;
    let v4_out = v3 + impedance * i3;

    [
        v1_out + i1 * impedance,
        v2_out + i2 * impedance,
        v3_out + i3 * impedance,
        v4_out + i4 * impedance,
    ]
}

fn cpline_delayed_outputs(ctx: &CmContext, delay: Value) -> Option<[Value; 4]> {
    let values = ctx.transient_history_values_at_or_after("cpline", ctx.time - delay)?;
    if values.len() < 8 {
        return None;
    }

    let ze = cpline_even_impedance(ctx).ok()?;
    let zo = cpline_odd_impedance(ctx).ok()?;
    let i1 = ctx.input("p1");
    let i2 = ctx.input("p2");
    let i3 = ctx.input("p3");
    let i4 = ctx.input("p4");

    let delayed_v1 = values[0];
    let delayed_v2 = values[1];
    let delayed_v3 = values[2];
    let delayed_v4 = values[3];
    let delayed_i1 = values[4];
    let delayed_i2 = values[5];
    let delayed_i3 = values[6];
    let delayed_i4 = values[7];

    let j1e = 0.5 * (i4 + i1);
    let j1o = 0.5 * (i1 - i4);
    let j2e = 0.5 * (i2 + i3);
    let j2o = 0.5 * (i2 - i3);

    let j1et = 0.5 * (delayed_i4 + delayed_i1);
    let j1ot = 0.5 * (delayed_i1 - delayed_i4);
    let j2et = 0.5 * (delayed_i2 + delayed_i3);
    let j2ot = 0.5 * (delayed_i2 - delayed_i3);

    let v1et = 0.5 * (delayed_v4 + delayed_v1);
    let v1ot = 0.5 * (delayed_v1 - delayed_v4);
    let v2et = 0.5 * (delayed_v2 + delayed_v3);
    let v2ot = 0.5 * (delayed_v2 - delayed_v3);

    let v1e = ze * j1e + v2et + ze * j2et;
    let v1o = zo * j1o + v2ot + zo * j2ot;
    let v2e = ze * j2e + v1et + ze * j1et;
    let v2o = zo * j2o + v1ot + zo * j1ot;

    Some([v1o + v1e, v2o + v2e, v2e - v2o, v1e - v1o])
}

impl CodeModel for GenericTransmissionLine {
    fn name(&self) -> &str {
        "tline"
    }

    fn description(&self) -> &str {
        "ngspice's generic transmission line"
    }

    fn ports(&self) -> &[PortSpec] {
        tline_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        tline_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        tline_length(ctx)?;
        tline_impedance(ctx)?;
        tline_attenuation(ctx)?;
        ensure_tline_ac_impedance_cache(ctx);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let impedance = tline_impedance(ctx)?;
        let (in_output, out_output) = if ctx.is_transient() {
            let delay = tline_delay(ctx)?;
            request_next_delay_boundary(ctx, delay);
            ctx.record_transient_history(
                "tline",
                ctx.time,
                vec![
                    ctx.input("V1sens"),
                    ctx.input("V2sens"),
                    ctx.input("in"),
                    ctx.input("out"),
                ],
                1.2 * delay,
            );
            if ctx.time > delay {
                tline_delayed_outputs(ctx, impedance, delay).unwrap_or((0.0, 0.0))
            } else {
                tline_instant_outputs(ctx, impedance)
            }
        } else {
            tline_instant_outputs(ctx, impedance)
        };

        ctx.set_output("in", in_output);
        ctx.set_output("out", out_output);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        let Ok(impedance) = tline_impedance(ctx) else {
            return Vec::new();
        };
        let delayed = tline_has_delayed_sample(ctx);
        let missing_delayed_sample = ctx.is_transient()
            && matches!(tline_delay(ctx), Ok(delay) if ctx.time > delay)
            && !delayed;
        if missing_delayed_sample {
            return Vec::new();
        }
        match output_port_key(output_port) {
            OutputPortKey::In if delayed => vec![("in".to_string(), impedance)],
            OutputPortKey::Out if delayed => vec![("out".to_string(), impedance)],
            OutputPortKey::In => vec![
                ("V2sens".to_string(), 1.0),
                ("out".to_string(), impedance),
                ("in".to_string(), impedance),
            ],
            OutputPortKey::Out => vec![
                ("V1sens".to_string(), 1.0),
                ("in".to_string(), impedance),
                ("out".to_string(), impedance),
            ],
            _ => Vec::new(),
        }
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        let Ok((z11, z21)) = tline_ac_impedances(ctx, frequency) else {
            return Vec::new();
        };
        match output_port_key(output_port) {
            OutputPortKey::In => finite_ac_partials([("in", z11), ("out", z21)]),
            OutputPortKey::Out => finite_ac_partials([("out", z11), ("in", z21)]),
            _ => Vec::new(),
        }
    }
}

impl CodeModel for CoupledTransmissionLine {
    fn name(&self) -> &str {
        "cpline"
    }

    fn description(&self) -> &str {
        "ngspice's coupled transmission line"
    }

    fn ports(&self) -> &[PortSpec] {
        cpline_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        cpline_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        cpline_length(ctx)?;
        cpline_even_impedance(ctx)?;
        cpline_odd_impedance(ctx)?;
        cpline_even_permittivity(ctx)?;
        cpline_odd_permittivity(ctx)?;
        cpline_even_attenuation(ctx)?;
        cpline_odd_attenuation(ctx)?;
        ensure_cpline_ac_impedance_cache(ctx);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let outputs = if ctx.is_transient() {
            let delay = cpline_delay(ctx)?;
            request_next_delay_boundary(ctx, delay);
            ctx.record_transient_history(
                "cpline",
                ctx.time,
                vec![
                    ctx.input("p1s"),
                    ctx.input("p2s"),
                    ctx.input("p3s"),
                    ctx.input("p4s"),
                    ctx.input("p1"),
                    ctx.input("p2"),
                    ctx.input("p3"),
                    ctx.input("p4"),
                ],
                1.2 * delay,
            );
            if ctx.time > delay {
                cpline_delayed_outputs(ctx, delay).unwrap_or([0.0; 4])
            } else {
                [0.0; 4]
            }
        } else {
            cpline_instant_outputs(ctx, cpline_reference_impedance(ctx)?)
        };

        ctx.set_output("p1", outputs[0]);
        ctx.set_output("p2", outputs[1]);
        ctx.set_output("p3", outputs[2]);
        ctx.set_output("p4", outputs[3]);
        Ok(())
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        let Ok(z) = cpline_reference_impedance(ctx) else {
            return Vec::new();
        };
        let delayed = cpline_has_delayed_sample(ctx);
        if delayed {
            let Ok(ze) = cpline_even_impedance(ctx) else {
                return Vec::new();
            };
            let Ok(zo) = cpline_odd_impedance(ctx) else {
                return Vec::new();
            };
            let zsum = 0.5 * (ze + zo);
            let zdiff = 0.5 * (ze - zo);
            return match output_port_key(output_port) {
                OutputPortKey::P1 => vec![("p1".to_string(), zsum), ("p4".to_string(), zdiff)],
                OutputPortKey::P2 => vec![("p2".to_string(), zsum), ("p3".to_string(), zdiff)],
                OutputPortKey::P3 => vec![("p2".to_string(), zdiff), ("p3".to_string(), zsum)],
                OutputPortKey::P4 => vec![("p1".to_string(), zdiff), ("p4".to_string(), zsum)],
                _ => Vec::new(),
            };
        }

        if ctx.is_transient() && !delayed {
            return Vec::new();
        }

        match output_port_key(output_port) {
            OutputPortKey::P1 => vec![
                ("p2s".to_string(), 1.0),
                ("p2".to_string(), z),
                ("p1".to_string(), z),
            ],
            OutputPortKey::P2 => vec![
                ("p1s".to_string(), 1.0),
                ("p1".to_string(), z),
                ("p2".to_string(), z),
            ],
            OutputPortKey::P3 => vec![
                ("p4s".to_string(), 1.0),
                ("p4".to_string(), z),
                ("p3".to_string(), z),
            ],
            OutputPortKey::P4 => vec![
                ("p3s".to_string(), 1.0),
                ("p3".to_string(), z),
                ("p4".to_string(), z),
            ],
            _ => Vec::new(),
        }
    }

    fn output_input_ac_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        frequency: Value,
    ) -> Vec<(String, Complex64)> {
        let Ok(coefficients) = cpline_ac_impedances(ctx, frequency) else {
            return Vec::new();
        };
        let (z11, z12, z13, z14) = coefficients.currents;
        let (currents, remote) = match output_port_key(output_port) {
            OutputPortKey::P1 => ([z11, z12, z13, z14], ["p2s", "p3s"]),
            OutputPortKey::P2 => ([z12, z11, z14, z13], ["p1s", "p4s"]),
            OutputPortKey::P3 => ([z13, z14, z11, z12], ["p4s", "p1s"]),
            OutputPortKey::P4 => ([z14, z13, z12, z11], ["p3s", "p2s"]),
            _ => return Vec::new(),
        };
        let mut partials = Vec::with_capacity(if coefficients.remote_voltages.is_some() {
            6
        } else {
            4
        });
        for (port, z) in ["p1", "p2", "p3", "p4"].into_iter().zip(currents) {
            partials.push((port.to_string(), z));
        }
        if let Some(voltages) = coefficients.remote_voltages {
            for (port, gain) in remote.into_iter().zip(voltages) {
                partials.push((port.to_string(), gain));
            }
        }
        partials
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 ns line on a 10 us run has 10,000 delay multiples, past the 4096
    /// the line once listed up front (it then listed only the first).
    fn long_run_tline(time: Value) -> CmContext {
        let mut ctx = CmContext::new();
        ctx.analysis = crate::xspice::AnalysisType::Transient;
        ctx.set_transient_run_context(Some(1.0e-9), Some(10.0e-6));
        ctx.set_param("l", 1.0e-9 * 299_792_458.0);
        ctx.set_param("z", 50.0);
        ctx.set_param("a", 0.0);
        ctx.time = time;
        for port in ["V1sens", "V2sens", "in", "out"] {
            ctx.set_input_analog(port, 0.0);
        }
        ctx
    }

    #[test]
    fn a_line_asks_for_its_next_delay_multiple_however_long_the_run() {
        let delay = tline_delay(&long_run_tline(0.0)).expect("delay");
        for (time, expected) in [
            (0.0, delay),
            (8_000.3 * delay, 8_001.0 * delay),
            // A step landed a hair early on a multiple asks for the next one.
            (9_000.0 * delay - 1.0e-21, 9_001.0 * delay),
            (9_999.5 * delay, 10_000.0 * delay),
        ] {
            let mut ctx = long_run_tline(time);
            GenericTransmissionLine
                .evaluate(&mut ctx)
                .expect("the line evaluates");
            assert_eq!(
                ctx.take_requested_breakpoints(),
                vec![expected],
                "at {time:e}"
            );
        }
        let mut ctx = long_run_tline(10_000.2 * delay);
        GenericTransmissionLine
            .evaluate(&mut ctx)
            .expect("the line evaluates");
        assert!(
            ctx.take_requested_breakpoints().is_empty(),
            "no multiple past the stop time is requested"
        );
    }

    #[test]
    fn transmission_lines_reject_nonpositive_physical_params() {
        let mut tline = CmContext::new();
        tline.set_param("z", 0.0);
        assert_invalid_param(GenericTransmissionLine.init(&mut tline), "z");

        let mut cpline = CmContext::new();
        cpline.set_param("ze", -50.0);
        assert_invalid_param(CoupledTransmissionLine.init(&mut cpline), "ze");

        let mut cpline_er = CmContext::new();
        cpline_er.set_param("ero", 0.0);
        assert_invalid_param(CoupledTransmissionLine.init(&mut cpline_er), "ero");
    }

    #[test]
    fn transmission_lines_reject_negative_attenuation() {
        let mut tline = CmContext::new();
        tline.set_param("a", -1.0);
        assert_invalid_param(GenericTransmissionLine.init(&mut tline), "a");

        let mut cpline_even = CmContext::new();
        cpline_even.set_param("ae", -1.0);
        assert_invalid_param(CoupledTransmissionLine.init(&mut cpline_even), "ae");

        let mut cpline_odd = CmContext::new();
        cpline_odd.set_param("ao", -1.0);
        assert_invalid_param(CoupledTransmissionLine.init(&mut cpline_odd), "ao");
    }

    #[test]
    fn transmission_lines_suppress_nonfinite_ac_partials() {
        let tline = CmContext::new();
        assert!(
            GenericTransmissionLine
                .output_input_ac_partials(&tline, "in", 0.0)
                .is_empty(),
            "lossless tline is singular at zero-frequency AC"
        );

        let cpline = CmContext::new();
        assert!(
            CoupledTransmissionLine
                .output_input_ac_partials(&cpline, "p1", 0.0)
                .is_empty(),
            "lossless cpline is singular at zero-frequency AC"
        );
    }

    #[test]
    fn transmission_line_ac_impedance_helpers_reject_singular_tuples() {
        let tline = CmContext::new();
        assert_evaluation_error(tline_ac_impedances_uncached(&tline, 0.0));

        let cpline = CmContext::new();
        assert_evaluation_error(cpline_ac_impedances(&cpline, 0.0));
    }

    #[test]
    fn tline_attenuation_conversion_stays_finite_for_large_db() {
        let frequency = 1.0e9;

        let mut tline = CmContext::new();
        tline.set_param("a", 1.0e6);
        let (z11, z21) =
            tline_ac_impedances_uncached(&tline, frequency).expect("large finite tline loss");
        assert_complex_finite(z11);
        assert_complex_finite(z21);

        let mut cpline = CmContext::new();
        cpline.set_param("ae", 1.0e6);
        cpline.set_param("ao", 1.0e6);
        let (z11, z12, z13, z14) = cpline_ac_impedances(&cpline, frequency)
            .expect("large finite cpline loss")
            .currents;
        for partial in [z11, z12, z13, z14] {
            assert_complex_finite(partial);
        }
    }

    #[test]
    fn two_port_ac_impedance_caches_reuse_matching_entries_and_invalidate() {
        let frequency = 1.0e9;

        let mut tline = CmContext::new();
        tline.set_param("l", 0.25);
        tline.set_param("z", 75.0);
        tline.set_param("a", 2.0);
        ensure_tline_ac_impedance_cache(&mut tline);
        let tline_sentinel = (Complex64::new(101.0, 1.0), Complex64::new(102.0, 2.0));
        let cache = tline
            .resource::<TlineAcImpedanceCache>(TLINE_AC_IMPEDANCE_RESOURCE)
            .expect("tline ac cache exists");
        *cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(TlineAcImpedanceResource {
            signature: tline_ac_impedance_signature(&tline, frequency),
            result: Ok(tline_sentinel),
        });
        assert_eq!(
            tline_ac_impedances(&tline, frequency).expect("matching tline cache"),
            tline_sentinel
        );
        tline.set_param("z", 80.0);
        assert_ne!(
            tline_ac_impedances(&tline, frequency).expect("changed tline impedance recomputes"),
            tline_sentinel
        );
    }

    #[test]
    fn four_port_ac_impedance_caches_reuse_matching_entries_and_invalidate() {
        let frequency = 1.0e9;

        let mut cpline = CmContext::new();
        cpline.set_param("l", 0.2);
        cpline.set_param("ze", 80.0);
        cpline.set_param("zo", 40.0);
        cpline.set_param("ere", 2.25);
        cpline.set_param("ero", 1.44);
        cpline.set_param("ae", 1.5);
        cpline.set_param("ao", 3.0);
        ensure_cpline_ac_impedance_cache(&mut cpline);
        let cpline_sentinel = CplineAcCoefficients {
            currents: (
                Complex64::new(301.0, 1.0),
                Complex64::new(302.0, 2.0),
                Complex64::new(303.0, 3.0),
                Complex64::new(304.0, 4.0),
            ),
            remote_voltages: None,
        };
        let cache = cpline
            .resource::<CplineAcImpedanceCache>(CPLINE_AC_IMPEDANCE_RESOURCE)
            .expect("cpline ac cache exists");
        *cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(CplineAcImpedanceResource {
            signature: cpline_ac_impedance_signature(&cpline, frequency),
            result: Ok(cpline_sentinel),
        });
        assert_eq!(
            cpline_ac_impedances(&cpline, frequency).expect("matching cpline cache"),
            cpline_sentinel
        );
        cpline.set_param("ze", 90.0);
        assert_ne!(
            cpline_ac_impedances(&cpline, frequency).expect("changed cpline ze recomputes"),
            cpline_sentinel
        );
    }

    fn assert_invalid_param<T: std::fmt::Debug>(result: CmResult<T>, expected: &str) {
        match result {
            Err(CmError::InvalidParameter { name, .. }) => assert_eq!(name, expected),
            other => panic!("expected InvalidParameter for {expected}, got {other:?}"),
        }
    }

    fn assert_evaluation_error<T: std::fmt::Debug>(result: CmResult<T>) {
        match result {
            Err(CmError::EvaluationError(_)) => {}
            other => panic!("expected EvaluationError, got {other:?}"),
        }
    }

    fn assert_complex_finite(value: Complex64) {
        assert!(
            finite_complex(value),
            "expected finite complex value, got {value:?}"
        );
    }
}
