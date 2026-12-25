# Integral powers with negative exponents

The nine differences in the fixed-seed stream come from two behaviors of Icarus 13.0 (stable, `v13_0-dirty`). RSpice returned the required results on all nine. No arithmetic change is warranted.

[IEEE 1364-2005 §5.1.5 and Table 5-6](https://www-inst.eecs.berkeley.edu/~eecs151/sp20/files/verilog/verilog-std-1364-2005.pdf#page=75) specify that the exponent keeps its own type and width. An integral negative power of a base with magnitude greater than one returns zero. Unity stays one. Signed minus one raised to an odd power stays minus one. For integral zero with negative exponent, every result bit is X. [Table 5-22](https://www-inst.eecs.berkeley.edu/~eecs151/sp20/files/verilog/verilog-std-1364-2005.pdf#page=93) accounts for expression widths. The two casts in the table below use signed 69-bit `m = -76536633611536840005` and signed 73-bit `k = -1422880216691048669983`.

The [reduced runtime cases](../../../crates/rspice-core/tests/veriloga/fixtures/power.v) appear in the same order as the [original contexts](../../../crates/rspice-core/tests/veriloga/fixtures/power-context.v). The latter preserve unknowns, high impedance, casts, shifts, comparisons and assignment widths. The results below use Verilog notation for the exact reduced vectors and complete outputs.

| Stream ID | Reduced operands | Expected power | Icarus 13 | Complete expected result | Explanation |
| --- | --- | --- | --- | --- | --- |
| 2085 | unsigned 3 ** signed −404 | 2'b00 | 2'b01 | 80'd1 | The comparison with zero succeeds. The other side is also true, since a concatenation containing X is case-unequal to a known Boolean. |
| 2392 | unsigned logical one ** signed m | 80'd1 | 80'd0 | 80'd1 | The base is true and receives the assignment width. |
| 2418 | unsigned 255 ** signed −2 | 8'b00000000 | 8'b00000001 | 80'd0 | The power is smaller than the true self-comparison. |
| 2686 | unsigned 15 ** signed −5 | 4'b0000 | 4'b1111 | 80'd397 | The AND is false. The difference −7 − (−404) shifts by zero. |
| 3037 | unsigned 15 ** signed −1 | 4'b0000 | 4'b1111 | 80'd0 | The signed cast follows the power. The quotient 1/235 is zero. |
| 3643 | unsigned 31 ** signed k | 5'b00000 | 5'b11111 | 80'd0 | The true branch shifts to zero and the zero reduction equals the power. |
| 3827 | unsigned 31 ** signed −7 | 5'b00000 | 5'b11111 | 7'b0000000 | Five-bit XNOR with 31 produces zero and the greater-than test fails. |
| 5001 | unsigned 31 ** signed −1 | 5'b00000 | 5'b11111 | 7'b1111111 | Shifting 1241 by zero leaves the outer shift large. Subtract one from zero modulo 128. |
| 5218 | signed −1 ** signed k | 80'hffffffffffffffffffff | 80'd0 | 80'h00042628bec2dfe03544 | The 80-bit signed base remains −1 under an odd exponent. Subtract signed m. |

[The Icarus v13 evaluator](https://github.com/steveicarus/iverilog/blob/dfeee909ed9f20b4870dd93423156c0170c0e1ff/vvp/vthread.cc#L4815-L4860) invokes a [signed conversion limited to 32 bits](https://github.com/steveicarus/iverilog/blob/dfeee909ed9f20b4870dd93423156c0170c0e1ff/vvp/vvp_net.cc#L2145-L2161) for negative exponents. It thus interprets narrow unsigned all-ones bases as −1 in seven cases. The two 80-bit bases fail conversion, leaving zero. The emitted VVP for all nine reductions uses `%pow/s`. The [newer compiler source](https://github.com/steveicarus/iverilog/blob/eb2f75a2a2dc3ef110a323b0e32b08f162b05eae/tgt-vvp/eval_vec4.c#L124-L139) pads unsigned operands, so a later release can agree with more reference results. [slang's integer evaluator](https://github.com/MikePopoloski/slang/blob/0f471e136aa5fc81b43630e1e81f6324e570ebfc/source/numeric/SVInt.cpp#L871-L908) also checks the signs independently. These last two comparisons are source reviews.

## Reproduction

Run `cargo test --locked -p rspice-core --features veriloga --test veriloga digital_power` and repeat with `veriloga-native`. Both test cases run in source and reverse Active order. The [test](../../../crates/rspice-core/tests/veriloga/digital_power.rs) additionally checks zero, X/Z, unity, parity and an unsigned exponent with the same bits as signed −2.

For the original 5,250 expressions and 5,250 product controls run these commands with the Icarus binary directory on PATH. Use a Rust driver taking a single input filename and printing the HDL output with `--api`, or omit that flag for the CLI.

```sh
node tools/ci/veriloga_followup/power.cjs ./rspice ./iverilog ./vvp
node tools/ci/veriloga_followup/power.cjs ./rspice ./iverilog ./vvp --replace-power
```

The generator checks every row, including the nine complete expressions against an independent BigInt calculation. A different RSpice answer, an unclassified tool discrepancy, or any product mismatch fails the run.
