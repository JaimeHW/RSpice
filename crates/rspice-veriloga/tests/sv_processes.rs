//! SystemVerilog specialized procedure controls and storage ownership.

use rspice_veriloga::ast::SourceLanguage::Verilog2005;
use rspice_veriloga::canonical_ir::digital::{CanonicalDigitalPlan, DigitalSensitivityOrigin};
use rspice_veriloga::{CompileError, CompilerOptions, VerilogACompiler};

fn compile(body: &str) -> Result<CanonicalDigitalPlan, CompileError> {
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    });
    let unit = compiler.prepare_testbench_roots(
        &[("device.sv".into(), body.into())],
        Verilog2005,
        None,
    )?;
    Ok(unit.compile(Some("top"))?.digital)
}

fn top(body: &str) -> Result<CanonicalDigitalPlan, CompileError> {
    compile(&format!(
        "module top; logic clk, rst, d, q; {body} endmodule"
    ))
}

fn conflict(body: &str) {
    let error = top(body).unwrap_err().to_string();
    assert!(
        error.contains("conflicting writers") && error.contains("always_"),
        "{body}: {error}"
    );
}

#[test]
fn const_variables_are_read_only_after_their_declaration() {
    for body in [
        "assign x = 1;",
        "initial x = 1;",
        "initial x[0] <= 1;",
        "initial x++;",
        "initial d=++x;",
        "initial force x=1;",
        "initial assign x = 1;",
        "initial d=$sscanf(\"1\",\"%d\",x);",
        "task t(output integer z); z=0; endtask initial t(x);",
        "function automatic int f(inout integer z); return z; endfunction initial d=f(x);",
        "clocking cb @(posedge clk); output x; endclocking",
        "const logic flag=0; assert property (@(posedge clk) d) else flag=1;",
        "const logic m[2]='{0,1}; initial m[1]=1;",
    ] {
        let error = top(&format!("const integer x=1; {body}"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("const variable") && error.contains("read-only"),
            "{body}: {error}"
        );
    }
    for body in [
        "const int x;",
        "const integer x=3; logic [x:0] a;",
        "const integer x=3; localparam P=x;",
        "const integer x=3; if(x) begin:g wire a; end",
    ] {
        assert!(top(body).is_err(), "{body}");
    }
    for source in [
        "module child; const int x=1; endmodule module top; child c(); initial c.x=2; endmodule",
        "module child(output integer y); initial y=1; endmodule module top; const int x=3; child c(x); endmodule",
        "module child(output logic y); initial y=1; endmodule module top; const int x=3; child c(x[0]); endmodule",
    ] {
        let error = compile(source).unwrap_err().to_string();
        assert!(error.contains("read-only"), "{source}: {error}");
    }
}

#[test]
fn a_local_const_cannot_be_written_through_a_call_or_an_initializer() {
    for body in [
        "initial begin const static int x=1; x++; end",
        "initial begin const static int x=1; force x=3; end",
        "initial begin : b const static int x=1; end initial b.x=3;",
        "task t(output int y); y=3; endtask initial begin const static int x=1; t(x); end",
        "function automatic int f(input int v); const int x=v, y=x++; return y; endfunction",
        "const int x=1; function automatic int f(); int y=x++; return y; endfunction",
    ] {
        let error = top(body).unwrap_err().to_string();
        assert!(error.contains("read-only"), "{body}: {error}");
    }
}

#[test]
fn static_const_initializers_cannot_read_runtime_values() {
    for body in [
        "initial begin const static int x=d; end",
        "initial begin const static int a[2]='{0,d}; end",
        "initial begin const automatic int a=1; const static int b=a; end",
        "function int f(input int k); const static int y=k; return y; endfunction initial d=f(5);",
    ] {
        let error = top(body).unwrap_err().to_string();
        assert!(
            error.contains("static const initializer"),
            "{body}: {error}"
        );
    }
    let error = top("initial begin : b const automatic int x=1; end initial d=b.x;")
        .unwrap_err()
        .to_string();
    assert!(error.contains("automatic variable"), "{error}");
}

#[test]
fn static_initializers_cannot_read_automatic_storage_before_entry() {
    for body in [
        "initial begin const automatic int a=7; static int n=a; end",
        "final begin const automatic bit a[2]='{0,1}; static int n=a[1]; end",
        "task t; const automatic int a=7; static int n=a+1; q=n; endtask initial t();",
        "function int f(); const automatic int a=7; static int n=a; return n; endfunction initial q=f();",
        "initial for(int a=0; a<2; a++) begin static int n=a; end",
        "int data[2]; initial foreach(data[a]) begin static int n=data[a]; end",
    ] {
        let error = top(body).unwrap_err().to_string();
        assert!(error.contains("automatic variable `a`"), "{body}: {error}");
    }
    for body in [
        "initial begin const automatic int a[2]='{0,1}; static int n=$bits(a)+$size(a); end",
        "initial begin const automatic int a=7; begin static int a=8; static int n=a; end end",
        "initial for(int a=0; a<2; a++) begin static int n=$bits(a); end",
        "initial begin int a; for(a=0; a<2; a++) begin static int n=a; end end",
    ] {
        top(body).unwrap();
    }
}

#[test]
fn imported_constants_remain_read_only_variables() {
    for body in [
        "initial P::x=2;",
        "import P::*; initial x++;",
        "import P::x; initial force x=2;",
        "initial u=3;",
        "initial d=$sscanf(\"1\",\"%d\",P::x);",
        "child c(P::x);",
    ] {
        let source = format!(
            "const int u=0; package P; const int x=1; endpackage
             module child(output int q); initial q=3; endmodule
             module top; int d; {body} endmodule"
        );
        let error = compile(&source).unwrap_err().to_string();
        assert!(error.contains("read-only"), "{body}: {error}");
    }
    for body in [
        "localparam N=P::x;",
        "logic [P::x:0] v;",
        "if (P::x) begin : g wire a; end",
        "import P::x; int x;",
        "import P::*, Q::*; initial $display(x);",
    ] {
        let source = format!(
            "package P; const int x=1; endpackage package Q; const int x=2; endpackage
             module top; {body} endmodule"
        );
        assert!(compile(&source).is_err(), "{body}");
    }
    for body in [
        "package P; const int x=x; endpackage",
        "package P; const int x=1; parameter x=2; endpackage",
        "package P; const int k=unknown; endpackage",
        "const int v=2; package P; const int x=v; endpackage",
    ] {
        assert!(
            compile(&format!("{body} module top; endmodule")).is_err(),
            "{body}"
        );
    }
}

#[test]
fn a_unit_const_is_visible_only_after_its_declaration() {
    for name in ["x", "$unit::x"] {
        let source = format!("module top; initial $display({name}); endmodule const int x=3;");
        assert!(compile(&source).is_err(), "{source}");
    }
}

#[test]
fn ff_reuses_one_static_edge_wait_including_async_reset() {
    let source = "`define FF always_ff\nmodule top; logic clk, rst, d, q;
        `FF @(posedge clk or negedge rst) if (!rst) q <= 0; else q <= d;
        endmodule";
    let mut plan = compile(source).unwrap();
    let control = plan.processes[0].static_sensitivity.as_mut().unwrap();
    assert_eq!(control.origin, DigitalSensitivityOrigin::AlwaysFf);
    assert_eq!(control.terms.len(), 2);
    control.terms[1].edge = None;
    assert!(
        plan.validate()
            .unwrap_err()
            .iter()
            .any(|e| e.message.contains("always_ff"))
    );
    top("always_ff @(negedge clk) q <= #1 d;").unwrap();
    top("always_ff @(posedge clk) begin q = d; q <= ~q; end").unwrap();
}

#[test]
fn ff_rejects_unsupported_control_forms_and_hidden_second_suspensions() {
    for stmt in [
        "q <= d;",
        "@(*) q <= d;",
        "@(clk) q <= d;",
        "@(posedge (clk & rst)) q <= d;",
        "@(posedge clk) if (rst) @(negedge clk) q <= d;",
        "@(posedge clk) q = #1 d;",
        "@(posedge clk) q <= @(posedge rst) d;",
        "@(posedge clk) fork q <= d; join",
        "@(posedge clk) wait (d) q <= d;",
        "@(posedge clk) t;",
    ] {
        let body = format!("task t; #1 q <= d; endtask always_ff {stmt}");
        let error = top(&body).unwrap_err().to_string();
        assert!(error.contains("always_ff"), "{stmt}: {error}");
    }
}

#[test]
fn ff_detects_other_writers_and_preserves_ordinary_procedures() {
    top("initial q = 1; always @(posedge clk) q <= d;").unwrap();
    for second in [
        "initial q = 0;",
        "always @(clk) if (0) q = 1;",
        "always_ff @(negedge clk) q <= ~d;",
        "initial {q,rst} = 0;",
        "initial force q = 0;",
        "task t; q = d; endtask initial t;",
        "always_comb q = d;",
        "always_latch if (rst) q = d;",
    ] {
        conflict(&format!("always_ff @(posedge clk) q <= d; {second}"));
    }
}

#[test]
fn static_declaration_init_precedes_procedures_but_initial_is_a_second_writer() {
    let plan = top("logic saved = 1; always_ff @(posedge clk) saved <= d;").unwrap();
    assert_eq!(plan.processes.len(), 1);
    assert!(
        plan.signals
            .iter()
            .any(|s| s.name == "saved" && s.initial_value.is_some())
    );
    conflict("logic saved; initial saved = 1; always_ff @(posedge clk) saved <= d;");
    assert!(top("logic saved = 1; assign saved = d;").is_err());
}

#[test]
fn module_static_initialization_is_separate_from_procedural_and_continuous_ownership() {
    let plan = top("bit src; logic a=src, b=d; always_ff @(posedge clk) a <= d; always_comb b=a;")
        .expect("a declaration is not a competing process");
    assert_eq!(plan.processes.len(), 3, "one startup per instance");
    let error = top("bit src; logic a=src; assign a=d;")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("conflicting writers") && error.contains("initializer"),
        "{error}"
    );
    conflict("bit src; logic a=src; initial a=0; always_comb a=d;");
    assert!(top("bit src; logic a=~src; initial a=0;").is_ok());
    for body in [
        "logic a=missing;",
        "logic a=later; bit later;",
        "const int x=1; int a=x++;",
        "logic a=src; localparam B=a;",
        "logic a=src; logic [a:0] data;",
        "logic a=src; if (a) begin:g wire v; end",
        "int a=g(); task g(); #1 d=1; endtask",
        "function automatic int g(); #1 return 1; endfunction int a=g();",
    ] {
        assert!(top(&format!("bit src; {body}")).is_err(), "accepted {body}");
    }
}

#[test]
fn conflicting_procedures_report_both_source_spans() {
    let source =
        "module top; logic clk, q;\n always_ff @(posedge clk) q <= 1;\n initial q=0;\n endmodule";
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let unit = compiler
        .prepare_testbench_roots(&[("device.sv".into(), source.into())], Verilog2005, None)
        .unwrap();
    let CompileError::Multiple(errors) = unit.compile(Some("top")).unwrap_err() else {
        panic!("expected a diagnostic at each writer");
    };
    assert_eq!(errors.len(), 2);
    for (error, start, line) in [(&errors[0], "always_ff", 2), (&errors[1], "initial", 3)] {
        let CompileError::Semantic(error) = error else {
            panic!("expected a source diagnostic at {start}: {error}");
        };
        let offset = error.span.start as usize;
        assert!(unit.source()[offset..].starts_with(start));
        assert_eq!(unit.origin(offset).unwrap().1, line);
    }
}

#[test]
fn disjoint_static_prefixes_are_independent_even_when_the_range_is_reversed() {
    for (decl, a, b) in [
        ("logic [7:0] r;", "r[7:4]", "r[3:0]"),
        ("logic [0:7] r;", "r[0:3]", "r[4:7]"),
        ("logic [2:9] r;", "r[3 +: 2]", "r[8 -: 2]"),
        ("logic [7:0] r; localparam N=1;", "r[N+1]", "r[3]"),
        ("logic [3:0] r [7:4];", "r[4]", "r[5]"),
        ("logic [3:0] r [7:4];", "r[5][0]", "r[5][1]"),
        ("logic r [1:0][1:0];", "r[1][0]", "r[1][1]"),
        ("logic r [1:0][1:0];", "r[0][rst]", "r[1][d]"),
    ] {
        let writes = |b: &str| {
            format!("{decl} always_ff @(posedge clk) {a} <= d; always_ff @(negedge clk) {b} <= d;")
        };
        top(&writes(b)).unwrap_or_else(|e| panic!("{a}, {b}: {e}"));
        conflict(&writes(a));
    }
}

#[test]
fn force_and_release_accept_static_queries_but_refuse_runtime_dimensions() {
    use rspice_veriloga::canonical_ir::digital::DigitalWriteSelect;
    let plan = top("logic [3:0] a; wire [7:0] w;
         initial begin force w[$bits(a)]=d; release w[$size(a)]; end")
    .unwrap();
    assert_eq!(plan.overrides.len(), 2);
    for site in &plan.overrides {
        assert_eq!(site.targets[0].target.select, DigitalWriteSelect::Bit(4));
    }
    let error = top("logic [3:0] a; wire [7:0] w; initial force w[$size(a,d)]=1;")
        .unwrap_err()
        .to_string();
    assert!(error.contains("must be a constant"), "{error}");
}

#[test]
fn procedural_force_selectors_cannot_name_automatic_task_variables() {
    for statement in ["force {w[0],w[$bits(a)]}=1;", "release w[0+:$bits(a)];"] {
        let body = |lifetime: &str| {
            format!(
                "wire [7:0] w; task {lifetime} t(input logic [3:0] a); {statement} endtask initial t(0);"
            )
        };
        let error = top(&body("automatic")).unwrap_err().to_string();
        assert!(error.contains("automatic task `t`"), "{error}");
        top(&body("static")).unwrap();
    }
    top(
        "wire [7:0] w; task automatic t(input logic a); force w[$bits(d)]=1; endtask initial t(0);",
    )
    .unwrap();
}

#[test]
fn signed_extensions_keep_constant_writer_indices_disjoint() {
    for index in [
        "129'(2'sd1)",
        "131072'(2'sd1)",
        "64'(2'sd1)+64'(2'sd0)",
        "64'(32'(2'sd1))+64'(32'(2'sd0))",
    ] {
        let write = format!("logic [1:0] target; always_comb target[{index}]=d;");
        top(&format!("{write} always_comb target[0]=q;")).unwrap();
        conflict(&format!("{write} always_comb target[1]=q;"));
    }
    conflict(
        "logic [1:0] target; logic signed [3:0] i;
         always_comb target[129'(i)]=d; always_comb target[0]=q;",
    );
}

#[test]
fn a_replicated_constant_index_reserves_only_the_selected_bit() {
    for index in ["{127{1'b0}}", "{{1024{2'b00}},1'b0}", "{131072{1'b0}}"] {
        let write = format!("logic [1:0] target; always_comb target[{index}]=d;");
        top(&format!("{write} always_comb target[1]=q;")).unwrap();
        conflict(&format!("{write} always_comb target[0]=q;"));
    }
    conflict("logic [1:0] target; always_comb target[{127{d}}]=d; always_comb target[0]=q;");
}

#[test]
fn reductions_keep_constant_writer_indices_disjoint() {
    for index in ["&44'd0", "|64'd0", "^129'd0", "~&(-1)", "~|1", "^~1"] {
        let write = format!("logic [1:0] target; always_comb target[{index}]=d;");
        top(&format!("{write} always_comb target[1]=q;")).unwrap();
        conflict(&format!("{write} always_comb target[0]=q;"));
    }
}

#[test]
fn dynamic_selects_and_system_tasks_reserve_their_complete_prefix() {
    for (decl, statement) in [
        ("logic [3:0] r;", "r[rst] = d;"),
        ("logic [3:0] r;", "r[rst +: 2] = d;"),
        ("logic [3:0] r [1:0];", "r[rst][3] = d;"),
        ("logic [3:0] r [1:0];", "$readmemh(\"test.mem\",r);"),
        ("integer r;", "rst = $random(r);"),
    ] {
        conflict(&format!(
            "{decl} always_ff @(posedge clk) r[0] <= d; initial {statement}"
        ));
    }
}

#[test]
fn only_provably_disabled_memory_loading_avoids_a_host_write() {
    let device = |file: &str, guard: &str, stmt: &str| {
        format!(
            r#"
        module top #(parameter INIT_F="{file}");
            logic clk, we;
            logic [7:0] memory [0:255];
            initial if ({guard}) begin {stmt} end
            always_ff @(posedge clk) if (we) memory[1] <= 0;
        endmodule
    "#
        )
    };
    let load = "$readmemh(INIT_F, memory);";
    compile(&device("", "INIT_F != 0", load)).unwrap();
    for (file, guard, stmt) in [
        ("data.hex", "INIT_F != 0", load),
        ("data.hex", "we", load),
        ("data.hex", "1", "fork $readmemh(INIT_F, memory); join"),
        ("", "INIT_F != 0", "memory[1] = 0;"),
        ("", "INIT_F != 0", "$readmemh(INIT_F, memory); memory[1]=0;"),
    ] {
        let source = device(file, guard, stmt);
        let message = compile(&source).unwrap_err().to_string();
        assert!(
            message.contains("conflicting writers"),
            "{source}: {message}"
        );
    }
}

#[test]
fn ownership_follows_called_writes_but_not_private_function_storage() {
    let pure = "function f; input a; begin f=~a; end endfunction
        always_ff @(posedge clk) q <= f(d); always_ff @(posedge clk) rst <= f(q);";
    top(pure).unwrap();
    let helpers = "function f; input a; begin q=a; f=a; end endfunction
        function g; input a; begin g=f(a); end endfunction";
    for body in [
        "always_ff @(posedge clk) d <= g(rst); initial q=0;",
        "always_ff @(posedge clk) q <= d; initial rst=g(d);",
        "always_ff @(posedge clk) d <= g(rst); always_ff @(negedge clk) rst <= f(d);",
    ] {
        conflict(&format!("{helpers} {body}"));
    }
    conflict(
        "task t; output a; begin a=d; end endtask
        always_ff @(posedge clk) q <= d; initial t(q);",
    );
}

#[test]
fn hierarchy_and_generate_are_checked_after_elaboration() {
    let src = "module cell_ff; logic clk,q; always_ff @(posedge clk) q<=1; endmodule
        module top; cell_ff a(); cell_ff b(); endmodule";
    compile(src).unwrap();
    let error = compile(&src.replace("b();", "b(); initial b.q=0;"))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("conflicting writers") && error.contains("b.q"),
        "{error}"
    );
    top("logic [3:0] r; genvar i;
        for (i=0; i<4; i=i+1) begin: g always_ff @(posedge clk) r[i] <= d; end")
    .unwrap();
    conflict(
        "genvar i;
        for (i=0; i<4; i=i+1) begin: g always_ff @(posedge clk) q <= d; end",
    );
}

#[test]
fn external_signal_writes_are_rechecked_when_testbench_roots_link() {
    use rspice_veriloga::NoPipelineControl;
    use rspice_veriloga::canonical_ir::digital::DigitalSourceLine;
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    for statement in ["dut.q=0;", "dut.t;"] {
        let source = format!(
            "module dut; logic clk,q; always_ff @(posedge clk) q<=1; task t; q=0; endtask endmodule
        module tb; initial {statement} endmodule"
        );
        let unit = compiler
            .prepare_testbench_roots(&[("device.sv".into(), source)], Verilog2005, None)
            .unwrap();
        let located = |name| {
            unit.compile(Some(name))
                .unwrap()
                .digital
                .locate_sources(|span| {
                    let (path, line) = unit.origin(span.start as usize)?;
                    Some(DigitalSourceLine {
                        file: path.to_string_lossy().as_ref().into(),
                        line: line as u32,
                    })
                })
                .unwrap()
        };
        let dut = located("dut");
        let tb = located("tb");
        let instances = [
            DigitalLinkInstance {
                name: "tb",
                plan: &tb,
                ports: &[],
            },
            DigitalLinkInstance {
                name: "dut",
                plan: &dut,
                ports: &[],
            },
        ];
        let errors = link_digital_plans(&instances, &[], &NoPipelineControl)
            .err()
            .expect("cross-root writer");
        assert!(
            errors
                .iter()
                .any(|e| e.message.contains("conflicting writers")
                    && e.message.contains("device.sv:1")
                    && e.message.contains("device.sv:2")),
            "{errors:?}"
        );
    }
}

#[test]
fn clocking_skews_follow_instance_parameters_and_linked_precision() {
    use rspice_veriloga::NoPipelineControl;
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};

    let coarse = compile(
        "`timescale 1ns/1ns\nmodule top #(parameter N=2); logic clk, q;
         clocking cb @(posedge clk); output #(N) q; endclocking
         initial cb.q <= 1; endmodule",
    )
    .unwrap();
    let fine = compile(
        "`timescale 1ns/1ps\nmodule top; logic clk, q;
         clocking cb @(posedge clk); output #0.25 q; endclocking
         initial cb.q <= 0; endmodule",
    )
    .unwrap();
    assert_eq!(coarse.clocking[0].outputs[0].skew, 2);
    assert_eq!(fine.clocking[0].outputs[0].skew, 250);
    let link = |first: &CanonicalDigitalPlan, second: &CanonicalDigitalPlan| {
        link_digital_plans(
            &[
                DigitalLinkInstance {
                    name: "first",
                    plan: first,
                    ports: &[],
                },
                DigitalLinkInstance {
                    name: "second",
                    plan: second,
                    ports: &[],
                },
            ],
            &[],
            &NoPipelineControl,
        )
        .unwrap()
        .plan
    };
    for (mut plan, skews) in [
        (link(&coarse, &fine), [2000, 250]),
        (link(&fine, &coarse), [250, 2000]),
    ] {
        assert_eq!(plan.timing.precision_exponent, -12);
        for (block, skew) in plan.clocking.iter().zip(skews) {
            let output = &block.outputs[0];
            assert_eq!(output.skew, skew);
            let q = plan.signal(output.target).unwrap();
            assert!(q.name.ends_with(".q"), "{q:?}");
            assert_ne!(output.storage, output.target);
        }
        assert_eq!(plan.clocking.len(), 2);
        assert_ne!(
            plan.clocking[0].outputs[0].target,
            plan.clocking[1].outputs[0].target
        );
        plan.clocking[0].outputs[0].storage = plan.clocking[1].outputs[0].storage;
        assert!(plan.validate().is_err());
    }
}

#[test]
fn a_cycle_drive_cannot_be_retargeted_to_a_different_clock() {
    let mut plan = top("clocking a @(posedge clk); output q; endclocking
        clocking b @(negedge clk); output d; endclocking
        initial begin ##1; b.d<=##1 0; end
        default clocking a;")
    .unwrap();
    let (first, rest) = plan.clocking.split_first_mut().unwrap();
    std::mem::swap(&mut first.event, &mut rest[0].event);
    let errors = plan.validate().unwrap_err();
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("its own clocking block event")),
        "{errors:?}"
    );
}

#[test]
fn outputs_claim_their_real_targets_and_report_conflicts_before_sealing() {
    conflict("clocking cb @(posedge clk); output q; endclocking always_ff @(posedge clk) q<=d;");
    for body in [
        "clocking cb @(posedge clk); output q,other=q; endclocking",
        "clocking a @(posedge clk); output q; endclocking clocking b @(negedge clk); output q; endclocking",
    ] {
        let error = top(body).unwrap_err().to_string();
        assert!(
            error.contains("distinct variable") && !error.contains("Internal error"),
            "{error}"
        );
    }
}

#[test]
fn block_lifetime_qualifiers_must_match_the_enclosing_frame() {
    top("task automatic f; begin automatic integer i; i=1; end endtask initial f();").unwrap();
    top("initial fork : workers static int i=1; q=i; join").unwrap();
    top("task automatic f; fork automatic integer i; i=1; join endtask initial f();").unwrap();
    for body in [
        "task automatic f; begin static integer i; i=1; end endtask initial f();",
        "task automatic f; fork static integer i; i=1; join endtask initial f();",
        "initial fork static $display(1); join",
        "initial fork q=1; static integer i; join",
        "initial begin static $display(1); end",
        "initial begin q=1; static integer i; end",
    ] {
        assert!(top(body).is_err(), "{body}");
    }
}

#[test]
fn package_state_does_not_turn_into_a_parameter_or_an_instance_net() {
    let head = "package p; int width=4; endpackage
        package q; int width=8; endpackage ";
    for unit in [
        "module top; localparam int P=p::width; endmodule",
        "module top; logic [p::width-1:0] value; endmodule",
        "module top; if(p::width==4) begin int i; end endmodule",
        "module top; import p::*; import q::*; initial $display(width); endmodule",
        "module top; import p::width; int width; endmodule",
        "module top; initial p::missing=0; endmodule",
    ] {
        let err = compile(&format!("{head} {unit}")).unwrap_err().to_string();
        assert!(!err.contains("Internal error"), "{unit}: {err}");
    }
    let mut plan = compile(&format!(
        "{head}
      module top; import p::*; int width=3;
        initial begin p::width=7; $display(width,p::width,q::width); end
      endmodule"
    ))
    .unwrap();
    assert_eq!(plan.package_variables.len(), 2);
    let first = plan.package_variables[0].signal;
    plan.package_variables[1].signal = first;
    let errors = plan.validate().unwrap_err();
    assert!(errors.iter().any(|e| e.message.contains("package storage")));
}

#[test]
fn linking_package_state_merges_only_consistent_declarations() {
    use rspice_veriloga::NoPipelineControl;
    use rspice_veriloga::canonical_ir::digital_link::{DigitalLinkInstance, link_digital_plans};
    let variant = |bounds, default| {
        compile(&format!(
            "package p; int n={default}; int m=n+1; logic [7:0] a[{bounds}]; endpackage
             module top; import p::*; initial $display(m,n,a[1]); endmodule"
        ))
        .unwrap()
    };
    let source = variant("1:0", 3);
    let link = |other: &CanonicalDigitalPlan| {
        link_digital_plans(
            &[
                DigitalLinkInstance {
                    name: "a",
                    plan: &source,
                    ports: &[],
                },
                DigitalLinkInstance {
                    name: "b",
                    plan: other,
                    ports: &[],
                },
            ],
            &[],
            &NoPipelineControl,
        )
    };
    let plan = link(&source).unwrap().plan;
    assert_eq!(plan.signals.len(), source.signals.len());
    assert_eq!(plan.arrays.len(), 1);
    assert_eq!(plan.package_variables.len(), 3);
    assert_eq!(
        plan.package_variables
            .iter()
            .filter(|v| v.initializer.is_some())
            .count(),
        1
    );
    plan.validate().unwrap();
    for other in [variant("0:1", 3), variant("1:0", 4), variant("2:0", 3)] {
        let errors = link(&other).err().expect("inconsistent package state");
        assert!(
            errors.iter().any(|e| e.message.contains("disagree")),
            "{errors:?}"
        );
    }
}
