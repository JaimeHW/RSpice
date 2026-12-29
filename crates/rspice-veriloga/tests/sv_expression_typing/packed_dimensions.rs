//! Exercise declared axis order directly, independently of storage flattening.
use super::*;

#[test]
fn specialization_recomputes_each_stride_and_declared_axis() {
    let source = r#"module leaf #(parameter int W=2) ();
        logic [1:0][2:3][W-1:0] words;
        logic [3:0] checks;
        initial begin
            words='0; words[1][3]='1;
            checks={$bits(words)==4*W,$size(words,3)==W,
                $bits(words[1])==2*W,$right(words[1])==3};
        end
    endmodule
    module m; leaf #(.W(5)) u(); endmodule"#;
    assert_eq!(
        execute(source, ["u.words", "u.checks"]),
        ["00000111110000000000", "1111"]
    );
}

#[test]
fn packed_axis_diagnostics_cover_direction_rank_limits_and_bad_query_indices() {
    for statement in [
        "initial data[0][3:2]='1;",
        "initial data[0][2][0:1]='1;",
        "initial data[0][2][1][1]=0;",
        "initial data[0][2][0+:0]='1;",
        "initial data[0][2][0+:2147483647]='1;",
        "initial data=$left(data[missing]);",
        "initial data=$bits(data[missing]);",
        "logic [1:0][7:0][2147483647:0] huge;",
        "localparam logic [65536:0][65536:0] huge='0;",
        "localparam int [3:0] illegal='0;",
        "typedef logic [3:0] T[2]; T[1:0] bad;",
        "nettype logic [3:0] bus; bus[1:0] bad;",
        "initial begin missing_t [1:0] v; end",
        "initial begin T [1:0] v; end typedef logic [3:0] T;",
        "typedef logic [3:0] T[2]; initial begin T [1:0] v; end",
        "typedef logic [1:0] T; T[65536:0][65536:0] bad;",
        "localparam [1:0][3:0] short_table='{8'h12};",
        "localparam logic [3:0] P[2]=data[0][2][1] ? '{1,2} : '{2,3};",
        "localparam logic [3:0] P[2]=1 ? '{1,2} : 8'h23;",
        "localparam bit [3:0] P[2]='{1,2};localparam logic [3:0] Q[2]=0 ? P : '{2,3};",
        "localparam logic [1:0] P[4]='{1,2,3,0};localparam logic [3:0] Q[2]=0 ? P : '{2,3};",
        "logic [1:0][3:0] x; initial x='{3{1}};",
        "logic [7:0] v; initial v='{1,0};",
        "initial begin logic [3:0] v; v='{3{1,0}}; end",
        "if (1) begin : row logic [3:0] v='{1,0}; end",
        "logic scalar; initial scalar='{1};",
        "initial begin logic scalar; scalar='{1}; end",
        "initial begin logic [0:0] x; x[0]='{1}; end",
        "initial begin logic a[0:0]; a[0]='{1}; end",
        "if (1) begin : row localparam bit scalar='{1}; end",
        "if (1) begin : row logic scalar='{1}; end",
        "function logic f(); return '{1}; endfunction initial data=f();",
        "function int f(input logic x); return x; endfunction initial data=f('{1});",
        "initial begin real x; x='{default:1}; end",
        "initial begin real x; x='{1}; end",
        "initial data=$bits('{default:1});",
        "initial data=$size({'{1}});",
        "function int f(input logic [1:0] x); return x; endfunction initial data=$bits(f('{1}));",
        "initial begin logic [1:0] v; v='{1,0,1}; end",
        "initial begin logic [1:0][3:0] v; v='{1,2,3}; end",
        "initial begin logic [1:0][3:0] v; data=$size(v[missing]); end",
        "initial begin logic [1:0][3:0] v; v[0][1:2]=0; end",
        "initial begin logic [1:0][65536:0][65536:0] v; end",
        "function automatic logic [3:0] f(input logic a); return '{1,1}; endfunction",
        "if (1) begin:g logic [3:0] v; initial v='{1,1}; end",
        "logic [0:1][1:0][3:0] v; initial v='{default:'{1,0}};",
        "localparam logic scalar='{1};",
        "logic [7:0] v; initial v[0]='{default:1};",
        "initial data='{'{1},'{2,3}};",
        "initial data='{default:1,default:2};",
    ] {
        let source = format!("module m; logic [1:0][2:3][7:0] data; {statement} endmodule");
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{statement}");
    }
}

#[test]
fn signed_axes_keep_direction_shape_and_cross_word_slices() {
    let source = r#"module m #(parameter int WIDTH=9);
        logic [1:0][2:4][-3:-1][WIDTH-1:0] matrix;
        localparam BITS=$bits(matrix[1][3]);
        logic [17:0] fixed, up, down;
        logic [7:0] facts;
        integer plane, row, col;
        initial begin
            plane=1; row=3; col=-3;
            matrix='0;
            matrix[1][3][-3:-2]=18'b1xz001001_1100101z0;
            fixed=matrix[1][3][-3:-2];
            up=matrix[1][3][col+:2];
            down=matrix[1][3][-2-:2];
            matrix[plane][row][col][8]^=1;
            facts={
              $bits(matrix)==162,BITS==27,$dimensions(matrix[1])==3,
              $left(matrix[plane])==2,$right(matrix[1],1)==4,
              $left(matrix[1][3])==-3,$increment(matrix[1][3])==-1,
              $size(matrix[plane][row][col])==WIDTH
            };
        end
    endmodule"#;
    let [fixed, up, down, facts, matrix] =
        execute(source, ["fixed", "up", "down", "facts", "matrix"]);
    assert_eq!(fixed, "1xz0010011100101z0");
    assert_eq!(up, fixed);
    assert_eq!(down, fixed);
    assert_eq!(facts, "11111111");
    // The selected rows occupy bit positions 134 through 117.
    assert_eq!(
        matrix,
        format!("{}0xz0010011100101z0{}", "0".repeat(27), "0".repeat(117))
    );
}

#[test]
fn dynamic_coordinates_shadow_module_constants_in_reads_and_writes() {
    let source = r#"module m;
        localparam i=1;
        logic [1:0][3:0] data;
        logic [7:0] copies;
        logic [3:0] called;
        function automatic logic [3:0] row(input int i);
            return data[i+0];
        endfunction
        initial begin
            data=0;
            foreach (data[i]) data[i]=i+1;
            copies=0;
            for (int i=0; i<2; i++) copies=(copies<<4)|data[i];
            called=row(0);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["data", "copies", "called"]),
        ["00100001", "00010010", "0001"]
    );
}

#[test]
fn two_state_row_updates_and_routine_arguments_keep_the_selected_storage() {
    let source = r#"module m;
        bit [1:0][3:0] data;
        logic [3:0] old, next, invalid, copied;
        integer i;
        task automatic transfer(output logic [3:0] dst, inout logic [3:0] src);
            dst=src; src=src+1;
        endtask
        function automatic logic [3:0] sample(inout logic [3:0] src);
            sample=src; src=1;
        endfunction
        initial begin
            data=8'h23; i=0;
            old=data[i++]++;
            next=++data[i];
            transfer(data[1], data[0]);
            i=2;
            invalid=data[i]++;
            copied=sample(data[i]);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["data", "old", "next", "invalid", "copied"]),
        ["01000101", "0011", "0011", "0000", "0000"]
    );
}

#[test]
fn two_state_rows_keep_their_width_and_invalid_elements_read_zero() {
    let src = r#"module m;
        bit [1:0][3:0] x;
        integer index;
        logic [3:0] valid, invalid, unknown, slice;
        initial begin
            x=8'hac;
            index=1; valid=x[index];
            index=2; invalid=x[index]; slice=x[index+:1];
            index='x; unknown=x[index];
        end
    endmodule"#;
    assert_eq!(
        execute(src, ["valid", "invalid", "unknown", "slice"]),
        ["1010", "0000", "0000", "xxxx"]
    );
}

#[test]
fn invalid_signed_coordinates_never_alias_a_neighboring_row() {
    let source = r#"module m;
        logic [0:1][-1:1][1:0] v;
        bit [0:1][-1:1][1:0] b;
        logic signed [2:0] row;
        integer calls;
        logic [3:0] results;
        function automatic int plane(); calls=calls+1; return 0; endfunction
        initial begin
            v='0; b='1; calls=0; results=0;
            row=1; v[plane()][row][0]^=1;
            results[3]=v[plane()][row][0];
            row=2; v[plane()][row][1]=1;
            results[2]=v[0][row][1];
            row='x; v[plane()][row]=2'b11;
            results[1]=v[1][row][0];
            results[0]=b[1][row][0];
        end
    endmodule"#;
    let [v, results, calls] = execute(source, ["v", "results", "calls"]);
    assert_eq!(v, "000001000000");
    assert_eq!(results, "1xx0");
    assert_eq!(calls, format!("{:032b}", 4));
}

#[test]
fn packed_rows_coexist_with_multiple_unpacked_dimensions() {
    let source = r#"module m;
        logic [0:2][7:4] mem[1:0][2:3];
        int i,j,r,c;
        logic [11:0] first, other;
        logic [3:0] word;
        logic [4:0] facts;
        initial begin
            i=1; j=2; r=1; c=4;
            mem[1][2]='0; mem[0][3]='1;
            mem[i][j][r]=4'b01zx;
            mem[i][j][r][c]=1;
            first=mem[1][2]; other=mem[0][3]; word=mem[i][j][r];
            facts={$unpacked_dimensions(mem)==2,$dimensions(mem)==4,
                $bits(mem)==48,$left(mem,3)==0,$right(mem[i][j][r])==4};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["first", "other", "word", "facts"]),
        ["000001z10000", "111111111111", "01z1", "11111"]
    );
}

#[test]
fn runtime_row_and_slice_bases_are_independent_and_evaluated_once() {
    let source = r#"module m;
        logic [1:0][0:3][6:0] data;
        int rows, columns;
        integer row, col;
        logic [3:0] low, high, bad;
        function automatic int pick_row(); rows=rows+1; return 2; endfunction
        function automatic int pick_col(); columns=columns+1; return -1; endfunction
        initial begin
            data='0; rows=0; columns=0;
            data[1][pick_row()][pick_col()+:4]=4'b1011;
            low=data[1][pick_row()][pick_col()+:4];
            data[1][pick_row()][pick_col()+:4]^=4'b1111;
            row=2; col=8; data[1][row][col-:4]=4'b1110;
            high=data[1][row][col-:4];
            row='x; data[1][row][2+:4]='1;
            row=4; col=0; data[1][row][col+:4]='1;
            bad=data[1][row][col+:4];
        end
    endmodule"#;
    let [data, low, high, bad, rows, columns] =
        execute(source, ["data", "low", "high", "bad", "rows", "columns"]);
    assert_eq!(low, "101x");
    assert_eq!(high, "xx10");
    assert_eq!(bad, "xxxx");
    assert_eq!(data, format!("{}1000010{}", "0".repeat(14), "0".repeat(35)));
    assert_eq!(rows, format!("{:032b}", 3));
    assert_eq!(columns, rows);
}

#[test]
fn unaligned_indexed_reads_copy_both_planes_and_clip_to_the_selected_row() {
    let source = r#"module m;
        logic [1:0][-40:40] data;
        logic [66:0] up, down;
        logic [7:0] clipped;
        integer row, i;
        initial begin
            data='1;
            data[1]={8'b0,{16{4'b1xz0}},3'b10z,6'b0};
            row=1; i=-32;
            up=data[row][i+:67];
            down=data[row][i+66-:67];
            i=37; clipped=data[row][i+:8];
        end
    endmodule"#;
    let [up, down, clipped] = execute(source, ["up", "down", "clipped"]);
    assert_eq!(up, format!("{}10z", "1xz0".repeat(16)));
    assert_eq!(down, up);
    assert_eq!(clipped, "0000xxxx");
}

#[test]
fn a_slice_crossing_an_inner_bound_keeps_its_bit_alignment() {
    let source = r#"module m;
        logic [1:0][0:3][6:0] data;
        int j;
        logic [3:0] low, high;
        initial begin
            data='0;
            j=-1; data[1][2][j+:4]=4'b1011;
            low=data[1][2][j+:4];
            j=8; data[1][2][j-:4]=4'b1110;
            high=data[1][2][j-:4];
        end
    endmodule"#;
    let [data, low, high] = execute(source, ["data", "low", "high"]);
    assert_eq!(low, "101x");
    assert_eq!(high, "xx10");
    assert_eq!(data, format!("{}1000101{}", "0".repeat(14), "0".repeat(35)));
}

#[test]
fn packed_parameters_use_the_specialized_outer_bound_exactly_once() {
    for (rows, value, first) in [(1, "4'h6", "0110"), (3, "12'ha73", "1010")] {
        let source = format!(
            r#"module leaf #(
            parameter int N=2,
            parameter logic [N-1:0][3:0] TABLE='1,
            parameter int ROWS=$size(TABLE,1)) ();
            logic [3:0] first;
            logic [4:0] facts;
            initial begin
                first=TABLE[N-1];
                facts={{$bits(TABLE)==4*N, ROWS==N, $size(TABLE,2)==4,
                       $left(TABLE)==N-1, $bits(TABLE[0])==4}};
            end
        endmodule
        module m; leaf #(.N({rows}),.TABLE({value})) u(); endmodule"#
        );
        assert_eq!(execute(&source, ["u.first", "u.facts"]), [first, "11111"]);
    }
}

#[test]
fn generation_and_later_dimensions_see_the_same_parameter_rows_as_execution() {
    let source = r#"module m;
        localparam logic [1:0][7:0] P=16'h0408;
        localparam int N=P[1];
        localparam [N-1:0][P[0]-1:0] MASK='1;
        logic [P[1]-1:0][P[0]-1:0] data;
        logic [4:0] facts;
        if ($bits(P)==16 && P[1]==4 && $size(P,2)==8)
            initial facts={N==4,$bits(MASK)==32,$bits(data)==32,
                        $size(MASK)==4,$size(MASK,2)==8};
        else initial facts='0;
    endmodule"#;
    assert_eq!(execute(source, ["facts"]), ["11111"]);
}

#[test]
fn parameter_row_indices_respect_direction_and_state_and_do_not_capture_locals() {
    let source = r#"module m;
        localparam logic [0:2][4:1] A=12'h1bz, B=12'h3x7;
        localparam bit [0:2][4:1] C=12'h1xz;
        logic [3:0] first, last, selected, missing, zero;
        logic [2:0] facts;
        integer i;
        initial begin
            i=1;
            first=A[0]; selected=B[i]; last=A[i+1]; missing=A[3]; zero=C[i];
            begin
                logic [3:0] A;
                A=4'b0100;
                facts={A[2],$dimensions(A)==1,$bits(A)==4};
            end
        end
    endmodule"#;
    assert_eq!(
        execute(
            source,
            ["first", "selected", "last", "missing", "zero", "facts"]
        ),
        ["0001", "xxxx", "zzzz", "xxxx", "0000", "111"]
    );
}

#[test]
fn generated_names_hide_outer_parameter_dimensions_during_queries() {
    let source = r#"module m;
        localparam [1:0][3:0] P=8'h34;
        logic [2:0] facts;
        if ($dimensions(P)==2 && $bits(P)==8) begin : g
            localparam [1:0] P=2;
            initial facts={$dimensions(P)==1, $bits(P)==2, P[1]};
        end else initial facts=0;
    endmodule"#;
    assert_eq!(execute(source, ["facts"]), ["111"]);
}

#[test]
fn packed_patterns_convert_each_row_in_its_assignment_context() {
    let source = r#"module m;
        localparam logic [0:1][3:0] P='{1,5};
        localparam logic [0:1][3:0] K='{P[1],P[0]};
        logic [0:1][3:0] a, b, c, d, e, f;
        logic [7:0] con;
        logic signed [1:0] s;
        if (P[0]==1 && P[1]==5) initial begin
            s=-2; a='{s,s+1}; b='{2'h3,6'h15}; c='{1'b1+1'b1,'1};
            d='{1.5,-2.5}; e=K; f='{2{4'b1z0x}};
            con={2'h3,6'h15};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b", "c", "d", "e", "f", "con"]),
        [
            "11101111", "00110101", "00101111", "00101101", "01010001", "1z0x1z0x", "11010101"
        ]
    );
}

#[test]
fn nested_patterns_and_slices_follow_their_destination_axes() {
    let source = r#"module m;
        localparam logic [1:0][1:0][1:0] D='{default:1};
        localparam logic [1:0][1:0][1:0] E='{'{1,2},'{2,3}};
        logic [2:0][3:0] v;
        logic [7:0] a,b;
        bit [1:0][3:0] clean;
        initial begin
            a=D; b=E;
            v='x; v[2:1]='{3,5}; v[0]='{1,1,0,0};
            clean='{default:4'b1x0z};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b", "v", "clean"]),
        ["01010101", "01101011", "001101011100", "10001000"]
    );
}

#[test]
fn an_override_uses_child_row_widths_and_parent_values() {
    for (value, expected) in [
        ("'{value+1,1'b1+1'b1}", "001000000010"),
        ("'{default:1}", "000001000001"),
        ("'{COUNT{value}}", "000111000111"),
        ("1 ? '{'1,'0} : '{3,4}", "111111000000"),
    ] {
        let source = format!(
            r#"module leaf #(parameter int W=2, parameter logic [0:1][W-1:0] P='0)();
            logic [2*W-1:0] result;
            initial result=P;
        endmodule
        module m;
            localparam int W=6,COUNT=2;
            localparam logic [3:0] value=7;
            leaf #(.P({value}),.W(W)) u();
        endmodule"#
        );
        assert_eq!(execute(&source, ["u.result"]), [expected]);
    }
}

#[test]
fn repeated_pattern_elements_run_individually_but_concatenation_evaluates_once() {
    let source = r#"module m;
        logic [1:0][3:0] v;
        logic [15:0] copies,fill,concat;
        integer i;
        initial begin
            i=0; v='{2{i++}}; copies={i[7:0],v};
            i=0; v='{default:i++}; fill={i[7:0],v};
            i=0; v={2{4'(i++)}}; concat={i[7:0],v};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["copies", "fill", "concat"]),
        ["0000001000000001", "0000001000000001", "0000000100000000"]
    );
}

#[test]
fn generated_vectors_and_procedural_locals_size_each_pattern_bit() {
    let source = r#"module m;
        logic [7:0] both, repeated, selected, result;
        generate for(genvar g=4; g<5; g++) begin: row
            logic [g-1:0] data='{1,0,1,1};
            function automatic int f();
                logic [g-1:0] v='{g/2{1,0}};
                int g=2;
                return v;
            endfunction
            initial begin
                logic [g-1:0] x;
                int i;
                x='{1,0,1,1};
                both={x,data};
                i=0;
                x='{$bits(x){i++}};
                repeated={i[3:0],x};
                x=0;
                x[2:1]='{1,0};
                selected=x;
                result=f();
            end
        end endgenerate
    endmodule"#;
    assert_eq!(
        execute(source, ["both", "repeated", "selected", "result"]),
        ["10111011", "01000101", "00000100", "00001010"]
    );
}

#[test]
fn one_bit_packed_patterns_are_distinct_from_scalar_assignments() {
    let source = r#"module m;
        logic [3:0] result;
        generate if (1) begin : row
            localparam bit [0:0] P='{1};
            function automatic logic [0:0] f(input logic [0:0] v);
                return v ? '{1} : '{0};
            endfunction
            initial begin
                logic [0:0] a[0:1];
                a='{'{1},'{1}};
                a[1][0:0]='{0};
                result={P,f('{1}),a[0],a[1]};
            end
        end endgenerate
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1110"]);
}

#[test]
fn generated_and_local_defaults_use_the_destination_axis() {
    let source = r#"module m;
        logic [7:0] result;
        generate for (genvar g=4; g<5; g++) begin : row
            function automatic logic [g-1:0] f(input logic [g-1:0] v);
                return v ? '{default:1} : '{default:0};
            endfunction
            initial begin
                logic [g-1:0] x;
                x='{default:1};
                x[2:2]='{default:0};
                if ($bits(f('{default:1}))==g)
                    result={f('{default:1}),x};
            end
        end endgenerate
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111011"]);
}

#[test]
fn unpacked_patterns_preserve_their_shape_and_size_each_packed_word() {
    let source = r#"module m;
        logic [0:1][3:0] a[0:1]='{'{1,5},'{3,4}};
        logic [1:0][3:0] b[1:0], c[0:1];
        logic [15:0] x, y, z;
        initial begin
            b='{'{1,5},'{3,4}};
            c='{2{'{1,5}}};
            x={a[0],a[1]}; y={b[1],b[0]}; z={c[0],c[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["x", "y", "z"]),
        ["0001010100110100", "0001010100110100", "0001010100010101"]
    );
}

#[test]
fn vector_patterns_leave_authored_ranges_queries_and_slices_intact() {
    let source = r#"module m;
        localparam logic [1:8] P='{1,0,1,0,1,1,0,0};
        localparam logic [0:0] single='{1};
        logic [1:8] a,b;
        logic [7:0] c[0:1];
        logic [15:0] words;
        logic [31:0] bounds;
        initial begin
            a=P; b=0;
            b[3:5]='{1,0,1}; b[6+:3]='{3{single}};
            bounds={8'($left(a)),8'($right(a)),8'($size(P)),a};
            c='{'{1,0,1,0,1,1,0,0},'{4{0,1}}};
            words={c[0],c[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["bounds", "b", "words"]),
        [
            "00000001000010000000100010101100",
            "00101111",
            "1010110001010101"
        ]
    );
}

#[test]
fn vector_override_is_sized_without_a_pattern_or_generate_in_the_child() {
    let source = r#"module leaf #(parameter int W=2, parameter logic [W-1:0] V=0)();
        logic [W-1:0] result;
        initial result=V;
    endmodule
    module m;
        localparam int W=8;
        leaf #(.V('{W/2{1,0}}),.W(W)) u();
    endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["10101010"]);
}

#[test]
fn named_and_builtin_casts_are_sized_before_generate_selection() {
    let source = r#"package cfg;
        typedef logic [3:0] nib;
    endpackage
    module m;
        typedef logic [0:1][3:0] table_t;
        localparam table_t TABLE=table_t'{1,5};
        localparam logic [3:0] P=cfg::nib'('{1,0,1,1});
        localparam logic [3:0] FILL=int'('{default:1});
        logic [7:0] result;
        if (P==11 && TABLE[0]==1 && TABLE[1]==5 && FILL==15 && cfg::nib'{1,0,0,1}==9)
            initial result={P,FILL};
        else initial result='0;
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["10111111"]);
    let plain = r#"module m;
        typedef logic [3:0] nib;
        logic result;
        if (nib'(21)==5) initial result=1;
        else initial result=0;
    endmodule"#;
    assert_eq!(execute(plain, ["result"]), ["1"]);
    for bad in ["nib", "nib'(nib)", "nib'(result)"] {
        let source = plain.replace("nib'(21)", bad);
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn named_vector_patterns_wait_for_typedef_binding() {
    let source = r#"package p; typedef logic [0:7] byte_t; endpackage
    module m;
        p::byte_t v;
        byte b;
        logic [7:0] a;
        initial begin
            v='{1,0,1,0,1,1,0,0};
            b='{default:1}; a=v;
        end
    endmodule"#;
    assert_eq!(execute(source, ["a", "b"]), ["10101100", "11111111"]);
}

#[test]
fn imported_constants_size_vector_patterns_in_parameters_and_variables() {
    let source = r#"package config_pkg; parameter W=4; endpackage
    module m;
        import config_pkg::*;
        localparam logic [W-1:0] P='{1,0,1,1};
        logic [0:W-1] v;
        logic [7:0] result;
        initial begin
            v='{W/2{1,0}}; result={P,v};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["10111010"]);
}

#[test]
fn nested_defaults_use_the_innermost_vector_even_with_three_axes() {
    let source = r#"module m;
        localparam logic [0:1][1:0][3:0] P='{default:'{1,0,1,1}};
        logic [15:0] a;
        logic [0:1][3:0][1:0] b;
        initial begin a=P; b='{default:'{1,0}}; end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b"]),
        ["1011101110111011", "1010101010101010"]
    );
}

#[test]
fn alias_parameters_and_their_rows_are_sized_before_generate() {
    let source = r#"package p;
        typedef logic [3:0] nib;
    endpackage
    module m;
        localparam p::nib V='{1,0,1,1};
        localparam p::nib [0:1] A='{1,5};
        localparam p::nib [0:1] B='{A[1],A[0]};
        logic [7:0] a,b,c,d,e;
        if (V==11 && A==21 && A[0]==1 && A[1]==5) initial begin
            a={V,V}; b=A; c=B;
            d={A[0][2:1],A[1][3:2],A[0]};
            e={4'($size(A)),4'($bits(A))};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b", "c", "d", "e"]),
        ["10111011", "00010101", "01010001", "00010001", "00101000"]
    );
}

#[test]
fn alias_row_overrides_see_the_specialized_length() {
    let source = r#"package p; typedef logic [3:0] nib; endpackage
    module leaf #(parameter W=2, parameter p::nib [0:W-1] V=0)();
        logic[4*W-1:0] result;
        initial result=V;
    endmodule
    module m; leaf #(.V('{1,5,4}), .W(3)) u(); endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["000101010100"]);
}

#[test]
fn scoped_assignments_restore_the_outer_vector_after_shadowing() {
    let source = r#"module m;
        logic [3:0] v;
        logic [7:0] result;
        initial begin
            logic [1:0] lo;
            v='{1,0,1,0};
            begin
                logic [1:0] v;
                v='{0,1}; lo=v;
            end
            v='{1,0,1,1};
            result={v,lo,lo};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["10110101"]);
}

#[test]
fn block_initializers_and_integer_values_use_the_declared_width() {
    let source = r#"module m;
        integer top='{default:1};
        logic [15:0] result;
        initial begin
            logic [3:0] a='{1,0,1,0};
            logic [0:3] pair [0:1];
            integer local_i;
            pair='{'{1,0,0,1},'{default:1}};
            local_i='{default:1};
            result={a,pair[0],pair[1],local_i[31:30],top[2:1]};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1010100111111111"]);
}

#[test]
fn a_block_pattern_waits_for_the_active_parameter_width() {
    let source = r#"module leaf #(parameter W=4) ();
        logic [7:0] result;
        initial begin
            logic [W-1:0] v;
            v='{W{1}}; result=v;
        end
    endmodule
    module m; leaf #(.W(6)) u(); endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["00111111"]);
}

#[test]
fn functions_size_arguments_locals_results_and_return_expressions() {
    let source = r#"module m;
        logic [11:0] result;
        function automatic logic [7:0] f(input logic [3:0] a);
            logic [3:0] v;
            v='{1,0,1,0}; a='{1,1,0,0};
            return '{a[3],a[2],a[1],a[0],v[3],v[2],v[1],v[0]};
        endfunction
        function automatic logic [3:0] h(input logic a);
            h='{1,0,a,1};
        endfunction
        initial result={f(4'h3),h(1)};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["110010101011"]);
}

#[test]
fn imported_function_patterns_select_the_same_branch_at_elaboration_and_runtime() {
    let source = r#"package p;
        function automatic logic [3:0] f(input logic a);
            return '{1,0,a,0};
        endfunction
    endpackage
    module m;
        import p::*;
        localparam logic [3:0] P=f(1);
        logic [7:0] result;
        if (P==10) begin:g
            initial result={P,f(0)};
        end else begin:bad
            initial result=0;
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["10101000"]);
}

#[test]
fn generated_vectors_bind_hierarchical_targets_and_inner_ranges() {
    let source = r#"package config_pkg; parameter W=4; endpackage
    module m;
        import config_pkg::*;
        logic [15:0] result;
        if (1) begin:g
            logic [W-1:0] a, b;
            logic [1:0][W-1:0] v;
        end
        initial begin
            g.b='{1,1,1,0};
            g.v='{'{1,0,0,0},'{1,1,0,1}};
            result={g.b,g.v[0],g.v[1],4'($size(g.v,2))};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1110110110000100"]);
}

#[test]
fn generated_constants_are_sized_before_nested_branch_selection() {
    let source = r#"module m;
        logic [7:0] result;
        for (genvar i=0; i<1; i++) begin:g
            localparam W=4+i;
            localparam [i+1:0][W-1:0] T='{'{1,0,1,1},'{0,1,0,0}};
            if (T[1]==11) begin:good
                initial result={T[0],T[1]};
            end else begin:bad
                initial result=0;
            end
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["01001011"]);
}

#[test]
fn generated_parameter_queries_and_external_reads_keep_their_axes() {
    let source = r#"package p; typedef logic [1:0][3:0] word_t; endpackage
    module m;
        import p::*;
        logic [15:0] result;
        for (genvar i=0;i<2;i++) begin:g
            localparam word_t T='{4'ha,4'(i+1)};
            localparam W=$size(T,2);
        end
        initial result={g[0].T[0],g[1].T[1],4'(g[0].W),4'($size(g[1].T,1))};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["0001101001000010"]);
}

#[test]
fn a_constant_function_can_supply_a_later_routines_pattern_width() {
    let source = r#"module m;
        logic [7:0] result;
        function automatic logic [3:0] width(input logic a);
            return '{0,1,1,a};
        endfunction
        localparam W=width(1);
        function automatic logic [W-1:0] value(input logic a);
            return '{7{a}};
        endfunction
        initial result=value(1);
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["01111111"]);
}

#[test]
fn unpacked_defaults_follow_specialized_extents_and_packed_element_types() {
    let source = r#"module leaf #(parameter int D=1)();
        logic [0:1][3:0] rows[D];
        bit [3:0] bits[2:1][-3:-2];
        logic [15:0] packed_rows, words;
        initial begin
            rows='{default:'{1,0,0,1}};
            packed_rows={rows[0],rows[D-1]};
            bits='{'{default:4'bx1z1},'{default:4'ha}};
            words={bits[2][-3],bits[2][-2],bits[1][-3],bits[1][-2]};
        end
    endmodule
    module m; leaf #(.D(4)) u(); endmodule"#;
    assert_eq!(
        execute(source, ["u.packed_rows", "u.words"]),
        ["1001100110011001", "0101010110101010"]
    );
}

#[test]
fn unpacked_defaults_evaluate_once_per_element_in_declaration_order() {
    let source = r#"module m;
        logic [11:0] result;
        initial begin
            int i;
            logic [3:0] words[2:1];
            i=5;
            words='{default:i++};
            result={words[2],words[1],i[3:0]};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["010101100111"]);
}

#[test]
fn conditional_arrays_evaluate_the_predicate_once_and_only_the_selected_arm() {
    for (start, expected) in [(0, "0100001100010010"), (1, "0100010100100110")] {
        let source = r#"module m;
            logic[15:0] result;
            initial begin
                int i,j;
                logic [3:0] words[2:1];
                i=START; j=4;
                words=i++ ? '{default:j++} : '{default:j--};
                result={words[2],words[1],i[3:0],j[3:0]};
            end
        endmodule"#
            .replace("START", &start.to_string());
        assert_eq!(execute(&source, ["result"]), [expected]);
    }
}

#[test]
fn ambiguous_array_choices_compare_whole_elements_after_conversion() {
    let source = r#"module m;
        logic [3:0] a[2:1], b[-2:-1], dest[0:1], rows[0:1][0:1];
        bit [3:0] converted[2];
        logic [7:0] words, two_state, known;
        logic [15:0] matrix;
        initial begin
            a='{10,12}; b='{12,12};
            dest=1'bx ? a : b;
            words={dest[0],dest[1]};
            converted=1'bz ? '{10,4'bx1z1} : '{12,5};
            two_state={converted[0], converted[1]};
            rows=1'bz ? '{'{10,12},'{3,4}} : '{'{12,12},'{3,4}};
            matrix={rows[0][0], rows[0][1], rows[1][0], rows[1][1]};
            dest=4'b0x01 ? (0 ? b : a) : b;
            known={dest[0],dest[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["words", "two_state", "matrix", "known"]),
        ["xxxx1100", "00000101", "xxxxxxxx00110100", "10101100"]
    );
}

#[test]
fn ambiguous_choices_run_both_array_arms_once_and_handle_real_elements() {
    let source = r#"module m;
        logic [11:0] result;
        logic [1:0] checks;
        function automatic logic [1:0] compare(input logic cond);
            real r[2];
            r=cond ? '{1.25,2.5} : '{1.25,3.5};
            return {r[0]==1.25,r[1]==0.0};
        endfunction
        initial begin
            int k;
            logic[3:0] a[0:1];
            k=4;
            a=1'bx ? '{default:k++} : '{default:k++};
            result={a[0],a[1],k[3:0]};
            checks=compare(1'bz);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["result", "checks"]),
        ["xxxxxxxx1000", "11"]
    );
}

#[test]
fn fixed_parameter_arrays_use_the_specialized_shape_for_reads_and_overrides() {
    let source = r#"module leaf #(parameter int D=1, W=2,
        parameter logic signed [W-1:0] P[D]='{default:'0})();
        localparam int N=$size(P);
        logic [7:0] value, first;
        logic [3:0] checks;
        if (P[0]==-6) begin:g
            initial begin
                int i;
                i=N-1;
                value=P[i];
                first=P[0];
                checks={N==3,$dimensions(P)==2,$bits(P)==12,$left(P,2)==3};
            end
        end
    endmodule
    module m;leaf #(.P('{'{1,0,1,0},0,4'bzx10}),.W(4),.D(3)) u();endmodule"#;
    assert_eq!(
        execute(source, ["u.value", "u.first", "u.checks"]),
        ["zzzzzx10", "11111010", "1111"]
    );
}

#[test]
fn parameter_array_choices_specialize_in_the_scope_of_the_predicate() {
    let source = r#"module leaf #(parameter int W=2, parameter bit USE=0,
        parameter logic [W-1:0] L[2]=USE ? '{1,2} : '{3,0},
        parameter logic [W-1:0] M[2]='{default:0},
        parameter logic [W-1:0] N[2]='{default:0})();
        logic [7:0] a,b,c;
        initial begin
            a={L[0],L[1]};
            b={M[0],M[1]};
            c={N[0],N[1]};
        end
    endmodule
    module m;
        localparam logic [3:0] A[1:0]='{1,2};
        localparam logic [3:0] B[2]='{1,5};
        localparam logic [3:0] C[2]=4'b0x01 ? A : B;
        leaf #(.M(1'bx ? C : (0 ? A : B)),.N(0 ? B : '{default:7}),
               .W(4),.USE(1)) u();
    endmodule"#;
    assert_eq!(
        execute(source, ["u.a", "u.b", "u.c"]),
        ["00010010", "0001xxxx", "01110111"]
    );
}

#[test]
fn ambiguous_parameter_choices_compare_known_rows_after_element_conversion() {
    let source = r#"module m;
        localparam logic [1:0] P[2][2]=1'bz ? '{'{1,2},'{2,3}} : '{'{1,2},'{2,1}};
        localparam bit [3:0] B[2]=1'bx ? '{4'bx011,4} : '{3,5};
        localparam logic [3:0] Z[2]=1'bx ? '{4'b01z1,4'b0x11} : '{4'b01z1,4'b0x11};
        logic [7:0] rows, bits, unknowns;
        initial begin
            rows={P[0][0],P[0][1],P[1][0],P[1][1]};
            bits={B[0],B[1]};
            unknowns={Z[0],Z[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["rows", "bits", "unknowns"]),
        ["0110xxxx", "00110000", "xxxxxxxx"]
    );
}

#[test]
fn parameter_array_selects_keep_unpacked_bounds_and_unevaluated_queries() {
    let source = r#"module m;
        localparam bit signed [3:0] table_v[2:1][-2:0]='{'{default:4'bx1z1},'{2,3,-1}};
        logic [7:0] values, missing;
        logic [5:0] checks;
        initial begin
            int i;
            i=2;
            values={table_v[2][0],table_v[1][-2]};
            missing=table_v[1][1];
            checks={$bits(table_v[i++])==12,i==2,$unpacked_dimensions(table_v)==2,
                $size(table_v[1])==3,$left(table_v,2)==-2,table_v[1][0]<0};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["values", "missing", "checks"]),
        ["01010010", "00000000", "111111"]
    );
}

#[test]
fn signed_parameter_elements_keep_their_two_state_type_in_choices() {
    let source = r#"module m;
        typedef bit signed [7:4] word_t;
        typedef logic signed [7:4] logic_t;
        localparam bit signed [7:4] A[0:1]='{1,-2};
        word_t x; logic_t y;
        int i;
        logic [9:0] checks;
        initial begin
            i=1;
            checks={$left(i?A[i]:x)===7,$right(i?x:A[i])===4,
                $left(i?A[i]:y)===3,$right(i?y:A[i])===0,
                $left(i?word_t'(A[i]):x)===7,$left(i?logic_t'(A[i]):x)===3,
                $left(i?signed'(A[i]):x)===3,$left(i?$signed(A[i]):x)===3,
                $left(i?A[i]>>1:x)===7,A[i]<0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111111"]);
}

#[test]
fn whole_parameter_array_bit_counts_follow_the_bound_name() {
    let source = r#"module leaf #(parameter int W=3, D=1,
        parameter logic [W:1] A[D]='{default:'0}, parameter int N=$bits(A))();
        if (1) begin : lane
            localparam bit [2:0] A[2]='{1,2};
        end
        logic [4:0] checks;
        initial begin
            checks='0;
            checks[0]=N==W*D;
            checks[1]=$bits(lane.A)==6;
            begin : inner
                logic [6:0] A;
                checks[2]=$bits(A)==7;
            end
            for (int A=0; A<1; A++) checks[3]=$bits(A)==32;
            checks[4]=$bits(A)==W*D;
        end
    endmodule
    module m; leaf #(.W(4),.D(3)) u(); endmodule"#;
    assert_eq!(execute(source, ["u.checks"]), ["11111"]);
}

#[test]
fn conditional_queries_use_the_specialized_parameter_array_type() {
    let source = r#"module leaf #(parameter int W=4, parameter int LAST=5)();
        localparam logic [W:1] A[1:0][-2:0]='{default:'{default:0}};
        localparam logic [W:1] B[1:2][7:LAST]='{default:'{default:1}};
        localparam logic [W:1] M[0:1][1:0][-2:0]=
            '{'{'{default:0},'{default:0}},'{'{default:0},'{default:0}}};
        logic [W:1] data[0:2];
        int i;
        localparam int N=$bits(i?A[0]:data);
        logic [12:0] checks;
        initial begin
            i=1;
            checks={N===3*W,$bits(i?A:B)===2*N,
                $unpacked_dimensions(i?A[i]:A[i])===1,$dimensions(i?A[i]:B[i])===2,
                $left(i?A[i]:B[i])===-2,$left(i?B[i]:A[i])===7,
                $left(i?B[i]:A[i],2)===W,$size(i?A[i++]:B[i++])===3,
                $unpacked_dimensions(i?M[i][i]:B[i])===1,
                $bits(i?A[i][-2:-1]:B[i][7:6])===2*W,
                $left(i?A[i][-2:-1]:B[i][7:6])===-2,
                $left(i?A[i][0]:B[i][7])===W,i===1};
        end
    endmodule
    module m; leaf #(.W(1)) v(); endmodule"#;
    for width in [1, 4] {
        let specialized = source.replace(".W(1)", &format!(".W({width})"));
        assert_eq!(execute(&specialized, ["v.checks"]), ["1111111111111"]);
    }
    for (from, to) in [
        (".W(1)", ".W(1),.LAST(6)"),
        ("logic [W:1] B", "bit [W:1] B"),
        ("logic [W:1] B", "logic signed [W:1] B"),
    ] {
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("bad.sv".into(), source.replace(from, to))],
                SystemVerilog,
                None,
            )
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{to}");
    }
}

#[test]
fn whole_parameter_arrays_copy_by_position_and_rebind_after_overrides() {
    let source = r#"module leaf #(parameter int W=2,
        parameter logic signed [W-1:0] A[0:1][2]='{default:0}, B[2][3:2]=A)();
        logic [15:0] value;
        initial value={A[0][0], B[0][2], B[1][3], B[1][2]};
    endmodule
    module m;
        localparam logic signed [3:0] P[3:2][-1:0]='{'{1,-2},'{4'bx1z1,4}};
        localparam logic signed [3:0] Q[2][1:0]=P;
        leaf #(.A(Q),.W(4)) u();
    endmodule"#;
    assert_eq!(execute(source, ["u.value"]), ["00011110x1z10100"]);
    let explicit = source.replace(".A(Q),.W(4)", ".W(4),.A(Q),.B('{default:2})");
    assert_eq!(execute(&explicit, ["u.value"]), ["0001001000100010"]);
}

#[test]
fn parameter_array_copies_preserve_declaration_order_and_independent_storage() {
    let source = r#"module m;
        localparam logic [3:0] P[2:1]='{1,4'bzx10};
        logic [3:0] boot[-1:0]=P, updated[2], merged[2];
        logic [7:0] first, second, choice, unchanged;
        initial begin
            updated=P;
            updated[0]++;
            merged=1'bx ? P : '{1,2};
            first={boot[-1],boot[0]};
            second={updated[0],updated[1]};
            choice={merged[0],merged[1]};
            unchanged={P[2],P[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["first", "second", "choice", "unchanged"]),
        ["0001zx10", "0010zx10", "0001xxxx", "0001zx10"]
    );
}

#[test]
fn local_arrays_shadow_the_parameter_only_inside_their_block() {
    let source = r#"module m;
        localparam logic[3:0] P[2]='{1,2};
        logic[3:0] data[2];
        logic[7:0] local_copy, param_copy;
        initial begin
            begin
                logic[3:0] P[2];
                P='{3,4};
                data=P;
                local_copy={data[0],data[1]};
            end
            data=P;
            param_copy={data[0],data[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["local_copy", "param_copy"]),
        ["00110100", "00010010"]
    );
}

#[test]
fn packed_locals_use_their_lexical_axes_at_elaboration_and_runtime() {
    let source = r#"module leaf #(parameter W=2) ();
        function automatic logic [2*W-1:0] swap(input logic [2*W-1:0] raw);
            logic [0:1][W:1] v;
            v=raw;
            return {v[1],v[0]};
        endfunction
        localparam logic [2*W-1:0] P=swap(8'hb5);
        logic [7:0] folded, runtime, nested;
        initial begin
            logic [1:0][1:0] v;
            v=4'hd;
            folded=P;
            runtime=swap(8'h12);
            nested=0;
            begin
                logic [0:1][2:1] v;
                v='{'{1,0},2};
                v[1][1]=1;
                nested[7:4]={v[1],v[0]};
            end
            nested[3:0]={v[0],v[1]};
        end
    endmodule
    module m; leaf #(.W(4)) u(); endmodule"#;
    assert_eq!(
        execute(source, ["u.folded", "u.runtime", "u.nested"]),
        ["01011011", "00100001", "11100111"]
    );
}

#[test]
fn partial_queries_keep_the_remaining_local_axes_and_skip_index_effects() {
    let source = r#"module m;
        logic [12:0] facts;
        logic [7:0] result;
        for(genvar g=4;g<5;g++) begin:row
            initial begin
                logic [0:1][g:1] x[-1:1][3];
                int i;
                i=0;
                x='{default:3};
                x[0][2][1]='{1,0,1,1};
                facts={$dimensions(x)==4,$unpacked_dimensions(x)==2,
                    $left(x)==-1,$right(x[1])==2,$size(x[0],3)==g,
                    $dimensions(x[i++])==3,$unpacked_dimensions(x[0])==1,
                    $size(x[-1:0],4)==g,$size(x[0][i++ +: 2],2)==2,
                    $unpacked_dimensions(x[0][0:1])==1,
                    $left(x[1][0])==0,$bits(x[0][1][i++])==g,i==0};
                result=x[0][2];
            end
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["facts", "result"]),
        ["1111111111111", "00111011"]
    );
}

#[test]
fn earlier_declarations_set_local_packed_bounds_and_replication_counts() {
    let source = r#"module m;
        localparam int word=0;
        logic [7:0] result, generated;
        function automatic logic[7:0] swap(input logic [3:0] a);
            logic [0:1][$bits(a)-1:0] x;
            x={a,4'h6};
            return {x[1],x[0]};
        endfunction
        initial begin
            logic [3:0] word;
            logic [1:0][$bits(word)-1:0] x;
            logic [$size(x)-1:0][$size(x,2)-1:0] y;
            x=swap(4'h5);
            y='{$size(x){x[0]}};
            result=x;
            generated=y;
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["result", "generated"]),
        ["01100101", "01010101"]
    );
}

#[test]
fn block_array_initializers_use_whole_values_and_preserve_scope() {
    let source = r#"module m;
        localparam logic [3:0] A[2]='{1,2};
        localparam logic [3:0] B[1:0]='{1,4};
        logic [7:0] copied, chosen, pattern, nested;
        initial begin
            logic [3:0] a[2:1]=A, b[2]=1'bx ? A : B;
            logic [3:0] c[2]=1'bx ? '{1,2} : '{1,5};
            copied={a[2],a[1]};
            chosen={b[0],b[1]};
            pattern={c[0],c[1]};
            begin
                logic [3:0] A[2]='{3,4};
                logic [3:0] d[2]=0 ? B : A;
                nested={d[0],d[1]};
            end
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["copied", "chosen", "pattern", "nested"]),
        ["00010010", "0001xxxx", "0001xxxx", "00110100"]
    );
}

#[test]
fn static_initializers_resolve_array_choices_in_declaration_order() {
    let source = r#"module m;
        localparam logic [3:0] A[2]='{1,2};
        logic [3:0] x[1:0][2]=1'bx ? '{'{1,2},'{3,4}} : '{'{1,3},'{3,4}};
        logic [3:0] y[2]=4'b0x01 ? A : '{default:9};
        bit [3:0] z[2]=1'bz ? '{4'b0x11,4'hx} : '{3,5};
        logic [15:0] rows;
        logic [7:0] known, coerced, copied, merged;
        initial begin
            const static logic [3:0] A[2]='{4,5};
            const static logic [3:0] B[1:0]=A[0] ? A : '{0,0};
            const static logic [3:0] C[2]=1'bx ? B : '{4,6};
            rows={x[1][0],x[1][1],x[0][0],x[0][1]};
            known={y[0],y[1]};
            coerced={z[0],z[1]};
            copied={B[1],B[0]};
            merged={C[0],C[1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["rows", "known", "coerced", "copied", "merged"]),
        [
            "xxxxxxxx00110100",
            "00010010",
            "00110000",
            "01000101",
            "0100xxxx"
        ]
    );
}

#[test]
fn replicated_static_patterns_reuse_values_without_aliasing_words_or_scopes() {
    let source = r#"module m;
        localparam logic [3:0] W=4'hb;
        logic [3:0] a[3:0]='{2{W,4'b1xz0}};
        logic [15:0] words, other;
        initial begin
            const static logic [3:0] W=3;
            const static logic [3:0] b[2][2]='{default:W+1};
            a[3]++;
            words={a[3],a[2],a[1],a[0]};
            other={b[0][0],b[0][1],b[1][0],b[1][1]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["words", "other"]),
        ["11001xz010111xz0", "0100010001000100"]
    );
}

#[test]
fn named_types_follow_the_object_axes_through_generate_and_specialization() {
    let source = r#"module leaf #(parameter type T=logic,parameter int N=2)();
        logic [15:0] result;
        logic [7:0] checks;
        if (N>1) begin:g
            T[N-1:0][3:2] a,b;
            initial begin
                a=16'h7654;
                b=a; b[0][3]=4'hd;
                result={a[1][3],b[1][2],b[0][3],a[0][2]};
                checks={$dimensions(a)==3,$bits(a)==16,$bits(a[0])==8,
                    $bits(b[1][2])==4,$left(a[1])==3,$low(a,3)==0,
                    $high(a,3)==3,$right(b,1)==0};
            end
        end
    endmodule
    module m;leaf #(.T(logic[0:3]))u();endmodule"#;
    assert_eq!(
        execute(source, ["u.result", "u.checks"]),
        ["0111011011010100", "11111111"]
    );
}

#[test]
fn named_element_selections_preserve_sign_and_storage_domain() {
    let source = r#"package p; typedef logic signed [3:0] digit; endpackage
    module m;
        typedef bit[3:0] clean;
        p::digit [1:0] pair[2];
        clean [1:0] filtered;
        logic[7:0] value,part,result;
        initial begin
            pair='{8'h43,8'hba};
            value=pair[1][1];
            part=pair[1][1:1];
            filtered=8'bzz1x0x11;
            result={filtered[1],filtered[0]};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["value", "part", "result"]),
        ["11111011", "00001011", "00100011"]
    );
}

#[test]
fn named_local_types_keep_package_scope_and_lexical_shadowing() {
    let source = r#"package p;
        localparam int W=4;
        typedef logic [W-1:0] T;
        function automatic logic [7:0] swap(input logic [7:0] value);
            T [1:0] pair;
            pair=value;
            return {pair[0],pair[1]};
        endfunction
    endpackage
    module m;
        typedef bit [1:0] T;
        logic [7:0] swapped, local_value;
        initial begin
            p::T [1:0] row [2];
            row='{8'hab,8'h56};
            swapped=p::swap(row[0]);
            begin
                T [3:0] row;
                row=8'b11xz1010;
                local_value={row[3],row[2],row[1],row[0]};
            end
            local_value[3:0]=row[1][0];
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["swapped", "local_value"]),
        ["10111010", "11000110"]
    );
}

#[test]
fn packed_routine_locals_use_the_declaration_and_actual_type_axes() {
    let source = r#"module leaf #(parameter type T=logic);
        typedef logic [1:0][3:0] pair;
        logic [7:0] result;
        function automatic logic [7:0] f(input logic [7:0] value);
            T [1:0] d;
            begin
                pair copy;
                d=value;
                copy={d[0],d[1]};
                return {copy[1],copy[0]};
            end
        endfunction
        initial result=f(8'h56);
    endmodule
    module m; leaf #(.T(logic[3:0])) u(); endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["01100101"]);
}

#[test]
fn function_arguments_results_and_locals_follow_each_type_override() {
    let body = r#"module leaf #(parameter type T=logic);
        logic[7:0] result, constant_result;
        function automatic T inv(input T x);
            T copy;
            copy=x;
            inv=~copy;
        endfunction
        localparam T K=inv(8'h51);
        if(1) begin:g
            initial begin
                result=inv(8'h5a);
                constant_result=K;
            end
        end
    endmodule"#;
    for (actual, expected) in [
        ("logic signed [3:0]", ["00000101", "11111110"]),
        ("logic [3:0]", ["00000101", "00001110"]),
        ("bit [7:0]", ["10100101", "10101110"]),
    ] {
        let source = format!("{body} module m; leaf #(.T({actual})) u(); endmodule");
        assert_eq!(
            execute(&source, ["u.result", "u.constant_result"]),
            expected,
            "{actual}"
        );
    }
}

#[test]
fn multidimensional_type_overrides_set_the_shape_of_routine_locals() {
    let source = r#"module leaf #(parameter type T=logic);
        logic [7:0] result;
        function automatic logic [7:0] swap(input logic [7:0] d);
            T copy;
            copy=d;
            return {copy[0],copy[1]};
        endfunction
        initial result=swap(8'hab);
    endmodule
    module m;leaf #(.T(logic[1:0][3:0])) u(); endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["10111010"]);
}

#[test]
fn typed_parameter_arrays_keep_outer_axes_and_signed_element_boundaries() {
    let source = r#"module leaf #(parameter type T=logic, parameter T [1:0][0:1] X='0);
        typedef logic signed [3:0] digit;
        localparam digit [1:0] P[2]='{8'hba,8'h34};
        logic [7:0] values, extended, part;
        initial begin
            values={X[1][1],X[0][0]};
            extended=P[0][1];
            part=P[0][1:1];
        end
    endmodule
    module m;
        leaf #(.T(logic[3:0]),.X('{'{1,2},'{3,4}})) u();
    endmodule"#;
    assert_eq!(
        execute(source, ["u.values", "u.extended", "u.part"]),
        ["00100011", "11111011", "00001011"]
    );
}

#[test]
fn packed_typedefs_compose_axes_across_packages_and_routine_locals() {
    let source = r#"package cell_types;
        localparam int W=4;
        typedef logic signed [W-1:0] digit;
    endpackage
    package words;
        localparam int W=2;
        typedef cell_types::digit [W-1:0] pair;
        typedef pair [0:1] table_t;
        typedef struct packed {logic tag; pair value;} entry;
        function automatic logic [7:0] high(input logic [7:0] d);
            pair a;
            a=d;
            return a[1];
        endfunction
    endpackage
    module m;
        localparam int W=16;
        words::table_t rows;
        words::entry item;
        logic [7:0] a,b,c,d;
        initial begin
            rows=16'habcd;
            item={1'b1,rows[1]};
            a=rows[0][1];
            b=item.value[0];
            c=words::high(rows[1]);
            d={$bits(rows)==16,$bits(words::pair)==8,$left(rows)==0,
                $dimensions(rows)==3,$left(rows,2)==1,$size(rows,3)==4,
                $bits(item)==9,rows[1]==8'hcd};
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["a", "b", "c", "d"]),
        ["11111010", "11111101", "11111100", "11111111"]
    );
}

#[test]
fn packed_type_parameter_defaults_and_explicit_arguments_keep_distinct_shapes() {
    let leaf = r#"module leaf #(parameter type T=logic, parameter type U=T[1:0]);
        U data;
        logic[7:0] result;
        initial begin
            data=8'h9e;
            result=data[0];
        end
    endmodule"#;
    for (actual, expected) in [
        (".T(digit)", "11111110"),
        (".U(digit[1:0])", "11111110"),
        (".T(digit),.U(logic[7:0])", "00000000"),
    ] {
        let src = format!(
            "{leaf} module m; typedef logic signed[3:0] digit;leaf #({actual})u(); endmodule"
        );
        assert_eq!(execute(&src, ["u.result"]), [expected], "{actual}");
    }
}

#[test]
fn packed_aliases_cannot_wrap_unpackable_or_excessive_element_shapes() {
    for declarations in [
        "typedef logic [3:0] T [2]; typedef T [1:0] A;",
        "typedef logic [3:0] T; typedef T [65536:0][65536:0] A;",
        "typedef no_such_type [1:0] A;",
    ] {
        let src = format!("module m; {declarations} A a; endmodule");
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), src)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{declarations}");
    }
}
