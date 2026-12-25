//! Independent value and Jacobian checks for models whose intermediates
//! are outside the directly representable range of a reduced power.
mod support;
use support::DeviceFixture;

fn check(expression: &str, points: &[(f64, f64, f64)]) {
    let source = format!(
        "module numeric(p); inout p; electrical p; parameter real b=-2.0; analog I(p)<+{expression}; endmodule"
    );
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
            .unwrap();
        for (field, actual, target) in [
            ("current", current, expected),
            ("slope", g, slope),
            ("RHS", rhs, x * slope - expected),
        ] {
            let tolerance = 2e-12
                * if field == "RHS" {
                    expected.abs().max((x * slope).abs())
                } else {
                    target.abs()
                };
            assert!(
                actual.is_finite() && (actual - target).abs() <= tolerance,
                "{field} of {expression} at {x}: {actual:e}, expected {target:e}"
            );
        }
    }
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
