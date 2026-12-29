//! Exact one-sided source values for incoming and outgoing event equations.

use super::*;

mod pat;

fn before(time: Value, boundary: Value, side: SourceTimeSide) -> bool {
    time < boundary || (time == boundary && side == SourceTimeSide::LeftLimit)
}

fn interpolate(left: Value, right: Value, weight: Value) -> Value {
    if weight == 0.0 {
        return left;
    }
    if weight == 1.0 {
        return right;
    }
    rspice_veriloga_runtime::arithmetic::sum_products(
        [(left, 1.0 - weight), (right, weight)].into_iter(),
    )
    .unwrap_or(Value::NAN)
}

#[inline]
pub(super) fn pulse_slope(left: Value, right: Value, width: Value) -> Value {
    let delta = right - left;
    if delta.is_finite() {
        return delta / width;
    }
    // The slope may fit even when the change between finite levels does not.
    rspice_veriloga_runtime::arithmetic::sum_products_ratio(
        [(right, 1.0), (left, -1.0)].into_iter(),
        [(width, 1.0)].into_iter(),
    )
    .unwrap_or(Value::NAN)
}

pub(super) fn segment_component<const DERIVATIVE: bool>(
    time: Value,
    left: (Value, Value),
    right: (Value, Value),
) -> Value {
    if DERIVATIVE {
        rspice_veriloga_runtime::arithmetic::sum_products_ratio(
            [(right.1, 1.0), (left.1, -1.0)].into_iter(),
            [(right.0, 1.0), (left.0, -1.0)].into_iter(),
        )
        .unwrap_or(Value::NAN)
    } else {
        crate::numerics::interpolate_segment(left, right, time)
    }
}

fn shifted_segment_value(
    time: Value,
    delay: Value,
    period: Value,
    cycle: Value,
    left: (Value, Value),
    right: (Value, Value),
) -> Value {
    // Event clocks select the interval. Evaluate the ramp in authored time:
    // adding a large delay to its endpoints must not change its duration.
    if left.1 == right.1 {
        return left.1;
    }
    if delay == 0.0 && cycle == 0.0 {
        return crate::numerics::interpolate_segment(left, right, time);
    }
    let weight = rspice_veriloga_runtime::arithmetic::sum_products_ratio(
        [(time, 1.0), (delay, -1.0), (left.0, -1.0), (period, -cycle)].into_iter(),
        [(right.0, 1.0), (left.0, -1.0)].into_iter(),
    )
    .unwrap_or(Value::NAN);
    let value = interpolate(left.1, right.1, weight);
    if crate::numerics::near_segment_knot(0.0, 1.0, weight)
        || !value.is_finite()
        || value.abs() < Value::EPSILON.sqrt() * left.1.abs().max(right.1.abs())
    {
        crate::numerics::interpolate_projected_segment(
            left,
            right,
            1.0,
            [(time, 1.0), (-delay, 1.0), (-period, cycle)],
        )
    } else {
        value
    }
}

impl VoltageSources {
    /// Shared origin for the exact PULSE event clock. Skip wholly negative
    /// cycles without enumerating them; retain any cycle with an edge at t>=0.
    pub(crate) fn first_pulse_event_cycle(
        delay: Value,
        period: Value,
        maximum_offset: Value,
    ) -> Value {
        if !period.is_finite() || period <= 0.0 {
            return delay;
        }
        // A short period resets the waveform before later offsets can
        // occur. Such offsets cannot bring an earlier cycle into view.
        let earliest = -maximum_offset.min(period);
        if delay < earliest {
            // Remove complete cycles from TD itself. Adding an edge offset
            // first loses it when TD is much larger than the period.
            let phase = (-delay) % period;
            if phase == 0.0 {
                if earliest == -period { -period } else { 0.0 }
            } else if -phase < earliest {
                period - phase
            } else {
                -phase
            }
        } else {
            delay
        }
    }

    #[inline]
    pub(super) fn narrow_advanced_fall(base: Value, fall: Value) -> bool {
        base < 0.0 && fall > 0.0 && fall < -base * Value::EPSILON.sqrt()
    }

    /// Clocks for one PULSE cycle, including a short fall brought into
    /// view by a negative delay. Preserve its duration until the large
    /// offset of that first cycle has cancelled.
    #[doc(hidden)]
    #[inline]
    pub fn pulse_event_clocks(base: Value, rise: Value, fall: Value, width: Value) -> [Value; 4] {
        let plateau = rise + width;
        if Self::narrow_advanced_fall(base, fall) {
            let at = |dt| {
                rspice_veriloga_runtime::arithmetic::sum_products(
                    [(base, 1.0), (rise, 1.0), (width, 1.0), (dt, 1.0)].into_iter(),
                )
                .unwrap_or(base + (plateau + dt))
            };
            return [base, base + rise, at(0.0), at(fall)];
        }
        [base, base + rise, base + plateau, base + (plateau + fall)]
    }

    /// Repeat the first cycle's fall endpoint on a whole-period clock
    /// when it landed there exactly. Adding the span to the rounded base
    /// otherwise moves a later endpoint one tick ahead or behind.
    #[doc(hidden)]
    #[inline]
    pub fn repeated_pulse_clocks(
        [delay, rise, fall, width, period]: [Value; 5],
        cycle: Value,
        base: Value,
    ) -> [Value; 4] {
        let mut clocks = Self::pulse_event_clocks(base, rise, fall, width);
        if cycle > 0.0 && delay > 0.0 && delay < period {
            let seam = (cycle + 1.0) * period;
            let plateau = rise + width;
            let span = plateau + fall;
            let first = delay + span;
            // A neighboring delay may land on the seam. It cannot put
            // the end on the opposite side of it. Move only coincident
            // corners or ones that would otherwise cross the new end.
            if (first <= period && clocks[3] > seam) || (first >= period && clocks[3] < seam) {
                let preceding =
                    |offset, at: Value| if offset == span { seam } else { at.min(seam) };
                clocks[1] = preceding(rise, clocks[1]);
                clocks[2] = preceding(plateau, clocks[2]);
                clocks[3] = seam;
            }
        }
        clocks
    }

    // Near the end of a cycle already active at zero, even a correctly
    // reduced phase can be too coarse to resolve the falling segment.
    #[inline]
    pub(super) fn advanced_pulse_fall<const DERIVATIVE: bool>(
        levels: [Value; 2],
        timing: [Value; 5],
        time: Value,
        side: SourceTimeSide,
        xyce_tolerance: Value,
    ) -> Option<Value> {
        let [delay, rise, fall, width, period] = timing;
        if !Self::narrow_advanced_fall(delay, fall)
            || time < 0.0
            || width < 0.0
            || period < 0.0
            || (period > 0.0 && time >= period)
        {
            return None;
        }
        let base = Self::first_pulse_event_cycle(delay, period, rise + width + fall);
        // Only the first exact wrap can publish the previous endpoint.
        let first_end = side == SourceTimeSide::Published
            && !DERIVATIVE
            && base == delay
            && time == base + period;
        if !Self::narrow_advanced_fall(base, fall)
            || before(time, base + rise, side)
            || (period > 0.0 && !first_end && !before(time, base + period, side))
        {
            return None;
        }
        let [low, high] = levels;
        let [_, _, start, end] = Self::pulse_event_clocks(base, rise, fall, width);
        if before(time, start, side) || (time - start < xyce_tolerance && time <= end) {
            return Some(if DERIVATIVE { 0.0 } else { high });
        }
        if !before(time, end, side) {
            return Some(if DERIVATIVE { 0.0 } else { low });
        }
        Some(if DERIVATIVE {
            pulse_slope(high, low, fall)
        } else if time == start {
            high
        } else if time == end {
            low
        } else {
            crate::numerics::interpolate_projected_segment(
                (0.0, high),
                (fall, low),
                1.0,
                [(time, 1.0), (-base, 1.0), (-rise, 1.0), (-width, 1.0)],
            )
        })
    }

    #[inline]
    pub(super) fn pulse_phase_margin(time: Value) -> Value {
        time.abs() * (4.0 * Value::EPSILON)
    }

    /// A narrow ramp or a sample sufficiently close to a corner can
    /// lose its local coordinate when subtracting whole periods. Only
    /// resolve those samples on the same clocks as the physical sides.
    #[inline]
    pub(super) fn published_pulse_phase<const DERIVATIVE: bool>(
        timing: [Value; 5],
        time: Value,
        phase: Value,
    ) -> Value {
        let [delay, rise, fall, width, period] = timing;
        let margin = Self::pulse_phase_margin(time);
        let narrow = time.abs() * Value::EPSILON.sqrt();
        // A short period can reset a pulse while it is still high.
        // The reduced phase can round to either side of the wrap, even
        // on a flat interval. Use the scheduler clock at those samples.
        let active_wrap = period > 0.0
            && period < rise + width + fall
            && (phase <= margin || phase >= period - margin);
        if !DERIVATIVE && rise >= narrow && fall >= narrow && !active_wrap {
            // A flat interval already publishes the exact level. On an
            // ordinary ramp, only a corner can leave a spurious residual.
            let (start, end) = if phase < rise {
                (0.0, rise)
            } else {
                (rise + width, rise + width + fall)
            };
            if phase <= start
                || phase > end + margin
                || (phase - start > margin && end - phase > margin)
            {
                return phase;
            }
        }
        if period < 0.0 || (delay == 0.0 && (time < period || period == 0.0)) {
            return phase;
        }
        let plateau = rise + width;
        if (phase > plateau + fall + margin && (period == 0.0 || phase < period - margin))
            || (!active_wrap && phase > rise + margin && phase < plateau - margin)
        {
            return phase;
        }
        // The first endpoint retains the last value of that cycle.
        // Subsequent exact wraps publish the start of the next pulse.
        if time == delay {
            return 0.0;
        }
        if period > 0.0 && time == delay + period {
            return period;
        }
        Self::pulse_phase(timing, time, SourceTimeSide::Published).unwrap_or(phase)
    }

    fn pulse_phase(timing: [Value; 5], time: Value, side: SourceTimeSide) -> Option<Value> {
        let [delay, rise, fall, width, period] = timing;
        let offsets = [0.0, rise, rise + width, rise + width + fall];
        let repeating = period.is_finite() && period > 0.0;
        let origin = Self::first_pulse_event_cycle(
            delay,
            period,
            offsets.into_iter().fold(Value::NEG_INFINITY, Value::max),
        );
        let center = if repeating {
            crate::numerics::source_cycle_position(time, origin, period).round()
        } else {
            0.0
        };
        let mut selected: Option<(Value, Value)> = None;
        let mut preceding_start: Option<(Value, Value)> = None;
        for delta in [-1.0, 0.0, 1.0] {
            let cycle = center + delta;
            if !cycle.is_finite() || cycle < 0.0 || (!repeating && cycle != 0.0) {
                continue;
            }
            let base = if repeating {
                period.mul_add(cycle, origin)
            } else {
                origin
            };
            let reset = if repeating {
                period.mul_add(cycle + 1.0, origin)
            } else {
                Value::INFINITY
            };
            // A late endpoint of the previous cycle can round a clock
            // past its reset. Only the next pulse owns that instant.
            if time > reset || time < base {
                continue;
            }
            let clocks = Self::repeated_pulse_clocks(timing, cycle, base);
            if preceding_start.is_none_or(|(old, _)| base > old) {
                preceding_start = Some((base, clocks[3]));
            }
            for (index, offset) in offsets
                .into_iter()
                .chain(std::iter::once(period))
                .enumerate()
            {
                if !offset.is_finite()
                    || offset < 0.0
                    || (repeating && offset > period)
                    || (index == 4 && !repeating)
                {
                    continue;
                }
                let event = if index == 4 { reset } else { clocks[index] };
                if event != time {
                    continue;
                }
                let candidate = (cycle, offset);
                if selected.is_none_or(|old| {
                    if side == SourceTimeSide::LeftLimit {
                        candidate < old
                    } else {
                        candidate > old
                    }
                }) {
                    selected = Some(candidate);
                }
            }
        }
        selected.map(|(_, phase)| phase).or_else(|| {
            preceding_start.map(|(base, end)| {
                // A corrected endpoint can put the rounded local phase
                // across a corner from the physical clock. Respect its side.
                let phase = time - base;
                let span = offsets[3];
                if time > end && phase < span {
                    span
                } else if time < end && phase >= span {
                    span - (end - time)
                } else {
                    phase
                }
            })
        })
    }

    // Project the neighboring cycle starts on the scheduler clock. The
    // quotient can round across a wrap or back onto the previous cycle.
    // Require a real bracket before using it for a one-sided decision.
    pub(super) fn pulse_cycle_on_side(
        origin: Value,
        period: Value,
        time: Value,
        side: SourceTimeSide,
    ) -> Option<(Value, Value)> {
        let cycle = crate::numerics::source_cycle_position(time, origin, period).floor();
        if !cycle.is_finite() || cycle.abs() >= (1_u64 << 52) as Value {
            return None;
        }
        let at = |offset| period.mul_add(cycle + offset, origin);
        let base = at(0.0);
        if before(time, base, side) {
            let previous = at(-1.0);
            (!before(time, previous, side)).then_some((cycle - 1.0, previous))
        } else {
            let next = at(1.0);
            if before(time, next, side) {
                Some((cycle, base))
            } else {
                before(time, at(2.0), side).then_some((cycle + 1.0, next))
            }
        }
    }

    // Select the slope on the projected clocks themselves. Subtracting a
    // distant origin can turn a neighbor into an exact corner or wrap.
    pub(super) fn pulse_rate_on_side(
        levels: [Value; 2],
        timing: [Value; 5],
        train_end: Value,
        time: Value,
        side: SourceTimeSide,
    ) -> Option<Value> {
        let [delay, rise, fall, width, period] = timing;
        // Keep the published jump convention for ideal edges.
        if rise <= 0.0 || fall <= 0.0 || width < 0.0 || period < 0.0 {
            return None;
        }
        let origin = if time >= 0.0 {
            Self::first_pulse_event_cycle(delay, period, rise + width + fall)
        } else {
            delay
        };
        if before(time, origin, side) || !before(time, train_end, side) {
            return Some(0.0);
        }
        let (cycle, base) = if period.is_finite() && period > 0.0 {
            Self::pulse_cycle_on_side(origin, period, time, side)?
        } else {
            (0.0, origin)
        };
        let [low, high] = levels;
        let [_, up, plateau, end] = Self::repeated_pulse_clocks(timing, cycle, base);
        Some(if before(time, up, side) {
            pulse_slope(low, high, rise)
        } else if !before(time, plateau, side) && before(time, end, side) {
            pulse_slope(high, low, fall)
        } else {
            0.0
        })
    }

    pub(super) fn pulse_limit<const DERIVATIVE: bool>(
        levels: [Value; 2],
        timing: [Value; 5],
        train_end: Value,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let [low, high] = levels;
        let [delay, rise, fall, width, period] = timing;
        if before(time, delay, side) || period < 0.0 {
            return if DERIVATIVE { 0.0 } else { low };
        }
        let repeating = period.is_finite() && period > 0.0;
        if !before(time, train_end, side) {
            return if DERIVATIVE { 0.0 } else { low };
        }
        if let Some(value) =
            Self::advanced_pulse_fall::<DERIVATIVE>(levels, timing, time, side, 0.0)
        {
            return value;
        }

        let elapsed = Self::pulse_elapsed(time, delay, period);
        let mut phase = elapsed;
        if repeating && elapsed >= period {
            let cycle = (elapsed / period).floor();
            phase = elapsed - period * cycle;
            if phase == 0.0 && side == SourceTimeSide::LeftLimit {
                phase = period;
            }
        }
        if let Some(event_phase) = Self::pulse_phase(timing, time, side) {
            phase = event_phase;
        }
        let plateau_end = rise + width;
        let end = plateau_end + fall;
        if before(phase, 0.0, side) || !before(phase, end, side) {
            if DERIVATIVE { 0.0 } else { low }
        } else if rise != 0.0 && before(phase, rise, side) {
            if DERIVATIVE {
                pulse_slope(low, high, rise)
            } else {
                crate::numerics::interpolate_segment((0.0, low), (rise, high), phase)
            }
        } else if before(phase, plateau_end, side) {
            if DERIVATIVE { 0.0 } else { high }
        } else if fall != 0.0 {
            if DERIVATIVE {
                pulse_slope(high, low, fall)
            } else if phase == end {
                // Subtracting the plateau from its rounded end clock need
                // not recover the fall time. The endpoint is exactly low.
                low
            } else {
                crate::numerics::interpolate_segment((0.0, high), (fall, low), phase - plateau_end)
            }
        } else {
            if DERIVATIVE { 0.0 } else { low }
        }
    }

    pub(super) fn pwl_limit<const DERIVATIVE: bool>(
        points: &[(Value, Value)],
        time: Value,
        delay: Value,
        repeat_from: Option<Value>,
        side: SourceTimeSide,
        zero_before_delay: bool,
    ) -> Value {
        if points.is_empty() || (zero_before_delay && before(time, delay, side)) {
            return 0.0;
        }
        let first = points[0].0;
        let last = points[points.len() - 1].0;
        let repeat = crate::numerics::pwl_repeat_geometry(first, last, repeat_from);
        let end_clock = last + delay;
        let mut cycle = 0.0;
        let mut base = end_clock;
        if let Some((_, period)) = repeat {
            let center =
                crate::numerics::source_cycle_position(time, end_clock, period).round() + 1.0;
            for delta in [-1.0, 0.0, 1.0] {
                let candidate = center + delta;
                let at = crate::numerics::scaled_table_time(candidate - 1.0, period, end_clock);
                if candidate.is_finite()
                    && candidate >= 1.0
                    && candidate > cycle
                    && (at < time || (at == time && side == SourceTimeSide::RightLimit))
                {
                    cycle = candidate;
                    base = at;
                }
            }
        }
        let active = if cycle > 0.0 { repeat } else { None };
        let first_index = active.map_or(0, |(start, _)| {
            points.partition_point(|point| point.0 < start)
        });
        let clock = |point: Value| {
            active.map_or(point + delay, |(start, period)| {
                crate::numerics::pwl_event_clock(
                    point + delay,
                    start + delay,
                    end_clock,
                    period,
                    cycle,
                )
            })
        };
        let tail = &points[first_index..];
        let upper = tail.partition_point(|point| {
            let at = clock(point.0);
            at < time || (DERIVATIVE && side == SourceTimeSide::RightLimit && at == time)
        });
        if !DERIVATIVE
            && let Some(&(at, value)) = tail.get(upper)
            && clock(at) == time
        {
            return if side == SourceTimeSide::LeftLimit {
                value
            } else {
                tail[tail.partition_point(|point| clock(point.0) <= time) - 1].1
            };
        }
        // A fractional repeat start is inside an authored segment. Reuse
        // both original endpoints, as the file-backed source does. Rounding
        // the level at the start of a short tail can erase its entire slope.
        let upper = first_index + upper;
        if upper == 0 {
            return if DERIVATIVE { 0.0 } else { points[0].1 };
        }
        if upper == points.len() {
            return if DERIVATIVE { 0.0 } else { points[upper - 1].1 };
        }
        let (t0, v0) = points[upper - 1];
        let (t1, v1) = points[upper];
        if !DERIVATIVE
            && upper == first_index
            && time == base
            && let Some((start, _)) = active
        {
            return segment_component::<false>(start, (t0, v0), (t1, v1));
        }
        if DERIVATIVE || (delay == 0.0 && cycle == 0.0) {
            // Absolute event clocks choose the side, but rounding a large
            // delay into those clocks must not change the authored slope.
            segment_component::<DERIVATIVE>(time, (t0, v0), (t1, v1))
        } else if let Some((start, period)) = active
            && time != base
            && cycle < 1.0 / Value::EPSILON
        {
            let local = crate::numerics::pwl_cycle_time(time, delay, 0.0, period, cycle, 1.0);
            if local < start {
                segment_component::<false>(start, (t0, v0), (t1, v1))
            } else if crate::numerics::near_segment_knot(t0, t1, local) {
                crate::numerics::interpolate_projected_segment(
                    (t0, v0),
                    (t1, v1),
                    1.0,
                    [(time, 1.0), (-delay, 1.0), (-period, cycle)],
                )
            } else {
                crate::numerics::interpolate_segment((t0, v0), (t1, v1), local)
            }
        } else {
            shifted_segment_value(
                time,
                delay,
                active.map_or(0.0, |(_, period)| period),
                cycle,
                (t0, v0),
                (t1, v1),
            )
        }
    }

    pub(super) fn pwl_file_limit<const DERIVATIVE: bool>(
        waveform: &crate::device::pwl_file::PwlWaveform,
        time: Value,
        delay: Value,
        repeat_from: Option<Value>,
        side: SourceTimeSide,
        zero_before_delay: bool,
    ) -> Value {
        if zero_before_delay && before(time, delay, side) {
            0.0
        } else if DERIVATIVE {
            waveform.derivative_limit_at_repeating(
                time,
                repeat_from,
                side == SourceTimeSide::RightLimit,
                delay,
            )
        } else {
            waveform.limit_at_repeating(
                time,
                repeat_from,
                side == SourceTimeSide::RightLimit,
                delay,
            )
        }
    }

    pub(super) fn exp_limit<const DERIVATIVE: bool>(
        levels: [Value; 2],
        timing: [Value; 4],
        rule: crate::netlist::ExpTimingRule,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let [low, high] = levels;
        let [td1, tau1, td2, tau2] = timing;
        // QSPICE publishes an already decaying pulse at TD1 when its
        // relative TD2 is negative. Otherwise the value at an ideal step
        // is incoming. Regular derivatives use the outgoing edge.
        let side = if side == SourceTimeSide::Published
            && !DERIVATIVE
            && !(rule == crate::netlist::ExpTimingRule::Qspice && td2 < td1)
        {
            SourceTimeSide::LeftLimit
        } else {
            side
        };
        let first = rule.first_edge(td1, td2);
        if before(time, first, side) {
            return if DERIVATIVE { 0.0 } else { low };
        }
        let decay_exponent = |td: Value, tau: Value| {
            let age = time - td;
            if age.is_infinite() && td.is_finite() {
                td / tau - time / tau
            } else {
                -age / tau
            }
        };
        let (weight, numerator, divisor) = if first < td1
            && (before(time, td1, side) || (!DERIVATIVE && time == td1 && tau1 != 0.0))
        {
            if tau2 == 0.0 {
                (-1.0, 0.0, 1.0)
            } else {
                let exponent = decay_exponent(td2, tau2);
                (exponent.exp_m1(), -exponent.exp(), tau2)
            }
        } else if before(time, td2, side) || (!DERIVATIVE && time == td2 && tau2 != 0.0) {
            if tau1 == 0.0 {
                return if DERIVATIVE { 0.0 } else { high };
            }
            let exponent = decay_exponent(td1, tau1);
            if !DERIVATIVE && exponent < -0.5 {
                return interpolate(high, low, exponent.exp());
            }
            (-exponent.exp_m1(), exponent.exp(), tau1)
        } else {
            crate::netlist::ExpTrain::exp_tail_at(timing, time)
        };
        if DERIVATIVE {
            use rspice_veriloga_runtime::arithmetic::ScaledValue as S;
            let scale = S::new(numerator);
            return S::sum_products_div(
                [[S::new(high), scale], [S::new(-low), scale]].into_iter(),
                S::new(divisor),
            )
            .map_or(Value::NAN, |value| value.binary64());
        }
        // Immediately after a slow fall begins the unit response can
        // round to one while the residual still matters at the output.
        if weight >= 1.0 - Value::EPSILON.sqrt() && low.abs() > high.abs() && tau2 > 0.0 {
            let rise = if tau1 > 0.0 {
                decay_exponent(td1, tau1).exp()
            } else {
                0.0
            };
            let fall = -decay_exponent(td2, tau2).exp_m1();
            return interpolate(high, low, rise + fall);
        }
        interpolate(low, high, weight)
    }
}

#[cfg(test)]
mod tests;
