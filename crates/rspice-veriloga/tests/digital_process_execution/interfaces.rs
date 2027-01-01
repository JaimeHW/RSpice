use super::*;

#[test]
fn ordinary_ports_reach_borrowed_signals_in_later_siblings() {
    let mut h = fixture(
        "interface channel;
            logic [3:0] data, reply;
            modport rx(input data, output reply);
        endinterface
        module copy(input wire [3:0] d, output wire [3:0] q);
            assign q=d;
        endmodule
        module consume(channel.rx p); copy leaf(p.data,p.reply); endmodule
        module top;
            consume a(left), b(right);
            channel left(), right();
        endmodule",
    );
    assert!(!h.plan.signals.iter().any(|s| s.name.contains("$rspice")));
    h.set("left.data", "1x0z");
    h.set("right.data", "0101");
    for _ in 0..4 {
        for i in 0..h.plan.processes.len() {
            h.start(i);
        }
        h.resolve_drivers();
    }
    assert_eq!(h.get("left.reply"), "1x0z");
    assert_eq!(h.get("right.reply"), "0101");
}

#[test]
fn complementary_modports_read_and_write_the_same_member_storage() {
    let mut h = fixture(
        "interface channel #(parameter W=4);
            logic [W-1:0] data, reply;
            modport tx(output data, input reply), rx(input data, output reply);
        endinterface
        module produce(channel.tx link);
            initial link.data=4'b10xz;
        endmodule
        module consume(interface link);
            initial link.reply={link.data[1:0],link.data[3:2]};
        endmodule
        module top;
            channel bus();
            produce sender(bus);
            consume receiver(.link(bus.rx));
        endmodule",
    );
    assert_eq!(h.plan.signals.len(), 2);
    assert_eq!(h.plan.processes.len(), 2);
    for i in 0..2 {
        expect_finished(h.start(i));
    }
    assert_eq!(h.get("bus.data"), "10xz");
    assert_eq!(h.get("bus.reply"), "xz10");
}

fn fixture(src: &str) -> Harness {
    let compiler = VerilogACompiler::default();
    let unit = compiler
        .prepare_testbench_roots(
            &[("links.sv".into(), src.into())],
            rspice_veriloga::ast::SourceLanguage::SystemVerilog,
            None,
        )
        .unwrap();
    Harness::from_plan(unit.compile(Some("top")).unwrap().digital)
}

#[test]
fn forwarded_interfaces_share_storage_and_keep_each_concrete_width() {
    let mut h = fixture(
        "interface channel #(parameter W=4)();
            logic [W-1:0] data;
        endinterface
        module writer(interface link);
            initial begin link.data='1; link.data[2]=1'bz; end
        endmodule
        module stage(channel inlet);
            writer send(.link(inlet));
        endmodule
        module top;
            channel small_bus();
            channel #(.W(69)) wide_bus();
            stage left(small_bus), right(wide_bus);
        endmodule",
    );
    assert_eq!(h.plan.signals.len(), 2);
    assert_eq!(h.plan.processes.len(), 2);
    for i in 0..2 {
        expect_finished(h.start(i));
    }
    assert_eq!(h.get("small_bus.data"), "1z11");
    assert_eq!(h.get("wide_bus.data"), format!("{}z11", "1".repeat(66)));
}

#[test]
fn generated_modports_and_indexed_references_reach_the_same_array_elements() {
    for range in ["1:-1", "-1:1"] {
        let mut h = fixture(&format!(
            "interface channel #(parameter W=1)();
                logic [W-1:0] data, reply;
                modport tx(output data), rx(input data, output reply);
            endinterface
            module send #(parameter N=0)(channel.tx bus);
                initial bus.data=6'h20+N;
            endmodule
            module readback(interface bus);
                always_comb bus.reply=~bus.data;
            endmodule
            module top;
                localparam int LOW=-1;
                logic [5:0] q;
                for(genvar i=0;i<3;i=i+1) begin : g
                    if (i<3) begin : nest
                        send #(.N(i)) s(ch[i+LOW]);
                        readback r(.bus(ch[LOW+i].rx));
                    end
                end
                always_comb q=ch[LOW].reply;
                channel #(.W(6)) ch[{range}]();
            endmodule"
        ));
        for _ in 0..3 {
            for i in 0..h.plan.processes.len() {
                h.start(i);
            }
        }
        for (index, value) in [(-1, 32), (0, 33), (1, 34)] {
            assert_eq!(h.get(&format!("ch[{index}].data")), format!("{value:06b}"));
            assert_eq!(
                h.get(&format!("ch[{index}].reply")),
                format!("{:06b}", 63 - value)
            );
        }
        assert_eq!(h.get("q"), "011111");
    }
}

#[test]
fn whole_array_formals_reindex_by_position_and_forward_concrete_storage() {
    for (decl, indices) in [("5:3", [5, 4, 3]), ("-2:0", [-2, -1, 0]), ("3", [0, 1, 2])] {
        let mut h = fixture(&format!(
            "interface bus #(parameter W=1)();
                logic [W-1:0] data, reply;
                modport peer(input data, output reply);
            endinterface
            module stage #(parameter int IDX=0)(bus.peer b);
                always_comb b.reply=b.data+IDX;
            endmodule
            module bridge #(parameter int N=1)(interface p [N]);
                for(genvar i=0;i<N;i=i+1) begin : g
                    stage #(.IDX(i)) dut(p[i]);
                end
            endmodule
            module forward #(parameter int N=1)(bus p [N-1:0]);
                bridge #(.N(N)) b(.p);
            endmodule
            module top;
                bus #(.W(6)) p[{decl}]();
                forward #(.N(3)) f(p.peer);
            endmodule"
        ));
        for (n, index) in indices.into_iter().enumerate() {
            h.set(&format!("p[{index}].data"), &format!("{:06b}", 40 + 3 * n));
        }
        for i in 0..h.plan.processes.len() {
            h.start(i);
        }
        for (n, index) in indices.into_iter().enumerate() {
            assert_eq!(
                h.get(&format!("p[{index}].reply")),
                format!("{:06b}", 40 + 4 * n)
            );
        }
    }
}
