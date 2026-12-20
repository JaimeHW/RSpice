use super::*;

fn event(time: Value) -> TransmissionLineHistoryEvent {
    TransmissionLineHistoryEvent {
        time,
        incoming: [0.0, 0.0, 0.0, 0.0],
        outgoing: [1.0, 0.0, -2.0, 0.0],
        incoming_wave_slopes: [0.0; 2],
        outgoing_wave_slopes: [0.0; 2],
    }
}

#[test]
fn sampled_delay_event_promotion_preserves_existing_side_ownership() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 2.0);
    let first = 0.5_f64;
    let last = 1.0_f64;
    for (clock, wave) in [
        (0.0, 1.0),
        (first.next_down(), 2.0 * first.next_down() + 1.0),
        (first, 4.0),
        (last.next_down(), 5.0 - 2.0 * last.next_down()),
        (last, 7.0),
    ] {
        line.update_history(clock, wave, 0.0, -wave, 0.0);
    }
    line.promote_sampled_history_events_with_endpoint_rates(
        &[[last, last.next_down(), last]],
        Some([5.0, -5.0]),
    )
    .unwrap();
    let retained = line.checkpoint_state().unwrap().events[0];
    line.promote_sampled_history_events(&[[first, first.next_down(), first]])
        .unwrap();
    assert_eq!(line.checkpoint_state().unwrap().events[1], retained);
    let slope = line
        .lossless_wave_slope_on_side(2.5, true, TransmissionLineTimeSide::Outgoing)
        .unwrap();
    assert!((slope + 2.0).abs() < 1e-14);
    let wave = line.lossless_wave_on_side(2.75, true, TransmissionLineTimeSide::Outgoing);
    assert!((wave - 3.5).abs() < 1e-14);
    let saved = line.checkpoint_state().unwrap();
    assert!(
        line.promote_sampled_history_events(&[[0.75, 0.0, 1.0]])
            .is_err()
    );
    assert_eq!(line.checkpoint_state().unwrap(), saved);
}

#[test]
fn sampled_delay_endpoint_event_requires_owned_finite_rates() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 2.0);
    let time = 1.0_f64;
    let left = time.next_down();
    for (clock, wave) in [
        (0.0, 1.0),
        (0.5, 2.0),
        (left, 2.0 * left + 1.0),
        (time, 7.0),
    ] {
        line.update_history(clock, wave, 0.0, -wave, 0.0);
    }
    let original = line.checkpoint_state().unwrap();
    let edges = [[time, left, time]];
    assert!(line.promote_sampled_history_events(&edges).is_err());
    for (edges, rates) in [(&edges[..], [Value::NAN, 0.0]), (&[][..], [1.0, 2.0])] {
        assert!(
            line.promote_sampled_history_events_with_endpoint_rates(edges, Some(rates))
                .is_err()
        );
        assert_eq!(line.checkpoint_state().unwrap(), original);
    }
    line.promote_sampled_history_events_with_endpoint_rates(&edges, Some([5.0, -6.0]))
        .unwrap();
    for (side, wave, slope) in [
        (TransmissionLineTimeSide::Incoming, 3.0, 2.0),
        (TransmissionLineTimeSide::Outgoing, 7.0, 5.0),
    ] {
        assert!((line.lossless_wave_on_side(3.0, true, side) - wave).abs() < 1e-14);
        assert!((line.lossless_wave_slope_on_side(3.0, true, side).unwrap() - slope).abs() < 1e-14);
    }
    assert_eq!(
        line.lossless_wave_slope_on_side(3.0, false, TransmissionLineTimeSide::Outgoing)
            .unwrap(),
        -6.0
    );
    let checkpoint = line.checkpoint_state().unwrap();
    line.restore_checkpoint_state(&checkpoint).unwrap();
    assert_eq!(line.checkpoint_state().unwrap(), checkpoint);
    // An exact pre-event coordinate can round onto the event during a
    // period translation; it still owns the incoming value and finite rate.
    for (offset, side, expected) in [
        (-2.0_f64.powi(-55), TransmissionLineTimeSide::Outgoing, 3.0),
        (2.0_f64.powi(-55), TransmissionLineTimeSide::Incoming, 7.0),
    ] {
        assert!(
            (line.lossless_shifted_wave_at(1.0, 1.0, offset, true, side) - expected).abs() < 1e-14
        );
    }
}

#[test]
fn sampled_delay_event_promotion_preserves_rates_and_rejects_partial_state() {
    for outgoing_at_event in [false, true] {
        let time = -1.0_f64;
        let incoming = if outgoing_at_event {
            time.next_down()
        } else {
            time
        };
        let outgoing = if outgoing_at_event {
            time
        } else {
            time.next_up()
        };
        let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 2.25);
        for (t, value) in [
            (-2.0, -1.0),
            (-1.5, 0.0),
            (incoming, 2.0_f64.mul_add(incoming + 1.0, 1.0)),
            (outgoing, 3.0_f64.mul_add(outgoing + 1.0, 4.0)),
            (-0.75, 4.75),
            (-0.25, 6.25),
            (0.0, 7.0),
        ] {
            line.update_history(t, value, 0.0, -2.0 * value, 0.0);
        }
        let before = line.checkpoint_state().unwrap();
        line.promote_sampled_history_events(&[]).unwrap();
        assert_eq!(line.checkpoint_state().unwrap(), before);
        // Validate every declared edge before changing even the first one.
        assert!(
            line.promote_sampled_history_events(&[
                [time, incoming, outgoing],
                [-0.5, (-0.5_f64).next_down(), -0.5],
            ])
            .is_err()
        );
        assert_eq!(line.checkpoint_state().unwrap(), before);
        line.promote_sampled_history_events(&[[time, incoming, outgoing]])
            .unwrap();
        assert_eq!(
            line.next_history_event_arrival_after(0.0).unwrap(),
            Some(1.25)
        );
        for (side, value, slope) in [
            (TransmissionLineTimeSide::Incoming, 1.0, 2.0),
            (TransmissionLineTimeSide::Outgoing, 4.0, 3.0),
        ] {
            assert!((line.lossless_wave_on_side(1.25, true, side) - value).abs() < 1e-14);
            assert!(
                (line.lossless_wave_slope_on_side(1.25, true, side).unwrap() - slope).abs() < 1e-14
            );
            assert!(
                (line.lossless_wave_slope_on_side(1.25, false, side).unwrap() + 2.0 * slope).abs()
                    < 1e-14
            );
        }
        for (t, value) in [(1.0, 0.5), (1.375, 4.375), (2.0, 6.25)] {
            assert!(
                (line.lossless_wave_on_side(t, true, TransmissionLineTimeSide::Outgoing) - value)
                    .abs()
                    < 1e-14
            );
        }
        let saved = line.checkpoint_state().unwrap();
        assert_eq!(saved.state_history.len(), before.state_history.len() - 1);
        line.restore_checkpoint_state(&saved).unwrap();
        assert_eq!(line.checkpoint_state().unwrap(), saved);
    }
}

#[test]
fn sided_line_event_preserves_limits_interpolation_and_exact_arrivals() {
    for mode in [
        DelayedInterpolationMode::Linear,
        DelayedInterpolationMode::Quadratic,
        DelayedInterpolationMode::Mixed,
        DelayedInterpolationMode::XyceTra,
    ] {
        let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
        line.lossless_interpolation_mode = mode;
        line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
        let launch = 2.0_f64.powi(-54);
        line.accept_history_event(event(launch)).unwrap();
        line.update_history(0.5, 1.0, 0.0, -2.0, 0.0);
        let clock = 1.0_f64.next_up();
        assert_eq!(
            line.next_history_event_arrival_after(1.0).unwrap(),
            Some(clock)
        );
        assert_eq!(
            line.lossless_wave_on_side(clock, true, TransmissionLineTimeSide::Incoming),
            0.0
        );
        assert_eq!(
            line.lossless_wave_on_side(clock, true, TransmissionLineTimeSide::Outgoing),
            1.0
        );
        assert_eq!(
            line.lossless_wave_on_side(clock, false, TransmissionLineTimeSide::Outgoing),
            -2.0
        );
        assert_eq!(
            line.transient_port_response_on_side(clock, TransmissionLineTimeSide::Incoming)
                .i_eq_port2(),
            0.0
        );
        assert_eq!(
            line.transient_port_response_on_side(clock, TransmissionLineTimeSide::Outgoing)
                .i_eq_port2(),
            0.02
        );
        for (time, expected) in [(1.0, 0.0), (clock, 1.0), (1.25, 1.0)] {
            assert_eq!(
                line.lossless_wave_on_side(time, true, TransmissionLineTimeSide::Outgoing),
                expected
            );
            assert_eq!(line.delayed_forward_raw_at(time), expected);
        }
        assert_eq!(line.next_history_event_arrival_after(clock).unwrap(), None);
        let saved = line.checkpoint_state().unwrap();
        let mut restored = line.clone();
        restored.reset();
        restored.restore_checkpoint_state(&saved).unwrap();
        assert_eq!(restored.checkpoint_state().unwrap(), saved);
        assert_eq!(
            restored.lossless_wave_on_side(clock, true, TransmissionLineTimeSide::Incoming),
            0.0
        );
        assert_eq!(
            restored.lossless_wave_on_side(clock, true, TransmissionLineTimeSide::Outgoing),
            1.0
        );
    }
}

#[test]
fn sided_line_event_rebases_and_rejects_bad_state_without_mutation() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    line.accept_history_event(event(0.25)).unwrap();
    line.update_history(0.5, 1.0, 0.0, -2.0, 0.0);
    line.rebase_lossless_history(0.0).unwrap();
    let saved = line.checkpoint_state().unwrap();
    assert_eq!(saved.events[0][0], -0.25);
    assert_eq!(
        line.next_history_event_arrival_after(0.0).unwrap(),
        Some(0.75)
    );
    assert_eq!(
        line.lossless_wave_on_side(0.75, true, TransmissionLineTimeSide::Incoming),
        0.0
    );
    assert_eq!(
        line.lossless_wave_on_side(0.75, true, TransmissionLineTimeSide::Outgoing),
        1.0
    );
    let mut invalid = event(0.25);
    invalid.incoming_wave_slopes[0] = Value::NAN;
    assert!(line.accept_history_event(invalid).is_err());
    assert_eq!(line.checkpoint_state().unwrap(), saved);
    let mut invalid = saved.clone();
    invalid.events[0][0] = -0.125;
    assert!(line.restore_checkpoint_state(&invalid).is_err());
    assert_eq!(line.checkpoint_state().unwrap(), saved);
    invalid = saved.clone();
    invalid.events[0][7] = 1.0;
    assert!(line.restore_checkpoint_state(&invalid).is_err());
    assert_eq!(line.checkpoint_state().unwrap(), saved);
}

#[test]
fn sided_line_event_preserves_finite_slopes_and_initial_anchor() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    line.update_history(0.125, 0.25, 0.0, 0.0, 0.0);
    line.accept_history_event(TransmissionLineHistoryEvent {
        time: 0.25,
        incoming: [0.5, 0.0, 0.0, 0.0],
        outgoing: [1.5, 0.0, 0.0, 0.0],
        incoming_wave_slopes: [2.0, 0.0],
        outgoing_wave_slopes: [2.0, 0.0],
    })
    .unwrap();
    line.update_history(0.5, 2.0, 0.0, 0.0, 0.0);
    for (time, value) in [(1.1875, 0.375), (1.25, 1.5), (1.3125, 1.625)] {
        assert_eq!(
            line.lossless_wave_on_side(time, true, TransmissionLineTimeSide::Outgoing),
            value
        );
        assert_eq!(line.delayed_forward_raw_at(time), value);
    }
    let saved = line.checkpoint_state().unwrap();
    assert_eq!(saved.events[0][5..], [2.0, 0.0, 2.0, 0.0]);
    line.restore_checkpoint_state(&saved).unwrap();
    assert_eq!(line.delayed_forward_raw_at(1.3125), 1.625);

    line.reset();
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    line.accept_history_event(event(0.0)).unwrap();
    assert_eq!(line.state_history.len(), 1);
    assert_eq!(
        line.lossless_wave_on_side(1.0, true, TransmissionLineTimeSide::Incoming),
        0.0
    );
    assert_eq!(
        line.lossless_wave_on_side(1.0, true, TransmissionLineTimeSide::Outgoing),
        1.0
    );
    assert_eq!(line.delayed_forward_raw_at(0.5), 0.0);
    line.checkpoint_state().unwrap();
}

#[test]
fn line_event_slopes_follow_native_interpolation_and_solved_limits() {
    for mode in [
        DelayedInterpolationMode::Linear,
        DelayedInterpolationMode::Quadratic,
        DelayedInterpolationMode::Mixed,
        DelayedInterpolationMode::XyceTra,
    ] {
        let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 4.0);
        line.lossless_interpolation_mode = mode;
        for t in [0.0, 1.0, 2.0] {
            line.update_history(t, t * t, 0.0, -t * t, 0.0);
        }
        // Linear has slope 3; the other modes select t^2 here, with slope 2t.
        let expected = if matches!(mode, DelayedInterpolationMode::Linear) {
            3.0
        } else {
            2.5
        };
        for (forward, sign) in [(true, 1.0), (false, -1.0)] {
            assert_eq!(
                line.lossless_wave_slope_on_side(5.25, forward, TransmissionLineTimeSide::Outgoing)
                    .unwrap(),
                sign * expected
            );
        }
        line.accept_history_event(TransmissionLineHistoryEvent {
            time: 3.0,
            incoming: [9.0, 0.0, -9.0, 0.0],
            outgoing: [19.0, 0.0, -19.0, 0.0],
            incoming_wave_slopes: [6.0, -6.0],
            outgoing_wave_slopes: [2.0, -2.0],
        })
        .unwrap();
        for (side, expected) in [
            (TransmissionLineTimeSide::Incoming, 6.0),
            (TransmissionLineTimeSide::Outgoing, 2.0),
        ] {
            assert_eq!(
                line.lossless_wave_slope_on_side(7.0, true, side).unwrap(),
                expected
            );
        }
        line.update_history(4.0, 21.0, 0.0, -21.0, 0.0);
        assert_eq!(
            line.lossless_wave_slope_on_side(7.5, true, TransmissionLineTimeSide::Outgoing)
                .unwrap(),
            2.0
        );
    }
    // Mixed rejects a quadratic overshoot and TRA selects its flat-segment
    // fallback. Their slopes must follow that same choice, not the parabola.
    for mode in [
        DelayedInterpolationMode::Quadratic,
        DelayedInterpolationMode::Mixed,
        DelayedInterpolationMode::XyceTra,
    ] {
        let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 4.0);
        line.lossless_interpolation_mode = mode;
        for (t, v) in [(0.0, 200.0), (1.0, 0.0), (2.0, 0.0)] {
            line.update_history(t, v, 0.0, 0.0, 0.0);
        }
        let expected = if matches!(mode, DelayedInterpolationMode::Quadratic) {
            -50.0
        } else {
            0.0
        };
        assert_eq!(
            line.lossless_wave_slope_on_side(5.25, true, TransmissionLineTimeSide::Outgoing)
                .unwrap(),
            expected
        );
        if matches!(mode, DelayedInterpolationMode::Mixed) {
            for (time, side) in [
                (5.0, TransmissionLineTimeSide::Outgoing),
                (6.0, TransmissionLineTimeSide::Incoming),
            ] {
                assert_eq!(
                    line.lossless_wave_slope_on_side(time, true, side).unwrap(),
                    0.0
                );
            }
        }
    }
    // The receiver clock rounds upward: both derivatives still belong to
    // the exact launch, not to an unrelated nearby interpolation segment.
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    let mut edge = event(2.0_f64.powi(-54));
    edge.incoming_wave_slopes = [2.0, -3.0];
    edge.outgoing_wave_slopes = [5.0, -7.0];
    line.accept_history_event(edge).unwrap();
    for (side, expected) in [
        (TransmissionLineTimeSide::Incoming, 2.0),
        (TransmissionLineTimeSide::Outgoing, 5.0),
    ] {
        assert_eq!(
            line.lossless_wave_slope_on_side(1.0_f64.next_up(), true, side)
                .unwrap(),
            expected
        );
    }
    line.reset();
    edge.time = 0.0;
    line.accept_history_event(edge).unwrap();
    line.update_history(1.0, 6.0, 0.0, -9.0, 0.0);
    line.rebase_lossless_history(0.0).unwrap();
    // t-TD rounds to the old event, but its positive low word is strictly
    // after that arrival: even an incoming query must use the outgoing wave.
    let time = 2.0_f64.powi(-54);
    assert_eq!(
        line.lossless_wave_on_side(time, true, TransmissionLineTimeSide::Incoming),
        5.0_f64.mul_add(time, 1.0)
    );
    assert_eq!(
        line.lossless_wave_slope_on_side(time, true, TransmissionLineTimeSide::Incoming)
            .unwrap(),
        5.0
    );
}

#[test]
fn the_interval_after_a_line_event_is_read_through_samples_after_it() {
    // A launched wave that turns a corner at the event clock 2: t^2 before,
    // 4 + 8 (t - 2) - (t - 2)^2 after. The far end reads it a delay later.
    let before = |t: Value| t * t;
    let after = |t: Value| 4.0 + 8.0 * (t - 2.0) - (t - 2.0) * (t - 2.0);
    let delay = 4.0;
    for mode in [
        DelayedInterpolationMode::Quadratic,
        DelayedInterpolationMode::XyceTra,
    ] {
        let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, delay);
        line.lossless_interpolation_mode = mode;
        for t in [0.0, 1.0] {
            line.update_history(t, before(t), 0.0, -before(t), 0.0);
        }
        line.accept_history_event(TransmissionLineHistoryEvent {
            time: 2.0,
            incoming: [4.0, 0.0, -4.0, 0.0],
            outgoing: [4.0, 0.0, -4.0, 0.0],
            incoming_wave_slopes: [4.0, -4.0],
            outgoing_wave_slopes: [8.0, -8.0],
        })
        .unwrap();
        line.update_history(2.5, after(2.5), 0.0, -after(2.5), 0.0);
        let read = |line: &TransmissionLine, t: Value| {
            line.lossless_wave_on_side(t + delay, true, TransmissionLineTimeSide::Outgoing)
        };
        let chord = 4.0 + (after(2.5) - 4.0) * 0.5;
        // With no sample after it yet, the newest interval is read linearly.
        assert_eq!(read(&line, 2.25), chord);
        line.update_history(3.0, after(3.0), 0.0, -after(3.0), 0.0);
        let (value, slope) = if mode == DelayedInterpolationMode::Quadratic {
            // The quadratic through 2, 2.5 and 3 is the wave itself.
            (after(2.25), 7.5)
        } else {
            // Xyce reads the interval after a corner linearly.
            (chord, (after(2.5) - 4.0) / 0.5)
        };
        assert!((read(&line, 2.25) - value).abs() < 1e-13, "{mode:?}");
        let rate = line
            .lossless_wave_slope_on_side(2.25 + delay, true, TransmissionLineTimeSide::Outgoing)
            .unwrap();
        assert!((rate - slope).abs() < 1e-12, "{mode:?}");
        // Before the event the wave is read through the samples on its own
        // side, the event's incoming value among them.
        assert!((read(&line, 1.5) - before(1.5)).abs() < 1e-13, "{mode:?}");
        // An interval with an event at each end has no third sample on its
        // side of both, and is read linearly.
        line.accept_history_event(TransmissionLineHistoryEvent {
            time: 3.5,
            incoming: [after(3.5), 0.0, -after(3.5), 0.0],
            outgoing: [after(3.5), 0.0, -after(3.5), 0.0],
            incoming_wave_slopes: [5.0, -5.0],
            outgoing_wave_slopes: [0.0, 0.0],
        })
        .unwrap();
        line.accept_history_event(TransmissionLineHistoryEvent {
            time: 4.0,
            incoming: [after(3.5), 0.0, -after(3.5), 0.0],
            outgoing: [after(3.5), 0.0, -after(3.5), 0.0],
            incoming_wave_slopes: [0.0, 0.0],
            outgoing_wave_slopes: [0.0, 0.0],
        })
        .unwrap();
        line.update_history(4.5, after(3.5), 0.0, -after(3.5), 0.0);
        assert_eq!(read(&line, 3.75), after(3.5));
    }
}

#[test]
fn an_event_arrives_at_the_other_port_only_where_it_changed_a_launched_wave() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    let event = |time, outgoing, outgoing_wave_slopes| TransmissionLineHistoryEvent {
        time,
        incoming: [1.0, 0.0, -1.0, 0.0],
        outgoing,
        incoming_wave_slopes: [2.0, -2.0],
        outgoing_wave_slopes,
    };
    let unchanged = [1.0, 0.0, -1.0, 0.0];
    // Both waves continue through 0.25; the backward wave turns at 0.5.
    line.accept_history_event(event(0.25, unchanged, [2.0, -2.0]))
        .unwrap();
    line.accept_history_event(event(0.5, unchanged, [2.0, 3.0]))
        .unwrap();
    assert_eq!(
        line.next_history_event_arrival_after(0.0).unwrap(),
        Some(1.5)
    );
    // Under the deck's tolerance a corner counts once a step one delay long
    // would cut its kink by more than reltol |w| + vntol; a jump counts too.
    line.set_arrival_tolerances(1e-3, 1e-6);
    line.accept_history_event(event(0.75, unchanged, [2.004, -2.0]))
        .unwrap();
    line.accept_history_event(event(1.0, [1.5, 0.0, -1.0, 0.0], [2.0, -2.0]))
        .unwrap();
    assert_eq!(
        line.next_history_event_arrival_after(1.5).unwrap(),
        Some(2.0)
    );
    line.accept_history_event(event(1.25, unchanged, [2.005, -2.0]))
        .unwrap();
    assert_eq!(
        line.next_history_event_arrival_after(2.0).unwrap(),
        Some(2.25)
    );
}

/// A line arrives only where a held event launched a wave, however the
/// events reached it: committed one by one, restored from a checkpoint, or
/// aged out of the window behind the newest point.
#[test]
fn a_restored_line_arrives_where_the_line_it_was_taken_from_does() {
    let mut line = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    line.update_history(0.0, 0.0, 0.0, 0.0, 0.0);
    let event = |time, outgoing_wave_slopes| TransmissionLineHistoryEvent {
        time,
        incoming: [1.0, 0.0, -1.0, 0.0],
        outgoing: [1.0, 0.0, -1.0, 0.0],
        incoming_wave_slopes: [2.0, -2.0],
        outgoing_wave_slopes,
    };
    // The waves turn at 0.5 and 1.0 only.
    for (time, slopes) in [
        (0.25, [2.0, -2.0]),
        (0.5, [2.0, 3.0]),
        (0.75, [2.0, -2.0]),
        (1.0, [-1.0, 3.0]),
    ] {
        line.accept_history_event(event(time, slopes)).unwrap();
    }
    let mut restored = TransmissionLine::new("T1".into(), 1, 0, 2, 0, 50.0, 1.0);
    restored
        .restore_checkpoint_state(&line.checkpoint_state().unwrap())
        .unwrap();
    for (after, want) in [
        (0.0, Some(1.5)),
        (1.25, Some(1.5)),
        (1.5, Some(2.0)),
        (1.75, Some(2.0)),
        (2.0, None),
    ] {
        for held in [&line, &restored] {
            assert_eq!(
                held.next_history_event_arrival_after(after).unwrap(),
                want,
                "after {after}"
            );
        }
    }
    // Once the newest point is 1.5 delays past 0.5, the event there is out
    // of the window, and only the one at 1.0 arrives.
    line.update_history(2.25, 1.0, 0.0, -1.0, 0.0);
    assert_eq!(
        line.next_history_event_arrival_after(0.0).unwrap(),
        Some(2.0)
    );
}
