//! Small two-terminal models run against the actual generated-device ABI.
use super::{generated_parts, indent, runtime_host};
use std::fmt::Write;

#[path = "../support/derivative_cases.rs"]
mod derivative_cases;

#[test]
fn shared_derivative_cases() {
    let mut devices = Vec::new();
    let mut main = String::new();
    for (name, body, x, value, gain) in derivative_cases::cases() {
        devices.push((name, body));
        writeln!(main, "check_stamp!({name},{x:?},{value:?},{gain:?});").unwrap();
    }
    runtime_host::run_both("shared-derivatives", &host(&devices, &main));
}

fn host(devices: &[(&str, &str)], main: &str) -> String {
    host_with_module("module dut", devices, main)
}

fn host_with_module(declaration: &str, devices: &[(&str, &str)], main: &str) -> String {
    let mut code = include_str!("regression_host.rs").to_owned();
    for &(name, body) in devices {
        let source = format!("{declaration} (x,y); inout x,y; electrical x,y; {body} endmodule");
        let (state, stamp, noise) = generated_parts(&source, name);
        writeln!(
            code,
            "mod {name} {{ pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} \
             pub mod noise {{\n{}\n}} pub use state::Instance; }}",
            indent(&state),
            indent(&stamp),
            indent(&noise)
        )
        .unwrap();
    }
    writeln!(code, "fn main() {{\n{main}\n}}").unwrap();
    code
}

#[test]
fn escaped_model_name_is_data_in_parameter_diagnostics() {
    let code = host_with_module(
        r"module \dut{x}$",
        &[
            ("bare", "analog I(y)<+2.0*V(x);"),
            ("card", "parameter real g=2.0; analog I(y)<+g*V(x);"),
        ],
        r#"
        let message = "unknown parameter 'bad' for generated Verilog-A model 'dut{x}$'";
        let mut bare = bare::Instance::new(&[1, 2]);
        let mut card = card::Instance::new(&[1, 2]);
        assert_eq!(bare.set_parameter("bad", 1.0).unwrap_err(), message);
        assert_eq!(card.set_parameter("bad", 1.0).unwrap_err(), message);
        check_stamp!(bare, 1.0, 2.0, 2.0);
        check_stamp!(card, 1.0, 2.0, 2.0);
        "#,
    );
    runtime_host::run_both("escaped-parameter-model", &code);
}

#[test]
fn accurate_small_changes_reach_rust_defaults_and_live_stamps() {
    let code = host(
        &[
            (
                "log",
                "parameter real x0=expm1(1e-20); analog I(y)<+1e20*ln1p(x0*V(x));",
            ),
            (
                "exp",
                "parameter real x0=ln1p(1e-20); analog I(y)<+1e20*expm1(x0*V(x));",
            ),
        ],
        r#"
        check_stamp!(log, 1.0, 1.0, 1.0);
        check_stamp!(exp, -1.0, -1.0, 1.0);
        "#,
    );
    runtime_host::run("small-changes", &code);
}

#[test]
fn analytic_current_and_slope_reach_the_solver() {
    let code = host(
        &[("positive", "analog I(y)<+hypot(3.0,V(x));")],
        "check_stamp!(positive, 4.0, 5.0, 0.8);",
    );
    runtime_host::run_both("positive-receiver", &code);
}

#[test]
fn ddx_uses_the_same_axis_in_predicates_reports_and_stamps() {
    let code = host(
        &[
            (
                "guard",
                "analog if (ddx(V(x),V(0,x)) < -0.75) I(y)<+V(x); else I(y)<+2*V(x);",
            ),
            (
                "named",
                "branch (0,x) rev; analog if (ddx(V(x),V(rev)) < -0.75) I(y)<+V(x); else I(y)<+2*V(x);",
            ),
            (
                "forward",
                "analog if (ddx(V(x),V(x,0)) > 0.75) I(y)<+V(x); else I(y)<+2*V(x);",
            ),
            ("direct", "analog I(y)<+ddx(V(x),V(0,x))*V(x);"),
            (
                "report",
                r#"(* units="S" *) real rev; (* units="S" *) real fwd; (* units="S" *) real diff; (* units="S" *) real nested;
              analog begin
                rev=ddx(V(x),V(0,x));
                fwd=ddx(V(x),V(x,0));
                diff=ddx(V(x,y),V(x,y));
                nested=ddx(ddx(V(x)*V(x),V(x)),V(0,x));
                I(y)<+V(x);
              end"#,
            ),
        ],
        r#"
        check_stamp!(guard, 1.0, 1.0, 1.0);
        check_stamp!(named, 1.0, 1.0, 1.0);
        check_stamp!(forward, 1.0, 1.0, 1.0);
        check_stamp!(direct, 1.0, -1.0, -1.0);
        let mut i = report::Instance::new(&[1, 2]);
        point(1.0, |ctx, s, _| {
            i.stamp(ctx, s);
            let mut out = [0.0; 4];
            i.operating_point_outputs(ctx, &mut out);
            assert_eq!(out, [-1., 1., 1., -2.]);
        });
        "#,
    );
    runtime_host::run("ddx-axes", &code);
}

#[test]
fn scaled_power_and_arctangent_have_finite_first_and_second_derivatives() {
    let code = host(
        &[
            (
                "h_ext",
                "analog I(y)<+1e200*(hypot(1e-200+1e200*V(x),1e200)-1e200);",
            ),
            (
                "h_switch",
                "analog if (ddx(hypot(1e-200+1e200*V(x),1e200),V(x))>0) I(y)<+V(x); else I(y)<+2.0*V(x);",
            ),
            ("t_ext", "analog I(y)<+1e247*(tanh(400.0+1e100*V(x))-1.0);"),
            (
                "t_scaled",
                "analog I(y)<+1e30*(tanh(380.0+1e300*V(x))-1.0);",
            ),
            (
                "angle_ext",
                "analog I(y)<+atan2(1e308*V(x),1e308*(2.0-V(x)));",
            ),
            (
                "sum_ext",
                "analog I(y)<+1e-308*(1e308*V(x)*(V(x)-1.0)+1e308*(V(x)-1.0));",
            ),
            ("tiny", "analog I(y)<+pow(1e-310*V(x),0.001);"),
            ("dtiny", "analog I(y)<+ddx(pow(1e-310*V(x),0.001),V(x));"),
            ("square", "analog I(y)<+1e240*pow(1e120*V(x),-2.0);"),
            (
                "dsquare",
                "analog I(y)<+ddx(1e240*pow(1e120*V(x),-2.0),V(x));",
            ),
            ("inverse", "analog I(y)<+1e160*pow(1e160*V(x),-1.0);"),
            (
                "fraction",
                "parameter real b=-0.5; analog I(y)<+ddx(1e-100*pow(1e-200*V(x),b),V(x));",
            ),
            ("angle", "analog I(y)<+1e160*atan(1e160*V(x));"),
            ("dangle", "analog I(y)<+ddx(1e160*atan(1e160*V(x)),V(x));"),
        ],
        r#"
        for x in [-1., 1.] {
            check_stamp!(square, x, 1.0, -2.0*x);
            check_stamp!(dsquare, x, -2.0*x, 6.0);
            check_stamp!(inverse, x, x, -1.0);
            check_stamp!(angle, x, x*1e160*std::f64::consts::FRAC_PI_2, 1.0);
            check_stamp!(dangle, x, 1.0, -2.0*x);
        }
        check_stamp!(fraction, 1.0, -0.5, 0.75);
        check_stamp!(h_ext, 0., 0., 1.);
        check_stamp!(h_switch, 0., 0., 1.);
        check_stamp!(t_ext, 0., 0., 1e100/400.0_f64.cosh()/400.0_f64.cosh()*1e247);
        check_stamp!(t_scaled, 0., 0., 1e300/380.0_f64.cosh()/380.0_f64.cosh()*1e30);
        check_stamp!(angle_ext, 1., std::f64::consts::FRAC_PI_4, 1.);
        check_stamp!(sum_ext, 1., 0., 2.);
        let power = 1e-310_f64.powf(0.001);
        check_stamp!(tiny, 1., power, 0.001*power);
        check_stamp!(dtiny, 1., 0.001*power, -0.999*0.001*power);
        "#,
    );
    runtime_host::run("scaled-slopes", &code);
}

#[test]
fn signed_method_receivers_survive_folding_and_inlining() {
    let code = host(
        &[
            ("negative", "analog I(y)<+hypot(-3.0,V(x));"),
            ("even", "analog I(y)<+pow(-2.0,floor(V(x)));"),
            ("reactive", "analog I(y)<+hypot(-3.0,V(x)+ddt(V(x)));"),
            (
                "signed_zero",
                "analog I(y)<+atan2(pow(-0.0,floor(V(x))),-1.0);",
            ),
            (
                "shared",
                r#"(* units="A" *) real magnitude;
             analog begin
                magnitude=hypot(1.0-4.0,V(x));
                I(y)<+magnitude;
                I(y)<+white_noise(magnitude,"input");
             end"#,
            ),
            (
                "domain",
                r#"(* units="A" *) real result;
              analog begin result=pow(-2.0,V(x)); I(y)<+V(x); end"#,
            ),
        ],
        r#"
        check_stamp!(negative, 4.0, 5.0, 0.8);
        check_stamp!(even, 2.25, 4.0, 0.0);
        check_stamp!(even, 3.25, -8.0, 0.0);
        check_stamp!(signed_zero, 2.25, std::f64::consts::PI, 0.0);
        let mut q = reactive::Instance::new(&[1, 2]);
        let (_, _, _, imag) = point(4.0, |ctx, s, r| {
            q.stamp(ctx, s);
            q.stamp_reactive(ctx, r);
        });
        close(imag, 0.8);
        let mut i = shared::Instance::new(&[1, 2]);
        let (value, slope, rhs, _) = point(4.0, |ctx, s, _| {
            i.stamp(ctx, s);
            let mut out = [0.0];
            i.operating_point_outputs(ctx, &mut out);
            close(out[0], 5.0);
            let mut psd = Vec::new();
            i.evaluate_noise_processes_at_frequency(ctx, 1., &mut |_, p: GeneratedNoiseProcessEvaluationRef<'_>| {
                if p.active { psd.push(p.psd); }
                true
            }).unwrap();
            assert_eq!(psd, [5.0]);
        });
        close(value, 5.0);
        close(slope, 0.8);
        close(rhs, -1.8);
        let mut i = domain::Instance::new(&[1, 2]);
        point(0.5, |ctx, s, _| {
            i.stamp(ctx, s);
            let mut out = [0.0];
            i.operating_point_outputs(ctx, &mut out);
            assert!(out[0].is_nan());
        });
        "#,
    );
    runtime_host::run_both("signed-receivers", &code);
}

#[test]
fn integer_power_defaults_match_stamps_and_noise_bit_for_bit() {
    let code = host(
        &[(
            "powers",
            r#"parameter real p=1.3;
            parameter real exponent=3.0;
            parameter real cube=pow(p,3.0);
            parameter real other=p**3.0;
            parameter real dynamic=pow(p,exponent);
            parameter real quartic=pow(p,4.0);
            parameter real constant=pow(1.3,3.0);
            analog begin
                I(y)<+(cube==pow(p,3.0) && dynamic==pow(p,3.0) &&
                       other==p**3.0 && quartic==pow(p,4.0) ? 1.0 : 2.0)*V(x);
                I(y)<+white_noise(pow(p,3.0),"cube")+white_noise(pow(p,4.0),"quartic");
            end"#,
        )],
        r#"
        let mut i = powers::Instance::new(&[1, 2]);
        for p in [1.3_f64, 0.7, 1.1, 1.3] {
            if p != i.parameter_state("p").unwrap().0 {
                i.set_parameter("p", p).unwrap();
            }
            let cube = p.va_powf(3.0);
            let quartic = p.va_powf(4.0);
            for (key, expected) in [("cube", cube), ("other", cube),
                   ("dynamic", cube), ("quartic", quartic), ("constant", 1.3_f64.va_powf(3.0))] {
                assert_eq!(i.parameter_state(key).unwrap().0.to_bits(), expected.to_bits(), "{key} at {p}");
            }
            let (value, g, rhs, _) = point(1.0, |ctx, s, _| {
                i.stamp(ctx, s);
                let mut psd = Vec::new();
                i.evaluate_noise_processes_at_frequency(ctx, 1., &mut |_, p: GeneratedNoiseProcessEvaluationRef<'_>| {
                    if p.active { psd.push(p.psd.to_bits()); }
                    true
                }).unwrap();
                assert_eq!(psd, [cube.to_bits(), quartic.to_bits()]);
            });
            assert_eq!((value, g, rhs), (1., 1., 0.));
        }
        "#,
    );
    runtime_host::run_both("power-defaults", &code);
}

#[test]
fn model_defaults_follow_effective_geometry_atomically() {
    let code = host(
        &[(
            "geometry",
            r#"parameter real pitch=2.0;
            (* type="instance" *) parameter real width=pitch*2.0;
            parameter real g=1.0/width;
            parameter real twice=2.0*g;
            analog I(y)<+0.5*twice*V(x);"#,
        )],
        r#"
        use GeneratedParameterAssignment as Set;
        use GeneratedParameterOrigin::{Instance, ModelCard};
        let mut a = geometry::Instance::new(&[1,2]);
        let mut b = geometry::Instance::try_new_with_parameters(&[1,2],
            &[Set::new("pitch",2.,ModelCard), Set::new("width",8.,Instance)]).unwrap();
        let load = |i: &mut geometry::Instance| {
            i.finalize_parameters().unwrap();
            point(1., |ctx, s, _| i.stamp(ctx,s)).1
        };
        assert_eq!(load(&mut a), 0.25);
        assert_eq!(load(&mut b), 0.125);
        a.apply_parameters(&[Set::new("pitch",4.,ModelCard)]).unwrap();
        assert_eq!(load(&mut a), 0.125);
        a.apply_parameters(&[Set::new("width",2.,Instance)]).unwrap();
        assert_eq!(load(&mut a), 0.5);
        assert!(a.apply_parameters(&[Set::new("width",0.,Instance),
                                      Set::new("pitch",5.,ModelCard)]).is_err());
        assert_eq!(a.parameter_state("pitch"), Some((4.,true)));
        assert_eq!(a.parameter_state("width"), Some((2.,true)));
        assert_eq!(load(&mut a), 0.5);
        a.apply_parameters(&[Set::new("g",4.,ModelCard),Set::new("width",0.,Instance)]).unwrap();
        assert_eq!(load(&mut a), 4.0);
        assert_eq!(load(&mut b), 0.125);
        "#,
    );
    runtime_host::run("effective-geometry", &code);
    let error = super::VerilogACompiler::default()
        .compile_canonical_ir(
            "module cycle(x); inout x; electrical x;
             parameter real a=b+1; parameter real b=a+1; analog I(x)<+b*V(x); endmodule",
        )
        .expect_err("cyclic defaults must be rejected before code generation");
    assert!(format!("{error:?}").contains("declared later"), "{error:?}");
}

#[test]
fn nested_extrema_in_a_stamp_grow_linearly() {
    // Check a short chain first so a regression fails before trying to
    // generate a long chain of triply substituted operands.
    let mut expr = "p".to_owned();
    for depth in 1..=64 {
        expr = if depth % 2 == 1 {
            format!("min({expr},2.0)")
        } else {
            format!("max(0.5,{expr})")
        };
        if matches!(depth, 4 | 8 | 32 | 64) {
            let source = format!(
                "module dut(x,y); inout x,y; electrical x,y;
                parameter real p=1.3; analog I(y)<+{expr}*V(x); endmodule"
            );
            let (_, stamp, _) = generated_parts(&source, "stamp extrema");
            let checks = stamp.matches(".is_nan()").count();
            assert!(checks <= 10 * depth, "{checks} NaN checks at depth {depth}");
        }
    }
}

#[test]
fn extrema_growth() {
    let mut expr = "p".to_owned();
    let mut baseline = 0;
    let mut template_checks = 0;
    for depth in 0..=32 {
        if depth <= 8 || matches!(depth, 16 | 32) {
            let body =
                format!("parameter real p=1.3; parameter real f={expr}; analog I(y)<+f*V(x);");
            let source = format!("module dut(x,y); inout x,y; electrical x,y; {body} endmodule");
            let (state, _, _) = generated_parts(&source, "extrema");
            if depth == 0 {
                baseline = state.len();
                template_checks = state.matches(".is_nan()").count();
            }
            assert_eq!(state.matches("params[0]").count(), 1, "depth {depth}");
            assert_eq!(
                state.matches(".is_nan()").count(),
                template_checks + 2 * depth,
                "depth {depth}"
            );
            assert!(
                state.len() <= baseline + 128 * depth,
                "depth {depth}, {} bytes",
                state.len()
            );
            if matches!(depth, 8 | 32) {
                let code = host(
                    &[("extrema", &body)],
                    "check_stamp!(extrema, 1., 1.3, 1.3);",
                );
                runtime_host::run(&format!("extrema{depth}"), &code);
            }
        }
        expr = format!("min({expr},2.0)");
    }
    let code = host(
        &[(
            "ties",
            r#"
        parameter real p=-0.0;
        parameter real low=min(p,0.0);
        parameter real high=max(p,0.0);
        parameter real first=min((p-p)/(p-p),p);
        parameter real last=max(p,(p-p)/(p-p));
        analog I(y)<+low*V(x);"#,
        )],
        r#"
        let mut i = ties::Instance::new(&[1,2]);
        for p in [-0.0_f64,2.0,-1.0,0.0] {
            i.set_parameter("p",p).unwrap();
            for (key,expected) in [("low",rspice_min(p,0.)),("high",rspice_max(p,0.)),("first",p),("last",p)] {
                assert_eq!(i.parameter_state(key).unwrap().0.to_bits(), expected.to_bits(), "{key} at {p}");
            }
        }
    "#,
    );
    runtime_host::run("extrema-ties", &code);
}

#[test]
fn model_cache_sweeps_amortize_and_release_dead_cards() {
    let code = host(
        &[(
            "cards",
            r#"
            parameter real gain=2.0;
            real shape;
            analog begin
                shape=gain*gain;
                shape=shape*shape+3.0*gain;
                I(y)<+shape*V(x);
            end"#,
        )],
        r#"
        use std::sync::Arc;
        use cards::stamp::stats;

        let mut live = Vec::new();
        let mut expected = 0.;
        let (_, g, _, _) = point(1., |ctx,s,_| {
            for key in 1..=8000 {
                let mut i = cards::Instance::new(&[1,2]);
                let gain = key as f64;
                i.set_parameter("gain",gain).unwrap();
                i.stamp(ctx,s);
                expected += gain*gain*gain*gain + 3.*gain;
                live.push(i);
                if matches!(key,1000|2000|4000|8000) {
                    let (size,_,visits) = stats();
                    assert_eq!(size,key);
                    assert!(visits > 0 && visits < 2*key, "{visits} visits at {key}");
                }
            }
        });
        close(g,expected);
        let saved = live[0].canonical_model_values.clone().unwrap();
        let weak = Arc::downgrade(&saved);
        let mut last = live.pop().unwrap();
        last.set_parameter("gain",1.).unwrap();
        assert!(last.canonical_model_values.is_none());
        point(1.,|ctx,s,_| last.stamp(ctx,s));
        assert!(Arc::ptr_eq(&saved,last.canonical_model_values.as_ref().unwrap()));
        cards::stamp::race(*saved);
        drop((live,saved,last));
        assert!(weak.upgrade().is_none());
        // Replacing even a single dead key must eventually pay for a
        // sweep after a high-water mark of thousands of live entries.
        let mut i = cards::Instance::new(&[1,2]);
        point(1., |ctx,s,_| {
            for j in 0..9000 {
                i.set_parameter("gain",1.+(j%2) as f64).unwrap();
                i.stamp(ctx,s);
            }
        });
        let (len,capacity,_) = stats();
        assert!(len <= 2 && capacity <= 256, "{len} entries, capacity {capacity}");
        "#,
    );
    // Count actual weak-entry inspections without production instrumentation.
    let code = code.replace("values.strong_count() > 0",
        "{ VISITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed); values.strong_count() > 0 }")
        .replace("static CANONICAL_MODEL_CACHE:", r#"
        static VISITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        pub(crate) fn stats() -> (usize,usize,usize) {
            let c = canonical_model_cache().lock().unwrap();
            (c.entries.len(), c.entries.capacity(), VISITS.load(std::sync::atomic::Ordering::Relaxed))
        }
        pub(crate) fn race(values: CanonicalModelValues) {
            let barrier = std::sync::Barrier::new(4);
            std::thread::scope(|s| {
                let workers: Vec<_> = (0..4).map(|_| s.spawn(|| {
                    let key = vec![777].into_boxed_slice();
                    assert!(canonical_model_cache_lookup(&key).is_none());
                    barrier.wait();
                    canonical_model_cache_intern(key, Arc::new(values))
                })).collect();
                let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
                assert!(results.iter().all(|v| Arc::ptr_eq(v, &results[0])));
            });
        }
        static CANONICAL_MODEL_CACHE:"#);
    runtime_host::run("card-sweeps", &code);
}

#[test]
fn derivative_normalization_does_not_disqualify_an_exact_charge() {
    let code = host(
        &[
            ("norm", "analog I(y)<+ddt(hypot(-3.0,V(x)));"),
            ("angle", "analog I(y)<+ddt(atan2(V(x),2.0));"),
            ("held", "analog I(y)<+V(x)*ddt(V(x));"),
        ],
        r#"
        macro_rules! reactive {
            ($name:ident, $exact:expr, $slope:expr) => {{
                assert_eq!($name::Instance::ONE_STEP_DAE_SPLIT_SAFE, $exact);
                let mut i = $name::Instance::new(&[1,2]);
                let (_,_,_,imag) = point(4.0,|ctx,s,r| {
                    i.stamp(ctx,s);
                    i.stamp_reactive(ctx,r);
                });
                close(imag,$slope);
            }}
        }
        reactive!(norm,true,0.8);
        reactive!(angle,true,0.1);
        reactive!(held,false,4.0);
        "#,
    );
    runtime_host::run("exact-charge", &code);
}

#[test]
fn overwritten_integer_checks_keep_their_guard_and_source_order() {
    let code = host(
        &[
            (
                "unguarded",
                "parameter integer z=0; integer k;
                analog begin k=1/z; k=2; I(y)<+k*V(x); end",
            ),
            (
                "guarded",
                r#"parameter integer z=0; integer k;
                (* units="A" *) real observed;
                analog begin
                    if (V(x)>2.0) k=1e30*V(x);
                    else if (V(x)>1.0) begin k=1%z; k=1/z; end
                    else if (V(x)>0.0) begin k=1/z; k=1%z; end
                    k=2;
                    observed=k*V(x);
                    I(y)<+observed;
                end"#,
            ),
        ],
        r#"
        let mut i = unguarded::Instance::new(&[1,2]);
        point(1.,|ctx,s,_| {
            i.stamp(ctx,s);
            assert!(matches!(ctx.take_evaluation_error(), Some(GeneratedEvaluationError::Integer { reason: "division by zero", .. })));
        });
        let mut i = guarded::Instance::new(&[1,2]);
        for (v,expected) in [(-1.,None), (0.5,Some("division by zero")),
            (1.5,Some("modulus by zero")), (3.,Some("conversion rounds outside the signed 32-bit range")), (-1.,None)] {
            let (value,g,_,_) = point(v, |ctx,s,_| {
                i.stamp(ctx,s);
                if let Some(expected) = expected {
                    let Some(GeneratedEvaluationError::Integer { reason, .. }) = ctx.take_evaluation_error() else {panic!("missing integer error at {v}")};
                    assert_eq!(reason,expected);
                } else {
                    let mut out = [0.];
                    i.operating_point_outputs(ctx,&mut out);
                    assert_eq!(out[0],2.*v);
                }
            });
            if expected.is_none() {assert_eq!((value,g),(2.*v,2.));}
        }
        "#,
    );
    runtime_host::run("integer-faults", &code);
}

/// Integer parameter products can route a charge without scaling it by bias.
/// A mode flip integrates the terminal's total charge, not the two separate
/// derivative operands. This is the small counterpart of the EKV3 inverter.
#[test]
fn integer_parameter_products_keep_charge_on_the_terminal() {
    let code = host_with_module(
        "(* rspice_terminal_charges *) module dut",
        &[(
            "routed",
            r#"
        parameter integer signum=2, mult=3;
        real scale, forward, reverse;
        analog begin
            scale=signum*mult;
            if (V(x)>=0) begin forward=1; reverse=0; end
            else begin forward=0; reverse=1; end
            I(y)<+scale*(forward*ddt(V(x))+reverse*ddt(2.0*V(x)));
        end
    "#,
        )],
        r#"
        let mut i=routed::Instance::new(&[1,2]);
        i.set_timepoint(0.0,0.0,GeneratedDdtCoefficients::inactive());
        point_in(GeneratedAnalysisKind::Tran, [2.0, 0.0, 300.15], |ctx,s,_| i.stamp(ctx,s));
        i.set_timepoint(1.0,1.0,GeneratedDdtCoefficients {
            active:true, derivative_scale:1.0,previous_value_scale:1.0,
            older_value_scale:0.0,previous_derivative_scale:0.0,
        });
        let (current, slope, _, _)=point_in(GeneratedAnalysisKind::Tran, [-1.0, 0.0, 300.15], |ctx,s,_| i.stamp(ctx,s));
        close(current, -24.0);
        close(slope, 12.0);
        assert_eq!(i.capture_persistent_state().ddt_previous,vec![12.0]);
    "#,
    );
    runtime_host::run("routed-charge", &code);
}

#[test]
fn switched_gain_reports_the_site_derivative_beside_a_routed_charge() {
    let code = host_with_module(
        "(* rspice_terminal_charges *) module dut",
        &[(
            "routed",
            r#"(* units="A" *) real rate;
            analog begin rate=ddt(7.0+V(x)); I(y)<+V(x)+(V(x)>0?2.0:4.0)*rate; end"#,
        )],
        r#"
        let mut i=routed::Instance::new(&[1,2]);
        i.set_timepoint(0.0,0.0,GeneratedDdtCoefficients::inactive());
        point_in(GeneratedAnalysisKind::Tran, [2.0, 0.0, 300.15], |ctx,s,_| i.stamp(ctx,s));
        i.set_timepoint(1.0,1.0,GeneratedDdtCoefficients {
            active:true, derivative_scale:1.0,previous_value_scale:1.0,
            older_value_scale:0.0,previous_derivative_scale:0.0,
        });
        let (current, slope, _, _)=point_in(GeneratedAnalysisKind::Tran, [-1.0, 0.0, 300.15], |ctx,s,_| {
            i.stamp(ctx,s);
            let mut out=[0.0];
            i.operating_point_outputs(ctx,&mut out);
            close(out[0], -3.0);
        });
        close(current, -1.0 + 4.0*6.0 - 2.0*9.0);
        close(slope, 5.0);
        assert_eq!(i.capture_persistent_state().ddt_previous,vec![9.0,18.0]);
        "#,
    );
    runtime_host::run("switched-gain-observed", &code);
}

#[test]
fn switched_gain_preserves_the_written_derivative() {
    let code = host(
        &[
            (
                "plain",
                "real rate; analog begin rate=ddt(7.0+V(x)); I(y)<+(V(x)>0?2.0:4.0)*rate; end",
            ),
            (
                "saved",
                r#"(* units="A" *) real rate; analog begin rate=ddt(7.0+V(x)); I(y)<+(V(x)>0?2.0:4.0)*rate; end"#,
            ),
            (
                "guard",
                "real rate; analog begin rate=ddt(7.0+V(x)); if(V(x)>0) I(y)<+2.0*rate; else I(y)<+4.0*rate; end",
            ),
        ],
        r#"
        macro_rules! check { ($module:ident) => {{
            let mut i=$module::Instance::new(&[1,2]);
            i.set_timepoint(0.0,0.0,GeneratedDdtCoefficients::inactive());
            point_in(GeneratedAnalysisKind::Tran, [2.0, 0.0, 300.15], |ctx,s,_| i.stamp(ctx,s));
            i.set_timepoint(1.0,1.0,GeneratedDdtCoefficients {
                active:true, derivative_scale:1.0,previous_value_scale:1.0,
                older_value_scale:0.0,previous_derivative_scale:0.0,
            });
            let (current, slope, _, _)=point_in(GeneratedAnalysisKind::Tran, [-1.0, 0.0, 300.15], |ctx,s,_| i.stamp(ctx,s));
            close(current, -12.0);
            close(slope, 4.0);
            assert_eq!(i.capture_persistent_state().ddt_previous,vec![9.0]);
        }}}
        check!(plain);
        check!(saved);
        check!(guard);
        "#,
    );
    runtime_host::run("switched-gain", &code);
}

#[test]
fn compound_float_receivers_are_typed_before_method_lookup() {
    let cases = [
        ("absolute", "abs(p>0 ? -1.0 : 2.0)", 1., 2.),
        ("root", "sqrt(p>0 ? 4.0 : 9.0)", 2., 3.),
        ("ceiling", "ceil(p>0 ? 1.3 : 2.0)", 2., 2.),
        ("floor", "floor(p>0 ? 1.3 : 2.0)", 1., 2.),
        ("decimal", "log(p>0 ? 100.0 : 10.0)", 2., 1.),
        ("compound", "abs((p>0) + 1.0)", 2., 1.),
        ("given", "abs($param_given(p))", 0., 1.),
        ("bound", "2.0 from [0:sqrt(p>0 ? 9.0 : 16.0)]", 2., 2.),
        ("exclusion", "2.0 exclude sqrt(p>0 ? 9.0 : 16.0)", 2., 2.),
    ];
    let mut main = String::new();
    let mut modules = Vec::new();
    for (name, expr, default, overridden) in cases {
        modules.push((
            name,
            format!("parameter real p=1; parameter real b={expr}; analog I(y)<+b*V(x);"),
        ));
        writeln!(
            main,
            r#"
        {{
            let mut device={name}::Instance::new(&[1,2]);
            for (override_p,expected) in [(false,{default:?}),(true,{overridden:?})] {{
                if override_p {{ device.set_parameter("p",0.0).unwrap(); }}
                let (i,g,rhs,_)=point(1.0,|ctx,s,_|device.stamp(ctx,s));
                close(i,expected);
                close(g,expected);
                close(rhs,0.0);
            }}
        }}"#
        )
        .unwrap();
    }
    main.push_str(
        r#"
        let mut bound = bound::Instance::new(&[1,2]);
        let mut exclusion = exclusion::Instance::new(&[1,2]);
        assert!(bound.set_parameter("b",4.0).is_err());
        assert!(exclusion.set_parameter("b",3.0).is_err());
        bound.set_parameter("p",0.0).unwrap();
        exclusion.set_parameter("p",0.0).unwrap();
        bound.set_parameter("b",4.0).unwrap();
        assert!(bound.set_parameter("b",4.1).is_err());
        assert!(exclusion.set_parameter("b",4.0).is_err());
        exclusion.set_parameter("b",3.0).unwrap();
    "#,
    );
    let modules = modules
        .iter()
        .map(|(name, source)| (*name, source.as_str()))
        .collect::<Vec<_>>();
    runtime_host::run_both("compound-float-receivers", &host(&modules, &main));
}

#[test]
fn generated_analog_loops_stop_before_publishing_or_caching_partial_results() {
    let code = host(
        &[(
            "long_loop",
            r#"integer k; real a; parameter integer n=131073;
               analog begin
                   a=0.0;
                   for(k=0;k<n;k=k+1) a=a+V(x);
                   I(y)<+a;
                   I(y)<+white_noise(a,"thermal");
               end"#,
        )],
        r#"
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut instance=long_loop::Instance::new(&[1,2]);
        let polls=AtomicUsize::new(0);
        let stop=|| { polls.fetch_add(1, Ordering::Relaxed); true };
        let aborted=point(1.0, |ctx, s, _| {
            loop_abort::with_hook(&stop, || instance.stamp(ctx, s));
            assert!(matches!(ctx.take_evaluation_error(), Some(GeneratedEvaluationError::Aborted{..})));
        });
        assert_eq!(polls.load(Ordering::Relaxed), 1);
        assert_eq!(aborted, (0.0,0.0,0.0,0.0));
        let retried=point(1.0, |ctx, s, _| instance.stamp(ctx, s));
        assert_eq!(retried, (131073.0,131073.0,0.0,0.0));
        let ctx=GeneratedEvalContext::with_analysis(&[1.,0.],300.15,2,GeneratedAnalysisKind::Noise);
        let error=loop_abort::with_hook(&stop, || {
            instance.evaluate_noise_processes_at_frequency(&ctx,1.0,
                &mut |_,_:GeneratedNoiseProcessEvaluationRef<'_>| panic!("partial noise result"))
        }).unwrap_err();
        assert!(matches!(error,GeneratedNoiseEvaluationError::Evaluation {
            source: GeneratedEvaluationError::Aborted{..}
        }));
        assert_eq!(polls.load(Ordering::Relaxed), 2);
    "#,
    );
    runtime_host::run_both("abort-generated-loop", &code);
}

#[test]
fn generated_noise_derivatives_keep_the_source_axis_and_definition() {
    let code = host(
        &[
            (
                "direct_noise",
                r#"real t; analog begin
           t=V(x)*V(x);
           I(y)<+white_noise(ddx(t,V(x)),"first");
           t=5.0*V(x);
           I(y)<+white_noise(ddx(t,V(x)),"second");
           I(y)<+white_noise(4.0+ddx(ddx(V(x)*V(x),V(x)),V(x)),"nested");
        end"#,
            ),
            (
                "flicker",
                r#"analog I(y)<+flicker_noise(ddx(V(x)*V(x),V(x)),ddx(2.0*V(x),V(x)),"slope");"#,
            ),
        ],
        r#"
        let ctx=GeneratedEvalContext::with_analysis(&[1.,0.],300.15,2,GeneratedAnalysisKind::Noise);
        let i=direct_noise::Instance::new(&[1,2]);
        let mut psds=Vec::new();
        i.evaluate_noise_processes_at_frequency(&ctx,1.0,&mut |_, p: GeneratedNoiseProcessEvaluationRef<'_>|{
            if p.active { psds.push(p.psd); }
            true
        }).unwrap();
        assert_eq!(psds,[2.,5.,6.]);
        let i=flicker::Instance::new(&[1,2]);
        for f in [1.0,2.0,4.0] {
            psds.clear();
            i.evaluate_noise_processes_at_frequency(&ctx,f,&mut |_, p: GeneratedNoiseProcessEvaluationRef<'_>|{
                if p.active {
                    assert_eq!(p.exponent, Some(2.0));
                    psds.push(p.psd / f.powf(p.exponent.unwrap()));
                }
                true
            }).unwrap();
            assert_eq!(psds,[2.0/(f*f)]);
        }
    "#,
    );
    runtime_host::run_both("noise-derivative-readbacks", &code);
}

#[test]
fn rejected_stamps_do_not_reach_a_retry() {
    let code = host(
        &[
            (
                "checked",
                "integer k; analog begin
                I(x)<+3.0*V(x)+1.0;
                k=1/$rtoi(V(x)-1.0); k=2;
                I(y)<+k*V(x);
            end",
            ),
            (
                "root",
                "analog begin
                I(x)<+3.0*V(x)+1.0;
                if (V(x)>2.0) I(y)<+2.0*V(x); else I(y)<+sqrt(V(x)-2.0);
            end",
            ),
            (
                "overflow",
                "analog begin
                if (V(x)>2.0) I(y)<+2.0*V(x); else I(y)<+exp(1000.0*V(x));
                I(x)<+3.0*V(x)+1.0;
            end",
            ),
        ],
        r#"
        macro_rules! retry {
            ($module:ident, $checked:expr, $physical:expr) => {{
                let mut instance = $module::Instance::new(&[1,2]);
                let mut fresh = $module::Instance::new(&[1,2]);
                let mut a = StaticMatrix::from_triplets(2,2,&[(0,0,0.),(1,0,0.),(1,1,0.)]).unwrap();
                let mut cache = GeneratedStaticStampCache::default();
                cache.link(&a,&[1,2],&[],2);
                let mut rhs = [0.;2];
                let mut currents = [0.;2];
                let mut run = |device:&mut $module::Instance, x:f64, reject:bool| {
                    // Retry the entire assembly, including a contribution
                    // from another device that precedes this one.
                    a.clear_values();
                    a.values_mut().fill(7.0);
                    rhs.fill(-3.0);
                    currents.fill(0.0);
                    device.begin_stateful_evaluation();
                    let v = [x,0.0];
                    let ctx = GeneratedEvalContext::with_analysis(&v,300.15,2,GeneratedAnalysisKind::Dc);
                    let mut s = GeneratedStamper::new_with_static_cache_and_terminal_currents(
                        &mut a,&mut rhs,&v,&cache,&mut currents
                    );
                    if $physical { s = s.with_physical_rhs(None); }
                    device.stamp(&ctx,&mut s);
                    let sink = s.non_finite_contribution();
                    let fault = ctx.take_evaluation_error();
                    assert_eq!(fault.is_some() || sink.is_some(), reject, "{fault:?}, {sink:?}");
                    if reject && $checked {
                        assert!(fault.is_some() && sink.is_none());
                        assert_eq!(a.values_mut(), &[7.;3]);
                        assert_eq!(rhs, [-3.;2]);
                        assert_eq!(currents, [0.;2]);
                    }
                    if !reject {
                        assert_eq!(currents,[10.,6.]);
                        assert_eq!(rhs, if $physical { [-13.,-9.] } else { [-4.,-3.] });
                        assert_eq!(a.values_mut(), &[10.,9.,7.]);
                        device.validate_advance_state().unwrap();
                    }
                    (a.values_mut().to_vec(),rhs,currents)
                };
                run(&mut instance,1.0,true);
                assert_eq!(run(&mut instance,3.0,false),run(&mut fresh,3.0,false));
            }}
        }
        for physical in [false,true] {
            retry!(checked,true,physical);
            retry!(root,false,physical);
            retry!(overflow,false,physical);
        }
        "#,
    );
    runtime_host::run_both("rejected-generated-stamps", &code);
}

#[test]
fn generated_parameter_guards_skip_only_inactive_integer_faults() {
    let code = host(
        &[
            (
                "guarded_and",
                "parameter integer p=0;
                parameter real a=(p!=0 && 1/p>0) ? 1 : 2;
                parameter real b=1 from [0:((p!=0 && 1/p>0) ? 1 : 2)];
                analog I(y)<+a*b*V(x);",
            ),
            (
                "guarded_or",
                "parameter integer p=0;
                parameter real a=(p==0 || 1/p>0) ? 1 : 2;
                parameter real b=1 exclude ((p==0 || (1/p>0 && 2/p>0)) ? 2 : 3);
                analog I(y)<+a*b*V(x);",
            ),
            (
                "active",
                "parameter integer p=1;
                parameter real a=(p==0 && 1/p>0) ? 1 : 2;
                analog I(y)<+a*V(x);",
            ),
        ],
        r#"
        check_stamp!(guarded_and,1.0,2.0,2.0);
        check_stamp!(guarded_or,1.0,1.0,1.0);
        let mut i=active::Instance::new(&[1,2]);
        let error=i.set_parameter("p",0.0).unwrap_err();
        assert!(error.contains("division by zero"),"{error}");
        close(point(1.0,|ctx,s,_|i.stamp(ctx,s)).1,2.0);
        "#,
    );
    runtime_host::run_both("guarded-parameter-defaults", &code);
}

#[test]
fn rejected_trial_preserves_the_last_valid_limit_anchor() {
    let code = host(
        &[(
            "limited",
            "integer k; analog begin
            I(y)<+$limit(V(x),0.25);
            k=1/$rtoi(V(x)-1.0);
            if (V(x)>1.5) I(x)<+exp(1000.0*V(x));
        end",
        )],
        r#"
        for bad in [1.0,2.0] {
            let mut device=limited::Instance::new(&[1,2]);
            let mut a=StaticMatrix::from_triplets(2,2,&[(0,0,0.),(1,0,0.),(1,1,0.)]).unwrap();
            let mut cache=GeneratedStaticStampCache::default();
            cache.link(&a,&[1,2],&[],2);
            for (x,anchor) in [(0.0,0.0),(bad,0.0),(-0.75,-0.25)] {
                a.clear_values();
                let mut rhs=[0.;2];
                let v=[x,0.0];
                let ctx=GeneratedEvalContext::with_analysis(&v,300.15,2,GeneratedAnalysisKind::Dc);
                assert!(ctx.limiting_enabled());
                device.begin_stateful_evaluation();
                let mut s=GeneratedStamper::new_with_static_cache(&mut a,&mut rhs,&v,&cache);
                device.stamp(&ctx,&mut s);
                let rejected=ctx.evaluation_failed() || s.non_finite_contribution().is_some();
                assert_eq!(rejected,x==bad);
                assert_eq!(device.canonical_limit.previous.as_slice(),[anchor],"at {x}");
                assert_eq!(device.limiter_converged(),anchor==0.0);
            }
        }
        "#,
    );
    runtime_host::run_both("retry-limiter", &code);
}

// The generated host also compiles the analytic checks below.
#[allow(dead_code)]
#[path = "../support/nonlinear_branch.rs"]
mod nonlinear_branch;

#[test]
fn nonlinear_branch_reaches_generated_rust() {
    let mut main = String::new();
    for &(name, _) in nonlinear_branch::FORMS {
        writeln!(
            main,
            r#"
            let mut d = {name}::Instance::new(&[1, 2]);
            for point in reference::POINTS {{
                let [i, g, q, c] = reference::expected(point);
                let (current, slope, _, capacitance) = point_in(
                    GeneratedAnalysisKind::Ac, point, |ctx, s, r| {{
                        d.stamp(ctx, s);
                        d.stamp_reactive(ctx, r);
                    }}
                );
                // point_in reads the second terminal of I(x,y).
                for (actual, expected) in [(current,-i), (slope,-g), (capacitance,-c)] {{
                    reference::check("{name}", point, actual, expected);
                }}
                let mut trial = {name}::Instance::new(&[1, 2]);
                trial.set_timepoint(0.0, 0.0, GeneratedDdtCoefficients::inactive());
                point_in(GeneratedAnalysisKind::Tran, [0.0, 0.0, point[2]], |ctx,s,_| trial.stamp(ctx,s));
                let dt = 1e-9;
                trial.set_timepoint(dt, dt, GeneratedDdtCoefficients {{
                    active:true, derivative_scale:1.0/dt, previous_value_scale:1.0/dt,
                    older_value_scale:0.0, previous_derivative_scale:0.0,
                }});
                let (total, tangent, _, _) = point_in(GeneratedAnalysisKind::Tran, point, |ctx,s,_| trial.stamp(ctx,s));
                reference::check("{name}", point, (-total-i)*dt, q);
                reference::check("{name}", point, (-tangent-g)*dt, c);
            }}
        "#
        )
        .unwrap();
    }
    let mut code = host(nonlinear_branch::FORMS, &main);
    writeln!(
        code,
        "mod reference {{ {} }}",
        include_str!("../support/nonlinear_branch.rs")
    )
    .unwrap();
    runtime_host::run("nonlinear-branch", &code);
}
