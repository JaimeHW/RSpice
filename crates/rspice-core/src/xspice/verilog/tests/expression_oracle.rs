//! Deterministic SystemVerilog expression corpus v1, independent of
//! the simulator's value representation and expression sizing routines.

use super::both_sv_orders;
use std::fmt::Write;

struct Generator(u64);

impl Generator {
    fn draw(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize
    }

    fn word(&mut self, width: usize) -> String {
        let alphabet = match self.draw() % 4 {
            0 => b"01xz".as_slice(),
            1 => b"000111xz",
            _ => b"01",
        };
        (0..width)
            .map(|_| alphabet[self.draw() % alphabet.len()] as char)
            .collect()
    }
}

fn extend(bits: &str, width: usize, signed: bool) -> String {
    let fill = if signed { &bits[..1] } else { "0" };
    fill.repeat(width - bits.len()) + bits
}

// Both comparison operands have the width of the larger one, independent of
// the result context. Only two signed operands trigger sign extension here.
fn wildcard(a: &str, b: &str, negated: bool) -> char {
    let mut unknown = false;
    for (x, y) in a.chars().zip(b.chars()) {
        match (x, y) {
            (_, 'x' | 'z') => (),
            ('x' | 'z', _) => unknown = true,
            _ if x != y => return if negated { '1' } else { '0' },
            _ => (),
        }
    }
    if unknown {
        'x'
    } else if negated {
        '0'
    } else {
        '1'
    }
}

fn expected(op: usize, a: &str, b: &str, signed: bool, width: usize) -> String {
    let n = a.len().max(b.len());
    let x = extend(a, n, signed);
    let y = extend(b, n, signed);
    match op {
        0 | 1 => extend(&wildcard(&x, &y, op == 1).to_string(), width, false),
        2 => extend(if x == y { "1" } else { "0" }, width, false),
        3 => {
            // $clog2 is self-determined and treats the argument as unsigned.
            // Like CIRCT and Icarus, propagate X/Z rather than clearing it.
            if a.contains(['x', 'z']) {
                return "x".repeat(width);
            }
            let significant = a.trim_start_matches('0');
            let log = significant.len().saturating_sub(1)
                + usize::from(significant.matches('1').count() > 1);
            format!("{log:0width$b}")
        }
        // IEEE 1800-2017 Table 11-20 maps even a pair of Z bits to X.
        4 => extend(a, width, signed)
            .chars()
            .zip(extend(b, width, signed).chars())
            .map(|(l, r)| if l == r && l != 'z' { l } else { 'x' })
            .collect(),
        5 => {
            let number = |word| u32::from_str_radix(&extend(word, width, signed), 2);
            let (Ok(l), Ok(r)) = (number(a), number(b)) else {
                return "x".repeat(width);
            };
            let sum = (l + r) % (1 << width);
            format!("{sum:0width$b}")
        }
        _ => unreachable!(),
    }
}

fn batch(rng: &mut Generator, width: usize, count: usize) -> (String, String) {
    let narrow = width / 2;
    let msb = width - 1;
    let mut sv = format!("module tb;\nlogic [{msb}:0] live;\n");
    let mut body = String::from("initial begin\n");
    let mut checks = String::new();
    for (prefix, w) in [("n", narrow), ("w", width)] {
        for s in ["", "s"] {
            let sign = if s.is_empty() { "" } else { "signed " };
            writeln!(sv, "logic {sign}[{}:0] {prefix}{s}a, {prefix}{s}b;", w - 1).unwrap();
        }
    }
    for j in 0..count {
        let op = j % 6;
        let mut operand = |name| {
            let (prefix, w) = if rng.draw() & 1 == 0 {
                ("n", narrow)
            } else {
                ("w", width)
            };
            let s = if rng.draw() & 1 == 0 { "" } else { "s" };
            let value = rng.word(w);
            let ident = format!("{prefix}{s}{name}");
            let literal = format!("{w}'{s}b{value}");
            writeln!(body, "{ident}={literal};").unwrap();
            (ident, literal, value, !s.is_empty())
        };
        let (a, lhs, x, sa) = operand('a');
        let (b, rhs, y, sb) = operand('b');
        let expr = |l: &str, r: &str| match op {
            0 => format!("{l} ==? {r}"),
            1 => format!("{l} !=? {r}"),
            2 => format!("{l} === {r}"),
            3 => format!("$clog2({l})"),
            4 => format!("1'bx ? {l} : {r}"),
            _ => format!("{l} + {r}"),
        };
        writeln!(
            sv,
            "localparam logic [{msb}:0] f{j} = {};",
            expr(&lhs, &rhs)
        )
        .unwrap();
        writeln!(
            body,
            "live={}; $display(\"%b %b\", f{j},live);",
            expr(&a, &b)
        )
        .unwrap();
        let value = expected(op, &x, &y, sa && sb, width);
        writeln!(checks, "{value} {value}").unwrap();
    }
    sv.push_str(&body);
    sv.push_str("end\nendmodule\n");
    (sv, checks)
}

#[test]
fn generated_constants_and_live_expressions_share_independent_bit_results() {
    for (width, seed, total, digest) in [
        (
            9,
            26838,
            4380,
            "047ecb07e1996d67e683eeafaac1b08ad6fe80135de872ed50c90763e1c76a73",
        ),
        (
            19,
            2008,
            2058,
            "60d64f0754a710d388a52aa27a1391ec4b9f2a05500ee0f246f2243d4de04961",
        ),
    ] {
        let mut rng = Generator(seed);
        let mut hash = blake3::Hasher::new();
        for offset in (0..total).step_by(96) {
            let (sv, checks) = batch(&mut rng, width, (total - offset).min(96));
            hash.update(sv.as_bytes()).update(checks.as_bytes());
            let result = both_sv_orders(&sv);
            if result != checks {
                let j = result.lines().zip(checks.lines()).position(|(a, b)| a != b);
                let expr = j.and_then(|j| sv.lines().nth(j + 6));
                assert_eq!(
                    result, checks,
                    "width {width} seed {seed} offset {offset} at {expr:?}"
                );
            }
        }
        assert_eq!(hash.finalize().to_hex().as_str(), digest);
    }
}

/// In §11.4.6 only the RHS wildcards are ignored. A known mismatch
/// still decides the comparison even alongside an unresolved bit.
/// §20.8.1 uses the argument's unsigned value at its own width. This
/// catches differences in pyslang 11 (mixed masks and unknown $clog2)
/// and Icarus 13 (constant $clog2 of a negative value and Z/Z merge).
#[test]
fn mixed_wildcards_clog2_and_ambiguous_merge_reductions() {
    let trace = both_sv_orders(
        r#"module tb;
  localparam logic [2:0] A=3'b00x;
  localparam logic signed [3:0] N=4'sb1000;
  localparam logic [3:0] F={A ==? 3'b1x0,A !=? 3'b1x0,A ==? 3'b00?,A ==? 3'b000};
  localparam logic [3:0] C=$clog2(N), U=$clog2(A);
  localparam logic [2:0] M=1'bx ? 3'bz01:3'bz00;
  logic [2:0] a;
  logic signed [3:0] v;
  logic [3:0] c,u;
  logic sel;
  initial begin
    a=A; v=N; sel='x;
    c=$clog2(v); u=$clog2(a);
    $display("%b %b %b %b", F,C,U,M);
    $display("%b %b %b %b", {a ==? 3'b1x0,a !=? 3'b1x0,a ==? 3'b00?,a ==? 3'b000},
             c,u,sel ? 3'bz01 : 3'bz00);
  end
endmodule"#,
    );
    assert_eq!(trace, "011x 0011 xxxx x0x\n".repeat(2));
}
