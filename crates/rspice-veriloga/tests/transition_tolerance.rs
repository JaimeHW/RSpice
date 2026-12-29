//! Transition timing policy on the paired runtime backend.
mod support;
use rspice_veriloga::{
    CompilerOptions, NoPipelineControl, ScalarParameterValue, VerilogACompiler,
    device::VerilogADevice,
};
use support::DeviceFixture;

fn trial(device: &mut VerilogADevice, time: f64, input: f64) -> f64 {
    device.set_time(time);
    device.update_voltages(&[input]);
    device.try_evaluate().unwrap()[0]
}

#[test]
fn a_late_discrete_edge_refines_only_outside_the_authored_window() {
    // Binary-exact seconds pin the inclusive boundary without roundoff.
    for (operand, tolerance, retry) in [
        ("", None, None),
        (",0", Some(0.0), Some(0.25)),
        (",0.03125", Some(0.03125), Some(0.25)),
        (",0.0625", Some(0.0625), None),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module edge_time(p); inout p; electrical p;
             analog I(p)<+transition(V(p),0.25,1,1{operand}); endmodule"
        ));
        if tolerance.is_none() {
            assert!(fixture.model.transition_tolerances.is_empty());
        } else {
            assert_eq!(fixture.model.transition_tolerances, [tolerance]);
        }
        let mut device = fixture.device("X", &[1]);
        device.set_analysis_type(2);
        assert_eq!(trial(&mut device, 0., 0.), 0.);
        device.advance_state();
        device.set_transition_input_step_origin(Some(0.));
        assert_eq!(trial(&mut device, 0.3125, 1.), 0.0625);
        assert_eq!(device.transition_corner_refinement_time(), retry);
        assert_eq!(device.try_transient_event_refinement_time().unwrap(), None);

        // Replacing the speculative trial consumes neither the delayed event
        // nor its slope and clears any earlier refinement request.
        assert_eq!(trial(&mut device, 0.25, 1.), 0.);
        assert_eq!(device.transition_corner_refinement_time(), None);
        device.advance_state();
        assert_eq!(device.try_transient_event_time().unwrap(), Some(1.25));
        assert_eq!(trial(&mut device, 0.75, 1.), 0.5);
    }
}

#[test]
fn restarting_a_device_drops_the_previous_trials_discrete_step() {
    let fixture = DeviceFixture::compile(
        "module restart_ramp(p); inout p; electrical p; analog I(p)<+transition(V(p),0,1,1); endmodule",
    );
    for restore in [false, true] {
        let mut device = fixture.device("X", &[1]);
        device.try_begin_analysis(2).unwrap();
        assert_eq!(trial(&mut device, 0., 0.), 0.);
        device.advance_state();
        let saved = device.checkpoint_state().unwrap();
        device.set_transition_input_step_origin(Some(0.));
        assert_eq!(trial(&mut device, 0.5, 1.), 0.5);
        if restore {
            device.validate_checkpoint_state(&saved).unwrap();
            device.apply_validated_checkpoint_state(&saved);
        } else {
            device.try_begin_analysis(2).unwrap();
            assert_eq!(trial(&mut device, 0., 0.), 0.);
            device.advance_state();
        }
        // No host step belongs to the new trial, so its ramp starts at 0.5.
        assert_eq!(trial(&mut device, 0.5, 1.), 0., "restore={restore}");
        device.advance_state();
        assert_eq!(device.try_transient_event_time().unwrap(), Some(1.5));
    }
}

#[test]
fn transition_stamp_keeps_a_finite_slope_when_the_unit_gain_underflows() {
    let fixture = DeviceFixture::compile(
        "module scaled(p); inout p; electrical p;
         analog I(p)<+transition(1e308*V(p),0,1e308,1e308); endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    #[cfg(feature = "native")]
    assert!(device.is_using_native());
    device.set_analysis_type(2);
    assert_eq!(trial(&mut device, 0., 0.), 0.);
    device.advance_state();
    device.set_transition_input_step_origin(Some(0.));
    // The edge weight is 1e-326, but the input direction is 1e308.
    device.set_timestep(1e-18);
    device.set_time(1e-18);
    let (mut gain, mut rhs) = (0., 0.);
    device
        .try_stamp(&[1.], |_, _, g| gain += g, |_, i| rhs += i)
        .unwrap();
    assert!((gain - 1e-18).abs() < 1e-33, "{gain}");
    assert!(rhs.abs() < 1e-33, "{rhs}");
}

#[test]
fn delayed_reversal_stamps_only_the_slope_since_the_new_edge() {
    let fixture = DeviceFixture::compile(
        "module ramp(p); inout p; electrical p; analog I(p)<+transition(V(p),0.25,1,0.5); endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    device.set_analysis_type(2);
    assert_eq!(trial(&mut device, 0., 0.), 0.);
    device.advance_state();
    device.set_transition_input_step_origin(Some(0.));
    assert_eq!(trial(&mut device, 0.25, 2.), 0.);
    device.advance_state();
    device.set_transition_input_step_origin(Some(0.25));
    device.set_time(0.625);
    let (mut gain, mut rhs) = (0., 0.);
    device
        .try_stamp(&[-1.], |_, _, g| gain += g, |_, i| rhs += i)
        .unwrap();
    assert_eq!(gain, 0.25);
    assert_eq!(-gain - rhs, -0.25);
}

#[test]
fn a_filter_in_a_transition_time_advances_once_and_owns_one_history() {
    let width = "transition(1+V(p),0,1,1,0.125)";
    for timing in [width.to_owned(), format!("1,{width}")] {
        let fixture = DeviceFixture::compile(&format!(
            "module widths(p); inout p; electrical p;
             analog I(p)<+transition(V(p),0,{timing}); endmodule"
        ));
        // The inner filter's tolerance belongs to one site, even when
        // its result supplies the default for both directions.
        assert_eq!(fixture.model.transition_tolerances, [Some(0.125), None]);
        let mut device = fixture.device("X", &[1]);
        device.set_analysis_type(2);
        // At t=1 the width is 1. By the falling edge at t=2 the inner
        // filter has reached 2, so the fall completes at t=4.
        for (t, input, expected) in [
            (0., 0., 0.),
            (1., 1., 0.),
            (1.5, 1., 0.5),
            (2., 0., 1.),
            (3., 0., 0.5),
            (4., 0., 0.),
        ] {
            assert_eq!(trial(&mut device, t, input), expected, "{timing} at {t}");
            device.try_advance_state().unwrap();
        }
    }
}

#[test]
fn specialization_preserves_distinct_policies_on_sibling_sites() {
    let source = "module timing(p); inout p; electrical p; parameter real tt=0.125;
        analog I(p)<+transition(V(p),0.25,1,1,tt/2)+transition(V(p),0.5,1,1,0);
        endmodule";
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let original = compiler.compile_runtime(source, None).unwrap();
    assert_eq!(
        original.model.transition_tolerances,
        [Some(0.0625), Some(0.)]
    );
    let report = compiler
        .specialize_mixed_runtime_typed(
            &original.canonical_ir,
            &[("tt", ScalarParameterValue::Real(0.5))],
            &NoPipelineControl,
        )
        .unwrap();
    assert_eq!(report.model.transition_tolerances, [Some(0.25), Some(0.)]);
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("X", report.model, &report.canonical_ir, &[1])
            .unwrap();
    device.set_analysis_type(2);
    trial(&mut device, 0., 0.);
    device.advance_state();
    device.set_transition_input_step_origin(Some(0.));
    trial(&mut device, 0.4375, 1.);
    assert_eq!(device.transition_corner_refinement_time(), None);
}

#[test]
fn queued_reversal_resumes_at_the_interrupted_rise_and_preserves_time_tol() {
    let fixture = DeviceFixture::compile(
        "module pulse(p); inout p; electrical p; analog I(p)<+transition(V(p),0.5,1,1,0); endmodule",
    );
    let mut original = fixture.device("X", &[1]);
    original.set_analysis_type(2);
    for (time, input) in [(0., 0.), (0.25, 1.), (0.5, 0.)] {
        assert_eq!(trial(&mut original, time, input), 0.);
        original.advance_state();
    }
    let saved = original.checkpoint_state().unwrap();
    let mut resumed = fixture.device("X", &[1]);
    resumed.set_analysis_type(2);
    resumed.validate_checkpoint_state(&saved).unwrap();
    resumed.apply_validated_checkpoint_state(&saved);
    for device in [&mut original, &mut resumed] {
        for (time, expected) in [(0.75, 0.), (1., 0.25), (1.25, 0.)] {
            assert_eq!(device.try_transient_event_time().unwrap(), Some(time));
            assert_eq!(trial(device, time, 0.), expected);
            // With no new input edge, asking at the landing must see the
            // same schedule before and after accepting the pending edge.
            let next = device.try_transient_event_time().unwrap();
            device.advance_state();
            assert_eq!(next, device.try_transient_event_time().unwrap());
        }
        device.set_transition_input_step_origin(Some(1.25));
        trial(device, 2., 1.);
        assert_eq!(device.transition_corner_refinement_time(), Some(1.75));
    }
}
