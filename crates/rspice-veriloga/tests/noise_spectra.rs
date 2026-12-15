//! Measured noise spectra are a compile-time input, including for replayed
//! source specializations. Check the actual grouped processes on both routes.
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
