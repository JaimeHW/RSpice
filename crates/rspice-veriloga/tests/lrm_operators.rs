//! Small LRM 2.4 operators and functions in analog code, each against the
//! value the standard gives it.

mod support;

use support::DeviceFixture;

/// The current into `o` from `analog` at `V(a) = x`.
fn current(declarations: &str, analog: &str, x: f64) -> f64 {
    let fixture = DeviceFixture::compile(&format!(
        "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o; \
         {declarations}\nanalog begin\n{analog}\nend\nendmodule\n"
    ));
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[x, 0.0]);
    device.try_evaluate().expect("the module evaluates")[0]
}

/// LRM 2.4 table 9-11 admits the IEEE 1364 math functions in analog code,
/// on run-time values as well as constants.
#[test]
fn math_system_functions_read_run_time_values() {
    for (call, expected) in [
        ("$ln(V(a))", 2.0_f64.ln()),
        ("$log10(V(a))", 2.0_f64.log10()),
        ("$exp(V(a))", 2.0_f64.exp()),
        ("$sqrt(V(a))", 2.0_f64.sqrt()),
        ("$pow(V(a), 3)", 8.0),
        ("$floor(V(a) + 0.5)", 2.0),
        ("$ceil(V(a) + 0.5)", 3.0),
        ("$sin(V(a))", 2.0_f64.sin()),
        ("$atan2(V(a), 1.0)", 2.0_f64.atan2(1.0)),
        ("$hypot(V(a), 1.5)", 2.5),
        ("$tanh(V(a))", 2.0_f64.tanh()),
    ] {
        let value = current("", &format!("I(o) <+ {call};"), 2.0);
        assert!(
            (value - expected).abs() <= 1e-12 * expected.abs().max(1.0),
            "{call}: {value}, expected {expected}"
        );
    }
}

#[test]
fn clog2_reads_a_run_time_integer() {
    for (n, expected) in [(1, 0.0), (2, 1.0), (3, 2.0), (8, 3.0), (9, 4.0)] {
        let value = current("integer n;", "n = V(a); I(o) <+ $clog2(n);", f64::from(n));
        assert_eq!(value, expected, "$clog2({n})");
    }
}

/// XNOR, the reduction operators and the arithmetic right shift on
/// integers (IEEE 1364-2005 sections 5.1.4, 5.1.11 and 5.1.12).
#[test]
fn integer_bitwise_operators_follow_ieee_1364() {
    for (expression, x, expected) in [
        ("n ~^ 6", 5, !(5 ^ 6)),
        ("n ^~ 6", 5, !(5 ^ 6)),
        ("|n", 4, 1),
        ("|n", 0, 0),
        ("~|n", 0, 1),
        ("&n", -1, 1),
        ("&n", 7, 0),
        ("~&n", 7, 1),
        ("^n", 7, 1),
        ("^n", 6, 0),
        ("~^n", 6, 1),
        ("n >>> 1", -8, -4),
        ("n >>> 2", -7, -2),
        ("n >>> 1", 9, 4),
        ("n >>> 40", -3, -1),
        ("n >>> 40", 3, 0),
    ] {
        let value = current(
            "integer n, r;",
            &format!("n = V(a); r = {expression}; I(o) <+ r;"),
            f64::from(x),
        );
        assert_eq!(value, f64::from(expected), "{expression} at n = {x}");
    }
}

#[test]
fn packed_operators_agree_at_real_conversions_and_in_guards() {
    for (expr, expected) in [
        ("8'h55 ~^ 8'h55", 255.0),
        ("8'sh55 ^~ 8'sh55", -1.0),
        ("&8'hff", 1.0),
        ("~&8'hff", 0.0),
        ("^7'sh7f", 1.0),
        ("8'h80 >>> 1", 64.0),
        ("8'sh80 >>> 1", -64.0),
    ] {
        for (decl, body) in [
            ("real g;".to_string(), format!("g={expr}; I(o)<+g*V(a);")),
            (
                format!("parameter real g={expr};"),
                "I(o)<+g*V(a);".to_string(),
            ),
            (String::new(), format!("I(o)<+({expr})*V(a);")),
        ] {
            assert_eq!(current(&decl, &body, 2.0), 2.0 * expected, "{decl} {body}");
        }
    }
    assert_eq!(
        current("real g;", "if (&8'hff) g=1; else g=-1; I(o)<+g;", 0.0),
        1.0
    );
    assert_eq!(current("integer i;", "i=&8'hff; I(o)<+i;", 0.0), 1.0);
    for (expr, expected) in [
        ("32'h80000000 >>> n", 1073741824.0),
        ("32'sh80000000 >>> n", -1073741824.0),
        ("&(n ? 8'hff : 8'h00)", 1.0),
        ("^(n ? 7'sh7f : 7'sh00)", 1.0),
    ] {
        let body = format!("g={expr}; I(o)<+g;");
        assert_eq!(
            current("parameter integer n=1; real g;", &body, 0.0),
            expected,
            "{expr}"
        );
    }
    assert_eq!(
        current("integer i;", "i=8'h55 ~^ 8'h55; I(o)<+i;", 0.0),
        -1.0
    );
}

#[test]
fn unsigned_operands_keep_their_value_when_captured_in_a_temporary() {
    // XOR reduction yields one bit. Its integer quotient by two is
    // always zero, even when evaluating the operand needs a temporary.
    for (v, parity) in [(1.0, 1.0), (3.0, 0.0), (7.0, 1.0)] {
        for (body, expected) in [
            ("I(o)<+V(a)>0 ? (^$rtoi(V(a)))/2 : 9;", 0.0),
            ("I(o)<+V(a)>0 ? (^$rtoi(V(a)))>0 : 9;", parity),
            ("I(o)<+$rtoi((^n)/2);", 0.0),
            ("I(o)<+^((^n)/2);", 0.0),
            ("case ((^n)/2) 0: I(o)<+1; default: I(o)<+2; endcase", 1.0),
            ("case (0) ((^n)/2): I(o)<+1; default: I(o)<+2; endcase", 1.0),
        ] {
            assert_eq!(
                current("integer n;", &format!("n=V(a); {body}"), v),
                expected,
                "{body} at {v}"
            );
        }
    }
}

/// §4.7.2.3 leaves an unassigned inout actual untouched, even when the
/// formal's type rounded its value on entry.
#[test]
fn reading_an_integer_inout_does_not_round_the_callers_real() {
    assert_eq!(
        current(
            "real x; integer r;
             analog function integer read_int; inout n; integer n;
             begin read_int=n; end endfunction",
            "x=V(a); r=read_int(x); I(o)<+x+r;",
            7.25,
        ),
        14.25
    );
}

/// The lowering of `^`, `~^` and `>>>` reads its operand several times; a
/// draw or a call in it still happens once, and operators nest.
#[test]
fn a_bitwise_operand_is_evaluated_once() {
    for (operator, plain) in [("$random(t) >>> 1", "x >>> 1"), ("^$random(t)", "^x")] {
        assert_eq!(
            current(
                "integer s, t, x, r;",
                &format!(
                    "s = 7; t = 7; x = $random(s); r = {operator};\n\
                     I(o) <+ (s == t) + 2 * (r == ({plain}));"
                ),
                0.0,
            ),
            3.0,
            "{operator}"
        );
    }
    assert_eq!(
        current(
            "integer calls, r;\n\
             analog function integer count; inout n; integer n;\n\
             begin n = n + 1; count = 7; end endfunction",
            "calls = 0; r = ^count(calls); I(o) <+ calls + 10 * r;",
            0.0,
        ),
        11.0
    );
    for (expression, x, expected) in [
        ("^(^(^n))", 7, 1),
        ("^(^(^n))", 6, 0),
        ("(((n >>> 1) >>> 1) >>> 1) >>> 1", -100, -7),
        ("(n ~^ 6) ~^ (n ~^ 5)", 9, !(!(9 ^ 6) ^ !(9 ^ 5))),
    ] {
        let value = current(
            "integer n, r;",
            &format!("n = V(a); r = {expression}; I(o) <+ r;"),
            f64::from(x),
        );
        assert_eq!(value, f64::from(expected), "{expression} at n = {x}");
    }
    // A function's integer argument, whatever the name is outside it, and
    // the value of a parameter.
    assert_eq!(
        current(
            "real x; integer n; parameter integer P = 7; parameter integer Q = ^(1 + ^P);\n\
             analog function integer odd; input x; integer x; odd = ^x; endfunction",
            "x = 2.5; n = 7; I(o) <+ odd(n) + 10 * Q;",
            0.0,
        ),
        11.0
    );
}

#[test]
fn a_bitwise_operator_on_a_real_says_to_convert_it() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o; \
             analog I(o) <+ |V(a); endmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("a reduction of a real refuses");
    assert!(error.to_string().contains("works on integers"), "{error}");
}

/// LRM 2.4 syntax 5-13: `,` separates the events of an event list as `or`
/// does.
#[test]
fn a_comma_separates_analog_events() {
    for separator in [",", " or "] {
        assert_eq!(
            current(
                "integer hits;",
                &format!(
                    "@(cross(V(a) - 1, 0){separator}timer(1.0)) hits = hits + 1;\n\
                     I(o) <+ hits + V(a);"
                ),
                2.0,
            ),
            2.0,
            "separator {separator:?}"
        );
    }
}

/// IEEE 1364-2005 A.8.3 lets an operand carry attributes.
#[test]
fn an_operand_may_carry_attributes() {
    assert_eq!(
        current("", "I(o) <+ V(a) + (* note = \"gain\" *) 2.0;", 1.0),
        3.0
    );
}

/// LRM 2.4 section 5.3.2: a named block may declare parameters, constants of
/// the block.
#[test]
fn a_block_declares_its_own_parameters() {
    assert_eq!(
        current(
            "",
            "begin : scaled\n parameter real k = 3;\n localparam integer n = 2;\n \
             I(o) <+ k * n * V(a);\nend",
            2.0,
        ),
        12.0
    );
}

/// A block parameter keeps the value its own names had: a declaration in
/// an inner block does not capture them.
#[test]
fn a_block_parameter_does_not_read_an_inner_declaration() {
    assert_eq!(
        current(
            "parameter real g = 1; parameter integer i = 4;",
            "begin : outer\n localparam real g2 = 2 * g; localparam integer i2 = i + 1;\n \
             begin : inner real g; g = 5; I(o) <+ g2; end\n \
             begin : loop integer i; for (i = 0; i < 2; i = i + 1) I(o) <+ 10 * i2; end\nend",
            0.0,
        ),
        102.0
    );
}

#[test]
fn anonymous_blocks_preserve_the_surrounding_locals_and_parameters() {
    let nested = format!(
        "begin : outer localparam real gain = 2; real x;
         x = V(a);
         {}
           begin : inner real x; x = 7; I(o) <+ gain * x; end
           I(o) <+ gain * x;
         {}
         end
         I(o) <+ gain;",
        "begin ".repeat(96),
        "end ".repeat(96),
    );
    assert_eq!(current("parameter real gain = 5;", &nested, 3.0), 25.0);
}

#[test]
fn a_block_parameter_that_changes_during_the_run_is_refused() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o; \
             analog begin : b parameter real k = V(a); I(o) <+ k; end endmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("a run-time block parameter refuses");
    assert!(
        error.to_string().contains("changes during the run"),
        "{error}"
    );
}

/// LRM 2.4 section 6.3.6: a netlist places no instance, so the placement
/// functions read their defaults.
#[test]
fn placement_functions_read_their_defaults() {
    assert_eq!(
        current(
            "",
            "I(o) <+ $xposition + $yposition + $angle + 10 * $hflip + 100 * $vflip;",
            0.0
        ),
        110.0
    );
}

/// LRM 2.4 section 3.6.1: a nature may declare attributes of its own, and a
/// derived nature inherits them; section 5.5.3 reads one through a net.
#[test]
fn nature_attributes_are_declared_inherited_and_read_through_a_net() {
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\n\
         nature HiVoltage : Voltage;\n  abstol = 1e-3;\n  maxval = 1e4;\n  huge = 2.5e26;\nendnature\n\
         nature HigherVoltage : HiVoltage;\n  maxval = 2e4;\nendnature\n\
         discipline hv; potential HigherVoltage; flow Current; enddiscipline\n\
         module m(a, o); inout a, o; electrical o; hv a;\n\
         analog I(o) <+ a.potential.abstol + a.potential.maxval + o.flow.abstol \
         + a.potential.huge * 0;\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    let value = device.try_evaluate().expect("the module evaluates")[0];
    assert_eq!(value, 1e-3 + 2e4 + 1e-12);
}

/// LRM 2.4 section 3.6.2.5: a discipline overrides an attribute of a nature
/// it binds, for its own nets only.
#[test]
fn a_discipline_overrides_the_attributes_of_its_natures() {
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\n\
         discipline lowv;\n  potential Voltage;\n  potential.abstol = 1e-9;\n  flow Current;\n  \
         flow.abstol = 1e-15;\nenddiscipline\n\
         module m(a, o); inout a, o; lowv a; electrical o;\n\
         analog I(o) <+ a.potential.abstol + a.flow.abstol + o.potential.abstol;\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(
        device.try_evaluate().expect("the module evaluates")[0],
        1e-9 + 1e-15 + 1e-6
    );
}

#[test]
fn a_discipline_cannot_override_an_access_function() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\n\
             discipline odd; potential Voltage; potential.access = Q; flow Current; enddiscipline\n\
             module m(a); inout a; odd a; analog V(a) <+ 1; endmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("an access override refuses");
    assert!(
        error.to_string().contains("cannot override the access"),
        "{error}"
    );
}

/// A continuous `` `default_discipline `` gives its discipline to every
/// port that declares none, as LRM 2.2 and Spectre do (LRM 2.4 section 10.2
/// limits the directive to discrete disciplines).
#[test]
fn a_continuous_default_discipline_types_undeclared_ports() {
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\n`default_discipline electrical\n\
         module m(a, o); inout a, o;\nanalog I(o) <+ 2 * V(a);\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[1.5, 0.0]);
    assert_eq!(device.try_evaluate().expect("the module evaluates")[0], 3.0);
}

/// The directive leaves a port discrete that its module, or one placed
/// below it, reads or drives as logic.
#[test]
fn a_continuous_default_discipline_leaves_digital_ports_discrete() {
    rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    })
    .compile_runtime(
        "`include \"disciplines.vams\"\n`default_discipline electrical\n\
             module inv(a, y); input a; output y; assign y = ~a; endmodule\n\
             module two(a, y); input a; output y; wire m; inv u1(a, m); inv u2(m, y); endmodule\n\
             module top(o); inout o; reg d; wire q; two u(d, q); initial d = 1;\n\
             analog I(o) <+ q ? 1m : 0;\nendmodule\n",
        Some("top"),
    )
    .expect("the digital modules keep discrete ports");
}

#[test]
fn qualified_default_disciplines_select_each_declaration_and_keep_alias_spellings() {
    let source = r#"
discipline low; domain discrete; enddiscipline
discipline high; domain discrete; enddiscipline
`define STORAGE reg
`default_discipline low `STORAGE
`default_discipline low tri
`default_discipline high wire
`default_discipline low triand
`default_discipline high wand
`default_discipline high trior
`default_discipline low wor
`default_discipline low wreal
`default_discipline high integer
`default_discipline high real
`default_discipline low tri0
`default_discipline high tri1
`default_discipline high
module first(a,b,c,d,e,f,g,h,i,j,k,l,m);
  output a,b,c,d,e,f,g,h,i,k,l,m; output real j;
  reg a; tri b; wire c; triand d; wand e; trior f; wor g;
  wreal h; integer i; tri0 k; tri1 l;
  initial begin a=1; i=2; j=1.25; end
  assign h=1.25; assign m=1;
endmodule
`default_discipline low wire
module second(output wire q, output tri w); assign q=1; assign w=1; endmodule
`default_discipline
module third(output wire q, output tri w); assign q=1; assign w=1; endmodule
"#;
    for (module, expected, general) in [
        ("first", "llhlhhllhhlhh", Some("high")),
        ("second", "ll", Some("high")),
        ("third", "--", None),
    ] {
        let artifact = rspice_veriloga::VerilogACompiler::default()
            .compile_canonical_ir_module(source, Some(module))
            .unwrap();
        let ports = &artifact.hir.ports;
        assert_eq!(artifact.hir.default_discipline.as_deref(), general);
        let actual: String = ports
            .iter()
            .map(|port| match port.qualified_discipline.as_deref() {
                Some("low") => 'l',
                Some("high") => 'h',
                None => '-',
                value => panic!("{}: {value:?}", port.name),
            })
            .collect();
        assert_eq!(actual, expected, "{module} {ports:?}");
    }
}

#[test]
fn invalid_default_discipline_qualifiers_fail_at_the_directive() {
    for (operand, expected) in [
        ("logic bogus", "qualifier"),
        ("logic wire reg", "reg"),
        ("electrical reg", "requires a discrete discipline"),
        ("missing wire", "missing"),
    ] {
        let source = format!("`default_discipline {operand}\nmodule m; endmodule\n");
        let msg = rspice_veriloga::VerilogACompiler::default()
            .compile_canonical_ir_module(&source, Some("m"))
            .err()
            .expect("invalid default")
            .to_string();
        assert!(msg.contains(expected), "{operand}: {msg}");
    }
}

/// A module declared inside another is SystemVerilog (IEEE 1800 section
/// 23.4); it is refused once, by name, and the outer module's later items
/// are not reported as stray text.
#[test]
fn a_nested_module_is_refused_once_by_name() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule outer(a); inout a; electrical a;\n\
             module inner(b); inout b; electrical b; analog I(b) <+ 0; endmodule\n\
             analog I(a) <+ 0;\nendmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("a nested module is refused");
    let message = error.to_string();
    assert!(
        message.contains("module 'inner' is declared inside module 'outer'")
            && !message.contains("Unexpected token"),
        "{message}"
    );
}

/// A parse error names the token as the source holds it, never the
/// parser's own name for the token's kind.
#[test]
fn an_empty_brace_list_names_the_brace_it_found() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\nmodule m(a); inout a; electrical a;\n\
             integer k; analog begin k = {}; I(a) <+ k; end\nendmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("an empty brace list is an error");
    let message = error.to_string();
    assert!(
        message.contains("found '}'") && !message.contains("RBrace"),
        "{message}"
    );
}
