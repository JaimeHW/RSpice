//! IEEE 1800-2017 6.22.2, 7.6 and 23.3. Connection by declared
//! position is independent of both absolute subscripts and direction.
use super::*;

#[test]
fn packed_port_axes_inherit_and_specialize_without_leaking_unpacked_dimensions() {
    for decl in [
        "module leaf #(parameter int W=2) (input [2:0][1:0][W-1:0] a,b, output logic [0:2][1:0][W-1:0] y);",
        "module leaf #(parameter int W=2) (a,b,y); input [2:0][1:0][W-1:0] a,b; output logic [0:2][1:0][W-1:0] y;",
    ] {
        let src = format!(
            "{decl}
            localparam int AXES=$dimensions(a);
            logic [7:0] facts={{AXES==3,$left(a)==2,$right(b)==0,$left(y)==0,
               $left(b,3)==4,$size(y,3)==W,$bits(a[0])==10,$bits(y)==30}};
            always_comb y=a^b;
            endmodule
            module top; logic [29:0] a,b,y; leaf #(.W(5)) dut(.*); endmodule"
        );
        let plan = compile(&src).unwrap();
        assert_eq!(initial(&plan, "dut.facts"), "11111111");
        for name in ["a", "b", "y", "dut.y"] {
            assert_eq!(signal(&plan, name).width, 30);
        }
    }
}

#[test]
fn implicit_packed_ports_check_total_width_and_legacy_mode() {
    let child = "module leaf(input logic [0:1][7:4] a); endmodule";
    compile(&format!(
        "{child} module top;logic [7:0] a;leaf u(.a);endmodule"
    ))
    .unwrap();
    for decl in ["logic [3:0] a;", "logic [1:0][7:0] a;", "logic [3:0] a[2];"] {
        let src = format!("{child} module top;{decl} leaf u(.a);endmodule");
        assert!(compile(&src).is_err(), "{decl}");
    }
    let legacy = "module top(input wire [0:1][7:4] a); endmodule";
    assert!(
        VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("legacy.v".into(), legacy.into())],
                SourceLanguage::Verilog2005,
                None
            )
            .and_then(|unit| unit.compile(Some("top")))
            .is_err()
    );
}

#[test]
fn specialized_array_net_ports_collapse_or_alias_corresponding_words() {
    for binding in ["p", ".p(p)", ".p", ".*"] {
        let source = |bounds: &str| {
            format!(
                "module child #(parameter int N=2)(inout wire [3:0] p[N-1:0]);endmodule
            module top;wire [3:0] p{bounds};child #(.N(3)) u({binding});endmodule"
            )
        };
        let plan = compile(&source("[2:0]")).unwrap();
        assert_eq!(plan.signals.len(), 3);
        assert!(plan.processes.is_empty());
        for i in 0..3 {
            let id = signal(&plan, &format!("p[{i}]")).id;
            assert!(
                plan.signal_aliases
                    .iter()
                    .any(|a| a.signal == id && a.name == format!("u.p[{i}]"))
            );
        }
        let plan = compile(&source("[4:6]")).unwrap();
        assert!(plan.processes.is_empty());
        assert_eq!(plan.bit_aliases.len(), 12);
        for i in 0..3 {
            let child = signal(&plan, &format!("u.p[{}]", 2 - i)).id;
            let parent = signal(&plan, &format!("p[{}]", 4 + i)).id;
            for bit in 0..4 {
                assert!(plan.bit_aliases.iter().any(|a| a.left.signal == child
                    && a.left.bit == bit
                    && a.right.signal == parent
                    && a.right.bit == bit));
            }
        }
    }
}

#[test]
fn each_ansi_or_body_declarator_has_its_own_dimensions() {
    for ports in [
        "(input var logic [7:0] d[2], e[3], f);",
        "(d,e,f);input var logic [7:0] d[2], e[3], f;",
    ] {
        let source = format!(
            "module child {ports} endmodule
            module top;logic [7:0] d[7:6],e[-1:1],f; child u(.*); endmodule"
        );
        let plan = compile(&source).unwrap();
        for name in ["u.d[0]", "u.d[1]", "u.e[0]", "u.e[1]", "u.e[2]", "u.f"] {
            assert_eq!(signal(&plan, name).width, 8, "{name}");
        }
        assert_eq!(plan.processes.len(), 6);
    }
}

#[test]
fn generated_package_record_arrays_use_specialized_packed_width() {
    let source = r#"package p; typedef struct packed { logic valid; logic [6:0] data; } word_t; endpackage
        module child(input p::word_t words[2],output p::word_t result[1:0]);
            always_comb begin result[1]=words[0]; result[0]=words[1]; end
        endmodule
        module top;
            genvar k;
            for(k=0;k<2;k=k+1)begin:g
                p::word_t words[3:2],result[2];
                child u(.*);
            end
        endmodule"#;
    let plan = compile(source).unwrap();
    for i in 0..2 {
        assert_eq!(signal(&plan, &format!("g[{i}].u.words[0]")).width, 8);
        assert_eq!(signal(&plan, &format!("g[{i}].u.result[1]")).width, 8);
        assert_eq!(signal(&plan, &format!("g[{i}].result[1]")).width, 8);
    }
}

#[test]
fn reject_incompatible_arrays_before_scalar_assignment_conversion() {
    for binding in ["d", ".d", ".*"] {
        for declaration in [
            "logic [7:0] d;",
            "logic [7:0] d[3];",
            "logic [7:0] d[1][2];",
            "logic [6:0] d[2];",
            "bit [7:0] d[2];",
            "logic signed [7:0] d[2];",
            "wire [7:0] d[4];",
        ] {
            let source = format!(
                "module child(input logic [7:0] d[2]);endmodule
                 module top;{declaration} child u({binding});endmodule"
            );
            let error = compile(&source).unwrap_err().to_string();
            assert!(error.contains("u.d"), "{source}\n{error}");
        }
    }
    for source in [
        "module child(input logic d[2]);endmodule module top;logic d[2]; child u(d[0]); endmodule",
        "module child(input logic d);endmodule module top; logic d[2];child u(d); endmodule",
        "module child(inout wire d[2]);endmodule module top;logic d[2]; child u(d);endmodule",
        "module child(input var logic d[2]);initial d[0]=1;endmodule module top;logic d[2];child u(d); endmodule",
        "module child(input logic d[]);endmodule module top;logic d[2];child u(d);endmodule",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
}

#[test]
fn output_arrays_cannot_bypass_conflicting_driver_checks() {
    for driver in ["initial q[1]=0;", "child v(q);"] {
        let source = format!(
            "module child(output logic [7:0] q[2]);initial q[0]=1;endmodule
            module top;logic [7:0] q[1:0];child u(q);{driver} endmodule"
        );
        let error = compile(&source).unwrap_err().to_string();
        assert!(error.contains("conflicting writers"), "{error}");
    }
}

#[test]
fn array_port_refuses_an_analog_scalar_boundary() {
    let compiler = VerilogACompiler::new(rspice_veriloga::CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let source = "`include \"disciplines.vams\"\n`begin_keywords \"1800-2017\"\nmodule child(input logic d[2]);endmodule\n`end_keywords\nmodule top(p); inout p; electrical p; child u(p); analog V(p)<+0.0; endmodule";
    let error = compiler
        .prepare_testbench_roots(
            &[("mixed.vams".into(), source.into())],
            SourceLanguage::VerilogAms,
            None,
        )
        .and_then(|unit| unit.compile(Some("top")))
        .expect_err("analog node became an array")
        .to_string();
    assert!(
        error.contains("continuous-domain") && error.contains("u.d"),
        "{error}"
    );
}

#[test]
fn unpacked_port_grammar_stays_out_of_verilog() {
    let source = "module top(input wire [3:0] d [1:0]);endmodule";
    let error = VerilogACompiler::default()
        .prepare_testbench_roots(
            &[("device.v".into(), source.into())],
            SourceLanguage::Verilog2005,
            None,
        )
        .and_then(|unit| unit.compile(Some("top")))
        .expect_err("Verilog array port accepted")
        .to_string();
    assert!(error.contains("unpacked dimensions"), "{error}");
}

#[test]
fn four_state_atom_ports_keep_width_sign_kind_and_unpacked_shape() {
    for source in [
        "module top(input integer a, b[1:0], c[2:0][3:0], time t,
            integer unsigned u, wire integer n, var integer v, var time stamp,
            inout time io, output integer count, time deadline);",
        "module top(a,b,c,t,u,n,v,stamp,io,count,deadline);
            input integer a,b[1:0],c[2:0][3:0]; input time t;
            input integer unsigned u; input wire integer n; input var integer v; input var time stamp;
            inout time io; output integer count; output time deadline;",
    ] {
        let plan = compile(&format!("{source}
            logic [5:0] facts={{$bits(a)==32, $bits(b)==64, $bits(c)==384,
                 $dimensions(a)==1, $dimensions(b)==2, $dimensions(c)==3}};
            endmodule")).unwrap();
        assert_eq!(initial(&plan, "facts"), "111111");
        for (name, width, signed, variable, input) in [
            ("a", 32, true, false, false),
            ("t", 64, false, false, false),
            ("u", 32, false, false, false),
            ("n", 32, true, false, false),
            ("v", 32, true, true, true),
            ("stamp", 64, false, true, true),
            ("io", 64, false, false, false),
            ("count", 32, true, true, false),
            ("deadline", 64, false, true, false),
        ] {
            let s = signal(&plan, name);
            assert_eq!(
                (s.width, s.signed, s.procedurally_assignable, s.input_variable),
                (width, signed, variable, input),
                "{name} in {source}"
            );
            assert!(!s.kind.is_two_state());
        }
    }
}

#[test]
fn four_state_atom_ports_respect_mode_net_defaults_and_variable_ownership() {
    for source in [
        "module top(inout var integer a); endmodule",
        "module top(input integer [7:0] a); endmodule",
        "module top(input var time stamp); initial stamp=1; endmodule",
        "module top(input var integer a); assign a=1; endmodule",
        "`default_nettype none\nmodule top(input integer a); endmodule",
    ] {
        assert!(compile(source).is_err(), "{source}");
    }
    compile("`default_nettype none\nmodule top(input wire integer a, input var time b); endmodule")
        .unwrap();
    for ty in ["time", "integer"] {
        let v = format!("module top(input {ty} x); endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("old.v".into(), v)], SourceLanguage::Verilog2005, None)
                .and_then(|unit| unit.compile(Some("top")))
                .is_err()
        );
    }
}

#[test]
fn explicit_integer_and_time_nets_use_the_same_shapes_as_net_ports() {
    let plan = compile(
        "module top;
        wire integer x[2];
        wire signed [31:0] copy[1:0];
        assign copy=x;
        wire integer unsigned u;
        wire time stamp;
        tri time signed ticks;
    endmodule",
    )
    .unwrap();
    for (name, width, signed) in [
        ("x[0]", 32, true),
        ("u", 32, false),
        ("stamp", 64, false),
        ("ticks", 64, true),
    ] {
        let s = signal(&plan, name);
        assert_eq!((s.width, s.signed), (width, signed));
        assert!(!s.procedurally_assignable && !s.kind.is_two_state());
    }
    for ty in ["integer", "time"] {
        assert!(compile(&format!("module top; wire {ty} [7:0] a; endmodule")).is_err());
        let source = format!("module top; wire {ty} a; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(
                    &[("old.v".into(), source)],
                    SourceLanguage::Verilog2005,
                    None
                )
                .and_then(|unit| unit.compile(Some("top")))
                .is_err()
        );
    }
}
