use super::*;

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
