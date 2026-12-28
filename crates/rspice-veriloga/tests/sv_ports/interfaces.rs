//! IEEE 1800-2017 clause 25. Members belong to a concrete interface instance.
use super::*;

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
