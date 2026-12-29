//! Strings built from other strings in analog code: concatenation,
//! `$sformatf`, `$sformat`, `$swrite`, and the `len` and `substr` methods.

mod support;

use support::DeviceFixture;

/// The current into `o` from an analog block with string `s` and `t`.
fn current(analog: &str) -> f64 {
    let fixture = DeviceFixture::compile(&format!(
        "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o;\n\
         string s, t;\nparameter string p = \"xy\";\nanalog begin\n{analog}\nend\nendmodule\n"
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    device.try_evaluate().expect("the module evaluates")[0]
}

#[test]
fn concatenation_builds_a_string_from_variables_parameters_and_literals() {
    assert_eq!(
        current("s = \"abc\"; t = {s, \"de\"}; I(o) <+ (t == \"abcde\") ? 1 : 0;"),
        1.0
    );
    assert_eq!(
        current("s = {p, \"-\", p}; I(o) <+ (s == \"xy-xy\") ? 1 : 0;"),
        1.0
    );
    assert_eq!(
        current("s = {2{\"ab\"}}; I(o) <+ (s == \"abab\") ? 1 : 0;"),
        1.0
    );
}

#[test]
fn a_string_built_from_a_choice_follows_the_choice() {
    let analog = "if (V(a) > 0.5) s = \"hi\"; else s = \"lo\";\n\
                  t = {s, \"!\"};\nI(o) <+ (t == \"hi!\") ? 1 : 2;";
    assert_eq!(current(analog), 2.0);
}

#[test]
fn len_and_substr_read_the_text_a_variable_holds() {
    assert_eq!(current("s = \"abcde\"; I(o) <+ s.len();"), 5.0);
    assert_eq!(
        current("s = \"abcde\"; I(o) <+ (s.substr(3, 4) == \"de\") ? 1 : 0;"),
        1.0
    );
    assert_eq!(
        current("s = \"abc\"; I(o) <+ (s.substr(2, 7) == \"\") ? 1 : 0;"),
        1.0
    );
    assert_eq!(
        current("s = \"ab\"; I(o) <+ ({s, \"c\"} == \"abc\") ? 1 : 0;"),
        1.0
    );
}

#[test]
fn sformatf_sformat_and_swrite_format_fixed_values() {
    assert_eq!(
        current("s = $sformatf(\"%0d-%s\", 42, \"x\"); I(o) <+ (s == \"42-x\") ? 1 : 0;"),
        1.0
    );
    // `%d` pads an integer to its natural width, as $strobe prints it.
    assert_eq!(current("s = $sformatf(\"%d\", 42); I(o) <+ s.len();"), 11.0);
    assert_eq!(
        current("$sformat(s, \"%0d:%s\", 7, p); I(o) <+ (s == \"7:xy\") ? 1 : 0;"),
        1.0
    );
    assert_eq!(
        current(
            "$sformat(s, \"%5.2f|%e|%g\", 1.5, 1.5, 0.0001); \
                        I(o) <+ (s == \" 1.50|1.500000e+00|0.0001\") ? 1 : 0;"
        ),
        1.0
    );
    assert_eq!(
        current("$swrite(s, \"v=\", \"%0d\", 42); I(o) <+ (s == \"v=42\") ? 1 : 0;"),
        1.0
    );
}

#[test]
fn a_string_built_from_its_own_value_is_refused() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule m(o); inout o; electrical o; string s;\n\
             analog begin s = {s, \"x\"}; I(o) <+ s.len(); end\nendmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("a self-built string refuses");
    assert!(
        error.to_string().contains("is built from its own value"),
        "{error}"
    );
}

/// A number an instance can change, or one known only during the run, is
/// formatted by the run, as `$strobe` prints it.
#[test]
fn a_value_known_only_during_the_run_is_formatted() {
    let holds = |analog: &str| {
        let fixture = DeviceFixture::compile(&format!(
            "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o;\n\
             parameter string p = \"xy\"; parameter integer w = 7;\n\
             string s, t, u, d = $sformatf(\"d%0d\", w); integer n;\n\
             analog begin n = (V(a) > 0.5) ? 1 : 3; u = \"ab\";\n{analog} ? 1 : 0;\nend\nendmodule\n"
        ));
        let mut device = fixture.device("X", &[1, 2]);
        device.update_voltages(&[0.0, 0.0]);
        let current = device.try_evaluate().expect("the module evaluates")[0];
        assert_eq!(current, 1.0, "{analog}");
    };
    holds("s = $sformatf(\"out_%0d.txt\", n); I(o) <+ (s == \"out_3.txt\")");
    holds("$sformat(s, \"w=%0d %s\", w, p); I(o) <+ (s == \"w=7 xy\")");
    holds("$swrite(s, \"v=\", V(a) + 0.25); $swrite(t, \"v=\", 0.25); I(o) <+ (s == t)");
    holds("I(o) <+ ($sformatf(\"%5.2f|\", V(a) + 1.5) == \" 1.50|\")");
    // A declaration sets such a string before the analog block runs.
    holds("s = d; I(o) <+ (s == \"d7\")");
    // `%d` pads an integer to its natural width, as it does a constant.
    holds("s = $sformatf(\"%d\", n); I(o) <+ (s.len() == 11)");
    // The format itself can be a text only the run knows.
    holds(
        "t = {\"%\", $sformatf(\"%0d\", n), \"d\"}; I(o) <+ ($sformatf(t, 7) == $sformatf(\"%3d\", 7))",
    );
    // So can how often a string repeats and where a part of it lies.
    holds("s = {n{\"a\"}}; I(o) <+ (s == \"aaa\")");
    holds("I(o) <+ (p.substr(n - 2, n - 2) == \"y\")");
    // An ordinary variable inside a string the run builds.
    holds("s = {$sformatf(\"%0d\", n), {2{u}}}; I(o) <+ (s == \"3abab\")");
    holds("s = $sformatf(\"%0d%s\", n, {u, \"z\"}); I(o) <+ (s == \"3abz\")");
    // A numeric choice that measures such a string.
    holds("s = $sformatf(\"%0d\", 10 * n); I(o) <+ (((n > 1) ? s.len() : 9) == 2)");
}

/// The instance's name builds a string as any other text does.
#[test]
fn a_string_is_built_from_the_instances_name() {
    let name = "$simparam$str(\"instance\")";
    for analog in [
        format!("s = $sformatf(\"%s.log\", {name}); I(o) <+ (s == \"X.log\") ? 1 : 0;"),
        format!("s = {name}; t = {{s, \"_\", p}}; I(o) <+ (t == \"X_xy\") ? 1 : 0;"),
        format!("s = {name}; I(o) <+ s.len();"),
        "s = $sformatf(\"%m.log\"); I(o) <+ (s == \"X.log\") ? 1 : 0;".to_owned(),
    ] {
        assert_eq!(current(&analog), 1.0, "{analog}");
    }
}

/// A string made of constants is fixed when the module is compiled and costs
/// the run nothing.
#[test]
fn a_string_of_constants_needs_no_call_during_the_run() {
    let calls = |value: &str| {
        rspice_veriloga::VerilogACompiler::default()
            .compile_runtime(
                &format!(
                    "`include \"disciplines.vams\"\nmodule m(o); inout o; electrical o; string s, t;\n\
                     localparam integer w = 5; integer n;\n\
                     analog begin n = 2; t = \"ab\"; s = {value}; I(o) <+ (s == \"x\") ? 1 : 0; end\n\
                     endmodule\n"
                ),
                None,
            )
            .expect("the module compiles")
            .model
            .analog_system_calls
            .len()
    };
    assert_eq!(calls("$sformatf(\"w=%0d %s\", w, {t, \"c\"})"), 0);
    assert_eq!(calls("{2{t}}"), 0);
    assert_eq!(calls("$sformatf(\"n=%0d\", n)"), 1);
}

fn refusal(declarations: &str, analog: &str) -> String {
    rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            &format!(
                "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o; string s;\n\
                 {declarations}\nanalog begin {analog} I(o) <+ s.len(); end\nendmodule\n"
            ),
            None,
        )
        .map(|_| ())
        .expect_err("the string is refused")
        .to_string()
}

/// A parameter's own value is needed before the run starts, so a text it
/// reads is made of constants.
#[test]
fn a_text_a_parameter_needs_is_made_of_constants() {
    for value in [
        "($sformatf(\"%0d\", w) == \"1\") ? 1 : 0",
        "({w{\"a\"}} == \"a\") ? 1 : 0",
    ] {
        let error = refusal(
            &format!("parameter integer w = 1; localparam integer q = {value};"),
            "s = $sformatf(\"%0d\", q);",
        );
        assert!(error.contains("needed before the run starts"), "{error}");
    }
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\nmodule m(o); inout o; electrical o; string s;\n\
         localparam integer w = 5;\n\
         analog begin s = $sformatf(\"w=%0d\", w); I(o) <+ (s == \"w=5\") ? 1 : 0; end\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1]);
    device.update_voltages(&[0.0]);
    assert_eq!(device.try_evaluate().expect("the module evaluates")[0], 1.0);
}

#[test]
fn a_choice_inside_a_concatenation_follows_its_condition() {
    let analog = "s = {(V(a) > 0.5) ? \"hi\" : \"lo\", \"!\"};\n\
                  I(o) <+ (s == \"hi!\") ? 1 : ((s == \"lo!\") ? 2 : 0);";
    assert_eq!(current(analog), 2.0);
}

/// A string no machine holds is refused before any of it is built.
#[test]
fn a_string_larger_than_memory_is_refused() {
    for analog in [
        "s = {1000000000000000{\"a\"}};",
        "s = {1000000000{{1000000000{\"a\"}}}};",
        "s = $sformatf(\"%1000000000000000d\", 1);",
    ] {
        let error = refusal("", analog);
        assert!(error.contains("this computer's memory holds"), "{error}");
    }
}
