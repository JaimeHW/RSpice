//! Accepted crossing history and pure analog event evaluation.

use crate::Value;

/// Accepted history for one `cross`, `above`, or `last_crossing` site.
///
/// Generated models keep a separate speculative copy while Newton iterates.
/// Only this accepted image is serialized; a rejected endpoint therefore
/// cannot consume a crossing or change which side of zero the next trial sees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeneratedCrossState {
    pub value: Value,
    pub time: Value,
    pub side: i8,
    pub last_event_time: Value,
    pub last_crossing_time: Value,
    pub initialized: bool,
}

/// Scalar representation used by one accepted-state checkpoint lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeneratedCheckpointLaneType {
    NanForbiddenF64,
    I8AsF64,
    BoolAsF64,
}

impl GeneratedCheckpointLaneType {
    pub const fn identity_tag(self) -> &'static str {
        match self {
            Self::NanForbiddenF64 => "f64:nan-forbidden",
            Self::I8AsF64 => "i8-as-f64",
            Self::BoolAsF64 => "bool-as-f64",
        }
    }
}

/// One ordered lane in an accepted-state checkpoint schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeneratedCheckpointLaneDescriptor {
    pub name: &'static str,
    pub lane_type: GeneratedCheckpointLaneType,
}

impl GeneratedCrossState {
    pub const INITIAL: Self = Self {
        value: 0.0,
        time: 0.0,
        side: 0,
        last_event_time: Value::NEG_INFINITY,
        last_crossing_time: -1.0,
        initialized: false,
    };

    /// Ordered accepted-state schema shared by the runtime serializer and the
    /// offline generator's shape identity.
    pub const CHECKPOINT_SCHEMA: [GeneratedCheckpointLaneDescriptor; 6] = [
        GeneratedCheckpointLaneDescriptor {
            name: "value",
            lane_type: GeneratedCheckpointLaneType::NanForbiddenF64,
        },
        GeneratedCheckpointLaneDescriptor {
            name: "time",
            lane_type: GeneratedCheckpointLaneType::NanForbiddenF64,
        },
        GeneratedCheckpointLaneDescriptor {
            name: "side",
            lane_type: GeneratedCheckpointLaneType::I8AsF64,
        },
        GeneratedCheckpointLaneDescriptor {
            name: "last_event_time",
            lane_type: GeneratedCheckpointLaneType::NanForbiddenF64,
        },
        GeneratedCheckpointLaneDescriptor {
            name: "last_crossing_time",
            lane_type: GeneratedCheckpointLaneType::NanForbiddenF64,
        },
        GeneratedCheckpointLaneDescriptor {
            name: "initialized",
            lane_type: GeneratedCheckpointLaneType::BoolAsF64,
        },
    ];

    /// Scalar checkpoint lane count, derived from [`Self::CHECKPOINT_SCHEMA`].
    pub const CHECKPOINT_LANES: usize = Self::CHECKPOINT_SCHEMA.len();

    #[inline]
    pub fn append_checkpoint_lanes(self, values: &mut Vec<Value>) {
        values.extend_from_slice(&[
            self.value,
            self.time,
            Value::from(self.side),
            self.last_event_time,
            self.last_crossing_time,
            Value::from(u8::from(self.initialized)),
        ]);
    }

    pub fn from_checkpoint_lanes(values: &[Value]) -> Result<Self, String> {
        if values.len() != Self::CHECKPOINT_LANES {
            return Err(format!(
                "generated crossing checkpoint requires {} lanes, found {}",
                Self::CHECKPOINT_LANES,
                values.len()
            ));
        }
        let side = generated_checkpoint_integer("crossing side", values[2])?;
        let initialized = generated_checkpoint_integer("crossing initialized flag", values[5])?;
        if !(-1..=1).contains(&side) {
            return Err(format!(
                "generated crossing checkpoint side must be -1, 0, or 1, got {side}"
            ));
        }
        if !(0..=1).contains(&initialized) {
            return Err(format!(
                "generated crossing checkpoint initialized flag must be 0 or 1, got {initialized}"
            ));
        }
        let state = Self {
            value: values[0],
            time: values[1],
            side: side as i8,
            last_event_time: values[3],
            last_crossing_time: values[4],
            initialized: initialized != 0,
        };
        validate_generated_cross_state(state)?;
        Ok(state)
    }
}

impl Default for GeneratedCrossState {
    fn default() -> Self {
        Self::INITIAL
    }
}

/// Malformed numeric input or accepted history at a generated event site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneratedEventControlError {
    NonFiniteExpression,
    InvalidTime,
    InvalidLastCrossingDirection,
    InvalidAcceptedState,
}

impl std::fmt::Display for GeneratedEventControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NonFiniteExpression => "event expression must be finite",
            Self::InvalidTime => "event evaluation time must be finite and non-negative",
            Self::InvalidLastCrossingDirection => "last_crossing direction must be -1, 0, or 1",
            Self::InvalidAcceptedState => "accepted crossing state is malformed",
        };
        f.write_str(message)
    }
}

impl std::error::Error for GeneratedEventControlError {}

fn generated_checkpoint_integer(name: &str, value: Value) -> Result<i32, String> {
    if !value.is_finite()
        || value.fract() != 0.0
        || value < i32::MIN as Value
        || value > i32::MAX as Value
    {
        return Err(format!(
            "generated {name} checkpoint lane must be a finite integer, got {value}"
        ));
    }
    Ok(value as i32)
}

#[inline]
fn generated_event_side(value: Value) -> i8 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}

pub fn validate_generated_cross_state(state: GeneratedCrossState) -> Result<(), String> {
    // An exact zero may keep the incoming side across an entire plateau.
    // Every recorded event must belong to the accepted history.
    let recorded = |time, missing| time == missing || (0.0..=state.time).contains(&time);
    if !(-1..=1).contains(&state.side)
        || !state.value.is_finite()
        || !state.time.is_finite()
        || state.time < 0.0
        || !recorded(state.last_event_time, Value::NEG_INFINITY)
        || !recorded(state.last_crossing_time, -1.0)
        || (state.value != 0.0 && state.side != generated_event_side(state.value))
        || (!state.initialized && state != GeneratedCrossState::INITIAL)
    {
        return Err("generated accepted crossing state is malformed".to_string());
    }
    Ok(())
}

const DEFAULT_RELATIVE_WINDOW: Value = 64.0 * Value::EPSILON;

#[inline]
fn generated_event_effective_tolerance(requested: Value, scale: Value) -> Value {
    if requested > 0.0 {
        requested
    } else {
        (DEFAULT_RELATIVE_WINDOW * scale).max(Value::MIN_POSITIVE)
    }
}

#[inline]
fn generated_next_time_after(time: Value) -> Value {
    if time == 0.0 {
        Value::from_bits(1)
    } else {
        Value::from_bits(time.to_bits() + 1)
    }
}

/// [`generated_refinement_time`], landing `margin` past the estimate where
/// the interval leaves room for it.
fn generated_refinement_time_past(
    start: Value,
    estimate: Value,
    end: Value,
    margin: Value,
) -> Option<Value> {
    if estimate.is_finite() && end > start {
        let target = estimate.max(start) + margin;
        if target > start && target < end && target > estimate {
            return Some(target);
        }
    }
    generated_refinement_time(start, estimate, end)
}

/// Ask for a real solve before an apparently late secant. A probe lies
/// on a half-integer grid measured from the accepted point. If it is
/// still past the root we can recognize its width and make geometric
/// progress, without carrying speculative state between trials.
#[inline]
fn default_crossing_probe(
    start: Value,
    estimate: Value,
    end: Value,
    minimum_step: Value,
) -> Option<Value> {
    let width = end - start;
    let clock = generated_event_effective_tolerance(0.0, end);
    let resolution = clock.max(minimum_step);
    let roundoff = Value::EPSILON * end;
    let close = end - estimate <= clock;
    if width <= 2.0 * (resolution + roundoff) || (!close && end - estimate >= width * 0.125) {
        return None;
    }
    // A chord still converging gets a coarser probe based on the
    // second-order error of interpolation. A candidate that would fire
    // always gets a clock-scale check, even at large absolute times.
    let coarse = end * DEFAULT_RELATIVE_WINDOW.sqrt();
    let spacing = if !close && width > coarse {
        (coarse / 16.0).max(resolution * 0.5)
    } else {
        resolution * 0.5
    };
    let block = Value::from_bits(spacing.to_bits() & (0x7ff_u64 << 52)).max(Value::MIN_POSITIVE);
    let midpoint = |span: Value| ((span / block).floor() + 0.5) * block;
    let target = if (width - midpoint(width)).abs() <= roundoff {
        // If this point is instead accepted, the remaining width is
        // an integer number of blocks. The next try checks the secant
        // again, even when the original endpoint was already aligned.
        start + midpoint(width * 0.75)
    } else {
        // Leave room for a solve at the original endpoint. When close,
        // the gap is one to one and a half clock intervals.
        let span = if close { width } else { estimate - start };
        start + midpoint(span - resolution.max(block) - 0.5 * block)
    };
    if target <= start
        || target >= end
        || target - start < minimum_step
        || end - target < minimum_step
    {
        Some(start + width * 0.5)
    } else {
        Some(target)
    }
}

/// Where an unconverged crossing in `(start, end)` is resolved next, or `None`
/// when it is resolved as finely as time can be written: the first float
/// after the root estimate, or nothing when that float is `end` itself.
///
/// `end` is then the first instant past the estimated root that time can
/// write, so no landing can sit nearer the root on its far side, whatever the
/// tolerances ask. Sampling the float before `end` instead, to bracket the
/// root, walked a chase back one float per trial for as long as the samples
/// still read past the threshold: each one moved the bracket by a single
/// float while the root estimate, anchored at the far accepted point, stayed
/// in the last interval.
fn generated_refinement_time(start: Value, estimate: Value, end: Value) -> Option<Value> {
    if !estimate.is_finite() || end <= start {
        return None;
    }
    let target = generated_next_time_after(estimate.max(start));
    (target > start && target < end).then_some(target)
}

fn generated_crossing_time(accepted: GeneratedCrossState, value: Value, time: Value) -> Value {
    generated_crossing_time_between(accepted.value, accepted.time, value, time)
}

/// The linear root estimate between the accepted sample and the candidate.
pub fn generated_crossing_time_between(
    accepted_value: Value,
    accepted_time: Value,
    value: Value,
    time: Value,
) -> Value {
    let accepted_magnitude = accepted_value.abs();
    let candidate_magnitude = value.abs();
    let scale = accepted_magnitude.max(candidate_magnitude);
    if scale == 0.0 || !scale.is_finite() {
        return time;
    }
    // Avoid rounding two scaled operands (and doing two extra divisions)
    // on normal ramps. Retain the scaled form when their sum overflows.
    let sum = accepted_magnitude + candidate_magnitude;
    let fraction = if sum.is_finite() {
        accepted_magnitude / sum
    } else {
        let accepted_scaled = accepted_magnitude / scale;
        let candidate_scaled = candidate_magnitude / scale;
        accepted_scaled / (accepted_scaled + candidate_scaled)
    };
    // Subtracting the times and adding the interval back can round past
    // the candidate even when the fraction is exactly one.
    let estimate = accepted_time + fraction * (time - accepted_time);
    if accepted_time <= time {
        estimate.clamp(accepted_time, time)
    } else {
        estimate
    }
}

/// The accepted detector state a candidate is judged against.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossingAccepted {
    pub side: i8,
    pub value: Value,
    pub time: Value,
}

/// What a `cross` or `above` site asks of a crossing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossingRule {
    /// +1 rising only, -1 falling only, 0 both.
    pub direction: i32,
    pub time_tol: Value,
    pub expr_tol: Value,
    pub enabled: bool,
    /// A DC or IC sweep point at the accepted time itself, where consecutive
    /// accepted values are compared with no root to refine.
    pub same_time_static: bool,
}

/// How a candidate stands against the accepted state: the direction of the
/// crossing it completes (0 for none), the crossing's estimated instant,
/// whether the event fires at the candidate, and where to retry when the
/// candidate does not yet resolve the crossing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CrossingDecision {
    pub direction: i32,
    pub time: Value,
    pub fired: bool,
    pub refinement_time: Option<Value>,
}

/// The crossing rule every route shares.
///
/// "The event shall occur after the threshold crossing" (VAMS-LRM 2.4
/// 5.10.3.1), so a crossing is complete only at a candidate strictly on the
/// far side of zero: a candidate reading exactly zero is on the threshold,
/// not past it, and an event body there would read the crossing expression
/// as zero, so `@(cross(V(in) - th)) q = V(in) > th;` would never change
/// `q`. Such a candidate is an ordinary point on the near side.
///
/// With an explicit time tolerance, the actual near and far samples must
/// bracket the root within the requested window. A secant ending on a
/// flat tail can estimate a root arbitrarily close to a late sample.
/// The LRM leaves an omitted `expr_tol` to the simulator. RSpice uses the
/// expression's change over the default time window of 64 ulps at the
/// time's scale. The landing is held to that window, inside any tighter
/// `time_tol`. A default scaled by the
/// expression's two values instead shrinks with the bracket and not with time,
/// so once a step is shorter than about a hundredth of the time it ends at, it
/// asks for a landing nearer the root than time can be written, and every
/// chase ran on to the float grid. A default crossing apparently on a
/// distant endpoint first verifies the near side. Inside that local
/// bracket the first float beyond the root resolves the crossing
/// ([`generated_refinement_time`]).
///
/// An accepted point that reads the threshold itself — the previous landing
/// came to rest on it, one representable instant short of the flip — is its
/// own root estimate, and the retry lands half the window past it, where any
/// expression that changes faster than its own rounding over that interval has
/// flipped. A point that only reads within `expr_tol` of zero is not one: taken
/// for the root under a `time_tol` finer than its distance from the real one,
/// it had the chase creep up to that root one solver floor per accepted point.
/// A sweep point at the same time has no root to refine and keeps the closed
/// comparison.
#[inline]
pub fn decide_crossing(
    accepted: CrossingAccepted,
    value: Value,
    time: Value,
    rule: CrossingRule,
) -> CrossingDecision {
    decide_crossing_at_resolution(accepted, value, time, rule, 0.0)
}

/// A crossing evaluated by a solver with a positive minimum step. A
/// default probe must leave room for the solver to reach the event.
pub fn decide_crossing_at_resolution(
    accepted: CrossingAccepted,
    value: Value,
    time: Value,
    rule: CrossingRule,
    minimum_step: Value,
) -> CrossingDecision {
    let (rising, falling) = if rule.same_time_static {
        (
            accepted.side < 0 && value >= 0.0,
            accepted.side > 0 && value <= 0.0,
        )
    } else {
        (
            accepted.side < 0 && value > 0.0,
            accepted.side > 0 && value < 0.0,
        )
    };
    let direction = if rising {
        1
    } else if falling {
        -1
    } else {
        0
    };
    let crossing_time = if direction != 0 {
        generated_crossing_time_between(accepted.value, accepted.time, value, time)
    } else {
        -1.0
    };
    let fired =
        rule.enabled && direction != 0 && (rule.direction == 0 || rule.direction == direction);
    let refinement_time = if fired && !rule.same_time_static {
        let time_scale = accepted.time.abs().max(time.abs());
        let effective_time_tol = generated_event_effective_tolerance(rule.time_tol, time_scale);
        // Half the window at the root's own scale, inside any tighter
        // `time_tol`: the landing's tolerance, taken at a scale no smaller,
        // holds the margin together with the landing's rounding, so the
        // landing resolves the crossing rather than asking again. One
        // representable instant past a root can still read the expression on
        // the threshold, which is why the margin is not one ulp.
        let margin = |root: Value| {
            generated_event_effective_tolerance(rule.time_tol, root.abs())
                .min(generated_event_effective_tolerance(0.0, root.abs()))
                / 2.0
        };
        let time_error = (time - crossing_time).max(0.0);
        let resolved = if rule.expr_tol > 0.0 {
            time_error <= effective_time_tol && value.abs() <= rule.expr_tol
        } else {
            let default_window = generated_event_effective_tolerance(0.0, time_scale);
            time_error <= effective_time_tol.min(default_window)
        };
        let width = time - accepted.time;
        if rule.time_tol > 0.0
            && width > rule.time_tol
            && time - rule.time_tol < time
            && accepted.value != 0.0
        {
            // Only a new solve can verify the sign at a proposed bound.
            // An interior secant can find the exact zero on a ramp. With
            // only a few floats in the tolerance window, bias it to land
            // just beyond the root. Bisect if it hugs an endpoint so even
            // a saturated monitor makes geometric progress. The caller
            // retains the far bound on rejection and promotes a new near
            // bound only upon acceptance.
            let half = rule.time_tol * 0.5;
            let guard = width * 0.125;
            let probe = if half > margin(crossing_time) {
                crossing_time
            } else {
                crossing_time + margin(crossing_time)
            };
            let target = if probe >= accepted.time + guard && probe <= time - guard {
                probe
            } else if width <= 4.0 * rule.time_tol && crossing_time <= accepted.time + half {
                // The near bound is already close to this estimate. Check
                // the far side directly once the bracket is small.
                (crossing_time + margin(crossing_time)).max(accepted.time + half)
            } else {
                accepted.time + width * 0.5
            };
            // Close to the float grid either guard can round away.
            let target = if target <= accepted.time || target >= time {
                accepted.time + width * 0.5
            } else {
                target
            };
            (target > accepted.time && target < time).then_some(target)
        } else if (time - rule.time_tol == time || !resolved)
            && accepted.value != 0.0
            && let Some(target) =
                default_crossing_probe(accepted.time, crossing_time, time, minimum_step)
        {
            // Regula falsi can stall on a flat tail, even inside an
            // explicit time window if the expression is unresolved.
            // At clock precision it can round to the endpoint itself.
            Some(target)
        } else if resolved {
            None
        } else {
            generated_refinement_time_past(
                accepted.time,
                crossing_time,
                time,
                margin(crossing_time),
            )
        }
    } else {
        None
    };
    CrossingDecision {
        direction,
        time: crossing_time,
        fired,
        refinement_time,
    }
}

/// Interpolate the latest matching zero crossing without requesting refinement.
/// The returned candidate is independent of rejected or repeated evaluations.
pub fn evaluate_generated_last_crossing(
    accepted: GeneratedCrossState,
    value: Value,
    time: Value,
    direction: Value,
) -> Result<GeneratedCrossState, GeneratedEventControlError> {
    if !matches!(direction, -1.0 | 0.0 | 1.0) {
        return Err(GeneratedEventControlError::InvalidLastCrossingDirection);
    }
    if !value.is_finite() {
        return Err(GeneratedEventControlError::NonFiniteExpression);
    }
    if !time.is_finite() || time < 0.0 {
        return Err(GeneratedEventControlError::InvalidTime);
    }
    validate_generated_cross_state(accepted)
        .map_err(|_| GeneratedEventControlError::InvalidAcceptedState)?;
    if accepted.initialized && time <= accepted.time {
        return Ok(accepted);
    }
    let previous = if accepted.initialized {
        accepted
    } else {
        GeneratedCrossState::INITIAL
    };
    // An exact zero is only a possible crossing. Keep the incoming side and
    // the first zero sample until a nonzero sample resolves the direction.
    // All three already live in the accepted crossing checkpoint.
    if value == 0.0 && previous.initialized && previous.value == 0.0 {
        return Ok(previous);
    }
    let side = generated_event_side(value);
    let mut candidate = GeneratedCrossState {
        value,
        time,
        side: if side == 0 { previous.side } else { side },
        initialized: true,
        ..previous
    };
    if (previous.side < 0 && side > 0 && direction >= 0.0)
        || (previous.side > 0 && side < 0 && direction <= 0.0)
    {
        candidate.last_crossing_time = generated_crossing_time(previous, value, time);
    }
    Ok(candidate)
}

/// Evaluate a timer when only the trial endpoint and step width are known.
/// Callers retaining the accepted time should use [`evaluate_generated_timer_since`].
pub fn evaluate_generated_timer(
    start_time: Value,
    period: Value,
    time_tol: Value,
    enable: Value,
    current_time: Value,
    timestep: Value,
) -> (bool, Option<Value>) {
    let (event, next) = timer_occurrence(
        start_time,
        period,
        time_tol,
        enable,
        current_time,
        timestep,
        None,
    );
    (event.is_some(), next)
}

/// Evaluate a timer from its current arguments and the accepted lower endpoint.
/// Request the exact nominal breakpoint, which is inside every permitted
/// time_tol. Coalescing early would require a separate consumed occurrence
/// per site to avoid opening that event again on subsequent steps.
///
/// The interval is open on the accepted side and closed on the trial side.
/// Newton retries and restarts can therefore reconstruct the same occurrence
/// without mutating or checkpointing a second copy of the schedule.
pub fn evaluate_generated_timer_since(
    start_time: Value,
    period: Value,
    time_tol: Value,
    enable: Value,
    current_time: Value,
    timestep: Value,
    accepted_time: Value,
) -> (bool, Option<Value>) {
    let (event, next) = timer_occurrence(
        start_time,
        period,
        time_tol,
        enable,
        current_time,
        timestep,
        Some(accepted_time),
    );
    (event.is_some(), next)
}

/// Return the nominal occurrence and the successor, both on the same phase
/// grid the solver uses. Only a caller lacking the original lower clock can
/// need a roundoff window around its reconstructed endpoints. A known
/// endpoint must never consume another zero-tolerance site's future deadline.
pub fn timer_occurrence(
    start_time: Value,
    period: Value,
    time_tol: Value,
    enable: Value,
    current_time: Value,
    timestep: Value,
    accepted_time: Option<Value>,
) -> (Option<Value>, Option<Value>) {
    if !start_time.is_finite()
        || !period.is_finite()
        || !time_tol.is_finite()
        || !enable.is_finite()
        || !current_time.is_finite()
        || !timestep.is_finite()
        || enable == 0.0
        || timestep < 0.0
    {
        return (None, None);
    }

    // Move a pre-existing periodic schedule to its first nonnegative
    // occurrence before adding cycles. Subtracting the full elapsed time
    // at each event can move a nominal zero to either side of startup.
    // Allow one relative rounding error there, bounded within one cycle.
    // Keep the digital equilibrium guard in semantic.rs in sync.
    let start_time = if start_time < 0.0 && period > 0.0 {
        let elapsed = -start_time;
        let phase = elapsed % period;
        let remaining = period - phase;
        if phase.min(remaining) <= (Value::EPSILON * elapsed).min(0.25 * period) {
            0.0
        } else {
            remaining
        }
    } else {
        start_time
    };

    // When an allowance is needed, apply it symmetrically and stay within
    // both the specified tolerance and one quarter of any positive period.
    let endpoint = |time: Value| {
        if accepted_time.is_some() && time_tol == 0.0 {
            return time;
        }
        let roundoff = 16.0 * Value::EPSILON * time.abs();
        let mut cap = if period > 0.0 {
            0.25 * period
        } else {
            Value::INFINITY
        };
        if time_tol > 0.0 {
            cap = cap.min(time_tol);
        }
        let upper = time + roundoff.min(cap);
        // Rounding up can otherwise consume the next distinct occurrence
        // where the spacing between representable times doubles.
        if upper - time > cap {
            upper.next_down()
        } else {
            upper
        }
    };
    let horizon = endpoint(current_time);
    if start_time > horizon {
        return (None, Some(start_time));
    }
    let (event, next) = if period > 0.0 {
        let mut cycle = ((horizon - start_time) / period).floor();
        // Either arithmetic direction can round across a breakpoint. Compare
        // in the same order used to advertise the nominal time to the solver.
        if start_time + cycle * period > horizon {
            cycle -= 1.0;
        } else if start_time + (cycle + 1.0) * period <= horizon {
            cycle += 1.0;
        }
        let next = start_time + (cycle + 1.0) * period;
        (
            start_time + cycle * period,
            (next.is_finite() && next > horizon).then_some(next),
        )
    } else {
        // Verilog-AMS 2.4 section 5.10.3.3 specifies one shot for period <= 0.
        (start_time, None)
    };
    // A wide interval can lose the lower endpoint completely on subtraction.
    // Use its saved value for both ways a solver constructs a step (t+h or
    // end-t). Standalone evaluations may supply a different interval.
    let lower = if let Some(accepted) = accepted_time
        && (current_time - accepted == timestep || accepted + timestep == current_time
            // Independently converted HDL times and widths can disagree
            // by the rounding of one clock. Keep that accepted endpoint
            // without extending it to cover another site's deadline.
            || (timestep > 0.0 && accepted > 0.0 && accepted <= current_time
                && ((current_time - timestep)-accepted).abs() <= Value::EPSILON * current_time))
    {
        accepted
    } else {
        // Width-only callers can lose many ulps of a small accepted
        // time. Bound the open endpoint by half a timestep ulp. A
        // full first step (dt == now) still starts at exactly zero.
        let mut inferred = current_time - timestep;
        if inferred > 0.0 && inferred < timestep {
            inferred += 0.5 * (timestep - timestep.next_down());
        }
        inferred
    };
    let fired = event >= 0.0
        && event <= horizon
        && (event > endpoint(lower) || (current_time == 0.0 && event == 0.0));
    (fired.then_some(event), next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_timer_retains_its_phase_across_startup() {
        let period = 1e-9;
        let timer = |start, t, dt| evaluate_generated_timer(start, period, 0.0, 1.0, t, dt);
        for start in [-3e-9, -31e-9, -1e-5] {
            assert_eq!(timer(start, 0.0, 0.0), (true, Some(period)));
            assert_eq!(
                timer(start, period / 2.0, period / 2.0),
                (false, Some(period))
            );
            assert_eq!(
                timer(start, period, period / 2.0),
                (true, Some(2.0 * period))
            );
        }
        for (offset, expected) in [(1e-15, 1e-15), (-1e-15, period - 1e-15)] {
            let (fired, next) = timer(-31e-9 + offset, 0.0, 0.0);
            assert!(!fired);
            assert!((next.unwrap() - expected).abs() < 1e-22);
        }
    }

    #[test]
    fn large_steps_do_not_reopen_a_timer_at_the_accepted_endpoint() {
        let accepted = 1e-12_f64;
        for period in [0.0, 100e-9] {
            let fires = |start, t, dt| evaluate_generated_timer(start, period, 0.0, 1.0, t, dt).0;
            for (start, already_due) in [
                (accepted, true),
                (accepted.next_up(), true),
                (accepted + 1e-24, false),
                (accepted + 1e-12, false),
            ] {
                assert_eq!(fires(start, accepted, accepted), already_due);
                for t in [2e-9, 4e-9, 10e-9] {
                    assert_eq!(fires(start, t, t - accepted), !already_due);
                }
            }
            assert!(fires(1e-26, 2e-9, 2e-9));
        }
    }

    #[test]
    fn timer_recomputes_the_schedule_from_the_accepted_endpoint() {
        let timer = |start, period, enable, t, dt| {
            evaluate_generated_timer(start, period, 0.2, enable, t, dt)
        };
        let first = timer(1.0, 0.5, 1.0, 1.0, 0.1);
        assert_eq!(first, (true, Some(1.5)));
        // Repeat Newton and reject this proposal for a smaller step.
        assert_eq!(timer(1.0, 0.5, 1.0, 1.0, 0.1), first);
        assert_eq!(timer(1.0, 0.5, 1.0, 0.95, 0.05), (false, Some(1.0)));
        assert_eq!(timer(1.0, 0.5, 1.0, 1.0, 0.05), first);
        let ulp = Value::EPSILON;
        assert_eq!(timer(1.0, 0.5, 1.0, 1.0 + ulp, ulp), (false, Some(1.5)));
        assert_eq!(timer(1.0, 0.5, 1.0, 1.0, 0.0), (false, Some(1.5)));
        assert_eq!(timer(1.0, 0.5, 0.0, 1.5, 0.1), (false, None));
        assert_eq!(timer(1.0, 0.5, 1.0, 1.6, 0.1), (false, Some(2.0)));
        assert_eq!(timer(1.0, 0.25, 1.0, 1.7, 0.1), (false, Some(1.75)));
        assert_eq!(timer(1.8, -1.0, 1.0, 1.75, 0.05), (false, Some(1.8)));
        assert_eq!(timer(1.8, -1.0, 1.0, 1.8, 0.05), (true, None));
    }

    #[test]
    fn an_independently_rounded_step_keeps_its_original_open_endpoint() {
        let accepted = 1e-9_f64;
        let time = 1.001e-9;
        let width = 1e-12;
        assert!(time - width < accepted && accepted + width > time);
        for start in [accepted, accepted.next_up()] {
            let (event, next) = timer_occurrence(start, 0.0, 0.0, 1.0, time, width, Some(accepted));
            assert_eq!(event, (start > accepted).then_some(start));
            assert_eq!(next, None);
        }
        let next = accepted.next_up();
        assert_eq!(
            timer_occurrence(next, 0.0, 1e-30, 1.0, accepted, accepted, Some(0.0)),
            (None, Some(next))
        );
    }

    #[test]
    fn zero_tolerance_timers_keep_distinct_absolute_deadlines_across_binades() {
        for origin in [0.5_f64, 1.0, 2.0] {
            for base in [origin.next_down(), origin, origin.next_up()] {
                let previous = base - 0.03125;
                for n in [0, 1, 4, 8, 16, 17, 32] {
                    let later = f64::from_bits(base.to_bits() + n);
                    for period in [-1.0, 0.0, 0.25] {
                        let eval = |at, from| {
                            timer_occurrence(later, period, 0.0, 1.0, at, at - from, Some(from))
                        };
                        let next = (period > 0.0).then_some(later + period);
                        if n == 0 {
                            assert_eq!(eval(base, previous), (Some(base), next));
                        } else {
                            assert_eq!(eval(base, previous), (None, Some(later)));
                            assert_eq!(eval(later, base), (Some(later), next));
                        }
                        assert_eq!(eval(later.next_up(), later), (None, next));
                    }
                    let start = later - 0.125;
                    let (event, next) = timer_occurrence(
                        start,
                        0.125,
                        0.0,
                        1.0,
                        base,
                        base - previous,
                        Some(previous),
                    );
                    if n == 0 {
                        assert_eq!(event, Some(base));
                    } else {
                        assert!(event.is_none());
                        assert_eq!(next, Some(later));
                    }
                }
            }
        }
    }

    #[test]
    fn timer_fires_on_each_of_its_own_distinct_breakpoints_at_large_offsets() {
        for (start, period) in [
            (10.0, 2.2e-15),
            (1.0 - 32.0 * f64::EPSILON, 1.01 * f64::EPSILON),
        ] {
            let mut previous = 0.0;
            for k in 0..100 {
                let now = start + period * f64::from(k);
                let next = start + period * f64::from(k + 1);
                assert!(previous < now && now < next);
                assert_eq!(
                    evaluate_generated_timer(start, period, 0.0, 1.0, now, now - previous),
                    (true, Some(next)),
                    "timer breakpoint {k}"
                );
                previous = now;
            }
        }
    }

    #[test]
    fn last_crossing_interpolates_both_directions_from_accepted_history() {
        for (direction, rising, falling) in [(0.0, 0.5, 2.75), (1.0, 0.5, 0.5), (-1.0, -1.0, 2.75)]
        {
            let initial = evaluate_generated_last_crossing(
                GeneratedCrossState::INITIAL,
                -1.0,
                0.0,
                direction,
            )
            .unwrap();
            assert_eq!(initial.last_crossing_time, -1.0);
            let positive = evaluate_generated_last_crossing(initial, 3.0, 2.0, direction).unwrap();
            assert_eq!(positive.last_crossing_time, rising);
            assert_eq!(
                evaluate_generated_last_crossing(initial, 3.0, 2.0, direction).unwrap(),
                positive
            );
            assert_eq!(
                evaluate_generated_last_crossing(initial, -0.25, 1.0, direction)
                    .unwrap()
                    .last_crossing_time,
                -1.0
            );
            assert_eq!(
                evaluate_generated_last_crossing(positive, -1.0, 2.0, direction).unwrap(),
                positive
            );
            assert_eq!(
                evaluate_generated_last_crossing(positive, -1.0, 3.0, direction)
                    .unwrap()
                    .last_crossing_time,
                falling
            );
            assert_eq!(positive.last_event_time, Value::NEG_INFINITY);
        }
    }

    #[test]
    fn crossing_history_respects_the_accepted_clock_and_side() {
        let mut lanes = Vec::new();
        let state = evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, -1.0, 0.03, 1.0)
            .unwrap();
        let state = evaluate_generated_last_crossing(state, 1.0e-20, 0.29, 1.0).unwrap();
        assert_eq!(state.last_crossing_time, state.time);
        state.append_checkpoint_lanes(&mut lanes);
        for (index, value) in [
            (1, -1.0),
            (2, -1.0),
            (3, 0.3),
            (4, -0.5),
            (4, 0.3),
            (5, 0.0),
        ] {
            let mut invalid = lanes.clone();
            invalid[index] = value;
            assert!(GeneratedCrossState::from_checkpoint_lanes(&invalid).is_err());
        }
    }

    #[test]
    fn last_crossing_handles_extreme_finite_input_without_overflow() {
        let initial =
            evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, -Value::MAX, 0.0, 0.0)
                .unwrap();
        let crossing =
            evaluate_generated_last_crossing(initial, Value::MAX, Value::MAX, 0.0).unwrap();
        assert_eq!(crossing.last_crossing_time, Value::MAX / 2.0);
    }

    /// The refinement rule every route shares ([`decide_crossing`]): the first
    /// float after the root estimate, or nothing when that float is the
    /// candidate, so the crossing fires there, located to the resolution of
    /// time.
    #[test]
    fn a_root_in_the_last_float_interval_is_located_at_the_candidate() {
        let next = |time: Value| Value::from_bits(time.to_bits() + 1);
        let previous = |time: Value| Value::from_bits(time.to_bits() - 1);
        assert_eq!(generated_refinement_time(0.0, 0.25, 1.0), Some(next(0.25)));
        assert_eq!(generated_refinement_time(0.0, previous(1.0), 1.0), None);
        assert_eq!(generated_refinement_time(previous(1.0), 1.0, 1.0), None);
        assert_eq!(generated_refinement_time(0.0, Value::NAN, 1.0), None);
        assert_eq!(generated_refinement_time(1.0, 0.5, 1.0), None);

        // The corpus PLL's VCO, `@(cross(ph - 0.5, 0))` with `ph` near 0.5:
        // the solver lands on the crossing, where the expression reads one
        // ulp of 0.5 and the root estimate is the float before the candidate.
        let start = 6.202_420_706_862_774e-9;
        let end = 6.204_860_122_698_261e-9;
        let ulp_of_half = 0.5 * Value::EPSILON;
        let cross = |accepted_value: Value, accepted_time, value, time, tolerance| {
            decide_crossing(
                CrossingAccepted {
                    side: generated_event_side(accepted_value),
                    value: accepted_value,
                    time: accepted_time,
                },
                value,
                time,
                CrossingRule {
                    direction: 0,
                    time_tol: tolerance,
                    expr_tol: tolerance,
                    enabled: true,
                    same_time_static: false,
                },
            )
        };
        // The candidate is the first instant past that root time can write,
        // so it resolves the crossing, whatever the tolerances ask.
        for tolerance in [0.0, 1.0e-30] {
            let located = cross(
                -3.931_437_199_186_094e-4,
                start,
                ulp_of_half,
                end,
                tolerance,
            );
            assert!(located.fired);
            // A wide secant reaching the last float is ambiguous.
            // One real near-side point must verify the ramp, and
            // the event itself must still land on this exact float.
            let probe = located.refinement_time.unwrap();
            let near = ulp_of_half
                - (end - probe) / (end - start) * (ulp_of_half + 3.931_437_199_186_094e-4);
            assert!(start < probe && probe < end && near < 0.0);
            let verified = cross(near, probe, ulp_of_half, end, tolerance);
            assert!(verified.fired);
            assert_eq!(verified.refinement_time, None);
            assert!((previous(end)..=end).contains(&verified.time));
            assert!(
                (previous(end)..=end).contains(&located.time),
                "{:e}",
                located.time
            );
        }

        // So is a jump between adjacent floats, whatever its height.
        let jump = cross(-1.0, 1.0, 1.0, next(1.0), 0.0);
        assert!(jump.fired);
        assert_eq!(jump.refinement_time, None);
    }

    /// Chase a crossing of `expression` the way the transient engine does:
    /// a candidate that asks for a landing is rejected and the accepted point
    /// stays; one that fires nothing is accepted, and the chase resumes at the
    /// earliest candidate end seen to hold the root. Returns the candidates
    /// tried, the points accepted, and the instant the event fired at.
    fn chase(
        expression: impl Fn(Value) -> Value,
        accepted_time: Value,
        first_candidate: Value,
        rule: CrossingRule,
    ) -> (Vec<Value>, Vec<Value>, Value) {
        let mut accepted = CrossingAccepted {
            side: generated_event_side(expression(accepted_time)),
            value: expression(accepted_time),
            time: accepted_time,
        };
        let (mut tried, mut landed) = (Vec::new(), Vec::new());
        let mut bound = first_candidate;
        let mut candidate = first_candidate;
        while tried.len() < 1000 {
            tried.push(candidate);
            let value = expression(candidate);
            let decision = decide_crossing(accepted, value, candidate, rule);
            if decision.fired {
                bound = bound.min(candidate);
            }
            match decision.refinement_time {
                Some(target) => candidate = target,
                None if decision.fired => return (tried, landed, candidate),
                None => {
                    landed.push(candidate);
                    if value != 0.0 {
                        accepted.side = generated_event_side(value);
                    }
                    accepted.value = value;
                    accepted.time = candidate;
                    candidate = bound;
                }
            }
        }
        panic!("the chase did not end: tried {tried:?}, accepted {landed:?}");
    }

    /// The review deck's analog crossing: `cross(V(x) - 0.9, +1)` on 0.9 +
    /// 1.2 sin(2 pi 10 MHz t), rising through its root at 5.8 us at 75 V/us,
    /// from an accepted point 173 fs short of it.
    ///
    /// With no `expr_tol`, the landing half the default window past the root
    /// estimate resolves the crossing. The expression there reads 3e-12, and a
    /// default scaled by the accepted value (1.3e-5) asked for 2e-19, below
    /// what one float of time moves it (6e-14). So the chase ran on to the
    /// float grid and stepped back one float per trial until a sample read the
    /// threshold exactly, accepted that point on the threshold, and fired one
    /// solver floor past it.
    #[test]
    fn a_crossing_with_no_expr_tol_fires_at_its_first_landing() {
        let root = 5.8e-6;
        let expression = |time: Value| 75.0e6 * (time - root);
        let rule = CrossingRule {
            direction: 1,
            time_tol: 0.0,
            expr_tol: 0.0,
            enabled: true,
            same_time_static: false,
        };
        let (tried, landed, fired_at) = chase(
            expression,
            5.799_999_827_027_085_4e-6,
            5.800_000_000_002_369_5e-6,
            rule,
        );
        // A single near-side solve verifies the secant. The original
        // requested landing still fires on the first attempt, without
        // any intermediate steps along the floating-point grid.
        assert_eq!(tried.len(), 4, "tried {tried:?}");
        assert_eq!(landed, [tried[1]]);
        assert!(landed[0] < root && tried[2] == tried[0]);
        assert_eq!(fired_at, root + 32.0 * Value::EPSILON * root);
        let (verified, extra, confirmed) = chase(expression, landed[0], tried[0], rule);
        assert_eq!(verified, [tried[0], fired_at]);
        assert!(extra.is_empty());
        assert_eq!(confirmed, fired_at);
        assert!(
            fired_at > root && fired_at - root <= 64.0 * Value::EPSILON * root,
            "fired at {fired_at:e}"
        );
    }

    /// A `time_tol` finer than the spacing of time at the root cannot be met
    /// by any landing; the first instant past the root that time can write
    /// resolves the crossing without a walk over the float grid.
    ///
    /// Under a tight `expr_tol`, bracketing that instant by the float before
    /// it stepped the chase back one float per trial while the samples read
    /// past the threshold, and here accepted the root itself, where the
    /// expression reads zero. Under a 1 mV one, the accepted point 173 fs
    /// short of the root already read within `expr_tol` of zero and was taken
    /// for the root, so each landing went one float past the last accepted
    /// point and the chase crept up to the root one float per accepted point.
    #[test]
    fn a_time_tol_finer_than_time_fires_at_the_first_instant_past_the_root() {
        let root = 5.8e-6;
        let expression = |time: Value| 75.0e6 * (time - root);
        for expr_tol in [1.0e-12, 1.0e-3] {
            let rule = CrossingRule {
                direction: 1,
                time_tol: 1.0e-30,
                expr_tol,
                enabled: true,
                same_time_static: false,
            };
            let (tried, landed, fired_at) = chase(
                expression,
                5.799_999_827_027_085_4e-6,
                5.800_000_000_002_369_5e-6,
                rule,
            );
            assert_eq!(tried.len(), 4, "expr_tol {expr_tol:e}: tried {tried:?}");
            assert_eq!(landed, [tried[1]]);
            assert!(landed[0] < root && tried[2] == tried[0]);
            assert_eq!(fired_at, Value::from_bits(root.to_bits() + 1));
            let (verified, extra, confirmed) = chase(expression, landed[0], tried[0], rule);
            assert_eq!(verified, [tried[0], fired_at]);
            assert!(extra.is_empty());
            assert_eq!(confirmed, fired_at);
        }
    }

    #[test]
    fn nonlinear_crossings_meet_independent_time_and_expression_bounds() {
        let root = 0.25 + 10_000.0_f64.ln() / 50.0;
        for direction in [-1, 1] {
            for expr_tol in [1e-3, 1e-9] {
                for end in [0.44, 0.5, 0.6144, 1.0, 1000.0] {
                    let expression = |t: Value| {
                        direction as Value * (1.0e-4 - (-50.0 * (t - 0.25).max(0.0)).exp())
                    };
                    let rule = CrossingRule {
                        direction,
                        time_tol: 1e-3,
                        expr_tol,
                        enabled: true,
                        same_time_static: false,
                    };
                    let (tried, _, event) = chase(expression, 0.0, end, rule);
                    assert!(
                        event > root && event <= root + rule.time_tol,
                        "{event}: {tried:?}"
                    );
                    assert!(expression(event).abs() <= expr_tol, "{event}: {tried:?}");
                    assert!(tried.len() < 64, "{tried:?}");
                }
            }
        }
    }

    #[test]
    fn a_rounded_secant_cannot_waive_a_time_only_request() {
        let root = 0.1 + 1.0e20_f64.ln() / 200.0;
        let rule = CrossingRule {
            direction: 1,
            time_tol: 1e-3,
            expr_tol: 0.0,
            enabled: true,
            same_time_static: false,
        };
        let (tried, _, actual) = chase(
            |t| 1e-20 - (-200.0 * (t - 0.1).max(0.0)).exp(),
            0.0,
            1.0,
            rule,
        );
        assert!(
            actual >= root && actual - root <= rule.time_tol,
            "{tried:?}"
        );
        assert!(tried.len() < 64, "{tried:?}");
    }

    #[test]
    fn a_rounded_secant_cannot_hide_a_saturated_crossing_at_default_precision() {
        // The far sample differs from zero, but that difference can be
        // much less than one ulp of the near sample. For a secant alone
        // the estimated crossing then coincides with the far sample.
        for (rate, tail) in [(2500.0, 1e-20_f64), (400.0, 1e-20_f64), (2000.0, 1e-46_f64)] {
            let root = 0.25 - tail.ln() / rate;
            for direction in [1, -1] {
                let rule = CrossingRule {
                    direction,
                    time_tol: 0.0,
                    expr_tol: if direction > 0 { 0.0 } else { 1e-3 },
                    enabled: true,
                    same_time_static: false,
                };
                for end in [0.3072, 0.3536, 0.6144, 1.0] {
                    if end <= root {
                        continue;
                    }
                    let expression = |t: Value| {
                        Value::from(direction) * (tail - (-rate * (t - 0.25).max(0.0)).exp())
                    };
                    let (tried, _, actual) = chase(expression, 0.1536, end, rule);
                    assert!(
                        actual >= root && actual - root <= 64.0 * Value::EPSILON * root,
                        "{rate}, {tail:e}, {end}, {direction}: {actual:e} vs {root:e}, {tried:?}"
                    );
                    assert!(tried.len() <= 96, "{tried:?}");
                }
            }
        }
    }

    #[test]
    fn a_late_clock_cannot_hide_a_fast_saturating_crossing() {
        let rule = CrossingRule {
            direction: 1,
            time_tol: 0.0,
            expr_tol: 0.0,
            enabled: true,
            same_time_static: false,
        };
        let root = 1.0 + (0.25 + 1e20_f64.ln() / 2500.0) * 1e-9;
        let expression = |t: Value| 1e-20 - (-2500.0 * ((t - 1.0) * 1e9 - 0.25).max(0.0)).exp();
        let (tried, _, actual) = chase(expression, 1.0, 1.0 + 1e-9, rule);
        assert!(
            actual >= root && actual - root <= 64.0 * Value::EPSILON * root,
            "{actual:e}, expected {root:e}: {tried:?}"
        );
        assert!(tried.len() <= 64, "{tried:?}");
    }

    #[test]
    fn a_default_linear_crossing_does_not_walk_the_clock() {
        let rule = CrossingRule {
            direction: 1,
            time_tol: 0.0,
            expr_tol: 0.0,
            enabled: true,
            same_time_static: false,
        };
        let root = 0.456;
        let (tried, landed, actual) = chase(|t| t - root, 0.0, 1.0, rule);
        assert!(actual > root && actual - root <= 64.0 * Value::EPSILON * root);
        assert!(tried.len() <= 4 && landed.len() <= 1, "{tried:?}");

        // An exactly aligned clock must not cause a ladder of
        // successively smaller steps on the near side.
        for end in [1.0, 1.0 + 16.0 * Value::EPSILON, 1.5] {
            let root = end.next_down();
            let (tried, landed, actual) = chase(|t| t - root, 0.0, end, rule);
            assert_eq!(actual, end);
            assert!(tried.len() <= 5 && landed.len() <= 2, "{tried:?}");
        }

        // An exact zero already verifies the landing. No extra check
        // may delay the event that resolves its direction.
        let start = CrossingAccepted {
            side: -1,
            value: -root,
            time: 0.0,
        };
        let zero = decide_crossing(start, 0.0, root, rule);
        assert!(!zero.fired && zero.refinement_time.is_none());
        let at_root = CrossingAccepted {
            side: -1,
            value: 0.0,
            time: root,
        };
        let crossing = decide_crossing(at_root, 1000.0 - root, 1000.0, rule);
        assert!(crossing.fired);
        let target = root + 32.0 * Value::EPSILON * root;
        assert_eq!(crossing.refinement_time, Some(target));
        let landed = decide_crossing(at_root, target - root, target, rule);
        assert!(landed.fired && landed.refinement_time.is_none());
    }

    #[test]
    fn an_interior_linear_root_needs_only_one_near_side_check() {
        let root = 0.456;
        for expr_tol in [0.0, 1e-12, 1e-3] {
            let rule = CrossingRule {
                direction: 1,
                time_tol: 1e-9,
                expr_tol,
                enabled: true,
                same_time_static: false,
            };
            let (tried, landed, actual) = chase(|t| t - root, 0.0, 1.0, rule);
            assert!(actual > root && actual - root <= rule.time_tol, "{tried:?}");
            assert!(tried.len() <= 4 && landed.len() <= 1, "{tried:?}");
        }
    }

    #[test]
    fn a_flat_near_side_cannot_force_a_time_tolerance_walk() {
        let root = 0.75;
        let rule = CrossingRule {
            direction: 1,
            time_tol: 1e-9,
            expr_tol: 1e-3,
            enabled: true,
            same_time_static: false,
        };
        let (tried, _, event) = chase(|t| (t - root).max(-1.0e-15), 0.0, 1.0, rule);
        assert!(
            event > root && event <= root + rule.time_tol,
            "{event}: {tried:?}"
        );
        assert!(tried.len() < 64, "{tried:?}");
    }

    /// The crossing rule every route shares (VAMS-LRM 2.4 5.10.3.1: the
    /// event occurs after the crossing).
    #[test]
    fn a_crossing_completes_strictly_past_the_threshold_and_lands_near_the_root() {
        let rule = |direction, time_tol, expr_tol| CrossingRule {
            direction,
            time_tol,
            expr_tol,
            enabled: true,
            same_time_static: false,
        };
        let below = CrossingAccepted {
            side: -1,
            value: -1.0,
            time: 0.0,
        };

        // A candidate on the threshold has not crossed it.
        let on = decide_crossing(below, 0.0, 1.0, rule(0, 0.0, 0.0));
        assert_eq!(
            (on.direction, on.fired, on.refinement_time),
            (0, false, None)
        );

        // A whole step past the root lands half the default window past the
        // estimate, where the expression has left the threshold.
        let past = decide_crossing(below, 1.0, 1.0, rule(0, 0.0, 0.0));
        assert_eq!((past.direction, past.fired, past.time), (1, true, 0.5));
        assert_eq!(past.refinement_time, Some(0.5 + 16.0 * Value::EPSILON));

        // A tighter time_tol narrows that margin to half of itself.
        let tight = decide_crossing(below, 1.0, 1.0, rule(0, 1.0e-15, 0.0));
        assert_eq!(tight.refinement_time, Some(0.5 + 1.0e-15 / 2.0));

        // An estimate can appear resolved even though the true root
        // is much earlier. Verify with an actual close sample.
        let far = decide_crossing(below, 1.0e-6, 0.5 + 1.0e-6, rule(0, 1.0e-3, 1.0e-3));
        assert!(far.refinement_time.is_some());
        let near = CrossingAccepted {
            time: 0.4995,
            value: -5.0e-4,
            ..below
        };
        let landed = decide_crossing(near, 1.0e-6, 0.5 + 1.0e-6, rule(0, 1.0e-3, 1.0e-3));
        assert!(landed.fired);
        assert_eq!(landed.refinement_time, None);

        // The direction filter selects the crossings that fire; the rest
        // still report their direction and ask for no landing.
        let above = CrossingAccepted {
            side: 1,
            value: 1.0,
            time: 0.0,
        };
        let falling = decide_crossing(above, -1.0, 1.0, rule(1, 0.0, 0.0));
        assert_eq!(
            (falling.direction, falling.fired, falling.refinement_time),
            (-1, false, None)
        );

        // A previous landing came to rest on the threshold: the root is
        // located there, and the next candidate is pulled back to within the
        // default window past it, where it fires.
        let resting = CrossingAccepted {
            side: -1,
            value: 0.0,
            time: 1.5,
        };
        let pulled = decide_crossing(resting, 0.5, 1.75, rule(0, 0.0, 0.0));
        assert!(pulled.fired);
        let landing = pulled
            .refinement_time
            .expect("a whole step past a located root");
        assert_eq!(landing, 1.5 + 64.0 * Value::EPSILON * 1.5 / 2.0);
        let fired = decide_crossing(resting, 1.0e-15, landing, rule(0, 0.0, 0.0));
        assert!(fired.fired);
        assert_eq!(fired.refinement_time, None);

        // A DC sweep point at the accepted time compares closed and has no
        // root to refine.
        let swept = decide_crossing(
            below,
            0.0,
            0.0,
            CrossingRule {
                same_time_static: true,
                ..rule(0, 0.0, 0.0)
            },
        );
        assert_eq!(
            (swept.direction, swept.fired, swept.refinement_time),
            (1, true, None)
        );
    }

    #[test]
    fn last_crossing_rejects_invalid_operands() {
        for direction in [
            -2.0,
            2.0,
            0.5,
            Value::NAN,
            Value::INFINITY,
            Value::NEG_INFINITY,
        ] {
            assert_eq!(
                evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, 1.0, 0.0, direction),
                Err(GeneratedEventControlError::InvalidLastCrossingDirection)
            );
        }
        assert_eq!(
            evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, Value::NAN, 0.0, 0.0),
            Err(GeneratedEventControlError::NonFiniteExpression)
        );
        assert_eq!(
            evaluate_generated_last_crossing(GeneratedCrossState::INITIAL, 1.0, -1.0, 0.0),
            Err(GeneratedEventControlError::InvalidTime)
        );
    }
}
