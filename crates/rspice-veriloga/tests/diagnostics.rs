//! Mistakes the compiler refuses or warns about instead of compiling them
//! into a model that is silently wrong.

use rspice_veriloga::VerilogACompiler;

/// A two-terminal module around `body`, with `x` and `y` to assign.
fn module(declarations: &str, body: &str) -> String {
    format!(
        "module m(p, n); inout p, n; electrical p, n; real x, y;\n{declarations}\n\
         analog begin\n{body}\nI(p, n) <+ x * V(p, n);\nend\nendmodule\n"
    )
}

/// An analysis name another simulator answers, such as Spectre's `pss`,
/// compiles: `analysis()` is false for it here.
#[test]
fn an_analysis_name_another_simulator_answers_compiles() {
    let source = module("", "if (analysis(\"pss\")) x = 1; else x = 0;");
    assert!(warning_codes(&source).is_empty(), "{source}");
}

fn refusal(source: &str) -> String {
    match VerilogACompiler::default().compile_runtime(source, None) {
        Ok(_) => panic!("compiled, but must be refused:\n{source}"),
        Err(error) => error.to_string(),
    }
}

fn warning_codes(source: &str) -> Vec<String> {
    VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap_or_else(|error| panic!("{error}\n{source}"))
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code.to_string())
        .collect()
}

#[test]
fn mistakes_that_would_compile_into_a_wrong_model_are_refused() {
    let cases = [
        (
            module("", "@(initial_step(\"frobnicate\")) x = 1;"),
            "\"frobnicate\" names no analysis; initial_step accepts \"ac\", \"dc\"",
        ),
        (
            module("", "@(final_step(\"tran\", \"trans\")) x = 1;"),
            "\"trans\" names no analysis; final_step accepts",
        ),
        (
            module("", "x = analysis(\"frobnicate\");"),
            "\"frobnicate\" names no analysis; analysis() accepts",
        ),
        (
            module("", "@(cross(V(p, n) - 0.5, 5)) x = 1;"),
            "the direction of cross must be -1, 0 or +1, not 5",
        ),
        (
            module("", "@(cross(V(p, n) - 0.5)) V(p, n) <+ 1;"),
            "a contribution cannot be inside an event statement",
        ),
        (
            module("parameter real r = 1 / 0;", "x = r;"),
            "The default of parameter 'r' divides an integer by zero",
        ),
        (
            module("parameter integer k = 5 % 0;", "x = k;"),
            "The default of parameter 'k' divides an integer by zero",
        ),
        (
            module("parameter real r = 1k from [10k:0];", "x = r;"),
            "The range of parameter 'r' holds no value",
        ),
        (
            module("", "begin : blk real z; real z; z = 1; x = z; end"),
            "Duplicate symbol: 'z'",
        ),
        (
            module("real input, branch;", "x = 1;"),
            "reserved word `input`",
        ),
        (
            "module m(a, q); input a; electrical a; output q; reg q;\n\
             analog V(q) <+ V(a);\nendmodule\n"
                .to_owned(),
            "'q' is declared reg",
        ),
    ];
    for (source, expected) in cases {
        let message = refusal(&source);
        assert!(message.contains(expected), "{expected}\n{message}");
    }
}

/// `@(initial_step)` in an `always` is refused once, by name.
#[test]
fn an_analog_event_in_an_always_block_is_refused_once() {
    let message = refusal(
        "`timescale 1ns/1ps\nmodule m(a, q); input a; electrical a; output q; reg q;\n\
         initial q = 0; always @(initial_step) q = 1;\nendmodule\n",
    );
    assert_eq!(
        message.matches("`initial_step` is an analog event").count(),
        1,
        "{message}"
    );
}

#[test]
fn values_left_at_zero_and_unstated_directions_are_warned() {
    for (source, code) in [
        (
            "module m(p, n); inout p, n; electrical p, n; real g;\n\
             analog I(p, n) <+ g * V(p, n);\nendmodule\n"
                .to_owned(),
            "VA-SEM-NEVER-ASSIGNED",
        ),
        (
            "module m(p, n); inout p, n; electrical p, n;\n\
             analog function real f; input v; real v; real w; w = v * 2; endfunction\n\
             analog I(p, n) <+ f(V(p, n));\nendmodule\n"
                .to_owned(),
            "VA-SEM-NO-FUNCTION-RESULT",
        ),
        (
            "module m(p, n); electrical p, n;\nanalog I(p, n) <+ V(p, n);\nendmodule\n".to_owned(),
            "VA-SEM-PORT-NO-DIRECTION",
        ),
        (
            module("parameter real r = -1 from (0:inf);", "x = r;"),
            "VA-SEM-DEFAULT-OUTSIDE-RANGE",
        ),
    ] {
        let codes = warning_codes(&source);
        assert!(codes.iter().any(|found| found == code), "{code}: {codes:?}");
    }
    // A variable assigned anywhere, or handed to a call that may write it,
    // is not warned about.
    let codes = warning_codes(&module(
        "real g, h;\nanalog function real f2; input a; output b; real a, b;\n\
         begin b = a; f2 = a; end endfunction",
        "g = 1; y = f2(1.0, h); x = g + h;",
    ));
    assert!(
        !codes.iter().any(|code| code == "VA-SEM-NEVER-ASSIGNED"),
        "{codes:?}"
    );
}

#[test]
fn an_unconditional_noise_current_replaces_an_unnamed_voltage_in_either_direction() {
    let has_warning = |body: &str| {
        let source = format!(
            "module m(p,n); inout p,n; electrical p,n; branch (p,n) parallel_noise;
             parameter integer shorted=1;
             analog begin {body} end endmodule"
        );
        warning_codes(&source)
            .iter()
            .any(|code| code == "VA-SEM-NOISE-REPLACES-POTENTIAL")
    };
    assert!(has_warning(r#"V(p,n)<+0; I(n,p)<+white_noise(1,"rd");"#));
    assert!(has_warning(
        r#"if (shorted) V(p,n)<+0; I(p,n)<+flicker_noise(1,1,"rd");"#
    ));
    assert!(!has_warning(
        r#"V(p,n)<+0; I(parallel_noise)<+white_noise(1,"rd");"#
    ));
    assert!(!has_warning(
        r#"if (shorted) V(p,n)<+0; else I(p,n)<+white_noise(1,"rd");"#
    ));
    assert!(!has_warning(r#"I(p,n)<+white_noise(1,"rd"); V(p,n)<+0;"#));
}
