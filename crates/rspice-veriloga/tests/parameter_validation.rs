mod support;

use rspice_veriloga::VerilogACompiler;
use rspice_veriloga::device::ParameterValueError;
use support::DeviceFixture;

#[test]
fn integer_parameter_defaults_and_overrides_use_numeric_assignment_conversion() {
    let model = DeviceFixture::compile(
        "module rounded_parameters(p,n); inout p,n; electrical p,n; parameter real input_value=1.5; parameter integer fixed=-1.5, derived=input_value; analog I(p,n)<+fixed+derived; endmodule",
    );
    let mut device = model.device("X", &[1, 0]);
    assert_eq!(device.try_evaluate().unwrap()[0], 0.0);
    for value in [-2.5_f64, -0.5, 0.49, 0.5, 1.5, 2.5] {
        assert_eq!(device.try_set_parameter("fixed", value), Ok(true));
        assert_eq!(device.try_set_parameter("input_value", value), Ok(true));
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(device.try_evaluate().unwrap()[0], 2.0 * value.round());
    }
}

#[test]
fn array_elements_from_environment_defaults_validate_before_use() {
    let fixture = DeviceFixture::compile(
        "module m(p); inout p; electrical p;
         parameter real t=$temperature;
         parameter real a[1:0]='{t,2*t} from [0:750];
         localparam integer taps[0:0]='{t/100.0};
         analog I(p)<+a[0]+a[1]+taps[0]; endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    for (temp, expected) in [(300.0, 903.0), (360.0, 1084.0)] {
        device.try_set_temperature(temp).unwrap();
        device.update_voltages(&[0.0]);
        assert_eq!(device.try_evaluate().unwrap(), [expected]);
    }
    let error = device.try_set_temperature(400.0).unwrap_err();
    assert!(error.to_string().contains("a[0]"), "{error}");
    assert_eq!(device.parameter_state("t"), Some((360.0, false)));

    // An unused element still needs to be a valid value of its type.
    for element in ["integer a[0:0]='{1e7*t}", "real a[0:0]='{1.0/(t-t)}"] {
        let fixture = DeviceFixture::compile(&format!(
            "module m(p); inout p; electrical p;
             parameter real t=$temperature; parameter {element};
             analog I(p)<+V(p); endmodule"
        ));
        assert!(fixture.try_device("X", &[1]).is_err(), "{element}");
    }
}

#[test]
fn array_setup_checks_do_not_shadow_an_escaped_scalar_parameter() {
    let fixture = DeviceFixture::compile(
        r"module m(p); inout p; electrical p;
          parameter real t=2.0;
          parameter real a[0:0]='{2*t} from [0:10];
          parameter real \a[0] =3.0;
          analog I(p)<+a[0]+10*\a[0] ; endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    assert_eq!(device.try_evaluate().unwrap(), [34.0]);
    device.try_set_parameter("a[0]", 12.0).unwrap();
    device.try_set_parameter("t", 3.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(device.try_evaluate().unwrap(), [126.0]);
    device.try_set_parameter("t", 6.0).unwrap();
    assert!(device.try_resolve_parameter_defaults().is_err());
}

#[test]
fn array_elements_follow_scalar_overrides_even_without_explicit_range() {
    for decl in [
        "parameter integer a[0:0]='{t*1e7}",
        "localparam real a[0:0]='{1.0/(t-300.0)}",
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module m(p); inout p; electrical p;
             parameter real t=10; {decl};
             analog I(p)<+V(p); endmodule"
        ));
        let mut device = fixture.device("X", &[1]);
        device.try_set_parameter("t", 300.0).unwrap();
        assert!(device.try_resolve_parameter_defaults().is_err(), "{decl}");
    }
}

#[test]
fn array_elements_preserve_constant_math_and_deferred_selection() {
    let fixture = DeviceFixture::compile(
        "module m(p); inout p; electrical p;
         parameter real t=$temperature;
         parameter real a[1:0]='{hypot(3,4), t>320 ? cos(0)+t : sin(0)};
         analog I(p)<+a[0]+a[1]; endmodule",
    );
    let mut device = fixture.device("X", &[1]);
    for (temp, expected) in [(300.0, 5.0), (360.0, 366.0)] {
        device.try_set_temperature(temp).unwrap();
        device.update_voltages(&[0.0]);
        assert_eq!(device.try_evaluate().unwrap(), [expected]);
    }
}

#[test]
fn packed_range_endpoints_and_exclusions_are_sized_before_validation() {
    // The eight-bit sum wraps to one at the numeric comparison boundary.
    for range in ["from [8'd255+8'd2:inf)", "from (-inf:8'd255+8'd2]"] {
        let model = DeviceFixture::compile(&format!(
            "module m(p); inout p; electrical p;
             parameter real x=1.0 {range};
             parameter real a[0:0]='{{1.0}} {range};
             analog I(p)<+x+a[0]; endmodule"
        ));
        let mut device = model.device("X", &[1]);
        assert_eq!(device.try_evaluate().unwrap(), [2.0]);
    }

    let model = DeviceFixture::compile(
        "module m(p); inout p; electrical p;
         parameter integer k=0;
         parameter real x=1.0 exclude ((k?8'd255:8'd253)+8'd2);
         analog I(p)<+x; endmodule",
    );
    let mut device = model.device("X", &[1]);
    device.try_set_parameter("k", 1.0).unwrap();
    assert!(device.try_resolve_parameter_defaults().is_err());

    let invalid = "module m(p); inout p; electrical p;
                   parameter real a[0:0]='{1.0} exclude (8'd255+8'd2);
                   analog I(p)<+a[0]; endmodule";
    let error = VerilogACompiler::default().compile(invalid).unwrap_err();
    assert!(error.to_string().contains("a[0]"), "{error}");
}

#[test]
fn instance_overrides_precede_default_range_validation() {
    let model = DeviceFixture::compile(
        "module required_parameter(p,n); inout p,n; electrical p,n; parameter real gain=0 from (0:inf); parameter integer derived=1.0/gain; analog I(p,n)<+derived*gain*V(p,n); endmodule",
    );
    let builder = rspice_veriloga::device::DeviceBuilder::new(model.model.clone(), "X")
        .nodes(&[1, 0])
        .param("gain", 2.0);
    #[cfg(feature = "native")]
    let builder = builder.canonical_ir(model.canonical_ir.clone());
    let mut device = builder
        .try_build()
        .expect("a valid final instance overrides the placeholder default");
    device.update_voltages(&[3.0]);
    assert_eq!(device.try_evaluate().unwrap()[0], 6.0);
    assert!(
        model.try_device("INVALID", &[1, 0]).is_err(),
        "the unoverridden instance remains invalid"
    );
}

#[test]
fn integer_constant_comparisons_do_not_round_distinct_operands_equal() {
    for (left, right, expected) in [
        (
            "9007199254740992+1",
            "9007199254740992",
            [0.0, 1.0, 0.0, 0.0, 1.0, 1.0],
        ),
        (
            "-(9007199254740992+1)",
            "-9007199254740992",
            [0.0, 1.0, 1.0, 1.0, 0.0, 0.0],
        ),
        // A real operand requires real arithmetic and its specified rounding.
        (
            "9007199254740992+1.0",
            "9007199254740992",
            [1.0, 0.0, 0.0, 1.0, 0.0, 1.0],
        ),
    ] {
        for (operator, expected) in ["==", "!=", "<", "<=", ">", ">="].into_iter().zip(expected) {
            let source = format!(
                "module exact_comparison(p,n); inout p,n; electrical p,n;
                parameter integer flag = ({left}) {operator} ({right});
                analog I(p,n) <+ flag; endmodule"
            );
            let model = DeviceFixture::compile(&source);
            let mut device = model.device("X", &[1, 0]);
            assert_eq!(
                device.try_evaluate().unwrap(),
                vec![expected],
                "({left}) {operator} ({right})"
            );
        }
    }
}

fn parameter_model() -> DeviceFixture {
    DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module checked_parameters(p, n);
    inout p, n;
    electrical p, n;
    parameter integer count = 2 from [1:4] exclude 3;
    parameter real gain = 0.5 from (0:1];
    analog I(p, n) <+ count * gain * V(p, n);
endmodule
"#,
    )
}

fn dependent_range_model() -> DeviceFixture {
    DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module dependent_ranges(p, n);
    inout p, n;
    electrical p, n;
    parameter real lower = 1.0;
    parameter real upper = 5.0;
    parameter real forbidden = 4.0;
    parameter real value = 3.0 from [lower:upper] exclude forbidden;
    analog I(p, n) <+ value * V(p, n);
endmodule
"#,
    )
}

fn computed_range_model() -> DeviceFixture {
    DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module computed_ranges(p, n);
    inout p, n;
    electrical p, n;
    parameter real lower = 1.0;
    parameter real upper_base = 5.0;
    parameter real scale = 2.0;
    parameter real offset = 1.0;
    parameter real forbidden_offset = 1.5;
    parameter real value = 10.0 from [lower:upper_base * scale + offset]
        exclude lower + forbidden_offset;
    analog I(p, n) <+ value * V(p, n);
endmodule
"#,
    )
}

fn cross_scope_range_model() -> DeviceFixture {
    DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module cross_scope_ranges(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance" *) parameter real length = 2.0;
    parameter real overlap = 1.0 from [0:length);
    analog I(p, n) <+ overlap * V(p, n);
endmodule
"#,
    )
}

#[test]
fn compiled_parameters_preserve_declared_constraints() {
    let model = parameter_model();
    let count = &model.parameters[0];
    assert!(count.is_integer);
    assert_eq!(count.min, Some(1.0));
    assert_eq!(count.max, Some(4.0));
    assert!(!count.min_exclusive);
    assert!(!count.max_exclusive);
    assert_eq!(count.exclude, [3.0]);

    let gain = &model.parameters[1];
    assert!(!gain.is_integer);
    assert!(gain.min_exclusive);
    assert!(!gain.max_exclusive);
}

#[test]
fn checked_parameter_assignment_rejects_invalid_values_without_mutation() {
    let model = parameter_model();
    let mut device = model.device("A1", &[1, 0]);

    assert_eq!(device.try_set_parameter("missing", 1.0), Ok(false));
    assert_eq!(device.try_set_parameter("count", 3.5), Ok(true));

    assert!(matches!(
        device.try_set_parameter("count", 2.5),
        Err(ParameterValueError::Excluded { .. })
    ));
    assert!(matches!(
        device.try_set_parameter("count", 3.0),
        Err(ParameterValueError::Excluded { .. })
    ));
    assert!(matches!(
        device.try_set_parameter("count", 5.0),
        Err(ParameterValueError::OutOfRange { .. })
    ));
    assert!(matches!(
        device.try_set_parameter("gain", 0.0),
        Err(ParameterValueError::OutOfRange { .. })
    ));
    assert!(matches!(
        device.try_set_parameter("gain", f64::NAN),
        Err(ParameterValueError::NonFinite { .. })
    ));

    device.update_voltages(&[2.0]);
    let current = device.try_evaluate().expect("valid state evaluates")[0];
    assert_eq!(current.to_bits(), 4.0_f64.to_bits());
}

/// `exclude` without `from` (the CMC `MPRex` form): no interval, but the
/// listed values are refused exactly as an exclusion inside a range is.
fn exclude_only_model() -> DeviceFixture {
    DeviceFixture::compile(
        r#"
`include "disciplines.vams"
module exclude_only(p, n);
    inout p, n;
    electrical p, n;
    parameter real forbidden = 2.0;
    parameter real lp = 1.0e-8 exclude 0.0 exclude forbidden;
    analog I(p, n) <+ lp * V(p, n);
endmodule
"#,
    )
}

#[test]
fn exclude_without_from_refuses_the_excluded_value_and_accepts_its_neighbours() {
    let model = exclude_only_model();
    let lp = &model.parameters[1];
    assert_eq!((lp.min, lp.max), (None, None));
    assert_eq!(lp.exclude, [0.0]);
    assert_eq!(lp.exclude_parameters, [0]);

    let mut device = model.device("EXCLUDE_ONLY", &[1, 0]);
    assert!(matches!(
        device.try_set_parameter("lp", 0.0),
        Err(ParameterValueError::Excluded { .. })
    ));
    for value in [-1.0e-300, 1.0e-300, -5.0, 1.0e6] {
        assert_eq!(device.try_set_parameter("lp", value), Ok(true), "{value}");
    }

    let builder = rspice_veriloga::device::DeviceBuilder::new(model.model.clone(), "EXCLUDED")
        .nodes(&[1, 0])
        .param("lp", 0.0);
    #[cfg(feature = "native")]
    let builder = builder.canonical_ir(model.canonical_ir.clone());
    let error = builder
        .try_build()
        .expect_err("an instance setting the excluded value must not construct");
    assert!(error.to_string().contains("explicitly excluded"), "{error}");

    let mut referenced = model.device("EXCLUDE_ONLY_REFERENCE", &[1, 0]);
    referenced
        .try_set_parameter("lp", 3.0)
        .expect("scalar assignment is valid");
    referenced
        .try_set_parameter("forbidden", 3.0)
        .expect("scalar assignment is valid");
    let error = referenced
        .try_resolve_parameter_defaults()
        .expect_err("a referenced exclusion must use its final instance value");
    assert!(error.to_string().contains("explicitly excluded"), "{error}");
}

#[test]
fn compiled_parameters_preserve_dependent_range_references() {
    let model = dependent_range_model();
    let value = &model.parameters[3];

    assert_eq!(value.min, None);
    assert_eq!(value.max, None);
    assert_eq!(value.min_parameter, Some(0));
    assert_eq!(value.max_parameter, Some(1));
    assert_eq!(value.exclude_parameters, [2]);
}

#[test]
fn dependent_ranges_validate_the_completed_parameter_vector() {
    let model = dependent_range_model();

    let mut valid_in_any_order = model.device("DYNAMIC_OK", &[1, 0]);
    assert_eq!(valid_in_any_order.try_set_parameter("value", 8.0), Ok(true));
    assert_eq!(
        valid_in_any_order.try_set_parameter("upper", 10.0),
        Ok(true)
    );
    valid_in_any_order
        .try_resolve_parameter_defaults()
        .expect("completed overrides satisfy the dependent range");

    let mut tightened_lower = model.device("DYNAMIC_LOW", &[1, 0]);
    tightened_lower
        .try_set_parameter("lower", 3.5)
        .expect("scalar assignment is valid");
    let error = tightened_lower
        .try_resolve_parameter_defaults()
        .expect_err("later lower-bound overrides must invalidate an earlier value");
    assert!(error.to_string().contains("lower=3.5"), "{error}");

    let mut excluded = model.device("DYNAMIC_EXCLUDE", &[1, 0]);
    excluded
        .try_set_parameter("forbidden", 3.0)
        .expect("scalar assignment is valid");
    let error = excluded
        .try_resolve_parameter_defaults()
        .expect_err("a referenced exclusion must use its final instance value");
    assert!(error.to_string().contains("explicitly excluded"), "{error}");

    let mut empty = model.device("DYNAMIC_EMPTY", &[1, 0]);
    empty
        .try_set_parameter("lower", 6.0)
        .expect("scalar assignment is valid");
    let error = empty
        .try_resolve_parameter_defaults()
        .expect_err("inverted dependent bounds must be diagnosed");
    assert!(error.to_string().contains("range is empty"), "{error}");
}

#[test]
fn computed_ranges_evaluate_against_final_parameter_values() {
    let model = computed_range_model();
    let value = &model.parameters[5];
    assert_eq!(value.min_parameter, Some(0));
    assert!(value.max_program.is_some());
    assert_eq!(value.exclude_programs.len(), 1);

    let mut valid_in_any_order = model.device("COMPUTED_OK", &[1, 0]);
    valid_in_any_order
        .try_set_parameter("value", 12.0)
        .expect("scalar assignment is valid");
    valid_in_any_order
        .try_set_parameter("upper_base", 6.0)
        .expect("scalar assignment is valid");
    valid_in_any_order
        .try_resolve_parameter_defaults()
        .expect("computed upper bound uses the completed parameter vector");

    let mut tightened = model.device("COMPUTED_HIGH", &[1, 0]);
    tightened
        .try_set_parameter("upper_base", 4.0)
        .expect("scalar assignment is valid");
    let error = tightened
        .try_resolve_parameter_defaults()
        .expect_err("computed upper-bound violations must fail setup");
    assert!(
        error
            .to_string()
            .contains("computed upper-bound expression=9"),
        "{error}"
    );

    let mut excluded = model.device("COMPUTED_EXCLUDE", &[1, 0]);
    excluded
        .try_set_parameter("value", 2.5)
        .expect("scalar assignment is valid");
    let error = excluded
        .try_resolve_parameter_defaults()
        .expect_err("computed exclusions must fail setup");
    assert!(error.to_string().contains("explicitly excluded"), "{error}");
}

#[test]
fn model_ranges_use_each_instances_completed_geometry() {
    let model = cross_scope_range_model();

    let mut valid = model.device("CROSS_SCOPE_OK", &[1, 0]);
    valid
        .try_set_parameter("length", 3.0)
        .expect("instance geometry override is valid");
    valid
        .try_set_parameter("overlap", 2.5)
        .expect("model value is provisionally accepted");
    valid
        .try_resolve_parameter_defaults()
        .expect("model range uses the completed instance geometry");

    let mut invalid = model.device("CROSS_SCOPE_BAD", &[1, 0]);
    invalid
        .try_set_parameter("length", 0.5)
        .expect("instance geometry override is provisionally valid");
    let error = invalid
        .try_resolve_parameter_defaults()
        .expect_err("model value must be revalidated against instance geometry");
    assert!(error.to_string().contains("length=0.5"), "{error}");
}

#[test]
fn invalid_dependent_range_defaults_fail_device_construction() {
    let model = DeviceFixture::compile(
        r#"
module invalid_dependent_default(p, n);
    inout p, n;
    electrical p, n;
    parameter real lower = 2.0;
    parameter real value = 1.0 from [lower:inf);
    analog I(p, n) <+ value * V(p, n);
endmodule
"#,
    );
    let error = model
        .try_device("INVALID_DEFAULT", &[1, 0])
        .expect_err("dependent range violations must not instantiate");
    assert!(error.to_string().contains("lower=2"), "{error}");
}

#[test]
fn disjoint_ranges_accept_both_intervals_and_subtract_exclusions() {
    let model = DeviceFixture::compile(
        "module multiple_ranges(p,n); inout p,n; electrical p,n;
         parameter real x=0.5 from [0:1] from [3:4] exclude (1.0/4);
         parameter real y=0 from (-inf:2) from [1:inf) exclude (1:3] exclude [5:6);
         parameter integer k=0 from [0:1] from [3:4];
         parameter real z=0 exclude (-inf:0) exclude [2:inf);
         analog I(p,n) <+ x*V(p,n)+y+k+z; endmodule",
    );
    let mut device = model.device("X", &[1, 0]);
    device.update_voltages(&[2.0]);
    for x in [0., 1., 3., 4.] {
        assert_eq!(device.try_set_parameter("x", x), Ok(true));
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(device.try_evaluate().unwrap()[0], 2. * x);
    }
    for x in [-1., 2., 5.] {
        let error = device.try_set_parameter("x", x).unwrap_err();
        assert!(
            error.to_string().contains("from [0:1] from [3:4]"),
            "{error}"
        );
    }
    for (name, value) in [
        ("x", 0.25),
        ("y", 1.5),
        ("y", 3.),
        ("y", 5.),
        ("z", -1.),
        ("z", 2.),
    ] {
        assert!(
            matches!(
                device.try_set_parameter(name, value),
                Err(ParameterValueError::Excluded { .. })
            ),
            "{name}={value}"
        );
    }
    for y in [-100., 1., 3.1, 6., 100.] {
        assert_eq!(device.try_set_parameter("y", y), Ok(true));
    }
    assert!(device.try_set_parameter("k", 1.5).is_err());
    assert_eq!(device.try_set_parameter("k", 2.5), Ok(true));
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(device.try_evaluate().unwrap()[0], 111.);
}

#[test]
fn dependent_interval_sets_use_final_values_and_validate_every_interval() {
    let model = DeviceFixture::compile(
        "module intervals(p,n); inout p,n; electrical p,n;
         parameter real x=0 from [0:1] from [lo:hi+1] exclude (lo+1:hi) exclude (lo > 2 ? lo+0.5 : lo);
         parameter real lo=3, hi=5;
         analog I(p,n)<+x; endmodule",
    );
    for (x, lo, hi, valid) in [
        (8., 5., 7., true),
        (8., 5., 6., false),
        (3.5, 3., 5., false),
        (5., 3., 5., true),
        (4.5, 3., 5., false),
        (0., 7., 5., false),
    ] {
        let mut device = model.device("X", &[1, 0]);
        for (name, value) in [("x", x), ("lo", lo), ("hi", hi)] {
            assert_eq!(device.try_set_parameter(name, value), Ok(true));
        }
        let result = device.try_resolve_parameter_defaults();
        assert_eq!(result.is_ok(), valid, "x={x} lo={lo} hi={hi} {result:?}");
        if valid {
            assert_eq!(device.try_evaluate().unwrap()[0], x);
        }
    }
}

#[test]
fn unsupported_range_forms_fail_at_compile_time() {
    let compiler = rspice_veriloga::VerilogACompiler::default();
    for clause in [
        "from [4:3]",
        "exclude (1:1]",
        "from [inf:3]",
        "exclude [0:V(p,n)]",
        "from [0:x]",
        "from [0:y+$temperature]",
    ] {
        let source = format!(
            "module bad(p,n); inout p,n; electrical p,n; parameter real y=2; parameter real x=0.5 from [0:1] {clause}; analog I(p,n)<+x; endmodule"
        );
        assert!(compiler.compile(&source).is_err(), "{clause}");
    }

    let non_parameter = compiler
        .compile(
            r#"
module dependent_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real x = 0.5 from [0:V(p, n)];
    analog I(p, n) <+ x * V(p, n);
endmodule
"#,
        )
        .expect_err("runtime-signal ranges must never be silently ignored");
    assert!(
        non_parameter
            .to_string()
            .contains("must be constants or expressions of other parameters"),
        "{non_parameter}"
    );

    let self_referential = compiler
        .compile(
            r#"
module self_referential_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real x = 0.5 from [x + 0.1:1];
    analog I(p, n) <+ x * V(p, n);
endmodule
"#,
        )
        .expect_err("self-referential ranges must be rejected");
    assert!(
        self_referential.to_string().contains("Circular dependency"),
        "{self_referential}"
    );

    let unresolved = compiler
        .compile(
            r#"
module unresolved_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real x = 0.5 from [missing_bound:1];
    analog I(p, n) <+ x * V(p, n);
endmodule
"#,
        )
        .expect_err("unknown range expressions must not become unbounded");
    assert!(
        unresolved
            .to_string()
            .contains("must be constants or expressions of other parameters"),
        "{unresolved}"
    );

    let mixed_runtime = compiler
        .compile(
            r#"
module runtime_dependent_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real upper = 1.0;
    parameter real x = 0.5 from [0:upper + $temperature];
    analog I(p, n) <+ x * V(p, n);
endmodule
"#,
        )
        .expect_err("parameter expressions must not hide simulator-state dependencies");
    assert!(
        mixed_runtime
            .to_string()
            .contains("upper range bound of parameter 'x' may read only parameters"),
        "{mixed_runtime}"
    );
}

#[test]
fn setup_phase_errors_keep_the_offending_source_span_on_both_routes() {
    use rspice_veriloga::CompileError;
    let compiler = VerilogACompiler::default();
    for (declaration, signal) in [
        ("parameter real x=analysis(\"tran\")?a:1;", "analysis"),
        (
            "parameter real x=2 from [0:a+$simparam(\"tnom\")];",
            "$simparam",
        ),
        (
            "parameter real x=2 from [0:a+$simparam(\"tnom\",1/a)];",
            "$simparam",
        ),
        (
            "parameter real x=2 from [0:a+$param_given(a)];",
            "$param_given",
        ),
        (
            "analog V(p):ddt(V(p),$simparam(\"abstol\",1e-9))==I(p);",
            "$simparam",
        ),
    ] {
        let source = format!(
            "module setup(p); inout p; electrical p; parameter real a=2; {declaration} endmodule"
        );
        for error in [
            compiler.compile(&source).unwrap_err(),
            compiler.compile_canonical_ir(&source).unwrap_err(),
        ] {
            let CompileError::Semantic(error) = error else {
                panic!("expected a setup diagnostic for {declaration}, got {error:?}");
            };
            assert!(error.span.end > error.span.start, "{error:?}");
            assert_eq!(
                error.span.start as usize,
                source.find(signal).unwrap(),
                "{error:?}"
            );
        }
    }
}

#[test]
fn indexed_array_bounds_follow_overrides_and_checked_indices() {
    let fixture = DeviceFixture::compile(
        "module limits(p); inout p; electrical p;
         parameter real gain=2;
         parameter real g[0:1]={gain,4};
         parameter integer k=1;
         parameter real x=2 from [0:g[0]];
         parameter real y=3 from [0:g[k]];
         analog I(p)<+(x+y)*V(p); endmodule",
    );
    for (name, value, valid) in [
        ("gain", 1., false),
        ("k", 0., false),
        ("k", 2., false),
        ("k", 1., true),
    ] {
        let mut device = fixture.device("X", &[1]);
        assert!(device.set_parameter(name, value));
        assert_eq!(
            device.try_resolve_parameter_defaults().is_ok(),
            valid,
            "{name}={value}"
        );
    }
}

#[test]
fn packed_operands_in_real_parameter_defaults_keep_widths_after_overrides() {
    for (operand, expected) in [
        ("(8'd255+8'd2)", 1.0),
        ("{4'h3,(8'd255+8'd2)}", 769.0),
        ("(1'b1 ? (8'd255+8'd2) : 8'd0)", 1.0),
        ("((8'd255+8'd1)==16'd256)", 1.0),
        ("-(8'sh80)", -128.0),
    ] {
        let source = format!(
            "module packed_default(p,n); inout p,n; electrical p,n; \
             parameter real BASE=2.5; parameter real RESULT=BASE+{operand}; \
             analog I(p,n)<+RESULT; endmodule"
        );
        let model = DeviceFixture::compile(&source);
        let mut device = model.device("X", &[1, 0]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            2.5 + expected,
            "{operand}"
        );
        for base in [10.5, -2.5] {
            device.try_set_parameter("BASE", base).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            assert_eq!(
                device.try_evaluate().unwrap()[0],
                base + expected,
                "{operand}, BASE={base}"
            );
        }
    }
}

#[test]
fn packed_parameter_operand_folding_respects_integer_assignment_context() {
    let model = DeviceFixture::compile(
        "module integer_context(p,n); inout p,n; electrical p,n; \
         parameter integer WORD=255; \
         parameter integer RESULT=WORD+(8'd255+8'd2); \
         analog I(p,n)<+RESULT; endmodule",
    );
    let mut device = model.device("X", &[1, 0]);
    assert_eq!(device.try_evaluate().unwrap()[0], 512.0);
    device.try_set_parameter("WORD", 1.0).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(device.try_evaluate().unwrap()[0], 258.0);
}

#[test]
fn packed_real_parameter_boundaries_keep_comparisons_and_branches_dynamic() {
    for (expression, expected) in [
        ("BASE>(8'd255+8'd1)", [1.0, 0.0]),
        ("BASE>0 ? (8'd255+8'd2) : BASE", [1.0, -2.5]),
        ("BASE<0 ? BASE : -(8'sh80)", [-128.0, -2.5]),
        ("(BASE*2)+(8'd255+8'd2)", [6.0, -4.0]),
    ] {
        let source = format!(
            "module real_boundaries(p,n); inout p,n; electrical p,n; \
             parameter real BASE=2.5; parameter real RESULT={expression}; \
             analog I(p,n)<+RESULT; endmodule"
        );
        let model = DeviceFixture::compile(&source);
        let mut device = model.device("X", &[1, 0]);
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            expected[0],
            "{expression}"
        );
        device.try_set_parameter("BASE", -2.5).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(
            device.try_evaluate().unwrap()[0],
            expected[1],
            "{expression}"
        );
    }
}

/// BSIM-CMG's `LSP = 0.2 * (L + XL)`: a model parameter defaulted from
/// instance geometry. Each instance that leaves it unset computes it from its
/// own `l`, and so does a model default that reads it; one that sets it keeps
/// that value. The compiler once refused the declaration outright.
#[test]
fn model_defaults_that_read_instance_geometry_resolve_per_instance() {
    let model = DeviceFixture::compile(
        r#"
module spacer(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance" *) parameter real l = 1.0;
    parameter real xl = 0.0;
    parameter real lsp = 0.2 * (l + xl) from (0.0:inf);
    parameter real twice = 2.0 * lsp;
    analog I(p, n) <+ lsp + 1000.0 * twice;
endmodule
"#,
    );
    for (name, assignments, lsp) in [
        ("SHORT", &[("l", 1.0)][..], 0.2),
        ("LONG", &[("l", 3.0)][..], 0.6),
        ("OFFSET", &[("l", 3.0), ("xl", 1.0)][..], 0.8),
        ("CARD", &[("l", 3.0), ("lsp", 0.05)][..], 0.05),
    ] {
        let mut builder =
            rspice_veriloga::device::DeviceBuilder::new(model.model.clone(), name).nodes(&[1, 0]);
        for &(parameter, value) in assignments {
            builder = builder.param(parameter, value);
        }
        #[cfg(feature = "native")]
        let builder = builder.canonical_ir(model.canonical_ir.clone());
        let mut device = builder
            .try_build()
            .expect("a model default may read instance geometry");
        let current = device.try_evaluate().unwrap()[0];
        let expected = lsp + 1000.0 * 2.0 * lsp;
        assert!(
            (current - expected).abs() <= 1e-12 * expected,
            "{name}: lsp + 1000*twice = {current}, expected {expected}"
        );
    }
}

/// An array element that reads a parameter is held to the array's range
/// with the value the instance gives.
#[test]
fn a_parameter_array_element_meets_its_range_for_each_instance() {
    let leaf = "module leaf(o); inout o; electrical o;\n\
                parameter real g = 1; parameter real taps[0:1] = '{g, 2.0} from [0:2];\n\
                analog I(o) <+ taps[0]; endmodule\n";
    let parent = "module parent(o); inout o; electrical o;\n\
                  parameter real g = 1; leaf #(.g(g)) u(o); endmodule\n";
    for (top, modules) in [
        ("leaf", leaf.to_owned()),
        ("parent", format!("{parent}{leaf}")),
    ] {
        let report = VerilogACompiler::default()
            .compile_runtime(
                &format!("`include \"disciplines.vams\"\n{modules}"),
                Some(top),
            )
            .expect("the module compiles");
        let fixture = DeviceFixture {
            model: report.model,
            canonical_ir: report.canonical_ir,
        };
        let evaluate = |g: f64| {
            let mut device = fixture.device("X", &[1]);
            device.try_set_parameter("g", g).expect("g is declared");
            device.try_resolve_parameter_defaults()?;
            device.update_voltages(&[0.0]);
            // A child's equation may be written from its other terminal.
            device.try_evaluate().map(|currents| currents[0].abs())
        };
        assert_eq!(evaluate(1.5).expect("1.5 is inside the range"), 1.5);
        let error = evaluate(5.0)
            .expect_err("5 is outside the range")
            .to_string();
        assert!(error.contains("taps[0]"), "{error}");
    }
}
