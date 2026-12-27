//! Mixed-clock tests using the circuit's coordinator and converter root ledger.
use super::*;
use crate::config::{ForeignEventTick, HdlOutputCollector, HdlPoint};

const SOURCE: &str = r#"`timescale 1ns/1ns
`begin_keywords "1800-2017"
module sampler(input logic adc, aux, output bit q, prior, timer);
    initial begin
        #1; timer=1;
        $display("timer %0d %g %b", $time, $abstime*1e12, q);
    end
    always_ff @(posedge adc or negedge adc) if ($abstime > 0.0) begin
        if ($stime != $time || $realtime != $time) $display("inconsistent tick");
        prior <= q;
        q <= adc;
        $display("active %0d %g %b%b%b", $time, $abstime*1e12, adc, q, timer);
    end
    always @(q) if ($abstime > 0.0)
        $display("after %0d %g %b%b%b", $time, $abstime*1e12, adc, q, timer);
    always @(aux) if ($abstime > 0.0)
        $display("foreign %0d %g %b", $time, $abstime*1e12, aux);
endmodule
`end_keywords"#;
const FLOOR: f64 = 1e-18;

fn controller(rule: ForeignEventTick, pair: bool) -> (MixedSignalHost, Arc<HdlOutputCollector>) {
    let mut h =
        MixedSignalHost::compile(SOURCE, None, "xu", &[], SchedulerLimits::default()).unwrap();
    h.begin_analog_analysis(2).unwrap();
    let output = Arc::new(HdlOutputCollector::new());
    let mut coordinator = shared::MixedDigitalCoordinator::enroll(
        std::slice::from_mut(&mut h),
        &Default::default(),
        &rspice_veriloga::NoPipelineControl,
    )
    .unwrap();
    coordinator.test_schedule_and_output(false, output.clone());
    coordinator.set_foreign_event_tick(rule);
    h.standalone = Some(Box::new(StandaloneExecution::new(coordinator)));
    h.start_digital_execution().unwrap();
    h.set_analog_step_floor(FLOOR);
    assert_eq!(super::super::tests::add_root(&mut h, 0.5, 0.5), 0);
    if pair {
        assert_eq!(super::super::tests::add_root(&mut h, 0.5, 0.5), 1);
    }
    open(&mut h, 0.0, 0.0);
    h.force_digital(&[("adc", "0"), ("aux", "0")]).unwrap();
    settle(&mut h);
    h.accept_trial().unwrap();
    assert!(output.take().is_empty());
    (h, output)
}

fn settle(h: &mut MixedSignalHost) {
    while h.settle_analog_bridges(&[]).unwrap() {}
}

fn open(h: &mut MixedSignalHost, time: f64, voltage: f64) {
    h.begin_trial(
        time,
        time - h.state.accepted_time,
        IntegrationCoefficients::inactive(),
        time == 0.0,
        false,
    )
    .unwrap();
    h.sample_converter_inputs(|_, _, _, _| Some(voltage))
        .unwrap();
}

// Run the selected A/D decision through the converter lane, separate from
// ordinary XSPICE activations driven by StandaloneInputs::settle_active.
fn publish(h: &mut MixedSignalHost, drives: &[(&str, &str)]) {
    h.force_digital(drives).unwrap();
    let mut wheel = h.standalone.take().unwrap();
    wheel.cursor.as_mut().unwrap().note_converter_decisions(h);
    wheel
        .coordinator
        .publish_converter_inputs_with(
            wheel.cursor.as_mut().unwrap(),
            std::slice::from_mut(h),
            &[],
            &mut wheel.inputs,
        )
        .unwrap();
    wheel
        .coordinator
        .synchronize(std::slice::from_mut(h))
        .unwrap();
    h.standalone = Some(wheel);
    settle(h);
}

fn release(h: &mut MixedSignalHost, output: &HdlOutputCollector, expected: &[(u64, &str)]) {
    assert!(output.take().is_empty(), "uncommitted HDL output");
    h.accept_trial().unwrap();
    let records = output.take();
    assert_eq!(records.len(), expected.len(), "{records:?}");
    for (record, &(tick, text)) in records.iter().zip(expected) {
        assert_eq!(record.tick, tick);
        assert_eq!(record.text, text);
        assert_eq!(
            record.point,
            HdlPoint::Transient {
                time: h.state.accepted_time
            }
        );
        assert!((record.seconds - h.state.accepted_time).abs() < 1e-20);
    }
}

fn crossing(h: &mut MixedSignalHost, output: &HdlOutputCollector, ps: u32, retry: bool) {
    let target = f64::from(ps) * 1e-12;
    let end = target + 100e-12;
    let start = h.state.accepted_time;
    let low = h.state.accepted_adc_voltages[0];
    let sample = |t| low + (0.5 - low) * ((t - start) / (target - start));
    // Reject the overshoot and land the interpolated threshold.
    open(h, end, sample(end));
    settle(h);
    let landing = h.boundary_refinement_time(FLOOR, false).unwrap().unwrap();
    assert!((landing - target).abs() < 1e-20);
    h.reject_trial().unwrap();
    let (level, old, tick, active, after) = match ps {
        350 => ("1", "0", 0, "active 0 350 100\n", "after 0 350 110\n"),
        650 => ("1", "0", 1, "active 1 650 100\n", "after 1 650 110\n"),
        850 => ("0", "1", 1, "active 1 850 010\n", "after 1 850 000\n"),
        _ => unreachable!(),
    };
    for reject in [true, false] {
        if reject && !retry {
            continue;
        }
        open(h, landing, sample(landing));
        settle(h);
        let decision = h.scratch.ledger.decided(0, landing).unwrap();
        assert!((decision.time - target).abs() < 1e-20);
        assert_eq!(
            decision.bit,
            if level == "1" {
                FourStateBit::One
            } else {
                FourStateBit::Zero
            }
        );
        publish(h, &[("adc", level)]);
        assert_eq!(h.read_digital("q").unwrap(), level);
        assert_eq!(h.read_digital("prior").unwrap(), old);
        assert_eq!(h.read_digital("timer").unwrap(), "0");
        assert_eq!(h.next_event_time().unwrap(), Some(1e-9));
        if reject {
            h.reject_trial().unwrap();
            assert_eq!(h.state.accepted_time, start);
            assert_eq!(h.read_digital("q").unwrap(), old);
            assert!(output.take().is_empty());
        } else {
            release(h, output, &[(tick, active), (tick, after)]);
            assert_eq!(h.state.accepted_tick, 0);
            assert!((h.state.accepted_adc_transition_times[0].unwrap() - target).abs() < 1e-20);
        }
    }
}

#[test]
fn threshold_nba_order_retry_and_pending_timer_survive_same_tick_restore() {
    for rule in [ForeignEventTick::Nearest, ForeignEventTick::Floor] {
        for (first, pair) in [(350, false), (650, false), (650, true)] {
            let (mut h, output) = controller(rule, false);
            let start = h.checkpoint().unwrap();
            for replay in [false, true] {
                if replay {
                    h.restore(&start).unwrap();
                }
                crossing(&mut h, &output, first, replay);
                if replay {
                    let pending = h.checkpoint().unwrap();
                    h.restore(&pending).unwrap();
                }
                if pair {
                    open(&mut h, 0.75e-9, 1.0);
                    settle(&mut h);
                    release(&mut h, &output, &[]);
                    crossing(&mut h, &output, 850, replay);
                }
                open(&mut h, 1e-9, if pair { 0.0 } else { 1.0 });
                settle(&mut h);
                assert_eq!(h.read_digital("timer").unwrap(), "1");
                assert_eq!(h.next_event_time().unwrap(), None);
                let timer = if pair {
                    "timer 1 1000 0\n"
                } else {
                    "timer 1 1000 1\n"
                };
                release(&mut h, &output, &[(1, timer)]);
            }
        }
    }
}

#[test]
fn foreign_wake_obeys_its_rule_then_clamps_to_the_published_tick() {
    for (rule, tick) in [(ForeignEventTick::Nearest, 1), (ForeignEventTick::Floor, 0)] {
        let (mut h, output) = controller(rule, false);
        open(&mut h, 0.65e-9, 0.5_f64.next_up());
        h.force_digital(&[("aux", "1")]).unwrap();
        settle(&mut h);
        publish(&mut h, &[("adc", "1")]);
        h.force_digital(&[("aux", "0")]).unwrap();
        settle(&mut h);
        release(
            &mut h,
            &output,
            &[
                (tick, &format!("foreign {tick} 650 1\n")),
                (1, "active 1 650 100\n"),
                (1, "after 1 650 110\n"),
                (1, "foreign 1 650 0\n"),
            ],
        );
    }
}

#[test]
fn feedback_crossing_keeps_the_causal_endpoint_and_its_floor_tick() {
    let endpoint = 0.65e-9;
    for (independent, prior) in [(false, false), (true, false), (false, true)] {
        let (mut h, output) = controller(ForeignEventTick::Nearest, independent);
        let saved = h.checkpoint().unwrap();
        for replay in [false, true] {
            if replay {
                h.restore(&saved).unwrap();
            }
            // Root 0 crosses only after the digital write changes the solve.
            // Root 1, if present, crossed independently at this endpoint.
            let sample = |h: &mut MixedSignalHost, voltage| {
                open(h, endpoint, voltage);
                h.sample_converter_inputs(|_, _, _, i| {
                    Some(if i == 0 { voltage } else { 0.5_f64.next_up() })
                })
                .unwrap();
            };
            sample(&mut h, 0.0);
            settle(&mut h);
            h.note_shared_digital_feedback();
            settle(&mut h);
            h.reject_trial().unwrap();
            sample(&mut h, 1.0);
            if prior {
                h.force_digital(&[("aux", "1")]).unwrap();
            }
            settle(&mut h);
            assert_eq!(h.boundary_refinement_time(FLOOR, false).unwrap(), None);
            assert_eq!(
                h.trial.as_ref().unwrap().vectors.transition_times[0],
                Some(endpoint)
            );
            if independent {
                assert!(!h.scratch.ledger.carries(endpoint, 1));
                publish(&mut h, &[("adc", "1"), ("aux", "1")]);
                release(
                    &mut h,
                    &output,
                    &[
                        (1, "active 1 650 100\n"),
                        (1, "foreign 1 650 1\n"),
                        (1, "after 1 650 110\n"),
                    ],
                );
            } else {
                publish(&mut h, &[("adc", "1")]);
                if prior {
                    release(
                        &mut h,
                        &output,
                        &[
                            (1, "foreign 1 650 1\n"),
                            (1, "active 1 650 100\n"),
                            (1, "after 1 650 110\n"),
                        ],
                    );
                } else {
                    release(
                        &mut h,
                        &output,
                        &[(0, "active 0 650 100\n"), (0, "after 0 650 110\n")],
                    );
                }
            }
            assert_eq!(h.state.accepted_adc_transition_times[0], Some(endpoint));
            assert_eq!(h.next_event_time().unwrap(), Some(1e-9));
        }
    }
}
