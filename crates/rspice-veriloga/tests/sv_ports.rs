//! SystemVerilog 6.5, 6.7 and 23.2.2.3. Data type, port direction and
//! object kind are independent, including through hierarchical connections.
use rspice_veriloga::{
    CompileError, NoPipelineControl, VerilogACompiler,
    ast::SourceLanguage,
    canonical_ir::digital::{CanonicalDigitalPlan, DigitalSignal, DigitalSignalKind},
    canonical_ir::digital_link::{
        DigitalLinkDirection as Direction, DigitalLinkInstance, DigitalLinkNet, DigitalLinkPort,
        link_digital_plans,
    },
};

fn compile(source: &str) -> Result<CanonicalDigitalPlan, CompileError> {
    Ok(VerilogACompiler::default()
        .prepare_testbench_roots(
            &[("device.sv".into(), source.into())],
            SourceLanguage::Verilog2005,
            None,
        )?
        .compile(Some("top"))?
        .digital)
}

fn signal<'a>(plan: &'a CanonicalDigitalPlan, name: &str) -> &'a DigitalSignal {
    plan.signals
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("missing {name}"))
}

#[test]
fn typed_ports_inherit_sign_shape_and_direction_without_changing_object_kind() {
    let sources = [
        "module top(input logic a,b, input var logic signed [0:3] c,d, output logic q,r,
            output wire logic s, inout wire logic t, input var bit [7:0] u,v, output int unsigned x,y); endmodule",
        "module top(a,b,c,d,q,r,s,t,u,v,x,y);
            input logic a,b; input var logic signed [0:3] c,d; output logic q,r;
            output wire logic s; inout wire logic t; input var bit [7:0] u,v; output int unsigned x,y;
        endmodule",
    ];
    for source in sources {
        let plan = compile(source).unwrap();
        for name in ["a", "b", "s", "t"] {
            let pin = signal(&plan, name);
            assert!(
                !pin.procedurally_assignable && !pin.input_variable,
                "{name}"
            );
            assert!(pin.bounds.is_none());
            assert_eq!(pin.kind, DigitalSignalKind::FourState);
        }
        for name in ["c", "d"] {
            let pin = signal(&plan, name);
            assert!(pin.procedurally_assignable && pin.input_variable && pin.signed);
            assert_eq!(pin.bounds, Some((0, 3)));
        }
        for name in ["q", "r"] {
            let pin = signal(&plan, name);
            assert!(pin.procedurally_assignable && !pin.input_variable);
            assert!(!pin.kind.is_two_state());
        }
        for name in ["u", "v", "x", "y"] {
            let pin = signal(&plan, name);
            assert!(pin.kind.is_two_state() && pin.procedurally_assignable && !pin.signed);
            assert_eq!(pin.input_variable, matches!(name, "u" | "v"));
            assert_eq!(pin.width, if pin.input_variable { 8 } else { 32 });
        }
    }
}

#[test]
fn single_continuous_variable_drivers_are_checked_per_static_prefix() {
    for assignments in [
        "assign a=4'hF;",
        "assign a[3:2]=2; assign a[1:0]=1;",
        "assign a[3:2]=2; initial a[1:0]=0;",
        "assign {a[2:1],b}=3'b10x;",
    ] {
        let source = format!("module top; logic [3:0] a; wire b; {assignments} endmodule");
        compile(&source).unwrap_or_else(|e| panic!("{source} {e}"));
    }
    for item in [
        "logic [3:0] a=0; assign a=1;",
        "logic [3:0] a; assign a=0; assign a[3]=1;",
        "bit [3:0] a; assign a[1]=0; initial a[1:0]=1;",
        "logic [3:0] a; assign a=0; task change; a=1; endtask initial change;",
    ] {
        let source = format!("module top; {item} endmodule");
        let message = compile(&source).unwrap_err().to_string();
        assert!(
            message.contains("conflicting writers"),
            "{source} {message}"
        );
    }
}

#[test]
fn variable_connections_never_collapse_and_cannot_add_a_second_driver() {
    let source =
        "module child(input var bit [3:0] d, output logic [3:0] q); always_comb q=d; endmodule
        module top; logic [3:0] src, dst; child u(src, dst); endmodule";
    let plan = compile(source).unwrap();
    assert_ne!(signal(&plan, "u.d").id, signal(&plan, "src").id);
    assert_ne!(signal(&plan, "u.q").id, signal(&plan, "dst").id);
    assert!(signal(&plan, "u.d").input_variable);
    for other in [
        "initial dst=1;",
        "child v(src,dst);",
        "always_comb dst[2]=0;",
    ] {
        let error = compile(&source.replace("u(src, dst);", &format!("u(src, dst); {other}")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("conflicting writers"), "{other} {error}");
    }
}

#[test]
fn invalid_ports_and_unsupported_modifiers_do_not_silently_change_type() {
    for source in [
        "module top(input var logic d); initial d=0; endmodule",
        "module top(input var bit d); assign d=0; endmodule",
        "module top(inout var logic d); endmodule",
        "module top(inout bit d); endmodule",
        "module top(input wire bit d); endmodule",
        "module top(output wire shortint d); endmodule",
        "module top; int [7:0] n; endmodule",
        "module top; byte signed unsigned n; endmodule",
        "module top; shortint n; assign #2 n=0; endmodule",
        "module child(inout wire logic a); endmodule module top; bit a; child u(a); endmodule",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
}

#[test]
fn linker_creates_four_state_resolution_before_copying_into_a_bit_input() {
    let sink = compile("module top(input var bit [3:0] d); endmodule").unwrap();
    let source = compile("module top(output logic [3:0] y); initial y=4'b10xz; endmodule").unwrap();
    let ports = [
        DigitalLinkPort {
            name: "d".into(),
            signal: signal(&sink, "d").id,
            direction: Direction::Input,
        },
        DigitalLinkPort {
            name: "y".into(),
            signal: signal(&source, "y").id,
            direction: Direction::Output,
        },
    ];
    let net = DigitalLinkNet {
        name: "link".into(),
        ports: vec![("sink".into(), "d".into()), ("src".into(), "y".into())],
    };
    let linked = link_digital_plans(
        &[
            DigitalLinkInstance {
                name: "sink",
                plan: &sink,
                ports: &ports[..1],
            },
            DigitalLinkInstance {
                name: "src",
                plan: &source,
                ports: &ports[1..],
            },
        ],
        &[net],
        &NoPipelineControl,
    )
    .unwrap();
    linked.plan.validate().unwrap();
    let resolved = linked.signal_names["link"];
    assert_eq!(
        linked.plan.signal(resolved).unwrap().kind,
        DigitalSignalKind::FourState
    );
    assert_ne!(resolved, linked.signal_names["sink.d"]);
    assert_ne!(resolved, linked.signal_names["src.y"]);
    assert_eq!(linked.plan.drivers.len(), 1);
    assert_eq!(linked.instances[0].connection_processes.len(), 1);
    assert_eq!(linked.instances[1].connection_processes.len(), 1);
}
