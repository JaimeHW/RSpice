//! Compare source forms against electrical answers independent of any backend.
mod support;

use support::DeviceFixture;

fn fixture(declarations: &str, body: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        "module probe(p,n); inout p,n; electrical p,n;
         {declarations}
         analog begin {body} end endmodule"
    ))
}

fn gain(declarations: &str, body: &str, expected: f64) {
    let mut device = fixture(declarations, body).device("X", &[1, 0]);
    assert_eq!(device.is_using_native(), cfg!(feature = "native"));
    let mut g = 0.0;
    let mut rhs = 0.0;
    device.update_voltages(&[1.0]);
    device
        .try_stamp(
            &[1.0],
            |r, c, value| {
                if (r, c) == (0, 0) {
                    g += value;
                }
            },
            |r, value| {
                if r == 0 {
                    rhs += value;
                }
            },
        )
        .unwrap();
    assert_eq!((g, rhs), (expected, 0.0), "{declarations} {body}");
}

fn check_loop(bound: &str, expected: f64) {
    gain(
        "integer i; real y;",
        &format!("y=0; for(i=0;i<({bound});i=i+1) y=y+1; I(p,n)<+y*V(p,n);"),
        expected,
    );
}

// Independent DC controls from OpenVAF-Reloaded 1b6858d4, OSDI 0.5,
// integration_tests/EKV_LONGCHANNEL at default geometry and 300.15 K.
// Each point gives Id and its d,g,s,b derivatives. Exercise the same
// long-channel equations without requiring OSDI on each CI architecture.
#[test]
fn long_channel_current_and_terminal_slopes_match_openvaf() {
    let model = DeviceFixture::compile(
        "module channel(d,g,s,b);
         inout d,g,s,b; electrical d,g,s,b;
         real h, pinch, slope, fwd, rev;
         analog begin
           h = V(g,b) + 0.7*sqrt(0.5) + 0.1225;
           pinch = h - 0.6225 - 0.7*(sqrt(h)-0.35);
           slope = 1.0 + 0.35/sqrt(0.5+pinch+4*$vt);
           fwd = ln(1+exp((pinch-V(s,b))/(2*$vt)));
           rev = ln(1+exp((pinch-V(d,b))/(2*$vt)));
           I(d,s) <+ 4e-5 * slope * $vt*$vt * (fwd*fwd-rev*rev)/(1+0.05*pinch);
         end endmodule",
    );
    let mut dev = model.device("M", &[1, 2, 3, 4]);
    dev.try_set_temperature(300.15).unwrap();
    dev.try_set_thermal_voltage_per_kelvin(1.3806488e-23 / 1.602176565e-19)
        .unwrap();
    dev.begin_analysis(0);
    let points = [
        (
            [1., 1., 0., 0.],
            1.6334520185091523e-6,
            [
                1.6651273110745535e-17,
                6.539740675785314e-6,
                -9.329211155795377e-6,
                2.789470479993411e-6,
            ],
        ),
        (
            [0., 0.7, 0., -0.3],
            0.,
            [1.283865260560471e-6, 0., -1.283865260560471e-6, 0.],
        ),
        (
            [0.05, 0.3, 0., 0.],
            2.0524217672048943e-10,
            [
                1.3983330007960635e-9,
                4.772799759198249e-9,
                -9.00282989452679e-9,
                2.831697134532478e-9,
            ],
        ),
        (
            [-0.1, 1.2, 0.15, -0.3],
            -2.492667565527027e-6,
            [
                1.3124197625543934e-5,
                -4.5433796348282585e-6,
                -6.8022840524931505e-6,
                -1.778533938222524e-6,
            ],
        ),
    ];
    for (bias, id, slopes) in points {
        let mut matrix = [[0.; 4]; 4];
        let mut rhs = [0.; 4];
        dev.try_stamp(&bias, |r, c, v| matrix[r][c] += v, |r, v| rhs[r] += v)
            .unwrap();
        let check = |got: f64, want: f64| {
            assert!(
                (got - want).abs() <= 1e-21 + 1e-9 * want.abs(),
                "{bias:?}: {got} vs {want}"
            );
        };
        for (row, sign) in [1., 0., -1., 0.].into_iter().enumerate() {
            let mut current = -rhs[row];
            for col in 0..4 {
                current += matrix[row][col] * bias[col];
                check(matrix[row][col], sign * slopes[col]);
            }
            check(current, sign * id);
        }
    }
}

#[test]
fn separate_integer_and_real_bounds_have_different_trip_counts() {
    check_loop("3/2", 1.0);
    check_loop("3.0/2", 2.0);
    check_loop("(1 ? 3 : 3)/2", 1.0);
}

#[test]
fn conditional_type_survives_unrolling_and_range_folding() {
    gain(
        "parameter real alt=3; integer i; real y;",
        "y=0; for(i=0;i<(1 ? 3 : alt)/2;i=i+1) y=y+1; I(p,n)<+y*V(p,n);",
        2.0,
    );
    for bound in [
        "(1 ? 3 : 3.0)/2",
        "(0 ? 3.0 : 3)/2",
        "(0 ? 3.0 : 1 ? 3 : 2)/2",
        "(1 ? 3 : (1.0/0.0))/2",
    ] {
        check_loop(bound, 2.0);
        gain("", &format!("I(p,n)<+({bound})*V(p,n);"), 1.5);
        let valid = fixture(
            &format!("parameter real k=2 from ({bound}:inf);"),
            "I(p,n)<+k*V(p,n);",
        );
        let mut device = valid.device("valid", &[1, 0]);
        assert!(device.try_set_parameter("k", 1.25).is_err(), "{bound}");
        for declaration in [
            format!("parameter real k=1.25 from ({bound}:inf);"),
            format!("parameter real k=1.5 exclude {bound};"),
        ] {
            let invalid = fixture(&declaration, "I(p,n)<+k*V(p,n);");
            assert!(
                invalid.try_device("invalid", &[1, 0]).is_err(),
                "{declaration}"
            );
        }
    }
    gain(
        "parameter integer sel=1; integer i; real y;",
        "y=0; for(i=0;i<(sel ? 3 : 3.0)/2;i=i+1) y=y+1; I(p,n)<+y*V(p,n);",
        2.0,
    );
}

#[test]
fn repeat_snapshots_a_checked_integer_before_entering_the_body() {
    for (value, expected) in [
        ("-1.5", 0.0),
        ("0", 0.0),
        ("0.49", 0.0),
        ("0.5", 1.0),
        ("1.25", 1.0),
        ("1.5", 2.0),
        ("1.75", 2.0),
        ("2.5", 3.0),
    ] {
        for count in [value, "k", "k*V(p,n)", "snapshot"] {
            gain(
                &format!("parameter real k={value}; real y,snapshot;"),
                &format!(
                    "snapshot=k; y=0; repeat({count}) begin y=y+1; snapshot=0; end I(p,n)<+y*V(p,n);"
                ),
                expected,
            );
        }
    }
    for value in ["2147483648.0", "(-2147483649.0)", "(1.0/0.0)"] {
        let text = format!(
            "module m(p); inout p; electrical p; real y; analog begin repeat({value}) y=1; I(p)<+y; end endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(&text, None)
            .err()
            .unwrap();
        assert!(error.to_string().contains("repeat"), "{error}");
    }
}

#[test]
fn stateful_guard_proof_covers_every_override() {
    for condition in ["sel ? 1 : V(p,n)>0", "sel ? V(p,n)>0 : 1", "sin(V(p,n))>0"] {
        let source = format!(
            "module m(p,n); inout p,n; electrical p,n;
            parameter integer sel=1;
            analog if ({condition}) I(p,n)<+ddt(V(p,n)); endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(&source, None)
            .err()
            .unwrap();
        assert!(error.to_string().contains("ddt"), "{condition}: {error}");
    }
    for guard in ["sel", "sin(sel)>0", "sin(sel)>1.1", "1 ? 1 : V(p,n)>0"] {
        let f = fixture(
            "parameter integer sel=1;",
            &format!("if ({guard}) I(p,n)<+ddt(V(p,n));"),
        );
        let mut device = f.device("fixed", &[1, 0]);
        device.try_set_parameter("sel", 0.0).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
    }
}

#[test]
fn pure_math_has_the_same_meaning_in_bounds_and_equations() {
    for call in [
        "sin(1.0)",
        "cos(1.0)",
        "tan(1.0)",
        "sinh(1.0)",
        "cosh(1.0)",
        "tanh(1.0)",
        "asin(0.5)",
        "acos(0.5)",
        "atan(1.0)",
        "asinh(1.0)",
        "acosh(2.0)",
        "atanh(0.5)",
        "expm1(1.0)",
        "ln1p(1.0)",
        "exp(1.0)",
        "ln(2.0)",
        "log(2.0)",
        "log10(2.0)",
        "floor(1.5)",
        "ceil(1.5)",
        "sqrt(2.0)",
        "abs(-1.0)",
        "hypot(1.0,2.0)",
        "max(1.0,2.0)",
        "min(1.0,2.0)",
        "pow(1.5,2.0)",
        "atan2(1.0,2.0)",
    ] {
        gain(
            &format!("parameter real k=4 from ({call}:inf); parameter real z={call};"),
            &format!("I(p,n)<+(k+(z-({call})))*V(p,n);"),
            4.0,
        );
    }
}

#[test]
fn invalid_range_arithmetic_identifies_the_source_parameter() {
    for (expr, op) in [("sqrt(-1.0)", "sqrt"), ("1.0/0.0", "division")] {
        let source = format!(
            "module m(p); inout p; electrical p;
        parameter real width=4 from ({expr}:inf); analog I(p)<+width*V(p); endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(&source, None)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("width") && error.contains(op) && error.contains("non-finite"),
            "{error}"
        );
    }
    gain(
        "parameter real k=4 from (-inf:inf) exclude (0 && 1/0);",
        "I(p,n)<+k*V(p,n);",
        4.0,
    );
}

#[test]
fn reversed_ground_is_subtraction_even_for_signed_zero() {
    for expr in ["V(g,q)", "V(0,q)", "V(reverse)", "0.0-V(q)", "-V(q)"] {
        let source = format!(
            "module probe(p,q); inout p,q; electrical p,q,g; ground g; branch(g,q) reverse; analog I(p)<+V(p)*(atan2({expr},-1.0)>0 ? 1e-3 : 2e-3); endmodule"
        );
        let f = DeviceFixture::compile(&source);
        for q in [0.0, -0.0, -0.01, 0.01] {
            let expected = if (if expr == "-V(q)" { -q } else { 0.0_f64 - q }).atan2(-1.0) > 0.0 {
                0.001
            } else {
                0.002
            };
            let mut d = f.device("X", &[1, 2]);
            let v = [1.0, q];
            d.update_voltages(&v);
            let current = d.try_evaluate().unwrap()[0];
            let (mut gp, mut rhs) = (0.0, 0.0);
            d.try_stamp(
                &v,
                |r, c, v| {
                    if (r, c) == (0, 0) {
                        gp += v;
                    }
                },
                |r, v| {
                    if r == 0 {
                        rhs += v;
                    }
                },
            )
            .unwrap();
            let vs = (0.001 + rhs) / gp;
            let mut ac = f.device("Y", &[1, 2]);
            ac.set_analysis_type(1);
            let (mut g_ac, mut im_ac) = (0.0, 0.0);
            ac.try_stamp_small_signal_complex(&v, 1000.0, |r, c, real, im| {
                if (r, c) == (0, 0) {
                    g_ac += real;
                    im_ac += im;
                }
            })
            .unwrap();
            assert_eq!(d.is_using_native(), cfg!(feature = "native"));
            assert_eq!(
                (current, gp, g_ac, im_ac),
                (expected, expected, expected, 0.0),
                "{expr} q={q:?}"
            );
            assert_eq!(vs, 0.001 / expected);
        }
    }
}

#[test]
fn strict_syntax_portability_diagnostics_point_to_the_first_incompatibility() {
    let compiler = rspice_veriloga::VerilogACompiler::default();
    for source in [
        "module p; parameter real x=1.0, y=0.2; endmodule",
        "module p(x); input x; endmodule",
        "module p(x,y,z); input x,y; output z; and #(17) g(z,x,y); endmodule",
        "module capacitor(x,y); inout x,y; electrical x,y; analog I(x,y)<+ddt(V(x,y)); endmodule
         module p(x,y); inout x,y; electrical x,y; capacitor c(x,y); endmodule",
        "module p; parameter real roffset=1; localparam real r=roffset; endmodule",
        "primitive myand(y,a,b); output y; input a,b; table 1 1:1; endtable endprimitive
         module p(x,y,z); input x,y; output z; myand g(z,x,y); endmodule",
    ] {
        compiler
            .compile_canonical_ir_module(source, Some("p"))
            .unwrap_or_else(|error| panic!("{source}: {error}"));
    }
    for (source, message) in [
        (
            "module p; parameter real x=1.; endmodule",
            "after the decimal point",
        ),
        (
            "module p; parameter real x=.2; endmodule",
            "before the decimal point",
        ),
        ("module p(x) input x; endmodule", "Expected ';'"),
        (
            "module p(x,y,z); input x,y; output z; and #(.delay(17)) g(z,x,y); endmodule",
            "positional delay",
        ),
        (
            "module p(x,y); inout x,y; electrical x,y; capacitor c(x,y); endmodule",
            "Undefined module",
        ),
        (
            "module p; localparam real r=global_pp.roffset; endmodule",
            "cannot reference outside",
        ),
        (
            "primitive myand(y,a,b); output out; input in0; input in1; table 1 1:1; endtable endprimitive",
            "first port",
        ),
    ] {
        let error = compiler
            .compile_runtime(source, None)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains(message), "{source}: {error}");
    }
}

#[path = "support/nonlinear_branch.rs"]
mod nonlinear_branch;

#[test]
fn nonlinear_branch_conserves_current_and_charge_across_source_forms() {
    use nonlinear_branch::{FORMS, POINTS, check, expected};
    for &(form, body) in FORMS {
        let fixture = DeviceFixture::compile(&format!(
            "module dut(x,y); inout x,y; electrical x,y; {body} endmodule"
        ));
        let mut device = fixture.device("X", &[1, 2]);
        assert_eq!(device.is_using_native(), cfg!(feature = "native"));
        for point @ [x, y, kelvin] in POINTS {
            let bias = [x, y];
            let [i, g, q, c] = expected(point);
            device.try_set_temperature(kelvin).unwrap();
            device.try_update_voltages(&bias).unwrap();
            check(form, point, device.try_evaluate().unwrap()[0], i);
            let mut matrix = [[0.0; 2]; 2];
            let mut rhs = [0.0; 2];
            let mut capacitance = [[0.0; 2]; 2];
            device
                .try_stamp(&bias, |r, k, a| matrix[r][k] += a, |r, a| rhs[r] += a)
                .unwrap();
            device
                .try_stamp_reactive(&bias, |r, k, a| capacitance[r][k] += a)
                .unwrap();
            for (r, sign) in [(0, 1.0), (1, -1.0)] {
                check(form, point, rhs[r], sign * (g * (x - y) - i));
                for (k, column) in [(0, 1.0), (1, -1.0)] {
                    check(form, point, matrix[r][k], sign * column * g);
                    check(form, point, capacitance[r][k], sign * column * c);
                }
            }
            // Start from an accepted zero-bias point. The first backward
            // Euler step then carries exactly the branch charge Q=dt*(It-I).
            let mut trial = fixture.device("Xt", &[1, 2]);
            trial.try_set_temperature(kelvin).unwrap();
            trial.try_set_analysis_type(2).unwrap();
            let dt = 1e-9;
            trial.try_set_timestep(dt).unwrap();
            trial.try_update_voltages(&[0.0; 2]).unwrap();
            trial.try_evaluate().unwrap();
            trial.try_advance_state().unwrap();
            trial.try_set_time(dt).unwrap();
            trial.try_update_voltages(&bias).unwrap();
            check(form, point, (trial.try_evaluate().unwrap()[0] - i) * dt, q);
        }
    }
}
