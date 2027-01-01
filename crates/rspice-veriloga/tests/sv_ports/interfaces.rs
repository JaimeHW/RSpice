//! IEEE 1800-2017 clause 25. Members belong to a concrete interface instance.
use super::*;

const CHANNEL: &str = "interface channel;
    logic [3:0] data, result;
    logic valid, hidden;
    wire irq;
    modport sink(input data, valid, output result, inout irq),
            source(output data, valid, input result);
endinterface";

#[test]
fn views_bind_at_either_end_but_cannot_be_widened_by_forwarding() {
    for (formal, actual) in [
        ("channel.sink", "bus"),
        ("interface.sink", "bus"),
        ("channel", "bus.sink"),
        ("interface", "bus.sink"),
        ("channel.sink", "bus.sink"),
    ] {
        let source = |body: &str| {
            format!(
                "{CHANNEL}
            module consume(interface p);
                initial begin {body} end
            endmodule
            module wrapper({formal} io); consume reader(io); endmodule
            module top; channel bus(); wrapper dut(.io({actual})); endmodule"
            )
        };
        let plan = compile(&source("if (p.valid) p.result=p.data;")).unwrap();
        assert_eq!(plan.signals.len(), 5);
        for body in [
            "p.data[1]=1;",
            "p.data<=0;",
            "p.valid++;",
            "p.result=++p.data;",
            "force p.data=0;",
            "release p.data;",
        ] {
            let err = compile(&source(body)).unwrap_err().to_string();
            assert!(
                err.contains("modport input"),
                "{formal} {actual} {body}: {err}"
            );
        }
        let err = compile(&source("p.result=p.hidden;"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not expose"), "{err}");
    }
}

#[test]
fn outputs_cannot_drive_modport_inputs_through_an_ordinary_port() {
    for connection in ["p.data", "p.data[3:0]", "{p.data[3:2],p.result[1:0]}"] {
        let src = format!(
            "{CHANNEL}
            module driver(output wire [3:0] d); assign d=1; endmodule
            module stage(channel.sink p); driver leaf({connection}); endmodule
            module top; channel bus(); stage dut(bus); endmodule"
        );
        let err = compile(&src).unwrap_err().to_string();
        assert!(err.contains("modport input `p.data`"), "{err}");
    }
    let src = format!(
        "{CHANNEL}
        module stage(channel.sink p); always_comb p.result = p.data; endmodule
        module top; channel bus(); stage a(bus), b(bus); endmodule"
    );
    let err = compile(&src).unwrap_err().to_string();
    assert!(err.contains("conflicting writers of `bus.result`"), "{err}");
}

#[test]
fn invalid_views_fail_even_when_the_module_never_uses_the_port() {
    for (formal, actual) in [
        ("channel.sink", "bus.source"),
        ("channel.bad", "bus"),
        ("channel", "bus.bad"),
    ] {
        let src = format!(
            "{CHANNEL}
            module stage({formal} p); endmodule
            module top; channel bus(); stage dut({actual}); endmodule"
        );
        assert!(compile(&src).is_err(), "{src}");
    }
    for decl in [
        "view(input bad)",
        "view(inout data)",
        "view(input data, output data)",
        "view(input data), view(output data)",
        "data(input data)",
    ] {
        let src = format!(
            "interface chan; logic data; modport {decl}; endinterface
            module top; chan bus(); endmodule"
        );
        assert!(compile(&src).is_err(), "{src}");
    }
}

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

#[test]
fn interface_element_connections_require_a_real_constant_index_and_respect_the_view() {
    for (actual, message) in [
        ("bus", "interface instance"),
        ("bus[2]", "interface instance"),
        ("bus[-3].sink", "interface instance"),
        ("bus[i]", "constant integer"),
        ("bus[1'bx]", "constant integer"),
        ("bus[1].source", "modport"),
        ("scalar[0]", "interface instance"),
        ("fake[0]", "interface instance"),
    ] {
        let src = format!(
            r#"{CHANNEL}
            module reader(channel.sink link); endmodule
            module top;
                integer i;
                channel bus[1:-1](), scalar(), \fake[0] ();
                reader rd({actual});
            endmodule"#
        );
        let error = compile(&src).unwrap_err().to_string();
        assert!(error.to_lowercase().contains(message), "{actual}: {error}");
    }
    let src = format!(
        "{CHANNEL}
        module reader(interface link); initial link.data=1; endmodule
        module top; channel bus[1:0](); reader rd(bus[1].sink); endmodule"
    );
    let error = compile(&src).unwrap_err().to_string();
    assert!(error.contains("modport input"), "{error}");
}

#[test]
fn clocking_modports_expose_only_the_named_event_and_signal_directions() {
    let channel = "interface channel(input wire clk);
        logic [7:0] request, response;
        clocking cb @(posedge clk);
            output cmd=request;
            input ack=response;
        endclocking
        modport bus(clocking cb), snoop(input request, response);
    endinterface";
    let source = |view: &str, body: &str| {
        format!(
            "{channel}
        module stage(channel.{view} link); {body} endmodule
        module top; logic clk; channel c(clk); stage dut(c); endmodule"
        )
    };
    for (view, body) in [
        ("bus", "always @(link.cb) link.cb.cmd <= link.cb.ack;"),
        ("bus", "always @(link.cb) link.cb.cmd <= ##2 link.cb.ack;"),
        ("snoop", "initial $display(\"%h\",link.request);"),
    ] {
        let src = source(view, body);
        compile(&src).unwrap_or_else(|e| panic!("{src}: {e}"));
    }
    for (view, body) in [
        ("snoop", "always @(link.cb) ;"),
        ("snoop", "initial link.cb.cmd <= 5;"),
        ("bus", "initial link.request <= 5;"),
        ("bus", "initial link.cb.x <= 5;"),
        ("bus", "initial link.cb.cmd = 5;"),
        ("bus", "initial link.cb.cmd <= #1 5;"),
        ("bus", "initial link.cb.cmd[0] <= 1;"),
        ("bus", "initial link.cb.cmd <= link.cb.cmd;"),
        ("bus", "initial {link.cb.cmd} <= 0;"),
        ("bus", "initial link.cb.ack <= 5;"),
        ("bus", "initial link.cb.ack <= ##2 5;"),
        ("snoop", "initial link.cb.cmd <= ##1 5;"),
        ("bus", "initial link.cb.ack = 5;"),
        ("bus", "initial -> link.cb;"),
    ] {
        let src = source(view, body);
        let err = compile(&src).unwrap_err().to_string();
        assert!(!err.contains("Internal error"), "{src}: {err}");
    }
    for item in [
        "clocking request",
        "input cb",
        "clocking missing",
        "clocking cb, request",
    ] {
        let src = format!(
            "{} module top; logic c; channel bus(c); endmodule",
            channel.replace("clocking cb),", &format!("{item}),"))
        );
        assert!(compile(&src).is_err(), "{src}");
    }
}

#[test]
fn array_modports_preserve_direction_across_formal_bounds_and_forwarding() {
    let src = |body: &str| {
        format!(
            "{CHANNEL}
        module stage(channel p [2:3]); {body} endmodule
        module adapter(channel.sink p [0:1]); stage child(.*); endmodule
        module top; channel p[5:4](); adapter dut(.p); endmodule"
        )
    };
    compile(&src("always_comb p[2].result=p[3].data;")).unwrap();
    for (body, message) in [
        ("initial p[3].data=1;", "modport input"),
        ("initial p[2].result=p[2].hidden;", "does not expose"),
        ("initial p[4].result=0;", "outside"),
        ("initial p.result=0;", "select one element"),
    ] {
        let error = compile(&src(body)).unwrap_err().to_string();
        assert!(error.to_lowercase().contains(message), "{body}: {error}");
    }
}

#[test]
fn interface_array_shape_errors_at_unused_formals_are_fatal() {
    for formal in ["interface", "interface.sink"] {
        let src = format!(
            "{CHANNEL}
            module stage({formal} p [2]); endmodule
            module top; channel p[2](); stage dut(.*); endmodule"
        );
        assert!(
            compile(&src)
                .unwrap_err()
                .to_string()
                .contains("explicit connection")
        );
        compile(&src.replace(".*", ".p")).unwrap();
    }
    for (formal, actual) in [
        ("[0:1]", "p"),
        ("[2]", "p[2:0]"),
        ("[1]", "p[0:1]"),
        ("[0]", "p[0:0]"),
        ("[2]", "p[0]"),
        ("[-1]", "p[0:0]"),
        ("[2]", "p[-1]"),
    ] {
        let src = format!(
            "{CHANNEL}
            module stage(channel.sink x {formal}); endmodule
            module top; channel {actual}(); stage dut(p); endmodule"
        );
        let error = compile(&src).unwrap_err().to_string();
        assert!(!error.contains("Internal error"), "{src}: {error}");
    }
}

#[test]
fn cycle_drives_select_only_the_borrowed_array_element() {
    let source = "interface channel(input wire clk);
        logic [7:0] value;
        clocking cb @(posedge clk); output value; endclocking
        modport produce(clocking cb);
    endinterface
    module writer(channel.produce lane[1:0]);
        for(genvar i=0;i<2;i++) begin: g
            initial begin @(lane[i].cb); lane[i].cb.value<=##1 i; end
        end
    endmodule
    module top; logic clk; channel lane[2:3](clk); writer dut(.*); endmodule";
    compile(source).unwrap();
    let bad = source.replace("lane[i].cb.value", "lane[2].cb.value");
    let err = compile(&bad).unwrap_err().to_string();
    assert!(err.contains("outside"), "{err}");
}
