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
