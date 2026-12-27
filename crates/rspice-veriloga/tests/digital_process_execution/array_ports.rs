use super::*;

#[test]
fn packed_port_slices_map_by_position_across_opposite_unpacked_bounds() {
    let src = r#"module leaf #(parameter int W=2) (
        input var logic [0:1][W-1:0] a[2], b,
        output logic [1:0][0:3] y[3:2]
    );
        always_comb begin
            y[3][0]=a[0][0]; y[3][1]=a[1][1];
            y[2][1]=b[1]; y[2][0]=a[1][0];
        end
    endmodule
    module m;
        logic [7:0] a[1:0],b,y[0:1];
        leaf #(.W(4)) dut(.a,.b,.y);
    endmodule"#;
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(
            &[("m.sv".into(), src.into())],
            rspice_veriloga::ast::SourceLanguage::SystemVerilog,
            None,
        )
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap()
        .digital;
    let mut h = Harness::from_plan(plan);
    h.set("a[1]", "1x100110");
    h.set("a[0]", "10z00111");
    h.set("b", "1111x1z0");
    for _ in 0..3 {
        for i in 0..h.plan.processes.len() {
            h.start(i);
        }
        h.resolve_drivers();
    }
    assert_eq!(h.get("y[0]"), "01111x10");
    assert_eq!(h.get("y[1]"), "x1z010z0");
}

#[test]
fn port_copies_follow_declaration_order_for_each_unpacked_axis() {
    let src = r#"module leaf(input var logic [7:0] a[1:0][-2:-1], output logic [7:0] y[2][1:0]);
        always_comb begin
            y[0][1]=a[1][-2]; y[0][0]=a[1][-1];
            y[1][1]=a[0][-2]; y[1][0]=a[0][-1];
        end
    endmodule
    module m; logic [7:0] a[3:4][7:6],y[-2:-3][1:2]; leaf u(.*);endmodule"#;
    for src in [
        src.to_owned(),
        src.replace("input var logic", "input logic"),
    ] {
        let plan = VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("m.sv".into(), src.into())],
                rspice_veriloga::ast::SourceLanguage::SystemVerilog,
                None,
            )
            .and_then(|unit| unit.compile(Some("m")))
            .unwrap()
            .digital;
        let mut h = Harness::from_plan(plan);
        for (name, value) in [
            ("a[3][7]", "10100001"),
            ("a[3][6]", "10100010"),
            ("a[4][7]", "1000x001"),
            ("a[4][6]", "0001z011"),
        ] {
            h.set(name, value);
        }
        // Run one delta per layer of this combinational graph.
        for _ in 0..3 {
            for i in 0..h.plan.processes.len() {
                h.start(i);
            }
            h.resolve_drivers();
        }
        for (name, value) in [
            ("y[-2][1]", "10100001"),
            ("y[-2][2]", "10100010"),
            ("y[-3][1]", "1000x001"),
            ("y[-3][2]", "0001z011"),
        ] {
            assert_eq!(h.get(name), value, "{name}");
        }
    }
}
