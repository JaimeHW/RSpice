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
