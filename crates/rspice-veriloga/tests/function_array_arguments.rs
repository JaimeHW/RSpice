//! Arrays as arguments of analog functions (Verilog-AMS LRM 2.4 sections
//! 4.7.1 to 4.7.3): copied in and out as declared, with exact derivatives
//! through the call and the shapes checked when the module compiles.

use rspice_veriloga::VerilogACompiler;
use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::error::CompileError;

mod support;

use support::{DeviceFixture, collect_stamps};

fn module(declarations: &str, analog: &str) -> String {
    format!(
        "`include \"disciplines.vams\"\n\
         module dut(p, q); inout p, q; electrical p, q;\n{declarations}\n\
         analog begin\n{analog}\nend\nendmodule\n"
    )
}

/// The current of each contribution, and dI/dV(p) of each terminal.
fn evaluate(device: &mut VerilogADevice, bias: [f64; 2]) -> (Vec<f64>, [f64; 2]) {
    device.update_voltages(&bias);
    let currents = device.try_evaluate().expect("the module evaluates");
    let (matrix, _) = collect_stamps(device, &bias);
    let slope = |row| matrix.get(&(row, 0)).copied().unwrap_or(0.0);
    (currents, [slope(0), slope(1)])
}

fn compile_error(source: &str) -> String {
    VerilogACompiler::default()
        .compile_runtime(source, None)
        .map(|_| ())
        .expect_err("the module must be refused")
        .to_string()
}

const POLY: &str = "analog function real poly; input a; input x; real a[0:2]; real x;\n\
     integer i; begin poly = 0; for (i = 2; i >= 0; i = i - 1) poly = poly * x + a[i]; end\n\
     endfunction\n";

/// Coefficients that depend on the bias give the call a derivative through
/// the array as well as through the argument.
#[test]
fn an_input_array_carries_values_and_derivatives_into_the_function() {
    for (direction, kind) in [
        ("input a;", "real a[0:2];"),
        ("input [0:2] a;", "real a;"),
        ("input a[0:2];", "real a;"),
        ("input [0:2] a;", "real a[0:2];"),
        ("input real a[0:2];", ""),
    ] {
        let source = module(
            &format!(
                "real c[0:2];\nanalog function real poly; {direction} input x; {kind} real x;\n\
                 poly = a[0] + x * (a[1] + x * a[2]); endfunction"
            ),
            "c[0] = V(p) * V(p); c[1] = 2; c[2] = 3 * V(p);\nI(p) <+ poly(c, V(p));",
        );
        let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
        for x in [0.5, -1.25] {
            let (currents, slopes) = evaluate(&mut device, [x, 0.0]);
            assert_eq!(currents[0], x * x + x * (2.0 + x * (3.0 * x)));
            assert_eq!(slopes[0], 2.0 * x + 2.0 + 9.0 * x * x, "{direction} {kind}");
        }
    }
}

/// The LRM's own example: `x` is updated through the inout array, and the
/// second array is an assignment pattern of variables.
#[test]
fn an_inout_array_returns_what_the_function_added() {
    let source = module(
        "real x[0:1], y, z, dummy;\n\
         analog function real arrayadd; inout [0:1]a; input [0:1]b; real a[0:1], b[0:1];\n\
         integer i; begin for (i = 0; i < 2; i = i + 1) begin a[i] = a[i] + b[i]; end end\n\
         endfunction",
        "x[0] = 5; x[1] = 10 * V(p); y = 3 * V(p); z = 6;\n\
         dummy = arrayadd(x, '{y, z});\nI(p) <+ x[0] + 100 * x[1]; I(q) <+ dummy;",
    );
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    let (currents, slopes) = evaluate(&mut device, [2.0, 0.0]);
    assert_eq!(currents, [5.0 + 6.0 + 100.0 * 26.0, 0.0]);
    assert_eq!(slopes, [3.0 + 1000.0, 0.0]);
}

/// An output array starts at zero and is copied to a whole array or to the
/// variables a list names; an inout array the call never assigns leaves the
/// caller's untouched; an input array keeps the function's writes private.
#[test]
fn output_arrays_are_zeroed_and_copied_to_arrays_and_lists() {
    let source = module(
        "real whole[2:0], first, cells[0:3], kept[0:1], given[0:1], dummy; integer k;\n\
         analog function real fill; input x; output out; inout keep; input priv;\n\
         real x, out[2:0], keep[0:1], priv[0:1];\n\
         begin out[2] = x; out[1] = x * x; priv[0] = priv[0] + 1; fill = priv[0] + priv[1];\n\
         if (x > 100) keep[0] = 7; end endfunction",
        "whole[0] = 9; cells[3] = 9; first = 9; k = 1;\n\
         kept[0] = 11; kept[1] = 12; given[0] = V(p); given[1] = 1;\n\
         dummy = fill(V(p), whole, kept, given);\n\
         dummy = dummy + fill(2 * V(p), '{first, cells[k], cells[3]}, kept, '{1, given[0]});\n\
         I(p) <+ whole[2] + 10 * whole[1] + 100 * whole[0] + 1000 * first + 1e4 * cells[1]\n\
                 + 1e5 * cells[3];\n\
         I(q) <+ dummy + 100 * kept[0] + 1000 * kept[1] + 1e5 * given[0];",
    );
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    for x in [0.5, 3.0] {
        let (currents, slopes) = evaluate(&mut device, [x, 0.0]);
        assert_eq!(currents[0], x + 10.0 * x * x + 2000.0 * x + 4e4 * x * x);
        assert_eq!(slopes[0], 1.0 + 20.0 * x + 2000.0 + 8e4 * x);
        assert_eq!(currents[1], 2.0 * x + 4.0 + 1100.0 + 12000.0 + 1e5 * x);
        assert_eq!(slopes[1], 2.0 + 1e5);
    }
}

/// Elements pair up from left to right, as in an array assignment, and a
/// call that reverses every index says so once.
#[test]
fn opposite_directions_pair_elements_left_to_right_with_a_warning() {
    let source = module(
        &format!("real c[2:0], d[5:7];\n{POLY}"),
        "c[2] = 1; c[1] = 2; c[0] = 3; d[5] = 1; d[6] = 2; d[7] = 3;\n\
         I(p) <+ poly(c, V(p)); I(q) <+ poly(d, V(p));",
    );
    let compiled = VerilogACompiler::default()
        .compile_runtime(&source, None)
        .expect("equal sizes compile");
    let warnings: Vec<_> = compiled
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "VA-SEM-ARRAY-ARGUMENT-ORDER")
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let text = &warnings[0].message;
    for part in ["'a'", "'poly'", "[0:2]", "[2:0]", "a[0] is c[2]"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    let (currents, slopes) = evaluate(&mut device, [2.0, 0.0]);
    assert_eq!(currents, [17.0, 17.0]);
    assert_eq!(slopes, [14.0, 14.0]);
}

#[test]
fn an_argument_that_does_not_fit_names_the_function_the_argument_and_both_sizes() {
    for (call, parts) in [
        (
            "poly(d, V(p))",
            &[
                "'a'",
                "'poly'",
                "[0:2] (3 elements)",
                "'d'",
                "[0:3] (4 elements)",
            ][..],
        ),
        (
            "poly('{1, 2}, V(p))",
            &["'a'", "'poly'", "[0:2]", "requires 3 elements, found 2"],
        ),
        (
            "poly(k, V(p))",
            &["'a'", "array of real", "'k'", "array of integer"],
        ),
        ("poly(s, V(p))", &["'a'", "[0:2]", "'s' is not an array"]),
        (
            "poly(1.5, V(p))",
            &["'a'", "[0:2]", "a single value is passed"],
        ),
        (
            "poly(c, c)",
            &["'x'", "is a single value", "'c'", "[0:2] (3 elements)"],
        ),
        ("set(given)", &["'a'", "'set'", "'given' is a parameter"]),
        (
            "set('{s, 1, s})",
            &["output argument 'a' must be an assignable variable"],
        ),
        ("poly(missing, V(p))", &["missing"]),
    ] {
        let error = compile_error(&module(
            &format!(
                "real c[0:2], d[0:3], s; integer k[0:2];\n\
                 parameter real given[0:2] = '{{1, 2, 3}};\n{POLY}\
                 analog function real set; output a; real a[0:2]; set = a[0]; endfunction"
            ),
            &format!("c[0] = 1; d[0] = 1; s = 1; k[0] = 1; I(p) <+ {call};"),
        ));
        for part in parts {
            assert!(error.contains(part), "{call}: {error}");
        }
    }
}

/// The parser's errors point at the argument, not at the line after the
/// function.
#[test]
fn a_wrong_argument_declaration_is_reported_where_it_is_written() {
    for (declaration, detail) in [
        ("input a; real a = 1;", "cannot have an initial value"),
        ("input real a; integer a;", "two different types"),
        ("input [0:1] a[0:1]; real a;", "before and after its name"),
        ("input a; output a; real a;", "declared twice"),
        (
            "input [0:1] a; real a[0:2];",
            "[0:1] on its direction line and [0:2]",
        ),
    ] {
        let source = format!(
            "module dut(p); inout p; electrical p;\nreal c[0:2];\n\
             analog function real f; input x; real x;\n{declaration}\nf = x;\nendfunction\n\
             analog begin c[0] = 0; I(p) <+ f(V(p), c); end\nendmodule\n"
        );
        let error = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .map(|_| ())
            .expect_err(declaration);
        assert!(error.to_string().contains(detail), "{declaration}: {error}");
        let span = match error {
            CompileError::Parser(error) => error.span,
            CompileError::Semantic(error) => error.span,
            other => panic!("{declaration}: {other}"),
        };
        let start = source.find(declaration).expect("the declaration");
        assert!(
            (start..start + declaration.len()).contains(&(span.start as usize)),
            "{declaration}: reported at {}",
            &source[span.start as usize..]
        );
    }
}

/// Functions pass their arrays on to other functions; a call that writes the
/// module's array, itself or through another function, cannot see its own
/// input change.
#[test]
fn nested_calls_pass_arrays_on_and_never_alias_a_written_one() {
    let source = module(
        &format!(
            "real c[0:2], m[0:1][1:3]; integer row;\n{POLY}\
             analog function real twice; input a, x; real a[0:2], x;\n\
             twice = poly(a, x) + poly(a, 2 * x); endfunction\n\
             analog function real scaled; input a, x; real a[0:2], x; real b[3:1]; integer i;\n\
             begin b = a; for (i = 1; i <= 3; i = i + 1) b[i] = 2 * b[i];\n\
             scaled = poly('{{b[3], b[2], b[1]}}, x); end endfunction\n\
             analog function real overwrite; input a; real a[0:2];\n\
             begin c[0] = 50; overwrite = a[0]; end endfunction\n\
             analog function real pick; input t, r; real t[0:1][1:3]; integer r;\n\
             pick = t[r][1] + 10 * t[r][3]; endfunction"
        ),
        "c[0] = V(p); c[1] = 2; c[2] = 3; row = 1;\n\
         m[0][1] = 1; m[0][2] = 2; m[0][3] = 3; m[1][1] = V(p); m[1][2] = 5; m[1][3] = 6;\n\
         I(p) <+ twice(c, V(p)) + scaled(c, V(p));\n\
         I(q) <+ overwrite(c) + 100 * pick(m, row);",
    );
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    let x = 0.5;
    let poly = |x: f64, c0: f64| c0 + 2.0 * x + 3.0 * x * x;
    let (currents, slopes) = evaluate(&mut device, [x, 0.0]);
    assert_eq!(
        currents[0],
        poly(x, x) + poly(2.0 * x, x) + 2.0 * poly(x, x)
    );
    assert_eq!(slopes[0], (3.0 + 6.0 * x) * 3.0 + 5.0 + 24.0 * x);
    assert_eq!(currents[1], x + 100.0 * (x + 60.0));
    assert_eq!(slopes[1], 101.0);
}

/// A parameter array is a table a function reads; its bounds, the argument's
/// and a loop's follow a parameter the instance sets.
#[test]
fn a_parameter_array_and_parameter_bounds_reach_the_function() {
    let source = module(
        "parameter integer n = 3; parameter real t[0:2] = '{1, 2, 4};\n\
         analog function real total; input a; real a[0:m-1]; parameter integer m = n;\n\
         integer i; begin for (i = 0; i < m; i = i + 1) total = total + a[i]; end endfunction\n\
         integer k; analog function real at; input a, i; real a[0:2]; integer i; at = a[i];\n\
         endfunction",
        "k = V(p) > 1 ? 2 : 1;\nI(p) <+ total(t) * V(p); I(q) <+ at(t, k) * V(p);",
    );
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    assert_eq!(
        evaluate(&mut device, [0.5, 0.0]),
        (vec![3.5, 1.0], [7.0, 2.0])
    );
    assert_eq!(
        evaluate(&mut device, [2.0, 0.0]),
        (vec![14.0, 8.0], [7.0, 4.0])
    );
}

/// A parameter's value passes a parameter array whole, and an instance's
/// override of what the array is made of reaches the result.
#[test]
fn a_parameter_value_passes_a_parameter_array() {
    let source = module(
        &format!(
            "parameter real g = 3; parameter real c[2:0] = '{{1, 2, g}};\n{POLY}\
             analog function real corner; input m; real m[0:1][1:2];\n\
             corner = m[0][2] + 10 * m[1][1]; endfunction\n\
             localparam real t[0:1][0:1] = '{{'{{1, g}}, '{{4, 5}}}};\n\
             parameter real k = poly(c, 2); localparam real j = corner(t);"
        ),
        "I(p) <+ k; I(q) <+ j;",
    );
    let mut device = DeviceFixture::compile(&source).device("X", &[1, 2]);
    assert_eq!(evaluate(&mut device, [0.0, 0.0]).0, [17.0, 43.0]);
    device.try_set_parameter("g", 5.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(evaluate(&mut device, [0.0, 0.0]).0, [25.0, 45.0]);
}

/// An array used as one value inside a function is named as the function
/// names it.
#[test]
fn an_array_used_as_a_single_value_in_a_function_is_named() {
    for call in ["f(V(p), c)", "$limit(V(p), f, c)"] {
        for body in ["f = x + c;", "f = x + own;"] {
            let source = module(
                &format!(
                    "real c[0:1]; analog function real f; input x, {}; real x, c[0:1], own[0:1];\n\
                     {} {body} endfunction",
                    if call.starts_with('$') { "y, c" } else { "c" },
                    if call.starts_with('$') { "real y;" } else { "" },
                ),
                &format!("c[0] = 1; I(p) <+ {call};"),
            );
            let name = if body.contains("own") { "own" } else { "c" };
            let error = compile_error(&source);
            assert!(
                error.contains(&format!("Array '{name}' cannot be used as a single value")),
                "{call} {body}: {error}"
            );
        }
    }
}

/// A parameter's value and a `$limit` function stay expressions: the array
/// is held element by element, also when it is written or read at an index
/// known only during the run.
#[test]
fn a_parameter_value_and_a_limit_function_take_arrays() {
    let source = module(
        &format!(
            "{POLY}\
             parameter real x0 = 2;\n\
             parameter real start = poly('{{1, x0, 3}}, 2);\n\
             parameter real fixed[0:1] = '{{0.25, 0.5}}; integer which;\n\
             analog function real step; input vnew, vold, size, k; real vnew, vold, size[1:0];\n\
             integer k; real own[0:1]; integer i;\n\
             begin for (i = 0; i < 2; i = i + 1) own[i] = size[i] / 2; own[k] = 2 * own[k];\n\
             if (vnew > vold) begin step = min(vnew, vold + own[k]); end else step = vnew; end\n\
             endfunction\n\
             analog function real plain; input vnew, vold, size, k; real vnew, vold, size[0:1];\n\
             integer k; plain = min(vnew, vold + size[k]); endfunction"
        ),
        "which = 1;\n\
         I(p) <+ $limit(V(p), step, '{0.5, 0.25}, which) + 100 * start;\n\
         I(q) <+ $limit(V(p), plain, fixed, 0);",
    );
    let fixture = DeviceFixture::compile(&source);
    let mut device = fixture.device("X", &[1, 2]);
    let iterate = |device: &mut VerilogADevice, x: f64| {
        device.update_voltages(&[x, 0.0]);
        device.try_evaluate().expect("the module evaluates")
    };
    assert_eq!(iterate(&mut device, 0.0), [1700.0, 0.0]);
    assert_eq!(iterate(&mut device, 2.0), [1700.5, 0.25]);
    assert_eq!(iterate(&mut device, 2.0), [1701.0, 0.5]);
    let mut device = fixture.device("Y", &[1, 2]);
    device.try_set_parameter("x0", 5.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(iterate(&mut device, 0.0), [2300.0, 0.0]);
}
