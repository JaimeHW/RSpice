mod support;

use support::DeviceFixture;

/// A list is true in any analysis it names, and a name only another
/// simulator answers (Spectre's `pss`, `hb`) is false in every one here.
#[test]
fn analysis_accepts_multiple_names_and_other_simulators_names() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module analysis_query_list(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ analysis("dc", "tran", "pss")
                     + 10.0 * analysis("hb");
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    device.update_voltages(&[0.0]);

    for (analysis, expected) in [(0, 1.0_f64), (1, 0.0), (2, 1.0), (3, 0.0), (4, 0.0)] {
        device.set_analysis_type(analysis);
        let current = device
            .try_evaluate()
            .expect("analysis query evaluation succeeds")[0];
        assert_eq!(current.to_bits(), expected.to_bits(), "analysis {analysis}");
    }
}

#[test]
fn analysis_rejects_non_string_arguments() {
    let compiler = rspice_veriloga::VerilogACompiler::default();
    let error = compiler
        .compile(
            r#"
`include "disciplines.vams"
module invalid_analysis_query(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ analysis("dc", 1.0);
endmodule
"#,
        )
        .expect_err("non-string analysis query must be rejected");
    assert!(error.to_string().contains("string"), "{error}");
}

/// LRM 2.4 Table 9-28 gives the enclosing module and the hierarchical
/// instance name different lifetimes. Reuse one artifact across both names.
#[test]
fn simparam_str_answers_module_and_instance_independently() {
    let model = DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module named_cell(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ (($simparam$str("module") == "named_cell") ? 2.0 : 1.0)
                     + (($simparam$str("module") != "other") ? 10.0 : 0.0);
endmodule
"#,
    );
    let mut device = model.device("S1", &[1, 0]);
    device.update_voltages(&[0.0]);
    assert_eq!(device.try_evaluate().unwrap()[0], 12.0);
    assert!(model.parameters.is_empty());

    let shared = DeviceFixture::compile(
        r#"
module who(p,n);
    inout p,n; electrical p,n;
    string held;
    analog begin
        held = $simparam$str("instance");
        I(p,n) <+ ($simparam$str("instance") == "X1" ? 1 : 0)
             + ("X2" == held ? 2 : 0)
             + ($simparam$str("instance") != "X1" ? 4 : 0)
             + (held != $simparam$str("instance") ? 8 : 0);
    end
endmodule"#,
    );
    assert!(shared.parameters.iter().all(|p| !p.is_public));
    let mut a = shared.device("X1", &[1, 0]);
    let mut b = shared.device("X2", &[1, 0]);
    let mut renamed = shared.device("x1", &[1, 0]);
    for _ in 0..2 {
        assert_eq!(a.try_evaluate().unwrap()[0], 1.);
        assert_eq!(b.try_evaluate().unwrap()[0], 6.);
        assert_eq!(renamed.try_evaluate().unwrap()[0], 4.);
    }

    let compiler = rspice_veriloga::VerilogACompiler::default();
    for (query, reason) in [
        ("path", "call-site path"),
        ("cwd", "cannot hold one"),
        ("analysis_name", "analysis(\"tran\")"),
        ("analysis_type", "analysis(\"tran\")"),
        ("vendor", "supported names are \"module\" and \"instance\""),
    ] {
        let error = compiler
            .compile(&format!(
                "module q(p, n); inout p, n; electrical p, n;
                 analog I(p, n) <+ ($simparam$str(\"{query}\") == \"x\") ? 1.0 : 0.0;
                 endmodule"
            ))
            .expect_err("an unanswered $simparam$str name is refused")
            .to_string();
        assert!(
            error.contains(&format!("$simparam$str(\"{query}\") cannot be answered"))
                && error.contains(reason),
            "{query}: {error}"
        );
    }
}
