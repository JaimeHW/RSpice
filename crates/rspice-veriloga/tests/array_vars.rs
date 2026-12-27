//! Array variable support: element storage, compile-time-index resolution,
//! runtime-indexed reads/writes, shadow-array Jacobians, initializers, and
//! the rejection diagnostics.
//!
//! Numerical pins use the companion-form identities from device_eval.rs:
//! the stamp matrix carries G = dI/dV and the RHS carries
//! -/+ Ieq = -/+(I - G*V).

use rspice_veriloga::device::VerilogADevice;
use rspice_veriloga::{CompilerOptions, VerilogACompiler};

mod support;

use support::{DeviceFixture, collect_stamps};

fn compile(source: &str) -> DeviceFixture {
    DeviceFixture::compile(source)
}

fn compile_err(source: &str) -> String {
    match VerilogACompiler::new(CompilerOptions::default()).compile(source) {
        Ok(_) => panic!("compilation must fail"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn an_undeclared_escaped_name_cannot_read_an_array_cell() {
    let message = compile_err(
        r"module dut(p); inout p; electrical p; real t[0:1];
          analog begin t[0]=V(p); I(p)<+\t[0] ; end endmodule",
    );
    assert!(message.contains("t[0]"), "{message}");
}

/// Reconstruct the device current at the positive terminal (row 0) from
/// the companion stamps: I = sum(G*x) - rhs[0] (rhs[0] holds -Ieq)
fn terminal_current(device: &mut VerilogADevice, voltages: &[f64]) -> f64 {
    let (matrix, rhs) = collect_stamps(device, voltages);
    let mut current = -rhs.get(&0).copied().unwrap_or(0.0);
    for ((row, col), g) in &matrix {
        if *row == 0 {
            current += g * voltages.get(*col).copied().unwrap_or(0.0);
        }
    }
    current
}

#[test]
fn array_initializers_size_packed_elements_before_assignment() {
    for kind in ["parameter", "localparam", ""] {
        let source = format!(
            "module packed_init(p); inout p; electrical p;
             parameter integer k=1;
             {kind} real a[1:0][0:0]='{{'{{8'd255+8'd2}},'{{(k?8'd255:8'd253)+8'd2}}}};
             {kind} integer b[0:0]='{{8'd255+8'd2}};
             analog I(p)<+a[1][0]*1000.0+a[0][0]+b[0]; endmodule"
        );
        for (k, expected) in [(1.0, 1258.0), (0.0, 1512.0)] {
            let mut device = compile(&source).device("X", &[1]);
            device.try_set_parameter("k", k).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            device.update_voltages(&[0.0]);
            assert_eq!(device.try_evaluate().unwrap(), [expected], "{kind} at {k}");
        }
    }
}

#[test]
fn array_element_defaults_follow_array_direction_and_scalar_overrides() {
    let source = r#"module defaults(p); inout p; electrical p;
        parameter real gain=3;
        parameter integer idx=1;
        parameter real g[2:1]='{gain, gain+1};
        parameter real z=g[1], dynamic_value=g[idx];
        analog I(p)<+V(p)*(z+dynamic_value);
    endmodule"#;
    let model = compile(source);
    let mut device = model.device("X", &[1]);
    for (gain, index, slope) in [(3., 1., 8.), (6., 2., 13.)] {
        device.try_set_parameter("gain", gain).unwrap();
        device.try_set_parameter("idx", index).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(terminal_current(&mut device, &[2.0]), 2.0 * slope);
        assert_eq!(collect_stamps(&mut device, &[2.0]).0[&(0, 0)], slope);
    }
    device.try_set_parameter("z", 11.).unwrap();
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(terminal_current(&mut device, &[2.0]), 34.);
    let error = compile_err(&source.replace("z=g[1]", "z=g[0]"));
    assert!(
        error.contains("'g'") && error.contains("out of bounds"),
        "{error}"
    );
}

#[test]
fn array_defaults_close_only_earlier_parameter_arrays() {
    let source = r#"module chain(p); inout p; electrical p;
        parameter real gain=3;
        parameter real g[0:1]='{gain,4};
        parameter real h[-1:0]='{g[0],g[1]/2};
        parameter real z=h[-1]+h[0];
        analog I(p)<+V(p)*z;
    endmodule"#;
    let model = compile(source);
    let mut device = model.device("X", &[1]);
    for gain in [3., 7.] {
        device.try_set_parameter("gain", gain).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(terminal_current(&mut device, &[2.]), 2. * (gain + 2.));
    }
    for bad in [
        source.replace("{gain,4}", "{h[0],4}"),
        source.replace("g[0],g[1]", "h[0],g[1]"),
    ] {
        let error = compile_err(&bad);
        assert!(
            error.contains("itself") || error.contains("declared later"),
            "{error}"
        );
    }
}

#[test]
fn child_parameter_overrides_read_the_parents_array_in_its_own_scope() {
    let source = r#"module child(p); inout p; electrical p;
        parameter real k=2;
        analog I(p)<+V(p)*k;
    endmodule
    module parent(p); inout p; electrical p;
        parameter real gain=3;
        parameter real g[0:1]='{gain,gain+1};
        child #(.k(g[1])) cell_a(p);
    endmodule"#;
    let report = VerilogACompiler::default()
        .compile_runtime(source, Some("parent"))
        .unwrap();
    let model = DeviceFixture {
        model: report.model,
        canonical_ir: report.canonical_ir,
    };
    let mut device = model.device("X", &[1]);
    for gain in [3., 7.] {
        device.try_set_parameter("gain", gain).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        assert_eq!(terminal_current(&mut device, &[2.]), 2. * (gain + 1.));
        assert_eq!(collect_stamps(&mut device, &[2.]).0[&(0, 0)], gain + 1.);
    }
    for (bad, expected) in [
        (source.replace("g[1]", "g[2]"), "'g' index is out of bounds"),
        (
            source.replace(
                "parameter real g[",
                "parameter real other[0:1]='{4,5}; real g[",
            ),
            "mutable array 'g'",
        ),
    ] {
        let error = VerilogACompiler::default()
            .compile_runtime(&bad, Some("parent"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(expected) && !error.contains("__rspice"),
            "{error}"
        );
    }
}

#[test]
fn function_arrays_are_private_per_call_and_carry_element_derivatives() {
    let fixture = compile(
        r#"
module functions(p,q,r,s,t); inout p,q,r,s,t; electrical p,q,r,s,t;
  real b[3:2]='{6,7};
  real out;
  integer idx;
  analog function real update;
    input x, i; real x; integer i; output y; real y;
    real b[3:2]='{x,x*x};
    begin
      if (i==3) b[i]=x*x+1; else b[i]=x*x-1;
      y=b[i];
      update=b[3]+b[2];
    end
  endfunction
  analog function real positive;
    input x; real x;
    begin
      real b[-2:-1];
      if (x>0) b[-1]=x;
      positive=b[-1];
    end
  endfunction
  analog function real magnitude;
    input x; real x;
    magnitude=positive(x)+positive(-x);
  endfunction
  analog function real poly;
    input x; real x;
    real b[4:2]; integer i;
    begin
      b[2]=1;
      for (i=3;i<=4;i=i+1) b[i]=b[i-1]*x;
      poly=b[2]+2*b[3]+3*b[4];
    end
  endfunction
  analog begin
    idx=V(p)>0 ? 3 : 2;
    I(p)<+update(V(p),idx,out);
    I(q)<+out;
    I(r)<+magnitude(V(p));
    I(s)<+poly(V(p));
    I(t)<+b[2];
  end
endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2, 3, 4, 5]);
    for x in [2.0_f64, -1.5, 0.5, -2.0] {
        let bias = [x, 0., 0., 0., 0.];
        let y = x * x + x.signum();
        let other = if x > 0. { x * x } else { x };
        let derivative = if x > 0. { 2. * x } else { 1. };
        device.update_voltages(&bias);
        assert_eq!(
            device.try_evaluate().unwrap(),
            [y + other, y, x.abs(), 1. + 2. * x + 3. * x * x, 7.]
        );
        let (matrix, _) = collect_stamps(&mut device, &bias);
        for (row, slope) in [2. * x + derivative, 2. * x, x.signum(), 2. + 6. * x, 0.]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                matrix.get(&(row, 0)).copied().unwrap_or(0.),
                slope,
                "row {row} at {x}"
            );
        }
    }
}

#[test]
fn function_arrays_check_indices_and_keep_operator_restrictions() {
    for (statement, detail) in [
        ("b[1]=x;", "outside the bounds of 'b[2:3]'"),
        ("f=b[4];", "outside the bounds of 'b[2:3]'"),
        ("b[2]=ddt(x);", "inside a user-defined analog function"),
        ("I(p)<+x;", "cannot contribute"),
    ] {
        let source = format!(
            "module bad(p); inout p; electrical p;
            analog function real f; input x; real x; real b[3:2];
              begin {statement} f=b[2]; end endfunction
            analog I(p)<+f(V(p)); endmodule"
        );
        let error = compile_err(&source);
        assert!(error.contains(detail), "{statement}: {error}");
    }
}

#[test]
fn parameter_array_values_initialize_copy_and_preserve_jacobians() {
    let model = compile(
        r#"
module parameter_arrays(p,n); inout p,n; electrical p,n;
 parameter real gain=2.0;
 parameter real coefficients[2:1][0:1]='{'{gain,gain+1.0},'{gain+2.0,gain+3.0}};
 parameter integer weights[3:2]='{1.5,-1.5};
 real copied[4:5][-1:0];
 integer index;
 analog begin
   copied=coefficients;
   index=1;
   I(p,n)<+coefficients[index][0]*V(p,n)*V(p,n)+copied[4][-1]*V(p,n)+weights[3];
 end
endmodule
"#,
    );
    let mut malformed = model.clone();
    malformed
        .parameters
        .iter_mut()
        .find(|parameter| parameter.name == "coefficients")
        .unwrap()
        .is_array = false;
    assert!(
        malformed
            .try_device("bad", &[1, 0])
            .unwrap_err()
            .to_string()
            .contains("array storage metadata")
    );
    let mut device = model.device("X", &[1, 0]);
    assert!(
        device
            .try_set_parameter("coefficients", 0.0)
            .unwrap_err()
            .to_string()
            .contains("is an array")
    );
    for gain in [2.0, 4.0] {
        device.try_set_parameter("gain", gain).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device.try_begin_analysis(0).unwrap();
        for voltage in [0.5, -0.25] {
            let (matrix, rhs) = collect_stamps(&mut device, &[voltage]);
            assert!((matrix[&(0, 0)] - (2.0 * (gain + 2.0) * voltage + gain)).abs() < 1e-12);
            assert!((rhs[&0] - ((gain + 2.0) * voltage * voltage - 2.0)).abs() < 1e-12);
            model.observe(&mut device);
            assert_eq!(device.variable("coefficients[2][0]"), Some(gain));
            assert_eq!(device.variable("copied[4][-1]"), Some(gain));
            assert_eq!(device.variable("weights[2]"), Some(-2.0));
        }
    }
}

#[test]
fn parameter_array_values_reject_writes_and_scalar_uses() {
    for body in [
        "analog values='{3.0,4.0};",
        "analog values[0]=3.0;",
        "initial values='{3.0,4.0};",
        "initial values[0]=3.0;",
        "real value; analog value=values;",
    ] {
        let source =
            format!("module readonly; parameter real values[0:1]='{{1.0,2.0}}; {body} endmodule");
        let error = compile_err(&source);
        assert!(
            error.contains("parameter") || error.contains("Parameter"),
            "{body}: {error}"
        );
    }
}

#[test]
fn whole_array_values_capture_self_permutations_and_exact_jacobians() {
    let model = compile(
        r#"
module array_values(p,n); inout p,n; electrical p,n;
 real source[3:2], copied[-2:-1];
 analog begin
   source='{V(p,n)*V(p,n),3*V(p,n)};
   source='{source[2],source[3]};
   copied=source;
   I(p,n)<+copied[-2]+2*copied[-1];
 end
endmodule
"#,
    );
    let mut device = model.device("X", &[1, 0]);
    for voltage in [0.5, -0.25] {
        let (matrix, rhs) = collect_stamps(&mut device, &[voltage]);
        assert!((matrix[&(0, 0)] - (3.0 + 4.0 * voltage)).abs() < 1e-12);
        assert!((rhs[&0] - 2.0 * voltage * voltage).abs() < 1e-12);
        model.observe(&mut device);
        assert_eq!(device.variable("copied[-2]"), Some(3.0 * voltage));
        assert_eq!(device.variable("copied[-1]"), Some(voltage * voltage));
    }
}

#[test]
fn array_shape_bounds_are_exact_and_extents_are_checked_before_allocation() {
    for (bounds, detail) in [
        (
            "0:1.5",
            "must be whole numbers that fit a signed 64-bit integer",
        ),
        (
            "0:(0.0/0.0)",
            "must be whole numbers that fit a signed 64-bit integer",
        ),
        (
            "0:(1.0/0.0)",
            "must be whole numbers that fit a signed 64-bit integer",
        ),
        (
            "0:9223372036854775808.0",
            "must be whole numbers that fit a signed 64-bit integer",
        ),
        ("-9223372036854775808.0:0", "9223372036854775809 elements"),
        (
            "-9223372036854775808.0:(9223372036854774784+1023)",
            "18446744073709551616 elements",
        ),
    ] {
        let source = format!("module shape; real samples[{bounds}]; endmodule");
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap_err();
        assert!(error.to_string().contains(detail), "{bounds}: {error}");
    }
}

#[test]
fn array_constant_indices_keep_exact_extreme_names_and_jacobians() {
    for (expression, expected) in [
        ("64'sh0020000000000000+64'sd1", 9_007_199_254_740_993_i64),
        ("64'sh7ffffffffffffc00+64'sd1023", i64::MAX),
        ("64'sh8000000000000000", i64::MIN),
    ] {
        let source = format!(
            "module exact(p,n); inout p,n; electrical p,n; \
             real samples[{expression}:{expression}]; \
             analog begin samples[{expression}]=V(p,n)*V(p,n); \
             I(p,n)<+samples[{expression}]; end endmodule"
        );
        let model = compile(&source);
        assert_eq!(model.canonical_ir.hir.arrays[0].lower, expected);
        assert_eq!(model.canonical_ir.hir.arrays[0].len, 1);
        let mut device = model.device("X", &[1, 0]);
        let (matrix, rhs) = collect_stamps(&mut device, &[0.5]);
        assert!((matrix[&(0, 0)] - 1.0).abs() < 1e-12, "{expression}");
        assert!((rhs[&0] - 0.25).abs() < 1e-12, "{expression}");
        model.observe(&mut device);
        assert_eq!(device.variable(&format!("samples[{expected}]")), Some(0.25));
    }
}

#[test]
fn array_constant_indices_reject_nonfinite_or_unrepresentable_values() {
    for expression in ["0.0/0.0", "1.0/0.0", "1e30", "-1e30"] {
        for statement in [
            format!("samples[{expression}]=1; I(p,n)<+samples[0];"),
            format!("I(p,n)<+samples[{expression}];"),
        ] {
            let source = format!(
                "module invalid(p,n); inout p,n; electrical p,n; \
                 real samples[0:0]; analog begin {statement} end endmodule"
            );
            let error = VerilogACompiler::default()
                .compile_canonical_ir(&source)
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("finite whole number that fits a signed 64-bit integer"),
                "{statement}: {error}"
            );
        }
    }
}

#[test]
fn const_index_elements_resolve_under_unrolled_loop() {
    // Literal loop bounds unroll, so coef[i] resolves to element variables
    // at compile time; G = (1+2+3+4) mS = 10 mS
    let model = compile(
        r#"
`include "disciplines.vams"
module polysum(p, n);
    inout p, n;
    electrical p, n;
    real coef[0:3];
    integer i;
    real g;
    analog begin
        coef[0] = 1.0e-3;
        coef[1] = 2.0e-3;
        coef[2] = 3.0e-3;
        coef[3] = 4.0e-3;
        g = 0.0;
        for (i = 0; i < 4; i = i + 1)
            g = g + coef[i];
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    let (matrix, rhs) = collect_stamps(&mut device, &[2.0]);

    assert!((matrix[&(0, 0)] - 10.0e-3).abs() < 1e-15);
    // Linear element: zero Ieq
    let total_rhs: f64 = rhs.values().map(|v| v.abs()).sum();
    assert!(total_rhs < 1e-15);
    // Element introspection by name
    model.observe(&mut device);
    assert_eq!(device.variable("coef[2]"), Some(3.0e-3));
}

#[test]
fn assignment_pattern_initializer_fills_elements() {
    // LRM 2.4 '{...} assignment pattern as a declaration initializer
    let model = compile(
        r#"
`include "disciplines.vams"
module cinit(p, n);
    inout p, n;
    electrical p, n;
    real c[0:2] = '{0.5e-3, 1.5e-3, 2.0e-3};
    analog I(p, n) <+ (c[0] + c[1] + c[2]) * V(p, n);
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 4.0e-3).abs() < 1e-15);
    model.observe(&mut device);
    assert_eq!(device.variable("c[1]"), Some(1.5e-3));
}

#[test]
fn runtime_loop_writes_and_reads_dynamic_indexes() {
    // Parameter-bounded loops stay runtime loops, so w[i] uses the
    // dynamic indexed write/read path. Default n=4: G = (1+2+3+4) mS.
    let source = r#"
`include "disciplines.vams"
module dynsum(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nseg = 4 from [1:8];
    real w[1:8];
    integer i;
    real total;
    analog begin
        for (i = 1; i <= nseg; i = i + 1)
            w[i] = 0.001 * i;
        total = 0.0;
        for (i = 1; i <= nseg; i = i + 1)
            total = total + w[i];
        I(p, n) <+ total * V(p, n);
    end
endmodule
"#;
    let model = compile(source);

    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 10.0e-3).abs() < 1e-12);
    model.observe(&mut device);
    assert_eq!(device.variable("w[3]"), Some(0.003));
    // Elements beyond the loop bound stay zero
    assert_eq!(device.variable("w[7]"), Some(0.0));

    // Per-instance override exercises the runtime bound: n=6 -> 21 mS
    let mut device = model.device("A2", &[1, 0]);
    assert!(device.set_parameter("nseg", 6.0));
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 21.0e-3).abs() < 1e-12);
}

#[test]
fn voltage_dependent_elements_carry_shadow_jacobian() {
    // q[i] = V^2 * i mS flows through the dynamic indexed path, so the
    // Jacobian needs shadow arrays: I = 6m*V^2, dI/dV = 12m*V
    let model = compile(
        r#"
`include "disciplines.vams"
module varr(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nseg = 3 from [1:6];
    real q[1:6];
    integer i;
    real itot;
    analog begin
        for (i = 1; i <= nseg; i = i + 1)
            q[i] = V(p, n) * V(p, n) * 0.001 * i;
        itot = 0.0;
        for (i = 1; i <= nseg; i = i + 1)
            itot = itot + q[i];
        I(p, n) <+ itot;
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);

    let v = 0.5;
    let (matrix, rhs) = collect_stamps(&mut device, &[v]);

    // G = 12m * 0.5 = 6 mS
    let g_analytic = matrix[&(0, 0)];
    assert!(
        (g_analytic - 6.0e-3).abs() < 1e-12,
        "shadow-array Jacobian: got {g_analytic:.6e}"
    );
    // Ieq = I - G*V = 1.5m - 3m = -1.5m; rhs[0] -= Ieq
    assert!((rhs[&0] - 1.5e-3).abs() < 1e-12);

    // Cross-check the analytic conductance against finite differences
    let delta = 1e-7;
    let i0 = terminal_current(&mut device, &[v]);
    let i1 = terminal_current(&mut device, &[v + delta]);
    let g_fd = (i1 - i0) / delta;
    assert!(
        ((g_analytic - g_fd) / g_fd).abs() < 1e-5,
        "analytic {g_analytic:.6e} vs FD {g_fd:.6e}"
    );
}

#[test]
fn guarded_const_index_assignment_keeps_previous_value() {
    let source = r#"
`include "disciplines.vams"
module gsel(p, n);
    inout p, n;
    electrical p, n;
    parameter integer sel = 0;
    real w[0:1];
    analog begin
        w[0] = 1.0e-3;
        w[1] = 2.0e-3;
        if (sel)
            w[1] = 5.0e-3;
        I(p, n) <+ w[1] * V(p, n);
    end
endmodule
"#;
    let model = compile(source);

    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 2.0e-3).abs() < 1e-15);

    let mut device = model.device("A2", &[1, 0]);
    assert!(device.set_parameter("sel", 1.0));
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 5.0e-3).abs() < 1e-15);
}

#[test]
fn guarded_dynamic_index_assignment_in_runtime_loop() {
    // The guard falls back to re-reading the same element, so the skipped
    // slot keeps its zero: n=4, skip=2 -> G = (1+3+4) mS = 8 mS
    let source = r#"
`include "disciplines.vams"
module gdyn(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nseg = 4 from [1:8];
    parameter integer skip = 2;
    real w[1:8];
    integer i;
    real total;
    analog begin
        for (i = 1; i <= nseg; i = i + 1) begin
            w[i] = 0.0;
            if (i != skip)
                w[i] = 0.001 * i;
        end
        total = 0.0;
        for (i = 1; i <= nseg; i = i + 1)
            total = total + w[i];
        I(p, n) <+ total * V(p, n);
    end
endmodule
"#;
    let model = compile(source);

    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 8.0e-3).abs() < 1e-12);
    model.observe(&mut device);
    assert_eq!(device.variable("w[2]"), Some(0.0));

    // skip=5 lies past the loop bound: every written element survives
    let mut device = model.device("A2", &[1, 0]);
    assert!(device.set_parameter("skip", 5.0));
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 10.0e-3).abs() < 1e-12);
}

#[test]
fn localparam_sized_array_bounds_fold() {
    let model = compile(
        r#"
`include "disciplines.vams"
module lpsize(p, n);
    inout p, n;
    electrical p, n;
    localparam integer SIZE = 4;
    real w[0:SIZE-1];
    analog begin
        w[SIZE-1] = 2.0e-3;
        I(p, n) <+ w[3] * V(p, n);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 2.0e-3).abs() < 1e-15);
}

#[test]
fn const_index_out_of_bounds_is_a_compile_error() {
    let err = compile_err(
        r#"
`include "disciplines.vams"
module oob(p, n);
    inout p, n;
    electrical p, n;
    real w[0:3];
    analog begin
        w[4] = 1.0;
        I(p, n) <+ w[0] * V(p, n);
    end
endmodule
"#,
    );
    assert!(err.contains("outside"), "got: {err}");
}

#[test]
fn const_index_out_of_bounds_read_is_a_compile_error() {
    let err = compile_err(
        r#"
`include "disciplines.vams"
module oobr(p, n);
    inout p, n;
    electrical p, n;
    real w[1:3];
    analog I(p, n) <+ w[0] * V(p, n);
endmodule
"#,
    );
    assert!(err.contains("outside"), "got: {err}");
}

#[test]
fn multidimensional_partial_reads_are_rejected() {
    let err = compile_err(
        r#"
`include "disciplines.vams"
module mdim(p, n);
    inout p, n;
    electrical p, n;
    real m[0:1][0:2];
    analog I(p, n) <+ m[0] * V(p, n);
endmodule
"#,
    );
    assert!(
        err.contains("must be indexed in every unpacked dimension"),
        "got: {err}"
    );
}

#[test]
fn parameter_dependent_bounds_bind_their_parameter_to_elaboration() {
    // Parameter-shaped storage must not vary per instance at run time. This
    // used to be refused outright ("compile-time constants"). Since c6adb4c1d
    // the bound is evaluated at elaboration and every parameter it reads
    // becomes elaboration-bound: storage is sized from that value, and a
    // runtime override is refused in favour of source specialization.
    let model = compile(
        r#"
`include "disciplines.vams"
module pdim(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nseg = 4;
    real w[0:nseg-1];
    analog I(p, n) <+ 1.0e-3 * V(p, n);
endmodule
"#,
    );
    let element_count = model
        .variable_names
        .iter()
        .filter(|name| name.starts_with("w["))
        .count();
    assert_eq!(element_count, 4);
    let nseg = model
        .parameters
        .iter()
        .find(|parameter| parameter.name == "nseg")
        .expect("nseg parameter");
    assert_eq!(nseg.elaboration_value, Some(4.0));
    let mut device = model.device("X", &[1, 0]);
    let err = device
        .try_set_parameter("nseg", 8.0)
        .expect_err("a storage-shaping parameter must not change at run time")
        .to_string();
    assert!(err.contains("specialize the source"), "got: {err}");
}

#[test]
fn descending_ranges_normalize() {
    // [3:0] declares the same four elements as [0:3]
    let model = compile(
        r#"
`include "disciplines.vams"
module desc(p, n);
    inout p, n;
    electrical p, n;
    real w[3:0];
    analog begin
        w[0] = 1.0e-3;
        w[3] = 3.0e-3;
        I(p, n) <+ (w[0] + w[3]) * V(p, n);
    end
endmodule
"#,
    );
    let mut device = model.device("A1", &[1, 0]);
    let (matrix, _) = collect_stamps(&mut device, &[1.0]);
    assert!((matrix[&(0, 0)] - 4.0e-3).abs() < 1e-15);
}

#[test]
fn multidimensional_analog_arrays_preserve_initializers_and_nonlinear_jacobians() {
    let model = compile(
        r#"
module matrix(p,n,sel); inout p,n,sel; electrical p,n,sel;
 real m[1:0][-1:0]='{'{2e-3,3e-3},'{4e-3,5e-3}};
 integer row,col;
 analog begin
   real local[1:0][4:3][7:7]='{'{'{1.0},'{2.0}},'{'{3.0},'{4.0}}};
   row=V(sel)>0.5; col=-1;
   m[row][col]=0.001*V(p,n)*V(p,n);
   local[0][3][7]=2*m[row][col];
   I(p,n)<+local[0][3][7]+m[1][0]*V(p,n);
 end
endmodule
"#,
    );
    let mut device = model.device("X", &[1, 0, 2]);
    let (matrix, rhs) = collect_stamps(&mut device, &[0.5, 1.0]);
    assert!((matrix[&(0, 0)] - 0.005).abs() < 1e-12, "{matrix:?}");
    assert!(
        (0.5 * matrix[&(0, 0)] - rhs[&0] - 0.002).abs() < 1e-12,
        "{rhs:?}"
    );
    model.observe(&mut device);
    assert_eq!(device.variable("m[1][-1]"), Some(0.00025));
    assert_eq!(device.variable("m[1][0]"), Some(0.003));
    assert_eq!(device.variable("m[0][-1]"), Some(0.004));
}

#[test]
fn multidimensional_analog_coordinates_preserve_exact_constants_and_reject_row_aliases() {
    // Adjacent integer coordinates above binary64 precision must remain distinct.
    let source = r#"
module exact(p,n,sel); inout p,n,sel; electrical p,n,sel;
 real m[64'sh0020000000000001:64'sh0020000000000002][0:1]='{'{0.001,0.002},'{0.003,0.004}};
 integer col;
 analog begin
   col=V(sel);
   m[64'sh0020000000000001][col]=0.001*V(p,n)*V(p,n);
   I(p,n)<+m[64'sh0020000000000001][col]+m[64'sh0020000000000002][0]*V(p,n);
 end
endmodule
"#;
    let model = compile(source);
    let mut device = model.device("X", &[1, 0, 2]);
    let (matrix, rhs) = collect_stamps(&mut device, &[0.5, 1.0]);
    assert!((matrix[&(0, 0)] - 0.004).abs() < 1e-12, "{matrix:?}");
    assert!(
        (0.5 * matrix[&(0, 0)] - rhs[&0] - 0.00175).abs() < 1e-12,
        "{rhs:?}"
    );
    model.observe(&mut device);
    assert_eq!(device.variable("m[9007199254740993][1]"), Some(0.00025));
    assert_eq!(device.variable("m[9007199254740994][0]"), Some(0.003));
    for source in [
        source.to_owned(),
        source.replace("m[64'sh0020000000000001][col]=0.001*V(p,n)*V(p,n);", ""),
    ] {
        let model = compile(&source);
        let mut device = model.device("bad", &[1, 0, 2]);
        let error = device
            .try_stamp(&[0.5, 2.0], |_, _, _| {}, |_, _| {})
            .expect_err("column 2 must not address the next row");
        assert!(error.to_string().contains("index"), "{error}");
    }
}

#[test]
fn replicated_array_patterns_preserve_jacobians_and_shape_dependencies() {
    let model = compile(
        r#"
module patterns(p,n); inout p,n; electrical p,n;
 parameter integer COPIES=2;
 real data[0:1][1:0]='{2{'{2{0.125}}}};
 analog begin
   real localdata[3:2]='{COPIES{0.25}};
   data='{2{'{2{V(p,n)*V(p,n)}}}};
   I(p,n)<+localdata[3]*V(p,n)+data[0][0]+data[0][1]+data[1][0]+data[1][1];
 end
endmodule
"#,
    );
    let mut device = model.device("X", &[1, 0]);
    assert!(
        device.try_set_parameter("COPIES", 3.0).is_err(),
        "pattern shape is part of elaborated identity"
    );
    for voltage in [0.5, -0.25] {
        let (matrix, rhs) = collect_stamps(&mut device, &[voltage]);
        assert!(
            (matrix[&(0, 0)] - (0.25 + 8.0 * voltage)).abs() < 1e-12,
            "{matrix:?}"
        );
        assert!((rhs[&0] - 4.0 * voltage * voltage).abs() < 1e-12, "{rhs:?}");
        model.observe(&mut device);
        assert_eq!(device.variable("data[0][1]"), Some(voltage * voltage));
    }
}
