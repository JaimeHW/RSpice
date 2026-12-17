//! Multi-bit analog-to-digital and digital-to-analog converters.
//!
//! `adc` samples one analog input into an n-bit event-driven word and `dac`
//! turns an n-bit word into one analog output. The word is a digital vector
//! whose element `i` carries bit weight `2^i`: element 0 is the least
//! significant bit, as it is for `d_ram`'s address, so a deck lists the bits
//! LSB first and a schematic's pin `D0` is element 0.
//!
//! # The code law
//!
//! Both converters map the span `[low, high]` onto `2^n` codes of one LSB,
//! `(high - low) / 2^n`, each:
//!
//! - the reference is either two values (`vmin`, `vmax`) or two analog pins
//!   (`refp`, `refn`), in which case a single-ended input converts over
//!   `[V(refn), V(refp)]` and a differential one over `±(V(refp) - V(refn))`;
//! - `coding=binary` gives code 0 at `low`; `coding=twos_complement` gives
//!   the same bit pattern with the most significant bit inverted, so code 0
//!   sits at mid-span and `low` reads `-2^(n-1)`;
//! - `offset` and `gain_error` are endpoint errors in LSB: the ideal reading
//!   `r` (in LSB above `low`) becomes `r * (1 + gain_error / 2^n) + offset`.
//!
//! The A/D reading is rounded to the nearest code (`quantize=round`,
//! PSpice's ADC primitive: "the binary value of the nearest integer") or
//! truncated (`quantize=floor`, Xyce's `YADC` and ngspice's multi-bit
//! `adc_bridge`), then clamped, and `ovr` is high while the unclamped code
//! was outside `0..2^n-1`. The D/A output of code `c` is
//! `low + (high - low) * c / 2^n`, so the top code sits one LSB below
//! `high`, as PSpice's DAC primitive and ngspice's multi-bit `dac_bridge`
//! place it; an unknown input bit counts half its weight, which is PSpice's
//! "halfway between all X bits 1 and all X bits 0".
//!
//! # The D/A output
//!
//! `out` is a voltage unless it is connected as a current (`%i`, `%id`),
//! when the same level is a current in amperes, flowing from the port's
//! first node through the converter to its second, as a SPICE current
//! source's does: `%id(0 out)` drives it into `out`. An output resistance
//! is a resistor beside the converter, in series with a voltage output or
//! across a current one, so it keeps its thermal noise and its place in the
//! AC network.

use super::bridges::held_converter_descriptor;
use crate::Value;
use crate::xspice::{
    CmContext, CmError, CmResult, CodeModel, DigitalValue, EvaluationPhase, ParamSpec,
    PortDirection, PortSpec, PortType, XspiceCheckpointSupport, XspiceSmallSignalDescriptor,
};

/// The shortest delay an event-driven output takes, as every XSPICE digital
/// model clamps its delays.
const CONVERTER_DELAY_MIN: Value = 1.0e-12;

/// The widest word a converter takes: a code is held in an `i64` and the
/// arithmetic in an `f64`, whose 53-bit mantissa still resolves one LSB.
const CONVERTER_BITS_MAX: usize = 52;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Coding {
    Binary,
    TwosComplement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Quantize {
    Round,
    Floor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Rising,
    Falling,
}

fn invalid(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_string(),
        message: message.into(),
    }
}

fn finite_param(ctx: &CmContext, model: &str, name: &str) -> CmResult<Value> {
    let value = ctx.param(name);
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid(
            name,
            format!("{model} {name} must be finite, got {value}"),
        ))
    }
}

fn delay_param(ctx: &CmContext, model: &str, name: &str) -> CmResult<Value> {
    let value = finite_param(ctx, model, name)?;
    if value < 0.0 {
        return Err(invalid(
            name,
            format!("{model} {name} cannot be negative, got {value}"),
        ));
    }
    Ok(value)
}

fn coding_param(ctx: &CmContext, model: &str) -> CmResult<Coding> {
    match ctx.string_param("coding").unwrap_or("binary") {
        value if value.eq_ignore_ascii_case("binary") => Ok(Coding::Binary),
        value if value.eq_ignore_ascii_case("twos_complement") => Ok(Coding::TwosComplement),
        other => Err(invalid(
            "coding",
            format!("{model} coding is binary or twos_complement, got {other}"),
        )),
    }
}

fn edge_param(ctx: &CmContext, model: &str) -> CmResult<Edge> {
    match ctx.string_param("edge").unwrap_or("rising") {
        value if value.eq_ignore_ascii_case("rising") => Ok(Edge::Rising),
        value if value.eq_ignore_ascii_case("falling") => Ok(Edge::Falling),
        other => Err(invalid(
            "edge",
            format!("{model} edge is rising or falling, got {other}"),
        )),
    }
}

fn word_width(ctx: &CmContext, model: &str, port: &str) -> CmResult<usize> {
    let width = ctx.port_width(port);
    if width == 0 || width > CONVERTER_BITS_MAX {
        return Err(CmError::InvalidPortConnection(format!(
            "{model} takes 1 to {CONVERTER_BITS_MAX} bits on {port}, got {width}"
        )));
    }
    Ok(width)
}

/// `0` or `1` for a resolved level, `None` for an unknown one.
fn level(value: DigitalValue) -> Option<bool> {
    value.state.logic_level()
}

/// Whether a clock that read `previous` and now reads `now` made the edge.
fn is_edge(edge: Edge, previous: Option<bool>, now: Option<bool>) -> bool {
    match edge {
        Edge::Rising => previous == Some(false) && now == Some(true),
        Edge::Falling => previous == Some(true) && now == Some(false),
    }
}

fn level_code(value: Option<bool>) -> i64 {
    match value {
        Some(false) => 0,
        Some(true) => 1,
        None => -1,
    }
}

fn code_level(code: i64) -> Option<bool> {
    match code {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn bit_value(on: bool) -> DigitalValue {
    if on {
        DigitalValue::one()
    } else {
        DigitalValue::zero()
    }
}

/// The span a converter maps its codes over, from its reference pins when
/// both are connected and from `vmin`/`vmax` when neither is.
fn conversion_span(ctx: &CmContext, model: &str, differential: bool) -> CmResult<(Value, Value)> {
    match (ctx.input_analog("refp"), ctx.input_analog("refn")) {
        (Some(refp), Some(refn)) => {
            if differential {
                let full = refp - refn;
                Ok((-full, full))
            } else {
                Ok((refn, refp))
            }
        }
        (None, None) => Ok((
            finite_param(ctx, model, "vmin")?,
            finite_param(ctx, model, "vmax")?,
        )),
        _ => Err(CmError::InvalidPortConnection(format!(
            "{model} reads its reference from both refp and refn or from neither"
        ))),
    }
}

/// Static readings shared by both converters, read once per instance.
#[derive(Clone, Copy, Debug)]
struct Transfer {
    width: usize,
    coding: Coding,
    offset: Value,
    gain_error: Value,
}

impl Transfer {
    fn levels(self) -> Value {
        (1u64 << self.width) as Value
    }

    fn msb(self) -> i64 {
        1i64 << (self.width - 1)
    }

    /// The number a word's bit pattern stands for: signed in two's
    /// complement.
    fn signed(self, word: i64) -> i64 {
        if self.coding == Coding::TwosComplement && word & self.msb() != 0 {
            word - (1i64 << self.width)
        } else {
            word
        }
    }
}

fn read_transfer(ctx: &CmContext, model: &str, word_port: &str) -> CmResult<Transfer> {
    Ok(Transfer {
        width: word_width(ctx, model, word_port)?,
        coding: coding_param(ctx, model)?,
        offset: finite_param(ctx, model, "offset")?,
        gain_error: finite_param(ctx, model, "gain_error")?,
    })
}

/// One A/D conversion: the clamped output word and whether the reading was
/// out of range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Conversion {
    word: i64,
    over_range: bool,
}

fn convert(
    transfer: Transfer,
    quantize: Quantize,
    input: Value,
    span: (Value, Value),
) -> Conversion {
    let (low, high) = span;
    let levels = transfer.levels();
    // A span of zero or less (reference pins at or past each other) puts
    // every reading out of range, on the side of the low end it falls.
    let ideal = if high > low {
        (input - low) / (high - low) * levels
    } else if input >= low {
        levels
    } else {
        -1.0
    };
    let reading = ideal * (1.0 + transfer.gain_error / levels) + transfer.offset;
    let raw = match quantize {
        Quantize::Round => (reading + 0.5).floor(),
        Quantize::Floor => reading.floor(),
    };
    let top = levels - 1.0;
    let (code, over_range) = if raw.is_nan() {
        (0.0, true)
    } else if raw > top {
        (top, true)
    } else if raw < 0.0 {
        (0.0, true)
    } else {
        (raw, false)
    };
    let mut word = code as i64;
    if transfer.coding == Coding::TwosComplement {
        word ^= transfer.msb();
    }
    Conversion { word, over_range }
}

/// The analog level of a word whose bits are `bits` (`None` for an unknown
/// bit), as a fraction of the span in LSB above its low end.
fn word_reading(transfer: Transfer, bits: impl Iterator<Item = Option<bool>>) -> Value {
    let mut known = 0i64;
    let mut unknown = 0i64;
    for (index, bit) in bits.enumerate().take(transfer.width) {
        let weight = 1i64 << index;
        match bit {
            Some(true) => known |= weight,
            Some(false) => {}
            None => unknown |= weight,
        }
    }
    if transfer.coding == Coding::TwosComplement {
        // Inverting a known MSB maps the signed word onto the binary one; an
        // unknown MSB stays unknown and keeps its half weight either way.
        if unknown & transfer.msb() == 0 {
            known ^= transfer.msb();
        }
    }
    let code = known as Value + unknown as Value / 2.0;
    code * (1.0 + transfer.gain_error / transfer.levels()) + transfer.offset
}

/// A converter's word, `D`, least significant bit first, read as its
/// coding says; any other port reads as the default word.
fn converter_word(
    is_word: bool,
    ctx: &CmContext,
    model: &str,
    port: &str,
) -> Option<crate::xspice::DigitalWord> {
    let coding = if is_word {
        match coding_param(ctx, model).ok()? {
            Coding::Binary => crate::xspice::WordCoding::Unsigned,
            Coding::TwosComplement => crate::xspice::WordCoding::TwosComplement,
        }
    } else {
        crate::xspice::WordCoding::Unstated
    };
    Some(crate::xspice::DigitalWord {
        label: if is_word {
            "D".to_owned()
        } else {
            port.to_owned()
        },
        msb_first: false,
        coding,
    })
}

//=============================================================================
// ADC
//=============================================================================

/// Multi-bit analog-to-digital converter.
#[derive(Debug, Default)]
pub struct MultiBitAdc;

const ADC_PREV_CLK: usize = 0;
const ADC_WORD: usize = 1;
const ADC_OVR: usize = 2;
/// Whether this run has reported a sample taken with the reference pins at
/// or past each other.
const ADC_REFERENCE_REPORTED: usize = 3;
const ADC_INT_STATES: usize = 4;
/// The word before the first conversion: no bit has been driven.
const ADC_NO_WORD: i64 = -1;

#[derive(Clone, Copy, Debug)]
struct AdcReading {
    transfer: Transfer,
    quantize: Quantize,
    edge: Edge,
    delay: Value,
    rdy_delay: Value,
}

fn adc_reading(ctx: &CmContext) -> CmResult<AdcReading> {
    ctx.prepared(|ctx| {
        let quantize = match ctx.string_param("quantize").unwrap_or("round") {
            value if value.eq_ignore_ascii_case("round") => Quantize::Round,
            value if value.eq_ignore_ascii_case("floor") => Quantize::Floor,
            other => {
                return Err(invalid(
                    "quantize",
                    format!("adc quantize is round or floor, got {other}"),
                ));
            }
        };
        let (vmin, vmax) = (
            finite_param(ctx, "adc", "vmin")?,
            finite_param(ctx, "adc", "vmax")?,
        );
        if vmax <= vmin {
            return Err(invalid(
                "vmax",
                format!("adc vmax must be above vmin, got vmin={vmin} and vmax={vmax}"),
            ));
        }
        Ok(AdcReading {
            transfer: read_transfer(ctx, "adc", "out")?,
            quantize,
            edge: edge_param(ctx, "adc")?,
            delay: delay_param(ctx, "adc", "delay")?,
            rdy_delay: delay_param(ctx, "adc", "rdy_delay")?,
        })
    })
}

impl MultiBitAdc {
    /// Drive the word, the over-range flag and (for a clocked conversion)
    /// the ready flag from one conversion of the present input.
    fn publish(
        ctx: &mut CmContext,
        reading: AdcReading,
        conversion: Conversion,
        delay: Value,
        clocked: bool,
    ) {
        let previous = ctx.int_state(ADC_WORD);
        for bit in 0..reading.transfer.width {
            let on = (conversion.word >> bit) & 1 == 1;
            let was = (previous != ADC_NO_WORD).then_some((previous >> bit) & 1 == 1);
            if was != Some(on) {
                ctx.set_output_digital_vector_element("out", bit, bit_value(on), delay);
            }
        }
        let previous_ovr = ctx.int_state(ADC_OVR);
        if previous == ADC_NO_WORD || previous_ovr != i64::from(conversion.over_range) {
            ctx.set_output_digital("ovr", bit_value(conversion.over_range), delay);
        }
        if clocked {
            // Low from the sampling edge until the new word has stood for
            // `rdy_delay`; the later event does not supersede the earlier one.
            ctx.set_output_digital("rdy", DigitalValue::zero(), CONVERTER_DELAY_MIN);
            ctx.set_output_digital(
                "rdy",
                DigitalValue::one(),
                (delay + reading.rdy_delay).max(2.0 * CONVERTER_DELAY_MIN),
            );
        } else if previous == ADC_NO_WORD {
            ctx.set_output_digital("rdy", DigitalValue::one(), delay);
        }
        ctx.set_int_state(ADC_WORD, conversion.word);
        ctx.set_int_state(ADC_OVR, i64::from(conversion.over_range));
    }

    /// Report, once a run, a sample taken with `refp` at or below `refn`:
    /// the word clamped and `ovr` went high, which the circuit shows but
    /// does not explain. Only an accepted timepoint reports: the iterations
    /// of a bias point read references that are not solved yet, all of them
    /// at zero to begin with, so a bias point's crossed references show only
    /// as its clamped word and `ovr`.
    fn report_reference(ctx: &mut CmContext) {
        if ctx.evaluation_phase() != EvaluationPhase::AcceptedStep {
            return;
        }
        let reversed = matches!(
            (ctx.input_analog("refp"), ctx.input_analog("refn")),
            (Some(refp), Some(refn)) if refp <= refn
        );
        if !reversed || ctx.int_state(ADC_REFERENCE_REPORTED) != 0 {
            return;
        }
        ctx.set_int_state(ADC_REFERENCE_REPORTED, 1);
        let element = ctx.element_name().to_owned();
        let time = ctx.time;
        crate::notice::record(
            crate::notice::EngineNotice::ConverterReference {
                element: element.clone(),
                time,
            },
            crate::log_scope::warn_line!(
                "adc {element} sampled with refp at or below refn at t = {time:e} s, so its \
                 word clamped and ovr went high"
            ),
        );
    }
}

impl CodeModel for MultiBitAdc {
    fn name(&self) -> &str {
        "adc"
    }

    /// The word is `D`, as its pins are drawn.
    fn digital_word(&self, ctx: &CmContext, port: &str) -> Option<crate::xspice::DigitalWord> {
        converter_word(port == "out", ctx, "adc", "out")
    }

    fn op_report(
        &self,
        ctx: &CmContext,
        _current_output: &dyn Fn(&str) -> bool,
    ) -> Option<(
        crate::op_label::OpLabel,
        Vec<(crate::op_label::OpLabel, Value)>,
    )> {
        use crate::op_label::OpLabel;
        let reading = adc_reading(ctx).ok()?;
        let word = ctx.int_state(ADC_WORD);
        (word != ADC_NO_WORD).then(|| {
            (
                OpLabel::ADC,
                vec![
                    (OpLabel::CODE, reading.transfer.signed(word) as Value),
                    (OpLabel::OVR, ctx.int_state(ADC_OVR) as Value),
                    (OpLabel::IN, ctx.input("in")),
                ],
            )
        })
    }

    fn description(&self) -> &str {
        "Multi-bit analog-to-digital converter"
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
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
                    ],
                    is_vector: false,
                    null_allowed: false,
                    vector_min_len: None,
                    vector_max_len: None,
                    description: "Analog input".to_string(),
                },
                PortSpec::input("refp", PortType::Voltage)
                    .nullable()
                    .with_description("High reference; null reads vmax"),
                PortSpec::input("refn", PortType::Voltage)
                    .nullable()
                    .with_description("Low reference; null reads vmin"),
                PortSpec::input("clk", PortType::Digital)
                    .nullable()
                    .with_description("Sampling clock; null converts continuously"),
                PortSpec::vector_output("out", PortType::Digital)
                    .with_vector_len_range(1, CONVERTER_BITS_MAX)
                    .with_description("Output word, least significant bit first"),
                PortSpec::output("ovr", PortType::Digital)
                    .nullable()
                    .with_description("High while the input is outside the span"),
                PortSpec::output("rdy", PortType::Digital)
                    .nullable()
                    .with_description("Low from a sampling edge until the new word is ready"),
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("vmin", 0.0).with_description("Low end of the span"),
                ParamSpec::real("vmax", 1.0).with_description("High end of the span"),
                ParamSpec::string("coding", "binary").with_description("binary or twos_complement"),
                ParamSpec::string("quantize", "round")
                    .with_description("round (transitions at half an LSB) or floor"),
                ParamSpec::string("edge", "rising").with_description("Sampling clock edge"),
                ParamSpec::real("delay", 0.0).with_description("Sampling edge to new output word"),
                ParamSpec::real("rdy_delay", 0.0).with_description("New output word to rdy rising"),
                ParamSpec::real("offset", 0.0).with_description("Offset error in LSB"),
                ParamSpec::real("gain_error", 0.0)
                    .with_description("Gain error at full scale in LSB"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        adc_reading(ctx)?;
        ctx.allocate_int_states(ADC_INT_STATES);
        ctx.set_int_state(ADC_PREV_CLK, -1);
        ctx.set_int_state(ADC_WORD, ADC_NO_WORD);
        ctx.set_int_state(ADC_OVR, 0);
        Ok(())
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let reading = adc_reading(ctx)?;
        let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
        let clock = ctx.input_digital("clk").map(level);
        let differential = ctx.port_node_pair("in").is_some() && ctx.port_node("in").is_none();
        let sample = |ctx: &CmContext| -> CmResult<Conversion> {
            let span = conversion_span(ctx, "adc", differential)?;
            Ok(convert(
                reading.transfer,
                reading.quantize,
                ctx.input("in"),
                span,
            ))
        };

        let first = ctx.int_state(ADC_WORD) == ADC_NO_WORD;
        // An operating point, and every point of a DC sweep, converts its DC
        // input: the word a bias shows is the one the input reads before any
        // edge, and a swept input draws the transfer staircase.
        let static_point = !ctx.is_transient() || ctx.time == 0.0;
        let delay = if static_point {
            0.0
        } else {
            reading.delay.max(CONVERTER_DELAY_MIN)
        };
        match clock {
            // No clock: a flash converter whose word follows its input,
            // dated at the timepoint whose sample first reads the new code.
            None => {
                let conversion = sample(ctx)?;
                let changed = first
                    || conversion.word != ctx.int_state(ADC_WORD)
                    || i64::from(conversion.over_range) != ctx.int_state(ADC_OVR);
                if commit {
                    Self::report_reference(ctx);
                    if changed {
                        Self::publish(ctx, reading, conversion, delay, false);
                    }
                }
            }
            Some(now) => {
                let previous = code_level(ctx.int_state(ADC_PREV_CLK));
                // Every iteration of a bias point converts: an early one
                // reads nodes that are not solved yet.
                let convert_now = if static_point {
                    true
                } else {
                    is_edge(reading.edge, previous, now)
                };
                if commit && convert_now {
                    Self::report_reference(ctx);
                    let conversion = sample(ctx)?;
                    let unchanged = !first
                        && conversion.word == ctx.int_state(ADC_WORD)
                        && i64::from(conversion.over_range) == ctx.int_state(ADC_OVR);
                    if !(static_point && unchanged) {
                        Self::publish(ctx, reading, conversion, delay, !static_point);
                    }
                }
                if commit {
                    ctx.set_int_state(ADC_PREV_CLK, level_code(now));
                }
            }
        }
        Ok(())
    }
}

//=============================================================================
// DAC
//=============================================================================

/// Multi-bit digital-to-analog converter.
#[derive(Debug, Default)]
pub struct MultiBitDac;

const DAC_OUT: usize = 0;
const DAC_TARGET: usize = 1;
const DAC_START_TIME: usize = 2;
const DAC_START_VALUE: usize = 3;
/// Effective code in LSB, held at the last sample (clock edge if clocked).
const DAC_LATCHED: usize = 4;
const DAC_STATES: usize = 5;
const DAC_PREV_CLK: usize = 0;
const DAC_INT_STATES: usize = 1;

#[derive(Clone, Copy, Debug)]
struct DacReading {
    transfer: Transfer,
    edge: Edge,
    settle: Value,
}

fn dac_reading(ctx: &CmContext) -> CmResult<DacReading> {
    ctx.prepared(|ctx| {
        Ok(DacReading {
            transfer: read_transfer(ctx, "dac", "in")?,
            edge: edge_param(ctx, "dac")?,
            settle: delay_param(ctx, "dac", "settle")?,
        })
    })
}

/// The output of a change that started from `start_value` at `start_time`
/// towards `target`, read at `time`: PSpice's DAC "changes linearly to the
/// new value during the switching time", whatever the size of the step.
fn settling_value(
    time: Value,
    start_time: Value,
    start_value: Value,
    target: Value,
    settle: Value,
) -> Value {
    if time <= start_time {
        start_value
    } else if settle <= 0.0 || time >= start_time + settle {
        target
    } else {
        start_value + (target - start_value) * (time - start_time) / settle
    }
}

impl CodeModel for MultiBitDac {
    fn name(&self) -> &str {
        "dac"
    }

    /// The word is `D`, as its pins are drawn.
    fn digital_word(&self, ctx: &CmContext, port: &str) -> Option<crate::xspice::DigitalWord> {
        converter_word(port == "in", ctx, "dac", "in")
    }

    /// The word and the output, a voltage or, connected as one, a current.
    fn op_report(
        &self,
        ctx: &CmContext,
        current_output: &dyn Fn(&str) -> bool,
    ) -> Option<(
        crate::op_label::OpLabel,
        Vec<(crate::op_label::OpLabel, Value)>,
    )> {
        use crate::op_label::OpLabel;
        let reading = dac_reading(ctx).ok()?;
        let mut params = Vec::with_capacity(2);
        if let Some(bits) = ctx.input_digital_vector_values("in") {
            let known = bits
                .iter()
                .map(|bit| level(*bit))
                .enumerate()
                .try_fold(0i64, |word, (index, bit)| {
                    bit.map(|high| word | (i64::from(high) << index))
                });
            if let Some(word) = known {
                params.push((OpLabel::CODE, reading.transfer.signed(word) as Value));
            }
        }
        let output = if current_output("out") {
            OpLabel::IOUT
        } else {
            OpLabel::OUT
        };
        params.push((output, ctx.state(DAC_OUT)));
        Some((OpLabel::DAC, params))
    }

    fn description(&self) -> &str {
        "Multi-bit digital-to-analog converter"
    }

    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    /// A probe sets the output from the accepted settling state and its
    /// inputs; the state and the settling breakpoint are written only
    /// outside a probe.
    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    fn excludes_output_from_transient_voltage_lte(&self, output_port: &str) -> bool {
        output_port.eq_ignore_ascii_case("out")
    }

    fn ports(&self) -> &[PortSpec] {
        use std::sync::OnceLock;
        static PORTS: OnceLock<Vec<PortSpec>> = OnceLock::new();
        PORTS.get_or_init(|| {
            vec![
                PortSpec::vector_input("in", PortType::Digital)
                    .with_vector_len_range(1, CONVERTER_BITS_MAX)
                    .with_description("Input word, least significant bit first"),
                PortSpec::input("clk", PortType::Digital)
                    .nullable()
                    .with_description("Update clock; null follows the word at once"),
                PortSpec::input("refp", PortType::Voltage)
                    .nullable()
                    .with_description("High reference; null reads vmax"),
                PortSpec::input("refn", PortType::Voltage)
                    .nullable()
                    .with_description("Low reference; null reads vmin"),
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
                    description: "Analog output, a current when connected as one".to_string(),
                },
            ]
        })
    }

    fn parameters(&self) -> &[ParamSpec] {
        use std::sync::OnceLock;
        static PARAMS: OnceLock<Vec<ParamSpec>> = OnceLock::new();
        PARAMS.get_or_init(|| {
            vec![
                ParamSpec::real("vmin", 0.0).with_description("Output at code 0"),
                ParamSpec::real("vmax", 1.0).with_description("Output one LSB above the top code"),
                ParamSpec::string("coding", "binary").with_description("binary or twos_complement"),
                ParamSpec::string("edge", "rising").with_description("Update clock edge"),
                ParamSpec::real("settle", 10.0e-9)
                    .with_description("Time a change takes, whatever its size"),
                ParamSpec::real("offset", 0.0).with_description("Offset error in LSB"),
                ParamSpec::real("gain_error", 0.0)
                    .with_description("Gain error at full scale in LSB"),
            ]
        })
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        dac_reading(ctx)?;
        ctx.allocate_states(DAC_STATES);
        ctx.allocate_int_states(DAC_INT_STATES);
        ctx.set_int_state(DAC_PREV_CLK, -1);
        Ok(())
    }

    fn starts_from_operating_point(&self) -> bool {
        true
    }

    fn output_input_partials(&self, ctx: &CmContext, output_port: &str) -> Vec<(String, Value)> {
        if !output_port.eq_ignore_ascii_case("out")
            || ctx.input_analog("refp").is_none()
            || ctx.input_analog("refn").is_none()
            // A positive transient step evaluates the settling ramp, whose
            // instantaneous response need not equal the settled gain.
            || (ctx.is_transient() && ctx.time > 0.0)
        {
            return Vec::new();
        }
        let Ok(reading) = dac_reading(ctx) else {
            return Vec::new();
        };
        // Hold the solved word, including coding and calibration. In
        // particular, never divide by the reference span: it may be zero.
        let fraction = ctx.state(DAC_LATCHED) / reading.transfer.levels();
        vec![("refp".into(), fraction), ("refn".into(), 1.0 - fraction)]
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let reading = dac_reading(ctx)?;
        let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
        let span = conversion_span(ctx, "dac", false)?;
        let lsb = (span.1 - span.0) / reading.transfer.levels();
        let word = |ctx: &CmContext| {
            let bits = ctx.input_digital_vector_values("in").unwrap_or_default();
            word_reading(reading.transfer, bits.iter().copied().map(level))
        };
        let word_event_time = |ctx: &CmContext| {
            (0..reading.transfer.width)
                .filter_map(|index| ctx.input_digital_vector_event_time("in", index))
                .fold(None, |latest: Option<Value>, time| {
                    Some(latest.map_or(time, |latest| latest.max(time)))
                })
        };

        let clock = ctx.input_digital("clk").map(level);
        let first_point = !ctx.is_transient() || ctx.time == 0.0;
        // The reading the output is heading for, and when that began.
        let (code_reading, event_time) = match clock {
            None => (word(ctx), word_event_time(ctx)),
            Some(now) => {
                let previous = code_level(ctx.int_state(DAC_PREV_CLK));
                let edge = !first_point && is_edge(reading.edge, previous, now);
                if commit {
                    ctx.set_int_state(DAC_PREV_CLK, level_code(now));
                }
                if first_point || edge {
                    (word(ctx), ctx.input_digital_event_time("clk"))
                } else {
                    (ctx.state_prev(DAC_LATCHED), None)
                }
            }
        };
        if commit {
            ctx.set_state(DAC_LATCHED, code_reading);
        }
        let target = span.0 + lsb * code_reading;

        if first_point {
            if commit {
                ctx.set_state(DAC_OUT, target);
                ctx.set_state(DAC_TARGET, target);
                ctx.set_state(DAC_START_TIME, ctx.time);
                ctx.set_state(DAC_START_VALUE, target);
            }
            ctx.set_output("out", target);
            return Ok(());
        }

        let accepted_target = ctx.state_prev(DAC_TARGET);
        let accepted_start = ctx.state_prev(DAC_START_TIME);
        let accepted_value = ctx.state_prev(DAC_START_VALUE);
        let (start_time, start_value, target) =
            if (target - accepted_target).abs() > 1e-15 * (1.0 + target.abs()) {
                let start = event_time.unwrap_or(ctx.time).min(ctx.time);
                let from = settling_value(
                    start,
                    accepted_start,
                    accepted_value,
                    accepted_target,
                    reading.settle,
                );
                (start, from, target)
            } else {
                (accepted_start, accepted_value, accepted_target)
            };
        let out = settling_value(ctx.time, start_time, start_value, target, reading.settle);

        if commit {
            let done = start_time + reading.settle.max(CONVERTER_DELAY_MIN);
            if (target - start_value).abs() > 0.0 && ctx.is_ahead(done) {
                ctx.request_breakpoint(done);
            }
            ctx.set_state(DAC_OUT, out);
            ctx.set_state(DAC_TARGET, target);
            ctx.set_state(DAC_START_TIME, start_time);
            ctx.set_state(DAC_START_VALUE, start_value);
        }
        ctx.set_output("out", out);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_dac_probe_does_not_move_clock_latch_or_settling_history() {
        use crate::xspice::context::{AnalysisType, InputValue};
        let mut ctx = CmContext::new();
        ctx.analysis = AnalysisType::Transient;
        ctx.set_port_width("in", 1);
        ctx.set_param("vmax", 1.0);
        ctx.set_param("settle", 1.0);
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
        ctx.set_input_digital("clk", DigitalValue::zero());
        MultiBitDac.init(&mut ctx).unwrap();
        let mut restored = ctx.clone();
        MultiBitDac.evaluate(&mut ctx).unwrap();
        ctx.advance_state();
        assert_eq!(ctx.state_prev(DAC_LATCHED), 1.0);

        ctx.time = 2.0;
        ctx.set_input("in", InputValue::DigitalVector(vec![DigitalValue::zero()]));
        ctx.set_input_digital("clk", DigitalValue::one());
        ctx.set_evaluation_phase(EvaluationPhase::RollbackableProbe);
        MultiBitDac.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.int_state(DAC_PREV_CLK), 0);
        assert_eq!(ctx.state(DAC_LATCHED), 1.0);
        assert_eq!(ctx.state(DAC_TARGET), 0.5);
        assert_eq!(ctx.state(DAC_START_TIME), 0.0);

        // Retrying the same edge must still latch the new word.
        ctx.set_evaluation_phase(EvaluationPhase::AcceptedStep);
        MultiBitDac.evaluate(&mut ctx).unwrap();
        assert_eq!(ctx.state(DAC_LATCHED), 0.0);
        assert_eq!(ctx.state(DAC_TARGET), 0.0);
        assert_eq!(ctx.state(DAC_START_TIME), 2.0);
        assert_eq!(ctx.state(DAC_START_VALUE), 0.5);

        // Serialize only the numeric DAC image. The external event inputs
        // belong to the circuit and are supplied separately on both paths.
        ctx.advance_state();
        restored
            .restore_checkpoint_state(&ctx.checkpoint_state())
            .unwrap();
        for image in [&mut ctx, &mut restored] {
            image.set_input_digital("clk", DigitalValue::one());
            image.set_input("in", InputValue::DigitalVector(vec![DigitalValue::one()]));
            image.set_evaluation_phase(EvaluationPhase::AcceptedStep);
            image.time = 2.5;
            MultiBitDac.evaluate(image).unwrap();
            assert_eq!(image.state(DAC_OUT), 0.25);
            assert_eq!(image.state(DAC_LATCHED), 0.0);
        }
    }

    fn transfer(width: usize, coding: Coding) -> Transfer {
        Transfer {
            width,
            coding,
            offset: 0.0,
            gain_error: 0.0,
        }
    }

    #[test]
    fn rounding_puts_transitions_at_half_an_lsb_and_flags_the_top_half_lsb() {
        let t = transfer(8, Coding::Binary);
        let lsb = 1.0 / 256.0;
        let at = |v| convert(t, Quantize::Round, v, (0.0, 1.0));
        assert_eq!(at(0.49 * lsb).word, 0);
        assert_eq!(at(0.51 * lsb).word, 1);
        assert_eq!(
            at(254.6 * lsb),
            Conversion {
                word: 255,
                over_range: false
            }
        );
        assert_eq!(
            at(255.6 * lsb),
            Conversion {
                word: 255,
                over_range: true
            }
        );
        assert_eq!(
            at(-0.6 * lsb),
            Conversion {
                word: 0,
                over_range: true
            }
        );
    }

    #[test]
    fn floor_splits_the_span_into_whole_lsb_bins_like_xyce_yadc() {
        let t = transfer(8, Coding::Binary);
        let lsb = 1.0 / 256.0;
        let at = |v| convert(t, Quantize::Floor, v, (0.0, 1.0));
        assert_eq!(at(0.99 * lsb).word, 0);
        assert_eq!(at(1.01 * lsb).word, 1);
        assert_eq!(
            at(255.99 * lsb),
            Conversion {
                word: 255,
                over_range: false
            }
        );
        assert_eq!(
            at(1.0),
            Conversion {
                word: 255,
                over_range: true
            }
        );
    }

    #[test]
    fn twos_complement_inverts_the_msb_so_mid_span_reads_zero() {
        let t = transfer(4, Coding::TwosComplement);
        let at = |v| convert(t, Quantize::Floor, v, (-1.0, 1.0)).word;
        assert_eq!(at(-1.0), 0b1000);
        assert_eq!(at(0.0), 0);
        assert_eq!(at(0.99), 0b0111);
        let back = |word: i64| word_reading(t, (0..4).map(|bit| Some((word >> bit) & 1 == 1)));
        assert_eq!(back(0b1000), 0.0);
        assert_eq!(back(0), 8.0);
        assert_eq!(back(0b0111), 15.0);
    }

    #[test]
    fn unknown_dac_bits_count_half_their_weight() {
        let t = transfer(4, Coding::Binary);
        let reading = word_reading(t, [Some(true), None, Some(false), Some(true)].into_iter());
        assert_eq!(reading, 1.0 + 1.0 + 8.0);
    }

    #[test]
    fn endpoint_errors_move_zero_by_offset_and_full_scale_by_both() {
        let t = Transfer {
            width: 8,
            coding: Coding::Binary,
            offset: 2.0,
            gain_error: -4.0,
        };
        assert_eq!(word_reading(t, (0..8).map(|_| Some(false))), 2.0);
        let full = convert(t, Quantize::Floor, 0.999_999, (0.0, 1.0));
        assert_eq!(full.word, 253);
    }

    #[test]
    fn settling_is_linear_over_the_settling_time_whatever_the_step() {
        assert_eq!(settling_value(1.0, 1.0, 0.0, 2.0, 0.5), 0.0);
        assert_eq!(settling_value(1.25, 1.0, 0.0, 2.0, 0.5), 1.0);
        assert_eq!(settling_value(1.6, 1.0, 0.0, 2.0, 0.5), 2.0);
        assert_eq!(settling_value(1.0 + 1e-12, 1.0, 0.0, 2.0, 0.0), 2.0);
    }
}
