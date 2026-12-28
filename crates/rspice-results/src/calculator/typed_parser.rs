//! Reads an expression typed on the Results page, whose numbers mean what the
//! page prints: `10M` is ten million, as `10 MHz` beside it is ten megahertz.
//! What a deck states is read by [`super::spice_parser`].

use crate::calculator::ast::CalculatorExpr;
use crate::calculator::parser as syntax;
pub use crate::calculator::parser::ParseError;
use crate::spice_value::parse_typed_literal;

pub fn try_parse(input: &str) -> Result<CalculatorExpr, ParseError> {
    syntax::try_parse(input, parse_typed_literal)
}

#[cfg(test)]
mod tests {
    use super::try_parse;
    use crate::calculator::spice_parser;

    /// A bare `M` is mega here and milli in a deck, whose spelling of the
    /// same number both read alike. A node called `1M` stays a node.
    #[test]
    fn a_typed_m_is_mega() {
        for (typed, deck) in [
            ("10M", "10Meg"),
            ("V(out)*10M+2m", "V(out)*10Meg+2m"),
            ("bandwidth(V(1M), 1.5M)", "bandwidth(V(1M), 1.5Meg)"),
            ("10MHz", "10MHz"),
        ] {
            assert_eq!(try_parse(typed), spice_parser::try_parse(deck), "{typed}");
            assert_eq!(try_parse(deck), spice_parser::try_parse(deck), "{deck}");
        }
    }
}
