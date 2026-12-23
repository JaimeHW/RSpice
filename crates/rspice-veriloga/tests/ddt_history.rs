//! Where a module finds that the trapezoid has the rate of a `ddt` alternate,
//! and what the two steps that follow make of it.

mod support;

use rspice_veriloga::device::{
    VerilogADevice, VerilogADeviceCheckpoint, VerilogAEvaluationSnapshot,
};
use rspice_veriloga::vm::IntegrationCoefficients;
use support::DeviceFixture;

fn model(body: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        "module charge(a); inout a; electrical a; real x; analog begin {body} end endmodule"
    ))
}

fn point(device: &mut VerilogADevice, t: f64, dt: f64, voltage: f64, trap: bool) -> f64 {
    device.set_time(t);
    device.set_timestep(dt);
    if trap {
        device.set_integration_coefficients(IntegrationCoefficients {
            active: true,
            derivative_scale: 2.0 / dt,
            previous_value_scale: 2.0 / dt,
            older_value_scale: 0.0,
            previous_derivative_scale: 1.0,
        });
    }
    device.update_voltages(&[voltage]);
    device.try_evaluate().unwrap()[0]
}

fn rings(device: &VerilogADevice) -> bool {
    device.ringing_ddt_slots().next().is_some()
}

/// The rule the transient takes for a step the trapezoid was to take.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Rule {
    Trapezoid,
    /// Gear's rule of second order, where the device rings.
    Gear,
    /// The mean of the two, on the step after Gear's.
    Mean,
}

impl Rule {
    fn after(self, device: &VerilogADevice) -> Self {
        match self {
            _ if rings(device) => Self::Gear,
            Self::Gear => Self::Mean,
            Self::Trapezoid | Self::Mean => Self::Trapezoid,
        }
    }
}

/// [`point`] by `rule`. `before` is the length of the step before this one.
fn point_by(
    rule: Rule,
    device: &mut VerilogADevice,
    t: f64,
    [dt, before]: [f64; 2],
    voltage: f64,
) -> f64 {
    let trapezoid = match rule {
        Rule::Trapezoid => return point(device, t, dt, voltage, true),
        Rule::Gear => 0.0,
        Rule::Mean => 0.5,
    };
    device.set_time(t);
    device.set_timestep(dt);
    let ratio = dt / before;
    let mean = |gear: f64, plain: f64| (gear + trapezoid * (plain - gear)) / dt;
    device.set_integration_coefficients(IntegrationCoefficients {
        active: true,
        derivative_scale: mean((1.0 + 2.0 * ratio) / (1.0 + ratio), 2.0),
        previous_value_scale: mean(1.0 + ratio, 2.0),
        older_value_scale: mean(-ratio * ratio / (1.0 + ratio), 0.0),
        previous_derivative_scale: trapezoid,
    });
    device.update_voltages(&[voltage]);
    device.try_evaluate().unwrap()[0]
}

fn device(fixture: &DeviceFixture) -> VerilogADevice {
    let mut device = fixture.device("C", &[1]);
    device.set_analysis_type(2);
    point(&mut device, 0.0, 0.0, 0.0, false);
    device.try_advance_state().unwrap();
    device
}

fn final_error(body: &str, step_ps: f64, expected: fn(f64) -> f64) -> f64 {
    let mut device = device(&model(body));
    let max_dt = step_ps * 1e-12;
    let mut peak: f64 = 0.0;
    let mut t = 0.0;
    let mut dt = 0.01 * max_dt;
    let mut before = dt;
    let mut rule = Rule::Trapezoid;
    for i in 0.. {
        t += dt;
        let ns = t * 1e9;
        let derivative = if i >= 2 {
            point_by(rule, &mut device, t, [dt, before], ns)
        } else {
            point(&mut device, t, dt, ns, false)
        };
        before = dt;
        device.try_advance_state().unwrap();
        rule = rule.after(&device);
        if ns >= 9.0 {
            peak = peak.max((derivative - expected(ns)).abs());
        }
        if ns >= 10.0 {
            return peak;
        }
        // Two startup steps followed by geometric growth to the ceiling.
        dt = if i == 0 {
            0.0003 * max_dt
        } else {
            (dt * 2.0).min(max_dt)
        };
    }
    unreachable!()
}

#[test]
fn nested_ddt_is_pointwise_accurate_after_variable_step_startup() {
    for body in [
        "I(a)<+1e-18*ddt(ddt(V(a)*V(a)));",
        "x=ddt(V(a)*V(a)); I(a)<+1e-18*ddt(x);",
        "I(a)<+1e-18*ddt(ddt(1e18*$abstime*$abstime));",
    ] {
        for step in [20.0, 10.0, 5.0] {
            let error = final_error(body, step, |_| 2.0);
            assert!(error < 1e-3, "{body} at {step} ps: {error}");
        }
    }
}

/// Where a circuit on the trapezoid has a nested `ddt` and the one inside it
/// take Gear's rule, a third `ddt` of the module keeps the trapezoid, and so
/// do all of them from the point on where they are given back to it.
#[test]
fn a_nested_ddt_takes_gears_rule_beside_one_on_the_trapezoid() {
    let mut device = device(&model("I(a) <+ ddt(ddt(V(a)*V(a))) + ddt(3.0*V(a));"));
    let [nested] = device.nested_derivatives() else {
        panic!("one ddt holds another's rate");
    };
    let [inner] = nested.rates[..] else {
        panic!("one rate is in its charge");
    };
    let slots = [nested.slot as usize, inner as usize];
    let h = 0.5;
    let rule = |derivative, previous, older, rate| IntegrationCoefficients {
        active: true,
        derivative_scale: derivative / h,
        previous_value_scale: previous / h,
        older_value_scale: older / h,
        previous_derivative_scale: rate,
    };
    let trapezoid = rule(2.0, 2.0, 0.0, 1.0);
    // From rest, the squares are 0, 4, 16 and 25 and three times the voltage
    // 0, 6, 12 and 15. By Euler's rule their rates are 8 and 12 and the outer
    // one 16; then by Gear's 32 and 64 beside the trapezoid's 12; then all by
    // the trapezoid 4, -176 and 0.
    for (n, voltage, circuit, own, current, slope) in [
        (1.0, 2.0, rule(1.0, 1.0, 0.0, 0.0), None, 28.0, 22.0),
        (
            2.0,
            4.0,
            trapezoid,
            Some(rule(1.5, 2.0, -0.5, 0.0)),
            76.0,
            84.0,
        ),
        (3.0, 5.0, trapezoid, None, -176.0, 172.0),
    ] {
        if own.is_some() {
            assert!(device.put_ddt_on_gear(&slots));
            assert!(!device.put_ddt_on_gear(&slots));
        } else {
            device.release_ddt_from_gear();
        }
        device.set_time(n * h);
        device.set_timestep(h);
        device.set_integration_coefficients(circuit);
        device.set_gear_rule(own);
        let (mut jacobian, mut rhs) = (0.0, 0.0);
        device
            .try_stamp(
                &[voltage],
                |_, _, value| jacobian += value,
                |_, value| rhs += value,
            )
            .unwrap();
        // Whole numbers and halves: every operation is exact.
        assert_eq!((jacobian, jacobian * voltage - rhs), (slope, current));
        // The square moves by twice the voltage a volt, and is its half.
        let square = (0..device.dynamic_charge_count())
            .find(|&charge| device.charge_ddt_slots(charge) == slots[1..])
            .expect("the inner ddt has a charge");
        assert_eq!(
            device.charge_rounding(square),
            1.5 * f64::EPSILON * voltage * voltage
        );
        device.try_advance_state().unwrap();
    }
}

#[test]
fn nested_sine_converges_as_the_step_shrinks() {
    let errors = [20.0, 10.0, 5.0].map(|step| {
        final_error("I(a)<+1e-18*ddt(ddt(sin(1e9*$abstime)));", step, |ns| {
            -ns.sin()
        })
    });
    assert!(
        errors[0] < 0.1 && errors[2] < errors[1] && errors[1] < errors[0],
        "{errors:?}"
    );
}

#[test]
fn charge_corner_settles_and_integrated_current_converges() {
    for expression in [
        r#"$table_model(V(a),"0 0\n0.5 0.5\n1.0 1.5","1")"#,
        "V(a)+max(V(a)-0.5,0.0)",
    ] {
        let fixture = model(&format!("I(a)<+ddt(1e-6*({expression}));"));
        for count in [1000, 2000, 4000] {
            let mut device = device(&fixture);
            let dt = 1.0 / count as f64;
            let mut last = 1e-6;
            let mut integral = 0.0;
            let mut gear_steps = 0;
            let mut rule = Rule::Trapezoid;
            for i in 1..=count {
                // A step straddles the corner with 28% on the high-slope side.
                let t = (i as f64 - 0.72) * dt;
                let h = if i == 1 { t } else { dt };
                gear_steps += usize::from(rule == Rule::Gear);
                let current = if i > 2 {
                    point_by(rule, &mut device, t, [h, dt], t)
                } else {
                    point(&mut device, t, h, t, false)
                };
                device.try_advance_state().unwrap();
                rule = rule.after(&device);
                if !(0.49..=0.51).contains(&t) {
                    let expected = if t < 0.5 { 1e-6 } else { 2e-6 };
                    assert!(
                        (current - expected).abs() < 1e-13,
                        "{expression} {t} {current}"
                    );
                }
                integral += h * (last + current) * 0.5;
                last = current;
            }
            // One pair of steps ends what the corner started.
            assert_eq!(gear_steps, 1, "{expression} at {count} steps");
            let expected = (2.0 * (1.0 - 0.72 * dt) - 0.5) * 1e-6;
            assert!(
                (integral - expected).abs() < 0.25e-6 * dt,
                "{integral} {expected}"
            );
        }
    }
}

#[test]
fn smooth_charge_during_step_growth_keeps_the_trapezoidal_companion() {
    let fixture = model("I(a)<+ddt(V(a));");
    let mut device = device(&fixture);
    // A smooth cubic has changing curvature. With a doubling timestep,
    // three successive differences from the local quadratic alternate,
    // then the trend resumes. No corner or discontinuity occurred.
    let (mut t, mut previous, mut expected) = (0.0, 0.0, 0.0);
    let mut dt: f64 = 0.1 / 128.0;
    for n in 1..=16 {
        t += dt;
        let charge = t + t * t * (0.5 + t / 6.0);
        let slope = (charge - previous) / dt;
        expected = if n <= 2 {
            slope
        } else {
            2.0 * slope - expected
        };
        let actual = point(&mut device, t, dt, charge, n > 2);
        assert!(
            (actual - expected).abs() < 1e-12,
            "step {n}: {actual} vs {expected}"
        );
        device.try_advance_state().unwrap();
        assert!(!rings(&device), "step {n}");
        previous = charge;
        dt = (dt * 2.0).min(0.1);
    }
}

#[test]
fn charge_roundoff_does_not_delay_the_finding_but_resolved_curvature_does() {
    let fixture = model("I(a)<+ddt(V(a));");
    // Halve a unit ramp's slope, then perturb the last of four linear samples.
    // For h=1/8 the two quadratic fits disagree by 4*delta in current.
    // The detector's charge roundoff bound is 32*epsilon/h near unit charge.
    let h = 0.125;
    for (delta, found) in [(32.0 * f64::EPSILON, true), (128.0 * f64::EPSILON, false)] {
        let mut capacitor = device(&fixture);
        for n in 1..=13 {
            let t = n as f64 * h;
            let q = (t + t.min(1.0)) * 0.5 + if n == 13 { delta } else { 0.0 };
            point(&mut capacitor, t, h, q, n > 2);
            capacitor.try_advance_state().unwrap();
            assert_eq!(rings(&capacitor), found && n == 13, "delta={delta}, {n}");
        }
    }
}

#[test]
fn fast_input_oscillation_on_a_ramp_keeps_the_selected_trapezoidal_rule() {
    let fixture = model("I(a)<+ddt(V(a));");
    let dt = 0.005;
    for period in [2.0, 2.5, 3.0, 4.0] {
        let mut device = device(&fixture);
        let (mut previous, mut expected) = (0.0, 0.0);
        for n in 1..=120 {
            let t = n as f64 * dt;
            let v = t + 0.0001 * (std::f64::consts::TAU * n as f64 / period + 0.7).sin();
            let slope = (v - previous) / dt;
            expected = if n <= 2 {
                slope
            } else {
                2.0 * slope - expected
            };
            let actual = point(&mut device, t, dt, v, n > 2);
            assert!(
                (actual - expected).abs() < 1e-10,
                "{period} {t} {actual} vs {expected}"
            );
            device.try_advance_state().unwrap();
            assert!(!rings(&device), "{period} {t}");
            previous = v;
        }
    }
}

#[test]
fn a_lossless_lc_oscillator_keeps_its_energy() {
    let capacitor = model("I(a)<+ddt(V(a));");
    // C = L = 1. Start from unit voltage and zero current. The trapezoidal
    // LC recurrence rotates the state by 2 atan(h/2) without damping.
    for period in [4.0, 7.0, 19.0] {
        let dt = 2.0 * (std::f64::consts::PI / period).tan();
        let mut instance = capacitor.device("tank", &[1]);
        instance.set_analysis_type(2);
        point(&mut instance, 0.0, 0.0, 1.0, false);
        instance.try_advance_state().unwrap();
        let (mut v, mut i) = (1.0, 0.0);
        for n in 1..=1000 {
            let half = 0.5 * dt;
            let next = ((1.0 - half * half) * v - dt * i) / (1.0 + half * half);
            i += half * (next + v);
            let current = point(&mut instance, dt * n as f64, dt, next, true);
            assert!((current + i).abs() < 1e-10, "{period} steps/cycle at {n}");
            assert!((next * next + current * current - 1.0).abs() < 1e-10);
            instance.try_advance_state().unwrap();
            assert!(!rings(&instance), "{period} steps/cycle at {n}");
            v = next;
        }
    }
}

#[test]
fn rejected_nested_trial_and_checkpoint_resume_keep_the_same_companions() {
    let fixture = model("I(a)<+1e-18*ddt(ddt(V(a)*V(a)));");
    let mut reference = device(&fixture);
    let mut resumed = device(&fixture);
    let dt = 1e-11;
    // Capture with a partial run of alternating defects. Discarding a
    // speculative point cannot count it.
    for i in 1..=6 {
        point(&mut reference, dt * i as f64, dt, 0.01 * i as f64, i > 2);
        reference.try_advance_state().unwrap();
    }
    let saved = reference.checkpoint_state().unwrap();
    let decode = |words: &[u64]| {
        VerilogADeviceCheckpoint::from_words(
            saved.instance_name.clone(),
            saved.model_name.clone(),
            saved.source_digest.clone(),
            saved.shape_identity.clone(),
            words,
        )
    };
    let mut words = saved.to_words();
    let loaded = decode(&words).unwrap();
    assert_eq!(saved, loaded);
    resumed.validate_checkpoint_state(&loaded).unwrap();
    // Version 16 has the same derivative history layout. Without absdelay
    // sites it can resume with every accepted companion bit intact.
    assert!(saved.accepted.delay_buffers.is_empty());
    words[0] = 16;
    let migrated = decode(&words).unwrap();
    assert_eq!(migrated.to_words(), saved.to_words());
    resumed.validate_checkpoint_state(&migrated).unwrap();
    resumed.apply_validated_checkpoint_state(&migrated);
    words[0] = 15;
    assert!(
        decode(&words)
            .unwrap_err()
            .contains("unsupported runtime Verilog-A state version 15")
    );
    let mut wrong_size = loaded.clone();
    wrong_size.ddt_history = Default::default();
    assert!(resumed.validate_checkpoint_state(&wrong_size).is_err());
    let mut snapshot = VerilogAEvaluationSnapshot::default();
    reference.capture_evaluation_state(&mut snapshot);
    point(&mut reference, 8.0 * dt, 2.0 * dt, -17.0, true);
    reference.set_time(saved.accepted.time);
    reference.restore_evaluation_state(&snapshot).unwrap();
    assert_eq!(reference.checkpoint_state().unwrap(), saved);
    let mut gear_steps = 0;
    let mut settled = 0;
    let mut rule = Rule::Trapezoid;
    for i in 7..=26 {
        let voltage = 0.01 * i as f64;
        let t = i as f64 * dt;
        gear_steps += usize::from(rule == Rule::Gear);
        let actual = point_by(rule, &mut reference, t, [dt; 2], voltage);
        assert_eq!(actual, point_by(rule, &mut resumed, t, [dt; 2], voltage));
        // The first pair ends the alternation of the inner rate. The outer
        // charge is that rate, so its own rate then starts from values that
        // still alternate, and a second pair ends what that leaves.
        if gear_steps == 2 && rule == Rule::Trapezoid {
            settled += 1;
            assert!((actual - 2.0).abs() < 1e-8, "step {i}: {actual}");
        }
        // Both Jacobians must use the tangent of the step's own rule.
        let rate = match rule {
            Rule::Trapezoid => 2.0,
            Rule::Gear => 1.5,
            Rule::Mean => 1.75,
        } / dt;
        let expected = 2.0 * voltage * 1e-18 * rate.powi(2);
        let jac = reference.try_compute_jacobian().unwrap();
        assert!(!jac.is_empty());
        for entry in jac {
            assert!((entry.value.abs() / expected - 1.0).abs() < 1e-12);
        }
        point_by(rule, &mut reference, t, [dt; 2], voltage);
        reference.try_advance_state().unwrap();
        resumed.try_advance_state().unwrap();
        assert_eq!(rings(&reference), rings(&resumed));
        rule = rule.after(&reference);
        assert_eq!(
            reference.checkpoint_state().unwrap(),
            resumed.checkpoint_state().unwrap()
        );
    }
    assert_eq!(gear_steps, 2);
    assert!(settled > 0);
    reference.try_begin_analysis(0).unwrap();
    let mut fresh = fixture.device("C", &[1]);
    fresh.try_begin_analysis(0).unwrap();
    assert_eq!(
        reference.checkpoint_state().unwrap().ddt_history,
        fresh.checkpoint_state().unwrap().ddt_history
    );
}

#[test]
fn tiny_intervals_and_a_flat_charge_after_a_corner() {
    let fixture = model("I(a)<+ddt(V(a));");
    let mut capacitor = device(&fixture);
    assert!(capacitor.try_set_timestep(1.25e-308).is_err());
    for i in 1..=24 {
        let dt = 1e-20;
        let t = dt * i as f64;
        let current = point(&mut capacitor, t, dt, t, i >= 3);
        assert!((current - 1.0).abs() < 1e-11, "step {i}: {current}");
        capacitor.try_advance_state().unwrap();
    }
    capacitor.try_begin_analysis(2).unwrap();
    let mut rule = Rule::Trapezoid;
    for i in 0..=40 {
        let t = i as f64 * 0.125;
        assert_eq!(rule == Rule::Gear, i == 14, "step {i}");
        assert_eq!(rule == Rule::Mean, i == 15, "step {i}");
        let current = if i >= 3 {
            point_by(rule, &mut capacitor, t, [0.125; 2], t.min(1.0))
        } else {
            point(&mut capacitor, t, 0.125, t.min(1.0), false)
        };
        capacitor.try_advance_state().unwrap();
        rule = rule.after(&capacitor);
        // After the corner at sample 8 the flat charge still carries a
        // unit alternating current. With no curvature to explain the
        // defect, three sign changes suffice, and one step by Gear's rule
        // ends them.
        if (9..=13).contains(&i) {
            assert_eq!(current, if i % 2 == 0 { 1.0 } else { -1.0 });
        } else if i >= 14 {
            assert_eq!(current, 0.0);
        }
    }
}
