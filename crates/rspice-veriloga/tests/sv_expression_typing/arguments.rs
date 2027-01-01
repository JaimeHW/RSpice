use super::*;

#[test]
fn hierarchical_enum_types_distinguish_instances_but_share_package_origins() {
    let compile = |statement: &str| {
        let source = format!(
            r#"package p;
        typedef enum logic [1:0] {{RED,GREEN}} color_t;
        endpackage
        module child;
          typedef enum logic [1:0] {{IDLE,RUN}} state_t;
          typedef state_t alias_t;
          state_t current;
          alias_t other;
          p::color_t pin;
        endmodule
        module m; child a(), b(); p::color_t col;
          initial begin {statement} end
        endmodule"#
        );
        VerilogACompiler::default()
            .prepare_testbench_roots(&[("test.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
    };
    compile("a.current=a.other; a.current=a.IDLE; a.pin=b.pin; a.pin=p::RED; col=b.pin;").unwrap();
    for statement in [
        "a.current=b.current;",
        "a.current=b.RUN;",
        "a.current=2;",
        "a.current=b.pin;",
        "a.current=1'b0 ? a.other : b.other;",
        "a.pin=b.current;",
    ] {
        let err = compile(statement).unwrap_err().to_string();
        assert!(
            err.contains("same enum type") && err.contains("a.") && !err.contains("$rspice"),
            "{statement}: {err}"
        );
    }
}

#[test]
fn qualified_integer_and_time_variables_keep_their_sign_width_and_unknowns() {
    for (ty, width, signed) in [
        ("integer signed", 32, true),
        ("integer unsigned", 32, false),
        ("time signed", 64, true),
        ("time unsigned", 64, false),
    ] {
        let src = format!(
            r#"module m;
                {ty} x;
                var {ty} y;
                logic [71:0] from_func, from_task;
                logic [5:0] negative;
                function automatic {ty} copy(input var {ty} arg);
                    {ty} tmp;
                    tmp=arg;
                    return tmp;
                endfunction
                task automatic pass(input {ty} arg, output {ty} result);
                    {ty} tmp;
                    tmp=arg; result=tmp;
                    negative[1:0]={{arg<0,tmp<0}};
                endtask
                initial begin : block
                    {ty} local_value;
                    negative='0;
                    x=-1; y=x; local_value=y;
                    negative[5:2]={{x<0,y<0,local_value<0,copy(y)<0}};
                    from_func=copy(local_value);
                    pass(y,from_task);
                    y='x; y[0]=1'bz; x=copy(y);
                end
            endmodule"#
        );
        let [word, func, task, negative] =
            execute(&src, ["x", "from_func", "from_task", "negative"]);
        let sign = if signed { "1" } else { "0" };
        let extended = format!("{}{}", sign.repeat(72 - width), "1".repeat(width));
        assert_eq!(word, format!("{}z", "x".repeat(width - 1)), "{ty}");
        assert_eq!(func, extended, "{ty}");
        assert_eq!(task, extended, "{ty}");
        assert_eq!(negative, sign.repeat(6), "{ty}");
    }
}

#[test]
fn four_state_atom_qualifiers_are_limited_to_their_declaration_context() {
    for decl in [
        "integer signed [1:0] x;",
        "time unsigned signed x;",
        "function automatic var integer f(); return 0; endfunction",
        "function automatic var logic f(); return 0; endfunction",
    ] {
        refused(&format!("module m; {decl} endmodule"), "", SystemVerilog);
    }
}

#[test]
fn scalar_parameter_defaults_call_functions_with_four_state_arguments() {
    let src = r#"module m;
        function automatic integer echo(input integer v);
            return v;
        endfunction
        parameter integer P=echo('1);
        localparam integer Z=echo(echo('z));
        localparam K=echo(4'bx101)+1;
        parameter real R=echo('1);
        logic [31:0] p,z,k;
        logic r;
        initial begin p=P; z=Z; k=K; r=R<0; end
    endmodule"#;
    assert_eq!(
        execute(src, ["p", "z", "k", "r"]),
        ["1".repeat(32), "z".repeat(32), "x".repeat(32), "1".into()]
    );
}

#[test]
fn constant_function_arguments_and_body_read_the_specialized_parameters() {
    let src = r#"module leaf #(parameter integer N=3) ();
        function automatic integer invert(input integer a);
            return a ^ N;
        endfunction
        function automatic integer combine(input integer a, b);
            return invert(a) + b;
        endfunction
        localparam integer V=combine('1, N*2);
        logic [7:0] v;
        initial v=V;
    endmodule
    module m; leaf #(.N(27)) u(); endmodule"#;
    // (~27) + 2 * 27 = 26.
    assert_eq!(execute(src, ["u.v"]), ["00011010"]);
}

#[test]
fn a_nested_constant_call_guards_only_the_inputs_it_consumes() {
    let src = r#"module m;
        parameter integer BODY=3, BASE=7, ARG=BASE+1, BUMP=2;
        function automatic integer f(input integer a);
            return a^BODY;
        endfunction
        parameter integer V=f(ARG)+BUMP, W=ARG[0]+BUMP;
    endmodule"#;
    let ir = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), src.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap();
    let fixed = |name: &str| {
        ir.hir
            .parameters
            .iter()
            .find(|p| p.name == name)
            .unwrap()
            .elaboration_value
    };
    assert_eq!(fixed("BODY"), Some(3.0));
    assert_eq!(fixed("BASE"), Some(7.0));
    assert_eq!(fixed("ARG"), Some(8.0));
    assert_eq!(fixed("BUMP"), None);
    assert_eq!(fixed("V"), None);
    assert_eq!(fixed("W"), None);
}

#[test]
fn routine_initializers_and_bounds_resolve_only_visible_parameters() {
    let src = r#"module m;
        parameter integer P=4, W=4, a=8, tmp=10;
        function automatic integer add(input integer a);
            integer tmp=P;
            return tmp+a;
        endfunction
        function automatic logic [W-1:0] mask(input logic [W-1:0] W);
            return W;
        endfunction
        localparam V=mask(255);
        logic [7:0] live, folded, block_value;
        initial begin : scope
            logic [W-1:0] W;
            W='1; block_value=W;
            live=add(1); folded=V;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "block_value"]),
        ["00000101", "00001111", "00001111"]
    );
    let ir = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), src.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap();
    for name in ["a", "tmp"] {
        let p = ir.hir.parameters.iter().find(|p| p.name == name).unwrap();
        assert_eq!(p.elaboration_value, None, "{name}");
    }
}

#[test]
fn digital_parameter_operators_keep_their_packed_operands() {
    let src = r#"module m;
        parameter integer A=3, B=1, NEG=-1;
        localparam integer same=A===3, diff=A!==3;
        localparam integer hit=A==?3'b0??, miss=A!=?3'b0??;
        localparam integer within_set=A inside {[B:5]};
        localparam integer signed_neg=$signed(NEG)<0, unsigned_neg=$unsigned(NEG)<0;
        localparam integer truncated=1'(A);
        localparam integer unknown=A==3'bx11, wide=time'(A)+B;
        logic [11:0] flags;
        initial flags={wide[2:0], same[0], diff[0], hit[0], miss[0], within_set[0],
                       signed_neg[0], unsigned_neg[0], truncated[0], unknown[0]};
    endmodule"#;
    assert_eq!(execute(src, ["flags"]), ["10010101101x"]);
}

#[test]
fn sv_initializers_see_earlier_and_own_names_but_not_later_locals() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer read();
            integer prior=W;
            logic [7:0] W=2;
            return prior*16+W;
        endfunction
        function automatic integer nested(input integer W);
            begin : scope
                integer first=W, W=3;
                return first*16+W;
            end
        endfunction
        task automatic own(output integer value);
            integer W=W;
            value=W;
        endtask
        localparam integer V=read();
        logic [7:0] live, folded, block_value, inner_value, own_value;
        initial begin : scope
            static integer before_local=W;
            integer W;
            live=read(); folded=V; block_value=before_local;
            inner_value=nested(7); own(own_value);
        end
    endmodule"#;
    assert_eq!(
        execute(
            src,
            ["live", "folded", "block_value", "inner_value", "own_value"]
        ),
        ["01000010", "01000010", "00000100", "01110011", "xxxxxxxx"]
    );
    refused(
        "module m; function automatic integer f(); integer v=W; integer W; return v; endfunction endmodule",
        "visible at this initializer",
        SystemVerilog,
    );
}

#[test]
fn static_const_locals_shadow_only_direct_references_in_initializers() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer plus(input integer x); return x+W; endfunction
        function static integer f();
            const static logic signed [6:3] W=-3;
            const static int sum=plus(W)+W[6:5];
            return sum;
        endfunction
        logic [7:0] result, first, second;
        initial begin
            const static logic signed [6:3] W=-3;
            const static int sum=plus(W)+W[6:5];
            const static int a[2]='{plus(W),sum};
            result=f(); first=a[0]; second=a[1];
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["result", "first", "second"]),
        ["00000100", "00000001", "00000100"]
    );
}

#[test]
fn static_initializers_bind_local_storage_once_before_the_first_call() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer plus(input integer x); return x+W; endfunction
        function static integer next_value();
            static logic signed [6:3] W=-3;
            static integer v=plus(W)+W[6:5];
            v=v+1;
            return v;
        endfunction
        function static integer own();
            static integer W=W;
            return W;
        endfunction
        function static integer typed();
            static bit [3:0] W=4'bxz11;
            static real x=W-0.5;
            static integer a[2:3];
            static integer v=x;
            static integer result=v+$size(a)+(a[3] === 'x);
            return result;
        endfunction
        logic [7:0] first, second, unknown, value;
        initial begin
            first=next_value(); second=next_value(); unknown=own(); value=typed();
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["first", "second", "unknown", "value"]),
        ["00000101", "00000110", "xxxxxxxx", "00000110"]
    );
    refused(
        "module m; function static integer f(); static integer v=W; integer W; return v; endfunction endmodule",
        "visible at this initializer",
        SystemVerilog,
    );
}

#[test]
fn routine_arrays_initialize_once_per_static_declaration_and_again_per_activation() {
    let src = r#"module m;
        localparam logic [3:0] A[2]='{1,2};
        logic [7:0] first, second, third, fourth, automatic_value;
        function static logic [7:0] next();
            static logic [3:0] a[2:1]=A;
            static logic [3:0] b[2]=a;
            next={a[2],b[0]};
            a[2]++; b[0]+=2;
        endfunction
        function automatic logic [7:0] fresh();
            logic [3:0] a[2]=A;
            a[1]++;
            return {a[0],a[1]};
        endfunction
        task t(output logic [7:0] word);
            static logic [3:0] a[2]=1'bx ? A : '{1,4};
            word={a[0],a[1]};
            a[0]++;
        endtask
        initial begin
            first=next(); second=next();
            t(third); t(fourth);
            automatic_value=fresh(); automatic_value=fresh();
        end
    endmodule"#;
    assert_eq!(
        execute(
            src,
            ["first", "second", "third", "fourth", "automatic_value"]
        ),
        ["00010001", "00100011", "0001xxxx", "0010xxxx", "00010011"]
    );
}

#[test]
fn static_initializers_read_selected_cells_of_earlier_const_arrays() {
    let src = r#"module m;
        logic [7:0] first, second, from_task, from_block;
        function static integer f();
            const static logic [7:0] a[1:-1]='{36,66,123};
            static integer i=1;
            static integer v=(a[i+1]==='x) ? a[i]+a[0] : 0;
            v=v+1;
            return v;
        endfunction
        task t;
            const static bit [7:0] a[0:1]='{11,22};
            const static int b[1:0]='{a[1],a[0]+a[1]};
            static int v=b[1]+a['x];
            from_task=v;
        endtask
        initial begin
            const static logic [7:0] grid[1:0][-1:0]='{'{11,22},'{33,44}};
            const static int q=grid[1][0]+grid[0][-1];
            first=f(); second=f(); t(); from_block=q;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["first", "second", "from_task", "from_block"]),
        ["01100111", "01101000", "00010110", "00110111"]
    );
    refused(
        "module m; initial begin int a[0:1]; const static int b=a[1]; end endmodule",
        "static const initializer",
        SystemVerilog,
    );
}

#[test]
fn constant_bounds_query_the_visible_local_type() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer widths();
            logic [3:0] W;
            logic [$bits(W)-1:0] word;
            return $bits(word);
        endfunction
        function automatic integer array_widths();
            logic [3:0] W[1:2];
            logic [$bits(W)-1:0] word;
            logic [$bits(W[1])-1:0] elem;
            return $bits(word)*16+$bits(elem);
        endfunction
        localparam integer FOLDED=widths();
        logic [7:0] live, folded, array_width;
        initial begin live=widths(); folded=FOLDED; array_width=array_widths(); end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "array_width"]),
        ["00000100", "00000100", "10000100"]
    );
}

#[test]
fn local_bounds_only_capture_module_parameters_used_before_shadowing() {
    let src = r#"module m;
        parameter integer W=4, R=6, A=3, B=3, C=9;
        function automatic integer widths();
            logic [2:0] W;
            integer arr[$bits(W)];
            logic [4:0] A, data[$size(A)];
            logic [R-1:0] word;
            integer R;
            integer C;
            logic [$bits(C)-1:0] other;
            return $size(arr)+$size(data)+$bits(word)+$bits(other);
        endfunction
        localparam integer RESULT=widths();
        initial begin : scope
            logic [2:0] B;
            integer items[$bits(B)];
        end
    endmodule"#;
    let ir = VerilogACompiler::default()
        .prepare_testbench_roots(&[("m.sv".into(), src.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")))
        .unwrap();
    for name in ["W", "R", "A", "B", "C"] {
        let p = ir.hir.parameters.iter().find(|p| p.name == name).unwrap();
        assert_eq!(p.elaboration_value, (name == "R").then_some(6.0), "{name}");
    }
}

#[test]
fn later_locals_do_not_hide_parameters_in_declaration_bounds() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer widths();
            logic [W-1:0] word;
            integer a[W];
            integer W;
            return $bits(word)*16+$size(a);
        endfunction
        function automatic integer query();
            logic [2:0] W;
            integer a[$bits(W)];
            return $size(a);
        endfunction
        localparam integer FOLDED=widths();
        logic [7:0] live, folded, block_size, queried;
        initial begin : scope
            integer b[0:W-1];
            logic W;
            live=widths(); folded=FOLDED; block_size=$size(b); queried=query();
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "block_size", "queried"]),
        ["01000100", "01000100", "00000100", "00000011"]
    );
    refused(
        "module m; parameter W=4; initial begin : scope logic W; integer a[W]; end endmodule",
        "positive integral constant",
        SystemVerilog,
    );
}

#[test]
fn local_queries_can_size_declarations_and_fixed_or_indexed_selects() {
    let src = r#"module m;
        parameter integer W=4;
        function automatic integer width(); return $bits(W); endfunction
        function automatic integer part(input logic [3:0] arg);
            // The call sees module W (32 bits) while the direct query sees
            // the local W (2 bits), so this is a descending range [33:5].
            logic [1:0] W;
            logic [$bits(W)+width()-1:5] extra;
            logic [$bits(arg)-1:0] word;
            integer a[$bits(word)];
            logic [7:0] data;
            data='1;
            return data[0+:$size(a)] + data[$bits(word)-1:0] + $bits(extra[6:5]);
        endfunction
        localparam integer FOLDED=part(0);
        logic [7:0] live, folded, first;
        initial begin : scope
            static logic [7:0] data='1, v=data[W-1:0];
            integer W;
            live=part(0); folded=FOLDED; first=v;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "first"]),
        ["00100000", "00100000", "00001111"]
    );
    refused(
        "module m; parameter integer W=1; initial begin : block integer W; logic [7:0] data; data[0+:$size(data,W)]=1; end endmodule",
        "positive constant",
        SystemVerilog,
    );
}

#[test]
fn local_typedefs_keep_the_bounds_at_the_type_definition() {
    let src = r#"module m;
        parameter integer W=4, N=2;
        typedef logic [W-1:0] word_t;
        typedef logic [$bits(N)-1:0] bits_t;
        function automatic integer f(input logic [2:0] N);
            logic [5:3] W;
            word_t word;
            bits_t bits;
            return $bits(word)*16+$bits(bits);
        endfunction
        task automatic size(output integer value);
            logic [2:0] N;
            bits_t bits[1:0];
            value=$bits(bits);
        endtask
        localparam integer FOLDED=f(0);
        logic [7:0] live, folded, task_size;
        initial begin live=f(0); folded=FOLDED; size(task_size); end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "task_size"]),
        ["01100000", "01100000", "01000000"]
    );
}

#[test]
fn routine_arguments_query_earlier_formals_in_their_own_scope() {
    let src = r#"module m;
        parameter integer W=4;
        typedef logic [W-1:0] word_t;
        function automatic integer f(input logic [5:3] W,
                                     input logic [$bits(W)-1:0] x,y,
                                     input logic [$left(x):$right(x)] z);
            return $bits(z)*16+x;
        endfunction
        function automatic integer inherited(input logic [W-1:0] W, x);
            return $bits(x);
        endfunction
        task automatic set_value(input logic [5:3] W, input word_t a,
                                 output logic [$size(W)-1:0] y);
            y=a;
        endtask
        localparam integer FOLDED=f(0,'1,0,0);
        logic [7:0] live, folded, task_value, inherited_width;
        initial begin
            live=f(0,'1,0,0); folded=FOLDED;
            inherited_width=inherited(0,0);
            set_value(0,'1,task_value);
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["live", "folded", "task_value", "inherited_width"]),
        ["00110111", "00110111", "00000111", "00000100"]
    );
    refused(
        "module m; parameter W=4; function integer f(input logic [5:3] W, input logic [W-1:0] x); return x; endfunction endmodule",
        "must be constants",
        SystemVerilog,
    );
}

#[test]
fn generated_argument_ranges_see_earlier_formals_before_outer_constants() {
    let src = r#"module m;
        logic [7:0] width, task_value, inherited_width;
        generate for(genvar W=4; W<5; W++) begin : row
            function automatic int f(input byte W, input logic [$bits(W)-1:0] b, c);
                return $bits(b)+$bits(c);
            endfunction
            function automatic int inherited(input logic [W-1:0] W, b);
                return $bits(b);
            endfunction
            task automatic set_value(input logic [6:0] W, output logic [$size(W)-1:0] y);
                y='1;
            endtask
            initial begin
                width=f(0,0,0);
                inherited_width=inherited(0,0);
                set_value(0, task_value);
            end
        end endgenerate
    endmodule"#;
    assert_eq!(
        execute(src, ["width", "task_value", "inherited_width"]),
        ["00010000", "01111111", "00000100"]
    );
    refused(
        "module m; generate if(1) begin : row localparam W=4;
         function int f(input logic [5:3] W, input logic [W-1:0] x); return x; endfunction
         end endgenerate endmodule",
        "must be constants",
        SystemVerilog,
    );
}

#[test]
fn generated_functions_cannot_run_in_required_constant_expressions() {
    refused(
        "module m; generate if(1) begin : row
             function automatic int f(); return 42; endfunction
             localparam int BAD=f();
         end endgenerate endmodule",
        "constant function cannot be declared inside a generate block",
        SystemVerilog,
    );
    let src = r#"module leaf #(parameter int ENABLE=0, SEED=7) ();
        logic [7:0] live, initialized, query, skipped;
        generate for(genvar i=2; i<3; i++) begin : row
            function automatic int f(); return 40+i; endfunction
            localparam int WIDTH=$bits(f()), CHOSEN=ENABLE?f():SEED;
            int x=f();
            initial begin
                live=f();
                initialized=x;
                query=WIDTH;
                skipped=CHOSEN;
            end
        end endgenerate
    endmodule
    module m; leaf #(.SEED(9)) u(); endmodule"#;
    assert_eq!(
        execute(src, ["u.live", "u.initialized", "u.query", "u.skipped"]),
        ["00101010", "00101010", "00100000", "00001001"]
    );
    refused(
        &src.replace(".SEED(9)", ".ENABLE(1)"),
        "constant function cannot be declared inside a generate block",
        SystemVerilog,
    );
}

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
fn generated_callers_do_not_capture_a_module_default() {
    for body in [
        "begin : outer localparam x=7; initial y=f(); end",
        "for(genvar x=0; x<1; x++) begin : outer initial y=f(); end",
        "begin : outer
            function automatic int g(input int b=7); return b; endfunction
            initial y=f();
        end",
    ] {
        let source = format!(
            "module m; localparam x=4; logic [3:0] y;
             function automatic int g(input int b=1); return b; endfunction
             function automatic int f(input int a=x, b=g()); return a+b; endfunction
             generate {body} endgenerate endmodule"
        );
        assert_eq!(execute(&source, ["y"]), ["0101"]);
    }
}

#[test]
fn a_generated_function_keeps_its_own_defaults_inside_a_nested_block() {
    let source = "module m; localparam x=4; logic [3:0] y;
        generate begin : outer
            localparam x=7;
            function automatic int f(input int a=x); return a; endfunction
            begin : inner localparam x=9; initial y=f(); end
        end endgenerate endmodule";
    assert_eq!(execute(source, ["y"]), ["0111"]);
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
    check_task_resume(src, "00000000", "00000111");
}

#[test]
fn nested_task_preserves_a_postincremented_inout_index_across_resume() {
    let src = r#"module m;
        bit [1:0][3:0] q;
        int i;
        task automatic delayed(inout logic [3:0] x);
            #2 x=x+1;
        endtask
        task automatic wrapper(inout logic [3:0] x);
            delayed(x);
        endtask
        initial begin
            i=0; q=8'h12;
            wrapper(q[i++]);
            if (i!=1) q=8'hff;
        end
    endmodule"#;
    check_task_resume(src, "00010010", "00010011");
}

fn check_task_resume(src: &str, before: &str, after: &str) {
    use rspice_veriloga::canonical_ir::digital_eval::resume;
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
    assert_eq!(signals.0[q].as_ref().unwrap().spelling(), before);
    for _ in 0..2 {
        let mut restored = Signals(signals.0.clone());
        assert_eq!(
            resume(&plan, process, pause.resume_state(), &mut restored).unwrap(),
            DigitalProcessOutcome::Finished
        );
        assert_eq!(restored.0[q].as_ref().unwrap().spelling(), after);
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

#[test]
fn package_function_returns_and_copies_out_in_formal_order() {
    let src = r#"package p;
        function automatic int change(input int delta=4, output logic [7:0] old, inout logic [7:0] value);
            old=value;
            value=value+delta;
            return value*2;
        endfunction
    endpackage
    module m;
        import p::*;
        logic [7:0] data,previous,total,overlap,second;
        initial begin
            data=3;
            total=change(.value(data),.old(previous));
            overlap=4;
            second=p::change(5,.value(overlap),.old(overlap));
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["data", "previous", "total", "overlap", "second"]),
        ["00000111", "00000011", "00001110", "00001001", "00010010"]
    );
}

#[test]
fn inout_runs_an_index_call_once_but_plain_indices_read_again_on_return() {
    let src = r#"module m;
        int i, j, probes;
        bit [1:0][3:0] called, plain, mixed, func;
        logic [3:0] count, old;
        function automatic int pick();
            probes=probes+1;
            return i;
        endfunction
        task automatic change(inout logic [3:0] x);
            i=1; x=x+1;
        endtask
        task automatic flip(inout logic x);
            i=1; x=~x;
        endtask
        function automatic logic [3:0] bump(inout logic [3:0] x);
            bump=x; i=1; x=x+1;
        endfunction
        initial begin
            i=0; probes=0; called=8'h12;
            change(called[pick()+0]);
            count=probes;
            i=0; plain=8'h12;
            change(plain[i+0]);
            i=0; j=0; mixed=0;
            flip(mixed[i][j++]);
            if (j!=1) mixed=8'hff;
            i=0; func=8'h12;
            old=bump(func[i]);
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["called", "plain", "count", "mixed", "func", "old"]),
        [
            "00010011", "00110010", "0001", "00010000", "00110010", "0010"
        ]
    );
}

#[test]
fn captured_concatenations_keep_the_state_type_of_each_selected_element() {
    let src = r#"module m;
        bit [1:0][3:0] q;
        logic [1:0][3:0] four;
        logic [0:0] b;
        logic [4:0] task_seen, func_seen, control;
        logic [2:0] i,j,k;
        task automatic take(inout logic [4:0] x);
            task_seen=x; x='0;
        endtask
        function automatic logic [4:0] sample(inout logic [4:0] x);
            sample=x; x='1;
        endfunction
        initial begin
            q=8'h31; four=8'h64; i=2; j=0; k='x; b=1;
            take({q[i++],b});
            func_seen=sample({b[j++],{q[k]}});
            control=sample({four[i++],b});
        end
    endmodule"#;
    assert_eq!(
        execute(
            src,
            [
                "task_seen",
                "func_seen",
                "control",
                "i",
                "j",
                "q",
                "four",
                "b"
            ]
        ),
        [
            "00001", "00000", "xxxx1", "100", "001", "00110001", "01100100", "1"
        ]
    );
}

#[test]
fn output_only_selectors_match_for_functions_and_tasks() {
    for call in ["result=set_func", "set_task"] {
        let src = format!(
            r#"module m;
            int i, probes;
            bit [1:0][3:0] plain, called, stepped;
            logic [3:0] count;
            logic result;
            function automatic int pick();
                probes=probes+1;
                return i;
            endfunction
            function automatic logic set_func(output logic [3:0] x);
                i=1; x=3; return 1;
            endfunction
            task automatic set_task(output logic [3:0] x);
                i=1; x=3;
            endtask
            initial begin
                probes=0; i=0; plain=8'h12; {call}(plain[i]);
                i=0; called=8'h12; {call}(called[pick()]);
                i=0; stepped=8'h12; {call}(stepped[i++]);
                count=probes+i;
            end
        endmodule"#
        );
        assert_eq!(
            execute(&src, ["plain", "called", "stepped", "count"]),
            ["00110010", "00010011", "00010011", "0010"],
            "{call}"
        );
    }
}

#[test]
fn function_targets_capture_each_index_once_before_the_call() {
    let src = r#"module m;
        int i,probes;
        logic [7:0] q,count,returned;
        function automatic int pick();
            probes=probes+1;
            return i;
        endfunction
        function automatic int change(output logic a, inout logic b);
            i=6;
            a=1;
            b=~b;
            return 6;
        endfunction
        initial begin
            i=1; probes=0; q=0;
            returned=change(.b(q[pick()+1]),.a(q[pick()]));
            count=probes;
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["q", "count", "returned"]),
        ["00000110", "00000010", "00000110"]
    );
}

#[test]
fn output_copies_convert_signed_real_and_two_state_targets() {
    let src = r#"module m;
        logic [15:0] wide;
        logic [7:0] rounded,returned;
        bit [3:0] bits;
        function automatic int fill(output byte n, output real r, output logic [3:0] q);
            n=-2; r=2.5; q=4'b1xz1;
            return 7;
        endfunction
        initial returned=fill(.q(bits),.r(rounded),.n(wide));
    endmodule"#;
    assert_eq!(
        execute(src, ["wide", "rounded", "bits", "returned"]),
        ["1111111111111110", "00000011", "1001", "00000111"]
    );
}

#[test]
fn nested_function_calls_cannot_clobber_enclosing_outputs() {
    let src = r#"module m;
        logic [7:0] a,b,c;
        function automatic int inner(output logic [7:0] x);
            x=11;
            return 2;
        endfunction
        function automatic int outer(output logic [7:0] p,output logic [7:0] q);
            p=inner(q);
            return p+q;
        endfunction
        initial c=outer(a,b)+1;
    endmodule"#;
    assert_eq!(
        execute(src, ["a", "b", "c"]),
        ["00000010", "00001011", "00001110"]
    );
}

#[test]
fn task_target_function_cannot_overwrite_the_second_task_output() {
    let src = r#"module m;
        logic [7:0] a,b,marker;
        function automatic int idx(output logic [7:0] effect);
            effect=11;
            return 2;
        endfunction
        task automatic pair(output logic first, output logic [7:0] second);
            first=1;
            second=9;
        endtask
        initial begin
            a=0;
            pair(.second(b),.first(a[idx(marker)]));
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["a", "b", "marker"]),
        ["00000100", "00001001", "00001011"]
    );
}

#[test]
fn wide_automatic_function_outputs_survive_nested_calls_and_a_later_iteration() {
    let src = r#"module m;
        logic [128:0] a,b;
        logic [7:0] result;
        function automatic int set_bits(input int i, output logic [128:0] out, inout logic [128:0] acc);
            out='0;
            out[i]=1;
            acc=acc|out;
            return i;
        endfunction
        initial begin
            b='0;
            result=set_bits(64,a,b);
            result=set_bits(128,a,b);
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["a", "b", "result"]),
        [
            format!("1{}", "0".repeat(128)),
            format!("1{}1{}", "0".repeat(63), "0".repeat(64)),
            "10000000".into()
        ]
    );
}

#[test]
fn void_functions_run_synchronously_with_copy_out_and_no_result_storage() {
    let source = r#"module m;
    logic [3:0] x, before_call, after_call, returned, copied;
    function void empty_fn; endfunction : empty_fn
    function void write_result(output logic [3:0] dest);
        dest=4'ha;
    endfunction
    function automatic void increment(inout logic [3:0] d, input logic early);
        d=d+1;
        if (early) return;
        d=d+2;
    endfunction
    function automatic logic [3:0] next(input logic [3:0] v);
        increment(v,1'b0);
        return v;
    endfunction
    initial begin
        x=4;
        before_call=x;
        empty_fn();
        increment(x,1'b1);
        after_call=x;
        returned=next(x);
        write_result(copied);
    end
endmodule"#;
    assert_eq!(
        execute(source, ["before_call", "after_call", "returned", "copied"]),
        ["0100", "0101", "1000", "1010"]
    );
    let plan = VerilogACompiler::default()
        .prepare_testbench_roots(&[("call.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|u| u.compile(Some("m")))
        .unwrap()
        .digital;
    let decoded: rspice_veriloga::canonical_ir::digital::CanonicalDigitalPlan =
        serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.routines.len(), 4);
    assert_eq!(
        decoded
            .routines
            .iter()
            .filter(|r| r.result.is_none())
            .count(),
        3
    );
}

#[test]
fn void_functions_remain_subject_to_function_restrictions() {
    for (body, call, diagnostic) in [
        ("", "x=f();", "void function"),
        ("return 1;", "f();", "void function"),
        ("wait(x);", "f();", "wait"),
        ("#1 x=1;", "f();", "timing"),
        ("t();", "f();", "task enable"),
        ("", "f(x);", "takes 0 argument"),
    ] {
        refused(
            &format!(
                "module m; logic x; task t; endtask
            function void f(); {body} endfunction initial {call} endmodule"
            ),
            diagnostic,
            SystemVerilog,
        );
    }
    refused(
        "module m; function automatic void f(); endfunction localparam int N=f(); endmodule",
        "void function",
        SystemVerilog,
    );
    refused(
        "module m; function void f; endfunction initial f(); endmodule",
        "",
        rspice_veriloga::ast::SourceLanguage::Verilog2005,
    );
}

#[test]
fn function_output_calls_reject_invalid_targets_and_read_only_contexts() {
    let decl = "function automatic int f(output int x); x=4; return 3; endfunction";
    for body in [
        "initial q=f(1);",
        "initial q=f(q+1);",
        "localparam int K=f(q); initial q=K;",
        "initial $monitor(f(q));",
        "initial @(f(q)) q=1;",
        "wire [31:0] y=f(q);",
    ] {
        refused(
            &format!("module m; int q; {decl} {body} endmodule"),
            "",
            SystemVerilog,
        );
    }
    refused(
        "module m; function integer f(output integer a); a=1; f=0; endfunction integer q; initial q=f(q); endmodule",
        "",
        rspice_veriloga::ast::SourceLanguage::Verilog2005,
    );
}

#[test]
fn type_arguments_control_live_casts_sign_extension_and_xz() {
    let source = "module leaf #(parameter type T=logic, parameter T RESET='1)();
        typedef T local_t;
        T data;
        local_t v;
        logic [8:0] width;
        logic [15:0] extended;
        initial begin
            data=RESET;
            v=local_t'(8'b1xz0_0101);
            width=$bits(local_t);
            extended=data;
        end
    endmodule
    module m;
        leaf #(.T(byte),.RESET(-3)) u();
    endmodule";
    for (ty, expected_bits, expected_extension) in [
        ("byte", "10000101", "1111111111111101"),
        ("bit [0:7]", "10000101", "0000000011111101"),
        ("logic [7:0]", "1xz00101", "0000000011111101"),
        ("logic signed [7:0]", "1xz00101", "1111111111111101"),
    ] {
        let src = source.replace("byte", ty);
        assert_eq!(
            execute(&src, ["u.data", "u.v", "u.width", "u.extended"]),
            ["11111101", expected_bits, "000001000", expected_extension],
            "{ty}"
        );
    }
}
