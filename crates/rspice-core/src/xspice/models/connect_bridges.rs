//! The connect-rule converters: the A/D, D/A and bidirectional converters a
//! connect rule or an HDL port inserts at a digital/analog boundary.
//!
//! They share one parameter vocabulary with the connect-rule declarations
//! (`vthi`, `vtlo`, `txdel`, `vlo`, `vhi`, `rlo`, `rhi`, ...) and one law:
//!
//! - **A/D:** hysteresis between `vtlo` and `vthi`, and X once the input has
//!   stayed between them for `txdel` ([`AnalogBandLaw`]). `txdel = 0` is the
//!   XSPICE unknown band and `txdel = inf` pure hysteresis.
//! - **D/A:** each element is a Thevenin source whose level and resistance
//!   follow its state and strength, shaped like Verilog-AMS `transition()`:
//!   a change takes the full `trise`/`tfall` whatever its swing, restarts
//!   from the present output when interrupted, and starts `tdelay` after the
//!   digital event.
//! - **Supply:** the tracking form reads a `sup` port. `vthi`, `vtlo` and
//!   `vhi` not given explicitly are then fractions of V(sup) (one half, one
//!   half and one by default), and `vx`/`vz` follow them; a level given
//!   explicitly is absolute volts, and `vlo` always is. Below `vsupmin` the converter is unpowered: the A/D
//!   reads X and the D/A drives `vlo` through `rx`.
//!
//! A D/A converts per driver: each input element is one driver, so a net
//! with several drivers ties several output elements to one node and their
//! Thevenin branches sum there, rather than converting the digitally
//! resolved value.
//!
//! At their defaults the A/D is bit-identical to the HDL host's built-in
//! converter with `txdel = inf` and to `adc_bridge` with `txdel = 0`, and the
//! D/A to the HDL host's built-in D/A; the tests hold them to it. The A/D's
//! edges are `cross()` events, though: with no coupled run's root to locate
//! them, it locates its own and dates each at its crossing
//! ([`chord_crossing`]), where `adc_bridge` keeps ngspice's law and dates its
//! edge at the first sample past the threshold.
//!
//! # ngspice's stock bridges in this vocabulary
//!
//! A connect rule takes only the names above; it accepts no XSPICE spelling.
//! A stock bridge's parameter is the connect-rule parameter of the same
//! meaning, and the insertion record of a stock bridge names both
//! (`bridges::connect_rule_parameter`):
//!
//! | `adc_bridge`, `dac_bridge`, `bidi_bridge` | connect rule |
//! |---|---|
//! | `in_low`, `in_high` | `vtlo`, `vthi` |
//! | `rise_delay`, `fall_delay` | `tdrise`, `tdfall` |
//! | `out_low`, `out_high` | `vlo`, `vhi` |
//! | `out_undef` | `vx` (and `vz`) |
//! | `t_rise`, `t_fall` | `trise`, `tfall` |
//! | `r_stl`, `r_sth` | `rlo`, `rhi` (strong) |
//! | `r_low`, `r_high` | `rpull` (resistive) |
//! | `input_load`, `drive_low`, `drive_high`, `smooth`, `direction`, `strength` | none; XSPICE only |
//!
//! `adc_bridge` has no X timeout: it is `txdel = 0`. `dac_bridge` is an ideal
//! source, `rlo = rhi = 0`. In `bidi_bridge`, `in_high < in_low` asks for
//! hysteresis with `in_low` the upper threshold, the reverse of
//! `vtlo < vthi`.

use super::bridges::{
    ADC_UNINITIALIZED_STATE, OFFICIAL_BRIDGE_TIMING_MIN, adc_bridge_delay_for_transition,
    analog_vector_input_value, bridge_vector_width, digital_vector_input_value,
    finite_bridge_param, held_converter_descriptor, tracked_supply, with_supply_port,
};
use super::{AdcBridge, DacBridge};
use crate::Value;
use crate::xspice::logic_map;
use crate::xspice::threshold_crossing::{
    crossing_below_resolution, endpoint_root_window, first_landing_after, root_landing,
    threshold_crossing_time,
};
use crate::xspice::verilog::store::BitDrive;
use crate::xspice::{
    AnalogBandLaw, AnalogInputThreshold, AnalogThresholdBehavior, CmContext, CmError, CmResult,
    CodeModel, DigitalState, DigitalStrength, DigitalValue, EvaluationPhase, ParamSpec,
    PortDirection, PortSpec, PortType, ThresholdQuiet, UnknownOutput, XspiceCheckpointSupport,
    XspiceSmallSignalDescriptor,
};
use rspice_veriloga::canonical_ir::digital::DigitalStrengthLevel;
use rspice_veriloga::four_state::FourStateBit;

#[cfg(test)]
mod tests;

/// The tracked fraction of the supply a threshold left at its default sits at.
const DEFAULT_THRESHOLD_FRACTION: Value = 0.5;
/// The tracked fraction of the supply `vhi` left at its default sits at.
const DEFAULT_HIGH_FRACTION: Value = 1.0;
/// The band-entry slot of an element whose input is outside the band.
const NO_BAND_ENTRY: Value = -1.0;

/// A level or threshold: `absolute + fraction·V(sup)`. A converter without a
/// live supply reads only `absolute`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Level {
    absolute: Value,
    fraction: Value,
}

impl Level {
    const fn volts(absolute: Value) -> Self {
        Self {
            absolute,
            fraction: 0.0,
        }
    }

    const fn of_supply(fraction: Value) -> Self {
        Self {
            absolute: 0.0,
            fraction,
        }
    }

    /// The level in volts. `supply` is the live supply voltage, `None` for a
    /// converter whose levels are all volts.
    fn at(self, supply: Option<Value>) -> Value {
        match supply {
            None => self.absolute,
            Some(supply) => self.absolute + self.fraction * supply,
        }
    }

    fn midpoint(self, other: Self) -> Self {
        Self {
            absolute: self.absolute + (other.absolute - self.absolute) / 2.0,
            fraction: self.fraction + (other.fraction - self.fraction) / 2.0,
        }
    }

    /// The level a fraction `progress` of the way to `target`; the target
    /// itself, exactly, once the progress is complete.
    fn toward(self, target: Self, progress: Value) -> Self {
        if progress >= 1.0 {
            return target;
        }
        Self {
            absolute: self.absolute + progress * (target.absolute - self.absolute),
            fraction: self.fraction + progress * (target.fraction - self.fraction),
        }
    }

    fn differs_from(self, other: Self) -> bool {
        (self.absolute - other.absolute).abs() > 1.0e-12
            || (self.fraction - other.fraction).abs() > 1.0e-12
    }
}

fn invalid(name: &str, message: impl Into<String>) -> CmError {
    CmError::InvalidParameter {
        name: name.to_owned(),
        message: message.into(),
    }
}

/// A level parameter. In the tracking form a level that `tracks` and was
/// not given explicitly is its value as a fraction of the supply, so its
/// declared default is the default fraction; an explicit value is always
/// absolute volts.
fn level_param(
    ctx: &CmContext,
    model: &str,
    name: &str,
    tracking: bool,
    tracks: bool,
) -> CmResult<Level> {
    let value = finite_bridge_param(ctx, model, name)?;
    Ok(if tracking && tracks && !ctx.param_was_provided(name) {
        Level::of_supply(value)
    } else {
        Level::volts(value)
    })
}

/// A threshold. In the tracking form a threshold not given explicitly is the
/// fraction `fraction` of the supply, when that is given; otherwise it is as
/// [`level_param`] reads it.
fn threshold_param(
    ctx: &CmContext,
    model: &str,
    name: &str,
    fraction: &str,
    tracking: bool,
) -> CmResult<Level> {
    if tracking && !ctx.param_was_provided(name) && ctx.param_was_provided(fraction) {
        let value = finite_bridge_param(ctx, model, fraction)?;
        if !(0.0..=1.0).contains(&value) {
            return Err(invalid(
                fraction,
                format!("{model} {fraction} must lie in [0, 1], got {value}"),
            ));
        }
        return Ok(Level::of_supply(value));
    }
    level_param(ctx, model, name, tracking, true)
}

fn time_param(ctx: &CmContext, model: &str, name: &str) -> CmResult<Value> {
    let value = finite_bridge_param(ctx, model, name)?;
    if value < 0.0 {
        return Err(invalid(name, format!("{model} {name} must be nonnegative")));
    }
    Ok(value)
}

/// A resistance: positive, and finite unless `infinite_allowed`.
fn resistance_param(
    ctx: &CmContext,
    model: &str,
    name: &str,
    infinite_allowed: bool,
) -> CmResult<Value> {
    let value = ctx.param(name);
    if value.is_nan() || value <= 0.0 || (value.is_infinite() && !infinite_allowed) {
        return Err(invalid(
            name,
            format!("{model} {name} must be a positive resistance, got {value}"),
        ));
    }
    Ok(value)
}

/// The supply voltage below which a tracking converter is unpowered; zero
/// turns the check off.
fn supply_min_param(ctx: &CmContext, model: &str) -> CmResult<Value> {
    finite_bridge_param(ctx, model, "vsupmin")
}

fn unpowered(supply: Option<Value>, supply_min: Value) -> bool {
    supply.is_some_and(|supply| supply_min > 0.0 && supply < supply_min)
}

/// The threshold on the supply itself that localizes where a tracking
/// converter loses or regains power.
fn supply_threshold(supply_min: Value, behavior: AnalogThresholdBehavior) -> AnalogInputThreshold {
    AnalogInputThreshold {
        port: "sup".into(),
        element: 0,
        low: supply_min,
        high: supply_min,
        behavior,
        // A located supply crossing publishes its X at the crossing itself.
        quiet: ThresholdQuiet::default(),
    }
}

fn adc_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("vtlo", DEFAULT_THRESHOLD_FRACTION)
            .with_description("Falling threshold; a fraction of the supply when left to track it"),
        ParamSpec::real("vthi", DEFAULT_THRESHOLD_FRACTION)
            .with_description("Rising threshold; a fraction of the supply when left to track it"),
        ParamSpec::real("ftlo", DEFAULT_THRESHOLD_FRACTION)
            .with_description("Falling threshold as the fraction of a tracked supply"),
        ParamSpec::real("fthi", DEFAULT_THRESHOLD_FRACTION)
            .with_description("Rising threshold as the fraction of a tracked supply"),
        ParamSpec::real("txdel", Value::INFINITY)
            .with_description("Time an input may stay between the thresholds before reading X"),
        ParamSpec::real("tdrise", 0.0).with_description("Delay to a published 1"),
        ParamSpec::real("tdfall", 0.0).with_description("Delay to a published 0"),
    ]
}

fn dac_parameters() -> Vec<ParamSpec> {
    vec![
        ParamSpec::real("vlo", 0.0).with_description("Level for 0"),
        ParamSpec::real("vhi", DEFAULT_HIGH_FRACTION)
            .with_description("Level for 1; the supply when left to track it"),
        ParamSpec::real("vx", 0.5).with_description("Level for X; midway between vlo and vhi"),
        ParamSpec::real("vz", 0.5).with_description("Level for Z; vx by default"),
        ParamSpec::real("rlo", 20.0).with_description("Strong 0 resistance"),
        ParamSpec::real("rhi", 20.0).with_description("Strong 1 resistance"),
        ParamSpec::real("rx", 20.0).with_description("X resistance; min(rlo, rhi) by default"),
        ParamSpec::real("rz", Value::INFINITY).with_description("Z resistance"),
        ParamSpec::real("rsup", 2.0)
            .with_description("Supply-strength resistance; min(rlo, rhi)/10 by default"),
        ParamSpec::real("rpull", 1.0e4).with_description("Pull-strength resistance"),
        ParamSpec::real("rweak", 1.0e5).with_description("Weak-strength resistance"),
        ParamSpec::real("trise", 0.0).with_description("Rise time of every rising change"),
        ParamSpec::real("tfall", 0.0).with_description("Fall time of every falling change"),
        ParamSpec::real("tdelay", 0.0).with_description("Delay before a change starts"),
    ]
}

fn supply_min_parameter() -> ParamSpec {
    ParamSpec::real("vsupmin", 0.0)
        .with_description("Supply below which the converter is unpowered; zero is off")
}

//=============================================================================
// A/D
//=============================================================================

/// The A/D law from an instance's parameters.
#[derive(Debug, Clone, Copy)]
struct AdcLaw {
    low: Level,
    high: Level,
    band: AnalogBandLaw,
    rise: Value,
    fall: Value,
    supply_min: Value,
}

impl AdcLaw {
    fn from_params(ctx: &CmContext, model: &str, tracking: bool) -> CmResult<Self> {
        let low = threshold_param(ctx, model, "vtlo", "ftlo", tracking)?;
        let high = threshold_param(ctx, model, "vthi", "fthi", tracking)?;
        let inverted = (low.fraction == high.fraction && low.absolute > high.absolute)
            || (low.absolute == high.absolute && low.fraction > high.fraction);
        if inverted {
            return Err(invalid(
                "vtlo",
                format!("{model} vtlo must not exceed vthi"),
            ));
        }
        let timeout = ctx.param("txdel");
        if timeout.is_nan() || timeout < 0.0 {
            return Err(invalid(
                "txdel",
                format!("{model} txdel must be nonnegative, got {timeout}"),
            ));
        }
        Ok(Self {
            low,
            high,
            band: AnalogBandLaw { timeout },
            rise: time_param(ctx, model, "tdrise")?,
            fall: time_param(ctx, model, "tdfall")?,
            supply_min: supply_min_param(ctx, model)?,
        })
    }

    /// How the mixed trial localizes this law's crossings. A finite timeout
    /// needs the band's entry localized too, which only the unknown band
    /// reports as a decision.
    fn root_behavior(self) -> AnalogThresholdBehavior {
        if self.band.timeout.is_infinite() {
            AnalogThresholdBehavior::Hysteresis
        } else {
            AnalogThresholdBehavior::UnknownBand
        }
    }

    /// The quantity compared and the two thresholds it is compared with.
    /// With a live supply the quantity is `input − low(V)` and the thresholds
    /// `0` and `high(V) − low(V)`.
    fn terms(self, input: Value, supply: Option<Value>) -> (Value, Value, Value) {
        match supply {
            None => (input, self.low.absolute, self.high.absolute),
            Some(_) => {
                let low = self.low.at(supply);
                (input - low, 0.0, self.high.at(supply) - low)
            }
        }
    }

    /// The declared thresholds on `port`. A tracking converter declares each
    /// band edge as a zero threshold of its own crossing function, and one
    /// only when the edges coincide; see [`Self::crossing`].
    fn thresholds(self, port: &str, width: usize, tracking: bool) -> Vec<AnalogInputThreshold> {
        let behavior = self.root_behavior();
        let quiet = ThresholdQuiet {
            edge: self.rise.min(self.fall),
            band: self.band.timeout,
        };
        let mut thresholds = Vec::new();
        for element in 0..width {
            let threshold = |low, high| AnalogInputThreshold {
                port: port.into(),
                element,
                low,
                high,
                behavior,
                quiet,
            };
            if !tracking {
                thresholds.push(threshold(self.low.absolute, self.high.absolute));
                continue;
            }
            thresholds.push(threshold(0.0, 0.0));
            if self.low != self.high {
                thresholds.push(threshold(0.0, 0.0));
            }
        }
        if tracking && self.supply_min > 0.0 {
            thresholds.push(supply_threshold(self.supply_min, behavior));
        }
        thresholds
    }

    /// The crossing function of the `threshold`-th edge declared on an
    /// input element: `input − low(V)` first, then `input − high(V)`.
    fn crossing(self, supply: Value, threshold: usize, input: Value) -> Value {
        let edge = if threshold == 0 { self.low } else { self.high };
        input - edge.at(Some(supply))
    }
}

/// What a converter reads from its parameters and port widths, read once
/// per instance ([`CmContext::prepared`]): the vector width and the law.
#[derive(Clone, Copy)]
struct Reading<L> {
    width: usize,
    law: L,
}

impl Reading<AdcLaw> {
    fn adc(ctx: &CmContext, model: &str, tracking: bool) -> CmResult<Self> {
        ctx.prepared(|ctx| {
            Ok(Self {
                width: bridge_vector_width(ctx, model)?,
                law: AdcLaw::from_params(ctx, model, tracking)?,
            })
        })
    }
}

impl Reading<DacLaw> {
    fn dac(ctx: &CmContext, model: &str, tracking: bool) -> CmResult<Self> {
        ctx.prepared(|ctx| {
            Ok(Self {
                width: bridge_vector_width(ctx, model)?,
                law: DacLaw::from_params(ctx, model, tracking)?,
            })
        })
    }
}

/// A bidirectional converter's reading: both halves' laws over one width.
///
/// Each half's law is kept apart, `None` where its parameters are refused,
/// so a question one half answers alone (the A/D thresholds, the D/A noise)
/// is answered as before whatever the other half's parameters are, and a
/// refused law is read again only to give its refusal.
#[derive(Clone, Copy)]
struct BidiReading {
    width: usize,
    dac: Option<DacLaw>,
    adc: Option<AdcLaw>,
}

impl BidiReading {
    fn of(ctx: &CmContext, model: &str, tracking: bool) -> CmResult<Self> {
        ctx.prepared(|ctx| {
            Ok(Self {
                width: bidi_width(ctx, model)?,
                dac: DacLaw::from_params(ctx, model, tracking).ok(),
                adc: AdcLaw::from_params(ctx, model, tracking).ok(),
            })
        })
    }

    fn dac(self, ctx: &CmContext, model: &str, tracking: bool) -> CmResult<DacLaw> {
        self.dac
            .map_or_else(|| DacLaw::from_params(ctx, model, tracking), Ok)
    }

    fn adc(self, ctx: &CmContext, model: &str, tracking: bool) -> CmResult<AdcLaw> {
        self.adc
            .map_or_else(|| AdcLaw::from_params(ctx, model, tracking), Ok)
    }
}

/// Where an A/D half reads, publishes and keeps its state.
#[derive(Debug, Clone, Copy)]
struct AdcSlots {
    input: &'static str,
    output: &'static str,
    /// First real state: the compared quantity per element, then the
    /// band-entry time per element and, when tracking, one shared supply.
    state: usize,
    /// Whether the converter locates its own crossings where no coupled
    /// root does ([`chord_crossing`]): only one whose probe the stepper asks
    /// for a landing (`candidate_event_time`) can, so that an edge it dates
    /// at a crossing is never dated a whole step before the instant it is
    /// published at.
    locates_crossings: bool,
}

impl AdcSlots {
    fn supply(self, width: usize) -> usize {
        self.state + 2 * width
    }

    // A bidirectional converter already saves the rail in its D/A power
    // history, directly after the A/D state. The one-way A/D owns its slot.
    fn owns_supply(self) -> bool {
        self.state == 0
    }

    fn previous_supply(
        self,
        ctx: &CmContext,
        width: usize,
        supply: Option<Value>,
    ) -> Option<Value> {
        supply.map(|now| {
            if self.owns_supply() {
                ctx.state_prev(self.supply(width))
            } else {
                dac_previous_supply(ctx).unwrap_or(now)
            }
        })
    }
}

fn init_adc(ctx: &mut CmContext, slots: AdcSlots, width: usize, tracking: bool) {
    ctx.allocate_int_states(width);
    ctx.allocate_states(slots.supply(width) + usize::from(tracking && slots.owns_supply()));
    for index in 0..width {
        ctx.set_int_state(index, ADC_UNINITIALIZED_STATE);
        ctx.set_initial_state(slots.state + width + index, NO_BAND_ENTRY);
    }
}

fn adc_code(state: DigitalState) -> i64 {
    match state {
        DigitalState::Zero => 0,
        DigitalState::One => 1,
        _ => -1,
    }
}

fn evaluate_adc(
    ctx: &mut CmContext,
    law: AdcLaw,
    tracking: bool,
    slots: AdcSlots,
    width: usize,
) -> CmResult<()> {
    let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
    let supply = tracking.then(|| tracked_supply(ctx));
    let previous_supply = slots.previous_supply(ctx, width, supply);
    let (_, _, previous_high) = law.terms(0.0, previous_supply);
    if commit
        && slots.owns_supply()
        && let Some(supply) = supply
    {
        ctx.set_state(slots.supply(width), supply);
    }
    let off = unpowered(supply, law.supply_min);
    let power = located_power(ctx, supply).or_else(|| {
        power_crossing(ctx, law.supply_min, previous_supply, supply)
            .map(|crossing| (off, crossing.time))
    });
    let (unpowered, power_at) = power.unwrap_or((off, ctx.time));
    let timed = law.band.timeout > 0.0 && law.band.timeout.is_finite();
    for index in 0..width {
        let (sample, low, high) =
            law.terms(analog_vector_input_value(ctx, slots.input, index), supply);
        // Where a coupled run's root located a crossing this candidate lands
        // on or past, the law reads the input on the crossing's far side, and
        // an edge it causes is dated at the crossing; see `located_term`.
        // With no coupled root, the converter locates its own crossing on the
        // chord from the accepted sample, as `cross()` does; see
        // `chord_crossing`.
        let (term, dated) = located_term(ctx, slots.input, index, tracking, sample, low, high)
            .or_else(|| {
                chord_crossing(
                    ctx,
                    law.band,
                    slots,
                    index,
                    (sample, low, high),
                    previous_high,
                )
                .map(|crossing| (sample, crossing.time))
            })
            .unwrap_or((sample, power_at));
        // If both roots land together the input cannot act before power returns.
        let dated = match power {
            Some((false, on)) => dated.max(on),
            _ => dated,
        };
        let previous = ctx.int_state(index);
        let held = match previous {
            0 => Some(DigitalState::Zero),
            1 => Some(DigitalState::One),
            _ => None,
        };
        let entry_slot = slots.state + width + index;
        let accepted_entry = ctx.state_prev(entry_slot);
        let entry = if ctx.is_transient() && low < term && term < high {
            if accepted_entry >= 0.0 {
                accepted_entry
            } else {
                dated
            }
        } else {
            NO_BAND_ENTRY
        };
        let expired = entry >= 0.0 && ctx.is_due(law.band.deadline(entry));
        let decision = law.band.decision(
            term,
            (ctx.time > 0.0).then(|| ctx.state_prev(slots.state + index)),
            held,
            low,
            high,
            expired,
        );
        let state = if unpowered {
            -1
        } else {
            decision.map_or(
                if previous == ADC_UNINITIALIZED_STATE {
                    -1
                } else {
                    previous
                },
                |(state, _)| adc_code(state),
            )
        };
        if !commit {
            continue;
        }
        if state != previous {
            let value = match state {
                0 => DigitalValue::zero(),
                1 => DigitalValue::one(),
                _ => DigitalValue::unknown(),
            };
            // An X the timeout or the supply causes is published at its own
            // instant, the timeout's even on a step landed just before it;
            // the edge delays belong to the thresholds. Each is scheduled from
            // `ctx.time`, so one dated at an earlier located crossing carries
            // the difference in its delay.
            let delay = if state == -1 && unpowered {
                power_at - ctx.time
            } else if state == -1 && timed && expired {
                (law.band.deadline(entry) - ctx.time).max(0.0)
            } else {
                // Only the initial evaluation bypasses the propagation delay.
                // A later sample can locate its crossing at the origin.
                adc_bridge_delay_for_transition(ctx.time, previous, state, law.rise, law.fall)
                    + (dated - ctx.time)
            };
            // The initial sample already owns t=0. A zero-delay departure
            // from that sample becomes visible at the first positive landing.
            let delay = if ctx.time > 0.0 && delay == -ctx.time {
                0.0
            } else {
                delay
            };
            ctx.set_output_digital_vector_element(slots.output, index, value, delay);
        }
        ctx.set_int_state(index, state);
        ctx.set_state(slots.state + index, sample);
        ctx.set_state(entry_slot, entry);
        if timed && entry >= 0.0 && state != -1 {
            let deadline = law.band.deadline(entry);
            if ctx.is_ahead(deadline) {
                ctx.request_breakpoint(deadline);
            }
        }
    }
    Ok(())
}

/// The compared quantity element `index` reads where a coupled run's root
/// located a crossing on it, and the instant an edge it causes is dated at;
/// `None` reads the sample. See [`crate::xspice::LocatedCrossing`].
///
/// The root hands a crossing over only at a landing whose sample has crossed
/// the edge. On or past it the law reads the quantity on the edge's far side,
/// and an edge it causes is dated at the crossing, as `adc_bridge` does. `low` and `high` are the
/// band edges in the units of `sample` ([`AdcLaw::terms`]). A tracking
/// converter declares each band edge as a threshold of its own crossing
/// function, the `threshold`-th edge first low then high; a fixed one
/// declares the band as one threshold, and the located threshold is the edge
/// crossed.
#[cfg(feature = "veriloga")]
fn located_term(
    ctx: &CmContext,
    port: &str,
    index: usize,
    tracking: bool,
    sample: Value,
    low: Value,
    high: Value,
) -> Option<(Value, Value)> {
    let (edge, located) = if tracking {
        let (threshold, located) = (0..2).find_map(|threshold| {
            Some((threshold, ctx.located_crossing(port, index, threshold)?))
        })?;
        (if threshold == 0 { low } else { high }, located)
    } else {
        let located = ctx.located_crossing(port, index, 0)?;
        (located.threshold, located)
    };
    if ctx.time < located.time {
        return None;
    }
    // An unknown state on the far side is the band's entry: through its low
    // edge from below, or through its high edge from above.
    let rising = match located.state {
        DigitalState::One => true,
        DigitalState::Zero => false,
        _ => edge == low && low != high,
    };
    let term = if rising {
        sample.max(edge.next_up())
    } else {
        sample.min(edge.next_down())
    };
    Some((term, located.time))
}

/// Where an A/D element's input crossed the band edge that changes its
/// decision or starts its timeout, on the chord from the accepted sample to
/// `sample`, when no coupled run's root locates its crossings.
///
/// A connect-rule converter is a Verilog-AMS connect module, and its edges
/// are `@(cross(...))` events: the event occurs at the threshold crossing,
/// within the crossing's time tolerance (VAMS-LRM 2.4 5.10.3.1), not at the
/// first accepted point past it, which is ngspice's `adc_bridge` law. So the
/// converter dates its edge at the chord's crossing, and its
/// `candidate_event_time` asks the stepper to land there when
/// the crossing lies further inside the step than the endpoint window. Only a
/// sample past the edge has crossed it, as a `cross()` event fires only past
/// its root. A sample that reads short of the edge, by a rounding at the
/// landing or by a curved signal's chord, locates nothing: the converter
/// holds by it, and the next step finds the crossing from it, one solver
/// floor on where the chord puts it nearer than that. Decided short, an edge
/// would be published before the signal crossed, for a later sample still
/// short to take back. A crossing whose samples both rest on the edge to
/// within resolution has no instant to land on and is decided by the sample
/// ([`crossing_below_resolution`]).
///
/// `time` is the crossing and `landing` the step the converter requests.
fn chord_crossing(
    ctx: &CmContext,
    band: AnalogBandLaw,
    slots: AdcSlots,
    index: usize,
    (sample, low, high): (Value, Value, Value),
    previous_high: Value,
) -> Option<ChordCrossing> {
    let start = ctx.time_prev;
    let span = ctx.time - start;
    let stepped = span > 0.0 && span.is_finite() && start >= 0.0;
    if !slots.locates_crossings
        || ctx.has_coupled_crossing_root()
        || !ctx.is_transient()
        || !stepped
    {
        return None;
    }
    let held = match ctx.int_state(index) {
        0 => Some(DigitalState::Zero),
        1 => Some(DigitalState::One),
        ADC_UNINITIALIZED_STATE => return None,
        _ => None,
    };
    let accepted = ctx.state_prev(slots.state + index);
    if accepted == sample && previous_high == high {
        return None;
    }
    // For a tracking converter the samples already follow the low edge.
    // If the band width moves, the upper edge has its own chord: compare
    // the distance to that edge at each endpoint, just as a coupled root does.
    let mut edges = [(accepted, sample, low), (accepted, sample, high)];
    if previous_high != high {
        edges[1] = (accepted - previous_high, sample - high, 0.0);
    }
    // A chord spanning the band must visit the near edge first.
    let order = if accepted >= previous_high {
        [1, 0]
    } else {
        [0, 1]
    };
    for which in order {
        let (before, after, edge) = edges[which];
        let motion = after - before;
        if motion == 0.0 || !motion.is_finite() {
            continue;
        }
        // How far along the motion the edge lies past the accepted sample,
        // and how far the sample lies past the edge.
        let ahead = (edge - before) * motion.signum();
        let past = (after - edge) * motion.signum();
        if ahead < 0.0 || past <= 0.0 {
            continue;
        }
        // Inside the band a timed input holds its old bit. Its deadline
        // still starts at entry. Pure hysteresis has no such deadline:
        // even a chord spanning both thresholds decides at the far edge.
        let toward_band = if which == 0 {
            motion > 0.0
        } else {
            motion < 0.0
        };
        let entering = low < high && toward_band && band.timeout > 0.0;
        if entering {
            if band.timeout.is_infinite() || held.is_none() {
                continue;
            }
        } else {
            let Some((state, _)) = band.decision(sample, Some(accepted), held, low, high, false)
            else {
                continue;
            };
            if Some(state) == held {
                continue;
            }
        }
        if crossing_below_resolution(before, after, edge) {
            return None;
        }
        if entering && ahead == 0.0 {
            // A sample resting on the edge can stay there for many steps.
            // Chasing it a solver floor at a time would stall the run.
            // Land on the timeout, or use the far edge if it comes first.
            let deadline = band.deadline(start);
            let window = endpoint_root_window(ctx.time, start, ctx.coincidence);
            let (from, to, exit) = edges[1 - which];
            if (to - exit) * motion.signum() > 0.0
                && threshold_crossing_time(ctx.time, start, span, from, to, exit) <= deadline
            {
                continue;
            }
            return Some(ChordCrossing {
                time: start,
                landing: (deadline > start + window).then_some(deadline),
            });
        }
        return Some(ChordCrossing::at(ctx, before, after, edge));
    }
    None
}

/// A crossing [`chord_crossing`] located.
struct ChordCrossing {
    time: Value,
    landing: Option<Value>,
}

impl ChordCrossing {
    fn at(ctx: &CmContext, before: Value, after: Value, edge: Value) -> Self {
        let start = ctx.time_prev;
        // Leaving an exact threshold dates the edge at the accepted point.
        // Sample just beyond it so a following band exit or a downstream
        // gate delay cannot pass before this change is published. Timed
        // band entry has its own deadline handling in chord_crossing.
        let time = if before == edge {
            start
        } else {
            threshold_crossing_time(ctx.time, start, ctx.time - start, before, after, edge)
        };
        let window = endpoint_root_window(ctx.time, start, ctx.coincidence);
        let landing = (before == edge || ctx.time - time > window)
            .then(|| root_landing(time, start, first_landing_after(start, ctx.coincidence)));
        Self { time, landing }
    }
}

/// A live supply crossing its power threshold is independent of any input.
/// Coupled runs already locate this root on the supply port.
fn power_crossing(
    ctx: &CmContext,
    minimum: Value,
    previous_supply: Option<Value>,
    supply: Option<Value>,
) -> Option<ChordCrossing> {
    let (before, after) = previous_supply.zip(supply)?;
    if minimum <= 0.0
        || (before < minimum) == (after < minimum)
        || ctx.has_coupled_crossing_root()
        || !ctx.is_transient()
        || ctx.time_prev < 0.0
        || ctx.time <= ctx.time_prev
        || ctx.int_state(0) == ADC_UNINITIALIZED_STATE
        || crossing_below_resolution(before, after, minimum)
    {
        return None;
    }
    Some(ChordCrossing::at(ctx, before, after, minimum))
}

/// Without a coupled run there is no root to locate a crossing.
#[cfg(not(feature = "veriloga"))]
fn located_term(
    _ctx: &CmContext,
    _port: &str,
    _index: usize,
    _tracking: bool,
    _sample: Value,
    _low: Value,
    _high: Value,
) -> Option<(Value, Value)> {
    None
}

/// Whether a tracking converter is unpowered where a coupled run's root
/// located its supply crossing `vsupmin`, and the instant the X that loss
/// publishes is dated at; `None` reads the sampled supply. On or past the
/// crossing the supply is on its far side. See [`located_term`].
#[cfg(feature = "veriloga")]
fn located_power(ctx: &CmContext, supply: Option<Value>) -> Option<(bool, Value)> {
    supply?;
    let located = ctx.located_crossing("sup", 0, 0)?;
    (ctx.time >= located.time).then_some((located.state != DigitalState::One, located.time))
}

/// Without a coupled run there is no root to locate a crossing.
#[cfg(not(feature = "veriloga"))]
fn located_power(_ctx: &CmContext, _supply: Option<Value>) -> Option<(bool, Value)> {
    None
}

/// The connect-rule analog-to-digital converter.
///
/// `tracking` is the live-supply form, with a `sup` port.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct ConnectAdc {
    #[doc(hidden)]
    pub tracking: bool,
}

const ADC_SLOTS: AdcSlots = AdcSlots {
    input: "in",
    output: "out",
    state: 0,
    locates_crossings: true,
};

impl CodeModel for ConnectAdc {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    fn name(&self) -> &str {
        if self.tracking {
            "__rspice_connect_tracking_adc"
        } else {
            "__rspice_connect_adc"
        }
    }

    fn description(&self) -> &str {
        "Connect-rule analog to digital converter"
    }

    fn decides_by_located_crossing(&self) -> bool {
        true
    }

    fn ports(&self) -> &[PortSpec] {
        static TRACKING: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        if self.tracking {
            TRACKING.get_or_init(|| with_supply_port(AdcBridge.ports()))
        } else {
            AdcBridge.ports()
        }
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMS: std::sync::OnceLock<Vec<ParamSpec>> = std::sync::OnceLock::new();
        PARAMS.get_or_init(|| {
            let mut params = adc_parameters();
            params.push(supply_min_parameter());
            params
        })
    }

    fn analog_input_thresholds(&self, ctx: &CmContext) -> CmResult<Vec<AnalogInputThreshold>> {
        let Reading { width, law } = Reading::adc(ctx, self.name(), self.tracking)?;
        Ok(law.thresholds(ADC_SLOTS.input, width, self.tracking))
    }

    fn analog_threshold_input(
        &self,
        ctx: &CmContext,
        port: &str,
        element: usize,
        input: Value,
    ) -> Value {
        self.analog_threshold_input_at(ctx, port, element, 0, input)
    }

    fn analog_threshold_input_at(
        &self,
        ctx: &CmContext,
        port: &str,
        _element: usize,
        threshold: usize,
        input: Value,
    ) -> Value {
        if !self.tracking || port.eq_ignore_ascii_case("sup") {
            return input;
        }
        match Reading::adc(ctx, self.name(), self.tracking) {
            Ok(Reading { law, .. }) => law.crossing(tracked_supply(ctx), threshold, input),
            Err(_) => input,
        }
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let width = bridge_vector_width(ctx, self.name())?;
        init_adc(ctx, ADC_SLOTS, width, self.tracking);
        Ok(())
    }

    fn starts_from_initial_sample(&self) -> bool {
        // Even a fixed threshold needs the sampled input for its first chord.
        true
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Reading { width, law } = Reading::adc(ctx, self.name(), self.tracking)?;
        evaluate_adc(ctx, law, self.tracking, ADC_SLOTS, width)
    }

    /// A probe reads the input and commits nothing: no output, state or event.
    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    /// The landing just past the earliest crossing [`chord_crossing`]
    /// located inside the step ([`root_landing`]), where it lies further
    /// inside than the endpoint window and a landing can still be made.
    fn candidate_event_time(&self, ctx: &CmContext) -> Option<Value> {
        let Reading { width, law } = Reading::adc(ctx, self.name(), self.tracking).ok()?;
        adc_candidate_event_time(ctx, law, self.tracking, ADC_SLOTS, width)
    }
}

/// The landing just past the earliest crossing an A/D half's
/// [`chord_crossing`] located inside the step ([`root_landing`]), where it
/// lies further inside than the endpoint window and a landing can still be
/// made.
fn adc_candidate_event_time(
    ctx: &CmContext,
    law: AdcLaw,
    tracking: bool,
    slots: AdcSlots,
    width: usize,
) -> Option<Value> {
    let supply = tracking.then(|| tracked_supply(ctx));
    let previous_supply = slots.previous_supply(ctx, width, supply);
    let (_, _, previous_high) = law.terms(0.0, previous_supply);
    let power = power_crossing(ctx, law.supply_min, previous_supply, supply);
    (0..width)
        .filter_map(|index| {
            let terms = law.terms(analog_vector_input_value(ctx, slots.input, index), supply);
            chord_crossing(ctx, law.band, slots, index, terms, previous_high)
        })
        .chain(power)
        .filter_map(|crossing| crossing.landing.filter(|&landing| landing < ctx.time))
        .reduce(Value::min)
}

//=============================================================================
// D/A
//=============================================================================

/// A driver's strength, in IEEE 1364's order. XSPICE values reach only
/// strong, pull (`Resistive`), high impedance and undetermined; supply and
/// weak come from an HDL port's drive ([`classify_drive`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConverterStrength {
    Supply,
    Strong,
    Pull,
    Weak,
    HighZ,
    Undetermined,
}

/// A driver's logic state as a D/A converts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriveState {
    Zero,
    One,
    Unknown,
    HighZ,
}

/// A digital value as a state and a strength. A state that names its own
/// strength (`0r`, `1z`, ...) is authoritative over the value's strength.
fn classify(value: DigitalValue) -> (DriveState, ConverterStrength) {
    use ConverterStrength as S;
    let strength = match value.strength {
        DigitalStrength::Strong => S::Strong,
        DigitalStrength::Resistive => S::Pull,
        DigitalStrength::HighZ => S::HighZ,
        DigitalStrength::Undetermined => S::Undetermined,
    };
    match value.state {
        DigitalState::Zero => (DriveState::Zero, strength),
        DigitalState::One => (DriveState::One, strength),
        DigitalState::Unknown => (DriveState::Unknown, strength),
        DigitalState::ZeroR => (DriveState::Zero, S::Pull),
        DigitalState::OneR => (DriveState::One, S::Pull),
        DigitalState::UnknownR => (DriveState::Unknown, S::Pull),
        DigitalState::ZeroZ => (DriveState::Zero, S::HighZ),
        DigitalState::OneZ => (DriveState::One, S::HighZ),
        DigitalState::UnknownZ => (DriveState::Unknown, S::HighZ),
        DigitalState::HighZ => (DriveState::HighZ, S::HighZ),
    }
}

/// An HDL port's drive as a state and a strength: the state of the XSPICE
/// value it maps to, at the drive's own strength level, so a supply or weak
/// drive keeps its resistance. Large converts as pull, and medium and small
/// as weak, the nearest levels with a resistance of their own. An `L` or an
/// `H` — what a `bufif` whose control is `x` drives — is the logic value `x`
/// (IEEE 1364-2005 section 7.10.2), at the strength of the end it drives; `z`
/// converts as XSPICE reads it.
fn classify_drive(drive: BitDrive) -> (DriveState, ConverterStrength) {
    use ConverterStrength as S;
    use DigitalStrengthLevel as L;
    let level = |level: L| match level {
        L::Supply => S::Supply,
        L::Strong => S::Strong,
        L::Pull | L::Large => S::Pull,
        L::Weak | L::Medium | L::Small => S::Weak,
        L::HighZ => S::HighZ,
    };
    let (state, strength) = classify(logic_map::xspice_value(drive));
    match (drive.value, drive.zero, drive.one) {
        (FourStateBit::Zero, zero, _) => (state, level(zero)),
        (FourStateBit::One, _, one) => (state, level(one)),
        (FourStateBit::Unknown, zero, one) if zero != L::HighZ || one != L::HighZ => {
            (DriveState::Unknown, level(zero.max(one)))
        }
        _ => (state, strength),
    }
}

/// What an element drives toward, as persisted: a state, or unpowered.
const TARGET_ZERO: Value = 0.0;
const TARGET_ONE: Value = 1.0;
const TARGET_UNKNOWN: Value = 2.0;
const TARGET_HIGH_Z: Value = 3.0;
const TARGET_UNPOWERED: Value = 4.0;
// A moving rail can reverse the ordering of the endpoints of an X or Z
// change. Remember its original direction in the existing target slot.
// Plain X/Z codes retain their meaning, including in older checkpoints.
const TARGET_X_RISE: Value = 5.0;
const TARGET_X_FALL: Value = 6.0;
const TARGET_Z_RISE: Value = 7.0;
const TARGET_Z_FALL: Value = 8.0;
/// An element no evaluation has committed yet.
const TARGET_UNCOMMITTED: Value = -1.0;

fn target_code(state: DriveState) -> Value {
    match state {
        DriveState::Zero => TARGET_ZERO,
        DriveState::One => TARGET_ONE,
        DriveState::Unknown => TARGET_UNKNOWN,
        DriveState::HighZ => TARGET_HIGH_Z,
    }
}

/// The D/A law from an instance's parameters.
#[derive(Debug, Clone, Copy)]
struct DacLaw {
    low: Level,
    high: Level,
    unknown: Level,
    released: Level,
    r_low: Value,
    r_high: Value,
    r_unknown: Value,
    r_released: Value,
    r_supply: Value,
    r_pull: Value,
    r_weak: Value,
    rise: Value,
    fall: Value,
    delay: Value,
    supply_min: Value,
}

impl DacLaw {
    fn from_params(ctx: &CmContext, model: &str, tracking: bool) -> CmResult<Self> {
        let low = level_param(ctx, model, "vlo", tracking, false)?;
        let high = level_param(ctx, model, "vhi", tracking, true)?;
        let unknown = if ctx.param_was_provided("vx") {
            Level::volts(finite_bridge_param(ctx, model, "vx")?)
        } else {
            low.midpoint(high)
        };
        let released = if ctx.param_was_provided("vz") {
            Level::volts(finite_bridge_param(ctx, model, "vz")?)
        } else {
            unknown
        };
        let r_low = resistance_param(ctx, model, "rlo", false)?;
        let r_high = resistance_param(ctx, model, "rhi", false)?;
        let strong = r_low.min(r_high);
        let derived = |name: &str, default: Value| {
            if ctx.param_was_provided(name) {
                resistance_param(ctx, model, name, false)
            } else {
                Ok(default)
            }
        };
        Ok(Self {
            low,
            high,
            unknown,
            released,
            r_low,
            r_high,
            r_unknown: derived("rx", strong)?,
            r_released: resistance_param(ctx, model, "rz", true)?,
            r_supply: derived("rsup", strong / 10.0)?,
            r_pull: resistance_param(ctx, model, "rpull", false)?,
            r_weak: resistance_param(ctx, model, "rweak", false)?,
            rise: time_param(ctx, model, "trise")?,
            fall: time_param(ctx, model, "tfall")?,
            delay: time_param(ctx, model, "tdelay")?,
            supply_min: supply_min_param(ctx, model)?,
        })
    }

    /// The output resistance of a driver in `state` at `strength`.
    pub(crate) fn resistance(&self, state: DriveState, strength: ConverterStrength) -> Value {
        use ConverterStrength as S;
        match (state, strength) {
            (DriveState::HighZ, _) | (_, S::HighZ) => self.r_released,
            (DriveState::Zero | DriveState::One, S::Supply) => self.r_supply,
            (DriveState::Zero, S::Strong) => self.r_low,
            (DriveState::One, S::Strong) => self.r_high,
            (_, S::Pull) => self.r_pull,
            (_, S::Weak) => self.r_weak,
            (DriveState::Unknown, S::Supply | S::Strong) | (_, S::Undetermined) => self.r_unknown,
        }
    }

    fn level(&self, target: Value) -> Level {
        if target == TARGET_ONE {
            self.high
        } else if target == TARGET_UNKNOWN {
            self.unknown
        } else if target == TARGET_HIGH_Z {
            self.released
        } else {
            self.low
        }
    }

    /// The full duration of a change toward `target` from `from`: `trise`
    /// for a rise and `tfall` for a fall, whatever the swing.
    fn duration(&self, from: Level, target: Value, supply: Option<Value>) -> Value {
        if target == TARGET_ONE {
            self.rise
        } else if target == TARGET_ZERO || target == TARGET_UNPOWERED {
            self.fall
        } else if self.level(target).at(supply) >= from.at(supply) {
            self.rise
        } else {
            self.fall
        }
    }
}

fn conductance(resistance: Value) -> Value {
    if resistance.is_infinite() {
        0.0
    } else {
        1.0 / resistance
    }
}

/// Per-element D/A state stride: start time, start level (absolute,
/// fraction), target, and the conductances from and to.
const DAC_STATE_STRIDE: usize = 6;

/// One element's change: from `from` with conductance `g_from` at `start`,
/// to `target` with `g_to`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Change {
    start: Value,
    from: Level,
    target: Value,
    duration: Value,
    g_from: Value,
    g_to: Value,
}

impl Change {
    fn settled(time: Value, level: Level, target: Value, conductance: Value) -> Self {
        Self {
            start: time,
            from: level,
            target,
            duration: 0.0,
            g_from: conductance,
            g_to: conductance,
        }
    }

    fn accepted(ctx: &CmContext, base: usize, law: &DacLaw, supply: Option<Value>) -> Self {
        let from = Level {
            absolute: ctx.state_prev(base + 1),
            fraction: ctx.state_prev(base + 2),
        };
        let (target, duration) = match ctx.state_prev(base + 3) {
            TARGET_X_RISE => (TARGET_UNKNOWN, law.rise),
            TARGET_X_FALL => (TARGET_UNKNOWN, law.fall),
            TARGET_Z_RISE => (TARGET_HIGH_Z, law.rise),
            TARGET_Z_FALL => (TARGET_HIGH_Z, law.fall),
            target => (target, law.duration(from, target, supply)),
        };
        Self {
            start: ctx.state_prev(base),
            from,
            target,
            duration,
            g_from: ctx.state_prev(base + 4),
            g_to: ctx.state_prev(base + 5),
        }
    }

    fn store(self, ctx: &mut CmContext, base: usize, law: &DacLaw) {
        let target =
            if law.rise != law.fall && self.from.fraction != law.level(self.target).fraction {
                match (self.target, self.duration == law.rise) {
                    (TARGET_UNKNOWN, true) => TARGET_X_RISE,
                    (TARGET_UNKNOWN, false) => TARGET_X_FALL,
                    (TARGET_HIGH_Z, true) => TARGET_Z_RISE,
                    (TARGET_HIGH_Z, false) => TARGET_Z_FALL,
                    _ => self.target,
                }
            } else {
                self.target
            };
        ctx.set_state(base, self.start);
        ctx.set_state(base + 1, self.from.absolute);
        ctx.set_state(base + 2, self.from.fraction);
        ctx.set_state(base + 3, target);
        ctx.set_state(base + 4, self.g_from);
        ctx.set_state(base + 5, self.g_to);
    }

    fn progress(self, time: Value) -> Value {
        if time <= self.start {
            0.0
        } else if self.duration <= 0.0 {
            1.0
        } else {
            ((time - self.start) / self.duration).min(1.0)
        }
    }

    /// The level and conductance at `time`. At the change's own instant both
    /// are still the left limit: the solution at an edge is computed with
    /// the drive from before it.
    fn drive_at(self, time: Value, law: &DacLaw) -> (Level, Value) {
        if time <= self.start {
            return (self.from, self.g_from);
        }
        let progress = self.progress(time);
        let level = self.from.toward(law.level(self.target), progress);
        // Releasing and seizing the net are switches at the edge instant;
        // between two driven states the conductance moves with the level.
        let conductance = if self.g_from == 0.0 || self.g_to == 0.0 || progress >= 1.0 {
            self.g_to
        } else {
            self.g_from + progress * (self.g_to - self.g_from)
        };
        (level, conductance)
    }
}

/// One D/A element's drive at the present evaluation, and the change it is
/// on. A pure read of the context, so the Jacobian and the noise analysis
/// can ask for it without committing an evaluation.
#[derive(Debug, Clone, Copy)]
struct DacDrive {
    change: Change,
    level: Level,
    conductance: Value,
    /// The start of a change still waiting out `tdelay`.
    pending: Option<Value>,
}

/// Where a D/A half reads its drivers and the node it drives.
#[derive(Debug, Clone, Copy)]
struct DacSlots {
    input: &'static str,
    /// The analog input that reads the driven node, if any: a converter that
    /// seizes the net starts its change from the node's voltage.
    sense: Option<&'static str>,
}

/// The driver an element converts, and when it last changed.
///
/// The circuit fills a per-element driver view when the element converts
/// one driver of a shared net (a D/A tapping each driver of an XSPICE node)
/// or the other drivers of an inout port (the bidirectional converter, whose
/// own receiving half drives the same net). Without one, the element converts
/// its input as resolved.
fn driver_input(ctx: &CmContext, slots: DacSlots, index: usize) -> (DigitalValue, Option<Value>) {
    match ctx.other_digital_drivers(slots.input, index) {
        Some((value, time)) => (value, Some(time)),
        None => (
            digital_vector_input_value(ctx, slots.input, index),
            ctx.input_digital_vector_event_time(slots.input, index),
        ),
    }
}

// The supply is common to all drivers. Keep its last accepted voltage and
// the instant power changed after both halves' per-element state.
// The layout must stay valid when a sweep changes tdelay or vsupmin.
fn init_dac_power(ctx: &mut CmContext, tracking: bool) {
    if tracking {
        ctx.allocate_states(ctx.accepted_states().len() + 2);
    }
}

// Older checkpoints stored an off flag and a nonnegative timestamp. Negate
// the timestamp (including zero) to distinguish a voltage from that flag
// without losing a time bit or changing the two-slot layout.
fn dac_previous_supply(ctx: &CmContext) -> Option<Value> {
    let &[voltage, stamp] = ctx.accepted_states().last_chunk()?;
    stamp.is_sign_negative().then_some(voltage)
}

fn power_event(ctx: &CmContext, minimum: Value, off: bool) -> Value {
    let base = ctx.accepted_states().len() - 2;
    let was_off = dac_previous_supply(ctx).map_or_else(
        || ctx.state_prev(base) != 0.0,
        |voltage| minimum > 0.0 && voltage < minimum,
    );
    if was_off == off {
        ctx.state_prev(base + 1).abs()
    } else {
        ctx.time
    }
}

fn dac_drive(
    ctx: &CmContext,
    law: &DacLaw,
    slots: DacSlots,
    index: usize,
    supply: Option<Value>,
) -> DacDrive {
    let base = index * DAC_STATE_STRIDE;
    let unpowered = unpowered(supply, law.supply_min);
    let (input, event) = driver_input(ctx, slots, index);
    let (target, g_target) = if unpowered {
        (TARGET_UNPOWERED, conductance(law.r_unknown))
    } else {
        let (state, strength) = match ctx.input_hdl_drive(slots.input, index) {
            Some(drive) => classify_drive(drive),
            None => classify(input),
        };
        (
            target_code(state),
            conductance(law.resistance(state, strength)),
        )
    };
    let settled = |time| Change::settled(time, law.level(target), target, g_target);
    let held = |change: Change| {
        let (level, conductance) = change.drive_at(ctx.time, law);
        DacDrive {
            change,
            level,
            conductance,
            pending: None,
        }
    };
    if !ctx.is_transient() || ctx.time == 0.0 {
        return held(settled(ctx.time));
    }
    let accepted = Change::accepted(ctx, base, law, supply);
    if accepted.target == TARGET_UNCOMMITTED && event.is_none_or(|time| time <= 0.0) {
        return held(settled(ctx.time));
    }
    if target == accepted.target && g_target == accepted.g_to {
        return held(accepted);
    }
    // A supply change has no digital timestamp. Reuse the first accepted
    // crossing while its delay runs, even if the old drive is still ramping.
    let power_changed = target == TARGET_UNPOWERED || accepted.target == TARGET_UNPOWERED;
    let event = if power_changed {
        let at = power_event(ctx, law.supply_min, unpowered);
        if unpowered {
            at
        } else {
            // A newer input during recovery still gets its own delay.
            event.map_or(at, |edge| at.max(edge))
        }
    } else {
        event.unwrap_or(ctx.time)
    };
    let start = event + law.delay;
    if ctx.is_ahead(start) {
        return DacDrive {
            pending: Some(start),
            ..held(accepted)
        };
    }
    let (left_level, g_from) = accepted.drive_at(start, law);
    let from = match slots.sense {
        Some(sense) if g_from == 0.0 => ctx
            .input_analog_vector_values(sense)
            .and_then(|values| values.get(index))
            .map_or(left_level, |value| Level::volts(value.value)),
        _ => left_level,
    };
    held(Change {
        start,
        from,
        target,
        duration: law.duration(from, target, supply),
        g_from,
        g_to: g_target,
    })
}

fn init_dac(ctx: &mut CmContext, width: usize, model: &str) -> CmResult<usize> {
    let count = width
        .checked_mul(DAC_STATE_STRIDE)
        .ok_or_else(|| CmError::InvalidPortConnection(format!("{model} width is too large")))?;
    ctx.allocate_states(count);
    for index in 0..width {
        ctx.set_initial_state(index * DAC_STATE_STRIDE + 3, TARGET_UNCOMMITTED);
    }
    Ok(count)
}

fn evaluate_dac(
    ctx: &mut CmContext,
    law: &DacLaw,
    tracking: bool,
    slots: DacSlots,
    width: usize,
) -> CmResult<()> {
    let supply = tracking.then(|| tracked_supply(ctx));
    let commit = ctx.evaluation_phase() != EvaluationPhase::RollbackableProbe;
    if commit
        && (law.supply_min > 0.0 || slots.sense.is_some())
        && let Some(voltage) = supply
    {
        let off = unpowered(supply, law.supply_min);
        let at = power_event(ctx, law.supply_min, off);
        let base = ctx.accepted_states().len() - 2;
        ctx.set_state(base, voltage);
        ctx.set_state(base + 1, -at);
    }
    for index in 0..width {
        let drive = dac_drive(ctx, law, slots, index, supply);
        if commit {
            drive.change.store(ctx, index * DAC_STATE_STRIDE, law);
            if ctx.is_transient() {
                request_dac_breakpoints(ctx, law, drive);
            }
        }
        let voltage = drive.level.at(supply);
        ctx.set_output_vector_element_with_partial(
            "out",
            index,
            -drive.conductance * voltage,
            drive.conductance,
        )?;
    }
    Ok(())
}

/// The instants the stepper must land on: a delayed start, the end of a
/// ramp, and the completion of a zero-duration edge.
fn request_dac_breakpoints(ctx: &mut CmContext, law: &DacLaw, drive: DacDrive) {
    // A delayed change waits on the one still in force, which may itself be
    // ramping toward an end of its own.
    if let Some(start) = drive.pending {
        ctx.request_breakpoint(start);
    }
    let change = drive.change;
    let level_changes = change.from.differs_from(law.level(change.target));
    let conductance_changes = change.g_from != change.g_to;
    if !level_changes && !conductance_changes {
        return;
    }
    // A strength change moves a loaded node even at a fixed drive level.
    // Match drive_at: finite conductances ramp, a release or seize switches
    // immediately even when the level itself has a finite transition time.
    let switches = conductance_changes && (change.g_from == 0.0 || change.g_to == 0.0);
    let duration = change.duration;
    if duration > 0.0 && (level_changes || !switches) {
        let end = change.start + duration;
        if ctx.is_ahead(end) {
            ctx.request_breakpoint(end);
        }
    }
    if duration == 0.0 || switches {
        let done = change.start + OFFICIAL_BRIDGE_TIMING_MIN;
        if ctx.is_ahead(done) {
            ctx.request_edge_completion(done);
        }
    }
}

/// The supply partial of a tracking D/A element's output current
/// `G·(V(out) − level)`: `−G·fraction`.
fn dac_supply_partials(
    ctx: &CmContext,
    law: CmResult<DacLaw>,
    tracking: bool,
    slots: DacSlots,
    output_port: &str,
    index: usize,
) -> Vec<(String, Value)> {
    if !tracking || !output_port.eq_ignore_ascii_case("out") {
        return Vec::new();
    }
    let Ok(law) = law else {
        return Vec::new();
    };
    let drive = dac_drive(ctx, &law, slots, index, Some(tracked_supply(ctx)));
    if drive.conductance == 0.0 {
        return Vec::new();
    }
    vec![("sup".to_string(), -drive.conductance * drive.level.fraction)]
}

/// Every element not released is its level behind a physical resistance,
/// and so noisy at the circuit temperature.
fn dac_noise_conductances(
    ctx: &CmContext,
    law: &DacLaw,
    tracking: bool,
    slots: DacSlots,
    width: usize,
) -> Vec<(usize, Value)> {
    let supply = tracking.then(|| tracked_supply(ctx));
    (0..width)
        .filter_map(|index| {
            let conductance = dac_drive(ctx, law, slots, index, supply).conductance;
            (conductance > 0.0 && conductance.is_finite()).then_some((index, conductance))
        })
        .collect()
}

/// Every element whose driver is x. One that has lost its supply drives its
/// unpowered level whatever the driver says.
fn dac_unknown_outputs(
    ctx: &CmContext,
    law: &DacLaw,
    tracking: bool,
    slots: DacSlots,
    width: usize,
) -> Vec<UnknownOutput> {
    let supply = tracking.then(|| tracked_supply(ctx));
    if unpowered(supply, law.supply_min) {
        return Vec::new();
    }
    (0..width)
        .filter_map(|index| {
            let (input, event) = driver_input(ctx, slots, index);
            let (state, _) = match ctx.input_hdl_drive(slots.input, index) {
                Some(drive) => classify_drive(drive),
                None => classify(input),
            };
            (state == DriveState::Unknown).then(|| UnknownOutput {
                element: index,
                level: law.unknown.at(supply),
                from_start: event.is_none_or(|time| time <= 0.0),
            })
        })
        .collect()
}

/// The thresholds a D/A declares: only where a tracking one loses power.
fn dac_thresholds(
    ctx: &CmContext,
    model: &str,
    tracking: bool,
) -> CmResult<Vec<AnalogInputThreshold>> {
    let supply_min = supply_min_param(ctx, model)?;
    Ok(if tracking && supply_min > 0.0 {
        vec![supply_threshold(
            supply_min,
            AnalogThresholdBehavior::Hysteresis,
        )]
    } else {
        Vec::new()
    })
}

fn conductance_output(ports: &mut [PortSpec], name: &str) {
    for port in ports.iter_mut().filter(|port| port.name == name) {
        port.default_type = PortType::Conductance;
        port.allowed_types = vec![PortType::Conductance, PortType::DifferentialConductance];
    }
}

/// The connect-rule digital-to-analog converter. Each element is one driver
/// behind its own Thevenin source; see the module documentation.
///
/// `tracking` is the live-supply form, with a `sup` port.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct ConnectDac {
    #[doc(hidden)]
    pub tracking: bool,
}

const DAC_SLOTS: DacSlots = DacSlots {
    input: "in",
    sense: None,
};

impl CodeModel for ConnectDac {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    fn name(&self) -> &str {
        if self.tracking {
            "__rspice_connect_tracking_dac"
        } else {
            "__rspice_connect_dac"
        }
    }

    fn description(&self) -> &str {
        "Connect-rule digital to analog converter"
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        static TRACKING: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        let ports = || {
            let mut ports = DacBridge.ports().to_vec();
            conductance_output(&mut ports, "out");
            ports
        };
        if self.tracking {
            TRACKING.get_or_init(|| with_supply_port(&ports()))
        } else {
            PORTS.get_or_init(ports)
        }
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMS: std::sync::OnceLock<Vec<ParamSpec>> = std::sync::OnceLock::new();
        PARAMS.get_or_init(|| {
            let mut params = dac_parameters();
            params.push(supply_min_parameter());
            params
        })
    }

    fn analog_input_thresholds(&self, ctx: &CmContext) -> CmResult<Vec<AnalogInputThreshold>> {
        dac_thresholds(ctx, self.name(), self.tracking)
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let width = bridge_vector_width(ctx, self.name())?;
        init_dac(ctx, width, self.name())?;
        init_dac_power(ctx, self.tracking);
        Ok(())
    }

    fn starts_from_initial_sample(&self) -> bool {
        self.tracking
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let Reading { width, law } = Reading::dac(ctx, self.name(), self.tracking)?;
        evaluate_dac(ctx, &law, self.tracking, DAC_SLOTS, width)
    }

    fn probe_writes_only_outputs(&self) -> bool {
        self.tracking
    }

    fn candidate_event_time(&self, ctx: &CmContext) -> Option<Value> {
        if !self.tracking {
            return None;
        }
        let law = Reading::dac(ctx, self.name(), self.tracking).ok()?.law;
        power_crossing(
            ctx,
            law.supply_min,
            dac_previous_supply(ctx),
            Some(tracked_supply(ctx)),
        )?
        .landing
        .filter(|&landing| landing < ctx.time)
    }

    fn output_vector_input_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        output_index: usize,
    ) -> Vec<(String, Value)> {
        dac_supply_partials(
            ctx,
            Reading::dac(ctx, self.name(), self.tracking).map(|reading| reading.law),
            self.tracking,
            DAC_SLOTS,
            output_port,
            output_index,
        )
    }

    fn excludes_output_from_transient_voltage_lte(&self, port: &str) -> bool {
        port.eq_ignore_ascii_case("out")
    }

    fn converter_noise_conductances(&self, ctx: &CmContext) -> Vec<(usize, Value)> {
        let Ok(Reading { width, law }) = Reading::dac(ctx, self.name(), self.tracking) else {
            return Vec::new();
        };
        dac_noise_conductances(ctx, &law, self.tracking, DAC_SLOTS, width)
    }

    fn unknown_outputs(&self, ctx: &CmContext) -> Vec<UnknownOutput> {
        let Ok(Reading { width, law }) = Reading::dac(ctx, self.name(), self.tracking) else {
            return Vec::new();
        };
        dac_unknown_outputs(ctx, &law, self.tracking, DAC_SLOTS, width)
    }
}

//=============================================================================
// Bidirectional
//=============================================================================

/// The connect-rule bidirectional converter: the D/A, driven by the other
/// drivers of the inout event port `d` and driving `out`, and the A/D reading
/// the same node through `sense` and publishing onto `d`. The D/A converts
/// the drivers other than the converter's own, so the receiving half never
/// feeds back into the driving half. Both halves work at once, so a port
/// driving 0 against a pull-up reads its own V_OL.
///
/// `tracking` is the live-supply form, with a `sup` port both halves read.
#[derive(Debug, Default)]
#[doc(hidden)]
pub struct ConnectBidi {
    #[doc(hidden)]
    pub tracking: bool,
}

const BIDI_DAC_SLOTS: DacSlots = DacSlots {
    input: "d",
    sense: Some("sense"),
};

fn bidi_adc_slots(width: usize) -> AdcSlots {
    AdcSlots {
        input: "sense",
        output: "d",
        state: width * DAC_STATE_STRIDE,
        // Its probe writes only the D/A half's `out` and the A/D half
        // publishes nothing from a probe, so the stepper asks it for a
        // landing as it asks the one-way A/D.
        locates_crossings: true,
    }
}

fn bidi_width(ctx: &CmContext, model: &str) -> CmResult<usize> {
    let width = ctx.port_width("d");
    if width == 0 {
        return Err(CmError::InvalidPortConnection(format!(
            "{model} requires non-empty port vectors"
        )));
    }
    for port in ["out", "sense"] {
        let other = ctx.port_width(port);
        if other != width {
            return Err(CmError::InvalidPortConnection(format!(
                "{model} {port} vector width {other} does not match d vector width {width}"
            )));
        }
    }
    Ok(width)
}

impl CodeModel for ConnectBidi {
    fn checkpoint_support(&self, _ctx: &CmContext) -> XspiceCheckpointSupport {
        XspiceCheckpointSupport::Serializable
    }

    fn small_signal_descriptor(&self, _ctx: &CmContext) -> CmResult<XspiceSmallSignalDescriptor> {
        held_converter_descriptor()
    }

    fn name(&self) -> &str {
        if self.tracking {
            "__rspice_connect_tracking_bidir"
        } else {
            "__rspice_connect_bidir"
        }
    }

    fn description(&self) -> &str {
        "Connect-rule bidirectional converter"
    }

    fn decides_by_located_crossing(&self) -> bool {
        true
    }

    fn ports(&self) -> &[PortSpec] {
        static PORTS: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        static TRACKING: std::sync::OnceLock<Vec<PortSpec>> = std::sync::OnceLock::new();
        let ports = || {
            let mut ports = vec![PortSpec {
                name: "d".to_string(),
                direction: PortDirection::InOut,
                default_type: PortType::Digital,
                allowed_types: vec![PortType::Digital],
                is_vector: true,
                null_allowed: false,
                vector_min_len: Some(1),
                vector_max_len: None,
                description: "The port's drivers in, its receivers out".to_string(),
            }];
            ports.extend(
                ConnectDac { tracking: false }
                    .ports()
                    .iter()
                    .filter(|port| port.name == "out")
                    .cloned(),
            );
            ports.push(PortSpec {
                name: "sense".to_string(),
                direction: PortDirection::In,
                default_type: PortType::Voltage,
                allowed_types: vec![PortType::Voltage, PortType::DifferentialVoltage],
                is_vector: true,
                null_allowed: false,
                vector_min_len: None,
                vector_max_len: None,
                description: "The driven node, read by the receiving half".to_string(),
            });
            ports
        };
        if self.tracking {
            TRACKING.get_or_init(|| with_supply_port(&ports()))
        } else {
            PORTS.get_or_init(ports)
        }
    }

    fn parameters(&self) -> &[ParamSpec] {
        static PARAMS: std::sync::OnceLock<Vec<ParamSpec>> = std::sync::OnceLock::new();
        PARAMS.get_or_init(|| {
            let mut params = adc_parameters();
            params.extend(dac_parameters());
            params.push(supply_min_parameter());
            params
        })
    }

    fn analog_input_thresholds(&self, ctx: &CmContext) -> CmResult<Vec<AnalogInputThreshold>> {
        let reading = BidiReading::of(ctx, self.name(), self.tracking)?;
        let adc = reading.adc(ctx, self.name(), self.tracking)?;
        Ok(adc.thresholds("sense", reading.width, self.tracking))
    }

    fn analog_threshold_input(
        &self,
        ctx: &CmContext,
        port: &str,
        element: usize,
        input: Value,
    ) -> Value {
        self.analog_threshold_input_at(ctx, port, element, 0, input)
    }

    fn analog_threshold_input_at(
        &self,
        ctx: &CmContext,
        port: &str,
        _element: usize,
        threshold: usize,
        input: Value,
    ) -> Value {
        if !self.tracking || port.eq_ignore_ascii_case("sup") {
            return input;
        }
        match BidiReading::of(ctx, self.name(), self.tracking).map(|reading| reading.adc) {
            Ok(Some(adc)) => adc.crossing(tracked_supply(ctx), threshold, input),
            _ => input,
        }
    }

    fn init(&self, ctx: &mut CmContext) -> CmResult<()> {
        let width = bidi_width(ctx, self.name())?;
        let dac_states = init_dac(ctx, width, self.name())?;
        init_adc(ctx, bidi_adc_slots(width), width, self.tracking);
        debug_assert_eq!(bidi_adc_slots(width).state, dac_states);
        init_dac_power(ctx, self.tracking);
        Ok(())
    }

    fn starts_from_initial_sample(&self) -> bool {
        true
    }

    fn evaluate(&self, ctx: &mut CmContext) -> CmResult<()> {
        let reading = BidiReading::of(ctx, self.name(), self.tracking)?;
        let width = reading.width;
        let dac = reading.dac(ctx, self.name(), self.tracking)?;
        evaluate_dac(ctx, &dac, self.tracking, BIDI_DAC_SLOTS, width)?;
        let adc = reading.adc(ctx, self.name(), self.tracking)?;
        evaluate_adc(ctx, adc, self.tracking, bidi_adc_slots(width), width)
    }

    fn output_vector_input_partials(
        &self,
        ctx: &CmContext,
        output_port: &str,
        output_index: usize,
    ) -> Vec<(String, Value)> {
        dac_supply_partials(
            ctx,
            BidiReading::of(ctx, self.name(), self.tracking)
                .and_then(|reading| reading.dac(ctx, self.name(), self.tracking)),
            self.tracking,
            BIDI_DAC_SLOTS,
            output_port,
            output_index,
        )
    }

    fn excludes_output_from_transient_voltage_lte(&self, port: &str) -> bool {
        port.eq_ignore_ascii_case("out")
    }

    /// A probe writes the D/A half's `out` and nothing else: the D/A half
    /// stores its change and asks for its breakpoints only when it commits,
    /// and the A/D half publishes, stores and schedules nothing from a probe.
    /// Neither reads an output the converter wrote: the D/A half reads the
    /// port's other drivers and the sensed node.
    fn probe_writes_only_outputs(&self) -> bool {
        true
    }

    /// The A/D half's landing, as the one-way A/D asks for it
    /// ([`ConnectAdc::candidate_event_time`]). The D/A half drives `out`
    /// from the port's other drivers whichever instant the stepper lands on.
    fn candidate_event_time(&self, ctx: &CmContext) -> Option<Value> {
        let reading = BidiReading::of(ctx, self.name(), self.tracking).ok()?;
        let width = reading.width;
        let law = reading.adc(ctx, self.name(), self.tracking).ok()?;
        adc_candidate_event_time(ctx, law, self.tracking, bidi_adc_slots(width), width)
    }

    fn converter_noise_conductances(&self, ctx: &CmContext) -> Vec<(usize, Value)> {
        let Ok(BidiReading {
            width,
            dac: Some(dac),
            ..
        }) = BidiReading::of(ctx, self.name(), self.tracking)
        else {
            return Vec::new();
        };
        dac_noise_conductances(ctx, &dac, self.tracking, BIDI_DAC_SLOTS, width)
    }

    fn unknown_outputs(&self, ctx: &CmContext) -> Vec<UnknownOutput> {
        let Ok(BidiReading {
            width,
            dac: Some(dac),
            ..
        }) = BidiReading::of(ctx, self.name(), self.tracking)
        else {
            return Vec::new();
        };
        dac_unknown_outputs(ctx, &dac, self.tracking, BIDI_DAC_SLOTS, width)
    }
}
