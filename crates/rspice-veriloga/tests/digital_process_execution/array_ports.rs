use super::*;

#[test]
fn automatic_array_copies_keep_direction_complete_rhs_and_independent_frames() {
    let src = r#"module m;
        logic [7:0] first, second;
        function automatic logic [7:0] copy(input logic [3:0] seed);
            logic [3:0] a[3:2];
            logic [3:0] b[-2:-1];
            a='{seed,4'bz1x0};
            b=a;
            b='{b[-1],b[-2]};
            return {b[-2],b[-1]};
        endfunction
        initial begin first=copy(4'h1); second=copy(4'h8); end
    endmodule"#;
    let mut h = sv_array_fixture(src);
    expect_finished(h.run());
    assert_eq!(h.get("first"), "z1x00001");
    assert_eq!(h.get("second"), "z1x01000");
}

#[test]
fn automatic_array_declaration_copies_capture_before_a_checkpoint() {
    let src = r#"module m;
        logic [3:0] src[2][3:2], dst[1:0][-1:0];
        task automatic copy();
            logic [3:0] snapshot[7:6][1:2]=src;
            logic [3:0] work[2][2]=snapshot;
            src[0][3]='0;
            #1;
            dst=work;
        endtask
        initial begin src[0][3]=4'b10xz; src[0][2]=2; src[1][3]=3; src[1][2]=4; copy(); end
    endmodule"#;
    use rspice_veriloga::canonical_ir::digital_eval::checkpoint::*;
    let mut h = sv_array_fixture(src);
    let suspended = expect_suspended(h.run());
    let image = DigitalResumeCheckpoint::capture(suspended.resume_state());
    let bytes = serde_json::to_vec(&image).unwrap();
    let mut reader =
        DigitalCheckpointReader::new(&h.plan, DigitalCheckpointLimits::default()).unwrap();
    let restored = reader
        .restore_thread_resume(&serde_json::from_slice(&bytes).unwrap(), false)
        .unwrap();
    drop(reader);
    expect_finished(h.resume(0, &restored));
    assert_eq!(h.get("src[0][3]"), "0000");
    for (name, bits) in [
        ("dst[1][-1]", "10xz"),
        ("dst[1][0]", "0010"),
        ("dst[0][-1]", "0011"),
        ("dst[0][0]", "0100"),
    ] {
        assert_eq!(h.get(name), bits);
    }
}

fn sv_array_fixture(src: &str) -> Harness {
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(
            &[("m.sv".into(), src.into())],
            rspice_veriloga::ast::SourceLanguage::SystemVerilog,
            None,
        )
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap()
        .digital;
    Harness::from_plan(plan)
}

#[test]
fn automatic_whole_array_assignment_is_specific_to_systemverilog() {
    use rspice_veriloga::ast::SourceLanguage;
    let src = "module m; reg [7:0] result; task automatic f;
             reg [3:0] a[0:1], b[1:0];
             begin a[0]=1; a[1]=2; b=a; result={b[1],b[0]}; end
             endtask initial f; endmodule";
    let mut h = sv_array_fixture(src);
    expect_finished(h.run());
    assert_eq!(h.get("result"), "00010010");
    for (file, dialect) in [
        ("m.v", SourceLanguage::Verilog2005),
        ("m.vams", SourceLanguage::VerilogAms),
    ] {
        let compile = |text: &str| {
            VerilogACompiler::new(CompilerOptions {
                enable_ams: true,
                ..Default::default()
            })
            .prepare_testbench_roots(&[(file.into(), text.into())], dialect, None)
            .and_then(|unit| unit.compile(Some("m")))
        };
        assert!(
            compile(src).is_err(),
            "{file} accepted an automatic whole array"
        );
        let manual = src.replace("b=a;", "b[1]=a[0]; b[0]=a[1];");
        let mut h = Harness::from_plan(compile(&manual).unwrap().digital);
        expect_finished(h.run());
        assert_eq!(h.get("result"), "00010010");
    }
}

#[test]
fn overlapping_automatic_array_copies_survive_independent_suspensions() {
    let src = r#"module m;
        logic [7:0] first, second;
        task automatic hold(input bit [3:0] seed, output logic [7:0] value);
            bit [3:0] a[2]='{seed,~seed};
            bit [3:0] b[1:0]=a;
            #1;
            value={b[1],b[0]};
        endtask
        initial hold(1,first);
        initial hold(8,second);
    endmodule"#;
    let mut h = sv_array_fixture(src);
    let first = expect_suspended(h.start(0));
    let second = expect_suspended(h.start(1));
    expect_finished(h.resume(1, second.resume_state()));
    expect_finished(h.resume(0, first.resume_state()));
    assert_eq!(h.get("first"), "00011110");
    assert_eq!(h.get("second"), "10000111");
}

#[test]
fn automatic_array_copy_requires_equivalent_elements_and_blocking_storage() {
    for body in [
        "logic [3:0] b [3];b=a;",
        "logic signed [3:0] b [2];b=a;",
        "bit [3:0] b [2];b=a;",
        "logic [2:0] b [2]=a;",
        "logic [3:0] b [2]; b<=a;",
        "logic [3:0] b [1][2]; b=a;",
    ] {
        let src = format!(
            "module m; task automatic f(); logic [3:0] a [1:0]; {body} endtask initial f(); endmodule"
        );
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("bad.sv".into(), src)],
                rspice_veriloga::ast::SourceLanguage::SystemVerilog,
                None,
            )
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{body}");
    }
}

#[test]
fn omitted_inputs_use_specialized_defaults_without_driving_connected_ports() {
    let src = r#"module leaf #(parameter int W=5, parameter int K=-2) (
        input wire signed [W-1:0] d = K, output wire [W-1:0] q,
        input var bit [3:0] b = 4'b1xz0
    );
        assign q = d;
    endmodule
    module m;
        localparam int K=7;
        wire [4:0] first, second, third, q;
        logic signed [4:0] live;
        leaf a(,first);
        leaf #(.K(-8)) b1(.q(second));
        leaf c(live,third);
        leaf d1(.*);
        leaf #(.W(67)) wide();
    endmodule"#;
    let mut h = sv_array_fixture(src);
    for bits in ["10101", "00011"] {
        h.set("live", bits);
        for _ in 0..3 {
            for i in 0..h.plan.processes.len() {
                h.start(i);
            }
            h.resolve_drivers();
        }
        assert_eq!(h.get("first"), "11110");
        assert_eq!(h.get("second"), "11000");
        assert_eq!(h.get("third"), bits);
        assert_eq!(h.get("q"), "11110");
        assert_eq!(h.get("a.b"), "1000");
        assert_eq!(h.get("wide.d"), format!("{}0", "1".repeat(66)));
    }
}

#[test]
fn named_empty_input_suppresses_its_default_even_with_a_wildcard() {
    let mut h = sv_array_fixture(
        "module leaf(input wire [3:0] d=4'd5); endmodule
         module m;
            wire [3:0] d;
            leaf explicit_open(.d(), .*);
            leaf omitted();
            leaf found(.*);
         endmodule",
    );
    h.set("explicit_open.d", "zzzz");
    h.set("d", "1001");
    for i in 0..h.plan.processes.len() {
        h.start(i);
    }
    h.resolve_drivers();
    assert_eq!(h.get("explicit_open.d"), "zzzz");
    assert_eq!(h.get("omitted.d"), "0101");
    assert_eq!(h.get("d"), "1001");
}

#[test]
fn array_input_defaults_follow_each_declared_axis_and_connected_arrays_win() {
    let mut h = sv_array_fixture(
        "module leaf(input [3:0] d[2:1][-1:0]='{'{4'bz01x,2},'{3,4}});
         endmodule
         module m;
             logic [3:0] a[2][1:0];
             leaf omitted();
             leaf connected(a);
         endmodule",
    );
    h.set("a[0][1]", "1010");
    for i in 0..h.plan.processes.len() {
        h.start(i);
    }
    h.resolve_drivers();
    for (name, bits) in [
        ("omitted.d[2][-1]", "z01x"),
        ("omitted.d[2][0]", "0010"),
        ("omitted.d[1][-1]", "0011"),
        ("omitted.d[1][0]", "0100"),
        ("a[0][1]", "1010"),
    ] {
        assert_eq!(h.get(name), bits, "{name}");
    }
}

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
    let mut h = sv_array_fixture(src);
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
        let mut h = sv_array_fixture(&src);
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
