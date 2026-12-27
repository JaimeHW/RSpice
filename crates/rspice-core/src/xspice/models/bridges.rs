//! A/D, D/A, and bidirectional bridge Code Models

use super::analog::smooth_discontinuity;
use crate::Value;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, DigitalState, DigitalStrength, DigitalValue,
    EvaluationPhase, ParamSpec, PortDirection, PortSpec, PortType, UnknownOutput,
    XspiceCheckpointSupport, XspiceSmallSignalDescriptor,
};

/// A converter's small-signal stamp at a held event state: a static
/// conductance or an ideal-source branch, so its AC stamp is exactly
/// `G + jωC` with `C = 0` at every frequency.
pub(super) fn held_converter_descriptor() -> CmResult<XspiceSmallSignalDescriptor> {
    Ok(XspiceSmallSignalDescriptor::AffineAc)
}

/// The connect-rule parameter that means what the stock bridges' parameter
/// `stock` means, as the connect-rule converters' module docs tabulate it;
/// `None` for a parameter only XSPICE has.
#[doc(hidden)]
pub fn connect_rule_parameter(stock: &str) -> Option<&'static str> {
    Some(match stock {
        "in_low" => "vtlo",
        "in_high" => "vthi",
        "rise_delay" => "tdrise",
        "fall_delay" => "tdfall",
        "out_low" => "vlo",
        "out_high" => "vhi",
        "out_undef" => "vx",
        "t_rise" => "trise",
        "t_fall" => "tfall",
        "r_stl" => "rlo",
        "r_sth" => "rhi",
        "r_low" | "r_high" => "rpull",
        _ => return None,
    })
}

/// The shortest transition the stock bridges admit, and the width over which
/// a zero-duration digital-to-analog step completes — a D/A edge here, and a
/// discrete value a mixed module's analog block reads
/// (`MixedSignalHost::read_step_completion`).
pub(crate) const OFFICIAL_BRIDGE_TIMING_MIN: Value = 1.0e-12;
const OFFICIAL_BRIDGE_RESISTANCE_MIN: Value = 1.0e-6;
const OFFICIAL_BRIDGE_CONTROL_MIN: i64 = 0;
const OFFICIAL_BRIDGE_CONTROL_MAX: i64 = 2;
pub(super) const ADC_UNINITIALIZED_STATE: i64 = -2;

fn official_bridge_timing(value: Value) -> Value {
    value.max(OFFICIAL_BRIDGE_TIMING_MIN)
}

pub(super) fn finite_bridge_param(
    ctx: &CmContext,
    model_name: &str,
    name: &str,
) -> CmResult<Value> {
    let value = ctx.param(name);
    if !value.is_finite() {
        return Err(CmError::InvalidParameter {
            name: name.to_string(),
            message: format!("{model_name} parameter must be finite, got {value}"),
        });
    }
    Ok(value)
}

fn bridge_timing_param(ctx: &CmContext, model_name: &str, name: &str) -> CmResult<Value> {
    finite_bridge_param(ctx, model_name, name).map(official_bridge_timing)
}

fn official_bridge_resistance(value: Value) -> Value {
    value.max(OFFICIAL_BRIDGE_RESISTANCE_MIN)
}

fn bridge_resistance_param(ctx: &CmContext, model_name: &str, name: &str) -> CmResult<Value> {
    finite_bridge_param(ctx, model_name, name).map(official_bridge_resistance)
}

fn official_bridge_control(value: Value) -> i64 {
    let value = value.round();
    if value.is_finite() {
        (value as i64).clamp(OFFICIAL_BRIDGE_CONTROL_MIN, OFFICIAL_BRIDGE_CONTROL_MAX)
    } else {
        OFFICIAL_BRIDGE_CONTROL_MIN
    }
}

fn bridge_control_param(ctx: &CmContext, model_name: &str, name: &str) -> CmResult<i64> {
    finite_bridge_param(ctx, model_name, name).map(official_bridge_control)
}

fn adc_bridge_state(input: Value, _previous: i64, in_low: Value, in_high: Value) -> i64 {
    match crate::xspice::AnalogBandLaw::UNKNOWN_BAND
        .decision(input, None, None, in_low, in_high, false)
        .unwrap()
        .0
    {
        DigitalState::Zero => 0,
        DigitalState::One => 1,
        _ => -1,
    }
}

fn adc_input_thresholds(
    ctx: &CmContext,
    behavior: crate::xspice::AnalogThresholdBehavior,
) -> CmResult<Vec<crate::xspice::AnalogInputThreshold>> {
    let width = bridge_vector_width(ctx, "ADC threshold declaration")?;
    let low = finite_bridge_param(ctx, "ADC threshold declaration", "in_low")?;
    let high = finite_bridge_param(ctx, "ADC threshold declaration", "in_high")?;
    let high = match behavior {
        crate::xspice::AnalogThresholdBehavior::UnknownBand => high.max(low),
        crate::xspice::AnalogThresholdBehavior::Hysteresis => high,
    };
    Ok((0..width)
        .map(|element| crate::xspice::AnalogInputThreshold {
            port: "in".into(),
            element,
            low,
            high,
            behavior,
            quiet: crate::xspice::ThresholdQuiet::default(),
        })
        .collect())
}

pub(super) fn adc_bridge_delay_for_transition(
    time: Value,
    previous_state: i64,
    new_state: i64,
    rise_delay: Value,
    fall_delay: Value,
) -> Value {
    if time == 0.0 {
        0.0
    } else {
        match new_state {
            1 => rise_delay,
            -1 if previous_state == 0 => rise_delay,
            _ => fall_delay,
        }
    }
}

/// Analog to digital converter bridge
#[derive(Debug, Default)]
pub struct AdcBridge;

impl CodeModel for AdcBridge {
    /// A multi-bit form's word has its MSB first, as ngspice 47 writes it;
    /// the element-wise form's outputs are separate bridges read as one word.
    fn digital_word(&self, ctx: &CmContext, port: &str) -> Option<crate::xspice::DigitalWord> {
        Some(crate::xspice::DigitalWord {
            label: port.to_owned(),
            msb_first: port == "out" && multi_bit_word(ctx, "in", "out"),
            coding: crate::xspice::WordCoding::Unstated,
        })
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    /// A probe reads the input and commits nothing: no output, state or event.
    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "adc_bridge"
    }

    fn description(&self) -> &str {
        "Analog to digital converter"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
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
                    is_vector: true,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: "Analog input vector".to_string(),
                },
                PortSpec::vector_output("out", PortType::Digital)
                    .with_description("Digital output vector"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("in_low", 0.1),
                ParamSpec::real("in_high", 0.9),
                ParamSpec::real("rise_delay", 1e-9)
                    .with_description("Rise delay, clamped to official lower limit"),
                ParamSpec::real("fall_delay", 1e-9)
                    .with_description("Fall delay, clamped to official lower limit"),
            ]
        })
    }

    fn analog_input_thresholds(
        &self,
        ctx: &CmContext,
    ) -> CmResult<Vec<crate::xspice::AnalogInputThreshold>> {
        // A word's bits change at every code transition, not at one pair of
        // thresholds; like ngspice, it dates them at the timepoint.
        if let BridgeShape::MultiBit(_) = stock_bridge_shape(ctx, "adc_bridge", "in", "out")? {
            return Ok(Vec::new());
        }
        adc_input_thresholds(ctx, crate::xspice::AnalogThresholdBehavior::UnknownBand)
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (int_states, states) = match stock_bridge_shape(ctx, "adc_bridge", "in", "out")? {
            BridgeShape::Elementwise(width) => (width, width),
            BridgeShape::MultiBit(bits) => (bits, 0),
        };
        ctx.allocate_int_states(int_states);
        ctx.allocate_states(states);
        for index in 0..int_states {
            ctx.set_int_state(index, ADC_UNINITIALIZED_STATE);
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        match stock_bridge_shape(ctx, "adc_bridge", "in", "out")? {
            BridgeShape::Elementwise(_) => evaluate_stock_adc_bridge(ctx, None),
            BridgeShape::MultiBit(bits) => evaluate_multi_bit_adc_bridge(ctx, bits),
        }
    }

    fn decides_by_located_crossing(&self) -> bool {
        true
    }
}

/// The supply-tracking form of an A/D threshold pair: the input becomes the
/// crossing function `input − low·supply` and the thresholds `0` and
/// `(high − low)·supply`, so the decision is the static law applied to the
/// supply's fractions. `None` leaves the input and thresholds as volts.
fn tracking_adc_terms(
    input: Value,
    low: Value,
    high: Value,
    supply: Option<Value>,
) -> (Value, Value, Value) {
    match supply {
        None => (input, low, high),
        Some(supply) => (input - low * supply, 0.0, (high - low) * supply),
    }
}

/// The port a supply-tracking converter reads its supply net through.
pub(super) fn with_supply_port(ports: &[PortSpec]) -> Vec<PortSpec> {
    let mut ports = ports.to_vec();
    ports.push(PortSpec {
        name: "sup".to_string(),
        direction: PortDirection::In,
        default_type: PortType::Voltage,
        allowed_types: vec![PortType::Voltage],
        is_vector: false,
        null_allowed: false,
        vector_min_len: None,
        vector_max_len: None,
        description: "Supply net whose voltage the levels and thresholds are fractions of"
            .to_string(),
    });
    ports
}

/// The supply voltage a supply-tracking converter converts against now.
pub(super) fn tracked_supply(ctx: &CmContext) -> Value {
    ctx.input_analog("sup").unwrap_or(0.0)
}

/// [`CodeModel::analog_threshold_input`] for an A/D converter: the crossing
/// function [`tracking_adc_terms`] compares, so a mixed trial localizes a
/// crossing the supply causes exactly as one the input causes.
fn tracking_threshold_input(ctx: &CmContext, tracking: bool, input: Value) -> Value {
    if tracking {
        input - ctx.param("in_low") * tracked_supply(ctx)
    } else {
        input
    }
}

/// The declared thresholds of an A/D converter. A supply-tracking one has a
/// single threshold fraction, declared as the zero of its crossing function.
fn tracking_input_thresholds(
    ctx: &CmContext,
    tracking: bool,
    behavior: crate::xspice::AnalogThresholdBehavior,
) -> CmResult<Vec<crate::xspice::AnalogInputThreshold>> {
    let mut thresholds = adc_input_thresholds(ctx, behavior)?;
    if !tracking {
        return Ok(thresholds);
    }
    for threshold in &mut thresholds {
        if threshold.low != threshold.high {
            return Err(CmError::InvalidParameter {
                name: "in_high".to_string(),
                message: "a supply-tracking converter compares against one fraction of its \
                          supply, so in_low and in_high must be equal"
                    .to_string(),
            });
        }
        threshold.low = 0.0;
        threshold.high = 0.0;
    }
    Ok(thresholds)
}

/// The decision and the event date of element `index` where a coupled run's
/// root located a crossing on it: on or past the crossing, the state on its
/// far side, dated at the crossing. `None` decides by the sample. See
/// [`crate::xspice::LocatedCrossing`].
#[cfg(feature = "veriloga")]
fn located_adc_decision(ctx: &CmContext, index: usize) -> Option<(i64, Value, Value)> {
    let (located, roundoff) = ctx.located_crossing_with_roundoff("in", index, 0)?;
    if ctx.time < located.time {
        return None;
    }
    let state = match located.state {
        DigitalState::Zero => 0,
        DigitalState::One => 1,
        _ => -1,
    };
    Some((state, located.time, roundoff))
}

/// Without a coupled run there is no root to locate a crossing.
#[cfg(not(feature = "veriloga"))]
fn located_adc_decision(_ctx: &CmContext, _index: usize) -> Option<(i64, Value, Value)> {
    None
}

/// The stock `adc_bridge`'s reading of its parameters and width, read once
/// per instance ([`CmContext::prepared`]).
#[derive(Clone, Copy)]
struct StockAdcReading {
    width: usize,
    in_low: Value,
    in_high: Value,
    rise_delay: Value,
    fall_delay: Value,
}

fn stock_adc_reading(ctx: &CmContext) -> CmResult<StockAdcReading> {
    ctx.prepared(|ctx| {
        Ok(StockAdcReading {
            width: bridge_vector_width(ctx, "adc_bridge")?,
            in_low: finite_bridge_param(ctx, "adc_bridge", "in_low")?,
            in_high: finite_bridge_param(ctx, "adc_bridge", "in_high")?,
            rise_delay: bridge_timing_param(ctx, "adc_bridge", "rise_delay")?,
            fall_delay: bridge_timing_param(ctx, "adc_bridge", "fall_delay")?,
        })
    })
}

fn evaluate_stock_adc_bridge(ctx: &mut CmContext, supply: Option<Value>) -> CmResult<()> {
    let StockAdcReading {
        width,
        in_low,
        in_high,
        rise_delay,
        fall_delay,
    } = stock_adc_reading(ctx)?;
    let commit_outputs = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;

    for index in 0..width {
        let (v_in, in_low, in_high) = tracking_adc_terms(
            analog_vector_input_value(ctx, "in", index),
            in_low,
            in_high,
            supply,
        );
        let prev = ctx.int_state(index);
        // Without a located crossing the event is dated at the timepoint whose
        // sample first reads past the threshold, not at an interpolated
        // crossing, as ngspice-46 dates it: the analog call queues the
        // instance at its own TIME (icm/digital/adc_bridge/cfunc.mod:217-257,
        // `cm_event_queue(TIME)`, which xspice/cm/cmevt.c:251 queues at that
        // instant), and the event pass after the timepoint is accepted runs
        // the queue up to it (spicelib/analysis/dctran.c:615), so the event
        // call (cfunc.mod:270) posts the output at that timepoint plus its
        // delay. A ramp through 0.45 V at 450 ns under a 30 ns maximum step
        // gives the edge at 461.96 ns in both, the accepted point at
        // 460.96 ns plus 1 ns.
        let (new_state, dated, roundoff) = located_adc_decision(ctx, index)
            .unwrap_or_else(|| (adc_bridge_state(v_in, prev, in_low, in_high), ctx.time, 0.0));

        if commit_outputs && new_state != prev {
            let val = match new_state {
                0 => DigitalValue::zero(),
                1 => DigitalValue::one(),
                _ => DigitalValue::unknown(),
            };
            let delay =
                adc_bridge_delay_for_transition(dated, prev, new_state, rise_delay, fall_delay);
            // Scheduled from `ctx.time`, so an event dated at an earlier
            // crossing carries the difference in its delay.
            let delay = if roundoff != 0.0 && delay > 0.0 && dated + delay > ctx.time {
                // Round the source crossing and propagation once, before
                // the scheduler tests its exact HDL tick boundaries.
                rspice_veriloga_runtime::arithmetic::exact_sum_div(&[dated, roundoff, delay], 1.0)
                    - ctx.time
            } else if dated == ctx.time {
                delay
            } else {
                (dated - ctx.time) + delay
            };
            ctx.set_output_digital_vector_element("out", index, val, delay);
        }
        if commit_outputs {
            ctx.set_int_state(index, new_state);
            ctx.set_state(index, v_in);
        }
    }
    Ok(())
}

/// Digital to analog converter bridge
#[derive(Debug, Default)]
pub struct DacBridge;

const DAC_BRIDGE_STATE_STRIDE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DacBridgeStateLayout {
    state_count: usize,
}

impl DacBridgeStateLayout {
    fn state_base(self, index: usize) -> usize {
        index * DAC_BRIDGE_STATE_STRIDE
    }
}

/// Bidirectional digital/analog bridge.
#[derive(Debug, Default)]
pub struct BidiBridge;

const BIDI_STATE_SVOC_BASE: usize = 0;
const BIDI_STATE_CURRENT_BASE_OFFSET: usize = 1;
const BIDI_STATE_DRIVE_STATE_BASE_OFFSET: usize = 2;
const BIDI_STATE_DRIVE_STRENGTH_BASE_OFFSET: usize = 3;
const BIDI_INT_OUTPUT_STATE_BASE: usize = 0;
const BIDI_INT_OUTPUT_STRENGTH_BASE_OFFSET: usize = 1;
const BIDI_UNINITIALIZED_STATE_CODE: i64 = 99;
const BIDI_OFF_LOW: Value = 0.7;
const BIDI_OFF_HIGH: Value = 0.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BidiStateLayout {
    current_base: usize,
    drive_state_base: usize,
    drive_strength_base: usize,
    state_count: usize,
    strength_base: usize,
    int_state_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BidiDirection {
    Dac,
    Adc,
    Bidirectional,
}

#[derive(Debug, Clone, Copy)]
struct BidiParams {
    direction: i64,
    input_load: Value,
    strength: i64,
    smooth: i64,
    in_low: Value,
    in_high: Value,
    out_low: Value,
    out_high: Value,
    drive_low: Value,
    drive_high: Value,
    r_stl: Value,
    r_sth: Value,
    r_low: Value,
    r_high: Value,
    t_rise: Value,
    t_fall: Value,
    rise_delay: Value,
    fall_delay: Value,
}

#[derive(Debug, Clone, Copy)]
struct BidiAnalogDrive {
    current: Value,
    partial: Value,
    /// The current and slope of the drive's straight line at the same
    /// voltage: `current` and `partial` themselves while nothing holds them.
    line: (Value, Value),
    svoc: Value,
}

/// A straight part of the drive's current: no current at `zero`, and
/// `conductance` around it.
#[derive(Debug, Clone, Copy)]
struct BidiLine {
    zero: Value,
    conductance: Value,
}

impl BidiLine {
    /// The current into the node at `voltage`, and its slope.
    fn at(self, voltage: Value) -> (Value, Value) {
        ((voltage - self.zero) * self.conductance, self.conductance)
    }
}

#[derive(Debug, Clone, Copy)]
struct BidiAnalogSegment {
    drive: DigitalValue,
    interval: Value,
}

#[derive(Debug, Clone, Copy)]
struct BidiAnalogSegments {
    segments: [BidiAnalogSegment; 2],
    len: usize,
}

impl BidiAnalogSegments {
    fn one(segment: BidiAnalogSegment) -> Self {
        Self {
            segments: [segment, segment],
            len: 1,
        }
    }

    fn two(first: BidiAnalogSegment, second: BidiAnalogSegment) -> Self {
        Self {
            segments: [first, second],
            len: 2,
        }
    }

    fn iter(&self) -> impl Iterator<Item = BidiAnalogSegment> + '_ {
        self.segments[..self.len].iter().copied()
    }
}

fn node_row(node: usize) -> Option<usize> {
    node.checked_sub(1)
}

fn stamp_pair_conductance(ctx: &mut CmContext, pair: (usize, usize), conductance: Value) {
    if conductance == 0.0 || !conductance.is_finite() {
        return;
    }
    if let Some(row) = node_row(pair.0) {
        ctx.stamp_conductance(row, row, conductance);
    }
    if let Some(row) = node_row(pair.1) {
        ctx.stamp_conductance(row, row, conductance);
    }
    if let (Some(pos), Some(neg)) = (node_row(pair.0), node_row(pair.1)) {
        ctx.stamp_conductance(pos, neg, -conductance);
        ctx.stamp_conductance(neg, pos, -conductance);
    }
}

fn stamp_pair_current_rhs(ctx: &mut CmContext, pair: (usize, usize), equivalent: Value) {
    if !equivalent.is_finite() {
        return;
    }
    if let Some(row) = node_row(pair.0) {
        ctx.stamp_rhs(row, -equivalent);
    }
    if let Some(row) = node_row(pair.1) {
        ctx.stamp_rhs(row, equivalent);
    }
}

fn digital_state_code(state: DigitalState) -> i64 {
    if state.is_low() {
        0
    } else if state.is_high() {
        1
    } else if state.is_high_z() {
        3
    } else {
        2
    }
}

fn digital_state_from_code(code: i64) -> DigitalState {
    match code {
        0 => DigitalState::Zero,
        1 => DigitalState::One,
        3 => DigitalState::HighZ,
        _ => DigitalState::Unknown,
    }
}

fn digital_strength_code(strength: DigitalStrength) -> i64 {
    match strength {
        DigitalStrength::Strong => 0,
        DigitalStrength::Resistive => 1,
        DigitalStrength::HighZ => 2,
        DigitalStrength::Undetermined => 3,
    }
}

fn digital_strength_from_code(code: i64) -> DigitalStrength {
    match code {
        0 => DigitalStrength::Strong,
        1 => DigitalStrength::Resistive,
        2 => DigitalStrength::HighZ,
        _ => DigitalStrength::Undetermined,
    }
}

fn digital_strength_from_param(code: i64) -> DigitalStrength {
    match code {
        0 => DigitalStrength::Strong,
        1 => DigitalStrength::Resistive,
        2 => DigitalStrength::HighZ,
        _ => DigitalStrength::Undetermined,
    }
}

fn digital_value_with_strength(state: DigitalState, strength: DigitalStrength) -> DigitalValue {
    match strength {
        DigitalStrength::Strong => match state {
            DigitalState::Zero => DigitalValue::zero(),
            DigitalState::One => DigitalValue::one(),
            DigitalState::HighZ => DigitalValue::high_z(),
            _ => DigitalValue::unknown(),
        },
        DigitalStrength::Resistive => match state {
            DigitalState::Zero => DigitalValue::new(DigitalState::ZeroR, strength),
            DigitalState::One => DigitalValue::new(DigitalState::OneR, strength),
            DigitalState::HighZ => DigitalValue::high_z(),
            _ => DigitalValue::new(DigitalState::UnknownR, strength),
        },
        DigitalStrength::HighZ => match state {
            DigitalState::Zero => DigitalValue::new(DigitalState::ZeroZ, strength),
            DigitalState::One => DigitalValue::new(DigitalState::OneZ, strength),
            DigitalState::HighZ => DigitalValue::high_z(),
            _ => DigitalValue::new(DigitalState::UnknownZ, strength),
        },
        DigitalStrength::Undetermined => {
            let state = match state {
                DigitalState::Zero => DigitalState::Zero,
                DigitalState::One => DigitalState::One,
                DigitalState::HighZ => DigitalState::HighZ,
                _ => DigitalState::Unknown,
            };
            DigitalValue::new(state, strength)
        }
    }
}

fn bidi_ports() -> &'static [PortSpec] {
    use std::sync::OnceLock;
    static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
    PORTS.get_or_init(|| {
        vec![
            PortSpec {
                name: "a".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::Conductance,
                allowed_types: vec![PortType::Conductance, PortType::DifferentialConductance],
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(1),
                vector_max_len: None,
                description: "Analog in/out".to_string(),
            },
            PortSpec {
                name: "d".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::Digital,
                allowed_types: vec![PortType::Digital],
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(1),
                vector_max_len: None,
                description: "Digital in/out".to_string(),
            },
            PortSpec {
                name: "dir".to_string(),
                direction: PortDirection::In,
                default_type: PortType::Digital,
                allowed_types: vec![PortType::Digital],
                is_vector: true,
                null_allowed: true,
                vector_min_len: None,
                vector_max_len: None,
                description: "Optional direction control".to_string(),
            },
        ]
    })
}

fn bidi_parameters() -> &'static [ParamSpec] {
    use std::sync::OnceLock;
    static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
    PARAMS.get_or_init(|| {
        vec![
            ParamSpec::integer("direction", 2)
                .with_description("Forced bridge direction, clamped to official range"),
            ParamSpec::real("input_load", 1.0e-12),
            ParamSpec::integer("strength", 0)
                .with_description("Output strength, clamped to official range"),
            ParamSpec::integer("smooth", 0)
                .with_description("Smoothing level, clamped to official range"),
            ParamSpec::real("in_low", 0.1),
            ParamSpec::real("in_high", 0.9),
            ParamSpec::real("out_low", 0.0),
            ParamSpec::real("out_high", 3.3),
            ParamSpec::real("drive_low", 0.02),
            ParamSpec::real("drive_high", 0.02),
            ParamSpec::real("r_stl", 20.0)
                .with_description("Low taper resistance, clamped to official lower limit"),
            ParamSpec::real("r_sth", 20.0)
                .with_description("High taper resistance, clamped to official lower limit"),
            ParamSpec::real("r_low", 10_000.0)
                .with_description("Drive resistor to ground, clamped to official lower limit"),
            ParamSpec::real("r_high", 10_000.0)
                .with_description("Drive resistor to out_high, clamped to official lower limit"),
            ParamSpec::real("t_rise", 1.0e-9)
                .with_description("Analog rise time, clamped to official lower limit"),
            ParamSpec::real("t_fall", 1.0e-9)
                .with_description("Analog fall time, clamped to official lower limit"),
            ParamSpec::real("rise_delay", 1.0e-9)
                .with_description("Digital rise delay, clamped to official lower limit"),
            ParamSpec::real("fall_delay", 1.0e-9)
                .with_description("Digital fall delay, clamped to official lower limit"),
        ]
    })
}

fn bidi_params(ctx: &CmContext) -> CmResult<BidiParams> {
    Ok(BidiParams {
        direction: bridge_control_param(ctx, "bidi_bridge", "direction")?,
        input_load: finite_bridge_param(ctx, "bidi_bridge", "input_load")?,
        strength: bridge_control_param(ctx, "bidi_bridge", "strength")?,
        smooth: bridge_control_param(ctx, "bidi_bridge", "smooth")?,
        in_low: finite_bridge_param(ctx, "bidi_bridge", "in_low")?,
        in_high: finite_bridge_param(ctx, "bidi_bridge", "in_high")?,
        out_low: finite_bridge_param(ctx, "bidi_bridge", "out_low")?,
        out_high: finite_bridge_param(ctx, "bidi_bridge", "out_high")?,
        drive_low: finite_bridge_param(ctx, "bidi_bridge", "drive_low")?,
        drive_high: finite_bridge_param(ctx, "bidi_bridge", "drive_high")?,
        r_stl: bridge_resistance_param(ctx, "bidi_bridge", "r_stl")?,
        r_sth: bridge_resistance_param(ctx, "bidi_bridge", "r_sth")?,
        r_low: bridge_resistance_param(ctx, "bidi_bridge", "r_low")?,
        r_high: bridge_resistance_param(ctx, "bidi_bridge", "r_high")?,
        t_rise: bridge_timing_param(ctx, "bidi_bridge", "t_rise")?,
        t_fall: bridge_timing_param(ctx, "bidi_bridge", "t_fall")?,
        rise_delay: bridge_timing_param(ctx, "bidi_bridge", "rise_delay")?,
        fall_delay: bridge_timing_param(ctx, "bidi_bridge", "fall_delay")?,
    })
}

fn bidi_state_layout_error(width: usize) -> CmError {
    CmError::InvalidPortConnection(format!("bidi_bridge vector width {width} is too large"))
}

fn bidi_state_layout(width: usize) -> CmResult<BidiStateLayout> {
    let current_base = width
        .checked_mul(BIDI_STATE_CURRENT_BASE_OFFSET)
        .ok_or_else(|| bidi_state_layout_error(width))?;
    let drive_state_base = width
        .checked_mul(BIDI_STATE_DRIVE_STATE_BASE_OFFSET)
        .ok_or_else(|| bidi_state_layout_error(width))?;
    let drive_strength_base = width
        .checked_mul(BIDI_STATE_DRIVE_STRENGTH_BASE_OFFSET)
        .ok_or_else(|| bidi_state_layout_error(width))?;
    let state_count = width
        .checked_mul(BIDI_STATE_DRIVE_STRENGTH_BASE_OFFSET + 1)
        .ok_or_else(|| bidi_state_layout_error(width))?;
    let strength_base = width;
    let int_state_count = width
        .checked_mul(BIDI_INT_OUTPUT_STRENGTH_BASE_OFFSET + 1)
        .ok_or_else(|| bidi_state_layout_error(width))?;

    Ok(BidiStateLayout {
        current_base,
        drive_state_base,
        drive_strength_base,
        state_count,
        strength_base,
        int_state_count,
    })
}

#[cfg(test)]
fn bidi_state_base(width: usize) -> usize {
    BIDI_STATE_CURRENT_BASE_OFFSET * width
}

#[cfg(test)]
fn bidi_drive_state_base(width: usize) -> usize {
    BIDI_STATE_DRIVE_STATE_BASE_OFFSET * width
}

#[cfg(test)]
fn bidi_drive_strength_base(width: usize) -> usize {
    BIDI_STATE_DRIVE_STRENGTH_BASE_OFFSET * width
}

fn bidi_direction(params: BidiParams, dir: &[DigitalValue], index: usize) -> BidiDirection {
    match params.direction {
        0 => BidiDirection::Dac,
        1 => BidiDirection::Adc,
        _ => match dir.get(index).and_then(DigitalValue::to_bool) {
            Some(false) => BidiDirection::Dac,
            Some(true) => BidiDirection::Adc,
            None => BidiDirection::Bidirectional,
        },
    }
}

fn bidi_default_effective_direction(
    input: DigitalValue,
    own_state: DigitalState,
    own_strength: DigitalStrength,
) -> BidiDirection {
    if matches!(
        input.strength,
        DigitalStrength::HighZ | DigitalStrength::Undetermined
    ) {
        return BidiDirection::Adc;
    }

    if own_strength == DigitalStrength::HighZ {
        return BidiDirection::Dac;
    }

    if input.state.logic_level() == own_state.logic_level() && input.strength == own_strength {
        BidiDirection::Adc
    } else {
        BidiDirection::Dac
    }
}

fn bidi_adc_state(input: Value, previous: DigitalState, params: BidiParams) -> DigitalState {
    if params.in_high < params.in_low {
        if input > params.in_low {
            DigitalState::One
        } else if input < params.in_high {
            DigitalState::Zero
        } else {
            previous
        }
    } else if input < params.in_low {
        DigitalState::Zero
    } else if input > params.in_high {
        DigitalState::One
    } else {
        DigitalState::Unknown
    }
}

fn bidi_digital_delay(state: DigitalState, params: BidiParams) -> Value {
    if state.is_high() {
        params.rise_delay
    } else if state.is_low() {
        params.fall_delay
    } else {
        params.rise_delay.min(params.fall_delay)
    }
}

fn bidi_analog_transition_breakpoint(
    event_time: Value,
    drive: DigitalValue,
    params: BidiParams,
) -> Option<Value> {
    let transition = if drive.state.is_low() {
        params.t_fall
    } else if drive.state.is_high() {
        params.t_rise
    } else {
        params.t_rise.min(params.t_fall)
    };
    let breakpoint = event_time + transition * 1.0001;
    breakpoint.is_finite().then_some(breakpoint)
}

fn bidi_unknown_target_svoc(drive: DigitalValue, params: BidiParams) -> Value {
    match drive.strength {
        DigitalStrength::Strong => {
            if params.drive_high > params.drive_low {
                1.0
            } else if params.drive_low > params.drive_high {
                0.0
            } else {
                0.5
            }
        }
        DigitalStrength::Resistive | DigitalStrength::Undetermined => {
            params.r_low / (params.r_low + params.r_high)
        }
        DigitalStrength::HighZ => 0.5,
    }
}

fn bidi_target_svoc(drive: DigitalValue, params: BidiParams) -> Value {
    if drive.state.is_low() {
        0.0
    } else if drive.state.is_high() {
        1.0
    } else {
        bidi_unknown_target_svoc(drive, params)
    }
}

fn bidi_advance_svoc(prev: Value, drive: DigitalValue, dt: Value, params: BidiParams) -> Value {
    if drive.strength == DigitalStrength::HighZ {
        return 0.5;
    }

    let target = bidi_target_svoc(drive, params);
    if !(dt.is_finite() && dt > 0.0) {
        return prev;
    }
    if target > prev {
        (prev + dt / params.t_rise).min(target)
    } else if target < prev {
        (prev - dt / params.t_fall).max(target)
    } else {
        prev
    }
}

fn bidi_previous_drive(ctx: &CmContext, index: usize, layout: BidiStateLayout) -> DigitalValue {
    let state =
        digital_state_from_code(ctx.state_prev(layout.drive_state_base + index).round() as i64);
    let strength = digital_strength_from_code(
        ctx.state_prev(layout.drive_strength_base + index).round() as i64,
    );
    DigitalValue::new(state, strength)
}

fn bidi_analog_step(ctx: &CmContext) -> Value {
    let step_start = ctx.time_prev;
    let step_end = ctx.time;
    if step_end > step_start {
        step_end - step_start
    } else {
        ctx.timestep.max(0.0)
    }
}

fn bidi_analog_segments(
    ctx: &CmContext,
    index: usize,
    drive: DigitalValue,
    layout: BidiStateLayout,
    event_time: Option<Value>,
) -> BidiAnalogSegments {
    let step = bidi_analog_step(ctx);
    let Some(event_time) = event_time else {
        return BidiAnalogSegments::one(BidiAnalogSegment {
            drive,
            interval: step,
        });
    };
    let previous_drive = bidi_previous_drive(ctx, index, layout);
    let step_start = ctx.time_prev;
    let step_end = ctx.time;
    let iota = step.abs() * 1.0e-6;

    if step_end - event_time < iota {
        BidiAnalogSegments::one(BidiAnalogSegment {
            drive: previous_drive,
            interval: step,
        })
    } else if event_time - step_start < iota {
        BidiAnalogSegments::one(BidiAnalogSegment {
            drive,
            interval: step,
        })
    } else if event_time > step_start && event_time < step_end {
        BidiAnalogSegments::two(
            BidiAnalogSegment {
                drive: previous_drive,
                interval: (event_time - step_start).max(0.0),
            },
            BidiAnalogSegment {
                drive,
                interval: (step_end - event_time).max(0.0),
            },
        )
    } else {
        BidiAnalogSegments::one(BidiAnalogSegment {
            drive,
            interval: step,
        })
    }
}

/// The drive's place between its two levels, and the voltage it stands for.
fn bidi_open_circuit_voltage(svoc: Value, params: BidiParams) -> (Value, Value) {
    let mut scaled_voc = svoc.clamp(0.0, 1.0);
    if params.smooth > 0 {
        scaled_voc = smooth_discontinuity(scaled_voc, 0.0, 0.0, 1.0, 1.0).0;
    }
    (
        scaled_voc,
        params.out_low + (params.out_high - params.out_low) * scaled_voc,
    )
}

fn bidi_current_target(
    voltage: Value,
    drive: DigitalValue,
    svoc: Value,
    params: BidiParams,
) -> (Value, Value, Value) {
    let (scaled_voc, voc) = bidi_open_circuit_voltage(svoc, params);
    let mut max_high = params.drive_high * (scaled_voc - BIDI_OFF_HIGH) / (1.0 - BIDI_OFF_HIGH);
    if max_high < 0.0 {
        max_high = 0.0;
    }
    if params.smooth > 1 && params.drive_high > 0.0 {
        max_high = smooth_discontinuity(max_high, 0.0, 0.0, params.drive_high, params.drive_high).0;
    }
    let mut max_low = params.drive_low * (BIDI_OFF_LOW - scaled_voc) / BIDI_OFF_LOW;
    if max_low < 0.0 {
        max_low = 0.0;
    }
    if params.smooth > 1 && params.drive_low > 0.0 {
        max_low = smooth_discontinuity(max_low, 0.0, 0.0, params.drive_low, params.drive_low).0;
    }

    let (mut target, mut partial, range) = match drive.strength {
        DigitalStrength::Strong => {
            let g_low = 1.0 / params.r_stl;
            let g_high = 1.0 / params.r_sth;
            let (target, partial) = if drive.state.is_low() {
                ((voltage - voc) * g_low, g_low)
            } else if drive.state.is_high() {
                ((voltage - voc) * g_high, g_high)
            } else {
                let partial = g_low + g_high;
                ((voltage - voc) * partial, partial)
            };
            (target, partial, params.drive_high + params.drive_low)
        }
        DigitalStrength::Resistive | DigitalStrength::Undetermined => {
            let g_low = 1.0 / params.r_low;
            let g_high = 1.0 / params.r_high;
            let (target, partial) = if drive.state.is_low() {
                if voltage < voc {
                    (0.0, 0.0)
                } else {
                    ((voltage - voc) * g_low, g_low)
                }
            } else if drive.state.is_high() {
                if voltage > voc {
                    (0.0, 0.0)
                } else {
                    ((voltage - voc) * g_high, g_high)
                }
            } else {
                let (parts, [lower_rail, upper_rail]) = bidi_resistive_unknown_parts(voc, params);
                if voltage < lower_rail {
                    parts[0].at(voltage)
                } else if voltage >= upper_rail {
                    parts[2].at(voltage)
                } else {
                    parts[1].at(voltage)
                }
            };
            (
                target,
                partial,
                bidi_resistive_unknown_range(params.out_low, g_low, params.out_high, g_high),
            )
        }
        DigitalStrength::HighZ => (0.0, 0.0, params.drive_high.max(params.drive_low)),
    };

    if drive.strength == DigitalStrength::Strong {
        if target > max_low {
            target = max_low;
            partial = 0.0;
        } else if target < -max_high {
            target = -max_high;
            partial = 0.0;
        }
    }

    (target, partial, range)
}

/// The three straight parts of an unknown resistive drive, the lowest first,
/// and the two rails at which they meet.
fn bidi_resistive_unknown_parts(voc: Value, params: BidiParams) -> ([BidiLine; 3], [Value; 2]) {
    let low = (params.out_low, 1.0 / params.r_low);
    let high = (params.out_high, 1.0 / params.r_high);
    let ((lower_rail, lower_conductance), (upper_rail, upper_conductance)) =
        if params.out_low <= params.out_high {
            (low, high)
        } else {
            (high, low)
        };
    let part = |zero, conductance| BidiLine { zero, conductance };
    (
        [
            part(upper_rail, upper_conductance),
            part(voc, lower_conductance + upper_conductance),
            part(lower_rail, lower_conductance),
        ],
        [lower_rail, upper_rail],
    )
}

/// The straight part of `drive` that `current` lies on, which is the one the
/// node crosses when the current moves away from `current` in either
/// direction. A released output has none: its current only decays.
fn bidi_line_through(
    current: Value,
    drive: DigitalValue,
    svoc: Value,
    params: BidiParams,
) -> Option<BidiLine> {
    let (_, voc) = bidi_open_circuit_voltage(svoc, params);
    let (r_low, r_high) = match drive.strength {
        DigitalStrength::Strong => (params.r_stl, params.r_sth),
        DigitalStrength::Resistive | DigitalStrength::Undetermined => (params.r_low, params.r_high),
        DigitalStrength::HighZ => return None,
    };
    let conductance = if drive.state.is_low() {
        1.0 / r_low
    } else if drive.state.is_high() {
        1.0 / r_high
    } else if drive.strength == DigitalStrength::Strong {
        1.0 / r_low + 1.0 / r_high
    } else {
        let (parts, [lower_rail, upper_rail]) = bidi_resistive_unknown_parts(voc, params);
        return Some(if current < parts[0].at(lower_rail).0 {
            parts[0]
        } else if current >= parts[2].at(upper_rail).0 {
            parts[2]
        } else {
            parts[1]
        });
    };
    Some(BidiLine {
        zero: voc,
        conductance,
    })
}

fn bidi_resistive_unknown_range(
    out_low: Value,
    low_conductance: Value,
    out_high: Value,
    high_conductance: Value,
) -> Value {
    out_low.abs() * low_conductance + out_high.abs() * high_conductance
}

fn bidi_advance_current(
    current: Value,
    current_partial: Value,
    target: Value,
    target_partial: Value,
    interval: Value,
    range: Value,
    params: BidiParams,
) -> (Value, Value) {
    if !(interval.is_finite() && interval > 0.0) {
        return (current, current_partial);
    }

    let delta = target - current;
    if delta.abs() <= 1.0e-18 {
        return (target, target_partial);
    }
    let Some(transition_time) = bidi_current_transition_time(current, target, range, params) else {
        return (current, current_partial);
    };
    if transition_time > interval && transition_time.is_finite() {
        // `transition_time` is proportional to `abs(delta)`, so the
        // slew-limited increment has constant magnitude while the sign of
        // `delta` is unchanged. Its voltage derivative is therefore the
        // derivative of the segment's starting current, not the derivative
        // of the as-yet-unreached target.
        (
            current + delta * interval / transition_time,
            current_partial,
        )
    } else {
        (target, target_partial)
    }
}

fn bidi_current_transition_time(
    current: Value,
    target: Value,
    range: Value,
    params: BidiParams,
) -> Option<Value> {
    if !(range.is_finite() && range.abs() > 0.0) {
        return None;
    }

    let delta = target - current;
    if delta.abs() <= 1.0e-18 {
        return None;
    }

    let transition_time = (delta
        * if delta > 0.0 {
            params.t_rise
        } else {
            params.t_fall
        }
        / range)
        .abs();
    (transition_time.is_finite() && transition_time > 0.0).then_some(transition_time)
}

fn bidi_drive_current(
    ctx: &CmContext,
    index: usize,
    voltage: Value,
    drive: DigitalValue,
    params: BidiParams,
    layout: BidiStateLayout,
    event_time: Option<Value>,
) -> BidiAnalogDrive {
    // The initial transient point must solve the initialized digital state.
    // There is no elapsed interval over which to slew the allocator's default
    // midpoint/current. Acceptance then seeds the history used by later steps.
    if !ctx.is_transient() || ctx.time == 0.0 {
        let svoc = bidi_target_svoc(drive, params);
        let (current, partial, _) = bidi_current_target(voltage, drive, svoc, params);
        return BidiAnalogDrive {
            current,
            partial,
            line: (current, partial),
            svoc,
        };
    }

    let mut svoc = ctx.state_prev(BIDI_STATE_SVOC_BASE + index).clamp(0.0, 1.0);
    let mut current = ctx.state_prev(layout.current_base + index);
    if !current.is_finite() {
        current = 0.0;
    }
    let mut partial = 0.0;
    let mut line = None;
    let segments = bidi_analog_segments(ctx, index, drive, layout, event_time);
    for segment in segments.iter() {
        let start = current;
        svoc = bidi_advance_svoc(svoc, segment.drive, segment.interval, params);
        let (target, target_partial, range) =
            bidi_current_target(voltage, segment.drive, svoc, params);
        (current, partial) = bidi_advance_current(
            current,
            partial,
            target,
            target_partial,
            segment.interval,
            range,
            params,
        );
        // Without a slope the current is held: at the edge of what its rate
        // allows, or at the most the drive can carry.
        line = (partial == 0.0)
            .then(|| bidi_line_through(start, segment.drive, svoc, params))
            .flatten();
    }

    BidiAnalogDrive {
        current,
        partial,
        line: line.map_or((current, partial), |line| line.at(voltage)),
        svoc,
    }
}

/// The output shape a DAC bridge ramps between: the two rail voltages and the
/// two edge times.
#[derive(Clone, Copy)]
struct DacBridgeRamp {
    out_low: Value,
    out_high: Value,
    t_rise: Value,
    t_fall: Value,
}

/// The output of a transition that started from `start_value` at `start_time`
/// towards `target`, read at `time`.
///
/// A transition starts AT its own instant: at `time <= start_time` the output is
/// still `start_value`, the left limit, whatever the edge rate. That is the one
/// rule every digital-to-analog path keeps — ngspice-46's `dac_bridge` holds
/// "the previous input value in force for the whole step" when the analog point
/// is the input change itself (`cfunc.mod`, `T(0) - i_changed < iota`), and
/// Verilog-AMS `transition()` starts its output moving at the input change. A
/// zero rise time is the case it decides: the analog solution at the edge is
/// computed with the drive from before it, and the output is at its target from
/// the first instant after it, so the edge is a discontinuity the step leaving
/// it restarts from rather than a level the step arriving at it is integrated
/// against.
fn dac_bridge_ramp_value(
    time: Value,
    start_time: Value,
    start_value: Value,
    target: Value,
    ramp: DacBridgeRamp,
) -> Value {
    let DacBridgeRamp {
        out_low,
        out_high,
        t_rise,
        t_fall,
    } = ramp;
    if time <= start_time {
        return start_value;
    }
    // ngspice's signed-slope branches collapse reversed output ranges to the target.
    if out_low > out_high {
        return target;
    }
    let elapsed = time - start_time;
    let span = (out_high - out_low).abs();
    if (target - start_value).abs() < 1e-12 || span <= 1e-12 {
        target
    } else {
        let duration = dac_bridge_transition_duration(
            start_value,
            target,
            DacBridgeRamp {
                out_low,
                out_high,
                t_rise,
                t_fall,
            },
        );
        let slope = span / duration;
        if !slope.is_finite() || slope <= 0.0 {
            return target;
        }
        let delta = slope * elapsed;
        if target > start_value {
            (start_value + delta).min(target)
        } else {
            (start_value - delta).max(target)
        }
    }
}

fn dac_bridge_transition_duration(start_value: Value, target: Value, ramp: DacBridgeRamp) -> Value {
    let DacBridgeRamp {
        out_low,
        out_high,
        t_rise,
        t_fall,
    } = ramp;
    if (target - out_high).abs() <= 1e-12 {
        t_rise
    } else if (target - out_low).abs() <= 1e-12 {
        t_fall
    } else if target > start_value {
        t_rise
    } else {
        t_fall
    }
}

/// Where a transition reaches its target, which the stepper lands on as a
/// breakpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DacBridgeCompletion {
    /// The end of a ramp that takes time.
    Ramp(Value),
    /// The end of a zero-duration edge's realization
    /// ([`CmContext::request_edge_completion`]).
    Edge(Value),
}

/// When a transition that started at `start_time` reaches its target.
///
/// A transition with no duration — the built-in mixed D/A converter's default
/// edge — is a step at its own instant, and that instant is a timepoint whose
/// drive is the left limit ([`dac_bridge_ramp_value`]). The new level is
/// therefore first solved at whichever point comes next. Left to the stepper,
/// that is the restart step after the edge's breakpoint, a tenth of the step
/// before it, which put a buck controller's PWM edges 1 to 2.5 ns late. So a
/// step completes [`OFFICIAL_BRIDGE_TIMING_MIN`] after its instant, the
/// shortest edge the bridge law admits, and that point is the breakpoint.
fn dac_bridge_completion_time(
    start_time: Value,
    start_value: Value,
    target: Value,
    ramp: DacBridgeRamp,
) -> Option<DacBridgeCompletion> {
    let DacBridgeRamp {
        out_low,
        out_high,
        t_rise,
        t_fall,
    } = ramp;
    let span = (out_high - out_low).abs();
    if (target - start_value).abs() <= 1e-12 || span <= 1e-12 {
        return None;
    }

    let duration = dac_bridge_transition_duration(
        start_value,
        target,
        DacBridgeRamp {
            out_low,
            out_high,
            t_rise,
            t_fall,
        },
    );
    let slope = span / duration;
    if slope > 0.0 && slope.is_finite() {
        Some(DacBridgeCompletion::Ramp(
            start_time + (target - start_value).abs() / slope,
        ))
    } else if duration == 0.0 {
        Some(DacBridgeCompletion::Edge(
            start_time + OFFICIAL_BRIDGE_TIMING_MIN,
        ))
    } else {
        None
    }
}

pub(super) fn bridge_vector_width(ctx: &CmContext, model_name: &str) -> CmResult<usize> {
    let in_width = ctx.port_width("in");
    let out_width = ctx.port_width("out");
    if in_width == 0 || out_width == 0 {
        return Err(CmError::InvalidPortConnection(format!(
            "{model_name} requires non-empty input and output vectors"
        )));
    }
    if in_width != out_width {
        return Err(CmError::InvalidPortConnection(format!(
            "{model_name} input vector width {in_width} does not match output vector width {out_width}"
        )));
    }
    Ok(in_width)
}

/// How a stock bridge pairs its two vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BridgeShape {
    /// Element `i` of one converts element `i` of the other.
    Elementwise(usize),
    /// ngspice's multi-bit form: one analog element against a word of this
    /// many bits, the first of them the most significant.
    MultiBit(usize),
}

/// The shape of a stock bridge whose analog vector is `analog` and whose
/// digital vector is `word`: equal widths pair element by element, and one
/// analog element against several bits is ngspice-47's multi-bit converter
/// (`icm/digital/adc_bridge/cfunc.mod` and `dac_bridge/cfunc.mod`).
fn stock_bridge_shape(
    ctx: &CmContext,
    model_name: &str,
    analog: &str,
    word: &str,
) -> CmResult<BridgeShape> {
    let bits = ctx.port_width(word);
    if ctx.port_width(analog) == 1 && bits > 1 {
        return Ok(BridgeShape::MultiBit(bits));
    }
    bridge_vector_width(ctx, model_name).map(BridgeShape::Elementwise)
}

/// Whether a bridge with `analog` and `word` ports takes ngspice 47's
/// multi-bit form: one analog node against a word of two or more bits.
fn multi_bit_word(ctx: &CmContext, analog: &str, word: &str) -> bool {
    ctx.port_width(analog) == 1 && ctx.port_width(word) > 1
}

/// The multi-bit `adc_bridge`'s reading of its parameters.
#[derive(Clone, Copy)]
struct MultiBitAdcReading {
    in_low: Value,
    in_high: Value,
    rise_delay: Value,
    fall_delay: Value,
}

/// ngspice-47's multi-bit `adc_bridge`: the input's fraction of
/// `[in_low, in_high]` read by successive halving, the first output the
/// most significant bit. That truncates to whole-LSB bins and clamps at both
/// ends, all zeros below `in_low` and all ones from `in_high` up, with no
/// over-range output. The bits follow the input continuously, each dated at
/// the timepoint that first reads it, after its rise or fall delay.
fn evaluate_multi_bit_adc_bridge(ctx: &mut CmContext, bits: usize) -> CmResult<()> {
    let MultiBitAdcReading {
        in_low,
        in_high,
        rise_delay,
        fall_delay,
    } = ctx.prepared(|ctx| {
        Ok(MultiBitAdcReading {
            in_low: finite_bridge_param(ctx, "adc_bridge", "in_low")?,
            in_high: finite_bridge_param(ctx, "adc_bridge", "in_high")?,
            rise_delay: bridge_timing_param(ctx, "adc_bridge", "rise_delay")?,
            fall_delay: bridge_timing_param(ctx, "adc_bridge", "fall_delay")?,
        })
    })?;
    if ctx.evaluation_phase() == EvaluationPhase::RollbackableProbe {
        return Ok(());
    }
    let mut fraction = (analog_vector_input_value(ctx, "in", 0) - in_low) / (in_high - in_low);
    for bit in 0..bits {
        let on = fraction >= 0.5;
        let state = i64::from(on);
        let previous = ctx.int_state(bit);
        if state != previous {
            let delay =
                adc_bridge_delay_for_transition(ctx.time, previous, state, rise_delay, fall_delay);
            let value = if on {
                DigitalValue::one()
            } else {
                DigitalValue::zero()
            };
            ctx.set_output_digital_vector_element("out", bit, value, delay);
            ctx.set_int_state(bit, state);
        }
        if on {
            fraction -= 0.5;
        }
        fraction *= 2.0;
    }
    Ok(())
}

/// The level of a multi-bit `dac_bridge`'s word as a fraction of its span,
/// the first input the most significant bit: ngspice-47's `get_out_val`,
/// where an unknown bit counts half its weight.
fn multi_bit_dac_fraction(bits: impl DoubleEndedIterator<Item = DigitalValue>) -> Value {
    bits.rev().fold(0.0, |fraction, bit| {
        let weight = if bit.state.is_high() {
            0.5
        } else if bit.state.is_low() {
            0.0
        } else {
            0.25
        };
        fraction / 2.0 + weight
    })
}

/// The multi-bit `dac_bridge`'s reading of its parameters.
#[derive(Clone, Copy)]
struct MultiBitDacReading {
    ramp: DacBridgeRamp,
    /// The level of a word of unknown bits, where the output starts.
    unknown: Value,
}

fn multi_bit_dac_reading(ctx: &CmContext, bits: usize) -> CmResult<MultiBitDacReading> {
    ctx.prepared(|ctx| {
        let out_low = finite_bridge_param(ctx, "dac_bridge", "out_low")?;
        let out_high = finite_bridge_param(ctx, "dac_bridge", "out_high")?;
        let unknown = multi_bit_dac_fraction((0..bits).map(|_| DigitalValue::unknown()));
        Ok(MultiBitDacReading {
            ramp: DacBridgeRamp {
                out_low,
                out_high,
                t_rise: bridge_timing_param(ctx, "dac_bridge", "t_rise")?,
                t_fall: bridge_timing_param(ctx, "dac_bridge", "t_fall")?,
            },
            unknown: out_low + unknown * (out_high - out_low),
        })
    })
}

/// ngspice-47's multi-bit `dac_bridge`: one output at
/// `out_low + fraction * (out_high - out_low)` of its word
/// ([`multi_bit_dac_fraction`]), slewing to each new level at the full span
/// per `t_rise` rising and per `t_fall` falling, from the instant the word
/// changed, as the single-bit ramp does.
fn evaluate_multi_bit_dac_bridge(ctx: &mut CmContext, bits: usize) -> CmResult<()> {
    let MultiBitDacReading { ramp, unknown } = multi_bit_dac_reading(ctx, bits)?;
    let commit_outputs = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
    let fraction =
        multi_bit_dac_fraction((0..bits).map(|bit| digital_vector_input_value(ctx, "in", bit)));
    let target = ramp.out_low + fraction * (ramp.out_high - ramp.out_low);
    let drive = dac_bridge_drive_toward(ctx, 0, ramp, unknown, target, |ctx| {
        (0..bits)
            .filter_map(|bit| ctx.input_digital_vector_event_time("in", bit))
            .reduce(Value::max)
    });
    publish_dac_bridge_drive(ctx, 0, 0, drive, ramp, commit_outputs, |level| level)
}

pub(super) fn analog_vector_input_value(ctx: &CmContext, name: &str, index: usize) -> Value {
    ctx.input_analog_vector_values(name)
        .and_then(|inputs| inputs.get(index))
        .map(|input| input.value)
        .unwrap_or(0.0)
}

pub(super) fn digital_vector_input_value(
    ctx: &CmContext,
    name: &str,
    index: usize,
) -> DigitalValue {
    ctx.input_digital_vector_values(name)
        .and_then(|inputs| inputs.get(index).copied())
        .unwrap_or_default()
}

fn dac_bridge_state_layout_error(width: usize) -> CmError {
    CmError::InvalidPortConnection(format!("dac_bridge vector width {width} is too large"))
}

fn dac_bridge_state_layout(width: usize) -> CmResult<DacBridgeStateLayout> {
    let state_count = width
        .checked_mul(DAC_BRIDGE_STATE_STRIDE)
        .ok_or_else(|| dac_bridge_state_layout_error(width))?;
    Ok(DacBridgeStateLayout { state_count })
}

#[cfg(test)]
fn dac_bridge_state_base(index: usize) -> usize {
    index * DAC_BRIDGE_STATE_STRIDE
}

fn dac_bridge_out_undef(ctx: &CmContext, out_low: Value, out_high: Value) -> CmResult<Value> {
    if ctx.param_was_provided("out_low")
        && ctx.param_was_provided("out_high")
        && !ctx.param_was_provided("out_undef")
    {
        Ok(out_low + (out_high - out_low) / 2.0)
    } else {
        finite_bridge_param(ctx, "dac_bridge", "out_undef")
    }
}

impl CodeModel for DacBridge {
    /// A multi-bit form's word has its MSB first, as ngspice 47 writes it.
    fn digital_word(&self, ctx: &CmContext, port: &str) -> Option<crate::xspice::DigitalWord> {
        Some(crate::xspice::DigitalWord {
            label: port.to_owned(),
            msb_first: port == "in" && multi_bit_word(ctx, "out", "in"),
            coding: crate::xspice::WordCoding::Unstated,
        })
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    /// A transient probe sets every output element from the accepted ramp
    /// state and its inputs; the ramp state and the completion breakpoint are
    /// written only outside a probe (see `evaluate_dac_bridge`).
    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "dac_bridge"
    }

    fn description(&self) -> &str {
        "Digital to analog converter"
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::vector_input("in", PortType::Digital)
                    .with_description("Digital input vector"),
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
                    is_vector: true,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: "Analog output vector".to_string(),
                },
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("out_low", 0.0),
                ParamSpec::real("out_high", 1.0),
                ParamSpec::real("out_undef", 0.5),
                ParamSpec::real("input_load", 1.0e-12),
                ParamSpec::real("t_rise", 1e-9)
                    .with_description("Rise time, clamped to official lower limit"),
                ParamSpec::real("t_fall", 1e-9)
                    .with_description("Fall time, clamped to official lower limit"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let (width, undef) = match stock_bridge_shape(ctx, "dac_bridge", "out", "in")? {
            BridgeShape::Elementwise(width) => {
                let out_low = finite_bridge_param(ctx, "dac_bridge", "out_low")?;
                let out_high = finite_bridge_param(ctx, "dac_bridge", "out_high")?;
                (width, dac_bridge_out_undef(ctx, out_low, out_high)?)
            }
            BridgeShape::MultiBit(bits) => (1, multi_bit_dac_reading(ctx, bits)?.unknown),
        };
        let layout = dac_bridge_state_layout(width)?;
        ctx.allocate_states(layout.state_count);
        for index in 0..width {
            let base = layout.state_base(index);
            ctx.set_initial_state(base, undef);
            ctx.set_initial_state(base + 1, undef);
            ctx.set_initial_state(base + 2, 0.0);
            ctx.set_initial_state(base + 3, undef);
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        match stock_bridge_shape(ctx, "dac_bridge", "out", "in")? {
            BridgeShape::Elementwise(_) => evaluate_stock_dac_bridge(ctx, None),
            BridgeShape::MultiBit(bits) => evaluate_multi_bit_dac_bridge(ctx, bits),
        }
    }

    fn unknown_outputs(&self, ctx: &CmContext) -> Vec<UnknownOutput> {
        dac_bridge_unknown_outputs(ctx, None)
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }
}

/// The XSPICE auto-bridge's supply-tracking A/D converter: `adc_bridge`'s law,
/// with `in_low`/`in_high` fractions of the voltage its `sup` port reads.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct TrackingAdcBridge;

impl CodeModel for TrackingAdcBridge {
    fn checkpoint_support(&self, ctx: &CmContext) -> XspiceCheckpointSupport {
        AdcBridge.checkpoint_support(ctx)
    }
    fn small_signal_descriptor(&self, ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        AdcBridge.small_signal_descriptor(ctx)
    }
    fn probe_writes_only_outputs(&self) -> bool {
        AdcBridge.probe_writes_only_outputs()
    }
    fn name(&self) -> &str {
        "__rspice_tracking_adc"
    }
    fn decides_by_located_crossing(&self) -> bool {
        true
    }
    fn description(&self) -> &str {
        "Analog to digital converter tracking a supply net"
    }
    fn ports(&self) -> &[PortSpec] {
        static PORTS: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        PORTS.get_or_init(|| with_supply_port(AdcBridge.ports()))
    }
    fn parameters(&self) -> &[ParamSpec] {
        AdcBridge.parameters()
    }
    fn analog_input_thresholds(
        &self,
        ctx: &CmContext,
    ) -> CmResult<Vec<crate::xspice::AnalogInputThreshold>> {
        tracking_input_thresholds(
            ctx,
            true,
            crate::xspice::AnalogThresholdBehavior::UnknownBand,
        )
    }
    fn analog_threshold_input(
        &self,
        ctx: &CmContext,
        _port: &str,
        _element: usize,
        input: Value,
    ) -> Value {
        tracking_threshold_input(ctx, true, input)
    }
    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        AdcBridge.init(ctx)
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let supply = tracked_supply(ctx);
        evaluate_stock_adc_bridge(ctx, Some(supply))
    }
}

/// The XSPICE auto-bridge's supply-tracking D/A converter: `dac_bridge`'s
/// ideal source and ramp, with `out_low`/`out_high`/`out_undef` fractions of
/// the voltage its `sup` port reads.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct TrackingDacBridge;

impl CodeModel for TrackingDacBridge {
    fn checkpoint_support(&self, ctx: &CmContext) -> XspiceCheckpointSupport {
        DacBridge.checkpoint_support(ctx)
    }
    fn small_signal_descriptor(&self, ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        DacBridge.small_signal_descriptor(ctx)
    }
    fn probe_writes_only_outputs(&self) -> bool {
        DacBridge.probe_writes_only_outputs()
    }
    fn name(&self) -> &str {
        "__rspice_tracking_dac"
    }
    fn description(&self) -> &str {
        "Digital to analog converter tracking a supply net"
    }
    fn ports(&self) -> &[PortSpec] {
        static PORTS: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        PORTS.get_or_init(|| with_supply_port(DacBridge.ports()))
    }
    fn parameters(&self) -> &[ParamSpec] {
        DacBridge.parameters()
    }
    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        DacBridge.init(ctx)
    }
    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let supply = tracked_supply(ctx);
        evaluate_stock_dac_bridge(ctx, Some(supply))
    }
    fn unknown_outputs(&self, ctx: &CmContext) -> Vec<UnknownOutput> {
        dac_bridge_unknown_outputs(ctx, Some(tracked_supply(ctx)))
    }
    /// The supply partial of the output level `fraction·V(sup)`: the fraction
    /// (the level tracks the supply, so a held 1 has gain 1 from it).
    fn output_vector_input_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        output_index: usize,
    ) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out") {
            return Vec::new();
        }
        let Ok(StockDacReading {
            width,
            ramp,
            out_undef,
        }) = stock_dac_reading(ctx)
        else {
            return Vec::new();
        };
        let Ok(layout) = dac_bridge_state_layout(width) else {
            return Vec::new();
        };
        if output_index >= width {
            return Vec::new();
        }
        let fraction = dac_bridge_drive(ctx, output_index, layout, ramp, out_undef).v_out;
        vec![("sup".to_string(), fraction)]
    }
    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        DacBridge.excludes_output_from_transient_voltage_lte(output_port)
    }
}

/// The stock `dac_bridge`'s reading of its width and ramp, read once per
/// instance ([`CmContext::prepared`]).
#[derive(Clone, Copy)]
struct StockDacReading {
    width: usize,
    ramp: DacBridgeRamp,
    out_undef: Value,
}

fn stock_dac_reading(ctx: &CmContext) -> CmResult<StockDacReading> {
    ctx.prepared(|ctx| {
        let width = bridge_vector_width(ctx, "dac_bridge")?;
        let out_low = finite_bridge_param(ctx, "dac_bridge", "out_low")?;
        let out_high = finite_bridge_param(ctx, "dac_bridge", "out_high")?;
        let out_undef = dac_bridge_out_undef(ctx, out_low, out_high)?;
        let t_rise = bridge_timing_param(ctx, "dac_bridge", "t_rise")?;
        let t_fall = bridge_timing_param(ctx, "dac_bridge", "t_fall")?;
        Ok(StockDacReading {
            width,
            ramp: DacBridgeRamp {
                out_low,
                out_high,
                t_rise,
                t_fall,
            },
            out_undef,
        })
    })
}

fn evaluate_stock_dac_bridge(ctx: &mut CmContext, supply: Option<Value>) -> CmResult<()> {
    let StockDacReading {
        width,
        ramp,
        out_undef,
    } = stock_dac_reading(ctx)?;
    evaluate_dac_bridge(ctx, width, ramp, out_undef, supply)
}

/// The elements of a stock `dac_bridge` whose input is x, each at
/// `out_undef`; with `supply` the levels are fractions of it. A word with an
/// x bit has one output, at the level its x bits count for.
fn dac_bridge_unknown_outputs(ctx: &CmContext, supply: Option<Value>) -> Vec<UnknownOutput> {
    let unknown = |index: usize| {
        let input = digital_vector_input_value(ctx, "in", index);
        !input.state.is_high()
            && !input.state.is_low()
            && !matches!(input.strength, DigitalStrength::HighZ)
    };
    let from_start = |index: usize| {
        ctx.input_digital_vector_event_time("in", index)
            .is_none_or(|time| time <= 0.0)
    };
    match stock_bridge_shape(ctx, "dac_bridge", "out", "in") {
        Ok(BridgeShape::Elementwise(width)) => {
            let Ok(reading) = stock_dac_reading(ctx) else {
                return Vec::new();
            };
            (0..width)
                .filter(|&index| unknown(index))
                .map(|index| UnknownOutput {
                    element: index,
                    level: reading.out_undef * supply.unwrap_or(1.0),
                    from_start: from_start(index),
                })
                .collect()
        }
        Ok(BridgeShape::MultiBit(bits)) => {
            let Ok(MultiBitDacReading { ramp, .. }) = multi_bit_dac_reading(ctx, bits) else {
                return Vec::new();
            };
            if !(0..bits).any(unknown) {
                return Vec::new();
            }
            let fraction = multi_bit_dac_fraction(
                (0..bits).map(|bit| digital_vector_input_value(ctx, "in", bit)),
            );
            vec![UnknownOutput {
                element: 0,
                level: ramp.out_low + fraction * (ramp.out_high - ramp.out_low),
                from_start: (0..bits).filter(|&bit| unknown(bit)).all(from_start),
            }]
        }
        Err(_) => Vec::new(),
    }
}

/// One D/A element's drive at the present evaluation: the level it outputs
/// and the transition that level is on. A pure read of the context, so the
/// Jacobian of a supply-tracking converter can ask for the level it scales
/// without re-running the evaluation that commits it.
#[derive(Clone, Copy)]
struct DacBridgeDrive {
    v_out: Value,
    target: Value,
    start_time: Value,
    start_value: Value,
}

fn dac_bridge_drive(
    ctx: &CmContext,
    index: usize,
    layout: DacBridgeStateLayout,
    ramp: DacBridgeRamp,
    out_undef: Value,
) -> DacBridgeDrive {
    let DacBridgeRamp {
        out_low, out_high, ..
    } = ramp;
    let d_in = digital_vector_input_value(ctx, "in", index);
    let v_target = if d_in.state.is_high() {
        out_high
    } else if d_in.state.is_low() {
        out_low
    } else {
        out_undef
    };
    dac_bridge_drive_toward(
        ctx,
        layout.state_base(index),
        ramp,
        out_undef,
        v_target,
        |ctx| ctx.input_digital_vector_event_time("in", index),
    )
}

/// The drive of the D/A output whose ramp state starts at `base`, heading
/// for `v_target` since `event_time` (asked only when the target moved).
/// `initial` is the level the state starts at before any evaluation.
fn dac_bridge_drive_toward(
    ctx: &CmContext,
    base: usize,
    ramp: DacBridgeRamp,
    initial: Value,
    v_target: Value,
    event_time: impl FnOnce(&CmContext) -> Option<Value>,
) -> DacBridgeDrive {
    let out_undef = initial;
    if !ctx.is_transient() {
        return DacBridgeDrive {
            v_out: v_target,
            target: v_target,
            start_time: ctx.time,
            start_value: v_target,
        };
    }

    {
        let accepted_target = ctx.state_prev(base + 1);
        let accepted_start_time = ctx.state_prev(base + 2);
        let accepted_start_value = ctx.state_prev(base + 3);
        let initial_uncommitted_state = accepted_start_time == 0.0
            && (accepted_start_value - out_undef).abs() <= 1e-12
            && (accepted_target - out_undef).abs() <= 1e-12;
        let first_transient_point = ctx.time == 0.0;

        let (transition_target, transition_start_time, transition_start_value) =
            if first_transient_point {
                (v_target, ctx.time, v_target)
            } else if (v_target - accepted_target).abs() > 1e-12 {
                let event_time = event_time(ctx);
                if initial_uncommitted_state && event_time.is_none_or(|time| time <= 0.0) {
                    (v_target, ctx.time, v_target)
                } else {
                    let event_time = event_time.unwrap_or(ctx.time);
                    let start_value = dac_bridge_ramp_value(
                        event_time,
                        accepted_start_time,
                        accepted_start_value,
                        accepted_target,
                        ramp,
                    );
                    (v_target, event_time, start_value)
                }
            } else {
                (accepted_target, accepted_start_time, accepted_start_value)
            };

        let v_out = dac_bridge_ramp_value(
            ctx.time,
            transition_start_time,
            transition_start_value,
            transition_target,
            ramp,
        );

        let v_out = if first_transient_point {
            v_target
        } else {
            v_out
        };

        DacBridgeDrive {
            v_out,
            target: transition_target,
            start_time: transition_start_time,
            start_value: transition_start_value,
        }
    }
}

/// `supply` is a supply-tracking converter's present supply voltage: the ramp
/// and its state are then in fractions of the supply, and the output is that
/// fraction of it. `None` is a converter whose levels are volts.
fn evaluate_dac_bridge(
    ctx: &mut CmContext,
    width: usize,
    ramp: DacBridgeRamp,
    out_undef: Value,
    supply: Option<Value>,
) -> CmResult<()> {
    let commit_outputs = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
    let layout = dac_bridge_state_layout(width)?;
    let level = |v_out: Value| supply.map_or(v_out, |supply| v_out * supply);

    for index in 0..width {
        let drive = dac_bridge_drive(ctx, index, layout, ramp, out_undef);
        publish_dac_bridge_drive(
            ctx,
            layout.state_base(index),
            index,
            drive,
            ramp,
            commit_outputs,
            level,
        )?;
    }

    Ok(())
}

/// Drive output element `index` from `drive`, keeping its ramp state at
/// `base` and landing the stepper on the ramp's end, outside a probe.
/// `level` turns the ramp's value into the output's.
fn publish_dac_bridge_drive(
    ctx: &mut CmContext,
    base: usize,
    index: usize,
    drive: DacBridgeDrive,
    ramp: DacBridgeRamp,
    commit_outputs: bool,
    level: impl Fn(Value) -> Value,
) -> CmResult<()> {
    let DacBridgeDrive {
        v_out,
        target: transition_target,
        start_time: transition_start_time,
        start_value: transition_start_value,
    } = drive;
    if !ctx.is_transient() {
        ctx.set_state(base, v_out);
        ctx.set_state(base + 1, v_out);
        ctx.set_state(base + 2, ctx.time);
        ctx.set_state(base + 3, v_out);
        ctx.set_output_vector_element("out", index, level(v_out))?;
        return Ok(());
    }

    if commit_outputs {
        match dac_bridge_completion_time(
            transition_start_time,
            transition_start_value,
            transition_target,
            ramp,
        ) {
            Some(DacBridgeCompletion::Ramp(time)) if ctx.is_ahead(time) => {
                ctx.request_breakpoint(time);
            }
            Some(DacBridgeCompletion::Edge(time)) if ctx.is_ahead(time) => {
                ctx.request_edge_completion(time);
            }
            _ => {}
        }
    }

    if commit_outputs {
        ctx.set_state(base, v_out);
        ctx.set_state(base + 1, transition_target);
        ctx.set_state(base + 2, transition_start_time);
        ctx.set_state(base + 3, transition_start_value);
    }
    ctx.set_output_vector_element("out", index, level(v_out))?;
    Ok(())
}

impl CodeModel for BidiBridge {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    fn name(&self) -> &str {
        "bidi_bridge"
    }

    fn description(&self) -> &str {
        "Bidirectional digital/analog node bridge"
    }

    fn limits_output_rate(&self) -> bool {
        true
    }

    fn ports(&self) -> &[PortSpec] {
        bidi_ports()
    }

    fn parameters(&self) -> &[ParamSpec] {
        bidi_parameters()
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let width = ctx.port_width("a");
        if width == 0 {
            return Err(CmError::InvalidPortConnection(
                "bidi_bridge requires at least one analog/digital bit".to_string(),
            ));
        }
        if ctx.port_width("d") != width {
            return Err(CmError::InvalidPortConnection(format!(
                "bidi_bridge analog vector width {} does not match digital vector width {}",
                width,
                ctx.port_width("d")
            )));
        }

        let params = bidi_params(ctx)?;
        let _input_load = params.input_load;

        let layout = bidi_state_layout(width)?;
        ctx.allocate_states(layout.state_count);
        ctx.allocate_int_states(layout.int_state_count);
        for index in 0..width {
            ctx.set_initial_state(BIDI_STATE_SVOC_BASE + index, 0.5);
            ctx.set_initial_state(layout.current_base + index, 0.0);
            ctx.set_initial_state(
                layout.drive_state_base + index,
                digital_state_code(DigitalState::Unknown) as Value,
            );
            ctx.set_initial_state(
                layout.drive_strength_base + index,
                digital_strength_code(DigitalStrength::HighZ) as Value,
            );
            ctx.set_int_state(
                BIDI_INT_OUTPUT_STATE_BASE + index,
                BIDI_UNINITIALIZED_STATE_CODE,
            );
            ctx.set_int_state(
                layout.strength_base + index,
                digital_strength_code(DigitalStrength::HighZ),
            );
        }
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let width = ctx.port_width("a");
        if ctx.port_width("d") != width {
            return Err(CmError::InvalidPortConnection(format!(
                "bidi_bridge analog vector width {} does not match digital vector width {}",
                width,
                ctx.port_width("d")
            )));
        }

        let params = bidi_params(ctx)?;
        let output_strength = digital_strength_from_param(params.strength);
        let layout = bidi_state_layout(width)?;
        let commit_outputs = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;

        for index in 0..width {
            let voltage = analog_vector_input_value(ctx, "a", index);
            let direction_request = bidi_direction(
                params,
                ctx.input_digital_vector_values("dir").unwrap_or(&[]),
                index,
            );
            let old_state_code = ctx.int_state(BIDI_INT_OUTPUT_STATE_BASE + index);
            let old_state = if old_state_code == BIDI_UNINITIALIZED_STATE_CODE {
                DigitalState::Unknown
            } else {
                digital_state_from_code(old_state_code)
            };
            let old_strength =
                digital_strength_from_code(ctx.int_state(layout.strength_base + index));
            let digital_input = digital_vector_input_value(ctx, "d", index);
            let others = (direction_request == BidiDirection::Bidirectional)
                .then(|| ctx.other_digital_drivers("d", index))
                .flatten();
            let drive_time = others
                .map(|(_, time)| time)
                .or_else(|| ctx.input_digital_vector_event_time("d", index));
            // ngspice's bidirectional bridge is both converters at once: its
            // digital side always follows the analog input, and its analog side
            // follows the node with its own output replaced by high impedance
            // (`cm_probe_node`), which is high impedance when nothing else
            // drives it. Standalone model callers without a circuit-provided
            // observer read the node instead, released when it carries only
            // this bridge's own executed output.
            let drive = match direction_request {
                BidiDirection::Dac => digital_input,
                BidiDirection::Adc => DigitalValue::high_z(),
                BidiDirection::Bidirectional => others.map_or_else(
                    || {
                        let own = ctx
                            .committed_digital_output("d", index)
                            .unwrap_or_else(|| DigitalValue::new(old_state, old_strength));
                        match bidi_default_effective_direction(
                            digital_input,
                            own.state,
                            own.strength,
                        ) {
                            BidiDirection::Adc => DigitalValue::high_z(),
                            _ => digital_input,
                        }
                    },
                    |(value, _)| value,
                ),
            };
            // An operating point posts each output at once, as ngspice's
            // event load does outside a transient; the delays start with it.
            let output_delay = |delay: Value| {
                if ctx.is_dc_operating_point() {
                    0.0
                } else {
                    delay
                }
            };

            if direction_request == BidiDirection::Dac {
                if commit_outputs && old_strength != DigitalStrength::HighZ {
                    ctx.set_output_digital_vector_element(
                        "d",
                        index,
                        DigitalValue::high_z(),
                        output_delay(params.rise_delay.max(params.fall_delay)),
                    );
                    ctx.set_int_state(
                        BIDI_INT_OUTPUT_STATE_BASE + index,
                        digital_state_code(DigitalState::HighZ),
                    );
                    ctx.set_int_state(
                        layout.strength_base + index,
                        digital_strength_code(DigitalStrength::HighZ),
                    );
                }
            } else {
                let new_state = bidi_adc_state(voltage, old_state, params);
                if commit_outputs && (new_state != old_state || old_strength != output_strength) {
                    ctx.set_output_digital_vector_element(
                        "d",
                        index,
                        digital_value_with_strength(new_state, output_strength),
                        output_delay(bidi_digital_delay(new_state, params)),
                    );
                    ctx.set_int_state(
                        BIDI_INT_OUTPUT_STATE_BASE + index,
                        digital_state_code(new_state),
                    );
                    ctx.set_int_state(
                        layout.strength_base + index,
                        digital_strength_code(output_strength),
                    );
                }
            }

            let analog_drive =
                bidi_drive_current(ctx, index, voltage, drive, params, layout, drive_time);
            if commit_outputs
                && direction_request != BidiDirection::Adc
                && let Some(event_time) = drive_time
                && let Some(completion_time) =
                    bidi_analog_transition_breakpoint(event_time, drive, params)
                && ctx.is_ahead(completion_time)
            {
                ctx.request_breakpoint(completion_time);
            }
            let pair = ctx.port_vector_node_pair("a", index).unwrap_or((0, 0));
            let (current, partial) = ctx.rate_limited_tangent(
                index,
                (analog_drive.current, analog_drive.partial),
                analog_drive.line,
            );
            stamp_pair_conductance(ctx, pair, partial);
            if !ctx.is_ac() {
                let equivalent = current - partial * voltage;
                stamp_pair_current_rhs(ctx, pair, equivalent);
            }

            if commit_outputs {
                ctx.set_state(BIDI_STATE_SVOC_BASE + index, analog_drive.svoc);
                ctx.set_state(layout.current_base + index, analog_drive.current);
                ctx.set_state(
                    layout.drive_state_base + index,
                    digital_state_code(drive.state) as Value,
                );
                ctx.set_state(
                    layout.drive_strength_base + index,
                    digital_strength_code(drive.strength) as Value,
                );
            }
            ctx.set_output_vector_element_with_partial(
                "a",
                index,
                analog_drive.current,
                analog_drive.partial,
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xspice::context::{AnalogValue, InputValue};
    use crate::xspice::{AnalysisType, CallType, EvaluationPhase, ParamType};

    #[test]
    fn adc_bridge_metadata_matches_ngspice46_interface() {
        let ports = AdcBridge.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["in", "out"]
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
                PortType::VoltageName,
            ]
        );
        assert!(ports[0].is_vector);
        assert!(!ports[0].null_allowed);
        assert_eq!(ports[1].direction, PortDirection::Out);
        assert_eq!(ports[1].default_type, PortType::Digital);
        assert!(ports[1].is_vector);
        assert!(!ports[1].null_allowed);

        let params = AdcBridge.parameters();
        assert_eq!(
            params
                .iter()
                .map(|param| (param.name.as_str(), &param.param_type, param.default))
                .collect::<Vec<_>>(),
            vec![
                ("in_low", &ParamType::Real, 0.1),
                ("in_high", &ParamType::Real, 0.9),
                ("rise_delay", &ParamType::Real, 1.0e-9),
                ("fall_delay", &ParamType::Real, 1.0e-9),
            ]
        );
    }

    #[test]
    fn dac_bridge_metadata_matches_ngspice46_interface() {
        let ports = DacBridge.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["in", "out"]
        );
        assert_eq!(ports[0].direction, PortDirection::In);
        assert_eq!(ports[0].default_type, PortType::Digital);
        assert!(ports[0].is_vector);
        assert!(!ports[0].null_allowed);
        assert_eq!(ports[1].direction, PortDirection::Out);
        assert_eq!(ports[1].default_type, PortType::Voltage);
        assert_eq!(
            ports[1].allowed_types,
            vec![
                PortType::Voltage,
                PortType::DifferentialVoltage,
                PortType::Current,
                PortType::DifferentialCurrent,
            ]
        );
        assert!(ports[1].is_vector);
        assert!(!ports[1].null_allowed);

        let params = DacBridge.parameters();
        assert_eq!(
            params
                .iter()
                .map(|param| (param.name.as_str(), &param.param_type, param.default))
                .collect::<Vec<_>>(),
            vec![
                ("out_low", &ParamType::Real, 0.0),
                ("out_high", &ParamType::Real, 1.0),
                ("out_undef", &ParamType::Real, 0.5),
                ("input_load", &ParamType::Real, 1.0e-12),
                ("t_rise", &ParamType::Real, 1.0e-9),
                ("t_fall", &ParamType::Real, 1.0e-9),
            ]
        );
    }

    #[test]
    fn bidi_bridge_metadata_matches_ngspice46_interface() {
        let ports = BidiBridge.ports();
        assert_eq!(
            ports
                .iter()
                .map(|port| port.name.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "d", "dir"]
        );
        assert_eq!(ports[0].direction, PortDirection::InOut);
        assert_eq!(ports[0].default_type, PortType::Conductance);
        assert_eq!(
            ports[0].allowed_types,
            vec![PortType::Conductance, PortType::DifferentialConductance]
        );
        assert!(ports[0].is_vector);
        assert!(!ports[0].null_allowed);
        assert_eq!(ports[0].vector_min_len, Some(1));
        assert_eq!(ports[1].direction, PortDirection::InOut);
        assert_eq!(ports[1].default_type, PortType::Digital);
        assert!(ports[1].is_vector);
        assert!(!ports[1].null_allowed);
        assert_eq!(ports[1].vector_min_len, Some(1));
        assert_eq!(ports[2].direction, PortDirection::In);
        assert_eq!(ports[2].default_type, PortType::Digital);
        assert!(ports[2].is_vector);
        assert!(ports[2].null_allowed);
        assert_eq!(ports[2].vector_min_len, None);

        let params = BidiBridge.parameters();
        assert_eq!(
            params
                .iter()
                .map(|param| (param.name.as_str(), &param.param_type, param.default))
                .collect::<Vec<_>>(),
            vec![
                ("direction", &ParamType::Integer, 2.0),
                ("input_load", &ParamType::Real, 1.0e-12),
                ("strength", &ParamType::Integer, 0.0),
                ("smooth", &ParamType::Integer, 0.0),
                ("in_low", &ParamType::Real, 0.1),
                ("in_high", &ParamType::Real, 0.9),
                ("out_low", &ParamType::Real, 0.0),
                ("out_high", &ParamType::Real, 3.3),
                ("drive_low", &ParamType::Real, 0.02),
                ("drive_high", &ParamType::Real, 0.02),
                ("r_stl", &ParamType::Real, 20.0),
                ("r_sth", &ParamType::Real, 20.0),
                ("r_low", &ParamType::Real, 10_000.0),
                ("r_high", &ParamType::Real, 10_000.0),
                ("t_rise", &ParamType::Real, 1.0e-9),
                ("t_fall", &ParamType::Real, 1.0e-9),
                ("rise_delay", &ParamType::Real, 1.0e-9),
                ("fall_delay", &ParamType::Real, 1.0e-9),
            ]
        );
    }

    #[test]
    fn adc_bridge_does_not_commit_rollbackable_probe_crossing() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("in_low", 0.1);
        ctx.set_param("in_high", 0.9);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.init_output_vector("out", PortType::Digital, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.timestep = 1.0e-9;

        AdcBridge.init(&mut ctx).expect("adc_bridge initializes");

        ctx.time = 0.0;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AdcBridge
            .evaluate(&mut ctx)
            .expect("records initial low state");
        ctx.take_pending_events();

        ctx.time = 0.5e-9;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(1.0)]));
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        AdcBridge
            .evaluate(&mut ctx)
            .expect("probes high threshold crossing");
        assert!(
            ctx.take_pending_events().is_empty(),
            "rollbackable adc_bridge probe must not queue a digital event"
        );
        assert_eq!(
            ctx.int_state(0),
            0,
            "rollbackable adc_bridge probe must not advance remembered threshold state"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        AdcBridge
            .evaluate(&mut ctx)
            .expect("commits accepted high crossing");
        let events = ctx.take_pending_events();
        assert_eq!(events.len(), 1, "accepted crossing should emit one event");
        assert_eq!(events[0].start_index, 0);
        assert_eq!(events[0].values[0].state, DigitalState::One);
        assert_eq!(ctx.int_state(0), 1);
    }

    #[test]
    fn adc_bridge_inverted_thresholds_match_ngspice_low_first_overlap() {
        assert_eq!(adc_bridge_state(1.2, -1, 0.9, 0.1), 1);
        assert_eq!(adc_bridge_state(-0.2, -1, 0.9, 0.1), 0);
        assert_eq!(adc_bridge_state(0.5, 1, 0.9, 0.1), 0);
        assert_eq!(adc_bridge_state(0.5, 0, 0.9, 0.1), 0);
        assert_eq!(adc_bridge_state(0.5, ADC_UNINITIALIZED_STATE, 0.9, 0.1), 0);
    }

    #[test]
    fn adc_bridge_initial_unknown_region_queues_unknown_event() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("in_low", 0.1);
        ctx.set_param("in_high", 0.9);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.init_output_vector("out", PortType::Digital, 1);
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.5)]));
        ctx.time = 0.0;

        AdcBridge.init(&mut ctx).expect("adc_bridge initializes");
        AdcBridge
            .evaluate(&mut ctx)
            .expect("evaluates initial unknown region");

        let events = ctx.take_pending_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delay, 0.0);
        assert_eq!(events[0].values[0], DigitalValue::unknown());
        assert_eq!(ctx.int_state(0), -1);
    }

    #[test]
    fn adc_bridge_uses_accepted_time_for_falling_unknown_region() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("in_low", 0.1);
        ctx.set_param("in_high", 0.9);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.init_output_vector("out", PortType::Digital, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);

        AdcBridge.init(&mut ctx).expect("adc_bridge initializes");

        ctx.time = 0.0;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(1.0)]));
        AdcBridge.evaluate(&mut ctx).expect("records initial high");
        ctx.take_pending_events();
        ctx.advance_state();

        ctx.time = 1.0e-9;
        ctx.timestep = 1.0e-9;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(1.0)]));
        AdcBridge
            .evaluate(&mut ctx)
            .expect("records first accepted transient sample");
        ctx.advance_state();

        ctx.time = 5.0e-9;
        ctx.timestep = 4.0e-9;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.7)]));
        AdcBridge
            .evaluate(&mut ctx)
            .expect("handles high-to-unknown threshold crossing");

        let events = ctx.take_pending_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].values[0], DigitalValue::unknown());
        let expected_delay = 1.0e-9;
        assert!(
            (events[0].delay - expected_delay).abs() <= 1.0e-21,
            "ngspice schedules falling ADC region changes from the accepted event time, got {}",
            events[0].delay
        );
    }

    /// A crossing the coupled run's root located on the input, handed to a
    /// landing whose sample has crossed, decides the converter in the
    /// crossing's direction on and past it, and the event is dated at the
    /// crossing, as a Verilog-AMS `cross()` event occurs at the located
    /// crossing (VAMS-LRM 2.4 5.10.3.1). The sample alone decides the same
    /// state, but ngspice-46's law dates it at the landing
    /// (icm/digital/adc_bridge/cfunc.mod:217-257), a solver floor late here.
    #[cfg(feature = "veriloga")]
    #[test]
    fn adc_bridge_dates_a_located_crossing_at_the_crossing() {
        let crossing = 1.0e-6 + 1.0e-9;
        for (from, to, beyond) in [
            (0.0, DigitalState::One, 0.5 + 6.8e-14),
            (1.0, DigitalState::Zero, 0.5 - 6.8e-14),
        ] {
            let mut ctx = CmContext::new();
            ctx.set_port_width("in", 1);
            ctx.set_port_width("out", 1);
            ctx.set_param("in_low", 0.5);
            ctx.set_param("in_high", 0.5);
            ctx.set_param("rise_delay", 1.0e-9);
            ctx.set_param("fall_delay", 1.0e-9);
            ctx.init_output_vector("out", PortType::Digital, 1);
            ctx.analysis = AnalysisType::Transient;
            ctx.call_type = CallType::TransientAnalysis;
            ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
            AdcBridge.init(&mut ctx).expect("adc_bridge initializes");
            for time in [0.0, 1.0e-9] {
                ctx.time = time;
                ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(from)]));
                AdcBridge.evaluate(&mut ctx).expect("records the held side");
                ctx.take_pending_events();
                ctx.advance_state();
            }
            ctx.set_input(
                "in",
                InputValue::AnalogVector(vec![AnalogValue::new(beyond)]),
            );
            let located = crate::xspice::LocatedCrossing {
                time: crossing,
                state: to,
                threshold: 0.5,
            };
            let landed = |time: f64, located: Option<crate::xspice::LocatedCrossing>| {
                let mut ctx = ctx.clone();
                ctx.time = time;
                ctx.timestep = time - 1.0e-9;
                ctx.set_located_crossing("in", 0, 0, located, 0.0);
                AdcBridge.evaluate(&mut ctx).expect("evaluates the landing");
                ctx.take_pending_events()
                    .into_iter()
                    .map(|event| (event.values[0], time + event.delay))
                    .collect::<Vec<_>>()
            };
            let expected = if to == DigitalState::One {
                DigitalValue::one()
            } else {
                DigitalValue::zero()
            };
            assert_eq!(
                landed(crossing, Some(located)),
                [(expected, crossing + 1.0e-9)],
                "a landing on the crossing decides it as crossed"
            );
            let past = crossing + 1.0e-18;
            for (located, dated, why) in [
                (None, past, "the sample alone dates the edge at the landing"),
                (Some(located), crossing, "the crossing dates the edge"),
            ] {
                let decided = landed(past, located);
                assert_eq!(decided.len(), 1, "{why}: {decided:?}");
                assert_eq!(decided[0].0, expected, "{why}");
                assert!(
                    (decided[0].1 - (dated + 1.0e-9)).abs() <= f64::EPSILON * crossing,
                    "{why}, plus the delay: {:.17e}",
                    decided[0].1
                );
            }
        }
    }

    #[test]
    fn adc_bridge_uses_accepted_time_for_rising_unknown_region() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("in_low", 0.1);
        ctx.set_param("in_high", 0.9);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.init_output_vector("out", PortType::Digital, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);

        AdcBridge.init(&mut ctx).expect("adc_bridge initializes");

        ctx.time = 0.0;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        AdcBridge.evaluate(&mut ctx).expect("records initial low");
        ctx.take_pending_events();
        ctx.advance_state();

        ctx.time = 1.0e-9;
        ctx.timestep = 1.0e-9;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        AdcBridge
            .evaluate(&mut ctx)
            .expect("records first accepted transient sample");
        ctx.advance_state();

        ctx.time = 5.0e-9;
        ctx.timestep = 4.0e-9;
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.5)]));
        AdcBridge
            .evaluate(&mut ctx)
            .expect("handles low-to-unknown threshold crossing");

        let events = ctx.take_pending_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].values[0], DigitalValue::unknown());
        let expected_delay = 1.0e-9;
        assert!(
            (events[0].delay - expected_delay).abs() <= 1.0e-21,
            "ngspice schedules rising ADC region changes from the accepted event time, got {}",
            events[0].delay
        );
    }

    #[test]
    fn adc_bridge_rejects_nonfinite_thresholds() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("in_low", f64::NAN);
        ctx.set_param("in_high", 0.9);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.init_output_vector("out", PortType::Digital, 1);
        ctx.set_input("in", InputValue::AnalogVector(vec![AnalogValue::new(0.5)]));

        AdcBridge.init(&mut ctx).expect("adc_bridge initializes");
        let err = AdcBridge
            .evaluate(&mut ctx)
            .expect_err("adc_bridge must reject nonfinite thresholds");
        let message = err.to_string();

        assert!(
            message.contains("adc_bridge parameter must be finite"),
            "adc_bridge error should explain nonfinite threshold, got {message}"
        );
    }

    #[test]
    fn dac_bridge_rollbackable_probe_does_not_commit_ramp_state_or_breakpoints() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("out_low", 0.0);
        ctx.set_param("out_high", 1.0);
        ctx.set_param("out_undef", 0.5);
        ctx.set_param("input_load", 1.0e-12);
        ctx.set_param("t_rise", 1.0e-9);
        ctx.set_param("t_fall", 1.0e-9);
        ctx.init_output_vector("out", PortType::Voltage, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.timestep = 1.0e-9;

        DacBridge.init(&mut ctx).expect("dac_bridge initializes");

        ctx.time = 0.0;
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::zero()]));
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        DacBridge
            .evaluate(&mut ctx)
            .expect("records initial low ramp state");
        ctx.advance_state();

        let base = dac_bridge_state_base(0);
        assert_eq!(ctx.state_prev(base), 0.0);
        assert_eq!(ctx.state_prev(base + 1), 0.0);
        assert_eq!(ctx.state_prev(base + 2), 0.0);
        assert_eq!(ctx.state_prev(base + 3), 0.0);

        ctx.time = 0.5e-9;
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_input_digital_vector_event_times("in", vec![Some(0.0)]);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        DacBridge
            .evaluate(&mut ctx)
            .expect("probes rising analog ramp");
        assert!(
            (ctx.output_vector("out")[0] - 0.5).abs() <= 1.0e-15,
            "rollbackable dac_bridge probe should still compute trial ramp output"
        );
        assert_eq!(
            ctx.state(base),
            0.0,
            "rollbackable dac_bridge probe must not advance current output state"
        );
        assert_eq!(
            ctx.state(base + 1),
            0.0,
            "rollbackable dac_bridge probe must not advance target state"
        );
        assert!(
            ctx.take_requested_breakpoints().is_empty(),
            "rollbackable dac_bridge probe must not schedule ramp completion breakpoints"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        DacBridge
            .evaluate(&mut ctx)
            .expect("commits accepted rising ramp");
        assert!((ctx.state(base) - 0.5).abs() <= 1.0e-15);
        assert_eq!(ctx.state(base + 1), 1.0);
        assert_eq!(ctx.state(base + 2), 0.0);
        assert_eq!(ctx.state(base + 3), 0.0);
        assert_eq!(ctx.take_requested_breakpoints(), vec![1.0e-9]);
    }

    #[test]
    fn dac_bridge_rejects_nonfinite_output_levels() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("out_low", 0.0);
        ctx.set_param("out_high", 1.0);
        ctx.set_param("out_undef", f64::NAN);

        let err = DacBridge
            .init(&mut ctx)
            .expect_err("dac_bridge must reject nonfinite output levels");
        let message = err.to_string();

        assert!(
            message.contains("dac_bridge parameter must be finite"),
            "dac_bridge error should explain nonfinite output level, got {message}"
        );
    }

    #[test]
    fn dac_bridge_steps_inverted_output_levels_like_ngspice() {
        let mut ctx = CmContext::new();
        ctx.set_port_width("in", 1);
        ctx.set_port_width("out", 1);
        ctx.set_param("out_low", 5.0);
        ctx.set_param("out_high", 0.0);
        ctx.set_param("out_undef", 2.5);
        ctx.set_param("input_load", 1.0e-12);
        ctx.set_param("t_rise", 1.0e-9);
        ctx.set_param("t_fall", 2.0e-9);
        ctx.init_output_vector("out", PortType::Voltage, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.timestep = 1.0e-9;

        DacBridge.init(&mut ctx).expect("dac_bridge initializes");

        ctx.time = 0.0;
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::zero()]));
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        DacBridge
            .evaluate(&mut ctx)
            .expect("records initial active-low zero level");
        ctx.advance_state();

        ctx.time = 0.25e-9;
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_input_digital_vector_event_times("in", vec![Some(0.0)]);
        DacBridge
            .evaluate(&mut ctx)
            .expect("ramps toward inverted one level");

        assert!(
            ctx.output_vector("out")[0].abs() <= 1.0e-15,
            "ngspice's signed DAC slope snaps inverted output ranges to the target"
        );
        assert_eq!(ctx.take_requested_breakpoints(), vec![1.0e-9]);
    }

    #[test]
    fn bidi_bridge_forced_adc_does_not_commit_rollbackable_probe_crossing() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("direction", 1.0);
        ctx.set_param("rise_delay", 1.0e-9);
        ctx.set_param("fall_delay", 1.0e-9);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::high_z()]));
        ctx.init_output_vector("d", PortType::Digital, 1);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.timestep = 1.0e-9;

        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        ctx.time = 0.0;
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        BidiBridge
            .evaluate(&mut ctx)
            .expect("records initial low state");
        ctx.take_pending_events();

        ctx.time = 0.5e-9;
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(1.0)]));
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        BidiBridge
            .evaluate(&mut ctx)
            .expect("probes high threshold crossing");
        assert!(
            ctx.take_pending_events().is_empty(),
            "rollbackable bidi_bridge ADC probe must not queue a digital event"
        );
        assert_eq!(
            ctx.int_state(BIDI_INT_OUTPUT_STATE_BASE),
            digital_state_code(DigitalState::Zero),
            "rollbackable bidi_bridge ADC probe must not advance remembered threshold state"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        BidiBridge
            .evaluate(&mut ctx)
            .expect("commits accepted high crossing");
        let events = ctx.take_pending_events();
        assert_eq!(events.len(), 1, "accepted crossing should emit one event");
        assert_eq!(events[0].start_index, 0);
        assert_eq!(events[0].values[0].state, DigitalState::One);
        assert_eq!(
            ctx.int_state(BIDI_INT_OUTPUT_STATE_BASE),
            digital_state_code(DigitalState::One)
        );
    }

    #[test]
    fn bidi_bridge_dac_rollbackable_probe_does_not_commit_analog_drive_state() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("direction", 0.0);
        ctx.set_param("drive_low", 0.0);
        ctx.set_param("drive_high", 0.2);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(0.475)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.time_prev = 0.0;
        ctx.time = 0.5e-9;
        ctx.timestep = 1.0e-9;
        ctx.set_input_digital_vector_event_times("d", vec![Some(0.25e-9)]);

        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        let width = 1;
        let current_base = bidi_state_base(width);
        let drive_state_base = bidi_drive_state_base(width);
        let drive_strength_base = bidi_drive_strength_base(width);
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        BidiBridge
            .evaluate(&mut ctx)
            .expect("probes DAC analog drive");
        assert!(
            ctx.output_vector("a")[0].is_finite(),
            "rollbackable bidi_bridge probe should still compute analog trial current"
        );
        assert_eq!(
            ctx.state(BIDI_STATE_SVOC_BASE),
            0.5,
            "rollbackable bidi_bridge probe must not advance normalized drive voltage"
        );
        assert_eq!(
            ctx.state(current_base),
            0.0,
            "rollbackable bidi_bridge probe must not advance output current state"
        );
        assert_eq!(
            ctx.state(drive_state_base),
            digital_state_code(DigitalState::Unknown) as Value,
            "rollbackable bidi_bridge probe must not advance previous drive state"
        );
        assert_eq!(
            ctx.state(drive_strength_base),
            digital_strength_code(DigitalStrength::HighZ) as Value,
            "rollbackable bidi_bridge probe must not advance previous drive strength"
        );
        assert!(
            ctx.take_requested_breakpoints().is_empty(),
            "rollbackable bidi_bridge probe must not schedule analog transition breakpoints"
        );

        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        BidiBridge
            .evaluate(&mut ctx)
            .expect("commits DAC analog drive");
        assert!((ctx.state(BIDI_STATE_SVOC_BASE) - 0.75).abs() <= 1.0e-15);
        assert!((ctx.state(current_base) + 0.05).abs() <= 1.0e-15);
        let breakpoints = ctx.take_requested_breakpoints();
        assert_eq!(breakpoints.len(), 1);
        assert!((breakpoints[0] - 1.2501e-9).abs() <= 1.0e-21);
        assert_eq!(
            ctx.state(drive_state_base),
            digital_state_code(DigitalState::One) as Value
        );
        assert_eq!(
            ctx.state(drive_strength_base),
            digital_strength_code(DigitalStrength::Strong) as Value
        );
    }

    #[test]
    fn bidi_bridge_high_z_drive_resets_svoc_like_ngspice() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("direction", 0.0);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::high_z()]));
        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        ctx.set_initial_state(BIDI_STATE_SVOC_BASE, 1.0);
        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.time_prev = 0.0;
        ctx.time = 0.1e-9;
        ctx.timestep = 0.1e-9;

        BidiBridge
            .evaluate(&mut ctx)
            .expect("bidi_bridge evaluates high-Z drive");

        assert_eq!(
            ctx.state(BIDI_STATE_SVOC_BASE),
            0.5,
            "ngspice resets bidi_bridge open-circuit voltage immediately for high-Z drive"
        );
    }

    #[test]
    fn bidi_bridge_strong_unknown_drive_prefers_stronger_limit() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        let drive = DigitalValue::new(DigitalState::Unknown, DigitalStrength::Strong);

        ctx.set_param("drive_high", 0.04);
        ctx.set_param("drive_low", 0.02);
        assert_eq!(
            bidi_target_svoc(drive, bidi_params(&ctx).expect("bidi params")),
            1.0
        );

        ctx.set_param("drive_high", 0.02);
        ctx.set_param("drive_low", 0.04);
        assert_eq!(
            bidi_target_svoc(drive, bidi_params(&ctx).expect("bidi params")),
            0.0
        );

        ctx.set_param("drive_high", 0.03);
        ctx.set_param("drive_low", 0.03);
        assert_eq!(
            bidi_target_svoc(drive, bidi_params(&ctx).expect("bidi params")),
            0.5
        );
    }

    #[test]
    fn bidi_bridge_rejects_nonfinite_drive_parameters() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("drive_low", f64::NAN);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);

        let err = BidiBridge
            .init(&mut ctx)
            .expect_err("bidi_bridge must reject nonfinite drive parameters");
        let message = err.to_string();

        assert!(
            message.contains("bidi_bridge parameter must be finite"),
            "bidi_bridge error should explain nonfinite drive parameter, got {message}"
        );
    }

    #[test]
    fn bidi_bridge_resistive_unknown_drive_orders_inverted_output_rails() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("out_low", 5.0);
        ctx.set_param("out_high", 0.0);
        ctx.set_param("r_low", 10_000.0);
        ctx.set_param("r_high", 20_000.0);
        let params = bidi_params(&ctx).expect("bidi params");
        let drive = DigitalValue::new(DigitalState::Unknown, DigitalStrength::Resistive);

        let (below_current, below_partial, _) = bidi_current_target(-1.0, drive, 0.5, params);
        assert!((below_current + 0.0006).abs() <= 1.0e-15);
        assert!((below_partial - 0.0001).abs() <= 1.0e-15);

        let (middle_current, middle_partial, _) = bidi_current_target(2.5, drive, 0.5, params);
        assert!(middle_current.abs() <= 1.0e-15);
        assert!((middle_partial - 0.00015).abs() <= 1.0e-15);

        let (above_current, above_partial, _) = bidi_current_target(6.0, drive, 0.5, params);
        assert!((above_current - 0.0003).abs() <= 1.0e-15);
        assert!((above_partial - 0.00005).abs() <= 1.0e-15);
    }

    #[test]
    fn bidi_bridge_resistive_unknown_range_handles_bipolar_rails() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("out_low", -5.0);
        ctx.set_param("out_high", 5.0);
        ctx.set_param("r_low", 10_000.0);
        ctx.set_param("r_high", 10_000.0);
        let params = bidi_params(&ctx).expect("bidi params");
        let drive = DigitalValue::new(DigitalState::Unknown, DigitalStrength::Resistive);

        let (_, _, range) = bidi_current_target(0.0, drive, 0.5, params);
        assert!((range - 0.001).abs() <= 1.0e-15);

        let (current, partial) =
            bidi_advance_current(0.0, 0.0, 0.001, 0.0001, 0.5e-9, range, params);
        assert!(
            (current - 0.0005).abs() <= 1.0e-15,
            "bipolar rails should not cancel the bidi_bridge current transition range"
        );
        assert_eq!(
            partial, 0.0,
            "a slew-limited current increment is independent of its unreached target"
        );

        let (settled_current, settled_partial) =
            bidi_advance_current(0.0, 0.0, 0.001, 0.0001, 2.0e-9, range, params);
        assert!((settled_current - 0.001).abs() <= 1.0e-15);
        assert!((settled_partial - 0.0001).abs() <= 1.0e-15);

        let (equal_current, equal_partial) =
            bidi_advance_current(0.001, 0.0, 0.001, 0.0001, 0.5e-9, range, params);
        assert!((equal_current - 0.001).abs() <= 1.0e-15);
        assert!((equal_partial - 0.0001).abs() <= 1.0e-15);
    }

    fn set_bidi_default_params(ctx: &mut CmContext, smooth: Value) {
        for (name, value) in [
            ("direction", 0.0),
            ("input_load", 1.0e-12),
            ("strength", 0.0),
            ("smooth", smooth),
            ("in_low", 0.1),
            ("in_high", 0.9),
            ("out_low", 0.0),
            ("out_high", 3.3),
            ("drive_low", 0.02),
            ("drive_high", 0.02),
            ("r_stl", 20.0),
            ("r_sth", 20.0),
            ("r_low", 10_000.0),
            ("r_high", 10_000.0),
            ("t_rise", 1.0e-9),
            ("t_fall", 1.0e-9),
            ("rise_delay", 1.0e-9),
            ("fall_delay", 1.0e-9),
        ] {
            ctx.set_param(name, value);
        }
    }

    fn bidi_output_current_for_smooth(smooth: Value) -> Value {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, smooth);
        ctx.set_param("t_fall", 0.1e-9);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(0.0)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::one()]));
        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.time = 0.35e-9;
        ctx.time_prev = 0.0;
        ctx.timestep = 1.0e-9;
        ctx.set_input_digital_vector_event_times("d", vec![Some(0.0)]);

        BidiBridge
            .evaluate(&mut ctx)
            .expect("bidi_bridge evaluates");
        ctx.output_vector("a")[0]
    }

    #[test]
    fn bidi_bridge_smooth_one_smooths_open_circuit_voltage_like_ngspice() {
        let raw_svoc = 0.85;
        let raw_expected = -0.02 * (raw_svoc - BIDI_OFF_HIGH) / (1.0 - BIDI_OFF_HIGH);
        let smooth_voc = -2.0 * raw_svoc * raw_svoc + 4.0 * raw_svoc - 1.0;
        let smooth_expected = -0.02 * (smooth_voc - BIDI_OFF_HIGH) / (1.0 - BIDI_OFF_HIGH);

        let raw_current = bidi_output_current_for_smooth(0.0);
        let smooth_current = bidi_output_current_for_smooth(1.0);

        assert!(
            (raw_current - raw_expected).abs() <= 1.0e-15,
            "unsmoothed strong-one current should match ngspice raw clamp, got {raw_current}"
        );
        assert!(
            (smooth_current - smooth_expected).abs() <= 1.0e-15,
            "smooth=1 should smooth normalized voc before current limiting, got {smooth_current}, expected {smooth_expected}"
        );
        assert!(
            smooth_current < raw_current,
            "smooth=1 should allow the stronger high-side clamp at svoc={raw_svoc}, raw={raw_current}, smooth={smooth_current}"
        );
    }

    #[test]
    fn bidi_bridge_dac_event_at_current_time_uses_previous_drive_like_ngspice() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("r_stl", 10.0);
        ctx.set_param("r_sth", 1000.0);
        ctx.set_param("drive_low", 100.0);
        ctx.set_param("drive_high", 100.0);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(2.0)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::zero()]));
        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        let width = 1;
        ctx.set_initial_state(BIDI_STATE_SVOC_BASE, 0.5);
        ctx.set_initial_state(
            bidi_drive_state_base(width),
            digital_state_code(DigitalState::One) as Value,
        );
        ctx.set_initial_state(
            bidi_drive_strength_base(width),
            digital_strength_code(DigitalStrength::Strong) as Value,
        );

        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.time_prev = 0.0;
        ctx.time = 1.0e-9;
        ctx.timestep = 1.0e-9;
        ctx.set_input_digital_vector_event_times("d", vec![Some(ctx.time)]);

        BidiBridge
            .evaluate(&mut ctx)
            .expect("bidi_bridge evaluates");

        let current = ctx.output_vector("a")[0];
        let expected = (2.0 - 3.3) / 1000.0;
        assert!(
            (ctx.state(BIDI_STATE_SVOC_BASE) - 1.0).abs() <= 1.0e-15,
            "event at T(0) should leave previous ONE drive active for the whole analog step"
        );
        assert!(
            (current - expected).abs() <= 1.0e-15,
            "ngspice uses the previous drive when the event is at T(0), got {current}, expected {expected}"
        );
    }

    #[test]
    fn bidi_bridge_mid_step_dac_event_advances_svoc_by_segment_interval() {
        let mut ctx = CmContext::new();
        set_bidi_default_params(&mut ctx, 0.0);
        ctx.set_param("r_stl", 10.0);
        ctx.set_param("r_sth", 1000.0);
        ctx.set_param("drive_low", 100.0);
        ctx.set_param("drive_high", 100.0);
        ctx.set_port_width("a", 1);
        ctx.set_port_width("d", 1);
        ctx.set_input("a", InputValue::AnalogVector(vec![AnalogValue::new(2.0)]));
        ctx.set_input("d", InputValue::DigitalVector(vec![DigitalValue::zero()]));
        BidiBridge.init(&mut ctx).expect("bidi_bridge initializes");

        let width = 1;
        ctx.set_initial_state(BIDI_STATE_SVOC_BASE, 0.5);
        ctx.set_initial_state(
            bidi_drive_state_base(width),
            digital_state_code(DigitalState::One) as Value,
        );
        ctx.set_initial_state(
            bidi_drive_strength_base(width),
            digital_strength_code(DigitalStrength::Strong) as Value,
        );

        ctx.analysis = AnalysisType::Transient;
        ctx.call_type = CallType::TransientAnalysis;
        ctx.time_prev = 0.0;
        ctx.time = 1.0e-9;
        ctx.timestep = 1.0e-9;
        ctx.set_input_digital_vector_event_times("d", vec![Some(0.75e-9)]);

        BidiBridge
            .evaluate(&mut ctx)
            .expect("bidi_bridge evaluates");

        assert!(
            (ctx.state(BIDI_STATE_SVOC_BASE) - 0.75).abs() <= 1.0e-15,
            "bidi_bridge should advance normalized open-circuit voltage by split event intervals, got {}",
            ctx.state(BIDI_STATE_SVOC_BASE)
        );
    }

    #[test]
    fn a_multi_bit_word_weighs_its_first_bit_most_and_an_unknown_bit_half() {
        let word = |bits: &[DigitalValue]| multi_bit_dac_fraction(bits.iter().copied());
        let (one, zero, unknown) = (
            DigitalValue::one(),
            DigitalValue::zero(),
            DigitalValue::unknown(),
        );
        assert_eq!(word(&[one, zero, zero]), 0.5);
        assert_eq!(word(&[zero, zero, one]), 0.125);
        assert_eq!(word(&[one, one, one]), 0.875);
        assert_eq!(word(&[unknown, zero, zero]), 0.25);
        assert_eq!(word(&[unknown, unknown, unknown]), 0.4375);
    }
}
