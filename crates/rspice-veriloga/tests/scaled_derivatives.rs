//! Independent value and Jacobian checks for models whose intermediates
//! are outside the directly representable range of a reduced power.
mod support;
use rspice_veriloga::codegen::StampIndex;
use rspice_veriloga::vm::{Vm, VmContext};
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use support::DeviceFixture;

fn close(actual: f64, expected: f64, scale: f64) -> bool {
    actual.is_finite() && expected.is_finite() && (actual - expected).abs() <= 1e-12 * scale
}

#[test]
fn comparison_preserves_tiny_slopes_and_signs() {
    for expected in [1e-150, 3.398_683_404_233_271e-16, -1e-150] {
        for bad in [0.0, -expected, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!close(bad, expected, expected.abs()));
        }
        assert!(close(expected, expected, expected.abs()));
    }
}

fn check(expression: &str, points: &[(f64, f64, f64)]) {
    let source = format!(
        "module numeric(p); inout p; electrical p; parameter real b=-2.0, tiny=0.001; analog I(p)<+{expression}; endmodule"
    );
    // Execute separately compiled expression IR even in native builds. A
    // canonical runtime device can bypass these bytecode programs entirely.
    let legacy = VerilogACompiler::new(CompilerOptions::default())
        .compile(&source)
        .unwrap();
    let mut ctx = VmContext::new(legacy.num_terminals);
    ctx.lookup_tables = legacy.lookup_tables.clone().into();
    for (i, param) in legacy.parameters.iter().enumerate() {
        ctx.set_param(i, param.default);
    }
    let stamp = &legacy.stamp_programs[0];
    let model = DeviceFixture::compile(&source);
    let mut device = model.device("X", &[1]);
    assert_eq!(device.is_using_native(), cfg!(feature = "native"));
    device.begin_analysis(0);
    for &(x, expected, slope) in points {
        device.update_voltages(&[x]);
        let current = device.try_evaluate().unwrap()[0];
        let (mut g, mut rhs) = (0.0, 0.0);
        device
            .try_stamp(
                &[x],
                |r, c, value| {
                    assert_eq!((r, c), (0, 0));
                    g += value;
                },
                |r, value| {
                    assert_eq!(r, 0);
                    rhs += value;
                },
            )
            .unwrap_or_else(|err| panic!("{expression} at {x}: {err}"));
        ctx.voltages[0] = x;
        let mut vm = Vm::new(&mut ctx);
        let legacy_current = vm.execute(&stamp.value_program).unwrap();
        let legacy_slope = stamp
            .jacobian_programs
            .iter()
            .filter(|e| {
                matches!(
                    (&e.row, &e.col),
                    (StampIndex::Terminal(0), StampIndex::Terminal(0))
                )
            })
            .map(|entry| entry.sign * vm.execute(&entry.program).unwrap())
            .sum::<f64>();
        for (field, actual, target) in [
            ("legacy current", legacy_current, expected),
            ("legacy slope", legacy_slope, slope),
            ("current", current, expected),
            ("slope", g, slope),
            ("RHS", rhs, x * slope - expected),
        ] {
            let scale = if field == "RHS" {
                expected.abs().max((x * slope).abs())
            } else {
                target.abs()
            };
            assert!(
                close(actual, target, scale),
                "{field} of {expression} at {x}: {actual:e}, expected {target:e}"
            );
        }
    }
}

#[test]
fn repeated_squares_share_their_derivative_in_assignments_and_direct_stamps() {
    use rspice_veriloga::codegen::AssignmentStep;

    let power = "**2.0".repeat(8);
    let expression = format!("V(p){power}");
    check(
        &expression,
        &[-1.0_f64, -0.999, 0.0, 0.999, 1.0].map(|x| (x, x.powi(256), 256.0 * x.powi(255))),
    );
    for body in [
        format!("I(p)<+{expression};"),
        format!("x=V(p); y=x{power}; I(p)<+y;"),
    ] {
        let source = format!(
            "module squares(p); inout p; electrical p; real x,y; analog begin {body} end endmodule"
        );
        let model = VerilogACompiler::default().compile(&source).unwrap();
        let assignments: usize = model
            .assignment_steps
            .iter()
            .map(|step| match step {
                AssignmentStep::Assign(step) => step.program.instructions.len(),
                _ => 0,
            })
            .sum();
        let jacobians: usize = model.stamp_programs[0]
            .jacobian_programs
            .iter()
            .map(|entry| entry.program.instructions.len())
            .sum();
        assert!(
            assignments + jacobians < 2_000,
            "{body}: {assignments} + {jacobians}"
        );
    }
}

#[test]
fn powers_of_a_derivative_do_not_expand_dead_scale_guards() {
    use support::collect_stamps;

    let powers = "**2.0".repeat(6);
    let fixture = DeviceFixture::compile(&format!(
        "module slope(p); inout p; electrical p; analog I(p)<+ddt(V(p)){powers}; endmodule"
    ));
    for entry in &fixture.model.stamp_programs[0].jacobian_programs {
        assert!(entry.program.instructions.len() < 500);
    }
    let mut device = fixture.device("X", &[1]);
    device.update_voltages(&[0.0]);
    assert_eq!(device.try_evaluate().unwrap()[0], 0.0);
    device.try_advance_state().unwrap();
    device.try_set_analysis_type(2).unwrap();
    device.set_time(0.125);
    device.set_timestep(0.125);
    for x in [-0.125_f64, 0.12, 0.125] {
        device.update_voltages(&[x]);
        let value = device.try_evaluate().unwrap()[0];
        let (matrix, _) = collect_stamps(&mut device, &[x]);
        let expected = (x * 8.0).powi(64);
        let slope = 512.0 * (x * 8.0).powi(63);
        assert!(close(value, expected, expected));
        assert!(close(matrix[&(0, 0)], slope, slope.abs()));
    }
}

#[test]
fn nested_gains_preserve_distinct_charge_histories_and_ac_cuts() {
    use support::collect_stamps;

    let mut term = "ddt(V(p))+2*ddt(V(p)*V(p))".to_owned();
    for _ in 0..5 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p; analog I(p)<+{term}; endmodule"
    ));
    let count: usize = fixture
        .model
        .stamp_programs
        .iter()
        .flat_map(|stamp| {
            stamp
                .jacobian_programs
                .iter()
                .chain(&stamp.reactive_jacobians)
        })
        .map(|j| j.program.instructions.len())
        .sum();
    assert!(count < 2_000, "{count} Jacobian instructions");

    let mut device = fixture.device("X", &[1]);
    let charge = |x: f64| x + 2.0 * x * x;
    let mut accepted = 0.125;
    device.update_voltages(&[accepted]);
    assert_eq!(device.try_evaluate().unwrap()[0], 0.0);
    device.try_advance_state().unwrap();
    device.try_set_analysis_type(2).unwrap();
    for (step, bias) in [(1, 0.375), (2, 0.3125), (3, 0.25)] {
        device.set_time(f64::from(step) / 8.0);
        device.set_timestep(0.125);
        for x in [0.1875, bias] {
            device.update_voltages(&[x]);
            let actual = device.try_evaluate().unwrap()[0];
            let (matrix, _) = collect_stamps(&mut device, &[x]);
            let mut expected = (charge(x) - charge(accepted)) * 8.0;
            let mut slope = (1.0 + 4.0 * x) * 8.0;
            for _ in 0..5 {
                expected = expected.tanh();
                slope *= 1.0 - expected * expected;
            }
            assert!(close(actual, expected, 1.0), "{x} {actual} {expected}");
            assert!(close(matrix[&(0, 0)], slope, 1.0), "{x} {matrix:?} {slope}");
        }
        device.try_advance_state().unwrap();
        accepted = bias;
    }

    for analysis in [1, 3] {
        let mut device = fixture.device("X", &[1]);
        device.try_set_analysis_type(analysis).unwrap();
        let mut y = (0.0, 0.0);
        device
            .try_stamp_small_signal_complex(
                &[0.125],
                1.0 / std::f64::consts::TAU,
                |_, _, re, im| {
                    y.0 += re;
                    y.1 += im;
                },
            )
            .unwrap();
        assert!(
            close(y.0, 0.0, 1.0) && close(y.1, 1.5, 1.5),
            "{analysis} {y:?}"
        );
    }
}

#[test]
fn nested_powers_preserve_the_table_interpolation_slope() {
    let expression = format!("$table_model(V(p),0.0,0.0,1.0,2.0){}", "**3.0".repeat(6));
    check(
        &expression,
        &[0.499_f64, 0.5, 0.501].map(|x| {
            let y = 2.0 * x;
            (x, y.powi(729), 1458.0 * y.powi(728))
        }),
    );
}

#[test]
fn nested_limited_slope_separates_noise_sources_from_the_dc_program() {
    let mut term = r#"ddt($limit(V(p),0.25))+white_noise(4,"n")-2*white_noise(9,"n")"#.to_owned();
    for _ in 0..5 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p; analog I(p)<+{term}; endmodule"
    ));
    let stamp = &fixture.model.stamp_programs[0];
    for j in stamp
        .jacobian_programs
        .iter()
        .chain(&stamp.reactive_jacobians)
    {
        assert!(j.program.instructions.len() < 2_000);
    }
    let mut device = fixture.device("X", &[1]);
    device.try_set_analysis_type(3).unwrap();
    let noise = device
        .try_noise_processes_at_frequency(&[0.5], 100.0)
        .unwrap();
    assert_eq!(noise.len(), 2);
    assert_ne!(noise[0].process_id, noise[1].process_id);
    for (process, (power, gain)) in noise.iter().zip([(4., -1.), (9., 2.)]) {
        assert_eq!(process.psd, power);
        let actual = process.injections[0].gain;
        assert!(close(actual.re, gain, 2.0) && actual.im == 0.0, "{actual}");
    }
}

#[test]
fn shared_limiter_values_keep_each_calls_previous_iterate() {
    use support::collect_stamps;
    let mut term = "$limit(V(p),clip,0.125)+$limit(V(p),clip,0.25)".to_owned();
    for _ in 0..4 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p;
         analog function real clip;
             input proposed,old,step; real proposed,old,step;
             begin clip=min(proposed,old+step); end
         endfunction
         analog I(p)<+{term}; endmodule"
    ));
    for j in &fixture.model.stamp_programs[0].jacobian_programs {
        assert!(j.program.instructions.len() < 2_000);
    }
    let mut device = fixture.device("X", &[1]);
    for step in 0..=8 {
        let proposed = if step == 0 { 0.0 } else { 1.0 };
        let (matrix, _) = collect_stamps(&mut device, &[proposed]);
        let mut limited = f64::from(step) / 8.0 + f64::from(step.min(4)) / 4.0;
        let mut slope = 2.0;
        for _ in 0..4 {
            limited = limited.tanh();
            slope *= 1.0 - limited * limited;
        }
        assert!(
            close(matrix[&(0, 0)], slope, 2.0),
            "{step} {matrix:?} {slope}"
        );
    }
}

#[test]
fn nested_ddx_reuses_the_inner_direction_in_the_newton_derivative() {
    let mut term = "x".to_owned();
    for _ in 0..6 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p; real x; analog begin
         x=V(p); I(p)<+ddx(ddx({term},V(p)),V(p)); end endmodule"
    ));
    let jacobians = &fixture.model.stamp_programs[0].jacobian_programs;
    let size: usize = jacobians.iter().map(|j| j.program.instructions.len()).sum();
    assert!(size < 80_000, "{size}");
    let mut device = fixture.device("X", &[1]);
    for bias in [-0.375_f64, 0.0, 0.125] {
        let (mut y, mut first, mut second, mut third) = (bias, 1.0, 0.0, 0.0);
        for _ in 0..6 {
            y = y.tanh();
            let a = 1.0 - y * y;
            let b = -2.0 * y * a;
            let c = 2.0 * a * (3.0 * y * y - 1.0);
            third = a * third + 3.0 * b * first * second + c * first * first * first;
            second = a * second + b * first * first;
            first *= a;
        }
        device.update_voltages(&[bias]);
        let current = device.try_evaluate().unwrap()[0];
        let (matrix, _) = support::collect_stamps(&mut device, &[bias]);
        assert!(close(current, second, 2.0), "{bias} {current} {second}");
        assert!(
            close(matrix[&(0, 0)], third, 12.0),
            "{bias} {matrix:?} {third}"
        );
    }
}

#[test]
fn resolved_ddx_scales_the_charge_without_differentiating_its_gain() {
    let mut term = "x+$limit(x,0.25)".to_owned();
    for _ in 0..12 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p; real x; analog begin
         x=V(p); I(p)<+ddx({term},V(p))*ddt(V(p)); end endmodule"
    ));
    for bias in [-0.0625_f64, 0.125] {
        let mut y = 2.0 * bias;
        let mut gain = 2.0;
        for _ in 0..12 {
            y = y.tanh();
            gain *= 1.0 - y * y;
        }
        let mut device = fixture.device("X", &[1]);
        device.try_set_analysis_type(1).unwrap();
        let mut stamp = (0.0, 0.0);
        device
            .try_stamp_small_signal_complex(&[bias], 1.0 / std::f64::consts::TAU, |_, _, re, im| {
                stamp.0 += re;
                stamp.1 += im;
            })
            .unwrap();
        assert!(
            close(stamp.0, 0.0, 1.0) && close(stamp.1, gain, 2.0),
            "{stamp:?} {gain}"
        );
    }
}

#[test]
fn assigned_noise_gain_retains_the_source_and_its_operating_point() {
    use support::collect_stamps;
    let mut term = r#"x+white_noise(4*x*x,"n")"#.to_owned();
    for _ in 0..12 {
        term = format!("tanh({term})");
    }
    let fixture = DeviceFixture::compile(&format!(
        "module m(p); inout p; electrical p; real x,y;
         analog begin x=V(p); y={term}; I(p)<+y; end endmodule"
    ));
    for bias in [-0.125_f64, 0.5] {
        let mut device = fixture.device("X", &[1]);
        let mut y = bias;
        let mut slope = 1.0;
        for _ in 0..12 {
            y = y.tanh();
            slope *= 1.0 - y * y;
        }
        let (matrix, _) = collect_stamps(&mut device, &[bias]);
        assert!(close(matrix[&(0, 0)], slope, 1.0));
        device.try_set_analysis_type(3).unwrap();
        let noise = device
            .try_noise_processes_at_frequency(&[bias], 100.0)
            .unwrap();
        assert_eq!(noise.len(), 1);
        assert_eq!(noise[0].psd, 4.0 * bias * bias);
        let gain = noise[0].injections[0].gain;
        assert!(close(gain.re, -slope, 1.0) && gain.im == 0.0, "{gain}");
    }
}

#[test]
fn shared_slopes_next_to_charge_keep_rejected_trials_out_of_history() {
    use rspice_veriloga::codegen::AssignmentStep;
    use support::collect_stamps;

    let power = "**2.0".repeat(7);
    for body in [
        format!("I(p)<+V(p){power}+ddt(V(p){power});"),
        format!("k=(V(p)<0); I(p)<+(V(p)*(1-2*(k&1))){power}+ddt(V(p){power});"),
        format!("a[0]=V(p); a[1]=-V(p); k=(V(p)<0); y=a[k]{power}+ddt(V(p){power}); I(p)<+y;"),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module charged(p); inout p; electrical p; real a[0:1],y; integer k; analog begin {body} end endmodule"
        ));
        let programs = fixture
            .model
            .assignment_steps
            .iter()
            .filter_map(|s| match s {
                AssignmentStep::Assign(a) => Some(&a.program),
                _ => None,
            });
        let jacobians = fixture.model.stamp_programs.iter().flat_map(|s| {
            s.jacobian_programs
                .iter()
                .chain(&s.reactive_jacobians)
                .map(|j| &j.program)
        });
        let count: usize = programs
            .chain(jacobians)
            .map(|p| p.instructions.len())
            .sum();
        assert!(count < 4_000, "{body}: {count} instructions");

        let mut device = fixture.device("X", &[1]);
        assert_eq!(device.is_using_native(), cfg!(feature = "native"));
        let mut accepted = 1.0;
        device.update_voltages(&[1.0]);
        assert_eq!(device.try_evaluate().unwrap()[0], accepted);
        device.try_advance_state().unwrap();
        device.try_set_analysis_type(2).unwrap();
        for (step, bias) in [(1, -0.998_f64), (2, 0.996), (3, 1.0)] {
            device.set_time(f64::from(step) / 4.0);
            device.set_timestep(0.25);
            for x in [0.98, bias] {
                device.update_voltages(&[x]);
                let current = device.try_evaluate().unwrap()[0];
                let (matrix, rhs) = collect_stamps(&mut device, &[x]);
                let expected = 5.0 * x.powi(128) - 4.0 * accepted;
                let slope = 5.0 * 128.0 * x.powi(127);
                assert!(
                    close(current, expected, 5.0),
                    "{body} at {x}: {current} vs {expected}"
                );
                assert!(
                    close(matrix[&(0, 0)], slope, slope.abs()),
                    "{body} at {x}: {matrix:?} vs {slope}"
                );
                assert!(
                    close(rhs[&0], slope * x - expected, slope.abs()),
                    "{body} at {x}: {rhs:?}"
                );
            }
            device.try_advance_state().unwrap();
            accepted = bias.powi(128);
        }
    }
}

#[test]
fn repeated_squares_of_limexp_reuse_their_input_slope() {
    let expression = format!("limexp(V(p)){}", "**2.0".repeat(7));
    check(
        &expression,
        &[-1.0_f64, -0.02, 0.0, 0.01, 1.0].map(|x| {
            let y = (128.0 * x).exp();
            (x, y, 128.0 * y)
        }),
    );
}

#[test]
fn nested_tanh_keeps_shared_guard_values_on_both_sides_of_the_threshold() {
    let expression = format!("{}V(p){}", "tanh(".repeat(8), ")".repeat(8));
    let points = [-8.0_f64, -1.0, -0.25, 0.0, 0.125, 1.0, 8.0].map(|x| {
        let (mut v, mut slope) = (x, 1.0);
        for _ in 0..8 {
            slope /= v.cosh().powi(2);
            v = v.tanh();
        }
        (x, v, slope)
    });
    check(&expression, &points);
}

#[test]
fn negative_powers_preserve_scaled_first_and_second_derivatives() {
    for exponent in ["-2.0", "b"] {
        let f = format!("1e240*pow(1e120*V(p),{exponent})");
        check(&f, &[(1., 1., -2.), (-1., 1., 2.)]);
        check(&format!("ddx({f},V(p))"), &[(1., -2., 6.), (-1., 2., 6.)]);
    }
    check(
        "1e160*pow(1e160*V(p),-1.0)",
        &[(1., 1., -1.), (-1., -1., -1.)],
    );
    check("pow(V(p),-2.0)", &[(1., 1., -2.)]);
    check("1e-100*pow(1e-200*V(p),-0.5)", &[(1., 1., -0.5)]);
}

#[test]
fn arctangent_scales_the_tangent_before_squaring() {
    let value = std::f64::consts::FRAC_PI_2 * 1e160;
    check(
        "1e160*atan(1e160*V(p))",
        &[(1., value, 1.), (-1., -value, 1.)],
    );
    check(
        "ddx(1e160*atan(1e160*V(p)),V(p))",
        &[(1., 1., -2.), (-1., 1., 2.)],
    );
    check(
        "atan(V(p))",
        &[(0., 0., 1.), (1., std::f64::consts::FRAC_PI_4, 0.5)],
    );
}

#[test]
fn scaled_transcendentals_keep_small_nonzero_slopes() {
    check("tanh(20*V(p))", &[(1., 1., 3.398_683_404_233_271e-16)]);
    check("asinh(1e160*V(p))", &[(1., (1e160_f64).asinh(), 1.)]);
    check(
        "atan2(1e160*V(p),1e160)",
        &[(1., std::f64::consts::FRAC_PI_4, 0.5)],
    );
}

#[test]
fn vams_2023_math_preserves_small_arguments_and_derivatives() {
    let small = [(1e-20, 1e-20, 1.), (-1e-20, -1e-20, 1.)];
    for name in ["ln1p", "expm1", "$ln1p", "$expm1"] {
        check(&format!("{name}(V(p))"), &small);
    }
    let tiny = (-50.0_f64).exp();
    check("expm1(V(p))", &[(-50., -1., tiny)]);
    check("ddx(expm1(V(p)),V(p))", &[(-50., tiny, tiny)]);
    check("ddx(ln1p(V(p)),V(p))", &[(-0.5, 2., -4.)]);
    let edge = -f64::from_bits(1.0_f64.to_bits() - 1);
    check("ln1p(V(p))", &[(edge, edge.ln_1p(), (1. + edge).recip())]);
    check(
        "1e-14*expm1(V(p)/0.025)+1e-12*0.025*ln1p(V(p)/0.025)",
        &[(0., 0., 1.4e-12)],
    );
}

#[test]
fn scaled_derivative_controls_include_curvature() {
    check("ddx(1e120*pow(1e-300*V(p),0.4),V(p))", &[(1., 0.4, -0.24)]);
    check(
        "ddx(1e-100*pow(1e-200*V(p),-0.5),V(p))",
        &[(1., -0.5, 0.75)],
    );
    check(
        "1e100*(hypot(1e-100+1e100*V(p),1e100)-1e100)",
        &[(0., 0., 1.)],
    );
    let slope = 1e57 / 350.0_f64.cosh() / 350.0_f64.cosh() * 1e247;
    check("1e247*(tanh(350.0+1e57*V(p))-1.0)", &[(0., 0., slope)]);
    check(
        "atan2(1e-200*V(p),1e-200)",
        &[(1., std::f64::consts::FRAC_PI_4, 0.5)],
    );
}

#[test]
fn small_power_and_exponential_values_do_not_erase_tangents() {
    for (expression, slope) in [
        ("1e100*pow(1e-180+1e260*V(p),3.0)", 3.),
        ("1e280*pow(-1e-180+1e260*V(p),4.0)", -4.),
        ("1e98*pow(1e-100,4.0+1e300*V(p))", -std::f64::consts::LN_10),
        ("1e126*exp(-750.0+1e200*V(p))", 1.9016849634750064),
        ("1e200*(1e-200/(1e150+1e300*V(p)))", -1.),
    ] {
        check(expression, &[(0., 0., slope)]);
    }
}

#[test]
fn tiny_base_power_preserves_literal_and_runtime_derivatives() {
    for exponent in ["0.001", "tiny"] {
        for scale in [1e-310_f64, 1e-300] {
            let expr = format!("pow({scale:e}*V(p),{exponent})");
            // At V=1, the base and input tangent are the same binary64
            // number. Cancel them analytically, including for subnormals.
            let value = scale.powf(0.001);
            let slope = 0.001 * value;
            check(&expr, &[(1., value, slope)]);
            check(&format!("ddx({expr},V(p))"), &[(1., slope, -0.999 * slope)]);
        }
    }
    check("pow(1e-310*V(p),0.5)", &[(1., 1e-155, 0.5e-155)]);
    check("pow(1e-200+V(p),2.0)*1e200", &[(0., 0., 2.)]);
    check("pow(V(p),2.0)", &[(0., 0., 0.), (-1., 1., -2.)]);
}

#[test]
fn hypot_retains_disparate_coordinates_before_rescaling() {
    for args in ["1e-200+1e300*V(p),1e130", "1e130,1e-200+1e300*V(p)"] {
        check(&format!("1e30*(hypot({args})-1e130)"), &[(0., 0., 1.)]);
    }
    check(
        "1e200*(hypot(1e-200+1e200*V(p),1e200)-1e200)",
        &[(0., 0., 1.)],
    );
    check(
        "hypot(1e-200+1e200*(V(p)-1.0),1e150)",
        &[(1., 1e150, 1e-150)],
    );
    check(
        "ddx(hypot(1e-200+1e200*V(p),1e200),V(p))>0 ? V(p) : 2*V(p)",
        &[(0., 0., 1.)],
    );
    let k = std::f64::consts::FRAC_1_SQRT_2;
    check(
        "ddx(hypot(1.0,V(p)),V(p))",
        &[(1., k, k / 2.), (-1., -k, k / 2.)],
    );
    let tiny = f64::from_bits(1);
    check(
        "hypot(V(p),V(p))",
        &[
            (tiny, tiny, 2. * k),
            (1e308, 1e308_f64.hypot(1e308), 2. * k),
        ],
    );
}

#[test]
fn saturated_tanh_carries_tangents_before_squaring() {
    for (bias, gain, outer) in [
        (380.0_f64, 1e300, 1e30),
        (-380., 1e300, 1e30),
        (400., 1e100, 1e247),
        (425., 1e100, 1e270),
        (350., 1e300, 1e30),
        (710., 1e308, 1e300),
    ] {
        let slope = gain / bias.cosh() / bias.cosh();
        let f = format!("tanh({bias:e}+{gain:e}*V(p))");
        check(
            &format!("{outer:e}*({f}-({:e}))", bias.signum()),
            &[(0., 0., outer * slope)],
        );
        if bias.abs() < 700. {
            check(
                &format!("ddx({f},V(p))"),
                &[(0., slope, -2.0 * bias.tanh() * slope * gain)],
            );
        }
    }
    let slope = 1e100 / 400.0_f64.cosh() / 400.0_f64.cosh();
    check("tanh(1e100*(V(p)-1.0)+400.0)", &[(1., 1., slope)]);
    check(
        "1e300*tanh(1e100*(V(p)-1.0)+400.0)",
        &[(1., 1e300, slope * 1e300)],
    );
    check(
        "ddx(tanh(V(p)),V(p))",
        &[(0., 1., 0.), (1e-20, 1., -2e-20), (-1e-20, 1., 2e-20)],
    );
}

#[test]
fn atan2_retains_tiny_coordinates_and_proves_flat_zero_inputs() {
    let angle = "atan2(1e-220,1e110+1e300*V(p))";
    check(&format!("1e140*{angle}"), &[(0., 0., -1.)]);
    check(&format!("ddx({angle},V(p))"), &[(0., -1e-140, 2e50)]);
    check(
        &format!("(ddx({angle},V(p))<0.0?1.0:2.0)*V(p)"),
        &[(0., 0., 1.)],
    );
    check("1e160*atan2(1e-180,1e150+1e300*V(p))", &[(0., 0., -1e-20)]);
    check("atan2(max(V(p),0.0),max(V(p),0.0))", &[(-1., 0., 0.)]);
}

#[test]
fn tiny_coefficients_rescue_large_finite_function_slopes() {
    let e = 1e-307 * 708f64.exp();
    let tiny = f64::from_bits(1) * 708f64.exp();
    let p = 1e-307 * 2f64.powi(1023);
    for (expression, value, slope) in [
        ("1e-307*exp(708.0*V(p))", e, e * 708.),
        (
            "ddx(1e-307*exp(708.0*V(p)),V(p))",
            e * 708.,
            e * 708. * 708.,
        ),
        ("-1e-307*exp(708.0*V(p))", -e, -e * 708.),
        ("5e-324*exp(708.0*V(p))", tiny, tiny * 708.),
        ("sinh(708.0*V(p))*1e-307", e * 0.5, e * 354.),
        ("1e-307*cosh(708.0*V(p))", e * 0.5, e * 354.),
        (
            "ddx(1e-307*sinh(708.0*V(p)),V(p))",
            e * 354.,
            e * 354. * 708.,
        ),
        (
            "ddx(1e-307*cosh(-708.0*V(p)),V(p))",
            e * 354.,
            e * 354. * 708.,
        ),
        ("1e-307*pow(2.0*V(p),1023.0)", p, p * 1023.),
        (
            "1e-307*pow(2.0,1023.0*V(p))",
            p,
            p * 1023. * std::f64::consts::LN_2,
        ),
        ("1e-307*pow(10.0*V(p),308.0)", 10., 3080.),
    ] {
        check(expression, &[(1., value, slope)]);
    }
}

#[test]
fn atan2_preserves_slopes_before_dividing_by_a_tiny_radius() {
    check(
        "1e100*ddx(atan2(1e-300,1e-250+1e-300*V(p)),V(p))",
        &[(0., -1., 2e-50)],
    );
    let angle = "atan2(5e-324,2e-323+5e-324*V(p))";
    check(angle, &[(0., 1f64.atan2(4.), -1. / 17.)]);
    check(&format!("ddx({angle},V(p))"), &[(0., -1. / 17., 8. / 289.)]);
    let slope = -1e23 * (f64::from_bits(1) * 1e300) / (0.75 * 0.75);
    check(
        "1e23*ddx(atan2(5e-324,0.75+1e300*V(p)),V(p))",
        &[(0., slope, -2. * slope * 1e300 / 0.75)],
    );
}

#[test]
fn atan2_avoids_overflow_in_normalized_cross_products() {
    use std::f64::consts::{FRAC_PI_4, PI};
    check(
        "atan2(5e307+1.7e308*V(p),1e308-1.7e308*V(p))",
        &[(0., 0.5f64.atan(), 2.04)],
    );
    for args in [
        "1e308*V(p),1e308*(2.0-V(p))",
        "1e308*(V(p)-1.0)+1e308,1e308*(1.0-V(p))+1e308",
        "V(p),2.0-V(p)",
    ] {
        let f = format!("atan2({args})");
        check(&f, &[(1., FRAC_PI_4, 1.)]);
        check(&format!("ddx({f},V(p))"), &[(1., 1., 0.)]);
    }
    check("atan2(1e308*V(p),1e308*V(p))", &[(1., FRAC_PI_4, 0.)]);
    check(
        "atan2(V(p),-1.0)",
        &[
            (0., PI, -1.),
            (-0., -PI, -1.),
            (1., 3. * FRAC_PI_4, -0.5),
            (-1., -3. * FRAC_PI_4, -0.5),
        ],
    );
    check(
        "ddx(atan2(V(p),-1.0),V(p))",
        &[(1., -0.5, 0.5), (-1., -0.5, -0.5)],
    );
}

#[test]
fn product_cancellation_recovers_only_finite_derivative_orders() {
    let product = "(1e308*(V(p)-1.0)+2.0)*(2.0-1e308*(V(p)-1.0))";
    check(product, &[(1., 4., 0.)]);
    for (expression, derivative) in [
        (product, 0.),
        ("hypot(1e200,1e-200+1e300*(V(p)-1.0))", 1e-100_f64),
    ] {
        let source = format!(
            "module singular(p); inout p; electrical p;
            analog I(p)<+ddx({expression},V(p)); endmodule"
        );
        let fixture = DeviceFixture::compile(&source);
        let mut device = fixture.device("X", &[1]);
        device.update_voltages(&[1.]);
        let value = device.try_evaluate().unwrap()[0];
        assert!(
            close(value, derivative, derivative.abs()),
            "{expression}: {value}"
        );
        // The explicit first derivative is finite. Its own slope exceeds
        // binary64, so no part of that stamp may reach the solver.
        let error = device
            .try_stamp(
                &[1.],
                |_, _, _| panic!("partial Jacobian for {expression}"),
                |_, _| panic!("partial RHS for {expression}"),
            )
            .unwrap_err();
        assert!(matches!(
            error,
            rspice_veriloga::vm::VmError::InvalidNumericResult(_)
        ));
    }
}

#[test]
fn tiny_literal_scales_rescue_a_finite_sum_of_tangents() {
    let f = "1e-308*(1e308*V(p)*(V(p)-1.0)+1e308*(V(p)-1.0))";
    check(f, &[(1., 0., 2.)]);
    check(
        "1e-308*(1e308*(V(p)-1.0)-1e308*(1.0-V(p)))",
        &[(1., 0., 2.)],
    );
    check(
        "(1e308*(1.0-V(p))+1e308*(1.0-V(p)))*1e-308",
        &[(1., 0., -2.)],
    );
    check("1e-308*(1e308*V(p)-1e308*V(p))", &[(1., 0., 0.)]);
    check("1e-308*(1e-200*V(p)+1e-200*V(p))", &[(1., 0., 0.)]);
    check(
        "V(p)>0.0 ? 1e-308*(1e308*V(p)+1e308*V(p)) : V(p)",
        &[(-1., -1., 1.)],
    );
    let model = DeviceFixture::compile(
        "module huge(p); inout p; electrical p; analog I(p)<+1e308*(V(p)-1.0)+1e308*(V(p)-1.0); endmodule",
    );
    let mut device = model.device("X", &[1]);
    device.begin_analysis(0);
    device.update_voltages(&[1.]);
    assert!(device.try_stamp(&[1.], |_, _, _| {}, |_, _| {}).is_err());
}

#[test]
fn ordinary_scaled_sum_keeps_add_then_multiply_rounding() {
    let model = DeviceFixture::compile(
        "module rounding(p); inout p; electrical p; analog I(p)<+1e-308*(6e305*V(p)+1e307*V(p)); endmodule",
    );
    let mut device = model.device("X", &[1]);
    device.begin_analysis(0);
    let (scale, a, b) = (1e-308_f64, 6e305, 1e307);
    let expected = scale * (a + b);
    assert_ne!(expected, scale * a + scale * b);
    device.update_voltages(&[1.]);
    assert_eq!(device.try_evaluate().unwrap()[0], expected);
    let mut g = 0.;
    device
        .try_stamp(&[1.], |_, _, v| g += v, |_, _| {})
        .unwrap();
    assert_eq!(g, expected);
}
