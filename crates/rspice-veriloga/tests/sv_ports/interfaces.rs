//! IEEE 1800-2017 clause 25. Members belong to a concrete interface instance.
use super::*;

#[test]
fn interface_ports_follow_position_name_and_implicit_connections() {
    for connection in [
        "(select, pipe, q)",
        "(.p(pipe), .select, .q)",
        "(.p(pipe), .*)",
    ] {
        let src = format!(
            "module readback(input logic select, channel p, output logic q);
                always_comb q=select && p.data[4];
            endmodule
            interface channel #(parameter W=5)(); logic [W-1:0] data; endinterface
            module top;
                logic select, q;
                readback dut{connection};
                channel pipe();
            endmodule"
        );
        let plan = compile(&src).unwrap_or_else(|e| panic!("{src}: {e}"));
        assert_eq!(signal(&plan, "pipe.data").width, 5);
        assert!(
            !plan
                .signals
                .iter()
                .any(|s| s.name.contains("reference") || s.name == "dut.p")
        );
    }
}

#[test]
fn interface_ports_reject_invalid_bindings_even_without_member_access() {
    assert!(compile("interface a; endinterface module top(a p); wire p; endmodule").is_err());
    assert!(compile("interface a; endinterface module top(a p); endmodule").is_err());
    let prefix = "interface a; logic x; endinterface
        interface b; logic x; endinterface
        module sink(a p); endmodule
        module other; endmodule
        module top; logic data; b wrong(); other ordinary(); a ok();";
    for connection in [
        "()",
        "(data)",
        "(wrong)",
        "(ordinary)",
        "(.p())",
        "(.p(ok),.p(ok))",
    ] {
        let src = format!("{prefix} sink u{connection}; endmodule");
        assert!(compile(&src).is_err(), "{src}");
    }
}

#[test]
fn concrete_members_follow_instance_parameters_without_becoming_roots() {
    let source = "interface channel #(parameter int W=4)();
        logic [W-1:0] data='1;
        bit valid;
    endinterface : channel
    module top;
        channel a();
        channel #(.W(69)) b();
        initial begin a.valid=1; b.data[68]=a.valid; end
    endmodule";
    let compiler = VerilogACompiler::default();
    let unit = compiler
        .prepare_testbench_roots(
            &[("device.sv".into(), source.into())],
            SourceLanguage::SystemVerilog,
            None,
        )
        .unwrap();
    assert_eq!(unit.declared_modules().unwrap().0, ["top"]);
    assert!(unit.compile(Some("channel")).is_err());
    let plan = unit.compile(None).unwrap().digital;
    assert_eq!(initial(&plan, "a.data"), "1111");
    assert_eq!(initial(&plan, "b.data"), "1".repeat(69));
    assert!(signal(&plan, "a.valid").kind.is_two_state());
    assert_eq!(plan.signals.len(), 4);
}

#[test]
fn matching_end_labels_and_legacy_identifiers_are_dialect_specific() {
    assert!(compile("interface a; endinterface : b module top; endmodule").is_err());
    VerilogACompiler::default()
        .prepare_testbench_roots(
            &[(
                "legacy.v".into(),
                "module top;reg interface;initial interface=1;endmodule".into(),
            )],
            SourceLanguage::Verilog2005,
            None,
        )
        .and_then(|unit| unit.compile(Some("top")))
        .unwrap();
}
