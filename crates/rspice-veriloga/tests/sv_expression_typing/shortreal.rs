use super::*;

#[test]
fn case_uses_shortreal_precision_until_a_full_real_operand_participates() {
    let source = r#"module m;
        logic [31:0] word;
        logic [5:0] result;
        initial begin
            word = 32'h4b800000;
            result = '0;
            case ($bitstoshortreal(word))
                16777217: result[0] = 1;
            endcase
            case (16777217)
                $bitstoshortreal(word): result[1] = 1;
            endcase
            case ($bitstoshortreal(word) + 1)
                16777216: result[2] = 1;
            endcase
            case ($bitstoshortreal(word)) inside
                [16777217:16777218]: result[3] = 1;
            endcase
            case ($bitstoshortreal(word))
                16777217, 0.0: result[4] = 1;
            endcase
            case ($bitstoshortreal(word) + 1) inside
                16777217, 0.0: result[5] = 1;
            endcase
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["101111"]);
}

#[test]
fn shortreal_membership_converts_array_entries_like_individual_elements() {
    let source = r#"module m;
        int values[1];
        logic [5:0] result;
        function automatic logic local_match();
            int words[1];
            words[0] = -16777217;
            return $bitstoshortreal(32'hcb800000) inside {words};
        endfunction
        initial begin
            values[0] = 16777217;
            result = '0;
            result[0] = $bitstoshortreal(32'h4b800000) inside {values};
            result[1] = $bitstoshortreal(32'h4b800000) inside {values[0]};
            result[2] = $bitstoshortreal(32'h4b800000) inside {values, 0.0};
            result[3] = 16777217.0 inside {values};
            case ($bitstoshortreal(32'h4b800000)) inside
                values: result[4] = 1;
                default: result[4] = 0;
            endcase
            result[5] = local_match();
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111011"]);
}

#[test]
fn shortreal_patterns_have_fixed_width_and_are_not_integer_casts() {
    let source = r#"module m;
        logic [10:0] result;
        logic signed [7:0] neg;
        logic [31:0] word;
        initial begin
            neg=-1;
            word=32'h3fc00000;
            result={
                $shortrealtobits(1.5)===word,
                $bitstoshortreal(word)==1.5,
                $shortrealtobits(neg)===32'hbf800000,
                $shortrealtobits(32'hffffffff)===32'h4f800000,
                $shortrealtobits($bitstoshortreal(neg))===32'hffffffff,
                $shortrealtobits($bitstoshortreal(8'hff))===32'hff,
                $shortrealtobits($bitstoshortreal(32'hfxz00000))===32'hf0000000,
                $bits($shortrealtobits(1.0))==32,
                $bits($bitstoshortreal(word))==32,
                $bits(-$bitstoshortreal(word)+1)==32,
                $bits(1.0+$bitstoshortreal(word))==64
            };
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["11111111111"]);
}

#[test]
fn shortreal_rounds_nearest_even_and_keeps_ieee_payloads() {
    let source = r#"module m;
        logic [9:0] result;
        initial result={
            $shortrealtobits($bitstoreal(64'h3ff0000010000000))===32'h3f800000,
            $shortrealtobits($bitstoreal(64'h3ff0000030000000))===32'h3f800002,
            $shortrealtobits($bitstoreal(64'h7fefffffffffffff))===32'h7f800000,
            $realtobits($bitstoshortreal(32'h00000001))===64'h36a0000000000000,
            $shortrealtobits($bitstoshortreal(32'h80000000))===32'h80000000,
            $shortrealtobits($bitstoshortreal(32'h7f800000))===32'h7f800000,
            $shortrealtobits($bitstoshortreal(32'hff800000))===32'hff800000,
            $shortrealtobits($bitstoshortreal(32'h7f800055))===32'h7f800055,
            $shortrealtobits($bitstoshortreal(32'hffc00041))===32'hffc00041,
            $shortrealtobits($bitstoreal(64'h7ff0000000000001))===32'h7fc00000
        };
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111"]);
}

#[test]
fn shortreal_bits_in_parameters_match_the_runtime_path() {
    let source = "module m;
        localparam logic [31:0] W=$shortrealtobits(-1.25);
        localparam real R=$bitstoshortreal(W);
        localparam int N=$bits($bitstoshortreal(W));
        logic [3:0] result;
        initial result={W==32'hbfa00000,R==-1.25,N==32,$shortrealtobits(R)==W};
        endmodule";
    assert_eq!(execute(source, ["result"]), ["1111"]);
}

#[test]
fn shortreal_bit_functions_require_one_argument_and_systemverilog() {
    use rspice_veriloga::ast::SourceLanguage::Verilog2005;
    let compiler = VerilogACompiler::default();
    for name in ["$shortrealtobits", "$bitstoshortreal"] {
        for (file, arguments, message) in [
            ("m.sv", "", "takes 1 argument"),
            ("m.sv", "1,2", "takes 1 argument"),
            ("m.v", "1", "SystemVerilog shortreal conversion"),
        ] {
            let source = format!("module m; initial $display({name}({arguments})); endmodule");
            let error = compiler
                .prepare_testbench_roots(&[(file.into(), source)], Verilog2005, None)
                .and_then(|unit| unit.compile(Some("m")))
                .unwrap_err()
                .to_string();
            assert!(error.contains(message), "{file} {name}: {error}");
        }
    }
}

#[test]
fn wide_integers_round_directly_to_binary32() {
    let source = r#"module m;
        logic signed [159:0] n;
        logic [8:0] result;
        initial begin
            n=-160'sh1000001000000001;
            result={
                $shortrealtobits(65'h1000001000000001)==32'h5d800001,
                $shortrealtobits(65'h1000001000000000)==32'h5d800000,
                $shortrealtobits(65'h1000000fffffffff)==32'h5d800000,
                $shortrealtobits(n)==32'hdd800001,
                $shortrealtobits(1025'd1 << 1024)==32'h7f800000,
                $shortrealtobits(-160'sd1 <<< 128)==32'hff800000,
                $shortrealtobits(129'sh100000000000000000000000000000000)==32'hff800000,
                $shortrealtobits(8'sb1xxzz001)==32'hc2fe0000,
                $shortrealtobits(8'sbx0z01011)==32'h41300000
            };
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["111111111"]);
}

#[test]
fn operands_use_single_precision_until_a_real_context_promotes_the_expression() {
    let source = r#"module m;
        localparam A=$bitstoshortreal(32'h3f800000);
        localparam B=$bitstoshortreal(32'h33800000);
        localparam C=A+B;
        localparam real D=A+B;
        logic [31:0] word;
        logic [9:0] result;
        initial begin
            word=32'h3f800000;
            result={
                $bits(A)==32,
                $bits(C)==32,
                $bits(D)==64,
                C==1,
                D>1.0,
                $shortrealtobits($bitstoshortreal(word)+B-1)==0,
                $shortrealtobits(A+B-1.0)==32'h33800000,
                $realtobits(A+B)==64'h3ff0000010000000,
                $shortrealtobits((word?A+B:0)-A)==0,
                ($bitstoshortreal(word)+B)==1
            };
        end
    endmodule"#;
    assert_eq!(execute(source, ["result"]), ["1111111111"]);
}
