use super::*;
use crate::Value;
use crate::xspice::{CmError, EvaluationPhase, PortDirection, XspiceCheckpointSupport};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug, Default)]
pub struct DigitalOscillator;

#[derive(Debug, Default)]
pub struct DigitalPwmOscillator;

#[derive(Debug, Default)]
pub struct NumericallyControlledOscillator;

const MIN_FREQUENCY: Value = 1.0e-16;
const CONTROL_TABLE_RESOURCE: &str = "xspice.digital_oscillator.control_table";
const FACTOR1: Value = 0.75;
const FACTOR2: Value = 0.8;
const NCO_BASE_FREQUENCY: Value = 8.17578;
const NCO_SEMITONE_RATIO: Value = 1.059_463_094;
const CONTROL_TABLE_UNSET_UPPER_INDEX: usize = usize::MAX;
const CONTROL_TABLE_CURSOR_LINEAR_STEPS: usize = 8;

const OSC_LAST_TIME: usize = 0;
const OSC_LAST_STATE: usize = 0;
const OSC_INITIALIZED: usize = 1;
const NCO_NEXT_TIME: usize = 0;
const NCO_OUTPUT_STATE: usize = 0;

#[derive(Debug, Clone, Copy)]
struct ControlTablePoint {
    control: Value,
    value: Value,
}

#[derive(Debug)]
struct ControlTableData {
    points: Vec<ControlTablePoint>,
    last_upper_index: AtomicUsize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlTableSignature {
    model: &'static str,
    control_name: &'static str,
    value_name: &'static str,
    controls_revision: Option<u64>,
    values_revision: Option<u64>,
}

#[derive(Debug, Clone)]
struct ControlTableResource {
    signature: ControlTableSignature,
    result: CmResult<Option<Arc<ControlTableData>>>,
}

impl DigitalOscillator {
    /// d_osc and d_pwm rebuild this table in init from parameters bound by
    /// the checkpoint identity. Its cursor is just a lookup hint. Check the
    /// private resource type too, since arbitrary models can choose this key.
    pub(in crate::xspice) fn has_parameter_table(ctx: &CmContext) -> bool {
        ctx.resource::<ControlTableResource>(CONTROL_TABLE_RESOURCE)
            .is_some_and(|cache| cache.result.is_ok())
    }
}

fn digital_oscillator_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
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
                ],
                is_vector: false,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "Control input".to_string(),
            },
            PortSpec::output("out", PortType::Digital).with_description("Digital output"),
        ]
    })
}

fn nco_ports() -> &'static [PortSpec] {
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec::vector_input("in", PortType::Digital)
                .with_vector_len_range(7, 7)
                .with_description("7-bit MIDI program input"),
            PortSpec::output("out", PortType::Digital).with_description("Oscillator output"),
        ]
    })
}

fn d_osc_params() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real_vector("cntl_array", vec![0.0, 1.0])
                .with_vector_min_len(2)
                .with_description("Control-input lookup points"),
            ParamSpec::real_vector("freq_array", vec![1.0e6, 2.0e6])
                .with_vector_min_len(2)
                .with_description("Frequency lookup points"),
            ParamSpec::real("duty_cycle", 0.5)
                .with_description("Fraction of each cycle spent high, clamped to official limits"),
            ParamSpec::real("init_phase", 0.0)
                .with_description("Initial output phase in degrees, clamped to official limits"),
            ParamSpec::real("rise_delay", 1.0e-9)
                .with_description("Unused compatibility delay, accepted outside official limits"),
            ParamSpec::real("fall_delay", 1.0e-9)
                .with_description("Unused compatibility delay, accepted outside official limits"),
        ]
    })
}

fn d_pwm_params() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real_vector("cntl_array", vec![-1.0, 1.0])
                .with_vector_min_len(2)
                .with_description("Control-input lookup points"),
            ParamSpec::real_vector("dc_array", vec![0.0, 1.0])
                .with_vector_min_len(2)
                .with_description("Duty-cycle lookup points"),
            ParamSpec::real("frequency", 1.0e6)
                .with_description("Oscillator frequency, clamped to official lower limit"),
            ParamSpec::real("init_phase", 0.0)
                .with_description("Initial output phase in degrees, clamped to official limits"),
            ParamSpec::real("rise_delay", 1.0e-9)
                .with_description("Unused compatibility delay, accepted outside official limits"),
            ParamSpec::real("fall_delay", 1.0e-9)
                .with_description("Unused compatibility delay, accepted outside official limits"),
        ]
    })
}

fn nco_params() -> &'static [ParamSpec] {
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::real("delay", 1.0e-9)
                .with_min(1.0e-15)
                .with_description("Output event delay"),
            ParamSpec::real("mult_factor", 1.0)
                .with_min(1.0e-9)
                .with_description("Frequency multiplier"),
        ]
    })
}

fn oscillator_error(model: &str, message: impl Into<String>) -> CmError {
    CmError::EvaluationError(format!("{model}: {}", message.into()))
}

fn finite_control_input(ctx: &CmContext, model: &str) -> CmResult<Value> {
    let control = ctx.input("cntl_in");
    if !control.is_finite() {
        return Err(oscillator_error(
            model,
            format!("cntl_in must be finite, got {control}"),
        ));
    }
    Ok(control)
}

fn sanitize_d_osc_frequency(frequency: Value) -> Value {
    if frequency <= 0.0 {
        MIN_FREQUENCY
    } else {
        frequency
    }
}

fn sanitize_d_pwm_duty_cycle(duty: Value) -> Value {
    duty.clamp(0.01, 0.99)
}

fn control_table_signature(
    ctx: &CmContext,
    model: &'static str,
    control_name: &'static str,
    value_name: &'static str,
) -> ControlTableSignature {
    ControlTableSignature {
        model,
        control_name,
        value_name,
        controls_revision: ctx.real_vector_param_revision(control_name),
        values_revision: ctx.real_vector_param_revision(value_name),
    }
}

fn control_table_signature_matches(
    ctx: &CmContext,
    signature: &ControlTableSignature,
    model: &'static str,
    control_name: &'static str,
    value_name: &'static str,
) -> bool {
    if signature.model != model
        || signature.control_name != control_name
        || signature.value_name != value_name
    {
        return false;
    }

    control_table_signature(ctx, model, control_name, value_name) == *signature
}

#[cfg(test)]
fn validate_table(
    ctx: &mut CmContext,
    model: &'static str,
    control_name: &'static str,
    value_name: &'static str,
    sanitize_value: fn(Value) -> Value,
) -> CmResult<Arc<ControlTableData>> {
    validate_table_optional(ctx, model, control_name, value_name, sanitize_value)?.ok_or_else(
        || {
            oscillator_error(
                model,
                format!("badly-formed control table {control_name}/{value_name}"),
            )
        },
    )
}

fn validate_table_optional(
    ctx: &mut CmContext,
    model: &'static str,
    control_name: &'static str,
    value_name: &'static str,
    sanitize_value: fn(Value) -> Value,
) -> CmResult<Option<Arc<ControlTableData>>> {
    if let Some(resource) = ctx.resource::<ControlTableResource>(CONTROL_TABLE_RESOURCE)
        && control_table_signature_matches(
            ctx,
            &resource.signature,
            model,
            control_name,
            value_name,
        )
    {
        return resource.result.clone();
    }

    let signature = control_table_signature(ctx, model, control_name, value_name);
    let result =
        validate_table_optional_uncached(ctx, model, control_name, value_name, sanitize_value)
            .map(|table| table.map(Arc::new));
    ctx.set_resource(
        CONTROL_TABLE_RESOURCE,
        Arc::new(ControlTableResource {
            signature,
            result: result.clone(),
        }),
    );
    result
}

fn validate_table_optional_uncached(
    ctx: &CmContext,
    model: &str,
    control_name: &str,
    value_name: &str,
    sanitize_value: fn(Value) -> Value,
) -> CmResult<Option<ControlTableData>> {
    let controls = ctx
        .real_vector_param(control_name)
        .ok_or_else(|| CmError::MissingParameter(control_name.to_string()))?;
    let values = ctx
        .real_vector_param(value_name)
        .ok_or_else(|| CmError::MissingParameter(value_name.to_string()))?;

    if controls.len() < 2 || values.len() < 2 {
        return Err(oscillator_error(
            model,
            format!(
                "{control_name}/{value_name} require at least 2 points, got {}/{}",
                controls.len(),
                values.len()
            ),
        ));
    }
    if controls.len() != values.len() {
        return Err(oscillator_error(
            model,
            format!(
                "{control_name}/{value_name} require matching point counts, got {}/{}",
                controls.len(),
                values.len()
            ),
        ));
    }

    for (index, (&control, &value)) in controls.iter().zip(values).enumerate() {
        if !control.is_finite() {
            return Err(oscillator_error(
                model,
                format!("{control_name}[{index}] must be finite, got {control}"),
            ));
        }
        if !value.is_finite() {
            return Err(oscillator_error(
                model,
                format!("{value_name}[{index}] must be finite, got {value}"),
            ));
        }
        if index > 0 && control <= controls[index - 1] {
            return Err(oscillator_error(
                model,
                format!(
                    "{control_name} must increase monotonically; index {index} has {control} after {}",
                    controls[index - 1]
                ),
            ));
        }
    }

    Ok(Some(ControlTableData {
        points: controls
            .iter()
            .zip(values)
            .map(|(&control, &value)| ControlTablePoint {
                control,
                value: sanitize_value(value),
            })
            .collect(),
        last_upper_index: AtomicUsize::new(CONTROL_TABLE_UNSET_UPPER_INDEX),
    }))
}

fn control_table_upper_index_binary(points: &[ControlTablePoint], control: Value) -> usize {
    let right_index = points.partition_point(|point| point.control <= control);
    if right_index == 0 {
        1
    } else if right_index >= points.len() {
        points.len() - 1
    } else {
        right_index
    }
}

fn control_table_interval_contains(
    points: &[ControlTablePoint],
    upper_index: usize,
    control: Value,
) -> bool {
    debug_assert!(upper_index > 0);
    debug_assert!(upper_index < points.len());
    if upper_index == 1 && control < points[0].control {
        return true;
    }
    if upper_index == points.len() - 1 && control >= points[upper_index].control {
        return true;
    }
    points[upper_index - 1].control <= control && control < points[upper_index].control
}

fn control_table_upper_index_with_cursor(table: &ControlTableData, control: Value) -> usize {
    let points = table.points.as_slice();
    let point_count = points.len();
    let mut upper_index = table.last_upper_index.load(Ordering::Relaxed);

    if upper_index == CONTROL_TABLE_UNSET_UPPER_INDEX
        || upper_index == 0
        || upper_index >= point_count
    {
        upper_index = control_table_upper_index_binary(points, control);
        table.last_upper_index.store(upper_index, Ordering::Relaxed);
        return upper_index;
    }

    if control_table_interval_contains(points, upper_index, control) {
        return upper_index;
    }

    let mut steps = 0;
    if control >= points[upper_index].control {
        while upper_index + 1 < point_count
            && control >= points[upper_index].control
            && steps < CONTROL_TABLE_CURSOR_LINEAR_STEPS
        {
            upper_index += 1;
            steps += 1;
        }
    } else {
        while upper_index > 1
            && control < points[upper_index - 1].control
            && steps < CONTROL_TABLE_CURSOR_LINEAR_STEPS
        {
            upper_index -= 1;
            steps += 1;
        }
    }

    if !control_table_interval_contains(points, upper_index, control) {
        upper_index = control_table_upper_index_binary(points, control);
    }
    table.last_upper_index.store(upper_index, Ordering::Relaxed);
    upper_index
}

fn interpolate_table(table: &ControlTableData, control: Value) -> Value {
    let points = table.points.as_slice();
    let right = control_table_upper_index_with_cursor(table, control);
    let left = right - 1;
    let left_control = points[left].control;
    let right_control = points[right].control;
    let left_value = points[left].value;
    let right_value = points[right].value;
    // Keep the oscillator's slope-first arithmetic on ordinary intervals.
    // A valid control spacing can be smaller than machine epsilon, or so
    // small that the slope itself is not representable. Outside the table
    // the extrapolation can cancel almost the entire endpoint value.
    let slope = (right_value - left_value) / (right_control - left_control);
    if slope.is_normal() && (left_control..=right_control).contains(&control) {
        let value = if (control - left_control).abs() <= (control - right_control).abs() {
            left_value + (control - left_control) * slope
        } else {
            right_value + (control - right_control) * slope
        };
        if value.is_finite() {
            return value;
        }
    }
    super::super::interpolate_segment(
        (left_control, left_value),
        (right_control, right_value),
        control,
    )
}

fn d_osc_period_from_table(table: &ControlTableData, control: Value) -> Value {
    1.0 / interpolate_table(table, control)
}

#[cfg(test)]
fn d_osc_period(ctx: &mut CmContext) -> CmResult<Value> {
    let table = validate_table(
        ctx,
        "d_osc",
        "cntl_array",
        "freq_array",
        sanitize_d_osc_frequency,
    )?;
    Ok(d_osc_period_from_table(
        &table,
        finite_control_input(ctx, "d_osc")?,
    ))
}

fn d_pwm_duty_cycle_from_table(table: &ControlTableData, control: Value) -> Value {
    sanitize_d_pwm_duty_cycle(interpolate_table(table, control))
}

#[cfg(test)]
fn d_pwm_duty_cycle(ctx: &mut CmContext) -> CmResult<Value> {
    let table = validate_table(
        ctx,
        "d_pwm",
        "cntl_array",
        "dc_array",
        sanitize_d_pwm_duty_cycle,
    )?;
    Ok(d_pwm_duty_cycle_from_table(
        &table,
        finite_control_input(ctx, "d_pwm")?,
    ))
}

fn d_osc_duty_cycle(ctx: &CmContext) -> CmResult<Value> {
    let duty = ctx.param("duty_cycle");
    if !duty.is_finite() {
        return Err(oscillator_error(
            "d_osc",
            format!("duty_cycle must be finite, got {duty}"),
        ));
    }
    Ok(duty.clamp(1.0e-6, 0.999_999))
}

fn d_pwm_frequency(ctx: &CmContext) -> CmResult<Value> {
    let frequency = ctx.param("frequency");
    if !frequency.is_finite() {
        return Err(oscillator_error(
            "d_pwm",
            format!("frequency must be finite, got {frequency}"),
        ));
    }
    Ok(frequency.max(1.0e-6))
}

fn scalar_finite_param(ctx: &CmContext, model: &str, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(oscillator_error(
            model,
            format!("{name} must be finite, got {value}"),
        ));
    }
    Ok(value)
}

fn initial_phase_fraction(ctx: &CmContext, model: &str) -> CmResult<Value> {
    let phase = ctx.param("init_phase");
    if !phase.is_finite() {
        return Err(oscillator_error(
            model,
            format!("init_phase must be finite, got {phase}"),
        ));
    }
    Ok(phase.clamp(-180.0, 360.0) / 360.0)
}

fn oscillator_set_state(ctx: &mut CmContext, index: usize, value: Value) {
    if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_state(index, value);
    }
}

fn oscillator_set_int_state(ctx: &mut CmContext, index: usize, value: i64) {
    if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_int_state(index, value);
    }
}

fn initialize_timing_state(
    ctx: &mut CmContext,
    model: &str,
    period: Value,
    duty_cycle: Value,
) -> CmResult<(Value, i64)> {
    let mut phase = initial_phase_fraction(ctx, model)?;
    if phase < 0.0 {
        phase += 1.0;
    }

    let last_time = period * (1.0 - duty_cycle - phase);
    let (last_time, last_state) = if last_time < 0.0 {
        (last_time, 1)
    } else {
        (-period * phase, 0)
    };
    oscillator_set_state(ctx, OSC_LAST_TIME, last_time);
    oscillator_set_int_state(ctx, OSC_LAST_STATE, last_state);
    oscillator_set_int_state(ctx, OSC_INITIALIZED, 1);
    Ok((last_time, last_state))
}

fn state_to_value(state: i64) -> DigitalValue {
    if state == 0 {
        DigitalValue::zero()
    } else {
        DigitalValue::one()
    }
}

fn request_future_breakpoint(ctx: &mut CmContext, time: Value) {
    if ctx.evaluation_phase() == EvaluationPhase::RollbackableProbe {
        return;
    }
    if time.is_finite() && ctx.is_ahead(time) {
        ctx.request_breakpoint(time);
    }
}

/// Ask to be evaluated at `time` without restarting the analog solution
/// there: the oscillator's own instants, its wake-up ahead of a transition
/// and the transition it has scheduled, are no step of any analog value it
/// produces. Ngspice's `d_osc` and `d_pwm` ask for these with
/// `cm_event_queue` and `cm_analog_set_temp_bkpt`
/// (icm/digital/d_osc/cfunc.mod:175-222, d_pwm/cfunc.mod:186-233), neither
/// of which restarts.
fn request_future_landing(ctx: &mut CmContext, time: Value) {
    if ctx.evaluation_phase() == EvaluationPhase::RollbackableProbe {
        return;
    }
    if time.is_finite() && ctx.is_ahead(time) {
        ctx.request_temporary_breakpoint(time);
    }
}

fn nco_param_min(ctx: &CmContext, name: &str, default: Value, min: Value) -> CmResult<Value> {
    let value = ctx.param_or(name, default);
    if !value.is_finite() || value < min {
        return Err(oscillator_error(
            "nco",
            format!("{name} must be finite and >= {min:e}, got {value}"),
        ));
    }
    Ok(value)
}

fn nco_note_index(ctx: &CmContext) -> usize {
    let inputs = ctx.input_digital_vector_values("in").unwrap_or(&[]);
    let mut index = 0usize;
    let mut scale_factor = 64usize;
    for bit in 0..7 {
        if inputs
            .get(bit)
            .is_some_and(|value| value.state == DigitalState::One)
        {
            index += scale_factor;
        }
        scale_factor /= 2;
    }
    index
}

fn nco_half_period(ctx: &CmContext) -> CmResult<Value> {
    let mult_factor = nco_param_min(ctx, "mult_factor", 1.0, 1.0e-9)?;
    let index = nco_note_index(ctx);
    let frequency = NCO_BASE_FREQUENCY * mult_factor * NCO_SEMITONE_RATIO.powi(index as i32);
    if !frequency.is_finite() || frequency <= 0.0 {
        return Err(oscillator_error(
            "nco",
            format!("computed frequency must be positive and finite, got {frequency:e}"),
        ));
    }
    Ok(1.0 / frequency)
}

fn nco_set_state(ctx: &mut CmContext, next_time: Value, output_state: i64) {
    if ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe {
        ctx.set_state(NCO_NEXT_TIME, next_time);
        ctx.set_int_state(NCO_OUTPUT_STATE, output_state);
    }
}

fn evaluate_digital_oscillator(
    ctx: &mut CmContext,
    model: &str,
    period: Value,
    duty_cycle: Value,
) -> CmResult<()> {
    if !ctx.is_transient() {
        return Ok(());
    }

    let initialized = if ctx.time == 0.0 || ctx.int_state(OSC_INITIALIZED) == 0 {
        let timing_state = initialize_timing_state(ctx, model, period, duty_cycle)?;
        ctx.set_output_digital("out", state_to_value(timing_state.1), 0.0);
        Some(timing_state)
    } else {
        None
    };

    let last_time = initialized
        .map(|(last_time, _)| last_time)
        .unwrap_or_else(|| ctx.state(OSC_LAST_TIME));
    if ctx.is_ahead(last_time) {
        request_future_landing(ctx, last_time);
        return Ok(());
    }

    let last_state = initialized
        .map(|(_, last_state)| last_state)
        .unwrap_or_else(|| ctx.int_state(OSC_LAST_STATE));
    let interval = if last_state == 0 {
        period * (1.0 - duty_cycle)
    } else {
        period * duty_cycle
    };
    if !interval.is_finite() || interval == 0.0 {
        return Err(oscillator_error(
            "digital oscillator",
            format!("computed transition interval must be finite and non-zero, got {interval}"),
        ));
    }

    let threshold = last_time + FACTOR1 * interval;
    if ctx.is_ahead(threshold) {
        request_future_landing(ctx, last_time + FACTOR2 * interval);
        return Ok(());
    }

    let transition_time = last_time + interval;

    let next_state = 1 - last_state;
    oscillator_set_state(ctx, OSC_LAST_TIME, transition_time);
    oscillator_set_int_state(ctx, OSC_LAST_STATE, next_state);
    ctx.set_output_digital(
        "out",
        state_to_value(next_state),
        transition_time - ctx.time,
    );

    let next_interval = if next_state == 0 {
        period * (1.0 - duty_cycle)
    } else {
        period * duty_cycle
    };
    request_future_landing(ctx, transition_time + FACTOR2 * next_interval);
    Ok(())
}

impl CodeModel for NumericallyControlledOscillator {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn name(&self) -> &str {
        "nco"
    }

    fn description(&self) -> &str {
        "MIDI numerically controlled oscillator"
    }

    fn ports(&self) -> &[PortSpec] {
        nco_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        nco_params()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        nco_param_min(ctx, "delay", 1.0e-9, 1.0e-15)?;
        nco_param_min(ctx, "mult_factor", 1.0, 1.0e-9)?;
        ctx.allocate_states(1);
        ctx.allocate_int_states(1);
        ctx.set_initial_state(NCO_NEXT_TIME, 0.0);
        ctx.set_int_state(NCO_OUTPUT_STATE, 0);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let half_period = nco_half_period(ctx)?;
        if !ctx.is_transient() || ctx.time == 0.0 {
            let output_state = ctx.int_state(NCO_OUTPUT_STATE);
            nco_set_state(ctx, half_period, output_state);
            request_future_breakpoint(ctx, half_period);
            ctx.set_output_digital("out", state_to_value(output_state), 0.0);
            return Ok(());
        }

        let next_time = ctx.state(NCO_NEXT_TIME);
        if ctx.is_ahead(next_time) {
            request_future_breakpoint(ctx, next_time);
            return Ok(());
        }

        // The toggle is owed at `next_time`, which a step the schedule landed
        // early reaches before the clock does. The output edge and the next
        // toggle are both dated from that instant, never from the clock, so
        // an early or late landing leaves the oscillator's phase where it was.
        let output_state = 1 - ctx.int_state(NCO_OUTPUT_STATE);
        let following_time = next_time + half_period;
        nco_set_state(ctx, following_time, output_state);
        request_future_breakpoint(ctx, following_time);
        let delay = nco_param_min(ctx, "delay", 1.0e-9, 1.0e-15)?;
        ctx.set_output_digital(
            "out",
            state_to_value(output_state),
            (next_time - ctx.time).max(0.0) + delay,
        );
        Ok(())
    }

    fn transient_breakpoints(&self, ctx: &CmContext) -> CmResult<Vec<Value>> {
        Ok(vec![nco_half_period(ctx)?])
    }
}

impl CodeModel for DigitalOscillator {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn name(&self) -> &str {
        "d_osc"
    }

    fn description(&self) -> &str {
        "Controlled digital oscillator"
    }

    fn ports(&self) -> &[PortSpec] {
        digital_oscillator_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        d_osc_params()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let has_table = validate_table_optional(
            ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )?
        .is_some();
        d_osc_duty_cycle(ctx)?;
        scalar_finite_param(ctx, "d_osc", "init_phase")?;
        scalar_finite_param(ctx, "d_osc", "rise_delay")?;
        scalar_finite_param(ctx, "d_osc", "fall_delay")?;
        if has_table {
            ctx.allocate_states(1);
            ctx.allocate_int_states(2);
            ctx.set_initial_state(OSC_LAST_TIME, 0.0);
            ctx.set_int_state(OSC_LAST_STATE, 0);
            ctx.set_int_state(OSC_INITIALIZED, 0);
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Some(table) = validate_table_optional(
            ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )?
        else {
            return Ok(());
        };
        let period = d_osc_period_from_table(&table, finite_control_input(ctx, "d_osc")?);
        let duty_cycle = d_osc_duty_cycle(ctx)?;
        evaluate_digital_oscillator(ctx, "d_osc", period, duty_cycle)
    }
}

impl CodeModel for DigitalPwmOscillator {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn name(&self) -> &str {
        "d_pwm"
    }

    fn description(&self) -> &str {
        "Duty-cycle controlled digital oscillator"
    }

    fn ports(&self) -> &[PortSpec] {
        digital_oscillator_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        d_pwm_params()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let has_table = validate_table_optional(
            ctx,
            "d_pwm",
            "cntl_array",
            "dc_array",
            sanitize_d_pwm_duty_cycle,
        )?
        .is_some();
        d_pwm_frequency(ctx)?;
        scalar_finite_param(ctx, "d_pwm", "init_phase")?;
        scalar_finite_param(ctx, "d_pwm", "rise_delay")?;
        scalar_finite_param(ctx, "d_pwm", "fall_delay")?;
        if has_table {
            ctx.allocate_states(1);
            ctx.allocate_int_states(2);
            ctx.set_initial_state(OSC_LAST_TIME, 0.0);
            ctx.set_int_state(OSC_LAST_STATE, 0);
            ctx.set_int_state(OSC_INITIALIZED, 0);
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Some(table) = validate_table_optional(
            ctx,
            "d_pwm",
            "cntl_array",
            "dc_array",
            sanitize_d_pwm_duty_cycle,
        )?
        else {
            return Ok(());
        };
        let frequency = d_pwm_frequency(ctx)?;
        let duty_cycle = d_pwm_duty_cycle_from_table(&table, finite_control_input(ctx, "d_pwm")?);
        evaluate_digital_oscillator(ctx, "d_pwm", 1.0 / frequency, duty_cycle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::context::{InputValue, PendingDigitalEvent};
    use crate::xspice::{AnalysisType, ParamType};

    fn param_summary(model: &dyn CodeModel) -> Vec<(&str, ParamType, Value, Option<&[Value]>)> {
        model
            .parameters()
            .iter()
            .map(|param| {
                (
                    param.name.as_str(),
                    param.param_type,
                    param.default,
                    param.real_vector_default.as_deref(),
                )
            })
            .collect()
    }

    fn assert_digital_oscillator_ports(model: &dyn CodeModel) {
        let ports = model.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["cntl_in", "out"]
        );
        assert_eq!(ports[0].direction, PortDirection::In);
        assert_eq!(ports[0].default_type, PortType::Voltage);
        assert_eq!(
            ports[0].allowed_types,
            vec![
                PortType::Voltage,
                PortType::DifferentialVoltage,
                PortType::Current,
                PortType::DifferentialCurrent,
            ]
        );
        assert!(!ports[0].is_vector);
        assert!(!ports[0].null_allowed);
        assert_eq!(ports[1].direction, PortDirection::Out);
        assert_eq!(ports[1].default_type, PortType::Digital);
        assert_eq!(ports[1].allowed_types, vec![PortType::Digital]);
        assert!(!ports[1].is_vector);
        assert!(!ports[1].null_allowed);
    }

    #[test]
    fn d_osc_metadata_matches_ngspice46_interface() {
        assert_digital_oscillator_ports(&DigitalOscillator);
        assert_eq!(
            param_summary(&DigitalOscillator),
            vec![
                (
                    "cntl_array",
                    ParamType::RealVector,
                    0.0,
                    Some([0.0, 1.0].as_slice()),
                ),
                (
                    "freq_array",
                    ParamType::RealVector,
                    0.0,
                    Some([1.0e6, 2.0e6].as_slice()),
                ),
                ("duty_cycle", ParamType::Real, 0.5, None),
                ("init_phase", ParamType::Real, 0.0, None),
                ("rise_delay", ParamType::Real, 1.0e-9, None),
                ("fall_delay", ParamType::Real, 1.0e-9, None),
            ]
        );
        assert_eq!(DigitalOscillator.parameters()[0].vector_min_len, Some(2));
        assert_eq!(DigitalOscillator.parameters()[1].vector_min_len, Some(2));
    }

    #[test]
    fn d_pwm_metadata_matches_ngspice46_interface() {
        assert_digital_oscillator_ports(&DigitalPwmOscillator);
        assert_eq!(
            param_summary(&DigitalPwmOscillator),
            vec![
                (
                    "cntl_array",
                    ParamType::RealVector,
                    0.0,
                    Some([-1.0, 1.0].as_slice()),
                ),
                (
                    "dc_array",
                    ParamType::RealVector,
                    0.0,
                    Some([0.0, 1.0].as_slice()),
                ),
                ("frequency", ParamType::Real, 1.0e6, None),
                ("init_phase", ParamType::Real, 0.0, None),
                ("rise_delay", ParamType::Real, 1.0e-9, None),
                ("fall_delay", ParamType::Real, 1.0e-9, None),
            ]
        );
        assert_eq!(DigitalPwmOscillator.parameters()[0].vector_min_len, Some(2));
        assert_eq!(DigitalPwmOscillator.parameters()[1].vector_min_len, Some(2));
    }

    #[test]
    fn digital_oscillators_reject_bad_control_tables() {
        let mut osc = CmContext::new();
        osc.analysis = AnalysisType::Transient;
        osc.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        osc.set_real_vector_param("freq_array", vec![1.0e6, 2.0e6, 3.0e6]);
        osc.init_output("out", PortType::Digital);
        let osc_err = DigitalOscillator
            .init(&mut osc)
            .expect_err("d_osc must reject mismatched control table lengths");
        let osc_message = osc_err.to_string();
        assert!(
            osc_message.contains("require matching point counts"),
            "d_osc error should explain mismatched control table lengths, got {osc_message}"
        );

        let mut pwm = CmContext::new();
        pwm.analysis = AnalysisType::Transient;
        pwm.set_real_vector_param("cntl_array", vec![1.0, 0.0]);
        pwm.set_real_vector_param("dc_array", vec![0.25, 0.75]);
        pwm.set_param("frequency", 1.0e6);
        pwm.init_output("out", PortType::Digital);
        let pwm_err = DigitalPwmOscillator
            .init(&mut pwm)
            .expect_err("d_pwm must reject non-monotonic control points");
        let pwm_message = pwm_err.to_string();
        assert!(
            pwm_message.contains("must increase monotonically"),
            "d_pwm error should explain non-monotonic control points, got {pwm_message}"
        );
    }

    #[test]
    fn a_resource_using_the_oscillators_cache_key_still_blocks_checkpoints() {
        let mut ctx = CmContext::new();
        ctx.set_resource(CONTROL_TABLE_RESOURCE, Arc::new(42_u64));
        assert!(ctx.has_checkpoint_host_resources());
    }

    #[test]
    fn digital_oscillators_reject_nonfinite_control_input_before_events() {
        let mut osc = CmContext::new();
        osc.analysis = AnalysisType::Transient;
        osc.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        osc.set_real_vector_param("freq_array", vec![1.0e6, 2.0e6]);
        osc.set_param("duty_cycle", 0.5);
        osc.set_param("init_phase", 0.0);
        osc.set_param("rise_delay", 1.0e-9);
        osc.set_param("fall_delay", 1.0e-9);
        osc.set_input_analog("cntl_in", f64::NAN);
        osc.init_output("out", PortType::Digital);
        DigitalOscillator.init(&mut osc).expect("d_osc initializes");

        let err = DigitalOscillator
            .evaluate(&mut osc)
            .expect_err("d_osc must reject nonfinite control input");

        assert!(
            err.to_string().contains("cntl_in must be finite"),
            "d_osc error should identify the nonfinite control input, got {err:?}"
        );
        assert_eq!(osc.state(OSC_LAST_TIME), 0.0);
        assert_eq!(osc.int_state(OSC_LAST_STATE), 0);
        assert_eq!(osc.int_state(OSC_INITIALIZED), 0);
        assert!(osc.take_pending_events().is_empty());
        assert!(osc.take_requested_breakpoints().is_empty());
        assert!(osc.take_requested_landings().is_empty());

        let mut pwm = CmContext::new();
        pwm.analysis = AnalysisType::Transient;
        pwm.set_real_vector_param("cntl_array", vec![-1.0, 1.0]);
        pwm.set_real_vector_param("dc_array", vec![0.25, 0.75]);
        pwm.set_param("frequency", 1.0e6);
        pwm.set_param("init_phase", 0.0);
        pwm.set_param("rise_delay", 1.0e-9);
        pwm.set_param("fall_delay", 1.0e-9);
        pwm.set_input_analog("cntl_in", f64::INFINITY);
        pwm.init_output("out", PortType::Digital);
        DigitalPwmOscillator
            .init(&mut pwm)
            .expect("d_pwm initializes");

        let err = DigitalPwmOscillator
            .evaluate(&mut pwm)
            .expect_err("d_pwm must reject nonfinite control input");

        assert!(
            err.to_string().contains("cntl_in must be finite"),
            "d_pwm error should identify the nonfinite control input, got {err:?}"
        );
        assert_eq!(pwm.state(OSC_LAST_TIME), 0.0);
        assert_eq!(pwm.int_state(OSC_LAST_STATE), 0);
        assert_eq!(pwm.int_state(OSC_INITIALIZED), 0);
        assert!(pwm.take_pending_events().is_empty());
        assert!(pwm.take_requested_breakpoints().is_empty());
        assert!(pwm.take_requested_landings().is_empty());
    }

    #[test]
    fn digital_control_points_resolve_tiny_and_overflowing_intervals() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("freq_array", vec![1e30, 1.0]);
        let control = 1.0_f64.next_down();
        ctx.set_input_analog("cntl_in", control);
        assert_eq!(
            d_osc_period(&mut ctx).unwrap(),
            1.0 / (1.0 + (1.0 - control) * 1e30)
        );

        for (low, mid, high) in [
            (0.0, 5e-19, 1e-18),
            (0.0, f64::from_bits(4), f64::from_bits(8)),
            (-1e308, 0.0, 1e308),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_real_vector_param("cntl_array", vec![low, high]);
            ctx.set_real_vector_param("freq_array", vec![1e6, 3e6]);
            ctx.set_real_vector_param("dc_array", vec![0.25, 0.75]);
            for (control, freq, duty) in [(low, 1e6, 0.25), (mid, 2e6, 0.5), (high, 3e6, 0.75)] {
                ctx.set_input_analog("cntl_in", control);
                assert!((d_osc_period(&mut ctx).unwrap() * freq - 1.0).abs() < 1e-14);
                assert_eq!(d_pwm_duty_cycle(&mut ctx).unwrap(), duty);
            }
        }
    }

    #[test]
    fn d_osc_keeps_the_residual_frequency_when_extrapolating_past_a_knot() {
        for (points, frequencies, sign) in [
            ([1.0, 2.0], [1e18, 2e18], 1.0),
            ([-2.0, -1.0], [2e18, 1e18], -1.0),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_real_vector_param("cntl_array", points.to_vec());
            ctx.set_real_vector_param("freq_array", frequencies.to_vec());
            for (control, expected) in [
                (1e-18, sign),
                (-1e-18, -sign),
                (points[0], 1.0 / frequencies[0]),
                (points[1], 1.0 / frequencies[1]),
            ] {
                ctx.set_input_analog("cntl_in", control);
                assert_eq!(d_osc_period(&mut ctx).unwrap(), expected);
            }
        }
    }

    #[test]
    fn d_pwm_table_clamps_entries_before_interpolation_and_result_afterwards() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![-1.0, 1.0]);
        ctx.set_real_vector_param("dc_array", vec![0.0, 1.0]);
        ctx.set_input_analog("cntl_in", 0.0);

        assert!((d_pwm_duty_cycle(&mut ctx).unwrap() - 0.5).abs() < 1.0e-15);
    }

    #[test]
    fn digital_oscillator_control_table_cache_reloads_when_params_change() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("freq_array", vec![1.0e6, 2.0e6]);

        let first = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("control table loads");
        let second = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("control table reloads");
        assert!(
            Arc::ptr_eq(&first, &second),
            "unchanged digital oscillator table parameters should reuse the parsed table"
        );
        assert_eq!(first.points[1].value, 2.0e6);

        ctx.set_real_vector_param("unrelated", vec![1.0, 2.0]);
        let after_unrelated = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("unrelated vector preserves control table");
        assert!(
            Arc::ptr_eq(&first, &after_unrelated),
            "unrelated vector parameters should not refresh the parsed control table"
        );

        ctx.set_real_vector_param("freq_array", vec![1.0e6, 3.0e6]);
        let updated = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("updated control table loads");
        assert!(
            !Arc::ptr_eq(&first, &updated),
            "changed digital oscillator table parameters must refresh the parsed table"
        );
        assert_eq!(updated.points[1].value, 3.0e6);
    }

    #[test]
    fn digital_oscillator_table_lookup_reuses_monotonic_cursor() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0, 2.0, 3.0]);
        ctx.set_real_vector_param("freq_array", vec![10.0, 20.0, 40.0, 80.0]);

        let table = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("control table loads");
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            CONTROL_TABLE_UNSET_UPPER_INDEX
        );

        assert_eq!(interpolate_table(&table, 0.5), 15.0);
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 1);
        assert_eq!(interpolate_table(&table, 1.5), 30.0);
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 2);
        assert_eq!(interpolate_table(&table, 1.0), 20.0);
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            2,
            "exact breakpoints should keep ngspice's first segment above the control point"
        );
    }

    #[test]
    fn digital_oscillator_table_lookup_falls_back_for_large_control_jumps() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", (0..32).map(Value::from).collect());
        ctx.set_real_vector_param(
            "freq_array",
            (0..32).map(|value| value as Value + 1.0).collect(),
        );

        let table = validate_table(
            &mut ctx,
            "d_osc",
            "cntl_array",
            "freq_array",
            sanitize_d_osc_frequency,
        )
        .expect("control table loads");

        assert_eq!(interpolate_table(&table, 2.5), 3.5);
        assert_eq!(table.last_upper_index.load(Ordering::Relaxed), 3);
        assert_eq!(interpolate_table(&table, 20.5), 21.5);
        assert_eq!(
            table.last_upper_index.load(Ordering::Relaxed),
            21,
            "large non-local control jumps should land on the binary-search bracket"
        );
    }

    fn nco_context_for_bits(bits: [DigitalValue; 7]) -> CmContext {
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_param("delay", 2.0e-12);
        ctx.set_param("mult_factor", 1.0e9);
        ctx.set_input("in", InputValue::DigitalVector(bits.to_vec()));
        ctx.init_output("out", PortType::Digital);
        NumericallyControlledOscillator
            .init(&mut ctx)
            .expect("nco initializes");
        ctx
    }

    fn scalar_event(events: &[PendingDigitalEvent]) -> DigitalValue {
        assert_eq!(
            events.len(),
            1,
            "expected one digital event, got {events:?}"
        );
        assert_eq!(events[0].port_name, "out");
        assert_eq!(events[0].start_index, 0);
        assert_eq!(events[0].values.len(), 1);
        events[0].values[0]
    }

    #[test]
    fn nco_decodes_official_seven_bit_midi_input_order() {
        let mut ctx = nco_context_for_bits([
            DigitalValue::one(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
        ]);

        assert_eq!(nco_note_index(&ctx), 64);
        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("initial nco evaluation");
        let expected = 1.0 / (NCO_BASE_FREQUENCY * 1.0e9 * NCO_SEMITONE_RATIO.powi(64));
        assert!(
            (ctx.state(NCO_NEXT_TIME) - expected).abs() <= 1.0e-18,
            "nco should weight the first input bit as 64; expected {expected:e}, got {:e}",
            ctx.state(NCO_NEXT_TIME)
        );
        assert_eq!(
            scalar_event(&ctx.take_pending_events()),
            DigitalValue::zero()
        );
    }

    #[test]
    fn nco_counts_only_strong_one_inputs_like_official_example() {
        let mut ctx = nco_context_for_bits([
            DigitalValue::new(DigitalState::OneR, DigitalStrength::Resistive),
            DigitalValue::one(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
        ]);

        assert_eq!(nco_note_index(&ctx), 32);
        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("initial nco evaluation");
        let expected = 1.0 / (NCO_BASE_FREQUENCY * 1.0e9 * NCO_SEMITONE_RATIO.powi(32));
        assert!(
            (ctx.state(NCO_NEXT_TIME) - expected).abs() <= 1.0e-18,
            "resistive high must not be counted by the official INPUT_STATE == ONE check"
        );
    }

    #[test]
    fn nco_toggles_on_requested_times_with_output_delay() {
        let mut ctx = nco_context_for_bits([
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
        ]);

        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("initial nco evaluation");
        let first_toggle = ctx.state(NCO_NEXT_TIME);
        let _ = ctx.take_pending_events();

        ctx.time = first_toggle;
        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("first nco toggle");
        let events = ctx.take_pending_events();
        assert_eq!(scalar_event(&events), DigitalValue::one());
        assert_eq!(events[0].delay, 2.0e-12);
        assert_eq!(ctx.int_state(NCO_OUTPUT_STATE), 1);
        assert!((ctx.state(NCO_NEXT_TIME) - 2.0 * first_toggle).abs() <= 1.0e-18);
    }

    #[test]
    fn nco_toggles_on_a_step_landed_early_and_keeps_its_phase() {
        // ngspice: CKTminBreak = 1e-10 * maxstep at a 1 us maximum step, a
        // floor of 1e-17; Xyce: its own tolerance and a clock-relative floor.
        let windows = [
            crate::numerics::integration::code_model_coincidence(1.0e-17, 1.0e-6 * 1.0e-10),
            crate::numerics::integration::code_model_coincidence(
                1.2e-17,
                crate::numerics::integration::XYCE_BREAKPOINT_TOLERANCE,
            ),
        ];
        for window in windows {
            let mut ctx = nco_context_for_bits([DigitalValue::zero(); 7]);
            ctx.coincidence = window;
            NumericallyControlledOscillator
                .evaluate(&mut ctx)
                .expect("initial nco evaluation");
            let first_toggle = ctx.state(NCO_NEXT_TIME);
            let _ = ctx.take_pending_events();
            let _ = ctx.take_requested_breakpoints();

            ctx.time = first_toggle - 2.0 * window;
            assert!(!ctx.is_due(first_toggle) && ctx.is_ahead(first_toggle));
            NumericallyControlledOscillator
                .evaluate(&mut ctx)
                .expect("nco ahead of its toggle");
            assert!(ctx.take_pending_events().is_empty(), "window {window:e}");
            assert_eq!(ctx.state(NCO_NEXT_TIME), first_toggle);
            assert_eq!(ctx.take_requested_breakpoints(), vec![first_toggle]);

            ctx.time = first_toggle - 0.5 * window;
            assert!(ctx.is_due(first_toggle) && !ctx.is_ahead(first_toggle));
            NumericallyControlledOscillator
                .evaluate(&mut ctx)
                .expect("nco toggle on an early landing");
            let events = ctx.take_pending_events();
            assert_eq!(scalar_event(&events), DigitalValue::one());
            assert_eq!(
                events[0].delay,
                (first_toggle - ctx.time) + 2.0e-12,
                "the edge is dated from the toggle, not the clock"
            );
            assert_eq!(
                ctx.state(NCO_NEXT_TIME),
                first_toggle + first_toggle,
                "the next toggle is dated from this one, not the clock"
            );
        }
    }

    #[test]
    fn nco_rollbackable_probe_does_not_commit_timing_state() {
        let mut ctx = nco_context_for_bits([
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
            DigitalValue::zero(),
        ]);

        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("initial nco evaluation");
        let first_toggle = ctx.state(NCO_NEXT_TIME);
        let _ = ctx.take_pending_events();

        ctx.time = first_toggle;
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        NumericallyControlledOscillator
            .evaluate(&mut ctx)
            .expect("rollback nco toggle");
        assert_eq!(ctx.int_state(NCO_OUTPUT_STATE), 0);
        assert_eq!(ctx.state(NCO_NEXT_TIME), first_toggle);
        assert_eq!(
            scalar_event(&ctx.take_pending_events()),
            DigitalValue::one()
        );
    }

    #[test]
    fn d_osc_frequency_table_clamps_entries_before_interpolation_without_clamping_result() {
        let mut ctx = CmContext::new();
        ctx.set_real_vector_param("cntl_array", vec![0.0, 1.0]);
        ctx.set_real_vector_param("freq_array", vec![1.0e9, 1.0e-16]);
        ctx.set_input_analog("cntl_in", 2.0);

        let period = d_osc_period(&mut ctx).expect("negative high-side extrapolation is finite");

        assert!(
            (period + 1.0e-9).abs() < 1.0e-18,
            "ngspice clamps d_osc frequency table entries before interpolation but preserves the negative extrapolated result; got period {period:e}"
        );
    }

    #[test]
    fn digital_oscillator_accepts_negative_transition_intervals_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_param("init_phase", 0.0);
        ctx.allocate_states(1);
        ctx.allocate_int_states(2);

        evaluate_digital_oscillator(&mut ctx, "d_osc", -1.0e-9, 0.25)
            .expect("ngspice digital oscillator event path does not reject negative intervals");
    }

    #[test]
    fn initial_phase_selects_same_initial_state_as_official_model() {
        let mut ctx = CmContext::new();
        ctx.set_param("init_phase", 90.0);
        ctx.allocate_states(1);
        ctx.allocate_int_states(2);

        initialize_timing_state(&mut ctx, "d_osc", 1.0e-9, 0.25).expect("finite initial phase");

        assert_eq!(ctx.int_state(OSC_LAST_STATE), 0);
        assert!((ctx.state(OSC_LAST_TIME) + 0.25e-9).abs() < 1.0e-18);
    }

    #[test]
    fn digital_oscillator_rejects_nonfinite_runtime_initial_phase() {
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_param("init_phase", f64::NAN);
        ctx.allocate_states(1);
        ctx.allocate_int_states(2);

        let err = evaluate_digital_oscillator(&mut ctx, "d_osc", 1.0e-6, 0.5)
            .expect_err("runtime oscillator init should reject nonfinite init_phase");

        assert!(
            format!("{err:?}").contains("init_phase must be finite"),
            "unexpected error: {err:?}"
        );
        assert_eq!(ctx.int_state(OSC_INITIALIZED), 0);
    }

    #[test]
    fn digital_oscillator_rollbackable_probe_does_not_commit_phase_state() {
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_param("init_phase", 0.0);
        ctx.allocate_states(1);
        ctx.allocate_int_states(2);

        evaluate_digital_oscillator(&mut ctx, "d_osc", 1.0e-6, 0.5)
            .expect("initial oscillator evaluation");
        let _ = ctx.take_pending_events();
        let _ = ctx.take_requested_landings();
        assert_eq!(ctx.int_state(OSC_LAST_STATE), 0);
        assert_eq!(ctx.state(OSC_LAST_TIME), 0.0);

        ctx.time = 0.5e-6;
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        evaluate_digital_oscillator(&mut ctx, "d_osc", 1.0e-6, 0.5)
            .expect("rollback oscillator transition");
        let events = ctx.take_pending_events();
        assert!(
            events
                .iter()
                .any(|event| event.delay == 0.0 && event.values == vec![DigitalValue::one()]),
            "rollbackable oscillator probe should expose the trial transition, got {events:?}"
        );
        assert!(
            ctx.take_requested_breakpoints().is_empty() && ctx.take_requested_landings().is_empty(),
            "rollbackable oscillator probes must not leave future transition breakpoints behind"
        );
        assert_eq!(
            ctx.int_state(OSC_LAST_STATE),
            0,
            "rollbackable oscillator probe must not commit last state"
        );
        assert_eq!(
            ctx.state(OSC_LAST_TIME),
            0.0,
            "rollbackable oscillator probe must not commit last transition time"
        );

        ctx.set_evaluation_phase(EvaluationPhase::DirectEvaluation);
        evaluate_digital_oscillator(&mut ctx, "d_osc", 1.0e-6, 0.5)
            .expect("direct oscillator transition after probe");
        assert_eq!(ctx.int_state(OSC_LAST_STATE), 1);
        assert!((ctx.state(OSC_LAST_TIME) - 0.5e-6).abs() < 1.0e-18);
    }
}
