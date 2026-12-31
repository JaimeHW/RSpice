use rspice_veriloga::device::{VerilogADevice, VerilogADeviceCheckpoint};

mod support;

use support::DeviceFixture;

fn evaluate(device: &mut VerilogADevice, time: f64, timestep: f64) -> f64 {
    device.set_analysis_type(2);
    device.set_time(time);
    device.set_timestep(timestep);
    device.update_voltages(&[0.0]);
    device.try_evaluate().expect("timer evaluation succeeds")[0]
}

#[test]
fn one_shot_timer_fires_once_and_schedules_an_exact_timepoint() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module one_shot_timer(p, n);
    inout p, n;
    electrical p, n;
    real ticks;
    analog begin
        @(timer(1.0)) ticks = ticks + 1.0;
        I(p, n) <+ ticks;
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device, 0.0, 0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), Some(1.0));

    // The point at the timer solves its left limit; the event acts from its
    // instant on.
    assert_eq!(evaluate(&mut device, 1.0, 1.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(evaluate(&mut device, 1.0, 1.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), None);

    device.advance_state();
    assert_eq!(
        evaluate(&mut device, 1.1, 0.1).to_bits(),
        1.0_f64.to_bits(),
        "Newton reevaluation at the timer must fire it once"
    );
    device.advance_state();
    assert_eq!(
        evaluate(&mut device, 1.2, 0.1).to_bits(),
        1.0_f64.to_bits(),
        "the accepted one-shot event must not repeat"
    );
}

#[test]
fn a_long_step_keeps_the_exact_open_timer_endpoint_after_restart() {
    let model = DeviceFixture::compile(
        r#"
module narrow_timer(p,n);
    inout p,n; electrical p,n; real ticks;
    analog begin
        @(timer(1e-9)) ticks = ticks + 1;
        I(p,n) <+ ticks;
    end
endmodule
"#,
    );
    let edge = 1e-9;
    for end in [1.0, 1e8] {
        let mut device = model.device("A", &[1, 0]);
        evaluate(&mut device, 0.0, 0.0);
        device.advance_state();
        // This wide first interval legitimately contains the event. Reject
        // the trial and land on the breakpoint instead.
        evaluate(&mut device, end, end);
        evaluate(&mut device, edge, edge);
        device.advance_state();
        assert_eq!(device.variable("ticks"), Some(1.0));
        let saved = device.checkpoint_state().unwrap();
        let decoded = VerilogADeviceCheckpoint::from_words(
            saved.instance_name.clone(),
            saved.model_name.clone(),
            saved.source_digest.clone(),
            saved.shape_identity.clone(),
            &saved.to_words(),
        )
        .unwrap();
        let mut resumed = model.device("A", &[1, 0]);
        resumed.validate_checkpoint_state(&decoded).unwrap();
        resumed.apply_validated_checkpoint_state(&decoded);
        for mut current in [device, resumed] {
            // Subtracting the width from end recovers a value below edge,
            // even zero for the longer interval.
            assert!(end - (end - edge) < edge);
            for _ in 0..2 {
                evaluate(&mut current, end, end - edge);
            }
            current.advance_state();
            assert_eq!(current.variable("ticks"), Some(1.0));
        }

        let mut first = model.device("A", &[1, 0]);
        evaluate(&mut first, 0.0, 0.0);
        first.advance_state();
        evaluate(&mut first, end, end);
        first.advance_state();
        assert_eq!(first.variable("ticks"), Some(1.0));
    }
}

#[test]
fn a_conditional_inout_call_updates_static_storage_at_each_timer() {
    let model = DeviceFixture::compile(
        r#"
module counter(p,n);
    inout p,n;
    electrical p,n;
    real sample;
    analog function real bump;
        inout x; real x;
        begin x=x+1; bump=x; end
    endfunction
    analog @(timer(1,2)) begin : holder
        real c=3.5;
        if (bump(c)>0) sample=c;
    end
    analog I(p,n)<+sample;
endmodule"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    for (step, expected) in [0.0, 0.0, 4.5, 4.5, 5.5].into_iter().enumerate() {
        let dt = if step == 0 { 0.0 } else { 1.0 };
        assert_eq!(evaluate(&mut device, step as f64, dt), expected);
        device.advance_state();
    }
}

#[test]
fn a_checkpoint_cannot_pair_a_trial_time_with_old_event_state() {
    for update in ["@(timer(1))", "@(timer(1,1))", ""] {
        let model = DeviceFixture::compile(&format!(
            "module counter(p,n); inout p,n; electrical p,n; real ticks;
             analog begin {update} ticks=ticks+1; I(p,n)<+ticks; end endmodule"
        ));
        let mut device = model.device("A", &[1, 0]);
        assert_eq!(device.checkpoint_state().unwrap().accepted.time, 0.0);
        evaluate(&mut device, 0.0, 0.0);
        device.advance_state();
        let accepted = device.checkpoint_state().unwrap();
        let before = device.variable("ticks").unwrap();
        evaluate(&mut device, 1.0, 1.0);
        let error = device.checkpoint_state().unwrap_err();
        assert!(
            error.to_string().contains("unaccepted transient"),
            "{error}"
        );
        device.validate_checkpoint_state(&accepted).unwrap();
        device.apply_validated_checkpoint_state(&accepted);
        evaluate(&mut device, 1.0, 1.0);
        device.advance_state();
        assert_eq!(device.variable("ticks"), Some(before + 1.0));
        assert_eq!(device.checkpoint_state().unwrap().accepted.time, 1.0);
    }
}

#[test]
fn localparam_prologue_precedes_named_block_initialization() {
    assert_eq!(
        sampled_currents(
            r#"
            localparam integer offset=2, start=offset+1;
            real sample;
            analog @(timer(1,2)) begin : counter
                real c=start;
                c=c+1;
                sample=c;
            end
            analog I(p,n)<+sample;
        "#
        ),
        [4.0, 5.0, 6.0]
    );
}

#[test]
fn procedural_unrolling_preserves_named_storage_across_iterations_and_timer_events() {
    // A static local belongs to its declaration. The nested array shadows
    // the scalar, and each generated lane is a distinct declaration.
    assert_eq!(
        sampled_currents(
            r#"
            integer i;
            real sample;
            analog @(timer(1,2))
                for(i=0;i<2;i=i+1) begin : outer
                    real c=3.5;
                    c=c+1;
                    repeat(2) begin : inner
                        real c[0:1]='{1,2};
                        c[1]=c[1]+1;
                        sample=c[1];
                    end
                    sample=sample+10*c;
                end
            analog I(p,n)<+sample;
        "#
        ),
        [61.0, 85.0, 109.0]
    );
    assert_eq!(
        sampled_currents(
            r#"
            genvar g;
            analog for(g=0;g<2;g=g+1) begin : lane
                real value;
                @(timer(1,2)) repeat(2) begin : holder
                    real c=3.5;
                    c=c+1;
                    value=c;
                end
                I(p,n)<+value;
            end
        "#
        ),
        [11.0, 15.0, 19.0]
    );
}

#[test]
fn named_function_locals_start_once_per_call_in_runtime_and_unrolled_loops() {
    assert_eq!(
        sampled_currents(
            r#"
            real sample;
            analog function real acc;
                input count; integer count;
                begin
                    repeat(count) begin : holder
                        real c;
                        real a[0:1]='{1,2};
                        c=c+1;
                        a[1]=a[1]+1;
                        acc=c+10*a[1];
                    end
                end
            endfunction
            analog @(timer(1,2)) sample=acc(2)+100*acc(3);
            analog I(p,n)<+sample;
        "#
        ),
        [5342.0; 3]
    );
    assert_eq!(
        sampled_currents(
            r#"
            real sample;
            analog function real acc;
                input step; integer step;
                begin
                    repeat(2) begin : holder
                        real c=3.5;
                        c=c+step;
                        acc=c;
                    end
                end
            endfunction
            analog @(timer(1,2)) sample=acc(2)+10*acc(3);
            analog I(p,n)<+sample;
        "#
        ),
        [102.5; 3]
    );
}

fn sampled_currents(body: &str) -> [f64; 3] {
    let model = DeviceFixture::compile(&format!(
        "module sample_storage(p,n); inout p,n; electrical p,n; {body} endmodule"
    ));
    let mut device = model.device("A1", &[1, 0]);
    let mut currents = [0.0; 3];
    for step in 0..=6 {
        let dt = if step == 0 { 0.0 } else { 1.0 };
        let current = evaluate(&mut device, step as f64, dt);
        if step > 0 && step % 2 == 0 {
            currents[step / 2 - 1] = current;
        }
        device.advance_state();
    }
    currents
}

#[test]
fn deferred_timer_eligibility_belongs_to_the_incoming_trial() {
    let gate = "@(timer(1.125)) en=1;";
    let clock = "@(timer(1,1,0,en)) begin ticks=ticks+1; fired=$abstime; end
                 @(timer(1,0,0,en)) missed=missed+1;
                 @(timer(1,-1,0,en)) missed=missed+1;";
    for events in [format!("{gate} {clock}"), format!("{clock} {gate}")] {
        let model = DeviceFixture::compile(&format!(
            "module gated(p,n); inout p,n; electrical p,n;
             integer en,ticks,missed; real fired;
             analog begin {events} I(p,n)<+ticks; end endmodule"
        ));
        let mut device = model.device("A", &[1, 0]);
        evaluate(&mut device, 0.0, 0.0);
        device.advance_state();
        assert_eq!(device.try_transient_event_time().unwrap(), Some(1.125));
        for (time, count, next) in [
            (1.125, 0.0, 2.0),
            (1.25, 0.0, 2.0),
            (2.0, 1.0, 3.0),
            (2.125, 1.0, 3.0),
        ] {
            let saved = device.checkpoint_state().unwrap();
            let mut resumed = model.device("A", &[1, 0]);
            resumed.validate_checkpoint_state(&saved).unwrap();
            resumed.apply_validated_checkpoint_state(&saved);
            // A rejected long trial can cover a later eligible tick. Neither
            // its event image nor another Newton evaluation may leak through.
            evaluate(&mut resumed, 3.0, 3.0 - saved.accepted.time);
            for current in [&mut device, &mut resumed] {
                for _ in 0..2 {
                    let left = evaluate(current, time, time - saved.accepted.time);
                    assert_eq!(left, if time <= 2.0 { 0.0 } else { 1.0 });
                    assert_eq!(current.variable_after_events("ticks"), Some(count));
                    assert_eq!(current.variable_after_events("missed"), Some(0.0));
                    assert_eq!(current.variable_after_events("fired"), Some(count * 2.0));
                }
                current.advance_state();
                assert_eq!(current.try_transient_event_time().unwrap(), Some(next));
            }
            assert_eq!(
                device.checkpoint_state().unwrap().to_words(),
                resumed.checkpoint_state().unwrap().to_words()
            );
        }
    }
}

#[test]
fn a_retried_gated_timer_publishes_random_and_file_effects_once() {
    use rspice_veriloga_runtime::{AnalogTaskArgument, AnalogTaskKind};
    let model = DeviceFixture::compile(
        r#"module gated_log(p,n); inout p,n; electrical p,n;
        integer arm,seed,sample,hits;
        analog begin
          @(initial_step) seed=314159;
          @(timer(1.125)) arm=1;
          @(timer(1,1,0,arm)) begin
             hits=hits+1;
             sample=$random(seed);
             $debug("trial %g",$abstime);
             $display("tick %d",sample);
             $fdisplay(32'h8000_0001,"tick %d",sample);
          end
          I(p,n)<+hits;
        end endmodule"#,
    );
    let mut reference = model.device("X", &[1, 0]);
    let mut retried = model.device("X", &[1, 0]);
    for (start, end) in [
        (0.0, 0.0),
        (0.0, 1.125),
        (1.125, 1.5),
        (1.5, 2.0),
        (2.0, 2.25),
        (2.25, 3.0),
    ] {
        let mut debug_times = Vec::new();
        // Reject a long trial that reaches the next tick, then repeat
        // the actual point twice. Only $debug can escape a discarded solve.
        if start >= 1.125 {
            let late = if start < 2.0 { 2.0 } else { 3.0 };
            evaluate(&mut retried, late, late - start);
            debug_times.push(late);
        }
        let tick = matches!(end, 2.0 | 3.0);
        for _ in 0..2 {
            evaluate(&mut retried, end, end - start);
            if tick {
                debug_times.push(end);
            }
        }
        evaluate(&mut reference, end, end - start);
        reference.try_advance_state().unwrap();
        retried.try_advance_state().unwrap();
        let take = |device: &mut VerilogADevice, expected: &[f64]| {
            let mut actual = Vec::new();
            let committed = device
                .drain_accepted_analog_tasks()
                .filter(|call| {
                    if call.kind != AnalogTaskKind::Debug {
                        return true;
                    }
                    let Some(AnalogTaskArgument::Real(time)) = call.arguments.last() else {
                        panic!("debug time")
                    };
                    actual.push(*time);
                    false
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "at {end}");
            assert_eq!(committed.len(), if tick { 2 } else { 0 });
            if tick {
                assert_eq!(committed[0].kind, AnalogTaskKind::Display);
                assert_eq!(committed[1].kind, AnalogTaskKind::FileDisplay);
                assert_eq!(committed[0].arguments.last(), committed[1].arguments.last());
            }
            committed
        };
        assert_eq!(
            take(&mut retried, &debug_times),
            take(
                &mut reference,
                if tick {
                    std::slice::from_ref(&end)
                } else {
                    &[]
                }
            )
        );
        assert_eq!(
            retried.checkpoint_state().unwrap().to_words(),
            reference.checkpoint_state().unwrap().to_words()
        );
        let saved = retried.checkpoint_state().unwrap();
        retried = model.device("X", &[1, 0]);
        retried.validate_checkpoint_state(&saved).unwrap();
        retried.apply_validated_checkpoint_state(&saved);
    }
}

#[test]
fn adjacent_timers_preserve_both_absolute_times_and_incoming_gate() {
    let ulp = 1.0_f64.next_up() - 1.0;
    for offset in [0, 8, 16, 17, 32] {
        let later = 1.0 + offset as f64 * ulp;
        let early = "@(timer(1.0,0,0)) begin first=$abstime; a=a+1; en=1; end
                     @(timer(1.5,0,0)) begin neighbor=$abstime; d=d+1; end";
        let late = format!(
            "@(timer({later:.17e},0,0)) begin second=$abstime; b=b+1; end
             @(timer({later:.17e},0.5,0,en)) begin gated=$abstime; c=c+1; end"
        );
        for events in [format!("{early} {late}"), format!("{late} {early}")] {
            let fixture = DeviceFixture::compile(&format!(
                "module pair(p,n); inout p,n; electrical p,n;
                 integer a,b,c,d,en; real first,second,gated,neighbor;
                 analog begin {events} I(p,n)<+a+b+c+d; end endmodule"
            ));
            let mut device = fixture.device("X", &[1, 0]);
            device.set_analog_step_floor(8.0 * ulp);
            evaluate(&mut device, 0.0, 0.0);
            device.advance_state();
            assert_eq!(device.try_transient_event_time().unwrap(), Some(1.0));
            evaluate(&mut device, 1.0, 1.0);
            device.try_advance_state().unwrap();
            if offset != 0 {
                assert_eq!(device.variable("b"), Some(0.0), "{events}");
                assert_eq!(device.try_transient_event_time().unwrap(), Some(later));
                let saved = device.checkpoint_state().unwrap();
                device = fixture.device("X", &[1, 0]);
                device.set_analog_step_floor(8.0 * ulp);
                device.validate_checkpoint_state(&saved).unwrap();
                device.apply_validated_checkpoint_state(&saved);
                evaluate(&mut device, later, later - 1.0);
                device.try_advance_state().unwrap();
            }
            assert_eq!(device.variable("a"), Some(1.0));
            assert_eq!(device.variable("b"), Some(1.0));
            assert_eq!(device.variable("c"), Some(f64::from(offset != 0)));
            assert_eq!(device.variable("first"), Some(1.0));
            assert_eq!(device.variable("second"), Some(later));
            assert_eq!(
                device.variable("gated"),
                Some(if offset != 0 { later } else { 0.0 })
            );
            // The advertised periodic successor has the same separation
            // from a different one-shot. The previously disabled clock also
            // stays in phase and fires on this cycle.
            assert_eq!(device.try_transient_event_time().unwrap(), Some(1.5));
            evaluate(&mut device, 1.5, 1.5 - later);
            device.try_advance_state().unwrap();
            assert_eq!(device.variable("c"), Some(1.0), "{events}");
            assert_eq!(device.variable("d"), Some(1.0));
            assert_eq!(device.variable("neighbor"), Some(1.5));
            let next = 1.5 + offset as f64 * ulp;
            if offset != 0 {
                assert_eq!(device.try_transient_event_time().unwrap(), Some(next));
                evaluate(&mut device, next, next - 1.5);
                device.try_advance_state().unwrap();
            }
            assert_eq!(device.variable("c"), Some(1.0 + f64::from(offset != 0)));
            assert_eq!(device.variable("gated"), Some(next));
        }
    }
}

#[test]
fn a_periodic_timer_reports_the_first_missed_tick_even_on_a_later_tick() {
    let ulp = f64::EPSILON;
    let floor = 8.0 * ulp;
    for period in [0.25 * ulp, 4.0 * ulp, floor] {
        let fixture = DeviceFixture::compile(&format!(
            "module ticks(p,n); inout p,n; electrical p,n; integer q;
             analog begin @(timer(1.0,{period:.17e},0)) q=q+1;
             I(p,n)<+q; end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        device.set_analog_step_floor(floor);
        evaluate(&mut device, 0.0, 0.0);
        device.try_advance_state().unwrap();
        evaluate(&mut device, 1.0, 1.0);
        device.try_advance_state().unwrap();
        assert_eq!(device.variable("q"), Some(1.0));
        let saved = device.checkpoint_state().unwrap();
        evaluate(&mut device, 1.0 + floor, floor);
        if period == floor {
            device.try_advance_state().unwrap();
            assert_eq!(device.variable("q"), Some(2.0));
        } else {
            let error = device.try_advance_state().unwrap_err().to_string();
            let requested = if period < ulp {
                format!("within {period:.17e} s")
            } else {
                format!("requested {:.17e} s", 1.0 + period)
            };
            assert!(
                error.contains(&requested)
                    && error.contains(&format!("achievable {:.17e} s", 1.0 + floor)),
                "{error}"
            );
            device.apply_validated_checkpoint_state(&saved);
            assert_eq!(device.variable("q"), Some(1.0));
        }
    }
}

#[test]
fn a_timer_resolution_failure_is_transactional_and_only_for_explicit_zero() {
    let ulp = f64::EPSILON;
    let requested = 1.0 + 4.0 * ulp;
    let achievable = 1.0 + 8.0 * ulp;
    for (args, strict) in [
        (",0,0,1", true),
        (",0,,1", false),
        ("", false),
        (",0,1u", false),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module close(p,n); inout p,n; electrical p,n; integer a,b;
             analog begin @(timer(1.0)) a=a+1;
               @(timer({requested:.17e}{args})) b=b+1; I(p,n)<+a+b;
             end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        device.set_analog_step_floor(8.0 * ulp);
        evaluate(&mut device, 0.0, 0.0);
        device.try_advance_state().unwrap();
        evaluate(&mut device, 1.0, 1.0);
        device.try_advance_state().unwrap();
        let saved = device.checkpoint_state().unwrap();
        evaluate(&mut device, achievable, 8.0 * ulp);
        if strict {
            let error = device.try_advance_state().unwrap_err().to_string();
            for expected in [
                "resolution".to_owned(),
                format!("{requested:.17e}"),
                format!("{achievable:.17e}"),
            ] {
                assert!(error.contains(&expected), "{error}");
            }
            // A rejected trial cannot poison a later, resolvable evaluation.
            device.apply_validated_checkpoint_state(&saved);
            device.set_analog_step_floor(4.0 * ulp);
            evaluate(&mut device, requested, 4.0 * ulp);
        }
        device.try_advance_state().unwrap();
        assert_eq!(device.variable("a"), Some(1.0));
        assert_eq!(device.variable("b"), Some(1.0));
    }
}

#[cfg(any(not(feature = "native"), feature = "native-bytecode-contract-tests"))]
#[test]
fn bytecode_only_timers_preserve_explicit_zero_after_serialization() {
    let requested = 1.0 + 4.0 * f64::EPSILON;
    let floor = 8.0 * f64::EPSILON;
    for (args, strict) in [(",0,,1", false), (",0,0,1", true)] {
        let fixture = DeviceFixture::compile(&format!(
            "module close(p,n); inout p,n; electrical p,n; integer a,b;
             analog begin @(timer(1.0)) a=a+1;
               @(timer({requested:.17e}{args})) b=b+1; I(p,n)<+a+b;
             end endmodule"
        ));
        let bytes = serde_json::to_vec(&fixture.model).unwrap();
        let model: rspice_veriloga::CompiledModel = serde_json::from_slice(&bytes).unwrap();
        let mut device = VerilogADevice::try_new("X", model, &[1, 0]).unwrap();
        device.set_analog_step_floor(floor);
        evaluate(&mut device, 0.0, 0.0);
        device.try_advance_state().unwrap();
        evaluate(&mut device, 1.0, 1.0);
        device.try_advance_state().unwrap();
        evaluate(&mut device, 1.0 + floor, floor);
        let accepted = device.try_advance_state();
        if strict {
            let error = accepted.unwrap_err().to_string();
            assert!(
                error.contains("resolution") && error.contains(&format!("{requested:.17e}")),
                "{error}"
            );
        } else {
            accepted.unwrap();
        }
    }
}

#[test]
fn canonical_timers_reject_lost_or_swapped_tolerance_metadata() {
    let mut fixture = DeviceFixture::compile(
        "module clock(p,n); inout p,n; electrical p,n; integer nclock;
         analog begin @(timer(1n)) nclock=1; @(timer(2n,,0,1)) nclock=2;
             I(p,n)<+nclock; end endmodule",
    );
    let flags = fixture.model.timer_explicit_tolerances.as_mut().unwrap();
    assert_eq!(flags.as_slice(), &[false, true]);
    std::sync::Arc::make_mut(flags).swap(0, 1);
    let error = fixture
        .try_device("X", &[1, 0])
        .err()
        .expect("swapped timer controls");
    assert!(
        error.to_string().contains("timer tolerance metadata"),
        "{error}"
    );
    fixture.model.timer_explicit_tolerances = None;
    let error = fixture
        .try_device("X", &[1, 0])
        .err()
        .expect("lost timer controls");
    assert!(
        error
            .to_string()
            .contains("missing timer tolerance metadata"),
        "{error}"
    );
}

#[test]
fn an_invalid_timer_site_is_rejected_before_sizing_the_trial() {
    use rspice_veriloga::codegen::{AssignmentStep, Instruction};
    let mut model = DeviceFixture::compile(
        "module clock(p,n); inout p,n; electrical p,n; integer ticks;
         analog begin @(timer(1,1,0,V(p)>0)) ticks=ticks+1; I(p,n)<+ticks; end endmodule",
    );
    let site = model
        .model
        .assignment_steps
        .iter_mut()
        .find_map(|step| {
            let AssignmentStep::Assign(assignment) = step else {
                return None;
            };
            assignment.program.instructions.iter_mut().find_map(|op| {
                if let Instruction::TimerState(site) = op {
                    Some(site)
                } else {
                    None
                }
            })
        })
        .expect("the emitted timer site");
    *site = usize::MAX;
    let Err(error) = model.try_device("A", &[1, 0]) else {
        panic!("a malformed timer slot was accepted");
    };
    assert!(error.to_string().contains("timer slot"), "{error}");
}

#[test]
fn coincident_timers_use_the_same_enable_sample_even_across_slot_words() {
    // Guard both edges. Disabling an eligible timer cannot cancel it, and
    // enabling an ineligible one cannot retroactively fire it.
    let fillers = "@(timer(4)) ticks=ticks+1;\n".repeat(64);
    let model = DeviceFixture::compile(&format!(
        "module gated(p,n); inout p,n; electrical p,n; integer en,ticks;
         analog begin
             @(timer(1)) en=1;
             {fillers}
             @(timer(1,0,0,!en)) ticks=ticks+1;
             @(timer(1,0,0,en)) ticks=ticks+10;
             I(p,n)<+ticks;
         end endmodule"
    ));
    let mut device = model.device("A", &[1, 0]);
    evaluate(&mut device, 0.0, 0.0);
    device.advance_state();
    evaluate(&mut device, 1.0, 1.0);
    device.advance_state();
    assert_eq!(device.variable("ticks"), Some(1.0));
    assert_eq!(device.try_transient_event_time().unwrap(), Some(4.0));
}

#[test]
fn a_timer_can_book_its_successor_before_the_next_solve() {
    for origin in [0.0, 4e-9] {
        let model = DeviceFixture::compile(&format!(
            "module clock(p,n); inout p,n; electrical p,n; real edge_time,alias_time; integer ticks;
             analog begin
               @(initial_step) edge_time={origin:e};
               alias_time=edge_time;
               @(timer(alias_time)) begin
                 ticks=ticks+1;
                 edge_time=edge_time+1e-13;
               end
               I(p,n)<+ticks;
             end endmodule"
        ));
        let mut device = model.device("A", &[1, 0]);
        device.set_analysis_step(true, false);
        evaluate(&mut device, 0.0, 0.0);
        device.advance_state();
        device.set_analysis_step(false, false);
        let mut expected = if origin == 0.0 { 1e-13 } else { origin };
        let first = i32::from(origin == 0.0);
        for count in first..first + 4 {
            let saved = device.checkpoint_state().unwrap();
            assert_eq!(saved.accepted.timer_event_bound, Some(expected));
            let mut resumed = model.device("A", &[1, 0]);
            resumed.validate_checkpoint_state(&saved).unwrap();
            resumed.apply_validated_checkpoint_state(&saved);
            let width = expected - saved.accepted.time;
            // A rejected proposal cannot advance the schedule or run a body twice.
            evaluate(&mut resumed, expected + 1e-12, width + 1e-12);
            for _ in 0..2 {
                assert_eq!(evaluate(&mut resumed, expected, width), f64::from(count));
                assert_eq!(
                    resumed.variable_after_events("ticks"),
                    Some(f64::from(count + 1))
                );
            }
            resumed.advance_state();
            expected += 1e-13;
            assert_eq!(resumed.try_transient_event_time().unwrap(), Some(expected));
            device = resumed;
        }
    }
}

#[test]
fn cancelled_and_postponed_timers_leave_other_clocks_intact() {
    let model = DeviceFixture::compile(
        "module timers(p,n); inout p,n; electrical p,n; real later; integer enabled,ticks;
         analog begin
           @(initial_step) begin enabled=1; later=1.125; end
           @(timer(later)) ticks=ticks+10;
           @(timer(1,0.125,0,enabled)) begin enabled=0; later=2; ticks=ticks+1; end
           @(timer(1.5)) ticks=ticks+2;
           $bound_step(0.0625);
           I(p,n)<+absdelay(ticks,0.25);
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    for i in 0..=32 {
        let time = f64::from(i) / 16.0;
        device.set_analysis_step(i == 0, false);
        let current = evaluate(&mut device, time, time.min(0.0625));
        device.advance_state();
        let delivered = if i <= 20 {
            0.0
        } else if i <= 28 {
            1.0
        } else {
            3.0
        };
        assert_eq!(current, delivered, "delayed current at {time}");
        assert_eq!(device.transient_bound_step(), Some(0.0625));
        if i == 16 {
            assert_eq!(device.try_transient_event_time().unwrap(), Some(1.25));
        }
        let (ticks, next) = match i {
            16 => (1.0, Some(1.5)),
            24 => (3.0, Some(2.0)),
            32 => (13.0, None),
            _ => continue,
        };
        assert_eq!(device.variable("ticks"), Some(ticks));
        let saved = device.checkpoint_state().unwrap();
        assert_eq!(saved.accepted.timer_event_bound, next);
    }
}

#[test]
fn periodic_timer_schedules_each_future_event() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module periodic_timer(p, n);
    inout p, n;
    electrical p, n;
    real ticks;
    analog begin
        @(timer(1.0, 0.5, 0.0, 1.0)) ticks = ticks + 1.0;
        I(p, n) <+ ticks;
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device, 0.0, 0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), Some(1.0));
    assert_eq!(evaluate(&mut device, 1.0, 1.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), Some(0.5));
    device.advance_state();
    assert_eq!(evaluate(&mut device, 1.5, 0.5).to_bits(), 1.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), Some(0.5));
    device.advance_state();
    assert_eq!(
        evaluate(&mut device, 1.75, 0.25).to_bits(),
        2.0_f64.to_bits()
    );
}

#[test]
fn timer_null_period_and_tolerance_keep_the_later_enable_slot() {
    let model = DeviceFixture::compile(
        "module slots(p,n); inout p,n; electrical p,n; integer ticks;
         analog begin
           @(timer(1n,,,1)) ticks=ticks+1;
           @(timer(1n,1n,,1)) ticks=ticks+10;
           @(timer(1n,,0,0)) ticks=ticks+100;
           I(p,n)<+ticks;
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    for (time, expected) in [(0.0, 0.0), (1e-9, 11.0), (2e-9, 21.0)] {
        evaluate(&mut device, time, time.min(1e-9));
        device.advance_state();
        assert_eq!(device.variable("ticks"), Some(expected));
    }
}

#[test]
fn disabled_timer_neither_fires_nor_limits_the_stepper() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module disabled_timer(p, n);
    inout p, n;
    electrical p, n;
    real ticks;
    analog begin
        @(timer(1.0, 0.5, 1.0e-12, 0.0)) ticks = ticks + 1.0;
        I(p, n) <+ ticks;
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device, 0.0, 0.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), None);
    device.advance_state();
    assert_eq!(evaluate(&mut device, 1.0, 1.0).to_bits(), 0.0_f64.to_bits());
    assert_eq!(device.transient_bound_step(), None);
    device.advance_state();
    assert_eq!(evaluate(&mut device, 1.5, 0.5).to_bits(), 0.0_f64.to_bits());
}
