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

fn slope(left: Value, right: Value, width: Value) -> Value {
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
            ((time - origin) / period).round()
        } else {
            0.0
        };
        let mut selected: Option<(Value, Value)> = None;
        let mut preceding_start: Option<Value> = None;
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
            if base <= time && preceding_start.is_none_or(|old| base > old) {
                preceding_start = Some(base);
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
                let event = if index == 4 {
                    period.mul_add(cycle + 1.0, origin)
                } else {
                    base + offset
                };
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
        selected
            .map(|(_, phase)| phase)
            .or_else(|| preceding_start.map(|base| time - base))
    }

    pub(super) fn pulse_limit<const DERIVATIVE: bool>(
        levels: [Value; 2],
        timing: [Value; 5],
        count: Value,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let [low, high] = levels;
        let [delay, rise, fall, width, period] = timing;
        if before(time, delay, side) || period < 0.0 {
            return if DERIVATIVE { 0.0 } else { low };
        }
        let repeating = period.is_finite() && period > 0.0;
        if !before(time, Self::pulse_train_end(delay, period, count), side) {
            return if DERIVATIVE { 0.0 } else { low };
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
                slope(low, high, rise)
            } else {
                interpolate(low, high, phase / rise)
            }
        } else if before(phase, plateau_end, side) {
            if DERIVATIVE { 0.0 } else { high }
        } else if fall != 0.0 {
            if DERIVATIVE {
                slope(high, low, fall)
            } else if phase == end {
                // Subtracting the plateau from its rounded end clock need
                // not recover the fall time. The endpoint is exactly low.
                low
            } else {
                interpolate(high, low, (phase - plateau_end) / fall)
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
            let center = ((time - end_clock) / period).round() + 1.0;
            for delta in [-1.0, 0.0, 1.0] {
                let candidate = center + delta;
                let at = end_clock + period * (candidate - 1.0);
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
        if upper == 0 {
            let Some((start, period)) = active else {
                return if DERIVATIVE { 0.0 } else { points[0].1 };
            };
            let value = Self::pwl_raw_limit(points, start, SourceTimeSide::RightLimit);
            if !DERIVATIVE && time <= base {
                return value;
            }
            if DERIVATIVE {
                return segment_component::<true>(start, (start, value), tail[0]);
            }
            return shifted_segment_value(time, delay, period, cycle, (start, value), tail[0]);
        }
        if upper == tail.len() {
            return if DERIVATIVE { 0.0 } else { tail[upper - 1].1 };
        }
        let (t0, v0) = tail[upper - 1];
        let (t1, v1) = tail[upper];
        if DERIVATIVE || (delay == 0.0 && cycle == 0.0) {
            // Absolute event clocks choose the side, but rounding a large
            // delay into those clocks must not change the authored slope.
            segment_component::<DERIVATIVE>(time, (t0, v0), (t1, v1))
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

    fn pwl_raw_limit(points: &[(Value, Value)], time: Value, side: SourceTimeSide) -> Value {
        let upper = points.partition_point(|point| point.0 < time);
        if let Some(&(at, value)) = points.get(upper)
            && at == time
        {
            return if side == SourceTimeSide::LeftLimit {
                value
            } else {
                points[points.partition_point(|point| point.0 <= time) - 1].1
            };
        }
        if upper == 0 {
            return points[0].1;
        }
        if upper == points.len() {
            return points[upper - 1].1;
        }
        crate::numerics::interpolate_segment(points[upper - 1], points[upper], time)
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

    // Order n of an active EXP step is the decaying exponential divided
    // by tau^n, with alternating sign. An ideal step contributes only its
    // separately owned impulse and no regular derivative.
    pub(super) fn exp_higher_derivative(
        [low, high]: [Value; 2],
        [td1, tau1, td2, tau2]: [Value; 4],
        rule: crate::netlist::ExpTimingRule,
        time: Value,
        order: usize,
        side: SourceTimeSide,
    ) -> Option<Value> {
        use rspice_veriloga_runtime::arithmetic::ScaledValue as S;
        if before(time, rule.first_edge(td1, td2), side) {
            return Some(0.0);
        }
        let order = u32::try_from(order).ok()?;
        let exponent = |td: Value, tau: Value| {
            let age = time - td;
            if age.is_infinite() && td.is_finite() {
                td / tau - time / tau
            } else {
                -age / tau
            }
        };
        let decay = |exponent: Value, tau: Value| {
            if exponent.abs() < 700.0 {
                S::new(exponent.exp()).divide(S::new(tau).powu(order))
            } else {
                // The decay alone may underflow even when the derivative
                // is large. Scale the nth root before taking its power.
                let root = S::new((0.25 * exponent / Value::from(order)).exp()).powu(4);
                root.divide(S::new(tau)).powu(order)
            }
        };
        let active = |td, tau| tau != 0.0 && !before(time, td, side);
        let weight = match (active(td1, tau1), active(td2, tau2)) {
            (false, false) => return Some(0.0),
            (true, false) => decay(exponent(td1, tau1), tau1),
            (false, true) => decay(exponent(td2, tau2), tau2).negated(),
            (true, true) => {
                let a = exponent(td1, tau1);
                let b = exponent(td2, tau2);
                let dt = tau2 - tau1;
                if dt.abs() <= 0.25 * tau1 && a.is_finite() && b.is_finite() {
                    // Subtract close decays using the log of their ratio.
                    // Preserve even a gap lost when forming the two ages.
                    let gap = (-dt / tau2).mul_add(time - td2, td1 - td2) / tau1;
                    let gap = if gap.is_finite() { gap } else { a - b };
                    let ratio = Value::from(order).mul_add((dt / tau1).ln_1p(), gap);
                    if ratio > 0.0 {
                        decay(a, tau1).multiply(S::new(-(-ratio).exp_m1()))
                    } else {
                        decay(b, tau2).multiply(S::new(ratio.exp_m1()))
                    }
                } else {
                    decay(a, tau1).plus(decay(b, tau2).negated())
                }
            }
        };
        let span = S::new(high).plus(S::new(-low));
        let value = span.multiply(weight).binary64();
        value.is_finite().then_some(if order.is_multiple_of(2) {
            -value
        } else {
            value
        })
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
        // Published EXP values take the incoming limit at an ideal step.
        // Published regular derivatives start at the outgoing edge.
        let side = if side == SourceTimeSide::Published && !DERIVATIVE {
            SourceTimeSide::LeftLimit
        } else {
            side
        };
        let first = rule.first_edge(td1, td2);
        if before(time, first, side) {
            return if DERIVATIVE { 0.0 } else { low };
        }
        let (weight, numerator, divisor) = if first < td1
            && (before(time, td1, side) || (!DERIVATIVE && time == td1 && tau1 != 0.0))
        {
            if tau2 == 0.0 {
                (-1.0, 0.0, 1.0)
            } else {
                let exponent = -(time - td2) / tau2;
                (exponent.exp_m1(), -exponent.exp(), tau2)
            }
        } else if before(time, td2, side) || (!DERIVATIVE && time == td2 && tau2 != 0.0) {
            if tau1 == 0.0 {
                return if DERIVATIVE { 0.0 } else { high };
            }
            let exponent = -(time - td1) / tau1;
            if !DERIVATIVE && exponent < -0.5 {
                return interpolate(high, low, exponent.exp());
            }
            (-exponent.exp_m1(), exponent.exp(), tau1)
        } else {
            crate::netlist::ExpTrain::exp_tail([time - td1, tau1, time - td2, tau2], td2 - td1)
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
        interpolate(low, high, weight)
    }
}

#[cfg(test)]
mod tests;
