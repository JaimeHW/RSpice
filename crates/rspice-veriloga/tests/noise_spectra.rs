//! Measured noise spectra are a compile-time input, including for replayed
//! source specializations. Check the actual grouped processes on both routes.
use num_complex::Complex64;
use rspice_veriloga::device::{EvaluatedNoiseProcess, VerilogADevice};
use rspice_veriloga::{
    CompilerOptions, NoPipelineControl, RuntimeCompileReport, ScalarParameterValue,
    VerilogACompiler, VirtualRuntimeCompilation, VirtualSourceBundle,
};

fn processes(runtime: RuntimeCompileReport) -> Vec<EvaluatedNoiseProcess> {
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "X",
        runtime.model,
        &runtime.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    device.try_set_analysis_type(3).unwrap();
    device
        .try_noise_processes_at_frequency(&[0.0], 5.5)
        .unwrap()
}

fn measured(
    operand: &str,
    log: bool,
    data: &str,
) -> rspice_veriloga::CompileResult<VirtualRuntimeCompilation> {
    let op = if log {
        "noise_table_log"
    } else {
        "noise_table"
    };
    let source = format!(
        "module m(p,n); inout p,n; electrical p,n; parameter real np[3:0]='{{10,1e-12,1,1e-13}};
        analog I(p,n)<+ {op}({operand},\"shot\"); endmodule"
    );
    let bundle = VirtualSourceBundle::from_sources(
        "lib/m.va",
        [("lib/m.va", source.as_str()), ("lib/psd.dat", data)],
    )
    .unwrap();
    VerilogACompiler::default().compile_virtual_runtime(&bundle, "m", Default::default())
}

fn inline_device(body: &str) -> VerilogADevice {
    let source = format!(
        "module dut(p,a); inout p,a; electrical p,a; real b; analog begin {body} end endmodule"
    );
    let runtime = VerilogACompiler::default()
        .compile_runtime(&source, None)
        .unwrap_or_else(|error| panic!("{body}: {error}"));
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "X",
        runtime.model,
        &runtime.canonical_ir,
        &[1, 2],
    )
    .unwrap();
    device.try_set_analysis_type(3).unwrap();
    device
}

/// The complex derivative with respect to each unit sample. Current
/// contributions leave p, so their RHS injections have the opposite sign.
#[test]
fn inline_and_assigned_noise_linearize_at_the_same_bias() {
    let expressions = [
        "@",
        "(1+@)*V(a)",
        "(1+@)*(1+@)",
        "pow(2+@,2)",
        "sin(1+@)",
        "exp(1+@)",
        r#"$table_model(1+@,"0 0;2 8")"#,
        "2/(1+@)",
        "ddt(@)",
        "absdelay(@,0.125)",
        "laplace_nd(@,{1},{1,0.25})",
        "ddt(absdelay(@,0.125))",
        "laplace_nd(ddt(@),{1},{1,0.25})",
        "(V(a)>0 ? @ : 0)",
        "@-@",
        "@+@",
    ];
    let sample = r#"white_noise(1,"shared")"#;
    for (index, expression) in expressions.iter().enumerate() {
        for inline in [false, true] {
            let pre = if inline {
                String::new()
            } else {
                format!("b={sample};")
            };
            let value = expression.replace('@', if inline { sample } else { "b" });
            let body = format!("{pre} I(p)<+{value};");
            let mut device = inline_device(&body);
            for frequency in [1., 10.] {
                let s = Complex64::new(0., std::f64::consts::TAU * frequency);
                let delay = (-0.125 * s).exp();
                let lp = 1. / (1. + 0.25 * s);
                let expected = match index {
                    0 | 13 => 1.0.into(),
                    1 | 2 | 15 => 2.0.into(),
                    3 | 6 => 4.0.into(),
                    4 => 1.0f64.cos().into(),
                    5 => std::f64::consts::E.into(),
                    7 => (-2.0).into(),
                    8 => s,
                    9 => delay,
                    10 => lp,
                    11 => s * delay,
                    12 => s * lp,
                    14 => 0.0.into(),
                    _ => unreachable!(),
                };
                let processes = device
                    .try_noise_processes_at_frequency(&[0., 2.], frequency)
                    .unwrap_or_else(|error| panic!("{body}: {error}"));
                let gains = processes
                    .iter()
                    .map(|p| {
                        assert_eq!(p.psd, 1.);
                        assert_eq!(p.name, "shared");
                        p.injections
                            .iter()
                            .map(|injection| -injection.gain)
                            .sum::<Complex64>()
                    })
                    .collect::<Vec<_>>();
                if inline && matches!(index, 2 | 14 | 15) {
                    assert_eq!(gains.len(), 2, "{body}");
                    assert_ne!(processes[0].process_id, processes[1].process_id);
                    assert_eq!(gains[0], Complex64::new(1., 0.));
                    assert_eq!(
                        gains[1],
                        Complex64::new(if index == 14 { -1. } else { 1. }, 0.)
                    );
                } else {
                    assert!(gains.len() <= 1, "{body} {gains:?}");
                    let total = gains.iter().sum::<Complex64>();
                    assert!(
                        (total - expected).norm() < 1e-8,
                        "{body} {frequency} Hz: {total} vs {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn nonlinear_noise_keeps_guard_and_bias_through_a_branch_change() {
    let mut device =
        inline_device(r#"I(p)<+(V(a)>0 ? V(a)/(1+white_noise(1,"yes")) : white_noise(4,"no"));"#);
    for (control, label, power, gain) in [
        (2., "yes", 1., 2.),
        (-1., "no", 4., -1.),
        (3., "yes", 1., 3.),
    ] {
        let processes = device
            .try_noise_processes_at_frequency(&[0., control], 1.)
            .unwrap();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].name, label);
        assert_eq!(processes[0].psd, power);
        assert_eq!(processes[0].injections[0].gain, Complex64::new(gain, 0.));
    }
}

#[test]
fn file_named_array_and_inline_reach_the_same_noise_process() {
    let data = "# Hz  A^2/Hz\r\n10, 1e-12 // high\n1\t1e-13\n";
    for log in [false, true] {
        for operand in ["\"psd.dat\"", "np", "'{10,1e-12,1,1e-13}"] {
            let model = measured(operand, log, data).unwrap();
            model.validate_integrity().unwrap();
            assert_eq!(
                model.dependency_closure.len(),
                if operand == "\"psd.dat\"" { 2 } else { 1 }
            );
            let result = processes(model.runtime);
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].name, "shot");
            assert_eq!(result[0].psd, 1.0);
            assert_eq!(
                result[0].table,
                Some((vec![(1.0, 1e-13), (10.0, 1e-12)], log))
            );
        }
    }
}

#[test]
fn spectrum_bytes_change_the_sealed_source_and_runtime_identities() {
    let first = measured("\"psd.dat\"", false, "1 1e-13\n10 1e-12").unwrap();
    let changed = measured("\"psd.dat\"", false, "1 1e-13\n10 2e-12").unwrap();
    assert_ne!(
        first.dependency_closure_identity,
        changed.dependency_closure_identity
    );
    assert_ne!(
        first.runtime_contract_identity,
        changed.runtime_contract_identity
    );
    assert_ne!(
        processes(first.runtime)[0].table,
        processes(changed.runtime)[0].table
    );
}

#[test]
fn file_and_array_overrides_replay_without_the_provider() {
    let source = r#"module m(p,n); inout p,n; electrical p,n;
        parameter string file="a";
        parameter real np[0:3]='{1,1e-12,4,4e-12};
        analog I(p,n)<+ noise_table(file,"file") + noise_table_log(np,"array"); endmodule"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        string_overrides: vec![("M".into(), "FILE".into(), "b".into())].into(),
        ..Default::default()
    });
    let bundle = VirtualSourceBundle::from_sources(
        "m.va",
        [("m.va", source), ("a", "1 1\n4 4"), ("b", "4 20\n1 5")],
    )
    .unwrap();
    let model = compiler
        .compile_virtual_runtime(&bundle, "m", Default::default())
        .unwrap();
    assert_eq!(model.dependency_closure.len(), 3);
    let original = model.runtime.canonical_ir;
    drop(bundle);
    let specialized = compiler
        .specialize_mixed_runtime_typed(
            &original,
            &[
                ("file", ScalarParameterValue::String("b".into())),
                (
                    "np",
                    ScalarParameterValue::RealArray(vec![1.0, 2.0, 4.0, 8.0]),
                ),
            ],
            &NoPipelineControl,
        )
        .unwrap();
    let result = processes(specialized);
    let spectrum = |name: &str| {
        result
            .iter()
            .find(|source| source.name == name)
            .unwrap()
            .table
            .clone()
            .unwrap()
    };
    assert_eq!(spectrum("file"), (vec![(1.0, 5.0), (4.0, 20.0)], false));
    assert_eq!(spectrum("array"), (vec![(1.0, 2.0), (4.0, 8.0)], true));
    let missing = compiler
        .specialize_mixed_runtime_typed(
            &original,
            &[("file", ScalarParameterValue::String("missing.dat".into()))],
            &NoPipelineControl,
        )
        .unwrap_err();
    assert!(missing.to_string().contains("missing.dat"), "{missing}");
}

#[test]
fn a_child_can_replace_an_unavailable_file_default() {
    let source = r#"module child(p,n); inout p,n; electrical p,n;
        parameter string data="placeholder.dat";
        analog I(p,n)<+noise_table(data,"sensor"); endmodule
        module top(p,n); inout p,n; electrical p,n;
        child #(.data("good.dat")) u(p,n); endmodule"#;
    let bundle =
        VirtualSourceBundle::from_sources("m.va", [("m.va", source), ("good.dat", "1 3\n2 4")])
            .unwrap();
    let compiler = VerilogACompiler::default();
    let model = compiler
        .compile_virtual_runtime(&bundle, "top", Default::default())
        .unwrap();
    let result = processes(model.runtime);
    assert_eq!(result[0].table, Some((vec![(1.0, 3.0), (2.0, 4.0)], false)));
    let missing = compiler
        .compile_virtual_runtime(&bundle, "child", Default::default())
        .unwrap_err();
    assert!(missing.to_string().contains("placeholder.dat"), "{missing}");
}

#[test]
fn an_included_call_uses_its_own_directory_and_active_macro_profile() {
    let source = "module m(p,n); inout p,n; electrical p,n;\n`include \"left/noise.vah\"\n`include \"right/noise.vah\"\nendmodule";
    let bundle = VirtualSourceBundle::from_sources(
        "m.va",
        [
            ("m.va", source),
            (
                "left/noise.vah",
                "analog I(p,n)<+noise_table(`FILE,\"left\");",
            ),
            (
                "right/noise.vah",
                "analog I(p,n)<+noise_table(`FILE,\"right\");",
            ),
            ("left/same.dat", "1 1\n2 2"),
            ("right/same.dat", "1 10\n2 20"),
            ("same.dat", "not selected"),
        ],
    )
    .unwrap();
    let compiler = VerilogACompiler::new(CompilerOptions {
        defines: vec![("FILE".into(), Some("\"same.dat\"".into()))],
        ..Default::default()
    });
    let model = compiler
        .compile_virtual_runtime(&bundle, "m", Default::default())
        .unwrap();
    assert_eq!(model.dependency_closure.len(), 5);
    let result = processes(model.runtime);
    assert_eq!(result.len(), 2);
    let first_power = |name: &str| {
        result
            .iter()
            .find(|source| source.name == name)
            .unwrap()
            .table
            .as_ref()
            .unwrap()
            .0[0]
            .1
    };
    assert_eq!(first_power("left"), 1.0);
    assert_eq!(first_power("right"), 10.0);
}

#[test]
fn malformed_spectra_identify_the_filename_and_the_offending_cell() {
    for (input, log, location) in [
        ("1 2\n4 1\n1 9", false, "row 3, column 1"),
        ("# header\n1   \n", false, "row 2, column 2"),
        ("1 2 extra", false, "row 1, column 3"),
        ("NaN 2", false, "row 1, column 1"),
        ("1 inf", false, "row 1, column 2"),
        ("1 -1", false, "row 1, column 2"),
        ("0 1", true, "row 1, column 1"),
        ("1 0", true, "row 1, column 2"),
        ("1 1\n2 bad", true, "row 2, column 2"),
        ("# empty", false, "no data"),
    ] {
        let error = measured("\"psd.dat\"", log, input).unwrap_err().to_string();
        assert!(
            error.contains("psd.dat") && error.contains(location),
            "{input} => {error}"
        );
    }
    let missing = measured("\"missing.dat\"", false, "1 2")
        .unwrap_err()
        .to_string();
    assert!(missing.contains("missing.dat"), "{missing}");
    let zero = measured("'{0,1}", true, "").unwrap_err().to_string();
    assert!(zero.contains("positive"), "{zero}");
}

/// A phase that no unknown moves still moves the module's equations, by what
/// a periodic analysis reads along the noise in its input: a current of every
/// copy, a charge, a branch equation, which the copies share, and the input of
/// another operator. It is the same where the noise is switched off.
#[test]
fn what_a_noisy_phase_moves_is_read_along_its_noise() {
    use rspice_veriloga::vm::PeriodicOperatorKind;
    const COPIES: f64 = 3.0;
    let source = r#"
        module dut(a, b, c); inout a, b, c; electrical a, b, c; real w, y, z;
        analog begin
            if (V(a) > 0) w = white_noise(1e-12, "fm"); else w = 0;
            y = idtmod(1e3 + w, 0.25, 1.0);
            z = idt(4.0 * y, 0.0);
            I(a) <+ 2.0 * sin(y) + 5.0 * w;
            I(a, c) <+ ddt(3e-9 * y * y);
            V(b) <+ 0.5 * y;
            I(c) <+ 1e-3 * z;
        end endmodule"#;
    let runtime = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "X",
        runtime.model,
        &runtime.canonical_ir,
        &[1, 2, 3],
    )
    .unwrap();
    device.set_branch_current_indices(&[4]);
    device.set_multiplicity(COPIES);
    device.try_set_analysis_type(2).unwrap();
    let sites = device.periodic_operator_sites();
    device.try_install_periodic_operator_frame(&sites).unwrap();
    let place = |kind| sites.iter().position(|site| site.kind == kind).unwrap();
    let phase = place(PeriodicOperatorKind::WrappedIntegral);
    let integral = place(PeriodicOperatorKind::Integral);
    let mut outputs = [0.0; 2];
    (outputs[phase], outputs[integral]) = (0.3, 0.1);
    for on in [1.0, -1.0] {
        let voltages = [on, 0.15, 0.0, 0.0];
        let moved = device
            .try_periodic_output_partials(&voltages, &outputs, phase)
            .unwrap()
            .expect("noise moves the phase");
        let mut rows = [(0.0, 0.0); 4];
        for (row, current, charge) in moved.equations {
            rows[row].0 += current;
            rows[row].1 += charge;
        }
        let charge = COPIES * 6e-9 * 0.3;
        let expected = [
            (COPIES * 2.0 * 0.3_f64.cos(), charge),
            (0.0, 0.0),
            (0.0, -charge),
            (-0.5, 0.0),
        ];
        for (row, (actual, expected)) in rows.into_iter().zip(expected).enumerate() {
            for (actual, expected) in [(actual.0, expected.0), (actual.1, expected.1)] {
                assert!(
                    (actual - expected).abs() <= 1e-14 * f64::abs(expected),
                    "V(a) = {on}, row {row}: {actual:e}, not {expected:e}"
                );
            }
        }
        assert_eq!(
            moved.inputs.iter().find(|&&(site, _)| site == integral),
            Some(&(integral, 4.0)),
            "V(a) = {on}"
        );
    }
    // The other integral reads the phase alone, whose output is held.
    let moved = device
        .try_periodic_output_partials(&[1.0, 0.15, 0.0, 0.0], &outputs, integral)
        .unwrap()
        .expect("noise is differentiated through the integral's input");
    let current: f64 = moved
        .equations
        .iter()
        .filter(|&&(row, ..)| row == 2)
        .map(|&(_, current, _)| current)
        .sum();
    assert!((current - COPIES * 1e-3).abs() <= 1e-14 * COPIES * 1e-3);
}
