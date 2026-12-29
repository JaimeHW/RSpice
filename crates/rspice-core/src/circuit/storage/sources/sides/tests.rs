use super::*;
use crate::config::SpiceDialect;
use crate::netlist::SourceSpec;

mod clock_paths;
mod derivatives;

fn sources(spec: SourceSpec, dialect: SpiceDialect) -> (VoltageSources, CurrentSources) {
    let excitation = || SourceExcitation {
        dc_value: 17.0,
        ac_magnitude: 0.0,
        ac_phase: 0.0,
        source_spec: Some(spec.clone()),
    };
    let mut voltage = VoltageSources::new();
    voltage.add_with_ac_and_spec("V1".into(), 1, 0, 1, excitation());
    let mut current = CurrentSources::new();
    current.add_with_ac_and_spec("I1".into(), 1, 2, excitation());
    voltage.set_transient_context_with_dialect(0.125, 100.0, dialect);
    voltage.finalize_constraint_projection(2).unwrap();
    current.set_transient_context_with_dialect(0.125, 100.0, dialect);
    (voltage, current)
}

fn check(sources: &(VoltageSources, CurrentSources), time: Value, expected: [Value; 2]) {
    for (side, expected) in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit]
        .into_iter()
        .zip(expected)
    {
        assert_eq!(
            sources.0.transient_value_at_on_side(0, time, side),
            expected,
            "voltage {time:e} {side:?}"
        );
        assert_eq!(
            sources.1.value_at_time_on_side(0, time, side),
            expected,
            "current {time:e} {side:?}"
        );
        let mut rhs = [0.0; 3];
        sources
            .0
            .update_transient_rhs_on_side(&mut rhs, time, |_| 3, side);
        sources.1.stamp_transient_rhs_on_side(&mut rhs, time, side);
        assert_eq!(rhs, [-expected, expected, expected]);
        let mut projected = [0.0; 2];
        sources
            .0
            .enforce_voltage_constraints_on_side(&mut projected, time, side)
            .unwrap();
        assert_eq!(projected[0], expected);
    }
    let mut published = [0.0; 3];
    sources.0.update_transient_rhs(&mut published, time, |_| 3);
    sources.1.stamp_transient_rhs(&mut published, time);
    let value = sources.0.transient_value_at(0, time);
    assert_eq!(published, [-value, value, value]);
}

fn pulse(timing: [Value; 5], count: Value) -> SourceSpec {
    let [delay, rise, fall, width, period] = timing;
    SourceSpec::Pulse {
        v1: 0.0,
        v2: 1.0,
        delay,
        rise,
        fall,
        width,
        period,
        pulse_count: count,
        width_defaults_to_zero: false,
        timing_rule: Default::default(),
    }
}

#[test]
fn physical_source_sides_stamp_pulse_edges_without_changing_published_values() {
    let pair = sources(pulse([1.0, 0.0, 0.0, 1.0, 4.0], 0.0), SpiceDialect::Xyce);
    for (time, expected) in [
        (1.0, [0.0, 1.0]),
        (2.0, [1.0, 0.0]),
        (5.0, [0.0, 1.0]),
        (6.0, [1.0, 0.0]),
        (3.0, [0.0, 0.0]),
    ] {
        check(&pair, time, expected);
    }
    assert_eq!(pair.0.transient_value_at(0, 1.0), 0.0);
    assert_eq!(pair.0.transient_value_at(0, 2.0), 1.0);
    let zero_width = sources(pulse([1.0, 0.0, 0.0, 0.0, 4.0], 0.0), SpiceDialect::Xyce);
    check(&zero_width, 1.0, [0.0, 0.0]);
    // ngspice resolves explicit zero rise/fall to the analysis defaults.
    let resolved = sources(pulse([1.0, 0.0, 0.0, 1.0, 4.0], 0.0), SpiceDialect::Ngspice);
    check(&resolved, 1.0, [0.0, 0.0]);
    check(&resolved, 1.125, [1.0, 1.0]);
}

#[test]
fn physical_source_sides_agree_at_a_rounded_pulse_fall_endpoint() {
    let [delay, rise, fall, width, period] = [1e-7, 2e-8, 2e-8, 3.105e-6, 6.25e-6_f64];
    let pair = sources(
        pulse([delay, rise, fall, width, period], 0.),
        SpiceDialect::BestAvailable,
    );
    for cycle in [0., 1., 3.] {
        let time = period.mul_add(cycle, delay) + (rise + width + fall);
        check(&pair, time, [0., 0.]);
        assert_eq!(
            pair.0
                .time_derivative_at_on_side(0, time, 1, SourceTimeSide::LeftLimit),
            Some(-1. / fall)
        );
        assert_eq!(
            pair.0
                .time_derivative_at_on_side(0, time, 1, SourceTimeSide::RightLimit),
            Some(0.)
        );
    }
}

#[test]
fn published_pulse_corners_match_their_one_sided_clocks() {
    for (delay, edge, period, cycle) in [
        (1.0, 3e-16, 2.0, 0.0),
        (0.0, 1e-14, 0.3, 100.0),
        (0.13, 1e-10, 0.7, 600_000.0),
        (-12.13, 1e-10, 0.7, 600_000.0),
    ] {
        let start = VoltageSources::first_pulse_event_cycle(delay, period, edge + edge + edge);
        let base = period.mul_add(cycle, start);
        let timing = [delay, edge, edge, edge, period];
        let pair = sources(pulse(timing, 0.0), SpiceDialect::BestAvailable);
        for (offset, value, slope) in [
            (0.0, 0.0, 1.0 / edge),
            (edge, 1.0, 0.0),
            (edge + edge, 1.0, -1.0 / edge),
            (edge + edge + edge, 0.0, 0.0),
        ] {
            let at = base + offset;
            check(&pair, at, [value; 2]);
            assert_eq!(pair.0.transient_value_at(0, at), value);
            assert_eq!(pair.0.time_derivative_at(0, at, 1), Some(slope));
            for time in [at.next_down(), at.next_up()] {
                assert_eq!(
                    pair.0.transient_value_at(0, time),
                    pair.0
                        .transient_value_at_on_side(0, time, SourceTimeSide::RightLimit)
                );
            }
        }
    }
}

#[test]
fn a_late_pulse_endpoint_cannot_overwrite_the_next_rise() {
    let period = 0.1_f64;
    let reset = 13.0 * period;
    let old_end = 12.0 * period + period;
    assert_eq!(old_end, reset.next_up());
    for (ticks, expected) in [(1.0, 1.0), (2.0, 0.5)] {
        let rise = ticks * (old_end - reset);
        let width = (period - 0.025) - rise;
        let pair = sources(
            pulse([0.0, rise, 0.025, width, period], 0.0),
            SpiceDialect::BestAvailable,
        );
        check(&pair, old_end, [expected; 2]);
        assert_eq!(pair.0.transient_value_at(0, old_end), expected);
    }
}

#[test]
fn advanced_pulses_keep_the_first_visible_ramp_below_one_period_ulp() {
    let period = 1024.0_f64;
    let edge = 2.0_f64.powi(-50);
    for cycles in [1.0, 2.0, 3.0] {
        let delay = (-cycles * period).next_up();
        let start = period.mul_add(cycles, delay);
        let pair = sources(
            pulse([delay, edge, edge, 4.0 * edge, period], 0.0),
            SpiceDialect::BestAvailable,
        );
        for k in [0.0, 0.5, 1.0, 3.0, 5.0, 5.5, 6.0] {
            let at = start + k * edge;
            for time in [at.next_down(), at, at.next_up()] {
                let phase = (time - start) / edge;
                let expected = phase.min(6.0 - phase).clamp(0.0, 1.0);
                check(&pair, time, [expected; 2]);
                assert_eq!(pair.0.transient_value_at(0, time), expected);
            }
        }
    }
}

#[test]
fn advanced_fractional_pulse_ends_on_its_residual_clock() {
    let period = 1e-9_f64;
    let count = 1e9 + 0.25;
    let end = period.mul_add(count, -1.0);
    let pair = sources(
        pulse([-1.0, 0.1e-9, 0.1e-9, 0.6e-9, period], count),
        SpiceDialect::BestAvailable,
    );
    check(&pair, end.next_down(), [1.0, 1.0]);
    check(&pair, end, [1.0, 0.0]);
    check(&pair, end.next_up(), [0.0, 0.0]);
    assert_eq!(pair.0.transient_value_at(0, end), 1.0);
    assert_eq!(pair.0.transient_value_at(0, end.next_up()), 0.0);
}

#[test]
fn a_bounded_pulse_stops_on_the_projected_reset_without_a_partial_restart() {
    use crate::netlist::PulseTimingRule::{Dialect, Qspice};

    let period = 0.1_f64;
    let width = 0.0005;
    let fall = 0.0005;
    for (delay, count, reset) in [(0.1, 12.0, 1.3_f64), (-0.0015, 3.0, 0.2985)] {
        let rise = 2.0 * (reset.next_up() - reset);
        for rule in [Dialect, Qspice] {
            let bounds =
                |n| VoltageSources::pulse_event_bounds(delay, period, rise + width + fall, n, rule);
            assert_eq!(bounds(count).1, reset);
            let fraction = count + 1.0 / 512.0;
            assert_eq!(bounds(fraction).1, period.mul_add(fraction, delay));

            let mut spec = pulse([delay, rise, fall, width, period], count);
            let SourceSpec::Pulse { timing_rule, .. } = &mut spec else {
                unreachable!()
            };
            *timing_rule = rule;
            let pair = sources(spec, SpiceDialect::BestAvailable);
            for time in [reset.next_down(), reset, reset.next_up()] {
                check(&pair, time, [0.0; 2]);
                assert_eq!(pair.0.transient_value_at(0, time), 0.0);
                assert_eq!(pair.0.right_derivative_at_time(0, time), 0.0);
            }
        }
    }
}

#[test]
fn a_collapsed_rise_cannot_restart_a_completed_pulse() {
    for delay in [0.0, -1.0] {
        for (count, incoming) in [(2.0, 0.0), (2.25, 1.0)] {
            let spec = pulse([delay, 1e-17, 0.125, 0.5, 1.0], count);
            let pair = sources(spec, SpiceDialect::BestAvailable);
            let end = delay + count;
            check(&pair, end, [incoming, 0.0]);
            assert_eq!(pair.0.transient_value_at(0, end.next_down()), incoming);
            assert_eq!(pair.0.transient_value_at(0, end), incoming);
            assert_eq!(pair.0.transient_value_at(0, end.next_up()), 0.0);
        }
    }
}

#[test]
fn bounded_pulse_derivatives_stop_at_the_cutoff() {
    for (delay, count, value, incoming) in [
        (-1.0, 1.0, 0.0, 0.0),
        (0.0, 1.0, 0.0, 0.0),
        (0.5, 1.0625, 0.5, 8.0),
        (0.5, 1.4375, 0.5, -8.0),
    ] {
        let spec = pulse([delay, 0.125, 0.125, 0.25, 1.0], count);
        let (voltage, current) = sources(spec, SpiceDialect::BestAvailable);
        let end = delay + count;
        assert_eq!(voltage.transient_value_at(0, end), value);
        assert_eq!(current.value_at_time(0, end), value);
        assert_eq!(voltage.right_derivative_at_time(0, end), 0.0);
        assert_eq!(current.right_derivative_at_time(0, end), 0.0);
        for (side, expected) in [
            (SourceTimeSide::LeftLimit, incoming),
            (SourceTimeSide::RightLimit, 0.0),
        ] {
            assert_eq!(
                voltage.time_derivative_at_on_side(0, end, 1, side),
                Some(expected)
            );
            assert_eq!(
                current.time_derivative_at_on_side(0, end, 1, side),
                Some(expected)
            );
        }
    }
}

#[test]
fn qspice_publishes_the_outgoing_pulse_cutoff_even_at_startup() {
    use crate::netlist::PulseTimingRule::Qspice;
    for (delay, period, count, end) in [
        (-2.0, 8.0, 0.25, 0.0),
        (0.0, 8.0, 0.25, 2.0),
        (1.0, 8.0, 0.25, 3.0),
        (-2.0, 8.0, 1.25, 8.0),
        (-2.0, 10.0, 0.2, 0.0),
    ] {
        let mut spec = pulse([delay, 1.0, 1.0, 4.0, period], count);
        let SourceSpec::Pulse { timing_rule, .. } = &mut spec else {
            unreachable!()
        };
        *timing_rule = Qspice;
        let pair = sources(spec, SpiceDialect::BestAvailable);
        check(&pair, end, [1.0, 0.0]);
        assert_eq!(pair.0.transient_value_at(0, end), 0.0);
        assert_eq!(pair.0.transient_value_at(0, end.next_up()), 0.0);
        if end > 0.0 {
            assert_eq!(pair.0.transient_value_at(0, end.next_down()), 1.0);
        }
    }
    // An entire billion periods can cancel at zero. A quarter-cycle
    // beyond that boundary must still keep its accurately fused residual.
    let bounds = |n| VoltageSources::pulse_event_bounds(-1.0, 1e-9, 1e-9, n, Qspice).1;
    assert_eq!(bounds(1e9), 0.0);
    assert_eq!(bounds(1e9 + 0.25), 1e-9_f64.mul_add(1e9 + 0.25, -1.0));
    assert!(bounds(1e9_f64.next_down()) < 0.0);
    assert!(bounds(1e9_f64.next_up()) > 0.0);
    // A cutoff already in the past must not gain a new event at zero.
    assert!(VoltageSources::pulse_event_bounds(-3.0, 10.0, 6.0, 0.3, Qspice).1 < 0.0);
}

#[test]
fn physical_source_sides_preserve_corners_and_truncated_pulse_cycles() {
    for scale in [2.0_f64.powi(-900), 1.0, 2.0_f64.powi(900)] {
        let pair = sources(
            pulse([0.0, scale, scale, scale, 4.0 * scale], 0.0),
            SpiceDialect::Xyce,
        );
        check(&pair, scale, [1.0, 1.0]);
        check(&pair, 2.0 * scale, [1.0, 1.0]);
        check(&pair, 2.5 * scale, [0.5, 0.5]);
        check(&pair, 3.0 * scale, [0.0, 0.0]);
        assert!(pair.0.transient_value_at(0, scale.next_down()) < 1.0);
    }
    let partial = sources(pulse([0.0, 4.0, 1.0, 1.0, 2.0], 2.0), SpiceDialect::Xyce);
    check(&partial, 2.0, [0.5, 0.0]);
    check(&partial, 4.0, [0.5, 0.0]);
    check(&partial, 4.5, [0.0, 0.0]);
    let wrapped = sources(
        SourceSpec::DcTransient {
            dc_value: 99.0,
            transient: Box::new(pulse([1.0, 0.0, 0.0, 1.0, 4.0], 0.0)),
        },
        SpiceDialect::Xyce,
    );
    check(&wrapped, 1.0, [0.0, 1.0]);
}

#[test]
fn physical_source_sides_land_on_fused_decimal_event_clocks_without_widening_them() {
    let delay = 0.13;
    let period: Value = 0.1;
    let width = 0.037;
    let pair = sources(
        pulse([delay, 0.0, 0.0, width, period], 0.0),
        SpiceDialect::Xyce,
    );
    for cycle in [0, 1, 3, 11, 99, 999] {
        let start = period.mul_add(Value::from(cycle), delay);
        check(&pair, start, [0.0, 1.0]);
        check(&pair, start + width, [1.0, 0.0]);
        for side in [SourceTimeSide::LeftLimit, SourceTimeSide::RightLimit] {
            assert_eq!(
                pair.0
                    .transient_value_at_on_side(0, start.next_down(), side),
                0.0
            );
            assert_eq!(
                pair.0.transient_value_at_on_side(0, start.next_up(), side),
                1.0
            );
        }
    }
    // Multiple real edges can share one represented clock. Its incoming
    // value belongs to the first edge and its outgoing value to the last.
    let collapsed = sources(
        pulse([1.0, f64::from_bits(1), 0.0, 1.0, 4.0], 0.0),
        SpiceDialect::Xyce,
    );
    check(&collapsed, 1.0, [0.0, 1.0]);
}

#[test]
fn physical_source_sides_preserve_pwl_duplicate_knots_and_repeat_seams() {
    let pair = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, 2.0), (1.0, 3.0), (1.0, 7.0), (2.0, 9.0)],
            delay: 1.0,
            repeat_from: Some(0.0),
        },
        SpiceDialect::Xyce,
    );
    check(&pair, 1.0, [0.0, 2.0]);
    check(&pair, 1.5, [2.5, 2.5]);
    check(&pair, 2.0, [3.0, 7.0]);
    check(&pair, 3.0, [9.0, 2.0]);
    check(&pair, 5.0, [9.0, 2.0]);
    // ngspice holds the first value up to the first knot (`vsrcload.c`:
    // `if (time <= t0) value = v0`), so the jump at t = 0 starts there, not
    // at 0.
    let endpoint_jump = sources(
        SourceSpec::Pwl {
            points: vec![(0.0, 1.0), (0.0, 2.0), (1.0, 3.0), (1.0, 4.0)],
            delay: 0.0,
            repeat_from: None,
        },
        SpiceDialect::Ngspice,
    );
    check(&endpoint_jump, 0.0, [1.0, 2.0]);
    check(&endpoint_jump, 1.0, [3.0, 4.0]);
    let offset = 0.13;
    let knots = [0.0, 0.037, 0.1];
    let shifted = sources(
        SourceSpec::Pwl {
            points: vec![
                (knots[0], 2.0),
                (knots[1], 3.0),
                (knots[1], 7.0),
                (knots[2], 9.0),
            ],
            delay: offset,
            repeat_from: Some(0.0),
        },
        SpiceDialect::Xyce,
    );
    for cycle in [0, 1, 3, 11] {
        let time = (knots[1] + offset) + (knots[2] - knots[0]) * Value::from(cycle);
        check(&shifted, time, [3.0, 7.0]);
    }
}

#[test]
fn fractional_pwl_repeat_keeps_the_authored_slope_through_duplicate_knots() {
    use SourceTimeSide::{LeftLimit, RightLimit};

    let high = 1.0 + Value::EPSILON;
    let points = [(0.0, 1.0), (1.0, high), (1.0, 1.5), (2.0, 1.0), (2.0, 5.0)];
    let delay = 0.125;
    let value =
        |t, side| VoltageSources::pwl_limit::<false>(&points, t, delay, Some(0.75), side, false);
    let slope =
        |t, side| VoltageSources::pwl_limit::<true>(&points, t, delay, Some(0.75), side, false);
    assert_eq!(slope(delay + 0.75, RightLimit), Value::EPSILON);
    for cycle in [0.0, 1.0, 3.0] {
        let seam = delay + 2.0 + cycle * 1.25;
        // The repeat starts 3/4 of the way up the first ramp. Its level
        // already rounds to `high`, but the slope is still nonzero.
        assert_eq!(value(seam, LeftLimit), 1.0);
        assert_eq!(value(seam, RightLimit), high);
        assert_eq!(slope(seam, LeftLimit), -0.5);
        assert_eq!(slope(seam, RightLimit), Value::EPSILON);
        for side in [LeftLimit, RightLimit] {
            assert_eq!(slope(seam + 0.125, side), Value::EPSILON);
        }
        assert_eq!(slope(seam + 0.25, LeftLimit), Value::EPSILON);
        assert_eq!(slope(seam + 0.25, RightLimit), -0.5);
    }
}

#[test]
fn repeated_pwl_sides_use_authored_ramps_without_extrapolating() {
    use crate::device::pwl_file::PwlWaveform;
    use SourceTimeSide::{LeftLimit, RightLimit};
    let simple = [(0.0, 0.0), (1e-12, 1.0), (1e-9, 0.0)];
    let narrow = [(0.0, 2.0), (0.168, 3.0), (0.16800000007, 10.0), (0.7, 4.0)];
    for (points, delay, cycle) in [(&simple[..], 1000.0, 1.0), (&narrow[..], 0.31, 1e5)] {
        let file = PwlWaveform::new(points.to_vec()).unwrap();
        let (end, level) = *points.last().unwrap();
        let (peak, high) = points[points.len() - 2];
        let start = (end + delay) + end * (cycle - 1.0);
        let at: Value = (peak + delay) + end * cycle;
        let repeat = Some(0.0);
        let limit =
            |t, side| VoltageSources::pwl_limit::<false>(points, t, delay, repeat, side, false);
        assert_eq!(limit(start, LeftLimit), level);
        assert_eq!(limit(start, RightLimit), points[0].1);
        for time in [at.next_down(), at, at.next_up()] {
            let value = file.published_at_repeating::<false>(time, repeat, delay);
            assert!(value <= high);
            if time < at && cycle == 1.0 {
                assert_eq!(value, ((time - delay) - end) / peak);
            }
            for side in [LeftLimit, RightLimit] {
                assert_eq!(limit(time, side), value);
                let slope =
                    VoltageSources::pwl_limit::<true>(points, time, delay, repeat, side, false);
                let expected =
                    file.derivative_limit_at_repeating(time, repeat, side == RightLimit, delay);
                assert!((slope - expected).abs() <= expected.abs() * 2.0 * Value::EPSILON);
            }
        }
    }
}

#[test]
fn physical_source_sides_preserve_file_scaling_and_reversed_repeat_orientation() {
    use crate::device::pwl_file::PwlWaveform;
    for (scale, time, expected) in [(1.0, 12.0, [23.0, 5.0]), (-1.0, 8.0, [5.0, 23.0])] {
        let waveform = Arc::new(
            PwlWaveform::new(vec![(0.0, 2.0), (1.0, 3.0), (2.0, 8.0)])
                .unwrap()
                .with_scaling(scale, 3.0, 10.0, -1.0),
        );
        let spec = SourceSpec::PwlFile {
            path: "preloaded-fixture.pwl".into(),
            time_scale: scale,
            value_scale: 3.0,
            time_offset: 10.0,
            value_offset: -1.0,
            delay: 0.0,
            repeat_from: Some(0.0),
            wav_channel: None,
            data_rule: Default::default(),
        };
        // Bind an actual loaded waveform; evaluation must not touch the path.
        let mut pair = sources(SourceSpec::Dc(0.0), SpiceDialect::Xyce);
        pair.0.source_specs[0] = Some(spec.clone());
        pair.1.source_specs[0] = Some(spec);
        pair.0.pwl_records[0].file = Some(waveform.clone());
        pair.1.pwl_records[0].file = Some(waveform);
        check(&pair, time, expected);
    }
    for (scale, offset, expected) in [(0.1, 0.13, [23.0, 5.0]), (-0.1, 1.13, [5.0, 23.0])] {
        let delay = 0.07;
        let waveform = Arc::new(
            PwlWaveform::new(vec![(0.0, 2.0), (1.0, 3.0), (2.0, 8.0)])
                .unwrap()
                .with_scaling(scale, 3.0, offset, -1.0),
        );
        let spec = SourceSpec::PwlFile {
            path: "preloaded-decimal.pwl".into(),
            time_scale: scale,
            value_scale: 3.0,
            time_offset: offset,
            value_offset: -1.0,
            delay,
            repeat_from: Some(0.0),
            wav_channel: None,
            data_rule: Default::default(),
        };
        let mut pair = sources(SourceSpec::Dc(0.0), SpiceDialect::Xyce);
        pair.0.source_specs[0] = Some(spec.clone());
        pair.1.source_specs[0] = Some(spec);
        pair.0.pwl_records[0].file = Some(waveform.clone());
        pair.1.pwl_records[0].file = Some(waveform);
        for cycle in [0, 1, 3] {
            check(
                &pair,
                ((2.0 * scale + offset) + delay) + (2.0 * scale) * Value::from(cycle),
                expected,
            );
        }
    }
}

#[test]
fn physical_source_sides_preserve_zero_tau_exponential_limits() {
    let spec = SourceSpec::Exp {
        v1: 2.0,
        v2: 5.0,
        td1: 1.0,
        tau1: 0.0,
        td2: 2.0,
        tau2: 0.0,
        timing_rule: Default::default(),
    };
    let pair = sources(spec, SpiceDialect::Xyce);
    check(&pair, 1.0, [2.0, 5.0]);
    check(&pair, 2.0, [5.0, 2.0]);
    check(&pair, 1.5, [5.0, 5.0]);
    let smooth = sources(
        SourceSpec::Exp {
            v1: 2.0,
            v2: 5.0,
            td1: 1.0,
            tau1: 1.0,
            td2: 2.0,
            tau2: 1.0,
            timing_rule: Default::default(),
        },
        SpiceDialect::Xyce,
    );
    check(&smooth, 1.0, [2.0, 2.0]);
    let left = smooth
        .0
        .transient_value_at_on_side(0, 2.0, SourceTimeSide::LeftLimit);
    let right = smooth
        .0
        .transient_value_at_on_side(0, 2.0, SourceTimeSide::RightLimit);
    assert_eq!(left, right);
    assert!((left - (2.0 + 3.0 * (1.0 - (-1.0_f64).exp()))).abs() < 1e-14);
}

#[test]
fn physical_source_sides_preserve_delayed_modulation_start_values() {
    let fm = sources(
        SourceSpec::Sffm {
            offset: 2.0,
            amplitude: 3.0,
            carrier_freq: 1.0,
            modulation_index: 0.0,
            signal_freq: 1.0,
            delay: 1.0,
            phase_modulation: 0.0,
            phase_carrier: 90.0,
        },
        SpiceDialect::Ngspice,
    );
    check(&fm, 1.0, [0.0, 5.0]);
    let mut continuous = fm.clone();
    continuous
        .0
        .set_transient_context_with_dialect(0.125, 100.0, SpiceDialect::Xyce);
    continuous
        .1
        .set_transient_context_with_dialect(0.125, 100.0, SpiceDialect::Xyce);
    let published = continuous.0.transient_value_at(0, 1.0);
    check(&continuous, 1.0, [published, published]);
    let am = sources(
        SourceSpec::Am {
            offset: 2.0,
            modulation_offset: 1.0,
            modulation_amplitude: 0.0,
            modulating_freq: 1.0,
            carrier_freq: 1.0,
            delay: 1.0,
            phase_modulation: 0.0,
            phase_carrier: 90.0,
        },
        SpiceDialect::Xyce,
    );
    check(&am, 1.0, [0.0, 3.0]);
}
