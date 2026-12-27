//! Multidimensional interpolation, partial derivatives and source binding.
mod support;

use rspice_veriloga::{VerilogACompiler, VirtualSourceBundle};
use support::DeviceFixture;

const XY: &str = "0 0 0; 2 0 0; 0 2 0; 2 2 4";

fn grid(source: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        "module grid(x,y); inout x,y; electrical x,y; analog I(x)<+$table_model(V(x),V(y),{source}); endmodule"
    ))
}

#[test]
fn both_discrete_axes_break_negative_ties_away_from_zero() {
    let fixture = grid(r#""-2 -4 1; -2 -2 2; 0 -4 3; 0 -2 4","D,D""#);
    let mut device = fixture.device("X", &[1, 2]);
    for (bias, value) in [([-1., -3.], 1.), ([-0.9, -3.], 3.), ([-1., -2.9], 2.)] {
        device.update_voltages(&bias);
        assert_eq!(device.try_evaluate().unwrap(), [value]);
    }
}

#[test]
fn linear_knot_values_and_inner_partials_ignore_the_zero_weight_neighbor() {
    let fixture = DeviceFixture::compile(
        r#"module knot(y); inout y; electrical y;
        analog I(y)<+$table_model(1,V(y),"0 0 0;0 2 0;1 0 0;1 2 4;2 10 0;2 11 0","1,1E");
        endmodule"#,
    );
    let mut device = fixture.device("X", &[1]);
    device.update_voltages(&[1.5]);
    assert_eq!(device.try_evaluate().unwrap(), [3.]);
    assert_eq!(support::collect_stamps(&mut device, &[1.5]).0[&(0, 0)], 2.);
}

#[test]
fn large_nested_splines_reuse_solve_buffers_without_reusing_values() {
    let mut rows = String::new();
    for x in 0..20 {
        for y in 0..19 {
            for z in [0, 2] {
                rows.push_str(&format!("{x} {y} {z} {};", x * y * z));
            }
        }
    }
    let fixture = DeviceFixture::compile(&format!(
        r#"module nested(x,y);inout x,y; electrical x,y;
        analog I(x)<+$table_model(V(x),V(y),1.5,"{rows}","3,2,1");endmodule"#
    ));
    let mut device = fixture.device("X", &[1, 2]);
    for bias in [[3.5, 1.5], [8.5, 7.], [1., 5.]] {
        device.update_voltages(&bias);
        assert_eq!(device.try_evaluate().unwrap(), [1.5 * bias[0] * bias[1]]);
        let (m, _) = support::collect_stamps(&mut device, &bias);
        assert_eq!([m[&(0, 0)], m[&(0, 1)]], [1.5 * bias[1], 1.5 * bias[0]]);
    }
}

#[test]
fn bilinear_value_partials_mixed_derivative_and_two_ac_excitations() {
    let fixture = DeviceFixture::compile(&format!(
        r#"module surface(x,y,p,q);
        inout x,y,p,q; electrical x,y,p,q; real t;
        analog begin
          t=$table_model(V(x),V(y),"{XY}","1L,1L");
          I(x)<+t;
          I(y)<+ddx(t,V(x));
          I(p)<+ddx(t,V(y));
          I(q)<+ddx(ddx(t,V(x)),V(y));
        end endmodule"#
    ));
    let mut device = fixture.device("X", &[1, 2, 3, 4]);
    let bias = [1.25, 1.5, 0.0, 0.0];
    device.update_voltages(&bias);
    assert_eq!(device.try_evaluate().unwrap(), [1.875, 1.5, 1.25, 1.0]);
    let (matrix, _) = support::collect_stamps(&mut device, &bias);
    assert_eq!(matrix[&(0, 0)], 1.5);
    assert_eq!(matrix[&(0, 1)], 1.25);
    assert_eq!(matrix[&(1, 1)], 1.0);
    assert_eq!(matrix[&(2, 0)], 1.0);
    device.set_analysis_type(1);
    let mut gains = [0.0; 2];
    device
        .try_stamp_small_signal_complex(&bias, 1000.0, |r, c, re, im| {
            if r == 0 && c < 2 {
                assert_eq!(im, 0.0);
                gains[c] += re;
            }
        })
        .unwrap();
    assert_eq!(gains, [1.5, 1.25]);
}

#[test]
fn distinct_inner_grids_sort_duplicates_and_apply_only_relevant_end_rules() {
    let fixture = grid(r#""2 0 2; 0 0 0; 2 4 10; 0 1 1; 0 3 3; 9 10 0; 9 11 0; 0 1 1","1CE,1E""#);
    let mut device = fixture.device("X", &[1, 2]);
    // The outer axis blends y and 2+2y on [0,2]. Its third
    // isoline is outside the y domain and must not be consulted here.
    for (bias, expected) in [([1.0, 2.0], 4.0), ([-1.0, 2.0], 2.0), ([0.0, 1.0], 1.0)] {
        device.update_voltages(&bias);
        assert_eq!(device.try_evaluate().unwrap(), [expected]);
    }
    for (bias, axis) in [([10.0, 1.0], 1), ([1.0, 5.0], 2)] {
        device.update_voltages(&bias);
        let err = device.try_evaluate().unwrap_err().to_string();
        assert!(
            err.contains("outside the table data") && err.contains(&format!("axis {axis}")),
            "{err}"
        );
    }
}

#[test]
fn asymmetric_three_dimensional_columns_and_secondary_output() {
    // 2*x + 3*y + 5*z + x*y*z. The first output and column two are unused.
    let mut rows = String::new();
    for x in [0, 2] {
        for y in [0, 4] {
            for z in [0, 8] {
                let value = 2 * x + 3 * y + 5 * z + x * y * z;
                rows.push_str(&format!("{x} 99 {y} {z} 33 {value};"));
            }
        }
    }
    let fixture = DeviceFixture::compile(&format!(
        r#"module volume(x,y,z);inout x,y,z; electrical x,y,z;
         analog I(x)<+$table_model(V(x),V(y),V(z),"{rows}","1,I,,1;2"); endmodule"#
    ));
    let mut device = fixture.device("X", &[1, 2, 3]);
    let bias = [1., 2., 3.];
    device.update_voltages(&bias);
    assert_eq!(device.try_evaluate().unwrap(), [29.]);
    let (m, _) = support::collect_stamps(&mut device, &bias);
    assert_eq!([m[&(0, 0)], m[&(0, 1)], m[&(0, 2)]], [8., 6., 7.]);
}

#[test]
fn nested_splines_propagate_nonuniform_coordinates_and_mixed_curvature() {
    // x² * (y+y³)/2 on 0 <= y <= 1. The x-axis is quadratic.
    let fixture = DeviceFixture::compile(
        r#"module curves(x,y); inout x,y; electrical x,y; real t;
       analog begin
         t=$table_model(V(x),V(y),"0 0 0;0 1 0;0 2 0;1 0 0;1 1 1;1 2 4;3 0 0;3 1 9;3 2 36","2,3");
         I(x)<+t;
         I(y)<+ddx(ddx(t,V(x)),V(y));
       end endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2]);
    let bias = [2.0, 0.5];
    device.update_voltages(&bias);
    assert_eq!(device.try_evaluate().unwrap(), [1.25, 3.5]);
    let (m, _) = support::collect_stamps(&mut device, &bias);
    assert_eq!(
        [m[&(0, 0)], m[&(0, 1)], m[&(1, 0)], m[&(1, 1)]],
        [1.25, 3.5, 1.75, 6.0]
    );
}

#[test]
fn declared_columns_and_literal_arrays_do_not_steal_constant_inputs() {
    for data in [
        "xs,ys,values",
        "'{0,0,2,2},'{0,2,0,2},'{0,0,0,4}",
        "{0,0,2,2},{0,2,0,2},{0,0,0,4}",
        "'{'{0,0,0},'{0,2,0},'{2,0,0},'{2,2,4}}",
    ] {
        let fixture = DeviceFixture::compile(&format!(
            r#"module arrays(p); inout p; electrical p;
             parameter real xs[3:0]='{{0,0,2,2}}, ys[0:3]='{{0,2,0,2}}, values[0:3]='{{0,0,0,4}};
             analog I(p)<+$table_model(1.25,1.5,{data}); endmodule"#
        ));
        let mut device = fixture.device("X", &[1]);
        device.update_voltages(&[0.0]);
        assert_eq!(device.try_evaluate().unwrap(), [1.875]);
    }
}

#[test]
fn initialized_arrays_capture_the_contents_preceding_the_first_call() {
    let fixture = DeviceFixture::compile(
        r#"module cells(x,y); inout x,y; electrical x,y;
        real a[0:3],b[0:3],c[0:3];
        analog begin
            @(initial_step) begin
                a[0]=0; a[1]=0; a[2]=2; a[3]=2;
                b[0]=0; b[1]=2; b[2]=0; b[3]=2;
                c[0]=0; c[1]=0; c[2]=0; c[3]=4;
            end
            I(x)<+$table_model(V(x),V(y),a,b,c);
            c[3]=900;
        end endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2]);
    for x in [1.25, 2.0, 1.0] {
        device.update_voltages(&[x, 1.5]);
        assert_eq!(device.try_evaluate().unwrap(), [x * 1.5]);
    }
    let fixture = DeviceFixture::compile(
        r#"module matrix(x,y); inout x,y; electrical x,y;
         real rows[3:0][0:2]='{'{0,0,0},'{0,2,0},'{2,0,0},'{2,2,4}};
         analog I(x)<+$table_model(V(x),V(y),rows); endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2]);
    device.update_voltages(&[1.25, 1.5]);
    assert_eq!(device.try_evaluate().unwrap(), [1.875]);
}

#[test]
fn initialized_table_uses_the_last_write_before_its_first_call() {
    let fixture = DeviceFixture::compile(
        r#"module matrix(x,y); inout x,y; electrical x,y;
        localparam real top = 2;
        real rows[3:0][0:2]='{'{0,0,0},'{0,2,0},'{2,0,0},'{2,2,99}};
        analog begin
            @(initial_step) rows[0][2] = top * 2;
            I(x)<+$table_model(V(x),V(y),rows);
            rows[0][2] = 900;
        end endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 2]);
    for x in [1.25, 2.0, 1.0] {
        device.update_voltages(&[x, 1.5]);
        assert_eq!(device.try_evaluate().unwrap(), [x * 1.5]);
    }
}

#[test]
fn overriding_an_array_rebuilds_the_selected_column() {
    use rspice_veriloga::{NoPipelineControl, ScalarParameterValue};
    let source = r#"module m(x,y); inout x,y; electrical x,y;
        parameter real z[3:0]='{0,0,0,4};
        analog I(x)<+$table_model(V(x),V(y),'{0,0,2,2},'{0,2,0,2},z); endmodule"#;
    let compiler = VerilogACompiler::default();
    let original = compiler.compile_runtime(source, None).unwrap();
    let doubled = compiler
        .specialize_mixed_runtime_typed(
            &original.canonical_ir,
            &[("z", ScalarParameterValue::RealArray(vec![0., 0., 0., 8.]))],
            &NoPipelineControl,
        )
        .unwrap();
    for (compiled, expected) in [(original, 1.875), (doubled, 3.75)] {
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "X",
            compiled.model,
            &compiled.canonical_ir,
            &[1, 2],
        )
        .unwrap();
        device.update_voltages(&[1.25, 1.5]);
        assert_eq!(device.try_evaluate().unwrap(), [expected]);
    }
}

#[test]
fn a_numeric_filename_is_not_interpreted_as_inline_data() {
    let source = r#"module m(x); inout x; electrical x; analog I(x)<+$table_model(V(x),"123","1"); endmodule"#;
    let bundle = VirtualSourceBundle::from_sources(
        "m.va",
        [("m.va", source), ("123", "# data\n0 0\n\n2 6 # end\n")],
    )
    .unwrap();
    let compiled = VerilogACompiler::default()
        .compile_virtual_runtime(&bundle, "m", Default::default())
        .unwrap();
    assert_eq!(
        compiled.runtime.model.lookup_tables[0]
            .evaluate(1.)
            .unwrap(),
        3.
    );
}

#[test]
fn provider_file_uses_call_site_relative_directory_and_tracks_byte_changes() {
    let source = r#"module file_grid(x,y);inout x,y;electrical x,y;parameter string path="surface.dat";
                analog I(x)<+$table_model(V(x),V(y),path);endmodule"#;
    for (last, value) in [(4, 1.875), (8, 3.75)] {
        let data = format!("0 0 0\n0 2 0\n2 0 0\n2 2 {last}\n");
        let bundle = VirtualSourceBundle::from_sources(
            "lib/grid.va",
            [("lib/grid.va", source), ("lib/surface.dat", data.as_str())],
        )
        .unwrap();
        let compiled = VerilogACompiler::default()
            .compile_virtual_runtime(&bundle, "file_grid", Default::default())
            .unwrap();
        compiled.validate_integrity().unwrap();
        assert_eq!(compiled.dependency_closure.len(), 2);
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "X",
            compiled.runtime.model,
            &compiled.runtime.canonical_ir,
            &[1, 2],
        )
        .unwrap();
        device.update_voltages(&[1.25, 1.5]);
        assert_eq!(device.try_evaluate().unwrap(), [value]);
    }
}

#[test]
fn malformed_layouts_name_the_bad_dimension_or_row() {
    for (data, expected) in [
        (r#""0 0 0;1 1 1""#, "axis 2"),
        (r#""0 0 0;1 1""#, "row 2"),
        (r#""0 0 0;1 1 xx""#, "column 3"),
        (r#""0,0,0;1,,1""#, "column 2 is empty"),
        (r#""0 0 0;0 0 1""#, "duplicate coordinates"),
        (r#""0 0 0;1 1 1","1,1;2""#, "output column 4"),
        (r#""0 0 0;1 1 1","1,1;0""#, "positive integer"),
        ("'{0,1},'{1},'{2,4}", "column 2"),
    ] {
        let source = format!(
            "module bad(x,y);inout x,y;electrical x,y;analog I(x)<+$table_model(V(x),V(y),{data}); endmodule"
        );
        let err = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains(expected), "{data}: {err}");
    }
    let source = r#"module m(x); inout x; electrical x; real ys[0:1]; analog begin
              ys[0]=0; ys[1]=V(x); I(x)<+$table_model(V(x),'{0,1},ys); end endmodule"#;
    let err = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("'ys'") && err.contains("first call"), "{err}");
}
