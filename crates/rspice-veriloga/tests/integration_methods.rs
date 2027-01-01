mod support;

use rspice_veriloga::device::{VerilogADevice, VerilogADeviceCheckpoint};
use rspice_veriloga::vm::IntegrationCoefficients;
use support::DeviceFixture;

fn assert_close(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= 1.0e-12,
        "{label}: expected {expected}, got {actual}"
    );
}

#[test]
fn derivative_jacobians_match_first_transient_candidates_and_accepted_history() {
    let model = DeviceFixture::compile(
        "module first_derivative(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+ddt(V(p,n)*V(p,n)); endmodule",
    );
    for (name, coefficients) in [
        (
            "BE",
            IntegrationCoefficients {
                active: true,
                derivative_scale: 4.0,
                previous_value_scale: 4.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 0.0,
            },
        ),
        (
            "TR",
            IntegrationCoefficients {
                active: true,
                derivative_scale: 8.0,
                previous_value_scale: 8.0,
                older_value_scale: 0.0,
                previous_derivative_scale: 1.0,
            },
        ),
        (
            "Gear2",
            IntegrationCoefficients {
                active: true,
                derivative_scale: 6.0,
                previous_value_scale: 8.0,
                older_value_scale: -2.0,
                previous_derivative_scale: 0.0,
            },
        ),
    ] {
        let mut device = model.device(name, &[1, 0]);
        device.set_analysis_type(2);
        device.set_integration_coefficients(coefficients);
        for initialized in [false, true] {
            let voltage = 1.5;
            let mut jacobian = 0.0;
            device
                .try_stamp(
                    &[voltage],
                    |row, col, value| {
                        assert_eq!((row, col), (0, 0));
                        jacobian += value;
                    },
                    |_, _| {},
                )
                .unwrap();
            let mut values = [0.0; 2];
            for (value, delta) in values.iter_mut().zip([-1e-6, 1e-6]) {
                device.update_voltages(&[voltage + delta]);
                *value = device.try_evaluate().unwrap()[0];
            }
            let numerical = (values[1] - values[0]) / 2e-6;
            let expected = if initialized {
                2.0 * voltage * coefficients.derivative_scale
            } else {
                0.0
            };
            assert!(
                (numerical - expected).abs() < 1e-7,
                "{name} initialized={initialized}: finite difference {numerical}, expected {expected}"
            );
            assert!(
                (jacobian - numerical).abs() < 1e-7,
                "{name} initialized={initialized}: Jacobian {jacobian}, finite difference {numerical}"
            );
            device.update_voltages(&[voltage]);
            device.try_evaluate().unwrap();
            device.advance_state();
        }
    }
}

#[test]
fn derivative_curvature_preserves_initialization_and_complex_ac_transfer() {
    let model = DeviceFixture::compile(
        "module curvature(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+ddx(ddt(V(p,n)*V(p,n)*V(p,n)),V(p,n)); endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.set_timestep(0.25);
    for initialized in [false, true] {
        let mut jacobian = 0.0;
        device
            .try_stamp(&[1.5], |_, _, value| jacobian += value, |_, _| {})
            .unwrap();
        assert_close(
            jacobian,
            if initialized { 36.0 } else { 0.0 },
            "DDT curvature",
        );
        assert_close(
            device.try_evaluate().unwrap()[0],
            if initialized { 27.0 } else { 0.0 },
            "DDT first partial",
        );
        device.advance_state();
    }
    // AC is independent of whether transient history has been initialized.
    for mut device in [model.device("FRESH", &[1, 0]), device] {
        device.set_analysis_type(1);
        let mut jacobian = (0.0, 0.0);
        device
            .try_stamp_small_signal_complex(&[1.5], 2.0, |_, _, re, im| {
                jacobian.0 += re;
                jacobian.1 += im;
            })
            .unwrap();
        assert_eq!(jacobian.0, 0.0);
        assert_close(jacobian.1, 18.0 * std::f64::consts::TAU, "AC curvature");
    }
}

#[test]
fn derivative_companions_preserve_finite_large_value_differences() {
    let model = DeviceFixture::compile(
        "module large_derivative(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+ddt(V(p,n)); endmodule",
    );
    for (scale, previous_scale, older_scale, derivative_scale) in [
        (4.0, 4.0, 0.0, 0.0),
        (8.0, 8.0, 0.0, 1.0),
        (6.0, 8.0, -2.0, 0.0),
    ] {
        let mut device = model.device("A", &[1, 0]);
        device.set_analysis_type(2);
        device.set_integration_coefficients(IntegrationCoefficients {
            active: true,
            derivative_scale: scale,
            previous_value_scale: previous_scale,
            older_value_scale: older_scale,
            previous_derivative_scale: derivative_scale,
        });
        let previous = 1e308_f64;
        device.update_voltages(&[previous]);
        assert_eq!(device.try_evaluate().unwrap()[0], 0.0);
        device.advance_state();
        let current = f64::from_bits(previous.to_bits() + 1);
        device.update_voltages(&[current]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            scale * (current - previous)
        );
    }
}

#[test]
fn circular_integrator_jacobians_follow_the_initialization_and_wrap_branch() {
    let model = DeviceFixture::compile(
        r#"
module circular_jacobian(p,n,x,m,c,o);
    inout p,n,x,m,c,o; electrical p,n,x,m,c,o;
    analog I(p,n) <+ idtmod(V(x,n),V(c,n),V(m,n),V(o,n));
endmodule
"#,
    );
    let check = |device: &mut rspice_veriloga::device::VerilogADevice,
                 voltages: [f64; 5],
                 expected: [f64; 4]| {
        let mut jacobian = [0.0; 5];
        device
            .try_stamp(
                &voltages,
                |row, col, value| {
                    assert_eq!(row, 0);
                    jacobian[col] += value;
                },
                |_, _| {},
            )
            .unwrap();
        for (column, expected) in (1..5).zip(expected) {
            let mut values = [0.0; 2];
            for (value, delta) in values.iter_mut().zip([-1.0e-6, 1.0e-6]) {
                let mut probe = voltages;
                probe[column] += delta;
                device.update_voltages(&probe);
                *value = device.try_evaluate().unwrap()[0];
            }
            let finite_difference = (values[1] - values[0]) / 2.0e-6;
            assert!(
                (finite_difference - expected).abs() < 1.0e-8,
                "column {column}: finite difference {finite_difference}, expected {expected}"
            );
            assert_close(
                jacobian[column],
                expected,
                &format!("Jacobian column {column}"),
            );
        }
        device.update_voltages(&voltages);
        device.try_evaluate().unwrap();
    };
    let mut device = model.device("A1", &[1, 0, 2, 3, 4, 5]);
    check(
        &mut device,
        [0.0, 1.5, 3.0, 5.0, 0.25],
        [0.0, -1.0, 1.0, 0.0],
    );
    device.advance_state();
    device.set_analysis_type(2);
    device.set_timestep(0.25);
    for (modulus, modulus_gain) in [(3.0, -1.0), (2.0, -2.0), (4.0, -1.0)] {
        check(
            &mut device,
            [0.0, 1.5, modulus, 5.0, 0.25],
            [0.25, modulus_gain, 0.0, 0.0],
        );
    }
    let mut direct = model.device("A2", &[1, 0, 2, 3, 4, 5]);
    direct.set_analysis_type(2);
    direct.set_integration_coefficients(IntegrationCoefficients {
        active: true,
        derivative_scale: 8.0,
        previous_value_scale: 8.0,
        older_value_scale: 0.0,
        previous_derivative_scale: 1.0,
    });
    check(
        &mut direct,
        [0.0, 1.5, 3.0, 5.0, 0.25],
        [0.25, -1.0, 1.0, 0.0],
    );
}

#[test]
fn integral_jacobians_preserve_dc_initialization_and_complex_ac_transfer() {
    for operator in [
        "idt(V(x,n),V(c,n)*V(c,n))",
        "idtmod(V(x,n),V(c,n)*V(c,n),V(m,n),0.25)",
    ] {
        let source = format!(
            "module integral(p,n,x,c,m); inout p,n,x,c,m; electrical p,n,x,c,m;
            analog I(p,n)<+{operator}; endmodule"
        );
        let model = DeviceFixture::compile(&source);
        let wrapped = operator.starts_with("idtmod");
        let bias = [0.0, 1.5, 5.0, 3.0];
        for (coefficients, input_gain, ic_gain) in [
            (IntegrationCoefficients::inactive(), 0.0, 10.0),
            (
                IntegrationCoefficients {
                    active: true,
                    derivative_scale: 8.0,
                    previous_value_scale: 8.0,
                    older_value_scale: 0.0,
                    previous_derivative_scale: 1.0,
                },
                0.25,
                10.0,
            ),
        ] {
            let mut device = model.device("A1", &[1, 0, 2, 3, 4]);
            device.set_analysis_type(if coefficients.active { 2 } else { 0 });
            device.set_integration_coefficients(coefficients);
            let mut jacobian = [0.0; 4];
            device
                .try_stamp(
                    &bias,
                    |row, col, value| {
                        assert_eq!(row, 0);
                        jacobian[col] += value;
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(
                jacobian,
                [0.0, input_gain, ic_gain, if wrapped { -8.0 } else { 0.0 }],
                "{operator}"
            );
        }
        let mut device = model.device("A1", &[1, 0, 2, 3, 4]);
        device.set_analysis_type(1);
        let frequency = 2.0;
        let mut jacobian = [(0.0, 0.0); 4];
        device
            .try_stamp_small_signal_complex(&bias, frequency, |row, col, re, im| {
                assert_eq!(row, 0);
                jacobian[col].0 += re;
                jacobian[col].1 += im;
            })
            .unwrap();
        assert_close(
            jacobian[1].1,
            -1.0 / (std::f64::consts::TAU * frequency),
            "AC integrand derivative",
        );
        assert_eq!(jacobian[1].0, 0.0);
        assert_eq!(
            jacobian[2],
            (0.0, 0.0),
            "AC holds the initial condition fixed"
        );
        assert_eq!(jacobian[3], (if wrapped { -8.0 } else { 0.0 }, 0.0));
    }
}

#[test]
fn integral_initial_conditions_retain_higher_order_derivatives() {
    for expression in [
        "idt(0.0,V(c,n)*V(c,n)*V(c,n))",
        "idtmod(0.0,V(c,n)*V(c,n)*V(c,n),7.0,0.25)",
    ] {
        let model = DeviceFixture::compile(&format!(
            "module curvature(p,n,c); inout p,n,c; electrical p,n,c;
            analog I(p,n)<+ddx({expression},V(c,n)); endmodule"
        ));
        let mut device = model.device("A1", &[1, 0, 2]);
        let mut jacobian = 0.0;
        device
            .try_stamp(
                &[0.0, 5.0],
                |row, col, value| {
                    assert_eq!((row, col), (0, 1));
                    jacobian += value;
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(jacobian, 30.0, "{expression}");
        assert_eq!(device.try_evaluate().unwrap(), vec![75.0]);
    }
}

#[test]
fn analog_integrators_follow_solver_companion_coefficients() {
    // Each statement its own program, so each operator's value reads apart.
    let model = DeviceFixture::compile_per_statement(
        r#"
`include "disciplines.vams"
module integration_contract(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ ddt(V(p, n));
        I(p, n) <+ idt(2.0 * $abstime, 0.0);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);

    device.set_time(0.0);
    device.set_timestep(0.0);
    device.update_voltages(&[1.0]);
    let initial = device.try_evaluate().expect("initial evaluation");
    assert_close(initial[0], 0.0, "initial ddt");
    assert_close(initial[1], 0.0, "initial idt");
    device.advance_state();

    device.set_time(0.5);
    device.set_timestep(0.5);
    device.set_integration_coefficients(IntegrationCoefficients {
        active: true,
        derivative_scale: 4.0,
        previous_value_scale: 4.0,
        older_value_scale: 0.0,
        previous_derivative_scale: 1.0,
    });
    device.update_voltages(&[3.0]);
    let trapezoidal = device.try_evaluate().expect("trapezoidal evaluation");
    assert_close(trapezoidal[0], 8.0, "trapezoidal ddt");
    assert_close(trapezoidal[1], 0.25, "trapezoidal idt");
    let repeated = device.try_evaluate().expect("repeated Newton evaluation");
    assert_eq!(trapezoidal, repeated, "candidate state must be idempotent");
    device.advance_state();

    device.set_time(1.0);
    device.set_timestep(0.5);
    device.set_integration_coefficients(IntegrationCoefficients {
        active: true,
        derivative_scale: 3.0,
        previous_value_scale: 4.0,
        older_value_scale: -1.0,
        previous_derivative_scale: 0.0,
    });
    device.update_voltages(&[6.0]);
    let gear2 = device.try_evaluate().expect("Gear-2 evaluation");
    assert_close(gear2[0], 7.0, "Gear-2 ddt");
    assert_close(gear2[1], 1.0, "Gear-2 idt");
}

#[test]
fn first_transient_step_uses_the_operating_point_as_history() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module operating_point_history(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddt(V(p, n));
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);

    device.set_time(0.0);
    device.set_timestep(0.0);
    device.update_voltages(&[5.0]);
    assert_close(
        device.try_evaluate().expect("operating-point evaluation")[0],
        0.0,
        "operating-point ddt",
    );

    // The operating point is intentionally not accepted as a transient
    // step. Starting integration must still seed its value as history.
    device.set_time(0.25);
    device.set_timestep(0.25);
    device.update_voltages(&[6.0]);
    assert_close(
        device.try_evaluate().expect("first transient evaluation")[0],
        4.0,
        "first-step ddt",
    );
}

#[test]
fn rejected_first_integration_candidate_does_not_initialize_accepted_history() {
    // Each statement its own program, so each operator's value reads apart.
    let model = DeviceFixture::compile_per_statement(
        r#"
`include "disciplines.vams"
module rejected_first_candidate(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ ddt(V(p, n));
        I(p, n) <+ idt(V(p, n), 10.0);
        I(p, n) <+ idtmod(V(p, n), 0.25, 2.0, 0.0);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);
    device.set_timestep(0.5);

    device.update_voltages(&[4.0]);
    let rejected = device.try_evaluate().expect("first candidate evaluation");
    assert_close(rejected[0], 0.0, "first-candidate ddt");
    assert_close(rejected[1], 12.0, "first-candidate idt");
    assert_close(rejected[2], 0.25, "first-candidate idtmod");

    device.update_voltages(&[6.0]);
    let accepted = device
        .try_evaluate()
        .expect("replacement candidate evaluation");
    assert_close(accepted[0], 0.0, "replacement-candidate ddt");
    assert_close(accepted[1], 13.0, "replacement-candidate idt");
    assert_close(accepted[2], 1.25, "replacement-candidate idtmod");
    device.advance_state();

    device.set_time(0.5);
    device.update_voltages(&[8.0]);
    let next = device
        .try_evaluate()
        .expect("next accepted-history evaluation");
    assert_close(next[0], 4.0, "accepted-history ddt");
    assert_close(next[1], 17.0, "accepted-history idt");
    assert_close(next[2], 1.25, "accepted-history idtmod");
}

#[test]
fn direct_transient_seeds_nonzero_initial_history_before_gear2() {
    // Each statement its own program, so each operator's value reads apart.
    let model = DeviceFixture::compile_per_statement(
        r#"
`include "disciplines.vams"
module direct_transient_history(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ ddt(V(p, n));
        I(p, n) <+ idt(1.0, 0.5);
        I(p, n) <+ idtmod(1.0, 0.5, 1.0, 0.0);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);
    device.set_time(0.5);
    device.set_integration_coefficients(
        IntegrationCoefficients::backward_euler(0.5).expect("a representable interval"),
    );
    device.update_voltages(&[2.0]);

    let first = device.try_evaluate().expect("direct first transient step");
    assert_close(first[0], 0.0, "direct first-step ddt");
    assert_close(first[1], 1.0, "direct first-step idt");
    assert_close(first[2], 0.0, "direct first-step idtmod");
    device.advance_state();

    let checkpoint = device
        .checkpoint_state()
        .expect("capture direct first-step history");
    assert_eq!(checkpoint.accepted.state_values_prev, vec![2.0, 1.0, 0.0]);
    assert_eq!(
        checkpoint.accepted.state_values_older,
        vec![2.0, 0.5, -0.5],
        "startup-seeded logical older lanes must be accepted atomically"
    );

    device.set_time(1.0);
    device.set_integration_coefficients(IntegrationCoefficients {
        active: true,
        derivative_scale: 3.0,
        previous_value_scale: 4.0,
        older_value_scale: -1.0,
        previous_derivative_scale: 0.0,
    });
    device.update_voltages(&[3.0]);
    let gear2 = device
        .try_evaluate()
        .expect("Gear-2 after direct first step");
    assert_close(gear2[0], 3.0, "direct-start Gear-2 ddt");
    assert_close(gear2[1], 1.5, "direct-start Gear-2 idt");
    assert_close(gear2[2], 0.5, "direct-start Gear-2 idtmod");
}

fn unit_trapezoid() -> IntegrationCoefficients {
    IntegrationCoefficients {
        active: true,
        derivative_scale: 2.0,
        previous_value_scale: 2.0,
        older_value_scale: 0.0,
        previous_derivative_scale: 1.0,
    }
}

fn resume_one_port(model: &DeviceFixture, device: &VerilogADevice) -> VerilogADevice {
    let saved = device.checkpoint_state().unwrap();
    let decoded = VerilogADeviceCheckpoint::from_words(
        saved.instance_name.clone(),
        saved.model_name.clone(),
        saved.source_digest.clone(),
        saved.shape_identity.clone(),
        &saved.to_words(),
    )
    .unwrap();
    assert_eq!(decoded, saved);
    let mut resumed = model.device("A", &[1, 0]);
    resumed.validate_checkpoint_state(&decoded).unwrap();
    resumed.apply_validated_checkpoint_state(&decoded);
    resumed
}

#[test]
fn a_timer_assignment_cannot_reopen_or_cancel_the_solved_crossings() {
    let model = DeviceFixture::compile(
        "module detectors(p,n); inout p,n; electrical p,n;
         integer level, raised, positive, crossed, above_in;
         real last, sampled;
         analog begin
            @(timer(1)) level=1;
            @(cross(level-0.5,+1)) raised=raised+1;
            @(above(level-0.5)) positive=positive+1;
            @(cross(V(p,n)-level-0.5,+1)) crossed=crossed+1;
            @(above(V(p,n)-level-0.5)) above_in=above_in+1;
            last=last_crossing(V(p,n)+level-0.5,+1);
            @(timer(1)) sampled=last;
            I(p,n)<+raised+positive+crossed+above_in+sampled;
         end endmodule",
    );
    for resume in [false, true] {
        let mut device = model.device("A", &[1, 0]);
        device.set_analysis_type(2);
        let mut previous = 0.0;
        for time in [0.0, 0.5, 1.0, 1.5, 2.0] {
            if time == 0.5 {
                // Reject a proposal which already saw the crossing and timer.
                device.set_time(1.0);
                device.set_timestep(1.0);
                device.update_voltages(&[1.0]);
                device.try_evaluate().unwrap();
            }
            device.set_time(time);
            device.set_timestep(time - previous);
            device.update_voltages(&[f64::from(time >= 1.0)]);
            for _ in 0..2 {
                device.try_evaluate().unwrap();
            }
            device.try_advance_state().unwrap();
            // The rising voltage crosses halfway from 0.5 to 1. The
            // timer's assignment reaches the detectors on the next solve.
            for (name, expected) in [
                ("raised", f64::from(time > 1.0)),
                ("positive", f64::from(time > 1.0)),
                ("crossed", f64::from(time >= 1.0)),
                ("above_in", f64::from(time >= 1.0)),
                ("sampled", if time >= 1.0 { 0.75 } else { 0.0 }),
            ] {
                assert_eq!(device.variable(name), Some(expected), "{name} at {time}");
            }
            if resume {
                device = resume_one_port(&model, &device);
            }
            previous = time;
        }
    }
}

#[test]
fn sampled_delays_follow_instance_transition_times_on_restart() {
    let model = DeviceFixture::compile(
        "`default_transition 0
         module sample_parameters(p,n); inout p,n; electrical p,n;
         parameter real tr=0;
         integer level=0;
         real h,held_edge,d,t;
         analog begin
            @(timer(0.5)) level=1;
            h=zi_nd(V(p,n),'{1},'{1},1,tr*0.5);
            held_edge=transition(level,0.5,tr,tr);
            d=absdelay(h,0.125);
            t=absdelay(held_edge,0.125);
            I(p,n)<+d+t;
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    for tr in [0.0, 0.5, 0.0] {
        device.try_set_parameter("tr", tr).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device.try_begin_analysis(2).unwrap();
        let mut previous = 0.0;
        for time in [0.0, 0.5, 0.75, 1.0, 1.125, 1.25] {
            device.set_time(time);
            device.set_timestep(time - previous);
            device.update_voltages(&[if time < 1.0 { 0.0 } else { 1.0 }]);
            device.try_evaluate().unwrap();
            let (d, t) = if time <= 1.125 {
                (0.0, 0.0)
            } else if tr == 0.0 {
                (1.0, 1.0)
            } else {
                (0.5, 0.25)
            };
            assert_close(device.variable("d").unwrap(), d, "parameterized zi");
            assert_close(device.variable("t").unwrap(), t, "parameterized transition");
            device.try_advance_state().unwrap();
            if time == 0.75 {
                let saved = device.checkpoint_state().unwrap();
                device = model.device("A", &[1, 0]);
                device.try_set_parameter("tr", tr).unwrap();
                device.try_resolve_parameter_defaults().unwrap();
                device.validate_checkpoint_state(&saved).unwrap();
                device.apply_validated_checkpoint_state(&saved);
            }
            previous = time;
        }
    }
}

#[test]
fn transport_of_an_instant_sample_holds_until_its_arrival() {
    let model = DeviceFixture::compile(
        "`default_transition 0
         module sampled(p,n); inout p,n; electrical p,n;
         integer level;
         real h,d,fast,choice,ramp,smooth,hard,late;
         analog begin
            @(timer(0.5)) level=1;
            @(timer(1.5)) level=0;
            h=zi_nd(V(p,n),'{1},'{1},1,0);
            d=absdelay(2*h+1,0.5);
            fast=absdelay(h,0.125);
            choice=absdelay(h>0.5 ? 3.0 : 1.0,0.125);
            ramp=zi_nd(V(p,n),'{1},'{1},1,0.5);
            smooth=absdelay(ramp,0.125);
            hard=transition(level,0.5,0,0);
            late=absdelay(hard,0.125);
            I(p,n)<+d+fast+choice+h+smooth+late;
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    let mut previous = 0.0;
    for time in [
        0.0, 0.5, 0.75, 1.0, 1.125, 1.25, 1.375, 1.5, 1.625, 1.75, 2.0, 2.125, 2.25, 2.5, 2.625,
    ] {
        device.set_time(time);
        device.set_timestep(time - previous);
        let input = 1.0 - (time - 1.0).abs().min(1.0);
        device.update_voltages(&[9.0]);
        device.try_evaluate().unwrap();
        if time == 1.0 || time == 2.0 {
            // Only the undelayed sample responds to this Newton iterate.
            let mut gain = 0.0;
            device
                .try_stamp(&[input], |_, _, value| gain += value, |_, _| {})
                .unwrap();
            assert_close(gain, 1.0, "sampled input gain");
        }
        device.update_voltages(&[input]);
        device.try_evaluate().unwrap();
        let held = |at: f64| f64::from(at > 1.0 && at <= 2.0);
        for (name, expected) in [
            ("h", f64::from((1.0..2.0).contains(&time))),
            ("d", 1.0 + 2.0 * held(time - 0.5)),
            ("fast", held(time - 0.125)),
            ("choice", 1.0 + 2.0 * held(time - 0.125)),
            ("late", held(time - 0.125)),
            (
                "smooth",
                (1.0 - 2.0 * ((time - 1.875).abs() - 0.25)).clamp(0.0, 1.0),
            ),
        ] {
            assert_close(
                device.variable(name).unwrap(),
                expected,
                &format!("{name} at {time}"),
            );
        }
        device.try_advance_state().unwrap();
        device = resume_one_port(&model, &device);
        previous = time;
    }
}

#[test]
fn delayed_jumps_update_outgoing_rates_without_replaying_a_timer() {
    let model = DeviceFixture::compile(
        "module delayed(p,n); inout p,n; electrical p,n;
         integer level, hits;
         real d,held,shadow,twice,smooth,total,low;
         analog begin
            @(timer(1)) level=1;
            @(timer(2)) level=0;
            d=absdelay(level,0.5);
            @(timer(1.5,1)) begin held=d; hits=hits+1; end
            shadow=absdelay(held,0.5);
            twice=absdelay(d,0.5);
            smooth=absdelay(slew(level,0.5,-0.5),0.5);
            total=idt(d,0);
            low=laplace_nd(d,'{1},'{1,1});
            I(p,n)<+shadow+twice+smooth+total+low;
         end endmodule",
    );
    for staged in [false, true] {
        let mut device = model.device("A", &[1, 0]);
        device.set_analysis_type(2);
        device.update_voltages(&[0.0]);
        device.try_evaluate().unwrap();
        device.advance_state();
        let mut previous = 0.0;
        let mut low = 0.0;
        for time in [0.5, 1., 1.5, 1.75, 2., 2.125, 2.5, 2.75, 3., 3.125, 3.5] {
            let dt = time - previous;
            let evaluate = |device: &mut VerilogADevice, time: f64, dt: f64| {
                device.set_time(time);
                device.set_timestep(dt);
                device.set_integration_coefficients(IntegrationCoefficients {
                    derivative_scale: 2. / dt,
                    previous_value_scale: 2. / dt,
                    ..unit_trapezoid()
                });
                device.update_voltages(&[0.0]);
                device.try_evaluate().unwrap();
            };
            evaluate(&mut device, time + 0.01, dt + 0.01);
            evaluate(&mut device, time, dt);
            if staged && time >= 1.5 && (time * 2.0).fract() == 0.0 {
                device.stage_delay_corners(false, true).unwrap();
            }
            let input = f64::from(time > 1.5 && time <= 2.5);
            low = ((2. - dt) * low + 2. * dt * input) / (2. + dt);
            // The first timer reads d=0 on the incoming side at 1.5.
            // Its held sample stays zero until 2.5, so its delay cannot
            // create a pulse between 2 and 2.25.
            for (name, expected) in [
                ("held", f64::from((2.5..3.5).contains(&time))),
                ("hits", (time - 0.5).floor()),
                ("shadow", f64::from(time > 3.0)),
                ("twice", f64::from(time > 2.0 && time <= 3.0)),
                ("smooth", (1.0 - (time - 2.5).abs()).max(0.0) * 0.5),
                ("total", (time - 1.5).clamp(0., 1.)),
                ("low", low),
            ] {
                assert_close(
                    device.variable_after_events(name).unwrap(),
                    expected,
                    &format!("{name} t={time} staged={staged}"),
                );
            }
            if staged {
                device.validate_advance_state().unwrap();
                device.apply_validated_advance_state();
                device = resume_one_port(&model, &device);
            } else {
                device.advance_state();
            }
            previous = time;
        }
    }
}

#[test]
fn consecutive_events_sample_the_transition_already_in_flight() {
    let model = DeviceFixture::compile(
        "`default_transition 0
         module ramps(p,n); inout p,n; electrical p,n;
         integer level;
         real ramp, delayed, direct, held, late, now;
         analog begin
            @(timer(1)) level=1;
            @(timer(2)) level=0;
            ramp=transition(level,0,2,2);
            delayed=transition(level,0.25,2,2);
            direct=transition(level,0,0,0);
            @(timer(2)) begin held=ramp; late=delayed; now=direct; end
            I(p,n)<+idt(ramp,0);
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.update_voltages(&[0.0]);
    device.try_evaluate().unwrap();
    device.advance_state();
    // No intermediate sample separates the two events. The second one
    // interrupts the ramp halfway through, so its area is 1/2.
    for (time, area) in [(1.0, 0.0), (2.0, 0.25), (3.0, 0.5)] {
        device.set_time(time);
        device.set_timestep(1.0);
        device.set_integration_coefficients(unit_trapezoid());
        device.update_voltages(&[0.0]);
        for _ in 0..2 {
            assert_eq!(device.try_evaluate().unwrap()[0], area);
            if time == 2.0 {
                assert_eq!(device.variable_after_events("held"), Some(0.5));
                assert_eq!(device.variable_after_events("late"), Some(0.375));
                assert_eq!(device.variable_after_events("now"), Some(0.0));
            }
        }
        device.advance_state();
        device = resume_one_port(&model, &device);
    }
}

#[test]
fn laplace_trapezoid_restarts_with_the_outgoing_derivative() {
    let model = DeviceFixture::compile(
        "module filters(p,n); inout p,n; electrical p,n;
         integer level;
         real low,high,held,feed;
         analog begin
            @(timer(1)) level=1;
            @(timer(2)) level=0;
            low=laplace_nd(level*V(p,n),'{1},'{1,1});
            high=laplace_nd(level*V(p,n),'{0,1},'{1,1});
            @(timer(2)) begin held=low; feed=high; end
            I(p,n)<+low;
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.update_voltages(&[1.0]);
    device.try_evaluate().unwrap();
    device.advance_state();
    // With x'=u-x and dt=1, trap gives 3*x_next=x+u_start+u_end.
    for (time, expected) in [(1.0, 0.0), (2.0, 2.0 / 3.0), (3.0, 2.0 / 9.0)] {
        device.set_time(time);
        device.set_timestep(1.0);
        device.set_integration_coefficients(unit_trapezoid());
        device.update_voltages(&[9.0]);
        device.try_evaluate().unwrap();
        device.update_voltages(&[1.0]);
        assert_close(device.try_evaluate().unwrap()[0], expected, "lowpass");
        if time == 1.0 {
            assert_eq!(
                device.default_state_truncation_limit(None, 1.0, 1.0, 1e-4, 1e-9),
                None
            );
        } else if time == 2.0 {
            assert_close(
                device.variable_after_events("held").unwrap(),
                expected,
                "held",
            );
            assert_close(
                device.variable_after_events("feed").unwrap(),
                -expected,
                "feed",
            );
        }
        device.advance_state();
        device = resume_one_port(&model, &device);
    }
}

#[test]
fn integral_steps_use_the_incoming_rate_for_error_and_outgoing_rate_for_trap() {
    let model = DeviceFixture::compile(
        "module pulse(p,q,r,n); inout p,q,r,n; electrical p,q,r,n;
         integer level;
         analog begin
            @(timer(1)) level=1;
            @(timer(3)) level=0;
            I(p,n)<+idt(level*V(p,n),0.375);
            I(q,n)<+idt(level*V(p,n),0.375,level==2);
            I(r,n)<+idtmod(level*V(p,n),0.375,3);
         end endmodule",
    );
    let mut device = model.device("A", &[1, 2, 3, 0]);
    device.set_analysis_type(2);
    device.update_voltages(&[2.0, 0.0, 0.0]);
    device.try_evaluate().unwrap();
    device.advance_state();
    device.set_timestep(1.0);
    device.set_integration_coefficients(unit_trapezoid());
    for (time, value, phase) in [
        (1.0, 0.375, 0.375),
        (2.0, 2.375, 2.375),
        (3.0, 4.375, 1.375),
        (4.0, 4.375, 1.375),
    ] {
        device.set_time(time);
        // A discarded event trial must leave no rate for its replacement.
        device.update_voltages(&[9.0, 0.0, 0.0]);
        device.try_evaluate().unwrap();
        device.update_voltages(&[2.0, 0.0, 0.0]);
        let outputs = device.try_evaluate().unwrap();
        assert_eq!(outputs, [value, value, phase], "t={time}");
        if time == 1.0 {
            // The incoming interval was flat, including at the landing.
            assert_eq!(
                device.default_state_truncation_limit(None, 1.0, 1.0, 1e-4, 1e-9),
                None
            );
        }
        device.advance_state();
    }
}

#[test]
fn idt_reset_rebases_an_explicit_companion_without_a_separate_timestep() {
    let model = DeviceFixture::compile(
        "module gated(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+idt(V(p,n), 0.375, V(p,n)<0); endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.set_integration_coefficients(IntegrationCoefficients::backward_euler(1.0).unwrap());
    for (time, voltage, expected) in [(1.0, 1e21, 1e21), (2.0, -1.0, 0.375), (3.0, 1.0, 1.375)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected);
        device.advance_state();
    }
}

#[test]
fn idt_reset_discards_large_history_and_restarts_with_the_outgoing_rate() {
    let model = DeviceFixture::compile(
        "module gated(p,n); inout p,n; electrical p,n;
         integer stage; real y,peak,held;
         analog begin
            @(timer(1)) stage=1;
            @(timer(3)) stage=2;
            y=idt(stage<2 ? 1e21 : V(p,n), 0.375+0.125*V(p,n), stage==1);
            @(timer(1)) peak=y;
            @(timer(3)) held=y;
            I(p,n)<+y;
         end endmodule",
    );
    let sample = |device: &mut VerilogADevice, voltage| {
        let mut jacobian = 0.0;
        device
            .try_stamp(&[voltage], |_, _, v| jacobian += v, |_, _| {})
            .unwrap();
        (device.variable("y").unwrap(), jacobian)
    };
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    sample(&mut device, 0.0);
    device.advance_state();
    device.set_timestep(1.0);
    device.set_time(1.0);
    sample(&mut device, 2.0);
    assert_eq!(device.variable_after_events("peak"), Some(0.625));
    device.advance_state();
    device.set_time(2.0);
    assert_eq!(sample(&mut device, 1.0), (0.5, 0.125));
    assert_eq!(sample(&mut device, 3.0), (0.75, 0.125));
    device.advance_state();
    device.set_time(3.0);
    for voltage in [4.0, 2.0] {
        let ic = 0.375 + 0.125 * voltage;
        assert_eq!(sample(&mut device, voltage), (ic, 0.125));
        assert_eq!(device.variable_after_events("held"), Some(ic));
    }
    device.advance_state();
    let restored = resume_one_port(&model, &device);
    // Trap starts with the outgoing 2 V/s. Gear2 starts with both
    // history samples at the released IC. Neither inherits the old rate.
    for (scale, previous, older, slope, expected) in [
        (1.0, 1.0, 0.0, 0.0, 6.625),
        (2.0, 2.0, 0.0, 1.0, 4.625),
        (1.5, 2.0, -0.5, 0.0, 4.625),
    ] {
        let mut resumed = restored.clone();
        for trial in [&mut device, &mut resumed] {
            trial.set_time(4.0);
            trial.set_timestep(1.0);
            trial.set_integration_coefficients(IntegrationCoefficients {
                active: true,
                derivative_scale: scale,
                previous_value_scale: previous,
                older_value_scale: older,
                previous_derivative_scale: slope,
            });
            let (value, jacobian) = sample(trial, 6.0);
            assert_close(value, expected, "released integral");
            assert_close(jacobian, scale.recip(), "released integral slope");
        }
    }
}

#[test]
fn idtmod_rebases_multistep_history_across_wraps_and_checkpoint_restore() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module idtmod_gear_history(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idtmod(1.0, 0.0, 1.0, 0.0);
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);

    for (time, expected) in [(0.6, 0.6), (1.2, 0.2)] {
        device.set_time(time);
        device.set_integration_coefficients(
            IntegrationCoefficients::backward_euler(0.6).expect("a representable interval"),
        );
        let phase = device.try_evaluate().expect("backward-Euler phase")[0];
        assert_close(phase, expected, "backward-Euler wrapped phase");
        device.advance_state();
    }

    let checkpoint = device
        .checkpoint_state()
        .expect("capture accepted common-branch history");
    assert_close(
        checkpoint.accepted.state_values_prev[0],
        0.2,
        "checkpoint wrapped previous lane",
    );
    assert_close(
        checkpoint.accepted.state_values_older[0],
        -0.4,
        "checkpoint rebased older lane",
    );

    let mut restored = model.device("A1", &[1, 0]);
    restored
        .validate_checkpoint_state(&checkpoint)
        .expect("checkpoint matches a fresh instance");
    restored.apply_validated_checkpoint_state(&checkpoint);

    let gear2 = IntegrationCoefficients {
        active: true,
        derivative_scale: 2.5,
        previous_value_scale: 10.0 / 3.0,
        older_value_scale: -5.0 / 6.0,
        previous_derivative_scale: 0.0,
    };
    for candidate in [&mut device, &mut restored] {
        candidate.set_analysis_type(2);
        candidate.set_time(1.8);
        candidate.set_integration_coefficients(gear2);
        let phase = candidate.try_evaluate().expect("Gear-2 wrapped phase")[0];
        assert_close(phase, 0.8, "Gear-2 phase after a wrap");
        assert_eq!(
            phase.to_bits(),
            candidate.try_evaluate().expect("repeated Gear-2 phase")[0].to_bits(),
            "repeated Newton evaluation must be idempotent",
        );
    }
}

#[test]
fn idtmod_rejects_an_explicit_nonpositive_modulus() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module invalid_idtmod_modulus(p, n);
    inout p, n;
    electrical p, n;
    parameter real modulus = 1.0;
    analog I(p, n) <+ idtmod(1.0, 0.0, modulus, 0.0);
endmodule
"#,
    );

    for modulus in [0.0, -1.0] {
        let mut device = model.device("A1", &[1, 0]);
        assert!(device.set_parameter("modulus", modulus));
        device.set_analysis_type(2);
        device.set_timestep(0.5);
        let error = device
            .try_evaluate()
            .expect_err("an explicitly supplied modulus must be positive");
        assert!(
            error
                .to_string()
                .contains("modulus must be finite and greater than zero"),
            "unexpected modulus={modulus} error: {error}"
        );
    }
}

#[test]
fn integrators_preserve_large_initial_conditions_and_local_wrapped_history() {
    // Each statement its own program, so each operator's value reads apart.
    let model = DeviceFixture::compile_per_statement(
        r#"
`include "disciplines.vams"
module large_integral(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ idt(0.0, 1.0e308);
        I(p, n) <+ idtmod(0.0, 1.0e16, 1.0, -0.5);
        I(p, n) <+ idtmod(0.0, 1.0e16, 1.0, 0.25);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);
    for (time, coefficients) in [
        (0.0, IntegrationCoefficients::inactive()),
        (0.25, IntegrationCoefficients::backward_euler(0.25).unwrap()),
        (
            0.5,
            IntegrationCoefficients {
                active: true,
                derivative_scale: 6.0,
                previous_value_scale: 8.0,
                older_value_scale: -2.0,
                previous_derivative_scale: 0.0,
            },
        ),
    ] {
        device.set_time(time);
        device.set_integration_coefficients(coefficients);
        let values = device.try_evaluate().expect("finite integral candidates");
        assert_eq!(values, vec![1.0e308, 0.0, 1.0], "time={time}");
        assert_eq!(device.try_evaluate().unwrap(), values, "Newton retry");
        device.advance_state();
    }
}

#[test]
fn idtmod_dynamic_modulus_preserves_accumulated_integral() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module dynamic_modulus(p, n, o);
    inout p, n, o;
    electrical p, n, o;
    analog I(p, n) <+ idtmod(0.0, 5.0, V(p, n), V(o, n));
endmodule
"#,
    );
    // Both explicit acceptance and operating-point promotion must retain 5,
    // although the visible initial phase is only 1.
    for accept_operating_point in [false, true] {
        let mut device = model.device("A1", &[1, 0, 2]);
        device.set_analysis_type(2);
        device.set_timestep(0.0);
        device.update_voltages(&[2.0, 0.0]);
        assert_close(device.try_evaluate().unwrap()[0], 1.0, "initial phase");
        if accept_operating_point {
            device.advance_state();
        }
        device.set_time(0.25);
        device.set_timestep(0.25);
        for (modulus, offset, expected) in [(3.0, 0.0, 2.0), (4.0, 0.25, 1.0), (2.0, 1.5, 3.0)] {
            device.update_voltages(&[modulus, offset]);
            for _ in 0..2 {
                assert_close(device.try_evaluate().unwrap()[0], expected, "Newton retry");
                assert!(
                    device.checkpoint_state().is_err(),
                    "an in-flight candidate cannot be serialized"
                );
            }
        }
        device.update_voltages(&[0.0, 0.0]);
        assert!(device.try_evaluate().is_err());
        assert!(
            device.try_advance_state().is_err(),
            "a failed retry cannot be accepted"
        );
        device.update_voltages(&[3.0, 0.0]);
        assert_close(
            device.try_evaluate().unwrap()[0],
            2.0,
            "retry after invalid modulus",
        );
        device.advance_state();
        let checkpoint = device.checkpoint_state().unwrap();
        let decoded = VerilogADeviceCheckpoint::from_words(
            checkpoint.instance_name.clone(),
            checkpoint.model_name.clone(),
            checkpoint.source_digest.clone(),
            checkpoint.shape_identity.clone(),
            &checkpoint.to_words(),
        )
        .unwrap();
        assert_eq!(decoded, checkpoint);
        let mut restored = model.device("A1", &[1, 0, 2]);
        let mut missing = decoded.clone();
        missing.accepted.idtmod_origins.clear();
        assert!(restored.validate_checkpoint_state(&missing).is_err());
        restored.validate_checkpoint_state(&decoded).unwrap();
        restored.apply_validated_checkpoint_state(&decoded);
        for candidate in [&mut device, &mut restored] {
            candidate.set_analysis_type(2);
            candidate.set_time(0.5);
            candidate.set_timestep(0.25);
            candidate.update_voltages(&[2.0, 0.0]);
            assert_close(
                candidate.try_evaluate().unwrap()[0],
                1.0,
                "checkpoint continuation",
            );
            candidate.advance_state();
            candidate.try_begin_analysis(2).unwrap();
            candidate.update_voltages(&[4.0, 0.0]);
            assert_close(candidate.try_evaluate().unwrap()[0], 1.0, "fresh analysis");
        }
    }
}

#[test]
fn idtmod_direct_transient_retains_small_increments_after_a_large_initial_value() {
    let model = DeviceFixture::compile(
        r#"
module direct_circular(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idtmod(1.0, 1.0e300, V(p, n), 0.0);
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.set_analysis_type(2);
    for (time, modulus, expected) in [(0.25, 1.0, 0.25), (0.5, 3.0, (1.0e300_f64 % 3.0) + 0.5)] {
        device.set_time(time);
        device.set_timestep(0.25);
        device.update_voltages(&[modulus]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected);
        device.advance_state();
    }
}

#[test]
fn operator_tolerances_follow_their_canonical_sites_and_instance_parameters() {
    use rspice_veriloga::canonical_ir::CanonicalStateOperator::{Ddt, Idt, IdtMod};
    let source = r#"
        module controls(p,n);
        inout p,n; electrical p,n;
        parameter real budget = 0.0125;
        real rate, phase;
        analog begin
            rate = idt(V(p,n), 0, 0, 2*budget);
            phase = idtmod(V(p,n), 0, 3, 0, Current);
            I(p,n) <+ ddt(V(p,n), V) + ddt(V(p,n), budget)
                     + ddt(V(p,n)) + rate + phase + idt(2, 4, 1, 0.5);
        end
        endmodule"#;
    let mut report = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    report.validate_integrity().unwrap();
    assert_eq!(report.abi.integration_tolerances.len(), 4);
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "A",
        report.model.clone(),
        &report.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    let check = |device: &VerilogADevice, budget| {
        let actual: Vec<_> = device.integration_tolerances().collect();
        assert_eq!(
            actual,
            [
                (0, Idt, 2.0 * budget),
                (1, IdtMod, 1e-12),
                (2, Ddt, 1e-6),
                (3, Ddt, budget)
            ]
        );
    };
    check(&device, 0.0125);
    device.try_set_parameter("budget", 0.0025).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    check(&device, 0.0025);
    device.try_set_parameter("budget", 0.0).unwrap();
    let error = device
        .try_resolve_parameter_defaults()
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("idt tolerance") && error.contains("positive"),
        "{error}"
    );
    check(&device, 0.0025);
    // A compiler or cache dropping a tolerance must fail integrity validation.
    report.model.integration_tolerances.pop();
    assert!(report.validate_integrity().is_err());
}

#[test]
fn operator_tolerances_control_the_measured_trial_and_survive_restore() {
    use rspice_veriloga::device::SolvedStep;
    let model = DeviceFixture::compile_per_statement(
        "module accuracy(p,n); inout p,n; electrical p,n;
         analog begin
           I(p,n)<+ddt($abstime*$abstime*$abstime,0.25);
           I(p,n)<+idt($abstime*$abstime,0,0,1.0/24);
           I(p,n)<+idtmod($abstime*$abstime,0.75,1,0,1.0/24);
           I(p,n)<+idt(7,0);
         end endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.update_voltages(&[0.]);
    device.set_timestep(0.);
    device.try_evaluate().unwrap();
    device.advance_state();
    let sample = |device: &mut VerilogADevice, time: f64, width: f64| {
        device.set_time(time);
        device.set_timestep(width);
        device.set_integration_coefficients(IntegrationCoefficients {
            derivative_scale: 2. / width,
            previous_value_scale: 2. / width,
            ..unit_trapezoid()
        });
        device.try_evaluate().unwrap()
    };
    for time in [1., 2.] {
        sample(&mut device, time, 1.);
        device.advance_state();
    }
    let mut resumed = resume_one_port(&model, &device);
    let expected = sample(&mut resumed, 3., 1.);
    // Withdraw a different-width probe that wrapped many extra periods.
    sample(&mut device, 7.5, 5.5);
    let actual = sample(&mut device, 3., 1.);
    assert_eq!(actual, expected);
    assert_eq!(actual[3], 21.0, "unrelated integrator");
    assert_eq!(actual[2], 0.25, "wrapped phase at t=3");
    let mut solved = SolvedStep::default();
    device.keep_solved_step(&mut solved);
    for trial in [&device, &resumed] {
        let estimates: Vec<_> = trial.integration_estimates(1.).collect();
        assert_eq!(estimates.len(), 3);
        for ((slot, estimate), error) in estimates.iter().zip([1., 1. / 6., 1. / 6.]) {
            assert_close(estimate.error, error, &format!("site {slot} local error"));
            assert_close(estimate.limit, 0.45, "site retry width");
        }
        assert_close(
            trial
                .default_state_truncation_limit(None, 1., 1., 1., 1e10)
                .unwrap(),
            0.45,
            "tolerance-limited trial",
        );
    }
    sample(&mut device, 2.5, 0.5);
    assert_close(
        device
            .default_state_truncation_limit(Some(&solved), 1., 1., 1., 1e10)
            .unwrap(),
        0.45,
        "mixed host withdrew the trial",
    );
    resumed.advance_state();
    let mut malformed = resumed.checkpoint_state().unwrap();
    malformed.integration_history[1].previous_dt = -1.;
    assert!(resumed.validate_checkpoint_state(&malformed).is_err());
    malformed.integration_history.clear();
    assert!(resumed.validate_checkpoint_state(&malformed).is_err());
}

#[test]
fn operator_tolerances_do_not_treat_resets_or_phase_wraps_as_integrand_error() {
    let model = DeviceFixture::compile(
        "module accuracy(p,n); inout p,n; electrical p,n;
         analog I(p,n)<+idt(3,1,V(p,n)>0.5,1e-12) + idtmod(101,0.25,2,0,1e-12);
         endmodule",
    );
    let mut device = model.device("A", &[1, 0]);
    device.set_analysis_type(2);
    device.set_timestep(0.);
    device.update_voltages(&[0.]);
    device.try_evaluate().unwrap();
    device.advance_state();
    for time in 1..=7 {
        device.set_time(time as f64);
        device.set_timestep(1.);
        device.set_integration_coefficients(unit_trapezoid());
        device.update_voltages(&[if matches!(time, 3 | 4) { 1. } else { 0. }]);
        let value = device.try_evaluate().unwrap()[0];
        if time == 3 {
            assert_eq!(value, 2.25);
        }
        assert_eq!(device.integration_estimates(1.).next(), None, "time {time}");
        device.advance_state();
    }
}
