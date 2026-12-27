//! IEEE 1800-2017 20.6.2. A type argument has no value expression.
//! Keep parameterized packed dimensions until instance specialization.
use super::*;

impl Parser<'_> {
    pub(super) fn parse_bits(&mut self, start: Span) -> Result<Expression, ParseError> {
        if self.language != SourceLanguage::SystemVerilog {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "SystemVerilog array query".into(),
                    found: "$bits".into(),
                },
                start,
            ));
        }
        self.expect(TokenKind::LParen)?;
        let width = match self.current().kind {
            TokenKind::Reg => Some(1),
            TokenKind::Integer => Some(32),
            TokenKind::Real => Some(64),
            TokenKind::AmsDigital if self.digital_keyword_is("time") => Some(64),
            _ => self.sv_integral().map(|ty| ty.atom_width().unwrap_or(1)),
        };
        let after = self.pos + 1;
        let signing = self.current().kind != TokenKind::Real
            && self
                .tokens
                .get(after)
                .is_some_and(|t| matches!(t.kind, TokenKind::Signed | TokenKind::Unsigned));
        let cast = self
            .tokens
            .get(after + usize::from(signing))
            .is_some_and(|t| t.kind == TokenKind::CastQuote);
        let (name, args) = if let Some(width) = width.filter(|_| !cast) {
            self.advance();
            if signing {
                self.advance();
            }
            if width != 1 || !self.check(TokenKind::LBracket) {
                let end = self.expect(TokenKind::RParen)?.span;
                return Ok(Expression::Number(NumberLit {
                    raw: width.to_string().into(),
                    value: f64::from(width),
                    span: start.extend(end),
                }));
            }
            let mut bounds = Vec::new();
            while let Some(range) = self.parse_optional_vector_range()? {
                bounds.extend([range.msb, range.lsb]);
            }
            (BITS_TYPE, bounds)
        } else {
            ("$bits", vec![self.parse_expression()?])
        };
        let end = self.expect(TokenKind::RParen)?.span;
        Ok(Expression::SystemFunction(SystemFunction {
            name: name.into(),
            args,
            span: start.extend(end),
        }))
    }
}
