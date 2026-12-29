use rspice_veriloga::device::VerilogADevice;

#[path = "support/portable_vectors.rs"]
mod portable_vectors;
mod support;

use support::DeviceFixture;

#[test]
fn repeated_dynamic_power_derivatives_share_only_evaluated_operands() {
    use rspice_veriloga::VerilogACompiler;
    use rspice_veriloga::codegen::AssignmentStep;
    use rspice_veriloga::vm::{Vm, VmContext};

    let model = VerilogACompiler::default()
        .compile(
            "module dynpow(p); inout p; electrical p; parameter real b=0.5;
         real x,y; analog begin x=V(p); y=pow(x,1.0/(-b)-1.0);
         I(p)<+ddx(y,V(p)); end endmodule",
        )
        .unwrap();
    let mut context = VmContext::new(model.num_terminals);
    context.variables.resize(model.num_variables, 0.0);
    let mut vm = Vm::new(&mut context);
    for (b, exponent) in [(0.5, -3_i32), (-0.25, 3), (-0.125, 7), (0.5, -3)] {
        vm.context.set_param(0, b);
        for x in [2.0_f64, -2.0, 0.5, -0.5] {
            vm.context.voltages[0] = x;
            for step in &model.assignment_steps {
                let AssignmentStep::Assign(write) = step else {
                    panic!("unexpected control flow")
                };
                // Unrolling the graph into a tree takes over 31,000
                // instructions in the second derivative of this one power.
                assert!(write.program.instructions.len() < 2048);
                vm.context.variables[write.var_index] = vm.execute(&write.program).unwrap();
            }
            let read = |name: &str| {
                vm.context.variables[model.variable_names.iter().position(|s| s == name).unwrap()]
            };
            let n = f64::from(exponent);
            assert_eq!(read("y"), x.powi(exponent));
            assert_eq!(read("y @d0"), n * x.powi(exponent - 1));
            assert_eq!(read("y @d0 @d0"), n * (n - 1.0) * x.powi(exponent - 2));
        }
    }
}

#[test]
fn nested_power_jacobian_reuses_pure_values_within_the_selected_arm() {
    use rspice_veriloga::VerilogACompiler;
    use rspice_veriloga::codegen::AssignmentStep;
    use rspice_veriloga::vm::{Vm, VmContext};

    let model = VerilogACompiler::default()
        .compile(
            "module nested_power(p); inout p; electrical p; real x;
             analog begin
               x=V(p);
               I(p)<+x > -1 ? ddx(ddx(pow(1.25+x,0.125+x),V(p)),V(p)) : 3*x;
             end endmodule",
        )
        .unwrap();
    let program = &model.stamp_programs[0].jacobian_programs[0].program;
    // Re-emitting this third derivative as a tree exceeded a million
    // instructions per entry. Only the chosen arm may define a local.
    assert!(program.instructions.len() < 32_768);
    let mut context = VmContext::new(model.num_terminals);
    context.variables.resize(model.num_variables, 0.);
    let mut vm = Vm::new(&mut context);
    for x in [0.625_f64, -2., -0.5, 1., -3., 0.] {
        vm.context.voltages[0] = x;
        for step in &model.assignment_steps {
            let AssignmentStep::Assign(write) = step else {
                panic!("unexpected control flow")
            };
            vm.context.variables[write.var_index] = vm.execute(&write.program).unwrap();
        }
        let expected = if x > -1. {
            // f = exp(b ln a). Differentiate the exponent three times.
            let (a, b) = (1.25 + x, 0.125 + x);
            let d = a.ln() + b / a;
            let d2 = (2. - b / a) / a;
            let d3 = (2. * b / a - 3.) / (a * a);
            a.powf(b) * (d.powi(3) + 3. * d * d2 + d3)
        } else {
            3.
        };
        let value = vm.execute(program).unwrap();
        assert!(
            (value - expected).abs() < 1e-11,
            "{x}: {value} vs {expected}"
        );
    }
}

#[test]
fn integral_math_calls_preserve_division_and_loop_bounds() {
    for call in ["abs(-k)", "min(k,5)", "max(k,2)", "min(abs(-k),5)"] {
        for (kind, expected, count) in [("integer", 1., 1.), ("real", 1.5, 2.)] {
            let source = format!(
                "module t(x); inout x; electrical x;
                 parameter {kind} k=3;
                 parameter real a={call}/2;
                 integer i, n;
                 analog begin
                   n=0;
                   for (i=0; i<{call}/2; i=i+1) n=n+1;
                   I(x)<+(100*a+10*({call}/2)+n)*V(x);
                 end endmodule"
            );
            let mut device = DeviceFixture::compile(&source).device("X", &[1]);
            let mut g = 0.;
            device
                .try_stamp(&[1.], |_, _, v| g += v, |_, _| {})
                .unwrap();
            assert_eq!(g, 110. * expected + count, "{source}");
        }
    }
}

#[test]
fn portable_transcendentals_preserve_literal_parameter_and_live_input_bits() {
    for &(op, arg, bits) in portable_vectors::INPUTS {
        for expression in [
            format!("{op}({arg})"),
            "fixed".into(),
            format!("{op}(p+V(x))"),
        ] {
            let source = format!(
                "module t(x); inout x; electrical x;
                parameter real p={arg},fixed={op}(p);
                analog I(x)<+{expression}; endmodule"
            );
            let fixture = DeviceFixture::compile(&source);
            let mut device = fixture.device("X", &[1]);
            device.update_voltages(&[0.0]);
            let measured = device.try_evaluate().unwrap();
            assert_eq!(measured[0].to_bits(), bits, "{op}({arg}), {expression}");
        }
    }
}

#[test]
fn scratch_writes_do_not_differentiate_an_earlier_constant_sqrt() {
    // A model computes a geometry factor during initial_step, then reuses
    // scratch storage for a bias. Its zero geometry parameter is valid.
    for (body, gain) in [
        (
            "@(initial_step) begin t=1; w=t; y=sqrt(z/w); end
             t=V(p); I(p)<+y+t;",
            1.0,
        ),
        ("t=1; w=t; y=sqrt(z/w)+V(p); t=V(p); w=t; I(p)<+y+w;", 2.0),
        ("t=V(p); w=t; t=1; y=sqrt(t-1)+V(p); I(p)<+y+w;", 2.0),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module m(p); inout p; electrical p; parameter real z=0;
             real t,w,y; analog begin {body} end endmodule"
        ));
        let mut device = fixture.device("X", &[1]);
        device.begin_analysis(0);
        device.set_analysis_step(true, false);
        for voltage in [0.0, 2.0, -1.0] {
            device.update_voltages(&[voltage]);
            assert_eq!(device.try_evaluate().unwrap(), [gain * voltage]);
            let mut slope = 0.0;
            device
                .try_stamp(&[voltage], |_, _, g| slope += g, |_, _| {})
                .unwrap();
            assert_eq!(slope, gain, "{body}");
        }
    }

    let singular = DeviceFixture::compile(
        "module m(p); inout p; electrical p; analog I(p)<+sqrt(V(p)); endmodule",
    );
    let mut device = singular.device("X", &[1]);
    assert!(device.try_stamp(&[0.0], |_, _, _| {}, |_, _| {}).is_err());
}

#[test]
fn nested_runtime_loops_and_indexed_writes_keep_reaching_slopes() {
    let fixture = DeviceFixture::compile(
        "module m(p,q); inout p,q; electrical p,q; parameter integer n=2;
         real t,w,y,x,a[0:1]; integer i,j;
         analog begin
           t=0; w=0; y=0;
           for(i=0;i<n;i=i+1) begin
             y=y+w;
             for(j=0;j<n;j=j+1) begin w=w+t; t=V(p); end
           end
           a[n-1]=V(p)*V(p); x=a[1]; y=y+x+V(q);
           a[n-1]=3*V(q); I(p)<+y+w+a[n-1];
         end endmodule",
    );
    let mut device = fixture.device("X", &[1, 2]);
    for (p, q) in [(-2.0, 1.0), (0.5, -2.0), (2.0, 0.25)] {
        // The loops leave y=p and w=3p. The first array read depends
        // only on p, although the same element later depends on q.
        device.update_voltages(&[p, q]);
        assert_eq!(device.try_evaluate().unwrap(), [4.0 * (p + q) + p * p]);
        let mut slopes = [0.0; 2];
        device
            .try_stamp(&[p, q], |_, c, g| slopes[c] += g, |_, _| {})
            .unwrap();
        assert_eq!(slopes, [4.0 + 2.0 * p, 4.0]);
    }
}

#[test]
fn inverse_hyperbolic_gain_matches_dc_slope() {
    // p18, d18, p19 and d19 from the expression probes. The analytic
    // reference factors out the gain before taking any powers.
    for (op, sign, p) in [
        ("asinh", 1.0, 1.25_f64),
        ("asinh", 1.0, -1.25),
        ("acosh", -1.0, 1.25),
    ] {
        for scale in [10_f64, 1e154, 1.1e154, 1e200] {
            let x = p * scale;
            let value = if op == "asinh" { x.asinh() } else { x.acosh() };
            let first = (p * p + sign * scale.recip().powi(2)).sqrt().recip();
            let second = -p * first.powi(3);
            let third = (2.0 * p * p - sign * scale.recip().powi(2)) * first.powi(5);
            let expr = format!("{op}(V(a)*{scale:e})");
            for (rhs, expected, slope) in [
                (expr.clone(), value, first),
                (format!("ddx({expr},V(a))"), first, second),
                (format!("ddx(ddx({expr},V(a)),V(a))"), second, third),
            ] {
                let fixture = DeviceFixture::compile_per_statement(&format!(
                    "module dut(a,y); inout a,y; electrical a,y; analog I(y)<+{rhs}; endmodule"
                ));
                let mut device = fixture.device("X", &[1, 2]);
                let mut eval = |a| {
                    device.update_voltages(&[a, 0.0]);
                    device.try_evaluate().unwrap()[0]
                };
                let actual = eval(p);
                let delta = 1e-5;
                let difference = (eval(p + delta) - eval(p - delta)) / (2.0 * delta);
                let mut stamp = 0.0;
                device
                    .try_stamp(
                        &[p, 0.0],
                        |row, col, v| {
                            if (row, col) == (1, 0) {
                                stamp += v;
                            }
                        },
                        |_, _| {},
                    )
                    .unwrap();
                assert!(
                    (actual - expected).abs() < 1e-12,
                    "{rhs} at {p}, value {actual}, expected {expected}"
                );
                assert!(
                    (stamp - slope).abs() < 1e-12,
                    "{rhs} at {p}, slope {stamp}, expected {slope}"
                );
                assert!(
                    (stamp - difference).abs() < 1e-8,
                    "{rhs} at {p}, slope {stamp}, DC difference {difference}"
                );
            }
        }
    }
}

#[test]
fn inverse_hyperbolic_acosh_preserves_domain_and_boundary_checks() {
    let fixture = DeviceFixture::compile(
        "module dut(a); inout a; electrical a; analog I(a)<+ddx(acosh(V(a)),V(a)); endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    for a in [-2.0, 0.99, 1.0] {
        device.update_voltages(&[a]);
        assert!(device.try_evaluate().is_err(), "acosh derivative at {a}");
    }
    let a = 1.0 + f64::EPSILON;
    device.update_voltages(&[a]);
    let slope = device.try_evaluate().unwrap()[0];
    let expected = ((a - 1.0) * (a + 1.0)).sqrt().recip();
    assert!((slope / expected - 1.0).abs() < 1e-12);
}

#[test]
fn derivative_kinks_follow_verilog_ams_4_3_1() {
    // At equality use the second operand of min/max, and the negative arm of abs.
    for (expression, at, below, equal, above) in [
        ("min(V(p),1.0)", 1.0_f64, 1., 0., 0.),
        ("max(1.0,V(p))", 1., 0., 1., 1.),
        ("min(2.0*V(p)-1.0,V(p))", 1., 2., 1., 1.),
        ("max(V(p),2.0*V(p)-1.0)", 1., 1., 2., 2.),
        ("abs(V(p))", 0., -1., -1., 1.),
        ("abs(V(p))", -0., -1., -1., 1.),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module kink(p,q); inout p,q; electrical p,q;
             analog begin I(p)<+{expression}; I(q)<+ddx({expression},V(p)); end endmodule"
        ));
        let mut dev = fixture.device("X", &[1, 2]);
        for (v, slope) in [(at.next_down(), below), (at, equal), (at.next_up(), above)] {
            let bias = [v, 0.];
            dev.update_voltages(&bias);
            assert_eq!(dev.try_evaluate().unwrap()[1], slope, "{expression} at {v}");
            let mut dc = 0.;
            dev.try_stamp(
                &bias,
                |r, c, g| {
                    if (r, c) == (0, 0) {
                        dc += g
                    }
                },
                |_, _| {},
            )
            .unwrap();
            assert_eq!(dc, slope, "{expression} at {v}");
            let mut ac = 0.;
            dev.set_analysis_type(1);
            dev.try_stamp_small_signal_complex(&bias, 1e3, |r, c, g, _| {
                if (r, c) == (0, 0) {
                    ac += g
                }
            })
            .unwrap();
            assert_eq!(ac, slope, "{expression} at {v}");
            dev.set_analysis_type(0);
        }
    }
}

#[test]
fn extrema_values_and_derivatives_ignore_inactive_nan_and_infinite_slopes() {
    for (expression, p) in [
        ("max(V(p),sqrt(V(q)))", 1.0),
        ("max(sqrt(V(q)),V(p))", 1.0),
        ("min(V(p),sqrt(V(q)))", -1.0),
        ("min(sqrt(V(q)),V(p))", -1.0),
    ] {
        for (expression, expected) in [
            (expression.to_string(), p),
            (format!("ddx({expression},V(p))"), 1.0),
            (format!("ddx({expression},V(q))"), 0.0),
            (format!("ddx(ddx({expression},V(q)),V(q))"), 0.0),
        ] {
            let fixture = DeviceFixture::compile(&format!(
                "module extrema(p,q,n); inout p,q,n; electrical p,q,n; analog I(p,n)<+{expression}; endmodule"
            ));
            let mut device = fixture.device("X", &[1, 2, 0]);
            for q in [-1.0, 0.0] {
                device.update_voltages(&[p, q]);
                assert_eq!(
                    device.try_evaluate().unwrap()[0],
                    expected,
                    "{expression}, q={q}"
                );
            }
        }
    }
}

#[test]
fn signed_zero_in_authored_factors_survives_differentiation() {
    for (zero, values, apply) in [
        (
            "0.0*V(q)",
            [-2.0, 2.0],
            (|x: f64| 0.0 * x) as fn(f64) -> f64,
        ),
        ("0.0/V(q)", [-2.0, 2.0], |x| 0.0 / x),
        ("ceil(V(q))", [-0.25, 0.0_f64.next_down()], f64::ceil),
        ("0.0+V(q)", [-0.0, 0.0], |x| 0.0 + x),
        ("V(q)-(-0.0)", [-0.0, 0.0], |x| x - (-0.0)),
        ("pow(0.0*V(q),0.5)", [-2.0, 2.0], |x| (0.0 * x).powf(0.5)),
        ("pow(sqrt(0.0*V(q)),0.5)", [-2.0, 2.0], |x| {
            (0.0 * x).sqrt().powf(0.5)
        }),
    ] {
        for derivative in [false, true] {
            let expression = format!("V(p)*atan2({zero},-1.0)");
            let expression = if derivative {
                format!("ddx({expression},V(p))")
            } else {
                expression
            };
            let fixture = DeviceFixture::compile(&format!(
                "module signed_zero_factor(p,q,n); inout p,q,n; electrical p,q,n;
                 analog I(p,n)<+{expression}; endmodule"
            ));
            let mut device = fixture.device("X", &[1, 2, 0]);
            for q in values {
                let expected = apply(q).atan2(-1.0);
                device.update_voltages(&[1.0, q]);
                assert_eq!(
                    device.try_evaluate().unwrap()[0],
                    expected,
                    "{expression} at {q}"
                );
                if !derivative {
                    let mut slope = 0.0;
                    device
                        .try_stamp(
                            &[1.0, q],
                            |row, column, value| {
                                if row == 0 && column == 0 {
                                    slope += value;
                                }
                            },
                            |_, _| {},
                        )
                        .unwrap();
                    assert_eq!(slope, expected, "Jacobian of {expression} at {q}");
                    let step = 1e-5;
                    device.update_voltages(&[1.0 + step, q]);
                    let plus = device.try_evaluate().unwrap()[0];
                    device.update_voltages(&[1.0 - step, q]);
                    let minus = device.try_evaluate().unwrap()[0];
                    assert!((slope - (plus - minus) / (2.0 * step)).abs() < 1e-9);
                }
            }
        }
    }
}

#[test]
fn ddx_checked_value_can_be_the_only_native_helper() {
    let fixture = DeviceFixture::compile(
        "module derivative(p); inout p; electrical p; analog I(p)<+ddx(V(p),V(p)); endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    device.update_voltages(&[5.0]);
    assert_eq!(device.try_evaluate().unwrap(), vec![1.0]);
}

#[test]
fn ddx_requires_distinct_endpoints_only_for_its_direction() {
    use rspice_veriloga::{CompileError, VerilogACompiler};

    let compiler = VerilogACompiler::default();
    for (branch, axis) in [
        ("", "V(p,p)"),
        ("", "V(0,0)"),
        ("branch (p,p) self_br;", "V(self_br)"),
    ] {
        let source = format!(
            "module axis(p,q); inout p,q; electrical p,q;
             {branch} analog I(p)<+ddx(V(p),{axis}); endmodule"
        );
        for result in [
            compiler.compile_runtime(&source, None).map(|_| ()),
            compiler.compile_canonical_ir(&source).map(|_| ()),
        ] {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains("distinct nets"),
                "{axis}: {error}"
            );
            assert!(matches!(error, CompileError::Semantic(e) if e.span.start < e.span.end));
        }
    }
    for (axis, expected) in [
        ("V(p,0)", 1.0),
        ("V(0,p)", -1.0),
        ("V(p,q)", 0.5),
        ("V(q,p)", -0.5),
        ("V(pair)", 0.5),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module axis(p,q); inout p,q; electrical p,q; branch(p,q) pair;
             analog I(p)<+V(p,p)+ddx(ddx(V(p)*V(p),{axis}),V(p)); endmodule"
        ));
        let mut device = fixture.device("X", &[1, 1]);
        device.update_voltages(&[0.5]);
        assert_eq!(device.try_evaluate().unwrap()[0], 2.0 * expected, "{axis}");
    }
}

#[test]
fn ddx_preserves_domain_errors_only_on_executed_paths() {
    for (expression, valid) in [
        ("ddx(V(p)%V(q),V(p))", 1.0),
        ("ddx(ddx(V(p)%V(q),V(p)),V(p))", 0.0),
        ("ddx(a/b,V(p))", 0.0),
        ("min(ddx(0.0/V(q),V(p))+V(p),V(p))", 5.0),
        ("max(ddx(0.0/V(q),V(p))+V(p),V(p))", 5.0),
        ("(ddx(V(p)%V(q),V(p))>0 ? 1 : 0)", 1.0),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module derivative_domain(p,q,n); inout p,q,n; electrical p,q,n;
            integer a,b; analog begin a=V(p); b=V(q);
            I(p,n)<+(V(q)<0 ? 3 : {expression}); end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 2, 0]);
        for (denominator, expected) in [(-1.0, Some(3.0)), (0.0, None), (2.0, Some(valid))] {
            device.update_voltages(&[5.0, denominator]);
            let result = device.try_evaluate();
            if let Some(expected) = expected {
                assert_eq!(result.unwrap()[0], expected, "{expression}");
            } else {
                assert!(
                    result.is_err(),
                    "{expression} hid modulus/division by zero: {result:?}"
                );
            }
        }
    }
}

#[test]
fn integer_constants_and_defaults_agree_with_runtime_arithmetic() {
    for (expression, expected) in [
        ("5/2", 2.0),
        ("-5/2", -2.0),
        ("2147483647+1", -2147483648.0),
        ("2**31", -2147483648.0),
        ("2**-1", 0.0),
        ("(-1)**-3", -1.0),
        // RSpice retains the unsized positive literal in 33 signed bits.
        // Folding its first negation must not narrow the outer operation.
        ("-(-2147483648)", 2147483648.0),
        ("8.0+(1/2)", 8.0),
        ("1/2.0", 0.5),
        // The unsized divisor widens the addition before it can wrap
        // at four bits. A shift count is self-determined.
        ("(4'd15+4'd1)/2", 8.0),
        ("(4'd12>>2)/2", 1.0),
        ("(64'sd1+1)+2147483647", 2147483649.0),
        // Normalizing a nested select must keep the width and promotion
        // contributed by an unselected arm without evaluating that arm.
        ("(1 ? (1 ? 5 : 3) : 7)/2", 2.0),
        ("(1 ? (1 ? 5 : 3) : 1.0/0.0)/2", 2.5),
        ("(1 ? 1 : 64'sd0)+2147483647", 2147483648.0),
        ("(1 ? 40'sh7f_ffff_ffff : 40'sd0)+1", -549755813888.0),
        ("40'sh7fffffffff+1", -549755813888.0),
        ("(9007199254740992+1)>9007199254740992", 1.0),
    ] {
        for body in [
            format!("analog I(p,n)<+({expression});"),
            format!("parameter real result={expression}; analog I(p,n)<+result;"),
            format!("localparam real result={expression}; analog I(p,n)<+result;"),
        ] {
            let fixture = DeviceFixture::compile(&format!(
                "module constants(p,n); inout p,n; electrical p,n; {body} endmodule"
            ));
            let mut device = fixture.device("X", &[1, 0]);
            device.update_voltages(&[1.0]);
            assert_eq!(device.try_evaluate().unwrap()[0], expected, "{body}");
        }
    }
}

#[test]
fn integer_division_in_parameter_bounds_uses_the_effective_parameter_vector() {
    let fixture = DeviceFixture::compile(
        "module bounds(p,n); inout p,n; electrical p,n; parameter real value=2 from [0:limit/2]; parameter integer limit=5; analog I(p,n)<+value; endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    device.try_set_parameter("value", 2.25).unwrap();
    assert!(device.try_resolve_parameter_defaults().is_err());
    device.try_set_parameter("limit", 6.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
}

#[test]
fn integer_domain_failures_are_reported_only_for_taken_expressions() {
    for operator in ["/", "%"] {
        let fixture = DeviceFixture::compile(&format!(
            "module domains(p,n); inout p,n; electrical p,n; integer a,b; analog begin a=5; b=V(p,n); I(p,n)<+(V(p,n)<0 ? 3 : a {operator} b); end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        for (v, expected) in [
            (-1.0, Some(3.0)),
            (0.0, None),
            (2.0, Some(if operator == "/" { 2.0 } else { 1.0 })),
        ] {
            device.update_voltages(&[v]);
            let result = device.try_evaluate();
            if let Some(expected) = expected {
                assert_eq!(result.unwrap()[0], expected);
            } else {
                assert!(result.is_err(), "{operator} at {v}");
            }
        }
    }
}

#[test]
fn integer_arithmetic_keeps_its_type_inside_real_expressions() {
    for (operator, left, right, expected) in [
        ("/", 5.0, 2.0, 2.0),
        ("/", -5.0, 2.0, -2.0),
        ("/", 5.0, -2.0, -2.0),
        ("+", 2147483647.0, 1.0, -2147483648.0),
        ("-", -2147483648.0, 1.0, 2147483647.0),
        ("*", 2147483647.0, 2.0, -2.0),
        ("**", 2.0, 31.0, -2147483648.0),
        ("**", 2.0, -1.0, 0.0),
        ("**", -1.0, -3.0, -1.0),
        ("**", -1.0, -2.0, 1.0),
        ("%", -5.0, 2.0, -1.0),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module typed_arithmetic(p,q,n); inout p,q,n; electrical p,q,n; integer a,b; analog begin a=V(p,n); b=V(q,n); I(p,n)<+(a {operator} b)+0.25*V(p,n); end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 2, 0]);
        device.update_voltages(&[left, right]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            expected + 0.25 * left,
            "{left} {operator} {right}"
        );
        let mut slope = 0.0;
        device
            .try_stamp(
                &[left, right],
                |row, column, value| {
                    if row == 0 && column == 0 {
                        slope += value;
                    }
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(
            slope, 0.25,
            "integer arithmetic must not acquire a real tangent"
        );
    }
}

#[test]
fn dependent_integer_division_truncates_before_real_parameter_assignment() {
    let fixture = DeviceFixture::compile(
        "module typed_default(p,n); inout p,n; electrical p,n; parameter integer a=5,b=2; parameter real quotient=a/b; analog I(p,n)<+quotient*V(p,n); endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (numerator, expected) in [(5.0, 2.0), (-5.0, -2.0), (7.0, 3.0)] {
        device.try_set_parameter("a", numerator).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device.update_voltages(&[1.0]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected);
    }
}

#[test]
fn analog_function_parameters_are_typed_local_constants() {
    let fixture = DeviceFixture::compile_per_statement(
        "module function_params(p,q,r,s); inout p,q,r,s; electrical p,q,r,s;
         parameter real gain=3, k=99;
         analog function real f; input x; real x;
            parameter real k=gain, half=k/2;
            localparam integer step=1.6;
            begin f=x*half+step; end
         endfunction
         analog function real copy; input x; output y; real x,y;
            parameter real k=1;
            begin y=x+k; copy=y; end
         endfunction
         real out;
         analog begin I(p)<+f(V(p)); I(q)<+copy(V(p),out); I(r)<+out; I(s)<+k; end
         endmodule",
    );
    let mut device = fixture.device("X", &[1, 2, 3, 4]);
    for gain in [3.0, 5.0] {
        device.try_set_parameter("gain", gain).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        let bias = [2.0, 0., 0., 0.];
        device.update_voltages(&bias);
        assert_eq!(device.try_evaluate().unwrap(), [gain + 2.0, 3.0, 3.0, 99.0]);
        let (matrix, _) = support::collect_stamps(&mut device, &bias);
        assert_eq!(matrix[&(0, 0)], gain / 2.0);
        assert_eq!(matrix[&(1, 0)], 1.);
        assert_eq!(matrix[&(2, 0)], 1.);
    }
}

#[test]
fn analog_function_parameters_cannot_be_arguments_or_assignment_targets() {
    for (declaration, statement, detail) in [
        ("parameter real k=x;", "", "previously declared parameters"),
        ("parameter real k;", "", "requires a default"),
        ("localparam real k=1;", "k=2;", "read-only"),
        ("parameter real x=1, k=0;", "", "Duplicate declaration"),
    ] {
        let source = format!(
            "module bad(p); inout p; electrical p;
             analog function real f; input x; real x; {declaration}
             begin {statement} f=k+x; end endfunction
             analog I(p)<+f(1); endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(detail), "{source}: {error}");
    }
}

#[test]
fn analog_function_substitution_preserves_declared_real_types() {
    let fixture = DeviceFixture::compile_per_statement(
        r#"
module real_function(p);
inout p; electrical p;
integer i;
analog function real half;
    input x; real x;
    half=x/2;
endfunction
analog function real assigned;
    input x; integer x; real t;
    begin t=x; assigned=t/2; end
endfunction
analog function real initialized;
    input x; integer x; real t=x;
    initialized=t/2;
endfunction
analog function real promoted;
    input x; integer x;
    promoted=x;
endfunction
analog begin
    i=V(p);
    I(p)<+half(3);
    I(p)<+half(-3);
    I(p)<+half(3.0);
    I(p)<+half(3/2);
    I(p)<+half(i);
    I(p)<+assigned(i);
    I(p)<+initialized(i);
    I(p)<+promoted(V(p))/2;
    I(p)<+half(V(p));
end
endmodule
"#,
    );
    let mut device = fixture.device("X", &[1]);
    for v in [-3.0_f64, -2.5, 2.5, 3.0] {
        device.update_voltages(&[v]);
        let h = v.round() / 2.0;
        assert_eq!(
            device.try_evaluate().unwrap(),
            [1.5, -1.5, 1.5, 0.5, h, h, h, h, v / 2.0],
            "at {v}"
        );
        // Only the last contribution has a continuous input.
        let (matrix, _) = support::collect_stamps(&mut device, &[v]);
        assert_eq!(matrix[&(0, 0)], 0.5, "at {v}");
    }
}

#[test]
fn analog_function_calls_resolve_actuals_in_caller_and_free_names_in_definition() {
    for formal in ["x", "z"] {
        let fixture = DeviceFixture::compile(&format!(
            r#"
module function_scope(p,q,r);
inout p,q,r; electrical p,q,r;
parameter real x=5;
real result;
analog function real add_offset;
    input u; real u;
    add_offset=x+u;
endfunction
analog function real f;
    input {formal}; real {formal};
    f=add_offset({formal});
endfunction
analog function real copy_offset;
    input u; output y; real u,y;
    begin y=x+u; copy_offset=add_offset(u); end
endfunction
analog function real wrapper;
    input {formal}; output y; real {formal},y;
    wrapper=copy_offset({formal},y);
endfunction
analog begin
    I(p)<+f(V(p));
    I(q)<+wrapper(V(p),result);
    I(r)<+result;
end
endmodule
"#
        ));
        let mut device = fixture.device("X", &[1, 2, 3]);
        for v in [1.0, 2.0, 3.0] {
            let bias = [v, 0.0, 0.0];
            device.update_voltages(&bias);
            assert_eq!(
                device.try_evaluate().unwrap(),
                [5.0 + v; 3],
                "{formal} at {v}"
            );
            let (matrix, _) = support::collect_stamps(&mut device, &bias);
            for row in 0..3 {
                assert_eq!(matrix[&(row, 0)], 1.0, "{formal} at {v}, row {row}");
            }
        }
    }
}

#[test]
fn analog_function_cannot_capture_a_callers_block_local() {
    for (local, read) in [("x", "x"), ("x[0:1]", "x[0]")] {
        let source = format!(
            "module local_scope(p); inout p; electrical p;
             analog function real f; input u; real u; f={read}+u; endfunction
             analog begin : caller real {local}; {read}=V(p); I(p)<+f({read}); end endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Undeclared symbol: 'x'"), "{error}");
        let fixture = DeviceFixture::compile(
            &source
                .replace("analog function", "parameter real x=5; analog function")
                .replace("f=x[0]+u", "f=x+u"),
        );
        let mut device = fixture.device("X", &[1]);
        device.update_voltages(&[2.0]);
        assert_eq!(device.try_evaluate().unwrap(), [7.0]);
    }
}

#[test]
fn integer_loop_counters_keep_assignment_rounding_and_division_when_unrolled() {
    for (kind, body, gain, exit) in [
        ("integer", "for(i=0;i<4;i=i+1) s=s+i/2;", 2.0, 4.0),
        ("integer", "for(i=0;i<6;i=i+1) s=s+i/2;", 6.0, 6.0),
        ("integer", "for(i=0;i<N;i=i+1) s=s+i/2;", 6.0, 6.0),
        (
            "integer",
            "i=0; while(i<6) begin s=s+i/2; i=i+1; end",
            6.0,
            6.0,
        ),
        ("real", "for(i=0;i<6;i=i+1) s=s+i/2;", 7.5, 6.0),
        ("integer", "for(i=-2.5;i<0;i=i+1) s=s+i/2;", -2.0, 0.0),
        ("integer", "for(i=1;i/2<1.25;i=i+1) s=s+1;", 3.0, 4.0),
        ("integer", "for(i=0;i<4;i=i+1.6) s=s+1;", 2.0, 4.0),
        ("integer", "for(i=0;i<6;i=i+1+i/2) s=s+1;", 4.0, 7.0),
        (
            "integer",
            "for(i=0;i<3;i=i+0.1) begin s=s+1; i=i+1; end",
            3.0,
            3.0,
        ),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module counted(p); inout p; electrical p; parameter integer N=6;
             {kind} i; real s; analog begin s=0; {body} I(p)<+s*V(p); end endmodule"
        ));
        let mut device = fixture.device("X", &[1]);
        for v in [1.0, -2.0] {
            device.update_voltages(&[v]);
            assert_eq!(device.try_evaluate().unwrap(), [gain * v], "{kind} {body}");
            let (matrix, _) = support::collect_stamps(&mut device, &[v]);
            assert_eq!(matrix[&(0, 0)], gain, "{kind} {body}");
            fixture.observe(&mut device);
            assert_eq!(device.variable("i"), Some(exit), "{kind} {body}");
        }
    }
}

#[test]
fn integer_loop_rejects_a_proven_stall_after_assignment_rounding() {
    let source = "module stalled(p); inout p; electrical p; integer i; real s;
        analog begin s=0; for(i=0;i<3;i=i+0.1) s=s+1; I(p)<+s; end endmodule";
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("for-loop update leaves 'i' unchanged at 0"),
        "{error}"
    );
}

#[test]
fn integer_loop_update_that_becomes_dynamic_keeps_parameter_overrides() {
    let fixture = DeviceFixture::compile(
        "module stride_loop(p); inout p; electrical p;
         parameter integer stride=1; integer i; real s;
         analog begin s=0; for(i=0;i<6;i=i+(i==0 ? 1 : stride)) s=s+i/2;
         I(p)<+s; end endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    for (stride, sum, exit) in [(1.0, 6.0, 6.0), (2.0, 3.0, 7.0)] {
        device.try_set_parameter("stride", stride).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device.update_voltages(&[1.0]);
        assert_eq!(device.try_evaluate().unwrap(), [sum]);
        fixture.observe(&mut device);
        assert_eq!(device.variable("i"), Some(exit));
    }
}

#[test]
fn integer_function_initializers_snapshot_inputs_and_restore_block_scope() {
    let fixture = DeviceFixture::compile(
        r#"
module integer_scopes(p,n);
inout p,n; electrical p,n;
analog function real snapshot;
    input x; real x;
    integer saved=x;
    begin
        x=x+10.0;
        begin : inner integer saved=x; x=saved+0.25; end
        snapshot=saved+x;
    end
endfunction
analog I(p,n)<+snapshot(V(p,n));
endmodule
"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [-1.5_f64, 0.75, 2.5] {
        device.update_voltages(&[v]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            v.round() + (v + 10.0).round() + 0.25
        );
    }
}

#[test]
fn integer_conversion_failures_are_checked_and_untaken_writes_are_skipped() {
    let fixture = DeviceFixture::compile(
        "module checked_integer(p,n); inout p,n; electrical p,n; integer q; analog begin q=0; if(V(p,n)>0.0) q=V(p,n); I(p,n)<+q; end endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (v, fails) in [(1.5, false), (2147483647.5, true), (-2147483649.0, false)] {
        device.update_voltages(&[v]);
        assert_eq!(device.try_evaluate().is_err(), fails, "at {v}");
        if !fails {
            fixture.observe(&mut device);
            assert_eq!(
                device.variable("q"),
                Some(if v > 0.0 { v.round() } else { 0.0 })
            );
        }
    }
}

#[test]
fn nested_conditional_integer_array_writes_skip_invalid_conversions() {
    let fixture = DeviceFixture::compile(
        "module checked_array(p,n); inout p,n; electrical p,n; integer q[0:0],idx; analog begin idx=0; q[idx]=0; if(V(p,n)>0.0) begin if(V(p,n)<10.0) q[idx]=V(p,n); else q[idx]=3.0; end I(p,n)<+q[idx]; end endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (v, expected) in [(1.5, 2.0), (3e9, 3.0), (-3e9, 0.0), (2.5, 3.0)] {
        device.update_voltages(&[v]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected, "at {v}");
        fixture.observe(&mut device);
    }
}

#[test]
fn integer_assignments_round_values_and_drop_their_tangents() {
    let fixture = DeviceFixture::compile(
        "module integer_store(p,n); inout p,n; electrical p,n; integer rounded; real reported; analog begin rounded=V(p,n); reported=rounded+0.25*V(p,n); I(p,n)<+reported; end endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [-2.5_f64, -1.5, -0.5, -0.49, 0.49, 0.5, 1.25, 1.5, 2.5] {
        device.update_voltages(&[v]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            v.round() + 0.25 * v,
            "at {v}"
        );
        let mut slope = 0.0;
        device
            .try_stamp(
                &[v],
                |row, col, value| {
                    if row == 0 && col == 0 {
                        slope += value;
                    }
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(slope, 0.25, "at {v}");
        fixture.observe(&mut device);
        assert_eq!(device.variable("rounded"), Some(v.round()));
    }
}

#[test]
fn integer_array_assignments_convert_constant_and_runtime_indices() {
    for target in ["q[-1]", "q[index]"] {
        let fixture = DeviceFixture::compile(&format!(
            "module integer_array(p,n); inout p,n; electrical p,n; integer q[-1:1],index; analog begin index=-1; {target}=V(p,n); I(p,n)<+q[-1]; end endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        for v in [-1.5_f64, 0.75, 2.5] {
            device.update_voltages(&[v]);
            assert_eq!(
                device.try_evaluate().unwrap()[0],
                v.round(),
                "{target} at {v}"
            );
            let mut slope = 0.0;
            device
                .try_stamp(
                    &[v],
                    |row, col, value| {
                        if row == 0 && col == 0 {
                            slope += value;
                        }
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(slope, 0.0);
        }
    }
}

#[test]
fn integer_initializers_and_localparams_use_assignment_conversion() {
    let fixture = DeviceFixture::compile(
        "module integer_initializers(p,n); inout p,n; electrical p,n; localparam integer limit=2.5; integer startup=1.5; integer a[0:1]='{0.5,-0.5}; analog begin : scope integer local=V(p,n); I(p,n)<+startup+limit+a[0]-a[1]+local; end endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [-1.5_f64, 0.75, 2.5] {
        device.update_voltages(&[v]);
        assert_eq!(device.try_evaluate().unwrap()[0], 7.0 + v.round(), "at {v}");
    }
}

#[test]
fn integer_function_arguments_outputs_and_returns_convert_at_each_write() {
    let fixture = DeviceFixture::compile(
        r#"
module integer_function(p,n);
inout p,n; electrical p,n;
real out, result;
analog function real from_integer;
    input x; integer x;
    from_integer=x+0.25;
endfunction
analog function integer to_integer;
    input x; real x;
    to_integer=x;
endfunction
analog function real output_integer;
    input x; real x;
    output y; integer y;
    begin y=x; output_integer=y+0.125; end
endfunction
analog begin
    result=from_integer(V(p,n))+to_integer(V(p,n))+output_integer(V(p,n),out);
    I(p,n)<+result+out;
end
endmodule
"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [-1.5_f64, 0.75, 2.5] {
        device.update_voltages(&[v]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            4.0 * v.round() + 0.375,
            "at {v}"
        );
        let mut slope = 0.0;
        device
            .try_stamp(
                &[v],
                |row, col, value| {
                    if row == 0 && col == 0 {
                        slope += value;
                    }
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(slope, 0.0);
    }
}

#[test]
fn remainder_segments_agree_with_exact_binary_rational_division() {
    use num_bigint::BigUint;
    use num_traits::{Float, ToPrimitive};
    use rspice_veriloga_runtime::arithmetic::remainder_quotient;

    // Compare with integer division of the exact encoded operands. Include
    // the binade where an integer quotient no longer always fits in 53 bits.
    let mut bits = 0x3758_a77c_310f_4eb8_u64;
    for a in [f64::MIN_POSITIVE, 1.0, 1.7e200, f64::MAX] {
        for b in [0.1, f64::from_bits(3), 1e-60, 1e-16, 1e-17, 3.0] {
            for _ in 0..128 {
                bits = bits.wrapping_mul(6364136223846793005).wrapping_add(1);
                let b = f64::from_bits(b.to_bits() + (bits >> 43));
                let (m, e, _) = a.integer_decode();
                let (n, f, _) = b.integer_decode();
                let numerator = BigUint::from(m) << (e - f).max(0) as usize;
                let denominator = BigUint::from(n) << (f - e).max(0) as usize;
                let expected = (numerator / denominator).to_f64().unwrap();
                assert_eq!(remainder_quotient(a, b), expected, "{a} % {b}");
                assert_eq!(remainder_quotient(-a, b), -expected, "{a} % {b}");
                assert_eq!(remainder_quotient(a, -b), -expected, "{a} % {b}");
            }
        }
    }
}

#[test]
fn real_modulo_uses_the_evaluated_segment_at_rounded_division_boundaries() {
    let fixture = DeviceFixture::compile(
        "module rr(p,q,r); inout p,q,r; electrical p,q,r;
         analog begin
            I(p)<+1.0%V(p);
            I(q)<+ddx(-1.0%V(p),V(p));
            I(r)<+V(p)*(ddx(1.0%V(p),V(p)) < -9.5 ? 2.0:1.0);
         end endmodule",
    );
    let mut device = fixture.device("R", &[1, 2, 3]);
    for (v, quotient, branch) in [
        (0.1_f64.next_down(), 10., 2.),
        (0.1, 9., 1.),
        (0.1_f64.next_up(), 9., 1.),
        (-0.1, -9., 1.),
    ] {
        let bias = [v, 0.0, 0.0];
        device.update_voltages(&bias);
        let currents = device.try_evaluate().unwrap();
        assert_eq!(&currents[..3], &[1.0 % v, quotient, branch * v]);
        let mut dc = [0.; 3];
        let mut rhs = [0.; 3];
        device
            .try_stamp(
                &bias,
                |row, col, g| {
                    if col == 0 {
                        dc[row] += g;
                    }
                },
                |row, i| rhs[row] += i,
            )
            .unwrap();
        assert_eq!(dc, [-quotient, 0., branch]);
        assert!((rhs[0] + 1.0).abs() <= f64::EPSILON);
        assert_eq!(&rhs[1..], &[-quotient, 0.]);
        let mut ac = [0.; 3];
        device.set_analysis_type(1);
        device
            .try_stamp_small_signal_complex(&bias, 1e3, |row, col, g, _| {
                if col == 0 {
                    ac[row] += g;
                }
            })
            .unwrap();
        assert_eq!(ac, dc);
        device.set_analysis_type(0);
    }
}

#[test]
fn real_modulo_preserves_both_operand_jacobians() {
    for body in ["I(p,n)<+V(p,n)%V(m,n);", "r=V(p,n)%V(m,n); I(p,n)<+r;"] {
        let fixture = DeviceFixture::compile(&format!(
            "module remainder(p,n,m); inout p,n,m; electrical p,n,m; real r; analog begin {body} end endmodule"
        ));
        let mut device = fixture.device("R", &[1, 0, 2]);
        for a in [-10.0_f64, -1.25, 1.25, 10.0] {
            for b in [-3.75_f64, 3.75] {
                device.update_voltages(&[a, b]);
                assert_eq!(device.try_evaluate().unwrap()[0], a % b);
                let mut slopes = [0.0; 2];
                device
                    .try_stamp(
                        &[a, b],
                        |row, col, value| {
                            if row == 0 {
                                slopes[col] += value;
                            }
                        },
                        |_, _| {},
                    )
                    .unwrap();
                let expected = [1.0, -(a / b).trunc()];
                for axis in 0..2 {
                    assert_eq!(
                        slopes[axis], expected[axis],
                        "{body}, a={a}, b={b}, axis={axis}"
                    );
                    let mut plus = [a, b];
                    let mut minus = plus;
                    let step = 1.0e-5;
                    plus[axis] += step;
                    minus[axis] -= step;
                    let difference = (plus[0] % plus[1] - minus[0] % minus[1]) / (2.0 * step);
                    assert!((slopes[axis] - difference).abs() < 1.0e-9);
                }
            }
        }
    }
}

#[test]
fn real_modulo_nested_ddx_and_readback_preserve_piecewise_slopes() {
    for (left, right, left_scale, right_scale) in [
        (
            "10.0+V(p,n)*V(p,n)*V(p,n)",
            "2.0+V(p,n)*V(p,n)*V(p,n)",
            1.0,
            1.0,
        ),
        ("10.0", "2.0+V(p,n)*V(p,n)*V(p,n)", 0.0, 1.0),
        ("10.0+V(p,n)*V(p,n)*V(p,n)", "2.0", 1.0, 0.0),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module remainder_ddx(p,n); inout p,n; electrical p,n; real a,b,r,d1,d2,d3; analog begin a={left}; b={right}; r=a%b; d1=ddx(r,V(p,n)); d2=ddx(d1,V(p,n)); d3=ddx(d2,V(p,n)); I(p,n)<+d2; end endmodule"
        ));
        let mut device = fixture.device("R", &[1, 0]);
        for v in [-0.75_f64, 0.5, 1.25] {
            let a = 10.0 + left_scale * v.powi(3);
            let b = 2.0 + right_scale * v.powi(3);
            let scale = left_scale - (a / b).trunc() * right_scale;
            device.update_voltages(&[v]);
            assert!((device.try_evaluate().unwrap()[0] - scale * 6.0 * v).abs() < 1.0e-10);
            let mut slope = 0.0;
            device
                .try_stamp(
                    &[v],
                    |row, col, value| {
                        if row == 0 && col == 0 {
                            slope += value;
                        }
                    },
                    |_, _| {},
                )
                .unwrap();
            assert!(
                (slope - scale * 6.0).abs() < 1.0e-10,
                "{left} % {right} at {v}: {slope}"
            );
            fixture.observe(&mut device);
            for (name, expected) in [
                ("r", a % b),
                ("d1", scale * 3.0 * v * v),
                ("d2", scale * 6.0 * v),
                ("d3", scale * 6.0),
            ] {
                let actual = device.variable(name).unwrap();
                assert!(
                    (actual - expected).abs() < 1.0e-10,
                    "{name} at {v}: {actual} != {expected}"
                );
            }
        }
    }
}

#[test]
fn real_modulo_reactive_jacobian_preserves_both_operands() {
    let fixture = DeviceFixture::compile(
        "module reactive_remainder(p,n,m); inout p,n,m; electrical p,n,m; analog I(p,n)<+ddt(V(p,n)%V(m,n)); endmodule",
    );
    let mut device = fixture.device("R", &[1, 0, 2]);
    device.try_set_analysis_type(1).unwrap();
    for (a, b) in [(-10.0_f64, 3.75_f64), (10.0, -3.75), (1.25, 3.75)] {
        let mut slopes = [0.0; 2];
        device
            .try_stamp_reactive(&[a, b], |row, col, value| {
                if row == 0 {
                    slopes[col] += value;
                }
            })
            .unwrap();
        assert_eq!(slopes, [1.0, -(a / b).trunc()]);
    }
}

#[test]
fn real_modulo_constant_divisor_keeps_finite_slope_when_quotient_overflows() {
    let fixture = DeviceFixture::compile(
        "module tiny_divisor(p,n); inout p,n; electrical p,n; parameter real b=1.0e-300; analog I(p,n)<+V(p,n)%b; endmodule",
    );
    let mut device = fixture.device("R", &[1, 0]);
    let mut slope = 0.0;
    device
        .try_stamp(
            &[1.0e300],
            |row, col, value| {
                if row == 0 && col == 0 {
                    slope += value;
                }
            },
            |_, _| {},
        )
        .unwrap();
    assert_eq!(slope, 1.0);
}

#[test]
fn real_modulo_zero_divisor_reports_an_evaluation_error() {
    for numerator in ["V(p,n)", "0.0"] {
        let fixture = DeviceFixture::compile(&format!(
            "module zero_divisor(p,n); inout p,n; electrical p,n; parameter real b=0.0; analog I(p,n)<+{numerator}%b; endmodule"
        ));
        let mut device = fixture.device("R", &[1, 0]);
        device.update_voltages(&[1.0]);
        assert!(device.try_evaluate().is_err(), "{numerator} % 0 must fail");
    }
}

fn evaluate(device: &mut VerilogADevice) -> f64 {
    device.update_voltages(&[0.0]);
    device.try_evaluate().expect("evaluation succeeds")[0]
}

#[test]
fn tiny_nonzero_reals_use_exact_equality_and_truth_rules() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module exact_real_semantics(p, n);
    inout p, n;
    electrical p, n;
    parameter real eps = 1.0e-16;
    analog I(p, n) <+ ((eps == 0.0) ? 1.0 : 0.0) + (eps ? 10.0 : 0.0);
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device).to_bits(), 10.0_f64.to_bits());
}

#[test]
fn positive_and_negative_zero_are_false_and_equal() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module signed_zero_semantics(p, n);
    inout p, n;
    electrical p, n;
    parameter real value = -0.0;
    analog I(p, n) <+ (value ? 100.0 : 1.0)
                       + ((value == 0.0) ? 10.0 : 0.0)
                       + ((value != 0.0) ? 1000.0 : 0.0);
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device).to_bits(), 11.0_f64.to_bits());
}

#[test]
fn operator_chains_preserve_floating_point_association() {
    let chain = " + 1.0e16 + 1.0 - 1.0e16".repeat(16);
    let model = DeviceFixture::compile(&format!(
        "module operator_association(p, n);\n\
         inout p, n; electrical p, n;\n\
         analog I(p, n) <+ V(p, n){chain};\nendmodule\n"
    ));
    let mut device = model.device("A1", &[1, 0]);

    // Each authored left-associated group loses the unit before subtraction.
    // Reassociating constants across the chain would produce sixteen instead.
    assert_eq!(evaluate(&mut device).to_bits(), 0.0_f64.to_bits());
}

#[test]
fn operator_materialization_preserves_left_to_right_function_effects() {
    let model = DeviceFixture::compile(
        r#"
module operator_effects(p, n);
    inout p, n;
    electrical p, n;
    integer count;
    analog function integer bump;
        inout counter;
        integer counter;
        begin
            counter = counter + 1;
            bump = counter;
        end
    endfunction
    analog begin
        count = 0;
        I(p, n) <+ bump(count) - bump(count);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(evaluate(&mut device).to_bits(), (-1.0_f64).to_bits());
}

/// Stamp `vx(o, s)` with node `o` at row 0, `s` at row 1 and the branch
/// current, when there is one, at row 2.
fn stamp_source_rows(
    fixture: &DeviceFixture,
    parameters: &[(&str, f64)],
) -> ([[f64; 3]; 3], [f64; 3]) {
    let mut device = fixture.device("X1", &[1, 2]);
    device.set_branch_current_indices(&[3][..device.num_branch_unknowns()]);
    for (name, value) in parameters {
        assert!(device.set_parameter(name, *value), "{name}");
    }
    device.try_resolve_parameter_defaults().unwrap();
    let mut matrix = [[0.0; 3]; 3];
    let mut rhs = [0.0; 3];
    device
        .try_stamp(
            &[5.0, 5.0, 0.0],
            |row, column, value| matrix[row][column] += value,
            |row, value| rhs[row] += value,
        )
        .unwrap();
    (matrix, rhs)
}

/// A conditional the source writes inside a potential contribution is part of
/// its value: the statement still executes, so the branch is a source whichever
/// arm is taken, and an arm of zero is an ideal zero-volt source. Only a guard
/// on the statement itself can leave the branch open.
#[test]
fn a_conditional_value_never_opens_its_potential_branch() {
    let source = |body: &str| {
        format!(
            "module vx(o, s); inout o, s; electrical o, s;
            parameter real k = 0; parameter integer en = 1;
            analog begin {body} end endmodule"
        )
    };
    let closed = |value: f64| {
        (
            [[0.0, 0.0, 1.0], [0.0; 3], [1.0, 0.0, 0.0]],
            [0.0, 0.0, value],
        )
    };
    let open = ([[0.0; 3], [0.0; 3], [0.0, 0.0, 1.0]], [0.0; 3]);
    for (body, guarded) in [
        ("V(o) <+ (k > 1) ? 2.0 : 0.0;", false),
        ("V(o) <+ (k > 1) ? 0.0 : 2.0;", false),
        ("if (k > 1) V(o) <+ 2.0; else V(o) <+ 0.0;", true),
        ("if (en) V(o) <+ (k > 1) ? 2.0 : 0.0;", true),
    ] {
        let fixture = DeviceFixture::compile(&source(body));
        assert_eq!(fixture.branch_sources.len(), 1, "{body}");
        assert_eq!(
            fixture.stamp_programs[0].static_condition.is_some(),
            guarded,
            "{body}"
        );
        for (k, en) in [(0.5, 1.0), (2.0, 1.0), (0.5, 0.0), (2.0, 0.0)] {
            let high = if body.contains("? 0.0 : 2.0") {
                0.0
            } else {
                2.0
            };
            let low = 2.0 - high;
            let value = if k > 1.0 { high } else { low };
            let expected = if body.starts_with("if (en)") && en == 0.0 {
                open
            } else {
                closed(value)
            };
            assert_eq!(
                stamp_source_rows(&fixture, &[("k", k), ("en", en)]),
                expected,
                "{body}; k={k}, en={en}"
            );
        }
    }

    // The contrast: a guard on the statement does open the branch.
    let fixture = DeviceFixture::compile(&source("if (k > 1) V(o) <+ 2.0;"));
    assert_eq!(stamp_source_rows(&fixture, &[("k", 0.5)]), open);
    assert_eq!(stamp_source_rows(&fixture, &[("k", 2.0)]), closed(2.0));

    // Nor is a condition read at run time: at V(s) = 5 V this is a 0 V source.
    let fixture = DeviceFixture::compile(&source("V(o) <+ (V(s) > 10) ? 2.0 : 0.0*V(s);"));
    assert!(fixture.stamp_programs[0].static_condition.is_none());
    assert_eq!(stamp_source_rows(&fixture, &[]), closed(0.0));

    // A conditional flow contribution stays a flow source with no branch.
    let fixture = DeviceFixture::compile(&source("I(o, s) <+ (k > 1) ? V(o, s) : 0.0;"));
    assert!(fixture.branch_sources.is_empty());
    assert!(fixture.stamp_programs[0].static_condition.is_none());
    for k in [0.5, 2.0] {
        let g = if k > 1.0 { 1.0 } else { 0.0 };
        let (matrix, _) = stamp_source_rows(&fixture, &[("k", k)]);
        assert_eq!(matrix, [[g, -g, 0.0], [-g, g, 0.0], [0.0; 3]], "k={k}");
    }
}

/// A string literal, a string parameter and a string variable compare by
/// their text in every combination, in `==`, `!=`, `?:`, `if` and `case`.
#[test]
fn strings_compare_by_their_text() {
    let fixture = DeviceFixture::compile(
        r#"`include "disciplines.vams"
module strings(p,n);
inout p,n; electrical p,n;
parameter string mode = "fast";
string s, t;
real x, y;
analog begin
  s = "fast";
  t = mode;
  if (V(p,n) > 0.5) s = "slow";
  x = (s == mode) + 2 * (t == "fast") + 4 * (s != "slow") + 8 * (mode == "fast")
      + 16 * (s == t) + 32 * ((s == "fast") ? 1 : 0) + 64 * ("fast" == mode);
  if (t != s) x = x + 128;
  case (s)
    "slow": y = 1;
    mode: y = 2;
    default: y = 3;
  endcase
  I(p,n) <+ x + 1000 * y;
end
endmodule"#,
    );
    let mut device = fixture.device("STRINGS", &[1, 0]);
    // "fast": every comparison holds but `t != s`; "slow": only those of
    // `t` and `mode` with "fast", and `t != s`.
    for (voltage, expected) in [
        (0.0, 127.0 + 2000.0),
        (1.0, 2.0 + 8.0 + 64.0 + 128.0 + 1000.0),
    ] {
        device.update_voltages(&[voltage]);
        assert_eq!(
            device.try_evaluate().unwrap(),
            vec![expected],
            "V = {voltage}"
        );
    }
}

/// Strings are ordered by nothing: `<` and the like are refused, as is a
/// string compared with a number.
#[test]
fn strings_compare_only_for_equality_and_only_with_strings() {
    for comparison in ["s < \"b\"", "s == 1", "2 != s", "s + \"b\" == s"] {
        let source = format!(
            "module strings(p,n); inout p,n; electrical p,n; string s; real x;\n\
             analog begin s = \"a\"; x = {comparison}; I(p,n) <+ x; end endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile(&source)
            .map(|_| ())
            .expect_err(comparison);
        assert!(
            error.to_string().contains("string"),
            "{comparison}: {error}"
        );
    }
}

#[test]
fn analog_conversions_use_integer_and_real_results_and_zero_tangents() {
    for (expression, expected) in [
        ("$rtoi(2.8)", 2.),
        ("$rtoi(-2.8)", -2.),
        ("$rtoi(-2.8)/3", 0.),
        ("$itor(3)/2", 1.5),
        ("$itor(-3)/2", -1.5),
        ("$itor(2.5)", 3.),
        ("$clog2(0)", 0.),
        ("$clog2(1)", 0.),
        ("$clog2(8)", 3.),
        ("$clog2(9)", 4.),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module convert(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        device.update_voltages(&[1.]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected, "{expression}");
    }
    let fixture = DeviceFixture::compile(
        "module convert(p,n); inout p,n; electrical p,n;
         parameter real gain=2.8; localparam integer initial_value=$rtoi(gain);
         analog function real half; input a; integer a; begin half=$itor(a)/2; end endfunction
         integer raw,rounded; real result;
         analog begin
           raw=$rtoi(V(p,n)); rounded=V(p,n);
           result=half(raw)+100*$clog2(raw)+10000*initial_value;
           I(p,n)<+result;
         end endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [
        0.2_f64,
        1.2,
        2.8,
        -2.8,
        8.1,
        9.1,
        2147483647.1,
        -2147483648.1,
    ] {
        let raw = v.trunc() as i32;
        let clog2 = 32 - (raw as u32).saturating_sub(1).leading_zeros();
        let expected = f64::from(raw) / 2.0 + 100.0 * f64::from(clog2) + 20000.0;
        device.update_voltages(&[v]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected, "{v}");
        let mut slope = 0.;
        device
            .try_stamp(
                &[v],
                |row, col, value| {
                    if (row, col) == (0, 0) {
                        slope += value;
                    }
                },
                |_, _| {},
            )
            .unwrap();
        assert_eq!(slope, 0., "{v}");
        fixture.observe(&mut device);
        assert_eq!(device.variable("rounded"), Some(v.round()));
    }
}

#[test]
fn analog_conversions_validate_arity_domain_and_truncated_range() {
    for expression in [
        "$rtoi(1,2)",
        "$itor(1,2)",
        "$clog2(1,2)",
        "$clog2(V(p,n))",
        "$clog2(1.5)",
    ] {
        let source = format!(
            "module invalid(p,n); inout p,n; electrical p,n; analog I(p,n)<+{expression}; endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile(&source)
            .map(|_| ())
            .expect_err("invalid conversion")
            .to_string();
        assert!(
            error.contains(expression.split('(').next().unwrap()),
            "{expression}: {error}"
        );
    }
    let fixture = DeviceFixture::compile(
        "module convert(p,n); inout p,n; electrical p,n; analog I(p,n)<+$rtoi(V(p,n)); endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    for v in [2147483647.8_f64, -2147483648.8] {
        device.update_voltages(&[v]);
        assert_eq!(device.try_evaluate().unwrap()[0], v.trunc());
    }
    for v in [2147483648., -2147483649., f64::INFINITY, f64::NAN] {
        device.update_voltages(&[v]);
        assert!(device.try_evaluate().is_err(), "{v}");
    }
}

#[test]
fn analog_conversions_diagnose_nonstandard_round_without_shadowing_user_functions() {
    for body in [
        "parameter real q=round(2.8); analog I(p)<+q;",
        "real q=round(2.8); analog I(p)<+q;",
        "analog I(p)<+round(V(p));",
    ] {
        let source = format!("module m(p); inout p; electrical p; {body} endmodule");
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile(&source)
            .map(|_| ())
            .expect_err("nonstandard round")
            .to_string();
        assert!(
            error.contains("round()") && error.contains("$rtoi"),
            "{error}"
        );
    }
    let fixture = DeviceFixture::compile(
        "module m(p); inout p; electrical p; analog function real round; input a; real a; begin round=a+5.0; end endfunction analog I(p)<+round(V(p)); endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    device.update_voltages(&[2.8]);
    assert_eq!(device.try_evaluate().unwrap()[0], 7.8);
}

#[test]
fn analog_conversions_reflect_parameter_changes_without_recompiling() {
    let fixture = DeviceFixture::compile(
        "module m(p); inout p; electrical p;
         parameter integer N=8; parameter real R=-2.8;
         localparam integer W=$clog2(N); localparam integer T=$rtoi(R);
         analog I(p)<+1000*$clog2(N)+100*W+10*T+$itor(T)/2;
         endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    for (n, r, expected) in [(8., -2.8, 3279.), (9., 2.8, 4421.), (0., 0., 0.)] {
        device.try_set_parameter("N", n).unwrap();
        device.try_set_parameter("R", r).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device.try_begin_analysis(0).unwrap();
        device.update_voltages(&[1.]);
        assert_eq!(device.try_evaluate().unwrap()[0], expected, "N={n} R={r}");
    }
}

#[test]
fn analog_conversion_defaults_refuse_invalid_operations_before_digital_folding() {
    for (expression, hint) in [
        ("$rtoi(2147483648.1)", "$rtoi"),
        ("$rtoi(-2147483649.0)", "$rtoi"),
        ("$itor(2147483648.0)", "$itor"),
        ("(1.0 === 1.0)", "== or !="),
        ("(1.0 !== 1.0)", "== or !="),
    ] {
        let source = format!(
            "module m(p); inout p; electrical p;
            parameter real q={expression}; analog I(p)<+q; endmodule"
        );
        let error = rspice_veriloga::VerilogACompiler::default()
            .compile(&source)
            .map(|_| ())
            .expect_err(expression)
            .to_string();
        assert!(error.contains(hint), "{expression}: {error}");
    }
}
