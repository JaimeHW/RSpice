//! IEEE 1800-2017 20.9, packed bit-vector queries.
use super::*;

#[test]
fn bit_counts_and_predicates_keep_input_width_and_ignore_unknowns_for_onehot() {
    for width in WIDTHS {
        let mut digits = "x".repeat(width);
        digits.replace_range(0..1, "1");
        let input = format!("{width}'b{digits}");
        check(
            &input,
            "1'bz",
            "{$onehot(lhs), $onehot0(lhs), $isunknown(lhs), $countones(lhs), $countbits(lhs,'x,rhs)}",
            &format!("11{}{:032b}{:032b}", u8::from(width > 1), 1, width - 1),
        );
    }
    check(
        "4'bxz00",
        "1'bx",
        "{$onehot(lhs),$onehot0(lhs),$isunknown(lhs),$isunknown(rhs)}",
        "0111",
    );
    check(
        "4'b11xz",
        "1'b0",
        "{$onehot(lhs),$onehot0(lhs),$isunknown(lhs),$isunknown(rhs)}",
        "0010",
    );
}

#[test]
fn countbits_unions_low_control_bits_without_counting_padding_or_duplicates() {
    let symbols = ['0', '1', 'x', 'z'];
    let data = "01xxz001zz1x0".repeat(5);
    let mut expr = Vec::new();
    let mut expected = String::new();
    for mask in 1..16 {
        let controls: String = symbols
            .iter()
            .enumerate()
            .filter(|(i, _)| (mask >> i) & 1 == 1)
            .map(|(_, c)| *c)
            .collect();
        let args = controls
            .chars()
            .map(|c| format!("3'b10{c}"))
            .collect::<Vec<_>>()
            .join(",");
        expr.push(format!("$countbits(lhs,{args},{args})"));
        let count = data.chars().filter(|&c| controls.contains(c)).count();
        expected.push_str(&format!("{count:032b}"));
    }
    check(
        &format!("65'b{data}"),
        "1'bz",
        &format!("{{{}}}", expr.join(",")),
        &expected,
    );
}

#[test]
fn queries_evaluate_each_argument_once_and_preserve_result_types() {
    let source = r#"module m;
        logic [7:0] calls, result;
        logic [7:0] types;
        function automatic [3:0] probe(input [3:0] v);
            begin calls=calls+1; probe=v; end
        endfunction
        initial begin
            calls=0;
            result=$countbits(probe(4'bx1xz),probe(4'b00xx),probe(4'b000z));
            types=$bits($countones(probe(2))) + $bits($onehot(probe(3)))
                + $bits($countbits(2,'x)) + $bits($isunknown(1)) + $bits($onehot0(5));
        end endmodule"#;
    assert_eq!(
        execute(source, ["result", "types", "calls"]),
        ["00000011", "01000011", "00000011"]
    );
}

#[test]
fn reject_bad_query_arguments_and_verilog_mode() {
    for expr in [
        "$countbits(4)",
        "$countones(1,2)",
        "$isunknown(0.5)",
        "$onehot()",
        "$bits($onehot0(1.5))",
        "$bits({1'b1, $itor(1)})",
        "$bits({1'b1, {2{$sin(0)}}})",
    ] {
        let source = format!("module m; reg q; initial q={expr}; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expr}"
        );
    }
    let source = "module m; reg q; initial q=$onehot(1); endmodule";
    assert!(
        VerilogACompiler::default()
            .prepare_testbench_roots(
                &[("m.v".into(), source.into())],
                rspice_veriloga::ast::SourceLanguage::Verilog2005,
                None
            )
            .and_then(|unit| unit.compile(Some("m")))
            .is_err()
    );
}

#[test]
fn dimensions_count_unpacked_then_packed_and_retain_direction() {
    let source = r#"module m;
        logic [3:0] array[3:-1][2];
        logic [0:0] singleton;
        logic scalar;
        int atom;
        logic [14:0] q;
        localparam int FIRST=$left(array);
        localparam int LAST=$right(array);
        localparam int SIZE=$size(array,2);
        localparam int RANK=$dimensions(array);
        initial q={
            FIRST===3, LAST===-1, SIZE===2, RANK===3,
            $low(array)===-1, $high(array)===3, $increment(array)===1,
            $dimensions(array[2])===2, $unpacked_dimensions(array)===2,
            $increment(array,2)===-1, $size(array,3)===4,
            $dimensions(scalar)===0, $dimensions(singleton)===1,
            $increment(singleton)===1, $left(atom)===31
        };
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["111111111111111"]);
}

#[test]
fn dimensions_inspect_builtins_typedefs_and_packed_rows_before_flattening() {
    let source = r#"module m;
        typedef logic signed [2:7] word_t;
        typedef int int_t;
        localparam int TYPE_BITS=$bits(word_t);
        localparam int ROWS=$size(logic [4:1][7:2]);
        logic [1:3][7:2] matrix;
        logic [13:0] q;
        initial q={
            TYPE_BITS===6, ROWS===4, $bits(int_t)===32,
            $dimensions(matrix)===2, $left(matrix)===1, $right(matrix)===3,
            $left(matrix,2)===7, $right(matrix,2)===2, $size(matrix,2)===6,
            $left(word_t)===2, $increment(word_t)===-1, $high(word_t)===7,
            $dimensions(logic)===0, $size(shortint)===16
        };
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["11111111111111"]);
}

#[test]
fn local_queries_and_foreach_use_declared_indices_even_for_one_bit() {
    let source = r#"module m;
        logic [6:0] shadow;
        logic [7:0] sum, q;
        initial begin : blk
            logic shadow;
            logic [8:8] bitvec;
            logic [3:0] words [4:6];
            sum=0;
            foreach (words[i]) sum=sum+i;
            q={$dimensions(shadow)===0, $dimensions(bitvec)===1,
               $left(bitvec)===8, $size(bitvec)===1, $unpacked_dimensions(words)===1,
               $size(words)===3, $left(words[4])===3, $size(words,2)===4};
        end
    endmodule"#;
    assert_eq!(execute(source, ["sum", "q"]), ["00001111", "11111111"]);
}

#[test]
fn routine_array_queries_keep_both_axes_in_constant_and_live_calls() {
    let source = r#"module m;
        logic [7:0] folded, live, result;
        function automatic [7:0] f(input logic [7:7] w);
            logic [3:0] words [4:6];
            f={$dimensions(words)===2, $unpacked_dimensions(words)===1,
               $left(words)===4, $right(words)===6, $size(words,2)===4,
               $bits(words)===12, $bits(words[5])===4, $left(w)===7};
        endfunction
        localparam [7:0] C=f(1'b0);
        task automatic t(output logic [7:0] q);
            logic [2:0] words [11:9];
            int idx;
            q={$dimensions(words)===2, $unpacked_dimensions(words)===1,
               $left(words)===11, $right(words)===9, $increment(words)===1,
               $bits(words)===9, $dimensions(idx)===1, $size(idx)===32};
        endtask
        initial begin folded=C; live=f(1'b0); t(result); end
    endmodule"#;
    assert_eq!(
        execute(source, ["folded", "live", "result"]),
        ["11111111"; 3]
    );
}

#[test]
fn conditional_queries_keep_local_unpacked_and_packed_axes() {
    let source = r#"module m;
        logic [9:0] result;
        initial begin
            logic [0:1][4:1] a[-1:1][3], b[9:7][3];
            int i;
            i=0;
            result={$dimensions(i?a:b)===4,$unpacked_dimensions(i?a:b)===2,
                $left(i?a:b)===-1,$left(i?b:a)===9,
                $dimensions(i?a[i++]:b[8])===3,$size(i?a[0]:b[8],3)===4,
                $left(i?a[0][0:1]:b[8][1:2],3)===4,
                $left(i?a[0][1]:b[7][2],2)===4,$bits(i?a[0]:b[8])===24,i===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111"]);
    let bad = source.replace("$dimensions(i?a:b)", "$dimensions(~(i?a:b))");
    let result = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")));
    assert!(result.is_err());
}

#[test]
fn conditional_queries_preserve_selected_packed_rows() {
    let source = r#"module m;
        logic [1:0][4:5] rows;
        bit [1:0][4:5] bits;
        bit [4:5] pair;
        logic [1:0][6:6] singles;
        logic [9:0] wide;
        int i,calls;
        function automatic int pick(); calls++; return 1; endfunction
        localparam int L=$left(i?rows[0]:rows[1]);
        logic [9:0] result;
        initial begin
            i=0; calls=0;
            result={L===4,$right(i?rows[pick()]:rows[i])===5,
                $left(i?bits[0]:pair)===4,$left(i?rows[0]:bits[0])===1,
                $left(i?rows[0]:wide)===9,$left(i?singles[0]:singles[1])===6,
                $dimensions(~rows[1:1])===2,$size(rows[1:1]<<i)===1,
                $left(i?~rows[0]:rows[1])===4,calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111"]);
}

#[test]
fn conditional_queries_preserve_matching_packed_types() {
    let source = r#"module m;
        typedef logic [11:8] word;
        logic [7:4] a,b,x[0:1];
        logic [4:7] reversed;
        bit [7:4] two;
        logic signed [7:4] signed_word;
        logic [1:0][4:5] matrix;
        logic [6:6] single;
        int i,calls;
        function automatic word pick(); calls++; return 0; endfunction
        localparam int L=$left(i?a:b);
        logic [12:0] result;
        initial begin
            i=1; calls=0;
            result={L===7,$right(i?x[i]:a)===4,
                $left(i?word'(x[i]):word'(a))===11,
                $right(i?pick():word'(x[0]))===8,
                $left(i?matrix:matrix,2)===4,
                $left(i?single:single)===6,$left(i?(a<<1):~b)===7,
                $left(i?a:reversed)===3,$left(i?a:two)===3,
                $left(i?a:signed_word)===3,$right(i?a:(i?a:reversed))===0,
                $left(i?~(i?a:b):a)===7,calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111111"]);
}

#[test]
fn conditional_fixed_array_queries_keep_element_and_unpacked_axes() {
    let source = r#"module m;
        typedef logic [7:4] word;
        typedef word row [0:2];
        row a,b;
        word c[8:6], matrix[0:1][0:2];
        int i,calls;
        function automatic int pick(); calls++; return 1; endfunction
        localparam int W=$bits(i?a:b);
        logic [10:0] result;
        initial begin
            i=1; calls=0;
            result={W===12,$size(i?a:b)===3,$dimensions(i?a:b)===2,
             $unpacked_dimensions(i?matrix:matrix)===2,
             $left(i?a:c)===0,$right(i?c:a)===6,
             $left(i?matrix[pick()]:a,2)===7,$size(i?a:(i?a:b),2)===4,
             $size(i?matrix[1][0:2]:a)===3,
             $bits(i?word'(a[i]):word'(b[0]))===4,calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111111"]);
}

#[test]
fn shifts_normalize_enum_axes_and_keep_vector_axes() {
    let source = r#"module m;
        typedef enum logic signed [7:4] {RED,GREEN} color_t;
        color_t x,y,a[0:1];
        logic signed [7:4] plain;
        int i,calls;
        function automatic int step(); calls++; return 1; endfunction
        localparam int FIRST=$left(x<<0);
        logic [10:0] result;
        initial begin
            i=1; calls=0;
            result={FIRST===3,$right(RED>>i)===0,$left(color_t'(i)>>>i)===3,
                $left(a[i]<<<step())===3,$left((i?x:y)<<i)===3,
                $left(i?x:(y<<i))===3,$right(i?(x>>i):y)===0,
                $left(i?(plain<<i):plain)===7,$left(~x)===7,$right(x**i)===4,
                calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111111"]);
}

#[test]
fn parameter_queries_match_the_declared_state_domain() {
    let source = r#"module m;
        typedef enum bit [7:4] { LO, HI } level_t;
        localparam bit [7:4] A='1;
        localparam bit signed [1:0][7:4] B='1;
        localparam [7:4] C='0;
        bit [7:4] x; logic [7:4] y;
        bit signed [1:0][7:4] p; level_t level;
        int i;
        localparam int FIRST=$left(i?A:x);
        logic [9:0] checks;
        initial begin
            i=0;
            checks='0;
            checks[9:1]={FIRST===7,$right(i?x:A)===4,$left(i?A:y)===3,
                $left(i?C:y)===7,$left(i?C:x)===3,$left(i?B:p,2)===7,
                $left(i?level:HI)===7,$right(i?LO:level)===4,$left(i?HI:x)===3};
            begin : inner
                logic [7:4] A;
                checks[0]=$left(i?A:x)===3;
            end
        end
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111111"]);
}

#[test]
fn one_bit_parameters_distinguish_scalars_from_inferred_and_explicit_vectors() {
    let source = r#"module m;
        typedef logic scalar_t;
        localparam bit s=0;
        localparam scalar_t t=0;
        localparam logic [0:0] v=0;
        localparam inferred=1'b1, wide=127'd1;
        logic [6:0] checks;
        initial checks={$dimensions(s)===0,$dimensions(t)===0,$dimensions(v)===1,
            $dimensions(inferred)===1,$bits(inferred)===1,$bits(wide)===127,
            $dimensions(wide[4])===0};
    endmodule"#;
    assert_eq!(execute(source, ["checks"]), ["1111111"]);
}

#[test]
fn packed_enum_choices_keep_axes_only_for_the_same_declaration() {
    let source = r#"module m;
        typedef enum logic [7:4] {RED,GREEN} color_t;
        typedef color_t alias_t;
        typedef enum logic [7:4] {ON,OFF} flag_t;
        color_t x,a[0:1]; alias_t y; flag_t z; logic [7:4] plain;
        int i;
        localparam int FIRST=$left(i?x:y);
        logic [11:0] result;
        initial begin
            i=1;
            result={FIRST===7,$right(i?x:RED)===4,$left(i?RED:GREEN)===7,
                $left(i?color_t'(plain):a[i])===7,
                $left(i?x:z)===3,$right(i?x:plain)===0,$left(i?plain:x)===3,
                $left(i?RED:ON)===3,$right(i?x:flag_t'(plain))===0,
                $left(i?x:(i?y:z))===3,$left(i?x:(i?y:a[0]))===7,
                $left(i?alias_t'(plain):color_t'(x))===7};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111111111111"]);
}

#[test]
fn enum_array_queries_preserve_aliases_and_check_each_specialization() {
    let source = r#"package palette;
        typedef enum logic [7:4] {RED,GREEN} color_t;
        typedef enum logic [7:4] {ON,OFF} flag_t;
        typedef color_t alias_t;
    endpackage
    module leaf #(parameter type T=palette::color_t)();
        palette::color_t a[0:2];
        T b[8:6];
        int i;
        localparam int W=$bits(i?a:b);
        logic [3:0] result;
        initial result=W;
    endmodule
    module m; leaf #(.T(palette::alias_t)) u(); endmodule"#;
    for (expr, expected) in [("$bits(i?a:b)", "1100"), ("$bits(a===b)", "0001")] {
        let valid = source.replace("$bits(i?a:b)", expr);
        assert_eq!(execute(&valid, ["u.result"]), [expected]);
        for ty in ["palette::flag_t", "logic [7:4]"] {
            let bad = valid.replace(
                "u(); endmodule",
                &format!("u(); leaf #(.T({ty})) invalid(); endmodule"),
            );
            let result = VerilogACompiler::default()
                .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")));
            assert!(result.is_err(), "{expr} with {ty}");
        }
    }
}

#[test]
fn conditional_queries_reject_incompatible_arrays() {
    for other in [
        "logic [7:4] b[0:3]",
        "logic [7:4] b",
        "bit [7:4] b[0:2]",
        "logic signed [7:4] b[0:2]",
        "logic [3:0] b[0:2][0:0]",
    ] {
        let source = format!(
            "module m; logic [7:4] a[0:2]; {other}; int i; localparam int W=$bits(i?a:b); int result; initial result=W; endmodule"
        );
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{other}");
    }
}

#[test]
fn unevaluated_queries_check_array_casts_concatenations_and_comparisons() {
    let source = r#"module m;
        typedef logic [11:0] packed_t;
        logic [7:4] a[0:2], b[8:6], longer[0:3], x;
        logic [7:0] bytes[0:3];
        int i;
        localparam int N=$bits(packed_t'(a));
        logic [7:0] result;
        initial begin
            i=1;
            result={N===12,$bits(int'(bytes))===32,$bits(a==b)===1,
                $bits((i?a:b)===a)===1,$bits($countones(a))===32,
                $bits({a[i],{2{x}}})===12,$bits(&a[i])===1,
                $bits($unsigned(x))===4};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111"]);
    for operand in [
        "$signed(a)",
        "$unsigned(i?a:b)",
        "{a}",
        "{x,{2{a}}}",
        "a==longer",
        "a!==x",
        "a==?b",
        "int'(a)",
        "packed_t'(bytes)",
        "signed'(a)",
        "12'(a)",
    ] {
        let bad = source.replace("packed_t'(a)", operand);
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{operand}");
    }
}

#[test]
fn unevaluated_operators_require_valid_operand_types() {
    let source = r#"module m;
        logic [7:4] x,words[0:1];
        real r;
        logic [3:0] result;
        initial result={$bits(x**1.5)===64,$bits(words===words)===1,
             $bits(x<<words[0])===4,$bits(~words[1])===4};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111"]);
    for query in [
        "$bits(~words)",
        "$bits(x+words)",
        "$bits(words**x)",
        "$bits(x<<words)",
        "$bits(x>>>r)",
        "$bits(^r)",
        "$bits(x[words])",
        "$bits(~(x?words:words))",
        "$bits((x?words:words)?1:0)",
        "$bits(x[x?words:words])",
        "$left(x**1.5)",
        "$dimensions(x**1.5)",
    ] {
        let bad = source.replace("$bits(x**1.5)", query);
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{query}");
    }
}

#[test]
fn queries_normalize_packed_types_when_an_operator_can_introduce_unknowns() {
    let source = r#"module m;
        typedef bit [2:1][7:4] grid;
        grid a,b;
        logic [2:1][7:4] wide;
        bit [9:9] single;
        bit choose;
        integer count;
        int index,calls;
        function automatic integer amount(); calls++; return 0; endfunction
        localparam int L=$left(count?a:b);
        localparam int D=$dimensions(a<<index);
        logic [19:0] result;
        initial begin
            count=0; index=0; choose=0; calls=0;
            result={L===7, D===2, $left(count?a:b)===7, $left(choose?a:b)===2,
                $dimensions(count?a:b)===1, $right((count===0)?a:b,2)===4,
                $left((count==0)?a:b)===7, $left(bit'(count)?a:b)===2,
                $dimensions(a<<count)===1, $left(a>>>index)===2,
                $left(a<<amount())===7, $left(a**2)===7,
                $left(wide**index)===2, $right(wide<<count,2)===4,
                $left(choose?a:(b>>count))===7, $left((choose?a:b)>>count)===7,
                $dimensions(single<<count)===1, $left(single<<count)===0,
                $left(single<<index)===9, calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111111111111111"]);
}

#[test]
fn query_promotions_use_the_declared_parameter_domain_and_local_scope() {
    let source = r#"module m;
        typedef bit [1:4] digit;
        typedef digit [2:1] word;
        localparam word A='0, B='1;
        localparam bit T=1;
        localparam logic F=1;
        localparam int N=$left(T?A:B);
        localparam int K=$dimensions(F?A:B);
        localparam digit D='1;
        int i;
        logic [13:0] result;
        initial begin
            i=1;
            result={N===2, K===1, $left(T?A:B)===2, $left(F?A:B)===7,
                $dimensions(A**T)===1, $dimensions(A<<T)===2,
                $left(A<<F)===7, $left(F?A[i]:D)===3, $left(T?D:A[i])===1,
                $left(D**2)===3, $left(F?D:D)===3,
                $left(D<<T)===1, $left(D<<F)===3, $left(T?D:D)===1};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111111111"]);
    let shadow = r#"module m;
        localparam bit S=1;
        logic [5:0] result;
        initial begin
            logic S;
            bit [6:5][5:2] a,b;
            int i;
            S=1;
            result={$left(S?a:b)===7,$left(i?a:b)===6,$left(a<<S)===7,
                    $left(i?a[6]:b[5])===5,$left(S?a[6]:b[5])===3,$left(a**2)===7};
        end
    endmodule"#;
    assert_eq!(execute(shadow, ["result"]), ["111111"]);
}

#[test]
fn integral_unary_and_shift_queries_keep_the_operand_axes() {
    let source = r#"module m;
        typedef logic [4:7] word;
        word x, words[0:1];
        logic [2:1][7:4] y;
        bit [9:9] one;
        int index, calls;
        function automatic int step(); calls++; return 1; endfunction
        function automatic logic [8:5] f(); return x; endfunction
        localparam int FIRST=$left(~x);
        logic [11:0] result;
        initial begin
            index=1;
            calls=0;
            result={FIRST===4, $right(+x)===7, $increment(-x)===-1,
                    $dimensions(y<<index)===2, $left(y>>>index,2)===7,
                    $right(y[index]<<<index)===4, $left(words[index]>>index)===4,
                    $left(one**index)===0, $right(~f())===5,
                    $left(word'(index)<<step())===4, $dimensions(!x)===0, calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111111111111"]);
    let bad = source.replace("<<step()", "<<missing");
    assert!(
        VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")))
            .is_err()
    );
}

#[test]
fn queries_check_but_do_not_execute_packed_member_indices() {
    let source = r#"module m;
        typedef struct packed {logic [7:4] data; logic [1:0][2:0] lanes;} word;
        word words[0:1];
        int calls;
        function automatic int pick(); calls++; return 1; endfunction
        logic [3:0] result;
        initial begin
            calls=0;
            result={$left(words[pick()].data)===7, $bits(words[pick()].lanes)===6,
                    $dimensions(words[pick()].data)===1, calls===0};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111"]);
    for (access, index) in [
        ("data", "missing"),
        ("lanes", "missing()"),
        ("data", "3.14"),
    ] {
        let bad = source.replace(
            &format!("words[pick()].{access}"),
            &format!("words[{index}].{access}"),
        );
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("bad.sv".into(), bad)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{index}"
        );
    }
}

#[test]
fn dimension_queries_keep_declared_member_axes_under_integral_operators() {
    let source = r#"module m;
        typedef struct packed {logic [4:7] data; logic [1:0][5:2] matrix;} packet_t;
        typedef struct {bit [9:9] flag;} header_t;
        packet_t packet;
        header_t header;
        logic [3:0] result;
        initial result={$left(~packet.data)===4,$size(packet.matrix<<1,2)===4,
             $left(packet.matrix**2,2)===5,$right(+header.flag)===9};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111"]);
}

#[test]
fn named_cast_queries_keep_all_target_axes() {
    let source = r#"module m;
        typedef logic [1:2][5:4] word;
        typedef bit [7:7] single;
        logic [7:0] q;
        int x;
        localparam int FIRST=$left(word'(0));
        initial q={FIRST===1, $dimensions(word'(x))===2,
            $right(word'(x))===2, $increment(word'(x))===-1,
            $left(word'(x),2)===5, $right(word'(x),2)===4,
            $size(single'(x))===1, $right(single'(x))===7};
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["11111111"]);
}

#[test]
fn circular_function_bounds_fail_without_reentering_elaboration() {
    for bounds in [
        "function logic [$bits(f()):0] f(); return 0; endfunction",
        "function logic [$size(g()):0] f();return 0;endfunction function logic [$bits(f()):0] g();return 0;endfunction",
        "function logic [g():0] f();return 0;endfunction function int g();return $bits(f());endfunction",
        "function int f(); logic [f():0] v; return 1;endfunction",
    ] {
        let source = format!("module m; {bounds} int result; initial result=f(); endmodule");
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("cycle.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{bounds}");
    }
}

#[test]
fn packed_member_bounds_follow_type_and_object_query_dependencies() {
    let source = r#"module m;
        typedef struct packed { logic [2:0] data; bit valid; } z_t;
        z_t word;
        localparam int W=$bits(z_t);
        typedef union packed { z_t payload; logic [W-1:0] raw; } u_t;
        typedef struct packed {
            logic [$size(z_t)-1:0] left_field;
            logic [$bits(word)-1:0] right_field;
            bit valid;
        } a_t;
        localparam int OUTER=$bits(a_t);
        logic [3:0] result;
        initial result={W===4, $bits(u_t)===4, OUTER===9, $left(a_t)===8};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111"]);
}

#[test]
fn a_packed_type_cannot_determine_its_width_from_its_own_object() {
    let source = "module m;
        typedef struct packed {logic [$bits(item)-1:0] v;} word_t;
        word_t item;
        int result;
        initial result=$bits(item);
    endmodule";
    let result = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")));
    assert!(result.is_err());
}

#[test]
fn named_routine_types_are_bound_before_constant_generate_calls() {
    let source = r#"module m;
        typedef logic [2:0] word;
        function automatic word f(); return 4; endfunction
        function automatic int g(input word v); return v; endfunction
        logic result;
        if (f()==4 && g(4)==4 && g(12)==4) initial result=1;
        else initial result=0;
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1"]);
}

#[test]
fn generated_queries_use_imported_and_specialized_packed_types() {
    let source = r#"package cfg;
        typedef logic [7:4] tag_t;
    endpackage
    module leaf #(parameter int W=3)();
        typedef struct packed {logic [W-1:0] data; bit valid;} packet;
        packet item;
        localparam packet ZERO='0;
        cfg::tag_t tag;
        function automatic cfg::tag_t f(); return tag; endfunction
        logic [7:0] result;
        if ($bits(item)==W+1 && $size(packet)==W+1 && $bits(ZERO)==W+1
            && $left(tag)==7 && $left(f())==7)
            initial result=$bits(item);
        else initial result=0;
    endmodule
    module m; leaf #(.W(8)) u(); endmodule"#;
    assert_eq!(execute(source, ["u.result"]), ["00001001"]);
}

#[test]
fn a_function_inside_a_type_selected_branch_keeps_its_result_width() {
    let source = r#"module m;
        typedef logic [3:0] word;
        logic [3:0] result;
        if ($size(word)==4) begin : selected
            function automatic word v(); return 12; endfunction
            initial result=v();
        end else initial result=0;
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1100"]);
}

#[test]
fn generated_nettypes_keep_imported_and_local_data_ranges_across_specialization() {
    for (width, expected) in [(4, "00000100"), (9, "00001001")] {
        let source = format!(
            r#"package p; nettype logic [5:0] bus; endpackage
    module leaf #(parameter int W=4)();
        import p::*;
        nettype logic [W-1:0] local_bus;
        logic [7:0] result;
        if (W==4) begin : row
            bus n;
            if ($bits(n)==6) initial result=W;
            else initial result=1;
        end else begin : row
            local_bus n;
            if ($bits(n)==W) initial result=$bits(n);
            else initial result=1;
        end
    endmodule
    module m; leaf #(.W({width})) u(); endmodule"#
        );
        assert_eq!(execute(&source, ["u.result"]), [expected]);
    }
}

#[test]
fn selected_generated_declarations_must_resolve_visible_types() {
    for body in ["missing n;", "wire missing n;", "late n;", "wire late n;"] {
        let source = format!(
            "module m;
            typedef logic [3:0] word;
            int result;
            if ($bits(word)==4) begin : row {body} initial result=$bits(n); end
            typedef logic [2:0] late;
        endmodule"
        );
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{body}");
    }
}

#[test]
fn nested_generate_queries_follow_named_objects_and_signatures() {
    let source = r#"module m;
        typedef logic [7:4] word;
        logic result;
        if (1) begin : row
            word value, data [2:4];
            function automatic word f(input word v); return v; endfunction
            localparam int W=$bits(f(value));
            if (W==4 && $left(f(value))==7 && $left(value)==7 &&
                $size(data)==3 && $right(data,2)==4 && $bits(data)==12)
                initial result=1;
            else initial result=0;
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1"]);
}

#[test]
fn nested_generate_queries_use_each_enclosing_declaration() {
    let source = r#"module m;
        logic [12:0] word;
        function automatic logic [11:0] f(); return word; endfunction
        logic [4:0] result;
        for (genvar w=1; w<=2; w++) begin : row
            logic [w-1:0] word;
            logic [w:0] words[1:w];
            function automatic logic [w+2:3] f(); return word; endfunction
            localparam int C=$bits(f());
            if ($bits(word)==w && $left(f())==w+2 && C==w
                && $size(words)==w && $bits(words)==w*(w+1)) begin : outer
                localparam bit ok=1;
            end else begin : outer
                localparam bit ok=0;
            end
            if (1) begin : inner
                logic [4:0] word;
                if ($bits(word)==5 && $size(f())==w) begin : check
                    localparam bit ok=1;
                end else begin : check
                    localparam bit ok=0;
                end
            end
        end
        if ($bits(word)==13 && $size(f())==12)
            initial result={1'b1, row[1].outer.ok, row[2].outer.ok,
                            row[1].inner.check.ok, row[2].inner.check.ok};
        else initial result=0;
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111"]);
}

#[test]
fn querying_a_generated_function_does_not_permit_its_constant_execution() {
    let source = r#"module m;
        int result;
        if(1) begin : row
            function automatic int f(); return 1; endfunction
            if ($bits(f())==32 && f()) initial result=1;
        end
    endmodule"#;
    let result = VerilogACompiler::default()
        .prepare_testbench_roots(&[("bad.sv".into(), source.into())], SystemVerilog, None)
        .and_then(|unit| unit.compile(Some("m")));
    assert!(result.is_err());
}

#[test]
fn repeated_function_bounds_bind_calls_in_each_expression() {
    // child is the only routine on the left and the second on the right.
    let source = r#"module m;
        function automatic int lead(); return 2; endfunction
        function automatic logic [2:0] child(input int n); return n; endfunction
        function automatic logic [$size(child(1))-1:lead()+child(3)-5] f();
            logic [child(1):0] x;
            x=2;
            begin
                logic [lead():0] words[child(1):0];
                words[0]=x+child(1);
                return words[0];
            end
        endfunction
        localparam int W=$bits(f());
        localparam int V=f();
        logic [7:0] result;
        initial result={W[3:0], V[3:0]};
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["00110011"]);
}

#[test]
fn independent_function_bounds_and_recursive_calls_are_legal() {
    let source = r#"module m;
        function automatic logic [4:0] g(); return 0; endfunction
        function automatic logic [$bits(g()):0] f(input int n);
            if(n) return f(n-1);
            return $bits(f(0));
        endfunction
        localparam int N=f(3);
        logic [7:0] result;
        initial result=N;
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["00000110"]);
}

#[test]
fn constant_queries_need_function_types_without_executing_bodies() {
    let source = r#"module m;
        logic pin=0;
        logic [5:0] q;
        localparam int W=$bits(f());
        function automatic logic [3:0] f(); return pin ? W : 0; endfunction
        function automatic logic [7:4] sample(output logic v);
            v=1; return f();
        endfunction
        function automatic int dim(); return 1; endfunction
        localparam int N=$size(sample(pin),dim());
        localparam int BOTH=$bits(dim())+dim();
        localparam int COUNT=$bits({dim(){f(),f()}});
        if ($left(sample(pin))==7) begin : selected
            initial q={W===4, N===4, BOTH===33, COUNT===8, pin===0, dim()===1};
        end else initial q=0;
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["111111"]);
}

#[test]
fn constant_queries_still_check_signature_cycles_writes_and_executed_calls() {
    for body in [
        "localparam int W=$bits(f()); function automatic logic [W:0] f(); return 0; endfunction",
        "logic a; function int f(); return a; endfunction localparam int W=$bits(f())+f();",
        "logic [1:0] a; function int f(); return a; endfunction localparam int W=$size(a,f());",
        "logic a; function int f(); return a; endfunction localparam int W=$bits({f(){1'b1}});",
        "function int f(output logic a); return 1; endfunction localparam int W=$bits(f(0));",
        "wire a; function int f(output logic b); return 1; endfunction localparam int W=$bits(f(a));",
        "const bit a=1; function int f(inout bit b); return 1; endfunction localparam int W=$bits(f(a));",
    ] {
        let source = format!("module m; {body} int result; initial result=W; endmodule");
        let result = VerilogACompiler::default()
            .prepare_testbench_roots(&[("bad.sv".into(), source)], SystemVerilog, None)
            .and_then(|unit| unit.compile(Some("m")));
        assert!(result.is_err(), "{body}");
    }
}

#[test]
fn query_a_function_result_using_its_declared_packed_range() {
    let source = r#"module m;
        logic [7:0] q;
        function automatic logic [-3:0] ascending(); return 1; endfunction
        function automatic bit [5:5] one(); return 0; endfunction
        localparam int FIRST=$left(ascending());
        if ($size(one())==1) begin : chosen
            initial q={FIRST===-3, $increment(ascending())===-1,
                $high(ascending())===0, $dimensions(one())===1,
                $left(one())===5, $right(one())===5, $bits(one())===1,
                $left(ascending()+4'b0)===3};
        end else initial q=0;
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["11111111"]);
}

#[test]
fn unpacked_slices_of_packed_arrays_keep_both_sets_of_axes() {
    let source = r#"module m;
        typedef logic [2:1][6:3] word;
        word a[0:3], b[3:0], rows[1:0][3:0];
        int i;
        localparam int N=$bits(a[1:2]);
        localparam int D=$dimensions(rows[1][2:1]);
        logic [11:0] result;
        initial begin
            i=1;
            result={N===16, D===3, $bits(rows[1:0])===64,
                $size(a[1:2],3)===4, $left(a[1:2])===1,
                $right(b[2:1])===1, $left(i?a[1:2]:b[2:1],2)===2,
                $unpacked_dimensions(rows[1:0])===2,
                $dimensions(a[i++ +: 2])===3, $bits(rows[0][i++ -: 2])===16,
                $left(a[1][2:1])===2, i===1};
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111111111111"]);

    for expression in [
        "$bits(a[2:1])",
        "$size(a[missing+:2])",
        "$left(a[1][1:2])",
        "a[1:2]",
        "a[1+:2]",
    ] {
        let source =
            format!("module m; logic [2:1][6:3] a[0:3]; int q; initial q={expression}; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expression}"
        );
    }
}

#[test]
fn partial_unpacked_queries_keep_the_remaining_axes_and_normalize_packed_slices() {
    let source = r#"module m;
        logic [3:0] z[1:3][0:2][3:5];
        localparam int N=$bits(z[1][0]);
        localparam int L=$left(z[1][0][3][2:1]);
        logic [12:0] q;
        initial begin : blk
            logic [3:0] y[1:3][0:2][3:5];
            q={N===12, L===1, $bits(y[1][0])===12, $size(y[1][0],2)===4,
               $dimensions(z[1][0])===2, $unpacked_dimensions(z[1][0])===1,
               $left(z[1][0])===3, $right(z[1][0])===5,
               $dimensions(z[1][0][3][2:1])===1, $left(z[1][0][3][2:1])===1,
               $right(z[1][0][3][2:1])===0, $size(y[1][0][3][2:1])===2,
               $bits(z[1][0][3][2:1])===2};
        end
    endmodule"#;
    assert_eq!(execute(source, ["q"]), ["1111111111111"]);
    for expression in [
        "z[1][0]",
        "$bits(z[1][missing])",
        "$bits(z[1][0.5])",
        "$bits(z[1][2:1])",
        "$bits(z[1][0][3][2][1])",
    ] {
        let source = format!(
            "module m; logic [3:0] z[1:3][0:2][3:5]; int q; initial q={expression}; endmodule"
        );
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{expression}"
        );
    }
}

#[test]
fn real_elements_have_a_scalar_bit_size_and_only_arrays_have_dimensions() {
    let source = r#"module m;
        real samples[2:0];
        localparam L=$left(samples);
        logic [7:0] rank, left, count, value_bits, i;
        initial begin
            i=1; rank=$dimensions(samples); left=L;
            count=$size(samples[2:1]); value_bits=$bits(samples[i++]);
        end
    endmodule"#;
    assert_eq!(
        execute(source, ["rank", "left", "count", "value_bits", "i"]),
        ["00000001", "00000010", "00000010", "01000000", "00000001"]
    );
    for query in [
        "$dimensions(real)",
        "$left(r)",
        "$size(a[0])",
        "$bits(a)",
        "$bits(a[0:1])",
    ] {
        let source = format!("module m; real r,a[0:1]; int n; initial n={query}; endmodule");
        assert!(
            VerilogACompiler::default()
                .prepare_testbench_roots(&[("m.sv".into(), source)], SystemVerilog, None)
                .and_then(|unit| unit.compile(Some("m")))
                .is_err(),
            "{query}"
        );
    }
}

#[test]
fn dynamic_dimensions_evaluate_only_the_index_and_return_x_out_of_range() {
    let source = r#"module m;
        logic [4:0] words[1:3];
        logic [7:0] calls;
        logic [6:0] q;
        logic [64:0] dim;
        function automatic [3:0] probe(input [3:0] v);
            begin calls=calls+1; probe=v; end
        endfunction
        initial begin
            calls=0;
            dim=65'h10000000000000001;
            q = {$size(words,probe(2))===5, $dimensions(words[probe(1)])===1,
                $left(words,dim)===32'bx, $left(words,0)===32'bx, $left(words,3)===32'bx,
                $left(words,1'bx)===32'bx, $size(words,probe(1))===3};
        end endmodule"#;
    assert_eq!(execute(source, ["q", "calls"]), ["1111111", "00000010"]);
}
