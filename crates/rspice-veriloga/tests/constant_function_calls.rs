//! Function calls in a parameter's value: LRM 2.4 Annex A.8.4 admits an
//! analog function (`constant_analog_function_call`) and IEEE 1364-2005
//! section 10.4.5 a digital constant function.

mod support;

use support::DeviceFixture;

/// A parameter's value calls an analog function, and a localparam calls it
/// on that parameter; an instance's override flows through the call.
#[test]
fn a_parameter_value_calls_an_analog_function() {
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\n\
         module m(a, o); inout a, o; electrical a, o;\n\
         analog function real twice;\n  input x; real x;\n  twice = 2 * x;\nendfunction\n\
         parameter real k = twice(3);\nlocalparam real j = twice(k);\n\
         analog I(o) <+ k + j;\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(
        device.try_evaluate().expect("the module evaluates")[0],
        18.0
    );
}

/// A function that branches or loops, and an argument that reads an array
/// element, give a localparam the value they give a parameter.
#[test]
fn a_localparam_calls_a_function_that_branches_and_reads_an_element() {
    let source = "`include \"disciplines.vams\"\n\
         module m(a, b); inout a, b; electrical a, b;\n\
         analog function real pick;\n  input x; real x; integer i;\n  \
         begin if (x > 2) pick = 7; else for (i = 0; i < 3; i = i + 1) pick = pick + 3; end\n\
         endfunction\n\
         parameter real g = 3;\nlocalparam real t[0:1] = '{1, g};\n\
         localparam real j = pick(t[1]), k = pick(t[0]) + 2 * g;\n\
         analog begin I(a) <+ j; I(b) <+ k; end\nendmodule\n";
    let mut device = DeviceFixture::compile(source).device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(device.try_evaluate().unwrap(), [7.0, 15.0]);
    device.try_set_parameter("g", 1.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(device.try_evaluate().unwrap(), [9.0, 11.0]);
}

#[test]
fn a_parameter_value_cannot_call_a_function_that_sets_an_output() {
    let error = rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(
            "`include \"disciplines.vams\"\n\
             module m(o); inout o; electrical o;\n\
             analog function real f;\n  input x; output y; real x, y;\n  \
             begin y = x; f = x; end\nendfunction\n\
             parameter real p = 1;\nparameter real k = f(3, p);\n\
             analog I(o) <+ k;\nendmodule\n",
            None,
        )
        .map(|_| ())
        .expect_err("an output argument refuses");
    assert!(
        error
            .to_string()
            .contains("sets no output or inout argument"),
        "{error}"
    );
}

/// A localparam calls a digital constant function (IEEE 1364-2005 section
/// 10.4.5), as parameterised RTL sizes its vectors.
#[test]
fn a_localparam_calls_a_digital_constant_function() {
    let fixture = DeviceFixture::compile(
        "`include \"disciplines.vams\"\n\
         module m(a, o); inout a, o; electrical a, o;\n\
         function integer clog;\n  input integer n;\n  integer k;\n  begin\n    \
         clog = 0;\n    for (k = n - 1; k > 0; k = k >> 1) clog = clog + 1;\n  end\n\
         endfunction\n\
         localparam integer W = clog(9);\nanalog I(o) <+ W;\nendmodule\n",
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(device.try_evaluate().expect("the module evaluates")[0], 4.0);
}
