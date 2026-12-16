//! Differentiating table lookups on their active segments.

use rspice_veriloga::VerilogACompiler;
use rspice_veriloga::device::VerilogADevice;

mod support;
use support::DeviceFixture;

#[test]
fn table_slope_ac_matches_the_analytic_curvature_and_centered_dc_difference() {
    // On 0 <= x < 1 the linear, quadratic and natural cubic pieces are
    // x, x^2 and (x + x^3)/2. The source contributes their first derivative.
    for (degree, value, gain) in [("1", 1.0, 0.0), ("2", 1.0, 2.0), ("3", 0.875, 1.5)] {
        let fixture = DeviceFixture::compile(&format!(
            r#"module slope(a,y); inout a,y; electrical a,y;
               analog V(y)<+ddx($table_model(V(a)-1.5,"0 0\n1 1\n2 4","{degree}"),V(a));
               endmodule"#
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.set_branch_current_indices(&[3]);
        let [lo, center, hi] = [1.999, 2.0, 2.001].map(|v| {
            device.update_voltages(&[v, 0.0, 0.0]);
            device.try_evaluate().unwrap()[0]
        });
        assert!((center - value).abs() < 1e-12, "degree {degree}: {center}");
        let dc = (hi - lo) / 0.002;
        assert!((dc - gain).abs() < 1e-6, "degree {degree}: DC slope {dc}");
        device.set_analysis_type(1);
        let mut ac = [0.0; 2];
        device
            .try_stamp_small_signal_complex(&[2.0, center, 0.0], 1.0, |r, c, re, im| {
                // The source equation at row 2 is V(y) - gain * V(a) = 0.
                if (r, c) == (2, 0) {
                    ac[0] -= re;
                    ac[1] -= im;
                }
            })
            .unwrap();
        assert!(
            (ac[0] - gain).hypot(ac[1]) < 1e-6,
            "degree {degree}: AC {ac:?}"
        );
    }
}

#[test]
fn mixed_spline_derivatives_include_both_terms_of_the_chain_rule() {
    // T(p*q)=(p*q + (p*q)^3)/2 on the selected segment.
    let fixture = DeviceFixture::compile(
        r#"module mixed(p,q); inout p,q; electrical p,q; real y;
           analog begin
               y=$table_model(V(p)*V(q),"0 0;1 1;2 4","3");
               I(p)<+ddx(y,V(p));
               I(q)<+ddx(ddx(y,V(p)),V(q));
           end endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2]);
    for [p, q] in [[0.5, 1.0], [1.0, 0.5]] {
        let bias = [p, q];
        device.update_voltages(&bias);
        let result = device.try_evaluate().unwrap();
        assert_eq!(result, [0.875 * q, 1.625]);
        let (matrix, _) = support::collect_stamps(&mut device, &bias);
        assert_eq!(matrix[&(0, 0)], 1.5 * q * q);
        assert_eq!(matrix[&(0, 1)], 1.625);
        assert_eq!(matrix[&(1, 0)], 4.5 * q);
        assert_eq!(matrix[&(1, 1)], 4.5 * p);
    }
}

#[test]
fn cubic_third_and_fourth_derivatives_include_the_nonlinear_input() {
    // T(p^2)=(p^2+p^6)/2, so the third and fourth derivatives are 60p^3 and 180p^2.
    let fixture = DeviceFixture::compile(
        r#"module composed(p); inout p; electrical p;
           analog I(p)<+ddx(ddx(ddx($table_model(V(p)*V(p),"0 0;1 1;2 4","3"),V(p)),V(p)),V(p));
           endmodule"#,
    );
    let mut device = fixture.device("X", &[1]);
    for p in [-0.5, 0.25, 0.5] {
        device.update_voltages(&[p]);
        assert_eq!(device.try_evaluate().unwrap(), [60.0 * p * p * p]);
        let (matrix, _) = support::collect_stamps(&mut device, &[p]);
        assert_eq!(matrix[&(0, 0)], 180.0 * p * p);
    }
}

#[test]
fn spline_curvature_uses_the_active_knot_side_and_extrapolation_rule() {
    // Natural cubic curvatures at these nonuniform knots are 0, 3, 0.
    for control in ["3C", "3L", "3E", "D"] {
        let fixture = DeviceFixture::compile(&format!(
            r#"module knots(p); inout p; electrical p;
               analog I(p)<+ddx(ddx($table_model(V(p),"0 0;1 1;3 9","{control}"),V(p)),V(p));
               endmodule"#
        ));
        let mut device = fixture.device("X", &[1]);
        for (v, d2, d3) in [
            (-1.0, 0.0, 0.0),
            (0.0, 0.0, 3.0),
            (0.5, 1.5, 3.0),
            (1.0, 3.0, -1.5),
            (2.0, 1.5, -1.5),
            (3.0, 0.0, -1.5),
            (4.0, 0.0, 0.0),
        ] {
            device.update_voltages(&[v]);
            let actual = device.try_evaluate();
            if control == "3E" && !(0.0..=3.0).contains(&v) {
                assert!(
                    actual
                        .unwrap_err()
                        .to_string()
                        .contains("outside the table data")
                );
                continue;
            }
            // Zero endpoint slopes instead give curvatures 0, 6, -9.
            let expected = match control {
                "D" => (0.0, 0.0),
                "3C" if (0.0..1.0).contains(&v) => (6.0 * v, 6.0),
                "3C" if (1.0..=3.0).contains(&v) => (6.0 - 7.5 * (v - 1.0), -7.5),
                _ => (d2, d3),
            };
            assert_eq!(actual.unwrap(), [expected.0], "{control} at {v}");
            let (matrix, _) = support::collect_stamps(&mut device, &[v]);
            assert_eq!(
                matrix.get(&(0, 0)).copied().unwrap_or_default(),
                expected.1,
                "{control} at {v}"
            );
        }
    }
}

#[test]
fn a_cubic_clamp_constrains_only_the_specified_endpoint_slope() {
    // With unit spacings the interior equation is m0+4*m1+m2=-6.
    // A clamped end replaces the corresponding m=0 boundary by
    // 2*m0+m1=12 or m1+2*m2=-6.
    for (mode, curvatures, slopes) in [
        ("3CL", [54. / 7., -24. / 7., 0.], [0., 3. / 7.]),
        ("3LC", [0., -6. / 7., -18. / 7.], [15. / 7., 0.]),
        ("3C", [7.5, -3., -1.5], [0., 0.]),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            r#"module ends(x,y); inout x,y;electrical x,y; real t;
            analog begin t=$table_model(V(x),"0 0;1 2;2 3","{mode}");
            I(x)<+t; I(y)<+ddx(t,V(x)); end endmodule"#
        ));
        let mut device = fixture.device("X", &[1, 2]);
        for (x, y, slope, curvature) in [
            (-1., -slopes[0], slopes[0], 0.),
            (0., 0., slopes[0], curvatures[0]),
            (
                1.,
                2.,
                1. - (2. * curvatures[1] + curvatures[2]) / 6.,
                curvatures[1],
            ),
            (2., 3., slopes[1], curvatures[2]),
            (3., 3. + slopes[1], slopes[1], 0.),
        ] {
            let bias = [x, 0.0];
            device.update_voltages(&bias);
            let values = device.try_evaluate().unwrap();
            let (m, _) = support::collect_stamps(&mut device, &bias);
            assert!(
                (values[0] - y).abs() < 1e-13 && (values[1] - slope).abs() < 1e-13,
                "{mode} {x}: {values:?}"
            );
            if slope == 0.0 {
                assert_eq!(values[1], 0.0);
            }
            let actual = m.get(&(1, 0)).copied().unwrap_or(0.);
            assert!((actual - curvature).abs() < 1e-13, "{mode} {x}: {actual}");
        }
    }
}

#[test]
fn quadratic_slope_feedback_converges_in_one_newton_step() {
    let fixture = DeviceFixture::compile(
        r#"module feedback(p); inout p; electrical p;
           analog I(p)<+V(p)+ddx($table_model(V(p),"0 0;1 1;2 4","2"),V(p))-1.5;
           endmodule"#,
    );
    let mut device = fixture.device("X", &[1]);
    let initial = 0.25;
    device.update_voltages(&[initial]);
    let residual = device.try_evaluate().unwrap()[0];
    let (matrix, _) = support::collect_stamps(&mut device, &[initial]);
    let solution = initial - residual / matrix[&(0, 0)];
    assert_eq!(solution, 0.5);
    device.update_voltages(&[solution]);
    assert_eq!(device.try_evaluate().unwrap(), [0.0]);
}

#[test]
fn higher_table_derivatives_follow_the_active_segment() {
    check_higher_table_derivatives(include_str!("fixtures/higher_table.va"));
}

#[test]
fn higher_tiny_table_derivatives_follow_the_active_segment() {
    let source = include_str!("fixtures/higher_table.va")
        .replace("u=exp", "u=1e-40*exp")
        .replace("0.0,1.0,1.0,3.0,2.0,9.0", "0.0,1.0,1e-40,3.0,2e-40,9.0");
    check_higher_table_derivatives(&source);
}

#[test]
fn higher_subnormal_table_derivatives_follow_the_active_segment() {
    let source = include_str!("fixtures/higher_table.va")
        .replace("u=exp", "u=1e-310*exp")
        .replace("0.0,1.0,1.0,3.0,2.0,9.0", "0.0,1.0,1e-310,3.0,2e-310,9.0");
    check_higher_table_derivatives(&source);
}

#[test]
fn table_chain_rule_retains_finite_derivatives_with_unrepresentable_slopes() {
    // The local slopes overflow/underflow binary64, while the complete
    // Jacobians remain representable (one and 1e-310 respectively).
    for (input, data) in [
        ("1e-310*V(p)", "0.0,0.0,1e-310,1.0"),
        ("1e308*V(p)", "0.0,0.0,1e308,1e-310"),
    ] {
        let source = format!(
            "module table_range(p); inout p; electrical p; analog I(p)<+$table_model({input},{data}); endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "T",
            report.model,
            &report.canonical_ir,
            &[1],
        )
        .unwrap();
        #[cfg(feature = "native")]
        assert!(device.is_using_native());
        device.update_voltages(&[0.5]);
        let expected = if input.starts_with("1e-310") {
            1.0
        } else {
            1e-310
        };
        let jacobian = device.try_compute_jacobian().unwrap();
        assert!(!jacobian.is_empty());
        for entry in jacobian {
            assert!(
                (entry.value.abs() / expected - 1.0).abs() < 1e-12,
                "{input}: {entry:?}, expected {expected}"
            );
        }
        let current = device.try_evaluate().unwrap()[0];
        assert!(
            (current / (0.5 * expected) - 1.0).abs() < 1e-12,
            "{current}"
        );
    }
}

#[test]
fn table_derivative_action_nonrepresentable_result_is_numeric_error() {
    let source = "module table_overflow(p); inout p; electrical p; analog I(p)<+$table_model(V(p),0.0,0.0,1e-310,1.0); endmodule";
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "Toverflow",
        report.model,
        &report.canonical_ir,
        &[1],
    )
    .unwrap();
    device.update_voltages(&[0.0]);
    let error = device.try_compute_jacobian().unwrap_err();
    assert!(
        matches!(error, rspice_veriloga::vm::VmError::InvalidNumericResult(_)),
        "{error:?}"
    );
}

#[test]
fn table_derivative_action_preserves_direct_readback_site_identity() {
    let source = "module direct_tables(p); inout p; electrical p; analog I(p)<+ddx($table_model(1e-310*V(p),0.0,0.0,1e-310,1.0),V(p))+ddx($table_model(2*V(p),0.0,0.0,2.0,6.0),V(p)); endmodule";
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    assert_eq!(report.model.lookup_tables.len(), 2);
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "Tdirect",
        report.model,
        &report.canonical_ir,
        &[1],
    )
    .unwrap();
    #[cfg(feature = "native")]
    assert!(device.is_using_native());
    for voltage in [-0.5, 0.5, 1.5] {
        device.update_voltages(&[voltage]);
        assert!((device.try_evaluate().unwrap()[0] - 7.0).abs() < 1e-12);
        for entry in device.try_compute_jacobian().unwrap() {
            assert_eq!(entry.value, 0.0);
        }
    }
}

fn check_higher_table_derivatives(source: &str) {
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "T3",
        report.model,
        &report.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    #[cfg(feature = "native")]
    assert!(device.is_using_native());
    for voltage in [-0.4_f64, 0.0, 0.3, 0.8, -0.4] {
        device.update_voltages(&[voltage]);
        let u = (2.0 * voltage).exp();
        // The active line has slope two below u=1 and six at/above u=1,
        // including extrapolation beyond u=2. Its derivatives beyond first
        // vanish; the input exp(2*v) contributes 2^n at derivative order n.
        let slope = if u < 1.0 { 2.0 } else { 6.0 };
        let expected = 8.0 * slope * u;
        let jacobian = device.try_compute_jacobian().unwrap();
        assert!(!jacobian.is_empty());
        for entry in jacobian {
            assert!(
                (entry.value.abs() - 2.0 * expected).abs() < 1e-10,
                "v={voltage}: {entry:?}, expected magnitude {}",
                2.0 * expected
            );
        }
        let actual = device.try_evaluate().unwrap()[0];
        assert!(
            (actual - expected).abs() < 1e-10,
            "v={voltage}: {actual} != {expected}"
        );
    }
}
