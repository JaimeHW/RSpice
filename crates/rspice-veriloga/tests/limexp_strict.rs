//! Newton limiting and the physical equation at convergence.

mod support;

use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::vm::VerilogAEvaluationMode as Mode;
use rspice_veriloga::{CompilerOptions, LimexpMode, VerilogACompiler};
use support::DeviceFixture;

fn model(mode: LimexpMode, expression: &str) -> DeviceFixture {
    DeviceFixture::compile_with(
        &format!("module diode(p); inout p; electrical p; analog I(p)<+ {expression}; endmodule"),
        CompilerOptions {
            limexp: mode,
            ..Default::default()
        },
    )
}

fn stamp(d: &mut VerilogADevice, x: f64, mode: Mode) -> (f64, f64) {
    let (mut slope, mut rhs) = (0.0, 0.0);
    d.try_stamp_with_mode(&[x], |_, _, v| slope += v, |_, v| rhs += v, mode)
        .unwrap();
    (slope * x - rhs, slope)
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-10 * expected.abs(),
        "{actual:e} expected {expected:e}"
    );
}

#[test]
fn physical_value_and_ac_slope_match_the_selected_equation() {
    for mode in [LimexpMode::Strict, LimexpMode::Legacy] {
        let m = model(mode, "limexp(V(p))");
        assert_eq!(m.canonical_ir.metadata.limexp_mode(), mode);
        for x in [79.0_f64, 80.0, 81.0, 90.0, -130.0, -1000.0] {
            let mut d = m.device("D", &[1]);
            d.begin_initial_junction_limiting();
            let (value, slope) = if mode == LimexpMode::Legacy && x > 80.0 {
                ((x - 79.0) * 80.0_f64.exp(), 80.0_f64.exp())
            } else {
                (x.exp(), x.exp())
            };
            let mut stamped = stamp(&mut d, x, Mode::NewtonLimited);
            for _ in 0..10 {
                if d.limiter_converged() {
                    break;
                }
                stamped = stamp(&mut d, x, Mode::NewtonLimited);
            }
            assert!(d.limiter_converged());
            close(stamped.0, value);
            close(stamped.1, slope);
            close(stamp(&mut d, x, Mode::SmallSignal).1, slope);
        }
    }
}

#[test]
fn newton_limits_the_tangent_until_the_proposal_is_reached() {
    let m = model(LimexpMode::Strict, "limexp(V(p))");
    let mut d = m.device("D", &[1]);
    let mut other = m.device("D2", &[1]);
    for knee in [16.0_f64, 32.0, 48.0, 64.0, 80.0, 90.0] {
        let (current, slope) = stamp(&mut d, 90.0, Mode::NewtonLimited);
        close(slope, knee.exp());
        close(current, slope * (1.0 + 90.0 - knee));
        assert_eq!(d.limiter_converged(), knee == 90.0);
        for mode in [Mode::StaticProbe, Mode::SmallSignal, Mode::StaticDaeProbe] {
            close(stamp(&mut d, 91.0, mode).1, 91.0_f64.exp());
            assert_eq!(d.limiter_converged(), knee == 90.0);
        }
    }
    close(
        stamp(&mut other, 1000.0, Mode::NewtonLimited).1,
        16.0_f64.exp(),
    );
    assert!(!other.limiter_converged());
    close(stamp(&mut other, 3.0, Mode::NewtonLimited).0, 3.0_f64.exp());
    assert!(other.limiter_converged());
}

#[test]
fn assigned_ddt_reactive_replay_preserves_newton_limiting() {
    let fixture = DeviceFixture::compile_with(
        "module diode(p); inout p; electrical p; real x;
         analog begin x=ddt(3*V(p)); I(p)<+x; I(p)<+limexp(V(p)); end endmodule",
        CompilerOptions::for_external_source(),
    );
    let mut d = fixture.device("D", &[1]);
    for knee in [16.0_f64, 32.0, 48.0, 64.0, 80.0, 90.0] {
        close(stamp(&mut d, 90.0, Mode::NewtonLimited).1, knee.exp());
        let mut charge = 0.0;
        d.try_stamp_reactive(&[90.0], |_, _, c| charge += c)
            .unwrap();
        close(charge, 3.0);
        assert_eq!(d.limiter_converged(), knee == 90.0);
    }
}

#[test]
fn two_calls_advance_independently_and_an_accepted_checkpoint_restarts_them() {
    let m = model(LimexpMode::Strict, "limexp(V(p)) - limexp(-V(p))");
    let mut d = m.device("D", &[1]);
    d.set_analysis_type(2);
    close(
        stamp(&mut d, -8.0, Mode::NewtonLimited).1,
        8.0_f64.exp() + (-8.0_f64).exp(),
    );
    d.try_advance_state().unwrap();
    let saved = d.checkpoint_state().unwrap();
    close(stamp(&mut d, -90.0, Mode::NewtonLimited).1, 24.0_f64.exp());
    d.validate_checkpoint_state(&saved).unwrap();
    d.apply_validated_checkpoint_state(&saved);
    close(stamp(&mut d, -90.0, Mode::NewtonLimited).1, 24.0_f64.exp());
    close(stamp(&mut d, 90.0, Mode::NewtonLimited).1, 16.0_f64.exp());
    assert!(!d.limiter_converged());
}

#[test]
fn an_unrepresentable_final_exponential_does_not_converge() {
    let mut d = model(LimexpMode::Strict, "1.0e-20*limexp(V(p))").device("D", &[1]);
    for _ in 0..50 {
        if let Err(error) =
            d.try_stamp_with_mode(&[710.0], |_, _, _| {}, |_, _| {}, Mode::NewtonLimited)
        {
            assert!(
                matches!(error, rspice_veriloga::vm::VmError::InvalidNumericResult(_)),
                "{error}"
            );
            return;
        }
        assert!(!d.limiter_converged(), "a clipped result was accepted");
    }
    panic!("expected a numeric diagnostic for exp(710)");
}

#[test]
fn a_representable_large_value_converges_before_overflow() {
    let mut d = model(LimexpMode::Strict, "limexp(V(p))").device("D", &[1]);
    d.update_voltages(&[709.0]);
    for _ in 0..50 {
        let current = d.try_evaluate_with_mode(Mode::NewtonLimited).unwrap()[0];
        assert!(current.is_finite());
        if d.limiter_converged() {
            close(current, 709.0_f64.exp());
            return;
        }
    }
    panic!("exp(709) is representable");
}

#[test]
fn a_disabled_junction_does_not_publish_its_undefined_proposal() {
    let source = "module optional(p); inout p; electrical p;
        parameter real enable=0.0; real y;
        analog begin
            if (enable>0.0) y=limexp(V(p)/enable);
            else y=2.0;
            I(p)<+y;
            if (enable>0.0) I(p)<+V(p);
        end endmodule";
    let m = DeviceFixture::compile_with(
        source,
        CompilerOptions {
            limexp: LimexpMode::Strict,
            ..Default::default()
        },
    );
    let mut d = m.device("disabled", &[1]);
    for bias in [0.0, 1.0] {
        assert_eq!(stamp(&mut d, bias, Mode::NewtonLimited), (2.0, 0.0));
        assert!(d.limiter_converged());
    }
}

#[test]
fn a_specialized_child_keeps_its_parents_limexp_equation() {
    let source = "module junction(p); inout p; electrical p;
        parameter string kind=\"off\";
        analog if (kind==\"on\") I(p)<+limexp(V(p));
        endmodule
        module parent(p); inout p; electrical p;
        junction #(.kind(\"on\")) j(p); endmodule";
    for limexp in [LimexpMode::Strict, LimexpMode::Legacy] {
        let report = VerilogACompiler::new(CompilerOptions {
            limexp,
            ..Default::default()
        })
        .compile_runtime(source, Some("parent"))
        .unwrap();
        let mut d = DeviceFixture {
            model: report.model,
            canonical_ir: report.canonical_ir,
        }
        .device("P", &[1]);
        let slope = stamp(&mut d, 90.0, Mode::NewtonLimited).1;
        let strict = limexp == LimexpMode::Strict;
        close(
            slope,
            if strict {
                16.0_f64.exp()
            } else {
                80.0_f64.exp()
            },
        );
        assert_eq!(d.limiter_converged(), !strict);
        close(
            stamp(&mut d, 90.0, Mode::SmallSignal).1,
            if strict {
                90.0_f64.exp()
            } else {
                80.0_f64.exp()
            },
        );
    }
}

#[test]
fn strict_limexp_cannot_be_folded_into_parameter_setup() {
    let compiler = VerilogACompiler::new(CompilerOptions::for_external_source());
    for declaration in [
        "parameter real q=limexp(81.0);",
        "parameter real q=1.0+limexp(p);",
        "localparam real q=limexp(p);",
        "parameter real q=exp(p) from [0:limexp(p)];",
        "parameter real q=exp(p) from [limexp(p):inf);",
        "parameter real q=0.0 exclude limexp(p);",
        "analog begin : calc localparam real q=limexp(p); I(x)<+q; end",
    ] {
        let source = format!(
            "module d(x); inout x; electrical x; parameter real p=81;
             {declaration} analog I(x)<+V(x); endmodule"
        );
        let error = compiler
            .compile_runtime(&source, None)
            .expect_err(declaration);
        assert!(
            error
                .to_string()
                .contains("limexp requires analog iteration"),
            "{declaration} gave {error}"
        );
    }
}

#[test]
fn legacy_limexp_parameter_defaults_retain_the_linear_tail() {
    let m = DeviceFixture::compile_with(
        "module d(x); inout x; electrical x; parameter real p=81;
         parameter real q=limexp(p) from [0:limexp(p)]; analog I(x)<+q*V(x); endmodule",
        CompilerOptions {
            limexp: LimexpMode::Legacy,
            ..Default::default()
        },
    );
    let mut d = m.device("D", &[1]);
    close(
        stamp(&mut d, 1.0, Mode::SmallSignal).1,
        2.0 * 80.0_f64.exp(),
    );
}

#[test]
fn a_stateful_limexp_must_be_visited_every_iteration() {
    let compiler = VerilogACompiler::new(CompilerOptions {
        limexp: LimexpMode::Strict,
        ..Default::default()
    });
    let error = compiler
        .compile_runtime(
            "module d(p); inout p; electrical p; analog if (V(p)>0.0) I(p)<+limexp(V(p)); endmodule",
            None,
        )
        .expect_err("dynamic guard");
    assert!(error.to_string().contains("limexp"), "{error}");
}
