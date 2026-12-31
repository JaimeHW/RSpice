//! SystemVerilog 6.5, 6.7 and 23.2.2.3. Data type, port direction and
//! object kind are independent, including through hierarchical connections.
#[path = "sv_ports/arrays.rs"]
mod arrays;
#[path = "sv_ports/interfaces.rs"]
mod interfaces;
#[path = "sv_ports/type_parameters.rs"]
mod type_parameters;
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

fn initial(plan: &CanonicalDigitalPlan, name: &str) -> String {
    use rspice_veriloga::canonical_ir::digital::DigitalInitialValue;
    let Some(DigitalInitialValue::FourState(bits)) = &signal(plan, name).initial_value else {
        panic!("missing packed initializer for {name}");
    };
    bits.spelling()
}

#[test]
fn wildcard_skips_only_anonymous_non_ansi_slots() {
    for (ports, inputs) in [("a,", "a"), (",a,", "a"), ("a,{b}", "a,b")] {
        let src = format!(
            "module dut({ports}); input wire {inputs}; endmodule
            module top; wire a; dut i(.*); endmodule"
        );
        compile(&src).unwrap_or_else(|e| panic!("{ports}: {e}"));
    }
    let named = "module dut(a,.x()); input wire a; endmodule
        module top; wire a; dut i(.*); endmodule";
    for src in [
        named.to_string(),
        named
            .replace(".x()", "__rspice$port_1")
            .replace("wire a; endmodule", "wire a, __rspice$port_1; endmodule"),
    ] {
        let err = compile(&src).unwrap_err().to_string();
        assert!(err.contains("no matching declaration"), "{err}");
    }
    let ordered = "module dut(a,); input wire a; endmodule
        module top; wire a; dut i(a,a); endmodule";
    let err = compile(ordered).unwrap_err().to_string();
    assert!(err.contains("empty port slot"), "{err}");
}

#[test]
fn sampled_operands_are_relocated_and_revalidated_on_plan_load() {
    use rspice_veriloga::canonical_ir::digital_properties::PropertyOp;
    let plan = compile(
        r#"module top;
        bit clk; logic [7:0] bus; logic [2:0] index;
        check_line: assert property (@(posedge clk) bus != 0 |-> bus[index]);
        endmodule"#,
    )
    .unwrap();
    let decoded: CanonicalDigitalPlan =
        serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    decoded.validate().unwrap();
    let linked = link_digital_plans(
        &["left", "right"].map(|name| DigitalLinkInstance {
            name,
            plan: &decoded,
            ports: &[],
        }),
        &[],
        &NoPipelineControl,
    )
    .unwrap();
    let properties = &linked.plan.properties;
    assert_eq!(properties.len(), 2);
    for (i, p) in properties.iter().enumerate() {
        assert_eq!(p.expressions.len(), 2);
        assert_eq!(p.expressions[0].dependencies.len(), 1);
        assert_eq!(p.expressions[1].dependencies.len(), 2);
        let bus = p.expressions[0].dependencies[0];
        assert_eq!(
            usize::from(bus),
            i * plan.signals.len() + usize::from(signal(&plan, "bus").id)
        );
        assert!(p.expressions[1].dependencies.contains(&bus));
    }
    for edit in 0..4 {
        let mut damaged = decoded.clone();
        let p = &mut damaged.properties[0];
        match edit {
            0 => p.expressions[0].dependencies.clear(),
            1 => p.antecedent[0] = PropertyOp::Expression(1),
            2 => p.disable.push(PropertyOp::Expression(0)),
            _ => p.expressions[1].result = usize::from(u16::MAX).into(),
        }
        let errors = damaged.validate().unwrap_err();
        assert!(
            errors
                .iter()
                .any(|err| err.message.contains("sampled expression")),
            "{edit}: {errors:?}"
        );
    }
}

#[test]
fn inline_genvar_binds_in_direct_and_nested_instance_port_connections() {
    let source = r#"module tap(input wire x,output wire z); assign z=x; endmodule
        module top;
          wire [2:0] a=3'b101;
          wire [2:0] y;
          for(genvar i=0;i<3;i++) begin: lane
            wire b;
            tap first(.x(a[i]),.z(b));
            if(i<2) begin: low
              tap second(.x(b),.z(y[i]));
            end else begin: high
              tap second(b,y[i]);
            end
          end
        endmodule"#;
    for default_net in ["wire", "none"] {
        let src = format!("`default_nettype {default_net}\n{source}");
        let plan = compile(&src).unwrap_or_else(|error| panic!("{src}: {error}"));
        assert!(
            !plan
                .signals
                .iter()
                .any(|s| s.name == "i" || s.name.ends_with(".i"))
        );
        let err = compile(&src.replace("wire b;", "wire b; wire i;")).unwrap_err();
        assert!(err.to_string().contains("already declares"), "{err}");
    }
    let err = compile(&format!(
        "`default_nettype none\n{source}\nmodule rogue; tap bad(i,); endmodule"
    ))
    .unwrap_err();
    assert!(
        err.to_string().contains("requires a net declaration"),
        "{err}"
    );
}

#[test]
fn non_ansi_port_signing_is_per_name_and_independent_of_declaration_order() {
    let ports = "output signed x; output y; output z; output unsigned u; output signed v;";
    let wire = "wire x=1, z=1; wire signed y=1, u=1; wire unsigned v=1;";
    let variable = "logic x,z; logic signed y,u; logic unsigned v;";
    for storage in [wire, variable] {
        for declarations in [format!("{ports} {storage}"), format!("{storage} {ports}")] {
            let src = format!("module top(x,y,z,u,v); {declarations} endmodule");
            let plan = compile(&src).unwrap_or_else(|err| panic!("{src}: {err}"));
            for pin in ["x", "y", "z", "u", "v"] {
                assert_eq!(signal(&plan, pin).signed, pin != "z", "{src}: {pin}");
            }
        }
    }
}

#[test]
fn split_port_ranges_are_distinct_from_nominal_and_atom_storage_widths() {
    for (declarations, ty, width) in [
        ("", "byte", 8),
        ("", "shortint", 16),
        ("", "int", 32),
        ("", "longint", 64),
        ("", "integer unsigned", 32),
        ("", "time signed", 64),
        ("", "wire integer", 32),
        (
            "typedef enum integer {IDLE,SEND} mode_t; typedef mode_t alias_t;",
            "alias_t",
            32,
        ),
        (
            "typedef logic [7:0] byte_t; typedef byte_t [3:0] word_t;",
            "word_t",
            32,
        ),
        (
            "typedef struct packed {logic [31:0] data; logic [7:0] flags;} packed_t;",
            "packed_t",
            40,
        ),
    ] {
        for first in [false, true] {
            let source = |range: &str| {
                let port = format!("output {range} q;");
                let data = format!("{ty} q;");
                let (a, b) = if first { (port, data) } else { (data, port) };
                format!("{declarations}\nmodule top(q);\n{a}\n{b}\nendmodule")
            };
            let legal = source("");
            let plan = compile(&legal).unwrap_or_else(|e| panic!("{legal}: {e}"));
            assert_eq!(signal(&plan, "q").width, width, "{legal}");
            for bits in [width, width + 1] {
                let invalid = source(&format!("[{}:0]", bits - 1));
                let compiler = VerilogACompiler::default();
                let unit = compiler
                    .prepare_testbench_roots(
                        &[("pair.sv".into(), invalid.clone())],
                        SourceLanguage::SystemVerilog,
                        None,
                    )
                    .unwrap();
                let err = unit
                    .compile(Some("top"))
                    .err()
                    .unwrap_or_else(|| panic!("accepted {invalid}"));
                let CompileError::Multiple(errors) = err else {
                    panic!("{invalid}: {err}")
                };
                let mut lines = Vec::new();
                for error in &errors {
                    let CompileError::Semantic(error) = error else {
                        panic!("{invalid}: {error}")
                    };
                    assert!(
                        error.to_string().contains("Port 'q'")
                            && error.to_string().contains("range"),
                        "{invalid}: {error}"
                    );
                    lines.push(unit.origin(error.span.start as usize).unwrap().1);
                }
                lines.sort();
                assert_eq!(lines, [3, 4], "{invalid}");
            }
        }
    }
}

#[test]
fn split_vector_ports_compare_elaborated_bounds_not_only_widths() {
    for (decl, valid) in [
        ("wire [3:0] q;", true),
        ("reg [N-1:0] q;", true),
        ("reg [0:3] q;", false),
        ("logic [N:1] q;", false),
    ] {
        let source = format!("module top #(parameter N=4)(q); output [N-1:0] q; {decl} endmodule");
        if valid {
            assert_eq!(signal(&compile(&source).unwrap(), "q").width, 4);
        } else {
            let err = compile(&source).unwrap_err().to_string();
            assert!(err.contains("range"), "{source}: {err}");
        }
    }
}

#[test]
fn required_sv_value_parameters_bind_at_each_instance_and_exclude_implicit_roots() {
    let declaration = "module cell1 #(parameter WIDTH, parameter int BIAS=2)();
                       logic [WIDTH-1:0] row;
                       logic [7:0] sum=WIDTH+BIAS;
                       if (WIDTH>4) begin : wide logic [WIDTH:0] lane; end
                       endmodule";
    let top = format!(
        "{declaration}
        module top;
          cell1 #(.WIDTH(3)) a();
          cell1 #(6,4) b();
        endmodule"
    );
    let plan = compile(&top).unwrap();
    assert_eq!(signal(&plan, "a.row").width, 3);
    assert_eq!(signal(&plan, "b.row").width, 6);
    assert_eq!(signal(&plan, "b.wide.lane").width, 7);
    assert!(!plan.signals.iter().any(|s| s.name == "a.wide.lane"));
    assert_eq!(initial(&plan, "a.sum"), "00000101");
    assert_eq!(initial(&plan, "b.sum"), "00001010");
    for instance in ["cell1 a();", "cell1 #(.BIAS(4)) a();"] {
        let error = compile(&format!("{declaration}\nmodule top; {instance} endmodule"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("WIDTH") && error.contains("no default"),
            "{error}"
        );
    }
    // An unselected arm is not an instance, even when its generic would
    // need an override to choose a width and its own generate branch.
    compile(&format!(
        "{declaration}\nmodule top; if (0) cell1 unused(); endmodule"
    ))
    .unwrap();
    let typed = compile(
        "module leaf #(parameter int W)(output logic [W-1:0] q);
                        endmodule
                        module middle #(parameter int WIDTH);
                          leaf #(.W(WIDTH+2)) deep();
                        endmodule
                        module top; middle #(3) m(); endmodule",
    )
    .unwrap();
    assert_eq!(signal(&typed, "m.deep.q").width, 5);
    let compiler = VerilogACompiler::default();
    let unit = compiler
        .prepare_testbench_roots(
            &[(
                "src.sv".into(),
                "module leaf #(parameter A); endmodule module top; endmodule".to_owned(),
            )],
            SourceLanguage::SystemVerilog,
            None,
        )
        .unwrap();
    assert_eq!(unit.declared_modules().unwrap().0, ["top"]);
    let error = unit.compile(Some("leaf")).unwrap_err().to_string();
    assert!(
        error.contains("A") && error.contains("no default"),
        "{error}"
    );
}

#[test]
fn a_body_parameter_needs_its_own_value_even_with_an_instance_override() {
    let compiler = VerilogACompiler::default();
    let source =
        "module child;\nparameter A;\nendmodule\nmodule top; child #(.A(3)) u(); endmodule";
    for (file, language) in [
        ("body.v", SourceLanguage::Verilog2005),
        ("body.sv", SourceLanguage::SystemVerilog),
    ] {
        let unit = compiler
            .prepare_testbench_roots(&[(file.into(), source.into())], language, None)
            .unwrap();
        let error = unit.compile(Some("top")).unwrap_err();
        let CompileError::Parser(error) = error else {
            panic!("{error}");
        };
        assert_eq!(unit.origin(error.span.start as usize).unwrap().1, 2);
        assert!(error.to_string().contains("parameter `A`"), "{error}");
        let positive = source.replace("parameter A;", "parameter A=2;");
        compiler
            .prepare_testbench_roots(&[(file.into(), positive)], language, None)
            .unwrap()
            .compile(Some("top"))
            .unwrap();
    }
    assert!(compile("module top #(localparam P); endmodule").is_err());
    let unit = compiler
        .prepare_testbench_roots(
            &[("p.v".into(), "module top #(parameter X); endmodule".into())],
            SourceLanguage::Verilog2005,
            None,
        )
        .unwrap();
    assert!(
        unit.compile(Some("top"))
            .unwrap_err()
            .to_string()
            .contains("a value for parameter")
    );
}

#[test]
fn input_defaults_require_sv_ansi_constants_and_never_hide_bad_connections() {
    for src in [
        "module leaf(input logic d=q); logic q; endmodule module top; leaf u(1'b1); endmodule",
        "module leaf(input logic d=1); endmodule module top; leaf u(.d); endmodule",
        "module leaf(input wire d=1); endmodule module top; wire [1:0] d; leaf u(.*); endmodule",
        "module leaf(input wire [7:0] d[2]='{1}); endmodule module top; leaf u(); endmodule",
        "module top(d); input d=0; endmodule",
        "module top(inout wire d=1); endmodule",
        "module top(output wire d=1); endmodule",
    ] {
        assert!(compile(src).is_err(), "{src}");
    }
    for (file, mode) in [
        ("device.v", SourceLanguage::Verilog2005),
        ("device.vams", SourceLanguage::VerilogAms),
    ] {
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(
                    &[(file.into(), "module top(input wire d=1); endmodule".into())],
                    mode,
                    None,
                )
                .and_then(|unit| unit.compile(Some("top")))
                .is_err(),
            "{file}"
        );
    }
}

#[test]
fn verilog_primitive_output_on_a_variable_is_a_language_error() {
    for driver in ["and(y, a, b);", "assign #1 y = a;", "tranif1(y, a, b);"] {
        let source = format!("module top; reg y; wire a,b; {driver} endmodule");
        let error = VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("top.v".into(), source)],
                SourceLanguage::Verilog2005,
                None,
            )
            .and_then(|unit| unit.compile(Some("top")))
            .expect_err("a variable cannot be driven by this Verilog construct")
            .to_string();
        assert!(
            !error.to_ascii_lowercase().contains("unsupported")
                && !error.contains("cannot use a primitive"),
            "{error}"
        );
        assert!(
            error.contains("variable") || error.contains("reg"),
            "{error}"
        );
    }
}

#[test]
fn packed_parameters_convert_before_reuse_and_preserve_their_own_sign() {
    let source = "module top #(
        parameter bit [3:0] CODE=4'b1xz1, MASK='1,
        localparam logic [3:0] COPY=4'b1xz1,
        int unsigned COUNT=8'hff+8'h01, byte S=8'hff,
        byte unsigned U=S, bit LOW=2'b10, HIGH=2'b11,
        parameter longint unsigned WIDE=64'h8000000000000001
    ) ();
        localparam shortint S16=4'sbz110;
        localparam integer unsigned LEGACY='1;
        localparam time signed CLOCKS=-1;
        localparam bit [0:3] REVERSED=4'bx101;
        logic [7:0] packed_code={CODE,MASK}, packed_copy={COPY,REVERSED};
        logic [15:0] n=COUNT, a=S, b=U, c=S16;
        logic [2:0] flags={LOW,HIGH,REVERSED[2]};
        logic [63:0] exact=WIDE;
        logic [64:0] padded=LEGACY, extended=CLOCKS;
    endmodule";
    let plan = compile(source).unwrap();
    assert_eq!(initial(&plan, "packed_code"), "10011111");
    assert_eq!(initial(&plan, "packed_copy"), "1xz10101");
    assert_eq!(initial(&plan, "n"), "0000000100000000");
    assert_eq!(initial(&plan, "a"), "1111111111111111");
    assert_eq!(initial(&plan, "b"), "0000000011111111");
    assert_eq!(initial(&plan, "c"), "0000000000000110");
    assert_eq!(initial(&plan, "flags"), "010");
    assert_eq!(initial(&plan, "exact"), format!("1{}1", "0".repeat(62)));
    assert_eq!(initial(&plan, "padded"), format!("{:065b}", u32::MAX));
    assert_eq!(initial(&plan, "extended"), "1".repeat(65));
}

#[test]
fn packed_override_expression_uses_the_child_width_and_parent_operand() {
    let source = "module child #(parameter W=8, parameter [W-1:0] G=-2'd1) ();
        logic [W-1:0] result=G;
    endmodule
    module top;
        localparam [1:0] W=1;
        child a();
        child #(.G(-2'd1)) b();
        child #(.G(2'd3)) c();
        child #(.G(-W), .W(5)) d();
        child #(6,-W) e();
    endmodule";
    let plan = compile(source).unwrap();
    for (path, expected) in [
        ("a.result", "11111111"),
        ("b.result", "11111111"),
        ("c.result", "00000011"),
        ("d.result", "11111"),
        ("e.result", "111111"),
    ] {
        assert_eq!(initial(&plan, path), expected, "{path}");
    }
}

#[test]
fn typed_header_parameters_specialize_independent_child_ranges_and_generate_branches() {
    let source = "module child #(int unsigned WIDTH=4, localparam int AW=$clog2(WIDTH),
        bit [AW:0] LAST=WIDTH-1, parameter byte unsigned OFFSET=1) ();
        logic [WIDTH-1:0] result=LAST+OFFSET;
        if (WIDTH>8) begin : big
            logic [AW-1:0] selected=AW;
        end
    endmodule
    module top;
        child #(5,2) small_child();
        child #(.WIDTH(129),.OFFSET(3)) large_child();
    endmodule";
    let plan = compile(source).unwrap();
    assert_eq!(initial(&plan, "small_child.result"), "00110");
    assert_eq!(
        initial(&plan, "large_child.result"),
        format!("{:0129b}", 131)
    );
    assert_eq!(initial(&plan, "large_child.big.selected"), "00001000");
    assert!(
        plan.signals
            .iter()
            .all(|s| !s.name.starts_with("small_child.big."))
    );
    for invalid in [".AW(7)", ".LAST(7)"] {
        assert!(compile(&source.replace(".OFFSET(3)", invalid)).is_err());
    }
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
fn concatenated_targets_obey_the_vector_limit_through_ports_and_copy_back() {
    use rspice_veriloga::four_state::MAX_FOUR_STATE_WIDTH;
    let limit = MAX_FOUR_STATE_WIDTH;
    for source in [
        "module top; logic [HI:0] a; logic b; initial {a,b}='1; endmodule",
        "module top; logic [HI:0] a; logic b;
            task automatic put(output logic v); v=1; endtask
            initial put({{a},b}); endmodule",
        "module child(output wire y); assign y=1; endmodule
            module top; wire [HI:0] a; wire b; child u(.y({a,b})); endmodule",
        "interface channel; wire [HI:0] a; wire b; modport tx(output a,b); endinterface
            module writer(channel.tx p); assign {p.a,p.b}=1; endmodule
            module top; channel ch(); writer u(ch); endmodule",
    ] {
        compile(&source.replace("HI", &(limit - 2).to_string())).unwrap();
        let err = compile(&source.replace("HI", &(limit - 1).to_string())).unwrap_err();
        assert!(
            err.to_string().contains(&format!(
                "concatenation target must be 1 through {limit} bits wide"
            )),
            "{source}: {err}"
        );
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

#[test]
fn implicit_ports_bind_after_specialization_and_explicit_connections_win() {
    let leaf = "module leaf #(parameter W=4)
        (input logic [W-1:0] d, output logic [W-1:0] q);
        always_comb q=d; endmodule";
    for bindings in [".d,.q", ".*", ".q,.*", ".*,.d", ".q(q),.d(d)"] {
        let source = format!(
            "{leaf} module top; logic [0:6] d; logic [6:0] q;
            leaf #(.W(7)) u({bindings}); endmodule"
        );
        let plan = compile(&source).unwrap_or_else(|e| panic!("{bindings}: {e}"));
        assert_eq!(signal(&plan, "u.q").width, 7);
        assert!(compile(&source.replace("logic [6:0] q;", "logic [6:0] q; initial q=0;")).is_err());
    }
    for bindings in [
        ".d(src), .q(), .*",
        ".*, .d(src), .q()",
        ".q(), .*, .d(src)",
    ] {
        let source = format!(
            "{leaf} module top; logic [3:0] src,q;
            initial q=0; leaf u({bindings}); endmodule"
        );
        compile(&source).unwrap_or_else(|e| panic!("{bindings}: {e}"));
    }
}

#[test]
fn implicit_ports_require_existing_visible_equivalent_objects() {
    for bindings in [".d", ".*"] {
        for (before, after, reason) in [
            ("", "", "no matching declaration"),
            ("", "logic [3:0] d;", "before its declaration"),
            ("logic [4:0] d;", "", "equivalent"),
            ("logic signed [3:0] d;", "", "equivalent"),
            ("bit [3:0] d;", "", "equivalent"),
            ("real d; initial d=0.0;", "", "equivalent"),
        ] {
            let source = format!(
                "module leaf(input logic [3:0] d); endmodule
                 module top; {before} leaf u({bindings}); {after} endmodule"
            );
            let error = compile(&source).unwrap_err().to_string();
            assert!(error.contains(reason), "{source} {error}");
        }
    }
}

#[test]
fn implicit_ports_reject_duplicates_mixed_order_and_legacy_syntax() {
    for bindings in [".*,.*", ".d,.d", ".d(),.d", ".d(d),.d", ".d,d", "d,.*"] {
        let source = format!(
            "module leaf(input wire d); endmodule
            module top; wire d; leaf u({bindings}); endmodule"
        );
        assert!(compile(&source).is_err(), "{source}");
    }
    for bindings in [".d", ".*"] {
        let source = format!(
            "module leaf(input wire d); endmodule
            module top; wire d; leaf u({bindings}); endmodule"
        );
        let compiler = VerilogACompiler::default();
        let result = compiler
            .prepare_testbench_roots(
                &[("legacy.v".into(), source)],
                SourceLanguage::Verilog2005,
                None,
            )
            .and_then(|unit| unit.compile(Some("top")));
        assert!(result.is_err(), "legacy parser accepted {bindings}");
    }
}

#[test]
fn implicit_instance_arrays_broadcast_or_split_in_declaration_order() {
    for binding in [".p", ".*"] {
        let source = |bus: &str, instances: &str| {
            format!(
                "module leaf(inout wire [3:0] p); endmodule
             module top; wire [{bus}] p; leaf u[{instances}]({binding}); endmodule"
            )
        };
        let plan = compile(&source("3:0", "1:0")).unwrap();
        assert_eq!(plan.signal_aliases.len(), 2);
        assert!(
            plan.signal_aliases
                .iter()
                .all(|a| a.signal == signal(&plan, "p").id)
        );
        for (bus, instances, first) in [("7:0", "0:1", 0), ("2:9", "1:0", 1)] {
            let plan = compile(&source(bus, instances)).unwrap();
            assert_eq!(plan.bit_aliases.len(), 8);
            for index in 0..=1 {
                let id = signal(&plan, &format!("u[{index}].p")).id;
                let offset = if index == first { 4 } else { 0 };
                for bit in 0..4 {
                    assert!(plan.bit_aliases.iter().any(|a| a.left.signal == id
                        && a.left.bit == bit
                        && a.right.signal == signal(&plan, "p").id
                        && a.right.bit == bit + offset));
                }
            }
        }
        for invalid in ["1:0", "6:0", "9:0"] {
            let error = compile(&source(invalid, "1:0")).unwrap_err().to_string();
            assert!(error.contains("equivalent widths"), "{error}");
        }
    }
}

#[test]
fn implicit_net_bindings_preserve_resolution_policy() {
    for binding in [".p", ".*"] {
        let source = |actual: &str, formal: &str| {
            format!(
                "module leaf(inout {formal} p); endmodule
             module top; {actual} p; leaf u({binding}); endmodule"
            )
        };
        for (actual, formal) in [("wire", "tri"), ("wand", "triand"), ("wor", "trior")] {
            compile(&source(actual, formal)).unwrap();
        }
        for (actual, formal) in [
            ("wire", "wand"),
            ("wand", "wor"),
            ("tri0", "tri1"),
            ("uwire", "wire"),
        ] {
            let error = compile(&source(actual, formal)).unwrap_err().to_string();
            assert!(error.contains("net types"), "{error}");
        }
        assert!(compile(&source("uwire", "uwire")).is_err());
    }
}

#[test]
fn named_types_keep_their_declaring_scope_sign_and_object_kind() {
    let plan = compile(
        "typedef int unsigned word_t;
         package widths;
            localparam int W=9;
            typedef logic signed [0:W-1] lane_t;
            typedef bit [2:0] tag_t;
         endpackage
         package bus;
            import widths::lane_t;
            typedef lane_t payload_t;
         endpackage
         module top import bus::*; import widths::tag_t;
            (input payload_t a, b, input tag_t tag, output widths::lane_t q);
            localparam int W=3;
            typedef logic [W-1:0] lane_t;
            typedef lane_t local_t;
            local_t short_lane='1;
            payload_t data='1;
            tag_t code=3'b1xz;
            $unit::word_t count='1;
            always_comb q=a+b;
         endmodule",
    )
    .unwrap();
    for name in ["a", "b", "q", "data"] {
        let pin = signal(&plan, name);
        assert_eq!(pin.width, 9, "{name}");
        assert!(pin.signed);
        assert_eq!(pin.procedurally_assignable, matches!(name, "q" | "data"));
        let range = pin.bounds.unwrap();
        assert_eq!(range, (0, 8));
    }
    assert!(signal(&plan, "tag").input_variable);
    assert_eq!(initial(&plan, "code"), "100");
    assert_eq!(initial(&plan, "short_lane"), "111");
    let count = signal(&plan, "count");
    assert!(count.kind.is_two_state() && !count.signed && count.width == 32);
}

#[test]
fn local_types_shadow_wildcards_but_not_explicit_imports_or_prior_uses() {
    let source = |body: &str| {
        format!(
            "package p; typedef bit [3:0] choice; endpackage
         package q; typedef logic [7:0] choice; endpackage
         module top; {body} endmodule"
        )
    };
    let plan = compile(&source(
        "import p::*; import q::*; typedef longint choice; choice x; p::choice y; q::choice z;",
    ))
    .unwrap();
    for (name, width) in [("x", 64), ("y", 4), ("z", 8)] {
        assert_eq!(signal(&plan, name).width, width);
    }
    for body in [
        "import p::*; import q::*; choice v;",
        "import p::choice; typedef int choice;",
        "import p::*; choice v; typedef int choice;",
        "typedef int choice; wire choice;",
        "typedef bit choice; typedef bit choice;",
        "choice v; typedef bit choice;",
        "typedef absent choice;",
        "typedef choice choice;",
        "typedef q::unknown choice;",
        "import p::choice; import q::choice;",
    ] {
        assert!(compile(&source(body)).is_err(), "{body}");
    }
    for package in [
        "typedef int T; typedef bit T;",
        "localparam int T=3; typedef bit T;",
        "typedef bit T; nettype real T;",
        "typedef unknown T;",
    ] {
        assert!(
            compile(&format!(
                "package p; {package} endpackage module top; endmodule"
            ))
            .is_err(),
            "{package}"
        );
    }
}

#[test]
fn inferred_concatenation_parameters_obey_each_instance_replication_count() {
    let plan = compile(
        "module scale #(parameter int N=4)();
            localparam HALF={1'b1,{N-1{1'b0}}};
            localparam int SIZE=$bits(HALF);
            logic [N-1:0] mask=HALF;
            int width=SIZE;
         endmodule
         module top;
            scale #(.N(1)) low();
            scale #(.N(4)) normal();
            scale #(.N(65)) high();
         endmodule",
    )
    .unwrap();
    for (name, width) in [("low", 1), ("normal", 4), ("high", 65)] {
        assert_eq!(
            initial(&plan, &format!("{name}.mask")),
            format!("1{}", "0".repeat(width - 1))
        );
        assert_eq!(
            initial(&plan, &format!("{name}.width")),
            format!("{width:032b}")
        );
    }
}
