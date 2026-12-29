//! The small-signal admittance measured once from the compiled model.
//!
//! Each operator's response, and each composition of operators below, is
//! held to its closed form across frequency. Every assertion holds on the
//! interpreter and on the native route.

mod support;

use num_complex::Complex64;
use rspice_veriloga::device::VerilogADevice;
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use support::DeviceFixture;

const FREQUENCIES: [f64; 5] = [0.01, 0.3, 1.0, 3.0, 50.0];

#[test]
fn nested_measurement_cannot_deadlock_or_discard_a_good_operating_point() {
    use rspice_veriloga::small_signal::SmallSignalCache;
    use std::sync::Arc;
    let cache = SmallSignalCache::default();
    let outer = cache
        .get_or_measure(1, 0, 0., &[1.], || {
            let other = cache.get_or_measure(3, 0, 0., &[1.], || Ok(vec![3]))?;
            assert_eq!(&*other, &[3]);
            Ok::<_, ()>(vec![1])
        })
        .unwrap();
    let failed = cache.get_or_measure(1, 1, 0., &[1.], || Err("no convergence"));
    assert_eq!(failed.unwrap_err(), "no convergence");
    let hit = cache.get_or_measure(1, 0, 0., &[1.], || Err(())).unwrap();
    assert!(Arc::ptr_eq(&hit, &outer));
    let shared = cache
        .get_or_measure(1, 2, 0., &[1.], || {
            cache.get_or_measure(1, 2, 0., &[1.], || Ok(vec![4]))?;
            Ok::<_, ()>(vec![5])
        })
        .unwrap();
    assert_eq!(&*shared, &[4]);
}

#[test]
fn first_ac_seed_includes_declaration_initializers() {
    let fixture = DeviceFixture::compile(&module(
        "p,q",
        "parameter real a[0:1]='{2.0,3.0};",
        "I(p)<+a[V(q)]*V(p);",
    ));
    let mut d = fixture.device("X", &[1, 2]);
    for analysis in [1, 3, 1] {
        d.set_analysis_type(analysis);
        for (q, expected) in [(1., 3.), (0., 2.)] {
            let mut g = 0.;
            d.try_stamp_small_signal_complex(&[1., q], 1000., |r, c, re, _| {
                if (r, c) == (0, 0) {
                    g += re;
                }
            })
            .unwrap();
            assert_eq!(g, expected);
        }
    }
}

#[test]
fn nonfinite_static_entry_refuses_the_entire_stamp_and_allows_retry() {
    for (analysis, name) in [(1, "ac"), (3, "noise")] {
        for expr in ["sqrt(V(q))", "-sqrt(V(q))", "sqrt(V(q)*V(q))"] {
            let body = format!(r#"I(p)<+V(p); I(q)<+analysis("{name}") ? {expr} : V(q);"#);
            let fixture = DeviceFixture::compile(&module("p,q", "", &body));
            let mut d = fixture.device("X", &[1, 2]);
            d.try_stamp(&[1., 0.], |_, _, _| {}, |_, _| {}).unwrap();
            d.set_analysis_type(analysis);
            let mut entries = Vec::new();
            let mut add = |r, c, re, im| entries.push((r, c, re, im));
            let error = d
                .try_stamp_small_signal_complex(&[1., 0.], 1000., &mut add)
                .unwrap_err();
            assert!(matches!(
                error,
                rspice_veriloga::vm::VmError::InvalidNumericResult(_)
            ));
            assert!(entries.is_empty(), "{body}");
            d.try_stamp_small_signal_complex(&[1., 1.], 1000., |r, c, re, im| {
                entries.push((r, c, re, im));
            })
            .unwrap();
            assert!(entries.contains(&(0, 0, 1., 0.)));
            assert!(entries.iter().all(|e| e.2.is_finite() && e.3.is_finite()));
        }
    }
}

#[test]
fn noise_labels_cannot_create_or_redirect_ac_stimuli() {
    for label in ["plain", "$rspice$ac_stim$re$abc", "$rspice$ac_stim$im$0"] {
        for mixed in [false, true] {
            let stimulus = if mixed {
                r#" + ac_stim("ac",2,1.5707963267948966)"#
            } else {
                ""
            };
            let source = module(
                "p",
                "",
                &format!(r#"I(p)<+white_noise(1,"{label}") + white_noise(4,"{label}"){stimulus};"#),
            );
            let fixture = DeviceFixture::compile(&source);
            let fixture = DeviceFixture {
                model: serde_json::from_slice(&serde_json::to_vec(&fixture.model).unwrap())
                    .unwrap(),
                canonical_ir: serde_json::from_slice(
                    &serde_json::to_vec(&fixture.canonical_ir).unwrap(),
                )
                .unwrap(),
            };
            let mut device = fixture.device("X", &[1]);
            assert_eq!(device.has_ac_stimulus(), mixed);
            for analysis in [0, 2] {
                device.try_set_analysis_type(analysis).unwrap();
                if analysis == 2 {
                    device.try_set_time(1e-9).unwrap();
                    device.try_set_timestep(1e-9).unwrap();
                }
                let mut rhs = 0.;
                device
                    .try_stamp(&[0.], |_, _, _| {}, |_, value| rhs += value)
                    .unwrap();
                assert_eq!(rhs, 0.);
            }
            device.try_set_analysis_type(1).unwrap();
            let ac = device.try_ac_stimulus(&[0.]).unwrap();
            assert_eq!(ac.is_empty(), !mixed);
            device.try_set_analysis_type(3).unwrap();
            let sources = device.try_noise_sources(&[0.]).unwrap();
            assert_eq!(sources.len(), 2);
            assert!(sources.iter().all(|source| source.name == label));
            let shaped = device.try_noise_process_realizations(&[0.]).unwrap();
            assert_eq!(shaped.len(), 2);
            for (shape, source) in shaped.iter().zip(&sources) {
                assert_eq!(shape.process_id, source.process_id);
            }
            for frequency in [1., 10.] {
                let gain: Complex64 = ac
                    .injections_at(frequency)
                    .unwrap()
                    .into_iter()
                    .map(|injection| injection.gain)
                    .sum();
                let expected = Complex64::new(0., if mixed { -2. } else { 0. });
                assert!((gain - expected).norm() < 1e-12, "{label} {gain}");
                let noise = device
                    .try_noise_processes_at_frequency(&[0.], frequency)
                    .unwrap();
                assert_eq!(noise.len(), 2);
                assert_ne!(noise[0].process_id, noise[1].process_id);
                for (process, power) in noise.iter().zip([1., 4.]) {
                    assert_eq!(process.name, label);
                    assert_eq!(process.psd, power);
                    assert_eq!(process.injections[0].gain, Complex64::new(-1., 0.));
                }
            }
        }
    }
}

#[cfg(feature = "rust-codegen")]
#[test]
fn generated_rust_distinguishes_ac_stim_from_a_noise_label() {
    use rspice_veriloga::rust_backend::{RustBackendErrorKind, RustTranspiler};
    let compiler = RustTranspiler::default();
    let user = module("p", "", r#"I(p)<+white_noise(1,"$rspice$ac_stim$im$0");"#);
    compiler
        .transpile(&DeviceFixture::compile(&user).canonical_ir)
        .unwrap();
    let genuine = r#"module dut(p); inout p; electrical p; analog I(p)<+ac_stim("ac"); endmodule"#;
    let err = compiler
        .transpile(&DeviceFixture::compile(genuine).canonical_ir)
        .unwrap_err();
    assert_eq!(err.kind, RustBackendErrorKind::Unsupported);
    let start = genuine.find("ac_stim").unwrap();
    assert!(
        err.message.contains("ac_stim") && err.message.contains(&format!("bytes {start}..")),
        "{err}"
    );
}

#[test]
fn ac_stimulus_quadratures_follow_rebased_child_processes() {
    let report = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            r#"
        module child(p); inout p; electrical p;
          analog I(p)<+white_noise(1,"$rspice$ac_stim$re$1")+ac_stim("ac",2,1.5707963267948966);
        endmodule
        module pair(a,b); inout a,b; electrical a,b;
          child left(a); child right(b);
        endmodule
        module dut(a,b); inout a,b; electrical a,b;
          analog I(a)<+ac_stim("ac",3)+white_noise(4,"$rspice$ac_stim$re$1");
          pair both(a,b);
        endmodule"#,
            Some("dut"),
        )
        .unwrap();
    let fixture = DeviceFixture {
        model: report.model,
        canonical_ir: report.canonical_ir,
    };
    let mut device = fixture.device("X", &[1, 2]);
    device.try_set_analysis_type(1).unwrap();
    let mut gain = [Complex64::default(); 2];
    for injection in device
        .try_ac_stimulus(&[0., 0.])
        .unwrap()
        .injections_at(1.)
        .unwrap()
    {
        if injection.node_pos != 0 {
            gain[injection.node_pos - 1] += injection.gain;
        }
        if injection.node_neg != 0 {
            gain[injection.node_neg - 1] -= injection.gain;
        }
    }
    assert!(
        (gain[0] - Complex64::new(-3., -2.)).norm() < 1e-12,
        "{gain:?}"
    );
    assert!(
        (gain[1] - Complex64::new(0., -2.)).norm() < 1e-12,
        "{gain:?}"
    );
    device.try_set_analysis_type(3).unwrap();
    let noise = device
        .try_noise_processes_at_frequency(&[0., 0.], 1.)
        .unwrap();
    assert_eq!(noise.len(), 3);
    assert!(
        noise
            .iter()
            .all(|p| p.name.rsplit(':').next() == Some("$rspice$ac_stim$re$1"))
    );
    assert_ne!(noise[1].name, noise[2].name);
    assert_ne!(noise[1].process_id, noise[2].process_id);
    assert_eq!(noise.iter().map(|p| p.psd).sum::<f64>(), 6.);
}

#[test]
fn ac_stimulus_follows_guards_and_keeps_correlated_noise_separate() {
    let source = module(
        "a,b,c",
        "real n, u;",
        r#"n=white_noise(4,"shared");
           u=ac_stim("ac",3,1.5707963267948966);
           I(a)<+n + u-u + (V(c)>0 ? sin(2+ac_stim("ac",2,1.5707963267948966)) : 0);
           I(b)<+2*n + u+u + ac_stim("tran",7);"#,
    );
    let fixture = DeviceFixture::compile(&source);
    let mut device = fixture.device("X", &[1, 2, 3]);
    assert!(device.has_ac_stimulus());
    for control in [1.0, -1.0, 1.0] {
        let bias = [0.0, 0.0, control];
        device.update_all_voltages(&bias);
        device.try_set_analysis_type(1).unwrap();
        let stimulus = device.try_ac_stimulus(&bias).unwrap();
        let mut gains = [Complex64::default(); 2];
        for injection in stimulus.injections_at(1.0).unwrap() {
            assert_eq!(injection.node_neg, 0);
            gains[injection.node_pos - 1] += injection.gain;
        }
        // A positive flow out of the terminal is a negative RHS injection.
        let a = if control > 0.0 {
            -2.0 * 2.0_f64.cos()
        } else {
            0.0
        };
        assert!(
            (gains[0] - Complex64::new(0.0, a)).norm() < 1e-12,
            "{gains:?}"
        );
        assert!(
            (gains[1] - Complex64::new(0.0, -6.0)).norm() < 1e-12,
            "{gains:?}"
        );

        device.try_set_analysis_type(3).unwrap();
        let noise = device.try_noise_processes_at_frequency(&bias, 1.0).unwrap();
        assert_eq!(noise.len(), 1);
        assert_eq!(noise[0].name, "shared");
        assert_eq!(noise[0].psd, 4.0);
        let mut gains = [Complex64::default(); 2];
        for injection in &noise[0].injections {
            assert_eq!(injection.node_neg, 0);
            gains[injection.node_pos - 1] += injection.gain;
        }
        assert_eq!(
            gains,
            [Complex64::new(-1.0, 0.0), Complex64::new(-2.0, 0.0)]
        );
    }
}

#[test]
fn stimulus_multiplicity_is_applied_once_to_current_and_never_to_voltage() {
    for expr in ["ac_stim()", "u"] {
        let body = format!("u=ac_stim(); V(a)<+1e250*{expr}; I(b)<+1e250*{expr};");
        let fixture = DeviceFixture::compile(&module("a,b", "real u;", &body));
        let mut device = fixture.device("X", &[1, 2]);
        device.set_branch_current_indices(&[3]);
        device.set_multiplicity(1e-200);
        device.set_analysis_type(1);
        let ac = device.try_ac_stimulus(&[0.; 3]).unwrap();
        let mut rhs = [Complex64::default(); 3];
        ac.add_to_rhs(1., &mut rhs).unwrap();
        assert_eq!(rhs[0], Complex64::default());
        assert!((rhs[1].re / -1e50 - 1.).abs() < 1e-14);
        assert_eq!(rhs[2], Complex64::new(1e250, 0.));
        assert!(ac.add_to_rhs(1., &mut rhs[..2]).is_err());
        assert!(ac.injections_at(f64::NAN).is_err());
    }
}

#[test]
fn coherent_stimuli_sum_before_rounding_the_rhs() {
    for (expr, expected) in [
        ("1e308*ac_stim()+1e308*ac_stim()-1e308*ac_stim()", -1e308),
        ("1e100*ac_stim()+ac_stim()-1e100*ac_stim()", -1.),
    ] {
        let fixture = Fixture::two_terminal(&format!("I(a,b)<+{expr};"));
        let ac = fixture.device().try_ac_stimulus(fixture.bias).unwrap();
        let mut rhs = [Complex64::default(); 2];
        ac.add_to_rhs(1., &mut rhs).unwrap();
        assert_eq!(
            rhs,
            [Complex64::new(expected, 0.), Complex64::new(-expected, 0.)]
        );
    }
    let fixture = Fixture::two_terminal("I(a)<+1e99*ddt(ac_stim())-1e99*ddt(ac_stim());");
    let ac = fixture.device().try_ac_stimulus(fixture.bias).unwrap();
    let mut rhs = [Complex64::new(1., -1.)];
    ac.add_to_rhs(1., &mut rhs).unwrap();
    assert_eq!(rhs, [Complex64::new(1., -1.)]);
}

#[test]
fn scaling_an_ac_stimulus_refuses_nonfinite_phasors_but_keeps_attenuated_ones() {
    let fixture = Fixture::two_terminal("I(a)<+1e109*ddt(ac_stim());");
    let mut device = fixture.device();
    device.set_multiplicity(1e200);
    let ac = device.try_ac_stimulus(fixture.bias).unwrap();
    assert!(ac.injections_at(1.).is_err());
    let gain: Complex64 = ac
        .injections_at(1e-10 / TAU)
        .unwrap()
        .into_iter()
        .map(|i| i.gain)
        .sum();
    assert_eq!(gain.re, 0.);
    assert!((gain.im / -1e299 - 1.).abs() < 1e-14);
    let mut rhs = [Complex64::new(0., -1e308); 2];
    assert!(ac.add_to_rhs(0.1 / TAU, &mut rhs).is_err());
}

#[test]
fn stimulus_multiplicity_can_recover_a_tiny_or_large_dynamic_gain() {
    for (gain, f, copies, expected) in [
        ("1e250", 1e100, 1e-200, -TAU * 1e150),
        ("1e-250", 1e-100, 1e200, -TAU * 1e-150),
    ] {
        let fixture = Fixture::two_terminal(&format!("I(a)<+{gain}*ddt(ac_stim());"));
        let mut device = fixture.device();
        device.set_multiplicity(copies);
        let ac = device.try_ac_stimulus(fixture.bias).unwrap();
        let mut rhs = [Complex64::default(); 2];
        ac.add_to_rhs(f, &mut rhs).unwrap();
        assert_eq!(rhs[0].re, 0.);
        assert!((rhs[0].im / expected - 1.).abs() < 1e-14);
    }
}

#[test]
fn source_seeds_isolate_small_dynamic_gains_from_static_paths() {
    let frequency = 1e180 / TAU;
    for source in ["ac_stim()", "V(a)+ac_stim()"] {
        let fixture = Fixture::two_terminal(&format!("x={source}; I(a)<+1e200*x+1e-180*ddt(x);"));
        let mut d = fixture.device();
        let mut rhs = [Complex64::default(); 2];
        d.try_ac_stimulus(fixture.bias)
            .unwrap()
            .add_to_rhs(frequency, &mut rhs)
            .unwrap();
        assert_eq!(rhs[0].re, -1e200);
        assert!((rhs[0].im + 1.).abs() < 1e-14, "{source}: {rhs:?}");
    }
    for source in [
        "white_noise(1)",
        "V(a)+white_noise(1)",
        "flicker_noise(1,1)",
    ] {
        let fixture =
            Fixture::two_terminal(&format!("x={source}; y=ddt(x); I(a)<+1e200*x+1e-180*y;"));
        let mut d = fixture.device();
        d.set_analysis_type(3);
        let process = d
            .try_noise_processes_at_frequency(fixture.bias, frequency)
            .unwrap();
        let gain = process[0].injections[0].gain;
        assert_eq!(gain.re, -1e200);
        assert!((gain.im + 1.).abs() < 1e-14, "{source}: {gain:?}");
        let real = d.try_noise_process_realizations(fixture.bias).unwrap();
        let entry = real[0].descriptor.entries[0];
        assert_eq!((entry.g, entry.c), (-1e200, -1e-180));
    }
}

#[test]
fn scaled_source_paths_keep_their_polarity_and_copy_count() {
    let j = Complex64::i();
    for (expr, expected) in [
        ("x*a*a*a*b*b*b", Complex64::new(1., 0.)),
        ("x*b*b*b*a*a*a", Complex64::new(1., 0.)),
        ("ddt(x)*a*a*a*b*b*b", j),
        ("ddt(x*b*b*b*a*a*a)", j),
        ("ddt(x*a*a*a)*b*b*b", j),
        ("ddt(ddt(x)*a*a*a)*b*b*b", Complex64::new(-1., 0.)),
        ("2*x-ddt(x)*a*a*a*b*b*b", 2. - j),
        ("ddt(x*a*a*(-b)*b)+x", 1. - j),
        ("x*b*b*b*a*a*a+ddt(x)", 1. + j),
        ("(x+2*ddt(x))*a*a*a*b*b*b", 1. + 2. * j),
        ("cos(V(p))*x+ddt(x)*a*a*a*b*b*b", 1. + j),
        ("ddt(exp(V(p))*x)*a*a*a*b*b*b", j),
        ("tanh(ddt(x)*a*a*a)*b*b*b", j),
        ("ddt(x)*a*a*a*$mfactor*b*b*b", 9. * j),
        (r#"ddt(x)*a*a*a*(analysis("tran") ? 1 : 2)*b*b*b"#, 2. * j),
        ("sin(absdelay(x*a*a*a,0.5))*b*b*b", (-0.5 * j).exp()),
        ("atan(idt(x*b*b*b,0))*a*a*a", -j),
        ("sin(laplace_nd(x*a*a*a,'{2},'{1,1}))*b*b*b", 1. - j),
        (
            "sin(zi_nd(x*a*a*a,'{2},'{1},1,0.125))*b*b*b",
            Complex64::new(2., 0.),
        ),
        ("x*a*a*a*b*b*b+sin(V(q))*x", Complex64::new(1., 0.)),
        ("(ddt(x)-3*ddt(x))*a*a*a*b*b*b", -2. * j),
        ("ddt(x*a*a*a+2*x*a*a*a)*b*b*b", 3. * j),
        ("ddt(ddt(x)*a*a*a+2*ddt(x)*a*a*a)*b*b*b", 3. * j * j),
        ("ddt(x*(a*a))*b*b", j * 0.),
    ] {
        for source in ["ac_stim()", "white_noise(1)"] {
            let fixture = DeviceFixture::compile(&module(
                "p,q",
                "real x; parameter real a=1e-250,b=1e250;",
                &format!("x={source}; I(p,q)<+{expr};"),
            ));
            let mut device = fixture.device("X", &[1, 2]);
            device.set_multiplicity(9.);
            let bias = [0.; 2];
            let frequency = 1. / TAU;
            if source == "ac_stim()" {
                device.begin_analysis(1);
                let mut rhs = [Complex64::default(); 2];
                device
                    .try_ac_stimulus(&bias)
                    .unwrap()
                    .add_to_rhs(frequency, &mut rhs)
                    .unwrap();
                assert!((rhs[0] + 9. * expected).norm() < 1e-12, "{expr}: {rhs:?}");
                assert_eq!(rhs[1], -rhs[0]);
            } else {
                device.begin_analysis(3);
                let processes = device
                    .try_noise_processes_at_frequency(&bias, frequency)
                    .unwrap();
                let gain = processes[0].injections[0].gain;
                assert!((gain + 3. * expected).norm() < 1e-12, "{expr}: {gain:?}");
            }
        }
    }
}

#[test]
fn independent_noise_paths_keep_their_original_bindings() {
    for body in [
        "I(a)<+white_noise(1)+ddt(V(a));",
        "x=white_noise(1); I(a)<+ddt(x);",
        "I(a)<+white_noise(1)+ddt(white_noise(1));",
        "x=ac_stim(); I(a)<+x; I(a)<+ddt(x);",
    ] {
        let fixture = Fixture::two_terminal(body);
        let compiled = DeviceFixture::compile(&fixture.source);
        assert!(
            !compiled
                .model
                .variable_names
                .iter()
                .any(|s| s == " $rspice$noise_probe"),
            "{body}"
        );
    }
}

#[test]
fn isolated_source_seeds_keep_physical_derivative_readbacks() {
    for body in [
        "x=ac_stim(); y=V(a)*V(a); I(a)<+ddx(y,V(a))*(x+ddt(x));",
        "x=V(a)*V(a); y=V(a)+ddt(V(a)); I(a)<+ddx(x,V(a))*ddx(y*ac_stim(),V(a));",
    ] {
        let fixture = Fixture::two_terminal(body);
        let mut d = fixture.device();
        let mut rhs = [Complex64::default(); 2];
        d.try_ac_stimulus(fixture.bias)
            .unwrap()
            .add_to_rhs(TAU.recip(), &mut rhs)
            .unwrap();
        assert_eq!(rhs[0], Complex64::new(-0.5, -0.5), "{body}");
    }
}

#[test]
fn raw_noise_power_survives_an_extreme_copy_count() {
    for (copies, psd) in [(1e200, 1e150), (1e-200, 1e-150)] {
        let fixture = Fixture::two_terminal(&format!("I(a)<+white_noise({psd:e});"));
        let mut device = fixture.device();
        device.set_multiplicity(copies);
        device.set_analysis_type(3);
        let processes = device
            .try_noise_processes_at_frequency(fixture.bias, 1.)
            .unwrap();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].psd, psd);
        assert_eq!(processes[0].injections[0].gain.re.abs(), copies.sqrt());
    }
}

#[test]
fn invalid_ac_stimulus_reports_the_authored_operand() {
    use rspice_veriloga::{VerilogACompiler, compile_diagnostics};
    for (call, offending) in [
        ("ac_stim(7)", "7"),
        (r#"ac_stim("ac","bad")"#, r#""bad""#),
        (r#"ac_stim("ac",2,"bad")"#, r#""bad""#),
        (r#"ac_stim("ac",2,0,1)"#, r#"ac_stim("ac",2,0,1)"#),
    ] {
        let source =
            format!("module m(a); inout a; electrical a; analog I(a)<+sin(2+{call}); endmodule");
        let error = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap_err();
        let diagnostics = compile_diagnostics(&source, &error);
        assert_eq!(diagnostics.len(), 1, "{error}");
        assert_eq!(diagnostics[0].code, "VA-SEM-INVALID-ANALOG-OPERATOR");
        let span = diagnostics[0].span.as_ref().unwrap();
        assert_eq!(
            &source[span.byte_start as usize..span.byte_end as usize],
            offending
        );
    }
}

type Admittance = BTreeMap<(usize, usize), Complex64>;

fn module(ports: &str, declarations: &str, body: &str) -> String {
    format!(
        "`include \"disciplines.vams\"
         module dut({ports}); inout {ports}; electrical {ports}; {declarations}
         analog begin {body} end endmodule"
    )
}

struct Fixture {
    source: String,
    nodes: &'static [usize],
    internal: &'static [usize],
    branches: &'static [usize],
    bias: &'static [f64],
}

impl Fixture {
    fn two_terminal(body: &str) -> Self {
        Self {
            source: module("a, b", "real x, y, q;", body),
            nodes: &[1, 2],
            internal: &[],
            branches: &[],
            bias: &[0.25, -0.5],
        }
    }

    fn device(&self) -> VerilogADevice {
        let fixture = DeviceFixture::compile(&self.source);
        let mut device = fixture
            .try_device("X1", self.nodes)
            .unwrap_or_else(|error| panic!("{}: {error}", self.source));
        if !self.internal.is_empty() {
            device.set_internal_node_indices(self.internal);
        }
        if !self.branches.is_empty() {
            device.set_branch_current_indices(self.branches);
        }
        device.update_all_voltages(self.bias);
        device.try_evaluate().expect("operating point");
        device.set_analysis_type(1);
        device
    }

    fn measured(&self, frequencies: &[f64]) -> Vec<Admittance> {
        let mut device = self.device();
        let model = device
            .try_small_signal_model(self.bias)
            .unwrap_or_else(|error| panic!("{}: {error}", self.source));
        frequencies
            .iter()
            .map(|&frequency| {
                let mut admittance = Admittance::new();
                model
                    .stamp(frequency, |row, col, re, im| {
                        *admittance.entry((row, col)).or_default() += Complex64::new(re, im);
                    })
                    .unwrap_or_else(|error| panic!("{} at {frequency} Hz: {error}", self.source));
                admittance
            })
            .collect()
    }
}

fn assert_close(label: &str, frequency: f64, got: &Admittance, want: &Admittance, tolerance: f64) {
    let scale = want
        .values()
        .chain(got.values())
        .map(|value| value.norm())
        .fold(0.0, f64::max)
        .max(f64::MIN_POSITIVE);
    for key in want.keys().chain(got.keys()) {
        let g = got.get(key).copied().unwrap_or_default();
        let w = want.get(key).copied().unwrap_or_default();
        assert!(
            (g - w).norm() <= tolerance * scale,
            "{label} at {frequency} Hz, entry {key:?}: measured {g}, expected {w}"
        );
    }
}

/// `I(a,b) <+ f(V(a,b))` with `f` linear and transfer `h`: the admittance is
/// `h` on the diagonal and `-h` off it.
fn branch_admittance(h: Complex64) -> Admittance {
    BTreeMap::from([((0, 0), h), ((0, 1), -h), ((1, 0), -h), ((1, 1), h)])
}

fn jw(frequency: f64) -> Complex64 {
    Complex64::new(0.0, TAU * frequency)
}

#[test]
fn a_stamp_callback_can_evaluate_another_frequency_without_clobbering_the_outer_stamp() {
    let fixture = Fixture::two_terminal("I(a,b)<+ddt(ddt(V(a,b)));");
    let model = fixture
        .device()
        .try_small_signal_model(fixture.bias)
        .unwrap();
    let mut outer = Admittance::new();
    model
        .stamp(2.0, |row, col, re, im| {
            let mut inner = Admittance::new();
            model
                .stamp(3.0, |i, j, g, b| {
                    *inner.entry((i, j)).or_default() += Complex64::new(g, b);
                })
                .unwrap();
            assert_close(
                "inner",
                3.0,
                &inner,
                &branch_admittance(jw(3.0) * jw(3.0)),
                1e-12,
            );
            *outer.entry((row, col)).or_default() += Complex64::new(re, im);
        })
        .unwrap();
    assert_close(
        "outer",
        2.0,
        &outer,
        &branch_admittance(jw(2.0) * jw(2.0)),
        1e-12,
    );
}

#[test]
fn stacked_input_gains_keep_their_range_until_after_the_operator() {
    for (gain, omega, expected) in [
        ("1e-250", 1e300, 1e-200),
        ("1e-160", 1e300, 1e-20),
        ("1e250", 1e-300, 1e200),
    ] {
        for (op, frequency, sign) in [("ddt", omega / TAU, 1.), ("idt", (1. / omega) / TAU, -1.)] {
            let ic = if op == "idt" { ",0" } else { "" };
            for body in [
                format!("I(q)<+{op}(a*(b*V(p)){ic});"),
                format!("x={op}(a*(b*V(p)){ic}); I(q)<+x;"),
                format!("x=b*V(p); y=a*x; I(q)<+{op}(y{ic});"),
            ] {
                let decl = format!("parameter real a={gain}, b={gain}; real x,y;");
                let fixture = DeviceFixture::compile(&module("p,q", &decl, &body));
                let mut device = fixture.device("X", &[1, 2]);
                device.begin_analysis(1);
                let model = device.try_small_signal_model(&[0., 0.]).unwrap();
                let mut slope = 0.;
                model
                    .stamp(frequency, |r, c, _, im| {
                        if (r, c) == (1, 0) {
                            slope += im;
                        }
                    })
                    .unwrap();
                assert!(
                    (slope / (sign * expected) - 1.).abs() < 5e-13,
                    "{gain}, {body}: {slope:e}"
                );
                if op == "idt" {
                    assert!(model.stamp(0., |_, _, _, _| {}).is_err(), "{gain}, {body}");
                }
            }
        }
    }
}

#[test]
fn products_outside_the_probe_range_reach_nested_operators() {
    for (input, omega, expected) in [
        ("ddt(ddt(a*(a*(a*V(p,q)))))", 1e300, -1e-150),
        ("ddt(ddt(-a*(a*(a*V(p,q)))))", 1e300, 1e-150),
        ("ddt(ddt(V(p,q)*(-a)*a*a))", 1e300, 1e-150),
        (
            "ddt(ddt(laplace_nd(V(p,q)*a*a*a,'{1},'{1})))",
            1e300,
            -1e-150,
        ),
        (
            "ddt(ddt(zi_nd(V(p,q)*a*a*a,'{1},'{1},1,0.25)))",
            1e300,
            -1e-150,
        ),
        (
            "ddt(ddt(absdelay(V(p,q)*a*a*a,1e-300)))",
            1e300,
            -1e-150 * 1_f64.cos(),
        ),
        ("ddt(ddt(V(p,q)/b/b/b))", 1e300, -1e-150),
        ("ddt(ddt(1e-250*(1e-250*(1e-250*V(p,q)))))", 1e300, -1e-150),
        ("idt(idt(V(p,q)*b*b*b,0),0)", 1e300, -1e150),
        ("idt(idt(a*(a*(a*V(p,q))),0),0)", 1e-300, -1e-150),
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "parameter real a=1e-250,b=1e250;",
            &format!("I(p,q)<+{input};"),
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.begin_analysis(1);
        let model = device.try_small_signal_model(&[0., 0.]).unwrap();
        let mut result = [[0.; 2]; 2];
        model
            .stamp(omega / TAU, |i, j, g, _| result[i][j] += g)
            .unwrap();
        for (i, row) in result.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                let target = if i == j { expected } else { -expected };
                assert!(
                    (v / target - 1.).abs() < 5e-13,
                    "{input} at ({i},{j}): {v:e}"
                );
            }
        }
    }
}

#[test]
fn bias_selected_gains_survive_compensating_scales_across_transfers() {
    let j = Complex64::i();
    for x in [-0.125_f64, 0.125] {
        for (expr, slope) in [
            ("ddt((1+x)**3.0)", j * (3.0 * (1.0 + x).powi(2))),
            ("ddt((1-x)**3.0)", -j * (3.0 * (1.0 - x).powi(2))),
            ("ddt(x*(1-2*(k&1)))", j * x.signum()),
            ("ddt(r[k+2])", j * x.signum()),
            (
                "laplace_nd((k>0 ? -x : x),'{1},'{1,1})",
                (1. - j) * (0.5 * x.signum()),
            ),
        ] {
            let fixture = DeviceFixture::compile(&module(
                "p,q",
                "parameter real a=1e-250,b=1e250; real x,r[2:3]; integer k;",
                &format!("x=V(p,q); k=(x<0); r[2]=x; r[3]=-x; I(p,q)<+{expr}*a*a*a*b*b*b;"),
            ));
            let mut device = fixture.device("X", &[1, 2]);
            device.begin_analysis(1);
            let mut ac = Admittance::new();
            device
                .try_stamp_small_signal_complex(&[x, 0.0], 1.0 / TAU, |r, c, g, b| {
                    *ac.entry((r, c)).or_default() += Complex64::new(g, b);
                })
                .unwrap();
            assert_close(expr, 1.0 / TAU, &ac, &branch_admittance(slope), 1e-12);
        }
    }
}

#[test]
fn compensating_gains_keep_their_slope_across_transfer_boundaries() {
    let j = Complex64::i();
    for (body, want, charge) in [
        (
            "I(p,q)<+laplace_nd(V(p,q),'{1},'{1,1})*a*b;",
            (1. - j) * 0.5,
            0.,
        ),
        ("I(p,q)<+absdelay(V(p,q),0.5)*a*b;", (-0.5 * j).exp(), 0.),
        ("I(p,q)<+idt(V(p,q),0)*a*b;", -j, 0.),
        ("I(p,q)<+ddt(V(p,q))*a*a*a*b*b*b;", j, 1.),
        (
            "x=V(p,q); I(p,q)<+exp(x)+ddt(tanh(x))*a*a*a*b*b*b;",
            1. + j,
            1.,
        ),
        (
            "x=V(p,q); I(p,q)<+2/(2+x)+ddt(x)*a*a*a*b*b*b;",
            -0.5 + j,
            1.,
        ),
        (
            "x=V(p,q); I(p,q)<+ddt(x)*a*a*a*b*b*b*pow(2+x,2);",
            4. * j,
            4.,
        ),
        ("I(p,q)<+tanh(ddt(V(p,q))*a*a*a)*b*b*b;", j, 1.),
        (
            "x=V(p,q); I(p,q)<+tanh((ddt(x)+ddt(2*x))*a*a*a)*b*b*b;",
            3. * j,
            3.,
        ),
        (
            "x=$rtoi(1.0); I(p,q)<+ddt(V(p,q))*a*b*sqrt(max(abs(x+3),1));",
            2. * j,
            2.,
        ),
        (
            "x=absdelay(V(p,q)*a*a*a,1,0.5); I(p,q)<+sin(x)*b*b*b;",
            (-0.5 * j).exp(),
            0.,
        ),
        ("I(p,q)<+atan(idt(V(p,q)*b*b*b,2))*a*a*a;", -0.2 * j, 0.),
        (
            "I(p,q)<+sin(laplace_nd(V(p,q)*a*a*a,'{2},'{1,1}))*b*b*b;",
            1. - j,
            0.,
        ),
        (
            "I(p,q)<+sin(zi_nd(V(p,q)*a*a*a,'{2},'{1},1,0.125))*b*b*b;",
            Complex64::new(2., 0.),
            0.,
        ),
        // The DC path still rounds at each scalar multiplication.
        ("I(p,q)<+V(p,q)*a*a*a*b*b*b;", 0. * j, 0.),
        ("I(p,q)<+V(p,q)*a*a*a*b*b*b+ddt(V(p,q))*a*a*a*b*b*b;", j, 1.),
        (
            "I(p,q)<+V(p,q)*a*b*a*b*a*b+ddt(V(p,q))*a*a*a*b*b*b;",
            1. + j,
            1.,
        ),
        ("I(p,q)<+ddt(V(p,q))*b*b*b*a*a*a;", j, 1.),
        (
            "x=V(p,q); I(p,q)<+(ddt(x)+2*ddt(x))*a*a*a*b*b*b;",
            3. * j,
            3.,
        ),
        ("x=V(p,q); I(p,q)<+ddt((x-2*x)*a*a*a)*b*b*b;", -j, -1.),
        (
            "x=V(p,q); I(p,q)<+ddt((ddt(x)+2*x)*a*a*a)*b*b*b;",
            j * j + 2. * j,
            2.,
        ),
        ("x=ddt(V(p,q)); I(p,q)<+(x-3*x)*b*b*b*a*a*a;", -2. * j, -2.),
        ("I(p,q)<+ddt(V(p,q)*a*a*a)*b*b*b;", j, 1.),
        ("I(p,q)<+ddt(V(p,q)*b*b*b)*a*a*a;", j, 1.),
        ("x=ddt(V(p,q)); I(p,q)<+x*a*a*a*b*b*b;", j, 1.),
        ("I(p,q)<+ddt(ddt(V(p,q))*a*a*a)*b*b*b;", j * j, 0.),
        ("I(p,q)<+ddt(ddt(V(p,q))/b/b/b)*b*b*b;", j * j, 0.),
        ("I(p,q)<+idt(V(p,q)*a*a*a,0)*b*b*b;", -j, 0.),
        ("I(p,q)<+ddt(V(p,q)*(a*a))*b*b;", 0. * j, 0.),
        ("I(p,q)<+3*V(p,q)-ddt(V(p,q))*a*a*a*b*b*b;", 3. - j, -1.),
        ("I(p,q)<+ddt(V(p,q))*b*b*b*a*a*a+2*ddt(V(p,q));", 3. * j, 3.),
        (
            "I(p,q)<+absdelay(ddt(V(p,q))*a*a*a*b*b*b,1,0.25);",
            j * (-0.25 * j).exp(),
            0.,
        ),
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "parameter real a=1e-250,b=1e250; real x;",
            body,
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.begin_analysis(1);
        let mut ac = Admittance::new();
        device
            .try_small_signal_model(&[0., 0.])
            .unwrap()
            .stamp(1. / TAU, |r, c, re, im| {
                *ac.entry((r, c)).or_default() += Complex64::new(re, im);
            })
            .unwrap();
        assert_close(body, 1. / TAU, &ac, &branch_admittance(want), 1e-12);
        let mut direct = 0.;
        device
            .try_stamp_reactive(&[0., 0.], |r, c, v| {
                if (r, c) == (0, 0) {
                    direct += v;
                }
            })
            .unwrap();
        assert!((direct - charge).abs() < 1e-12, "{body}: {direct}");
    }
}

#[test]
fn transfer_bias_tracks_the_current_temperature() {
    let fixture = DeviceFixture::compile(&module(
        "p,q",
        "parameter real a=1e-250,b=1e250; real t;",
        "t=$temperature; I(p,q)<+ddt(V(p,q))*a*a*a*sqrt(max(abs(t+4),1))*b*b*b;",
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.begin_analysis(1);
    for (temp, want) in [(320., 18.), (285., 17.)] {
        device.set_temperature(temp);
        let mut gain = 0.;
        device
            .try_stamp_small_signal_complex(&[0., 0.], 1. / TAU, |r, c, _, b| {
                if (r, c) == (0, 0) {
                    gain += b;
                }
            })
            .unwrap();
        assert!((gain - want).abs() < 1e-12, "{temp}: {gain}");
    }
}

#[test]
fn scaled_transfers_keep_the_bias_of_neighboring_nonlinear_terms() {
    let fixture = DeviceFixture::compile(&module(
        "p,q",
        "parameter real a=1e-250,b=1e250; real x;",
        "x=V(p,q); I(p,q)<+sin(x)+x*x+ddt(x*x)*a*a*a*b*b*b*(x>0 ? 3 : -2);",
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.begin_analysis(1);
    for bias in [0.5_f64, -1.25, 0.] {
        let mut ac = Admittance::new();
        let v = [bias, 0.];
        device
            .try_small_signal_model(&v)
            .unwrap()
            .stamp(1. / TAU, |r, c, re, im| {
                *ac.entry((r, c)).or_default() += Complex64::new(re, im);
            })
            .unwrap();
        let gain = if bias > 0. { 3. } else { -2. };
        let want = Complex64::new(bias.cos() + 2. * bias, 2. * bias * gain);
        assert_close(
            "nonlinear bias",
            1. / TAU,
            &ac,
            &branch_admittance(want),
            1e-12,
        );
        let mut charge = 0.;
        device
            .try_stamp_reactive(&v, |r, c, x| {
                if (r, c) == (0, 0) {
                    charge += x
                }
            })
            .unwrap();
        assert!((charge - want.im).abs() < 1e-12, "{bias}: {charge}");
    }
}

#[test]
fn recovered_transfer_scales_current_and_voltage_stamps_independently() {
    let stamp = |gain: &str| {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "real x; parameter real a=1e-250,b=1e250;",
            &format!("x=ddt(V(q)); V(p)<+x{gain}; I(q)<+x{gain}+V(p);"),
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.set_branch_current_indices(&[3]);
        device.set_multiplicity(7.);
        device.begin_analysis(1);
        let mut ac = Admittance::new();
        device
            .try_small_signal_model(&[0.; 3])
            .unwrap()
            .stamp(1. / TAU, |r, c, re, im| {
                *ac.entry((r, c)).or_default() += Complex64::new(re, im);
            })
            .unwrap();
        ac
    };
    let reference = stamp("");
    assert_eq!(reference[&(1, 1)].im, 7.);
    assert_eq!(reference[&(2, 1)].im.abs(), 1.);
    assert_close(
        "recovered branch",
        1. / TAU,
        &stamp("*a*a*a*b*b*b"),
        &reference,
        1e-12,
    );
}

#[test]
fn an_integrator_with_a_wide_slope_has_no_direct_charge() {
    let fixture = DeviceFixture::compile(&module(
        "p,q",
        "parameter real b=1e250;",
        "I(p,q)<+idt(idt(V(p,q)*b*b*b,0),0);",
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.begin_analysis(1);
    let mut writes = 0;
    device
        .try_stamp_reactive(&[0., 0.], |_, _, _| writes += 1)
        .unwrap();
    assert_eq!(writes, 0);
    assert!(
        device
            .try_stamp_reactive(&[1., 0.], |_, _, _| writes += 1)
            .is_err()
    );
    assert_eq!(writes, 0);
}

#[test]
fn extended_gains_survive_assignment_boundaries_and_keep_their_sign() {
    for body in [
        "x=a*V(p,q); y=x/b; z=a*y; I(p)<+ddt(ddt(z));",
        "x=ddt(a*(a*(a*V(p,q)))); I(p)<+ddt(x);",
        "x=a*V(p,q); y=a*x; x=0; I(p)<+ddt(ddt(a*y));",
        "x=a*V(p,q); y=a*x; z=a*y; I(p)<+ddt(ddt(z))+ddt(ddt((a*a)*x));",
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "parameter real a=1e-250,b=1e250; real x,y,z;",
            body,
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.begin_analysis(1);
        let model = device.try_small_signal_model(&[0., 0.]).unwrap();
        let mut result = [0.; 2];
        model
            .stamp(1e300 / TAU, |i, j, g, _| {
                if i == 0 {
                    result[j] += g
                }
            })
            .unwrap();
        for (v, expected) in result.into_iter().zip([-1e-150, 1e-150]) {
            assert!((v / expected - 1.).abs() < 5e-13, "{body}: {v:e}");
        }
    }
}

#[test]
fn scaled_input_replay_preserves_authored_rounding_and_independent_feeds() {
    for (expr, real, imag) in [
        ("ddt(a*b*V(p))", 0., 0.),
        ("idt(a*b*V(p),0)", 0., 0.),
        ("ddt(a*(b*V(p))+1e-300*ddt(V(p)))", -1e300, 1e-200),
        ("ddt(1e250*(a*(b*V(p))))", 0., 1e50),
        ("V(p)+ddt(a*(b*V(p)))", 1., 1e-200),
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "parameter real a=1e-250,b=1e-250;",
            &format!("I(q)<+{expr};"),
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.begin_analysis(1);
        let model = device.try_small_signal_model(&[0., 0.]).unwrap();
        let mut y = Complex64::default();
        model
            .stamp(1e300 / TAU, |r, c, re, im| {
                if (r, c) == (1, 0) {
                    y += Complex64::new(re, im);
                }
            })
            .unwrap();
        for (part, expected) in [(y.re, real), (y.im, imag)] {
            assert!(
                (part - expected).abs() <= 5e-13 * expected.abs(),
                "{expr}: {y}"
            );
        }
        if expr.starts_with("idt") {
            model
                .stamp(0., |_, _, _, _| {})
                .expect("the authored scalar a*b already rounded to zero");
        }
    }
    let fixture = DeviceFixture::compile(&module(
        "p,q",
        "parameter real a=1e-160,b=1e-160;",
        "I(q)<+ddt(1e250*(a*(b*V(p))));",
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.begin_analysis(1);
    let model = device.try_small_signal_model(&[0., 0.]).unwrap();
    let mut slope = 0.;
    model
        .stamp(1e70 / TAU, |r, c, _, im| {
            if (r, c) == (1, 0) {
                slope += im;
            }
        })
        .unwrap();
    assert!((slope - 1.).abs() < 5e-13, "{slope}");
    let mut capacitance = 0.;
    device
        .try_stamp_reactive(&[0., 0.], |r, c, value| {
            if (r, c) == (1, 0) {
                capacitance += value;
            }
        })
        .unwrap();
    assert!((capacitance / 1e-70 - 1.).abs() < 5e-13, "{capacitance}");
    let descriptor = device.try_small_signal_descriptor(&[0., 0.]).unwrap();
    assert!(
        descriptor
            .entries
            .iter()
            .any(|e| (e.c / 1e-70 - 1.).abs() < 5e-13)
    );
}

#[test]
fn tiny_nested_feeds_survive_cancellation_of_the_direct_term() {
    let frequencies = [1e9 / TAU, 2e9 / TAU];
    for (gain, coupling) in [
        ("1e18", "1e-36"),
        ("1e17", "1e-35"),
        ("1e42", "1e-60"),
        ("1e100", "1e-118"),
        ("1e200", "1e-218"),
    ] {
        let body = format!("I(a,b)<+{gain}*(ddt(V(a,b)+{coupling}*ddt(V(a,b)))-ddt(V(a,b)));");
        let fixture = Fixture::two_terminal(&body);
        for (f, y) in frequencies.into_iter().zip(fixture.measured(&frequencies)) {
            assert_close(
                &body,
                f,
                &y,
                &branch_admittance(1e-18 * jw(f) * jw(f)),
                1e-12,
            );
        }
    }
}

#[test]
fn a_large_direct_slope_cannot_erase_the_other_quadrature() {
    let frequency = 1e180 / TAU;
    for body in [
        "I(a,b)<+1e200*V(a,b)+1e-180*ddt(V(a,b));",
        "x=ddt(V(a,b)); y=1e200*V(a,b)+1e-180*x; I(a,b)<+y;",
        "I(a,b)<+1e200*V(a,b); I(a,b)<+1e-180*ddt(V(a,b));",
        "I(a,b)<+1e-180*ddt(V(a,b)); I(a,b)<+1e200*V(a,b);",
    ] {
        let fixture = Fixture::two_terminal(body);
        let mut device = fixture.device();
        for _ in 0..2 {
            let model = device.try_small_signal_model(fixture.bias).unwrap();
            let mut actual = Admittance::new();
            model
                .stamp(frequency, |row, col, re, im| {
                    *actual.entry((row, col)).or_default() += Complex64::new(re, im);
                })
                .unwrap();
            for (key, sign) in branch_admittance(Complex64::new(1., 0.)) {
                let y = actual[&key];
                assert_eq!(y.re, 1e200 * sign.re);
                assert!((y.im - sign.re).abs() < 1e-13, "{body} {key:?} {y:?}");
            }
        }
    }
}

#[test]
fn isolated_ac_probes_preserve_physical_ddx_readbacks_and_product_rules() {
    for (body, omega, real, imag) in [
        (
            "I(a,b)<+1e150*V(a,b)+1e-100*ddt(V(a,b))*1e-100;",
            1e200,
            1e150,
            1.,
        ),
        (
            "I(a,b)<+V(a,b)+1e-130*ddt(V(a,b))*1e-130*1e-110;",
            1e180,
            1.,
            1e-190,
        ),
        (
            "I(a,b)<+1e50*V(a,b)*exp(1e-170*ddt(V(a,b))*1e-170);",
            1e290,
            1e50,
            0.75,
        ),
        (
            "x=V(a,b)*V(a,b); y=ddx(x,V(a,b)); I(a,b)<+1e200*V(a,b)+1e-180*y*ddt(V(a,b));",
            1e180,
            1e200,
            1.5,
        ),
        (
            "x=V(a,b); y=ddx(x*x,V(a,b)); x=ddt(V(a,b)); I(a,b)<+1e200*V(a,b)+1e-180*y*x;",
            1e180,
            1e200,
            1.5,
        ),
        (
            "x=2*V(a,b); y=x*x; I(a,b)<+1e200*V(a,b)+ddx(y,V(a,b))*ddt(V(a,b))*1e-180;",
            1e180,
            1e200,
            6.,
        ),
        (
            "I(a,b)<+1e200*V(a,b)+ddx(V(a,b)*V(a,b),V(a,b))*ddt(V(a,b))*1e-180;",
            1e180,
            1e200,
            1.5,
        ),
    ] {
        let actual = Fixture::two_terminal(body).measured(&[omega / TAU]);
        for (key, sign) in branch_admittance(Complex64::new(1., 0.)) {
            let gain = actual[0][&key];
            assert!(
                (gain.re / real - sign.re).abs() < 1e-12
                    && (gain.im / imag - sign.re).abs() < 1e-12,
                "{body} {key:?} {gain:?}"
            );
        }
    }
}

#[test]
fn a_direct_operator_input_cannot_mask_an_extreme_feed() {
    for (body, omega) in [
        (
            "I(a,b)<+ddt(1e-150*ddt(V(a,b))*1e-210+V(a,b))-ddt(V(a,b));",
            1e180,
        ),
        (
            "I(a,b)<+ddt(1e-150*ddt(V(a,b))*1e-210+V(a,b))-ddt(V(a,b))+ddx(V(a),V(a));",
            1e180,
        ),
        (
            "I(a,b)<+idt(1e-150*idt(V(a,b),0)*1e-210+V(a,b),0)-idt(V(a,b),0);",
            1e-180,
        ),
    ] {
        let fixture = Fixture::two_terminal(body);
        let f = omega / TAU;
        let actual = fixture.measured(&[f]);
        assert_close(
            body,
            f,
            &actual[0],
            &branch_admittance(Complex64::new(-1., 0.)),
            1e-13,
        );
    }
}

#[test]
fn checked_filter_partials_use_dc_gain_in_coefficients_and_selectors() {
    for (expression, gain) in [
        ("ddx(absdelay(V(a,b),0.5),V(a,b))", 1.),
        ("ddx(laplace_nd(V(a,b),'{2},'{1,1}),V(a,b))", 2.),
        ("ddx(zi_nd(V(a,b),'{1},'{1,-0.5},1,0.1),V(a,b))", 2.),
        ("(ddx(absdelay(V(a,b),0.5),V(a,b))>0.5?7:2)", 7.),
        (
            "ddx(laplace_nd(absdelay(V(a,b),0.25),'{3},'{2,1}),V(a,b))",
            1.5,
        ),
    ] {
        let body = format!("I(a,b)<+{expression}*ddt(V(a,b));");
        let frequencies = [0.23 / TAU, 1. / TAU, 3.];
        let actual = Fixture::two_terminal(&body).measured(&frequencies);
        for (frequency, y) in frequencies.into_iter().zip(actual) {
            assert_close(
                &body,
                frequency,
                &y,
                &branch_admittance(jw(frequency) * gain),
                1e-12,
            );
        }
    }
}

#[test]
fn products_of_tangents_retain_static_linear_and_higher_frequency_terms() {
    let bias = 0.75_f64;
    let root = 0.375 / bias.powf(2.5);
    let angle = (6. * bias * bias - 2.) / (1. + bias * bias).powi(3);
    for (body, [g, c, quadratic, cubic]) in [
        ("I(a,b)<+ddx(V(a,b)*ddt(V(a,b)),V(a,b));", [0., 2., 0., 0.]),
        (
            "I(a,b)<+ddx(ddt(V(a,b))*ddt(V(a,b)),V(a,b));",
            [0., 0., 2., 0.],
        ),
        (
            "x=V(a,b)+ddt(V(a,b)); I(a,b)<+ddx(x*x,V(a,b));",
            [2., 4., 2., 0.],
        ),
        (
            "x=V(a,b)+ddt(V(a,b)); I(a,b)<+ddx(ddx(sqrt(x),V(a,b)),V(a,b));",
            [root, 3. * root, 3. * root, root],
        ),
        (
            "x=V(a,b)+ddt(V(a,b)); I(a,b)<+ddx(ddx(atan(x),V(a,b)),V(a,b));",
            [angle, 3. * angle, 3. * angle, angle],
        ),
        // The first derivative has no DC component. Repeatedly shifting
        // its nonzero AC coefficient would overflow or underflow.
        (
            "x=1+ddt(V(a,b)); I(a,b)<+ddx(ddx(sqrt(x),V(a,b)),V(a,b));",
            [0., 0., 0., 0.375],
        ),
    ] {
        let fixture = Fixture::two_terminal(body);
        let frequencies = [0.23 / TAU, 1. / TAU, 3.];
        let actual = fixture.measured(&frequencies);
        for (f, y) in frequencies.into_iter().zip(actual) {
            let s = jw(f);
            let expected = g + s * (c + s * (quadratic + s * cubic));
            assert_close(body, f, &y, &branch_admittance(expected), 2e-12);
        }
        let mut slopes = Admittance::new();
        fixture
            .device()
            .try_stamp_reactive(fixture.bias, |r, k, value| {
                *slopes.entry((r, k)).or_default() += Complex64::new(value, 0.);
            })
            .unwrap();
        assert_close(
            body,
            0.,
            &slopes,
            &branch_admittance(Complex64::new(c, 0.)),
            2e-12,
        );
    }
}

#[test]
fn subnormal_bias_slope_keeps_both_terms_of_the_ac_cross_product() {
    for (func, curvature) in [("sqrt(x)", -0.25), ("pow(x,0.5)", -0.25), ("atan(x)", -0.5)] {
        for slope in [1.0, 1e100] {
            let body =
                format!("x=1+1e-310*V(a,b)+ddt({slope:e}*V(a,b)); I(a,b)<+ddx({func},V(a,b));");
            let y = Fixture::two_terminal(&body).measured(&[1. / TAU])[0][&(0, 0)];
            // f''(1) * (a + j b)^2. Compare components independently so
            // the large real part cannot hide a lost a*b product.
            let re = -curvature * slope * slope;
            let im = curvature * 2. * 1e-310 * slope;
            assert!((y.re / re - 1.).abs() < 2e-12, "{body} returned {y}");
            assert!((y.im / im - 1.).abs() < 2e-12, "{body} returned {y}");
        }
    }
}

#[test]
fn tanh_balancing_scale_is_frozen_at_bias_in_each_derivative() {
    for (drive, gain, offset, delay) in [
        ("V(a,b)", 1., 0., 0.),
        ("4*V(a,b)", 4., 0., 0.),
        ("1", 0., 1., 0.),
        ("absdelay(V(a,b),0.08)", 1., 0., 0.08),
    ] {
        let t = (0.75_f64 * gain + offset).tanh();
        let slope = 1. - t * t;
        for (expr, order, factor) in [
            ("ddx(tanh(x),V(a,b))", 2, -2. * t * slope),
            (
                "ddx(ddx(tanh(x),V(a,b)),V(a,b))",
                3,
                2. * slope * (3. * t * t - 1.),
            ),
        ] {
            let body = format!("x={drive}+ddt(V(a,b)); I(a,b)<+{expr};");
            let fixture = Fixture::two_terminal(&body);
            let frequencies = [0.23 / TAU, 1. / TAU, 3.];
            for (f, y) in frequencies.into_iter().zip(fixture.measured(&frequencies)) {
                let s = jw(f);
                let a = gain * (-s * delay).exp() + s;
                let expected = factor * a.powu(order);
                assert_close(&body, f, &y, &branch_admittance(expected), 2e-12);
            }
        }
    }
}

#[test]
fn a_reactive_term_survives_cancellation_inside_the_transfer() {
    for scale in [100, 200, 290] {
        let body = format!("I(a,b)<+1e{scale}*(V(a,b)+1e-{scale}*ddt(V(a,b)))-1e{scale}*V(a,b);");
        let frequency = 1.0 / TAU;
        let y = Fixture::two_terminal(&body).measured(&[frequency]);
        assert_close(
            &body,
            frequency,
            &y[0],
            &branch_admittance(jw(frequency)),
            1e-12,
        );
    }
}

#[test]
fn other_driven_cuts_cannot_hide_a_canceled_feedthrough() {
    let frequency = 1.0 / TAU;
    for other in ["ddt(V(b))", "1e200*ddt(V(b))", "1e-200*ddt(1e200*V(b))"] {
        for (expression, expected) in [
            ("1e290*(V(a)+1e-290*x)-1e290*V(a)", Complex64::i()),
            (
                "1e200*(ddt(V(a)+1e-200*x)-ddt(V(a)))",
                Complex64::new(-1., 0.),
            ),
        ] {
            let body = format!("x=ddt(V(a)); I(a)<+{expression}+{other};");
            let fixture = Fixture::two_terminal(&body);
            let admittance = &fixture.measured(&[frequency])[0];
            let gain = admittance.get(&(0, 0)).copied().unwrap_or_default();
            assert!((gain - expected).norm() < 1e-12, "{body} returned {gain}");
            let mut c = 0.;
            fixture
                .device()
                .try_stamp_reactive(fixture.bias, |r, col, v| {
                    if (r, col) == (0, 0) {
                        c += v;
                    }
                })
                .unwrap();
            assert!((c - expected.im).abs() < 1e-12, "{body} returned C={c}");
        }
    }
}

#[test]
fn direct_charge_sums_keep_each_output_weight_and_its_static_term() {
    for (body, cap) in [
        (
            "x=ddt(V(p,q)*a); I(p,q)<+3*V(p,q)+x*b*c-ddt(V(p,q))*b*a;",
            24.,
        ),
        ("I(p,q)<+3*V(p,q)+ddt(V(p,q))*a*b-ddt(V(p,q))*b*a;", 0.),
        (
            "I(p,q)<+3*V(p,q)+ddt(V(p,q))*a*h+ddt(V(p,q))*a*b-ddt(V(p,q))*h*a;",
            6.,
        ),
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            "real x; parameter real a=2,b=3,c=5,h=1e25;",
            body,
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.set_multiplicity(7.);
        device.begin_analysis(1);
        let bias = [0.25, -0.5];
        let model = device.try_small_signal_model(&bias).unwrap();
        let mut reactive = Admittance::new();
        device
            .try_stamp_reactive(&bias, |row, col, v| {
                *reactive.entry((row, col)).or_default() += Complex64::new(0., v);
            })
            .unwrap();
        assert_close(
            body,
            1. / TAU,
            &reactive,
            &branch_admittance(Complex64::new(0., 7. * cap)),
            1e-12,
        );
        for omega in [0., 1., 2.] {
            let mut ac = Admittance::new();
            model
                .stamp(omega / TAU, |r, c, re, im| {
                    *ac.entry((r, c)).or_default() += Complex64::new(re, im);
                })
                .unwrap();
            assert_close(
                body,
                omega / TAU,
                &ac,
                &branch_admittance(Complex64::new(21., omega * 7. * cap)),
                1e-12,
            );
        }
    }
}

#[test]
fn opposing_charge_gains_retain_a_smaller_capacitance_in_both_apis() {
    let fixture = Fixture::two_terminal("I(a,b)<+1e18*ddt(V(a,b))+ddt(V(a,b))-1e18*ddt(V(a,b));");
    let mut c = Admittance::new();
    fixture
        .device()
        .try_stamp_reactive(fixture.bias, |r, col, value| {
            *c.entry((r, col)).or_default() += Complex64::new(0., value);
        })
        .unwrap();
    assert_eq!(c, branch_admittance(Complex64::i()));
    assert_eq!(fixture.measured(&[1. / TAU])[0], c);
}

#[test]
fn opposing_terms_cannot_hide_a_capacitance_on_an_otherwise_active_row() {
    for (suffix, expected) in [("+ddt(V(b))", 1e-20), ("+1e-20*ddt(V(a))", 2e-20)] {
        let body = format!("I(a)<+ddt(V(a))+1e-20*ddt(V(a))-ddt(V(a)){suffix};");
        let fixture = Fixture::two_terminal(&body);
        let mut c = 0.;
        fixture
            .device()
            .try_stamp_reactive(fixture.bias, |r, col, v| {
                if (r, col) == (0, 0) {
                    c += v;
                }
            })
            .unwrap();
        assert_eq!(c, expected);
        let ac = fixture.measured(&[1. / TAU]);
        assert_eq!(ac[0][&(0, 0)], Complex64::new(0., expected));
    }
}

#[test]
fn batched_charge_probes_distinguish_polarities_aliases_and_nested_calls() {
    for (body, expected) in [
        ("I(a)<+ddt(V(a,b))+ddt(2*V(a,b))+ddt(3*V(a,b));", 6.),
        ("I(a)<+ddt(1e20*V(a))+ddt(V(a))+ddt(-1e20*V(a));", 1.),
        (
            "I(a)<+ddt(2*V(a,b))*1e20+ddt(3*V(a))*2-ddt(4*V(a,b))*5e19;",
            6.,
        ),
        ("I(a)<+ddt(V(a))*2+3*ddt(2*V(a))-ddt(V(b))*5;", 8.),
        ("x=ddt(V(a)); y=ddt(V(a)); q=ddt(V(a)); I(a)<+x+y+q;", 3.),
        (
            "x=ddt(ddt(V(a))); y=ddt(V(a)); q=ddt(V(a)); I(a)<+x+y+q;",
            2.,
        ),
    ] {
        let fixture = Fixture::two_terminal(body);
        let mut c = 0.;
        fixture
            .device()
            .try_stamp_reactive(fixture.bias, |r, col, v| {
                if (r, col) == (0, 0) {
                    c += v;
                }
            })
            .unwrap();
        assert_eq!(c, expected, "{body}");
        assert_eq!(
            fixture.measured(&[1. / TAU])[0][&(0, 0)].im,
            expected,
            "{body}"
        );
    }
}

#[test]
fn parallel_charge_range_check_recovers_hidden_rounding_before_combining_entries() {
    for (factors, expected) in [
        ("a=0.5, b=2.0, k=1e-70", 6e-70),
        ("a=1e-160, b=1e-160, k=1e250", 6e-70),
    ] {
        let fixture = DeviceFixture::compile(&module(
            "p,q",
            &format!("parameter real {factors};"),
            "I(p)<+ddt(k*(a*(b*V(q))))+ddt(2e-70*V(q))+ddt(3e-70*V(q));",
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.begin_analysis(1);
        let bias = [0., 0.];
        let model = device.try_small_signal_model(&bias).unwrap();
        let mut c = 0.;
        let mut y = 0.;
        device
            .try_stamp_reactive(&bias, |i, j, v| {
                if (i, j) == (0, 1) {
                    c += v
                }
            })
            .unwrap();
        model
            .stamp(1e70 / TAU, |i, j, _, im| {
                if (i, j) == (0, 1) {
                    y += im
                }
            })
            .unwrap();
        assert!((c / expected - 1.).abs() < 5e-13, "{factors} C={c:e}");
        assert!(
            (y / (expected * 1e70) - 1.).abs() < 5e-13,
            "{factors} Y={y:e}"
        );
    }
}

#[test]
fn nested_transfers_keep_range_and_cancellation_to_the_final_entry() {
    for (expression, f, re, im) in [
        ("1e-200*ddt(1e200*ddt(V(a)))", 1e80, -TAU * TAU * 1e160, 0.),
        (
            "1e250*ddt(1e-250*ddt(V(a)))",
            1e-80,
            -TAU * TAU * 1e-160,
            0.,
        ),
        ("idt(1e-250*ddt(1e250*V(a)),0)", 1e160, 1., 0.),
        ("1e200*absdelay(V(a),1e-210)", 1e-200, 1e200, -TAU * 1e-210),
        (
            "1e308*laplace_nd(V(a), {1}, {1,1})",
            1e307,
            1e-306 / (TAU * TAU),
            -10. / TAU,
        ),
        (
            "1e200*zi_nd(V(a),{1,-1},{1},1)",
            1e-200,
            0.5 * TAU * TAU * 1e-200,
            TAU,
        ),
        ("1e250*ddt(1e100*V(a))", 1e-80, 0., TAU * 1e270),
        ("1e-250*ddt(1e-150*V(a))+ddt(V(b))", 1e100, 0., TAU * 1e-300),
        ("1e308*ddt(V(a))+1e308*ddt(V(a))", 1e-100, 0., TAU * 2e208),
        ("1e-308*ddt(V(a))", 1e308, 0., TAU),
        ("ddt(V(a))/1e-310", 1e-300, 0., TAU * (1e-300 / 1e-310)),
        ("1e200*ddt(V(a))*1e120", 1e-300, 0., TAU * 1e20),
        (
            "ddt(ddt(V(a))/1e-310)",
            1e-150,
            -TAU * TAU * (1e-300 / 1e-310),
            0.,
        ),
        ("ddt(1e-200*ddt(V(a))*1e-200)", 1e200, -TAU * TAU, 0.),
        ("1e-320*idt(V(a),0)", 1e-320, 0., -1. / TAU),
        (
            "ddt(ddt(V(a))+1e-20*ddt(V(a))-ddt(V(a)))",
            1. / TAU,
            -1e-20,
            0.,
        ),
        (
            "ddt(ddt(V(a)))+1e-20*ddt(ddt(V(a)))-ddt(ddt(V(a)))",
            1. / TAU,
            -1e-20,
            0.,
        ),
    ] {
        let fixture = Fixture::two_terminal(&format!("I(a)<+{expression};"));
        let got = fixture.measured(&[f])[0][&(0, 0)];
        for (value, want) in [(got.re, re), (got.im, im)] {
            assert!(
                (value - want).abs() <= 1e-14 * want.abs(),
                "{expression}: {got}"
            );
        }
    }
}

#[test]
fn overflowing_probe_retries_a_representable_transfer() {
    let body = "I(a,b)<+1e280*ddt(V(a,b));";
    let y = Fixture::two_terminal(body).measured(&[1.0]);
    assert_close(body, 1.0, &y[0], &branch_admittance(1e280 * jw(1.0)), 1e-12);
}

#[test]
fn a_delay_retains_the_exact_fraction_of_a_cycle_at_large_frequencies() {
    let body = "I(a,b)<+absdelay(V(a,b),1.0000000000000002);";
    let fixture = Fixture::two_terminal(body);
    // The delay is 1 + 2^-52. Each product rounds to an integer in f64.
    let cycles = (1_u64 << 52) as f64;
    for (factor, re, im) in [
        (1., 1., 0.),
        (1.25, 0., -1.),
        (1.5, -1., 0.),
        (1.75, 0., 1.),
    ] {
        let frequency = cycles * factor;
        let actual = fixture.measured(&[frequency]);
        assert_eq!(actual[0], branch_admittance(Complex64::new(re, im)));
    }
}

#[test]
fn each_operator_meets_its_closed_form() {
    let rational = |numerator: &[f64], denominator: &[f64], s: Complex64| {
        let polynomial = |coefficients: &[f64]| {
            coefficients
                .iter()
                .rev()
                .fold(Complex64::default(), |sum, &c| sum * s + c)
        };
        polynomial(numerator) / polynomial(denominator)
    };
    type Closed = Box<dyn Fn(f64) -> Complex64>;
    let cases: Vec<(&str, Closed)> = vec![
        (
            "I(a,b) <+ 0.5*V(a,b) + 1e-3*ddt(V(a,b));",
            Box::new(|f| 0.5 + 1e-3 * jw(f)),
        ),
        (
            "I(a,b) <+ 0.5*V(a,b) + 2*idt(V(a,b), 0.5);",
            Box::new(|f| 0.5 + 2.0 / jw(f)),
        ),
        (
            "I(a,b) <+ V(a,b) + 0.01*ddt(ddt(V(a,b)));",
            Box::new(|f| 1.0 + 0.01 * jw(f) * jw(f)),
        ),
        (
            "I(a,b) <+ V(a,b) + 0.25*ddt(idt(V(a,b), 0.0));",
            Box::new(|_| Complex64::new(1.25, 0.0)),
        ),
        (
            "I(a,b) <+ laplace_nd(V(a,b), '{1.0, 0.5}, '{1.0, 0.25, 0.01});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25, 0.01], jw(f))),
        ),
        (
            // A filter vector stays unpacked with either brace spelling,
            // but its eight-bit coefficient wraps before conversion to real.
            "I(a,b) <+ laplace_nd(V(a,b), {8'd1{8'd255+8'd2}}, '{1,0.25});",
            Box::new(move |f| rational(&[1.0], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ zi_nd(V(a,b), '{8'd255+8'd2}, {1,-0.25}, 0.125);",
            Box::new(move |f| {
                let z_inverse = Complex64::from_polar(1.0, -TAU * f * 0.125);
                rational(&[1.0], &[1.0, -0.25], z_inverse)
            }),
        ),
        (
            "I(a,b) <+ laplace_np(V(a,b), '{1.0, 0.5}, '{-4.0, 0.0});",
            // n(s)/(1 - s/p), the pole normalized at DC.
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ laplace_zd(V(a,b), '{-2.0, 0.0}, '{1.0, 0.25});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ laplace_zp(V(a,b), '{-2.0, 0.0}, '{-4.0, 0.0});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ V(a,b) + laplace_nd(laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}), '{2.0}, '{1.0, 0.05});",
            Box::new(move |f| {
                1.0 + rational(&[1.0], &[1.0, 0.1], jw(f)) * rational(&[2.0], &[1.0, 0.05], jw(f))
            }),
        ),
        (
            "I(a,b) <+ V(a,b) + absdelay(V(a,b), 1e-3);",
            Box::new(|f| 1.0 + Complex64::from_polar(1.0, -TAU * f * 1e-3)),
        ),
        (
            "I(a,b) <+ V(a,b) + absdelay(V(a,b), 2e-3, 5e-3);",
            Box::new(|f| 1.0 + Complex64::from_polar(1.0, -TAU * f * 2e-3)),
        ),
        (
            "I(a,b) <+ V(a,b) + zi_nd(V(a,b), '{1.0, 0.5}, '{1.0, -0.25}, 0.125);",
            Box::new(move |f| {
                let z_inverse = Complex64::from_polar(1.0, -TAU * f * 0.125);
                1.0 + rational(&[1.0, 0.5], &[1.0, -0.25], z_inverse)
            }),
        ),
        (
            "I(a,b) <+ V(a,b) + 3*slew(V(a,b), 1e6, -1e6);",
            Box::new(|_| Complex64::new(4.0, 0.0)),
        ),
    ];
    for (body, closed) in cases {
        let fixture = Fixture::two_terminal(body);
        for (frequency, admittance) in FREQUENCIES.iter().zip(fixture.measured(&FREQUENCIES)) {
            assert_close(
                body,
                *frequency,
                &admittance,
                &branch_admittance(closed(*frequency)),
                1e-12,
            );
        }
    }
}

/// `I(a,b) <+ f(V(a), V(b))` with partials `ya` and `yb`.
fn terminal_admittance(ya: Complex64, yb: Complex64) -> Admittance {
    BTreeMap::from([((0, 0), ya), ((0, 1), yb), ((1, 0), -ya), ((1, 1), -yb)])
}

type Expected = Box<dyn Fn(Complex64) -> Admittance>;

/// Operators composed with each other and with the bias: `V(a) = 0.25`,
/// `V(b) = -0.5`, so `V(a,b) = 0.75`.
#[test]
fn every_composition_meets_its_closed_form() {
    let rational = |numerator: &'static [f64], denominator: &'static [f64]| {
        move |s: Complex64| {
            let polynomial = |coefficients: &[f64]| {
                coefficients
                    .iter()
                    .rev()
                    .fold(Complex64::default(), |sum, &c| sum * s + c)
            };
            polynomial(numerator) / polynomial(denominator)
        }
    };
    let delay = |tau: f64| move |s: Complex64| (-s * tau).exp();
    let v = 0.75;
    let (va, vb) = (0.25, -0.5);
    let lowpass = rational(&[1.0], &[1.0, 0.1]);
    let lead = rational(&[1.0, 0.2], &[1.0, 0.1]);
    let squared = rational(&[1.0, 0.5], &[1.0, 0.25]);
    let branch =
        |h: fn(Complex64) -> Complex64| -> Expected { Box::new(move |s| branch_admittance(h(s))) };
    let cases: Vec<(&str, Expected)> = vec![
        (
            "I(a,b) <+ 2*ddt(V(a,b)) + absdelay(ddt(V(a,b)),1e-6);",
            branch(|s| (2.0 + (-s * 1e-6).exp()) * s),
        ),
        (
            "I(a,b) <+ laplace_nd(ddt(V(a,b)),{1},{1,0.5}); I(a,b)<+ddt(V(a,b));",
            branch(|s| s / (1.0 + 0.5 * s) + s),
        ),
        (
            "I(a,b) <+ V(a,b) + 3.0*transition(V(a,b), 0, 1e-9);",
            branch(|_| 4.0.into()),
        ),
        (
            "I(a,b) <+ V(a,b)/2 + idt(V(a,b), 0.5);",
            branch(|s| 0.5 + s.inv()),
        ),
        (
            "I(a,b) <+ V(a,b) + idtmod(V(a,b), 0.0, 1.0);",
            branch(|s| 1.0 + s.inv()),
        ),
        // The integral sits at its initial condition, inside the first
        // period, so the modulus contributes nothing.
        (
            "I(a,b) <+ V(a,b) + idtmod(V(a,b), 0.0, 1.0 + V(a,b)*V(a,b), -0.5);",
            branch(|s| 1.0 + s.inv()),
        ),
        (
            "I(a,b) <+ V(a,b) + slew(V(a,b), 1e6, -1e6);",
            branch(|_| 2.0.into()),
        ),
        (
            "I(a,b) <+ V(a,b) + 1e-15*ddt(V(a,b));",
            branch(|s| 1.0 + 1e-15 * s),
        ),
        (
            "I(a,b) <+ 1e9*V(a,b) + 1e-3*ddt(V(a,b));",
            branch(|s| 1e9 + 1e-3 * s),
        ),
        // `ddt` of a `laplace` operand directly is interpreter-only: the
        // native JIT refuses it when it builds the device.
        (
            "y = laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}); I(a,b) <+ V(a,b) + ddt(y);",
            Box::new(move |s| branch_admittance(1.0 + s * lowpass(s))),
        ),
        (
            "I(a,b) <+ V(a,b) + laplace_nd(ddt(V(a,b)), '{1.0}, '{1.0, 0.1});",
            Box::new(move |s| branch_admittance(1.0 + s * lowpass(s))),
        ),
        (
            "I(a,b) <+ V(a,b) + 0.25*idt(ddt(V(a,b)), 0.0);",
            branch(|_| 1.25.into()),
        ),
        (
            "y = laplace_nd(V(a,b)*V(a,b), '{1.0, 0.5}, '{1.0, 0.25}); I(a,b) <+ y;",
            Box::new(move |s| branch_admittance(2.0 * v * squared(s))),
        ),
        (
            "q = idt(V(a,b)*V(a,b), 0.0); I(a,b) <+ V(a,b) + q/2;",
            Box::new(move |s| branch_admittance(1.0 + v / s)),
        ),
        (
            "x = ddt(ddt(V(a,b))); I(a,b) <+ V(a,b) + 0.01*x;",
            branch(|s| 1.0 + 0.01 * s * s),
        ),
        (
            "x = ddt(V(a,b)); I(a,b) <+ V(a,b) + 0.01*ddt(x);",
            branch(|s| 1.0 + 0.01 * s * s),
        ),
        // The filter's operating point is its DC gain times `V(a)`.
        (
            "y = laplace_nd(V(a), '{1.0}, '{1.0, 0.1}); I(a,b) <+ y; I(b) <+ 3*y*V(b);",
            Box::new(move |s| {
                let h = lowpass(s);
                BTreeMap::from([
                    ((0, 0), h),
                    ((0, 1), Complex64::default()),
                    ((1, 0), -h + 3.0 * vb * h),
                    ((1, 1), Complex64::from(3.0 * va)),
                ])
            }),
        ),
        (
            "I(a,b) <+ V(b)*laplace_nd(V(a), '{1.0, 0.2}, '{1.0, 0.1});",
            Box::new(move |s| terminal_admittance(vb * lead(s), va.into())),
        ),
        (
            "I(a,b) <+ V(a,b)*V(a,b) + ddt(1e-3*V(a,b)*V(a,b)) + 1e-3*ddt(V(a)*V(b));",
            Box::new(move |s| {
                let common = 2.0 * v + 2e-3 * v * s;
                terminal_admittance(common + 1e-3 * vb * s, -common + 1e-3 * va * s)
            }),
        ),
        (
            "I(a,b) <+ V(a,b) + ddt((V(a,b) > 0 ? 1e-3 : 1e-2)*V(a,b)*V(a,b));",
            Box::new(move |s| branch_admittance(1.0 + 2e-3 * v * s)),
        ),
        (
            "I(a,b) <+ V(a,b) + absdelay(V(a,b)*V(a,b), 1e-3) + zi_zp(V(a), '{0.5, 0.0}, '{0.25, 0.0}, 0.125);",
            Box::new(move |s| {
                let h = 1.0 + 2.0 * v * delay(1e-3)(s);
                let z_inverse = delay(0.125)(s);
                let filter = (1.0 - 0.5 * z_inverse) / (1.0 - 0.25 * z_inverse);
                terminal_admittance(h + filter, -h)
            }),
        ),
        (
            "x = absdelay(V(a,b), 1e-3); I(a,b) <+ V(a,b) + ddt(1e-3*x);",
            Box::new(move |s| branch_admittance(1.0 + 1e-3 * s * delay(1e-3)(s))),
        ),
    ];
    for (body, expected) in cases {
        check(body, &Fixture::two_terminal(body), expected);
    }
    check(
        "laplace on an internal node",
        &Fixture {
            source: module(
                "a, b",
                "electrical x;",
                "I(x) <+ V(x) - laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}); I(a,b) <+ V(x)/2 + ddt(1e-3*V(x));",
            ),
            nodes: &[1, 2],
            internal: &[3],
            branches: &[],
            bias: &[0.25, -0.5, 0.75],
        },
        Box::new(move |s| {
            let h = lowpass(s);
            let y = 0.5 + 1e-3 * s;
            let zero = Complex64::default();
            BTreeMap::from([
                ((0, 0), zero),
                ((0, 1), zero),
                ((0, 2), y),
                ((1, 0), zero),
                ((1, 1), zero),
                ((1, 2), -y),
                ((2, 0), -h),
                ((2, 1), h),
                ((2, 2), Complex64::from(1.0)),
            ])
        }),
    );
    // The branch row reads `V(o) - laplace(V(i)) - idt(I(o))/2 = 0`.
    check(
        "laplace driving a potential contribution",
        &Fixture {
            source: module(
                "i, o",
                "",
                "V(o) <+ laplace_nd(V(i), '{2.0}, '{1.0, 0.1}) + 0.5*idt(I(o), 0.0);",
            ),
            nodes: &[1, 2],
            internal: &[],
            branches: &[3],
            bias: &[0.25, 0.5, 1e-3],
        },
        Box::new(move |s| {
            BTreeMap::from([
                ((1, 2), Complex64::from(1.0)),
                ((2, 0), -2.0 * lowpass(s)),
                ((2, 1), Complex64::from(1.0)),
                ((2, 2), -0.5 / s),
            ])
        }),
    );
}

/// The measured admittance against `expected(s)` from DC (where nothing
/// integrates) to 1 MHz.
fn check(label: &str, fixture: &Fixture, expected: Expected) {
    let frequencies = [0.0, 0.01, 0.3, 1.0, 3.0, 50.0, 1e6];
    let integral = fixture.source.contains("idt");
    let frequencies = if integral {
        &frequencies[1..]
    } else {
        &frequencies[..]
    };
    for (frequency, got) in frequencies.iter().zip(fixture.measured(frequencies)) {
        assert_close(label, *frequency, &got, &expected(jw(*frequency)), 1e-11);
    }
}

#[test]
fn ddx_reads_the_operating_point_while_its_outer_derivative_follows_the_probe() {
    // At V(a,b) = .75 the primal ddt and the value of its ddx are
    // zero. Only the outer derivative of ddx contributes 2*s here.
    for (body, weight) in [
        ("I(a,b)<+ddx(ddt(V(a,b)*V(a,b)),V(a,b))*V(a,b);", 1.5),
        ("x=ddx(ddt(V(a,b)*V(a,b)),V(a,b)); I(a,b)<+x*V(a,b);", 1.5),
        ("x=ddt(V(a,b)*V(a,b)); I(a,b)<+ddx(x,V(a,b))*V(a,b);", 1.5),
        // The same derivative shadow also drives its own stamp.
        ("x=ddt(V(a,b)*V(a,b)); I(a,b)<+x+ddx(x,V(a,b))*V(a,b);", 3.),
        (
            "I(a,b)<+((ddx(ddt(V(a,b)),V(a,b))>1e100)?7:2)*ddt(V(a,b));",
            2.,
        ),
    ] {
        check(
            body,
            &Fixture::two_terminal(body),
            Box::new(move |s| branch_admittance(weight * s)),
        );
    }
}

#[test]
fn an_integral_is_refused_at_dc_only_where_a_signal_reaches_it() {
    let fixture = Fixture::two_terminal("I(a,b) <+ V(a,b) + idt(V(a,b), 0.5);");
    let model = fixture
        .device()
        .try_small_signal_model(fixture.bias)
        .unwrap();
    let error = model.stamp(0.0, |_, _, _, _| {}).unwrap_err();
    assert!(error.to_string().contains("zero frequency"), "{error}");

    for input in ["1.0", "(V(a,b)-0.75)*(V(a,b)-0.75)", "V(a)-V(a)"] {
        let fixture = Fixture::two_terminal(&format!("I(a,b) <+ V(a,b) + idt({input}, 0.5);"));
        let admittance = &fixture.measured(&[0.0])[0];
        assert_close(input, 0.0, admittance, &branch_admittance(1.0.into()), 0.0);
    }
}

#[test]
fn a_dynamic_integral_input_keeps_its_pole_even_when_ddt_vanishes_at_dc() {
    for (expression, driven) in [
        ("idt(ddt(V(a,b)),0)", true),
        ("ddt(idt(V(a,b),0))", true),
        ("idt(ddt(ddt(V(a,b))),0)", true),
        ("idt(ddt((V(a,b)-0.75)*(V(a,b)-0.75)),0)", false),
        ("idt(ddx(ddt(V(a))*ddt(V(a)),V(a)),0)", true),
    ] {
        let fixture = Fixture::two_terminal(&format!("I(a,b) <+ {expression};"));
        let model = fixture
            .device()
            .try_small_signal_model(fixture.bias)
            .unwrap();
        let dc = model.stamp(0., |_, _, _, _| {});
        if driven {
            let err = dc.expect_err(expression);
            assert!(
                err.to_string().contains("zero frequency"),
                "{expression}: {err}"
            );
        } else {
            dc.unwrap();
        }
        model.stamp(1., |_, _, _, _| {}).unwrap();
    }
}

#[test]
fn a_linearization_needs_a_small_signal_analysis() {
    let fixture = Fixture::two_terminal("I(a,b) <+ ddt(V(a,b));");
    let mut device = fixture.device();
    device.set_analysis_type(0);
    assert!(device.try_small_signal_model(fixture.bias).is_err());
}
