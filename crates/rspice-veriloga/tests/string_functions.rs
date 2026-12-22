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

#[test]
fn formatting_a_run_time_value_is_refused_with_the_alternative() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o; string s;\n\
             analog begin s = $sformatf(\"%g\", V(a)); I(o) <+ s.len(); end\nendmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("a run-time value refuses");
    assert!(
        error
            .to_string()
            .contains("with $strobe or $display instead"),
        "{error}"
    );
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

/// The text is fixed when the module is compiled, before an instance gives
/// its parameters, so a localparam of constants formats and a parameter
/// does not.
#[test]
fn only_a_value_no_instance_changes_is_formatted() {
    let error = refusal("parameter integer w = 1;", "s = $sformatf(\"w=%0d\", w);");
    assert!(
        error.contains("Print a parameter an instance can change"),
        "{error}"
    );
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
