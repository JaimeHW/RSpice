use super::*;

#[test]
fn named_and_default_inputs_bind_before_constant_folding_and_live_calls() {
    let src = r#"package controls;
        localparam int BIAS=3;
        function automatic int mix(input int a=2,b=BIAS,c=4);
            return a*100+b*10+c;
        endfunction
        localparam int START=mix(.c(5));
    endpackage
    module m;
        import controls::mix;
        localparam int BIAS=9;
        localparam int W=mix(.c(1),.a(0),.b(0));
        localparam int F=mix(1,,.c(6));
        logic [W-1:0] width;
        logic [7:0] a,b,c,d,e,f;
        initial begin
            width='1;
            a=mix();
            b=mix(.c(5),.a(1));
            c=controls::mix(1,.b(),.c(6));
            d=F;
            e=controls::START;
            f=mix(,1,);
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["width", "a", "b", "c", "d", "e", "f"]),
        [
            "1", "11101010", "10000111", "10001000", "10001000", "11101011", "11010110"
        ]
    );
}

#[test]
fn module_defaults_read_declaration_scope_on_each_omission() {
    let src = r#"module m;
        int x, probes;
        logic [7:0] first, second, supplied, count;
        function automatic int sample(input int value);
            probes=probes+1;
            return value;
        endfunction
        function automatic int read(input int a=sample(x), b=3);
            return a*10+b;
        endfunction
        function automatic int wrap(input int x);
            return read(.b(x));
        endfunction
        initial begin
            x=4; probes=0;
            first=wrap(7);
            x=8;
            second=wrap(3);
            supplied=read(.b(1),.a(sample(6)));
            count=probes;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["first", "second", "supplied", "count"]),
        ["00101111", "01010011", "00111101", "00000011"]
    );
}

#[test]
fn task_named_outputs_and_inouts_copy_by_formal_direction() {
    let src = r#"package p;
        localparam int BIAS=3;
        task automatic update(input int delta=BIAS, output logic [7:0] old, inout logic [7:0] data);
            old=data;
            data=data+delta;
        endtask
    endpackage
    module m;
        import p::update;
        logic [7:0] q,prev,again,total;
        task automatic add(input int step=2, inout logic [7:0] value);
            value=value+step;
        endtask
        initial begin
            q=7;
            p::update(.data(q),.old(prev));
            update(5,.data(q),.old(again));
            add(.value(q));
            total=q;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["prev", "again", "total"]),
        ["00000111", "00001010", "00010001"]
    );
}

#[test]
fn defaults_use_the_declared_argument_conversion() {
    let src = r#"module m;
        function automatic int convert(input byte a=8'hfe, input bit [3:0] b=4'bx1z1);
            return int'(a)+int'(b);
        endfunction
        localparam int F=convert(.a());
        logic [7:0] folded, direct, explicit_value;
        initial begin
            folded=F;
            direct=convert();
            explicit_value=convert(.b(4'bx1z1),.a(8'hfe));
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["folded", "direct", "explicit_value"]),
        ["00000011"; 3]
    );
}

#[test]
fn specialization_rebinds_generated_calls_and_their_defaults() {
    let src = r#"package p;
        function automatic int f(input int a,b=2);
            return a*10+b;
        endfunction
    endpackage
    module leaf #(parameter int K=1) ();
        logic [7:0] first,second;
        function automatic int order(input int a,b=0);
            return a*10+b;
        endfunction
        if(order(.b(K),.a(1))==13) begin : good
            initial begin
                first=p::f(.b(4),.a(K));
                second=order(.a(4));
            end
        end else begin : bad
            initial begin first=0; second=0; end
        end
    endmodule
    module m; leaf #(.K(3)) u(); endmodule"#;
    assert_eq!(
        execute(src, ["u.first", "u.second"]),
        ["00100010", "00101000"]
    );
}

#[test]
fn delayed_package_task_resumes_with_the_original_default_and_output_target() {
    use rspice_veriloga::canonical_ir::digital_eval::resume;
    let src = r#"package delay_api;
        task automatic delayed(input int x=7,output logic [7:0] q);
            #2 q=x;
        endtask
    endpackage
    module m;
        logic [7:0] q;
        initial begin
            q=0;
            delay_api::delayed(.q(q));
        end
    endmodule"#;
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), src.into())], SystemVerilog, None)
        .unwrap()
        .compile(Some("m"))
        .unwrap()
        .digital;
    let process = &plan.processes[0];
    let q = usize::from(plan.signals.iter().find(|s| s.name == "q").unwrap().id);
    let mut signals = Signals(vec![None; plan.signals.len()]);
    let DigitalProcessOutcome::Suspended(pause) = start(&plan, process, &mut signals).unwrap()
    else {
        panic!("task did not wait");
    };
    assert_eq!(signals.0[q].as_ref().unwrap().spelling(), "00000000");
    for _ in 0..2 {
        let mut restored = Signals(signals.0.clone());
        assert_eq!(
            resume(&plan, process, pause.resume_state(), &mut restored).unwrap(),
            DigitalProcessOutcome::Finished
        );
        assert_eq!(restored.0[q].as_ref().unwrap().spelling(), "00000111");
    }
}

#[test]
fn declaration_defaults_are_checked_before_caller_name_lookup() {
    for src in [
        "module m; function automatic int f(input int x=missing); return x; endfunction int q; initial q=f(1); endmodule",
        "module m; function automatic int f(input int x=missing); return x; endfunction int q; initial begin int missing; q=f(); end endmodule",
    ] {
        refused(src, "missing", SystemVerilog);
    }
}

#[test]
fn invalid_or_ambiguous_associations_are_not_silently_positional() {
    for (call, reason) in [
        ("f(.wrong(2))", "wrong"),
        ("f(.b(3),.b(4))", "twice"),
        ("f(2,.a(3))", "twice"),
        ("f(.b(3),1)", "positional"),
        ("f(.b(2))", "missing"),
        ("f(,2)", "missing"),
        ("f(1,2,3)", "takes"),
    ] {
        let src = format!(
            "module m; function automatic int f(input int a,b=1); return a+b; endfunction int q;initial q={call};endmodule"
        );
        refused(&src, reason, SystemVerilog);
    }
    for src in [
        "module m; function automatic int f(input int x,y); return x+y; endfunction int q; initial q=f(,2); endmodule",
        "module m; int a; function automatic int f(input int a,b=a);return b;endfunction endmodule",
        "package p; function automatic int f(input int a);return a;endfunction endpackage package r; function automatic int f(input int a);return a;endfunction endpackage module m; import p::*; import r::*; int q; initial q=f(.a(2)); endmodule",
        "module m;task t(output int x=3); x=0; endtask endmodule",
        "module m;task t(inout int x=3); x=0; endtask endmodule",
        "module m;task t(output int x); x=0; endtask initial t(.x(1)); endmodule",
        "module m;task t(input int x=0,output int y); y=x; endtask initial t(.x(3)); endmodule",
        "module m;function automatic int f(input int n=f());return n;endfunction initial begin int q;q=f();end endmodule",
    ] {
        refused(src, "", SystemVerilog);
    }
    for src in [
        "module m;function integer f(input integer a=3);f=a;endfunction endmodule",
        "module m;function integer f(input integer a);f=a;endfunction integer q;initial q=f(.a(3));endmodule",
    ] {
        refused(src, "", rspice_veriloga::ast::SourceLanguage::Verilog2005);
    }
}

fn refused(source: &str, expected: &str, language: rspice_veriloga::ast::SourceLanguage) {
    let path = if language == SystemVerilog {
        "bad.sv"
    } else {
        "bad.v"
    };
    let err = VerilogACompiler::default()
        .prepare_testbench_roots(&[(path.into(), source.into())], language, None)
        .and_then(|u| u.compile(Some("m")))
        .err()
        .unwrap_or_else(|| panic!("accepted {source}"))
        .to_string();
    assert!(
        err.to_ascii_lowercase().contains(expected),
        "{source}\n{err}"
    );
}
