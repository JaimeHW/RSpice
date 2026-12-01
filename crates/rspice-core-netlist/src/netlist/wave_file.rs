//! LTspice's `.WAVE <file> <bits> <rate> <signal>...`: a transient's signals
//! written to a PCM `.wav` file, one channel per signal.
//!
//! The card's limits are the file layout's: 1 to 32 bits a sample, a sample
//! rate from 1 to 4294967295 Hz, and at most 65535 channels. LTspice 26.1.1
//! truncates a fractional bit count (7.6 bits is 7) and rounds a fractional
//! rate (1.5 Hz is 2). The file lands in the deck's folder, as
//! [`DeckFile`] states.

use crate::Value;
use crate::io::deck_file::DeckFile;
use crate::netlist::expr::{BinOpKind, Expr, evaluate, parse_expression};
use crate::netlist::{NetlistSourceLocation, ParamContext};

pub use crate::io::wav::{BITS as WAVE_BITS, MAX_CHANNELS as WAVE_MAX_CHANNELS};

/// One `.WAVE` card.
#[derive(Debug, Clone, PartialEq)]
pub struct WaveFile {
    /// The file, under the deck's folder: the card's name, or what its
    /// string expression evaluated to with the deck's parameters.
    pub file: DeckFile,
    /// Bits a sample, 1 to 32.
    pub bits: u16,
    /// Samples a second.
    pub sample_rate: u32,
    /// Each channel's transient output expression, as the card writes it:
    /// `V(out)`, `I(R1)`, `Ib(Q1)`, or a formula.
    pub channels: Vec<String>,
    /// Where the card is.
    pub origin: NetlistSourceLocation,
}

/// The file name a `{...}` string expression spells, as LTspice spells it:
/// the operands of a chain of `+` are joined as text when any of them is a
/// string, each number in its shortest exact decimal, so `{"run"+r+".wav"}`
/// with r=2.5k is `run2500.wav`. A parenthesised operand is one value:
/// `{"f"+(1+2)}` is `f3`.
pub(crate) fn wave_file_name(text: &str, params: &ParamContext) -> Result<String, String> {
    let expression = parse_expression(text).map_err(|error| error.to_string())?;
    let mut operands = Vec::new();
    let mut spine = &expression;
    while let Expr::BinOp {
        op: BinOpKind::Add,
        left,
        right,
    } = spine
    {
        operands.push(&**right);
        spine = left;
    }
    operands.push(spine);
    operands.reverse();
    let text_of = |operand: &Expr| match operand {
        Expr::StringLiteral(text) => Some(text.clone()),
        Expr::Param(name) => params.get_string(name).map(str::to_owned),
        _ => None,
    };
    if operands.iter().all(|operand| text_of(operand).is_none()) {
        return evaluate(&expression, params)
            .map(number_text)
            .map_err(|error| error.to_string());
    }
    let mut name = String::new();
    for operand in operands {
        match text_of(operand) {
            Some(text) => name.push_str(&text),
            None => name.push_str(&number_text(
                evaluate(operand, params).map_err(|error| error.to_string())?,
            )),
        }
    }
    Ok(name)
}

/// A number as LTspice writes one into a string: its shortest exact decimal,
/// without an exponent (2500, 0.001, 0.3333333333333333).
fn number_text(value: Value) -> String {
    format!("{value}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(text: &str) -> String {
        let mut params = ParamContext::new();
        params.set("r", 2500.0);
        params.set_string("nm", "out");
        wave_file_name(text, &params).expect("the name evaluates")
    }

    #[test]
    fn a_string_expression_joins_its_operands_as_ltspice_does() {
        assert_eq!(name(r#""sx"+r+".wav""#), "sx2500.wav");
        assert_eq!(name(r#"nm+".wav""#), "out.wav");
        assert_eq!(name(r#"1+3+"text""#), "13text");
        assert_eq!(name(r#""f"+(1+2)"#), "f3");
        assert_eq!(name(r#""a"+0.5"#), "a0.5");
        assert_eq!(name(r#""a"+1e-3"#), "a0.001");
        assert_eq!(name(r#""a"+1/3"#), "a0.3333333333333333");
        assert_eq!(name(r#""sub/i.wav""#), "sub/i.wav");
    }
}
