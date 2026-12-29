//! PAT event-side evaluation using the scheduler's original physical clock.

use super::*;

impl VoltageSources {
    pub(in crate::circuit::storage::sources) fn pat_limit<const DERIVATIVE: bool>(
        levels: [Value; 2],
        timing: [Value; 4],
        data: &crate::netlist::PatData,
        repeat_count: i32,
        time: Value,
        side: SourceTimeSide,
    ) -> Value {
        let [high, low] = levels;
        let [delay, rise, fall, sample] = timing;
        let Some(bits) = data.bits() else {
            return Value::NAN;
        };
        let count = bits.len();
        let first = bits[0];
        let last = bits[count - 1];
        if ![high, low, delay, rise, fall, sample, time]
            .into_iter()
            .all(Value::is_finite)
            || rise <= 0.0
            || fall <= 0.0
            || sample <= 0.0
        {
            return Value::NAN;
        }
        let duration = count as Value * sample;
        if !duration.is_finite() || duration <= 0.0 {
            return Value::NAN;
        }
        let first_value = if first == b'1' { high } else { low };
        let last_value = if last == b'1' { high } else { low };
        let first_plateau = 0.5 * if first == b'1' { rise } else { fall };
        let last_plateau = duration - 0.5 * if last == b'1' { fall } else { rise };
        let initial_hold = before(time, delay + first_plateau, side);
        let (origin, final_start) = Self::pat_cycle_bounds(delay, duration, repeat_count);
        let final_hold = !before(time, final_start + last_plateau, side);
        let delay = if time < 0.0 { delay } else { origin };

        // Bounded neighbouring-cycle lookup avoids advancing the query time
        // or enumerating every earlier pattern. Keep the addition order used
        // by the source-event scheduler.
        let center = crate::numerics::source_cycle_position(time, delay, duration).round();
        let start_at = |index| crate::numerics::scaled_table_time(index, duration, delay);
        let mut cycle = 0.0;
        let mut base = delay;
        for delta in [-1.0, 0.0, 1.0] {
            let candidate = center + delta;
            let start = start_at(candidate);
            if candidate.is_finite() && candidate > cycle && !before(time, start, side) {
                cycle = candidate;
                base = start;
            }
        }
        let clock = |at: Value| {
            if at == duration {
                // The scheduler also emits the next cycle's first point.
                // Give this shared seam one clock: (base + duration) can
                // round differently and otherwise create a spurious hold.
                start_at(cycle + 1.0)
            } else {
                base + at
            }
        };
        let mut previous: Option<(Value, Value)> = None;
        let mut selected = None;
        let mut valid = true;
        let uncertainty = time.abs().max(base.abs()) * (4.0 * Value::EPSILON);
        Self::visit_pat_region(
            [high, low],
            [rise, fall, sample],
            bits,
            Some((time - base, uncertainty)),
            |at, value| {
                // Centred ramps may overlap or extend past a pattern boundary.
                // As in playback, the first endpoint beyond the query selects
                // the segment. Every earlier point is on the other side of it.
                valid &= at.is_finite() && value.is_finite();
                if selected.is_none() && before(time, clock(at), side) {
                    selected = Some(if DERIVATIVE {
                        previous
                            .map_or(0.0, |left| segment_component::<true>(at, left, (at, value)))
                    } else if time == clock(at) {
                        value
                    } else {
                        previous.map_or(value, |left| {
                            if time == clock(left.0) {
                                left.1
                            } else {
                                shifted_segment_value(
                                    time,
                                    delay,
                                    duration,
                                    cycle,
                                    left,
                                    (at, value),
                                )
                            }
                        })
                    });
                }
                previous = Some((at, value));
            },
        );
        if !valid {
            return Value::NAN;
        }
        if initial_hold {
            return if DERIVATIVE { 0.0 } else { first_value };
        }
        if final_hold {
            return if DERIVATIVE { 0.0 } else { last_value };
        }
        selected.unwrap_or_else(|| if DERIVATIVE { 0.0 } else { previous.unwrap().1 })
    }
}
