//! IEEE 1800-2017 20.6.2 and 20.7. A type argument has no value expression.
//! Keep parameterized packed dimensions until instance specialization.
use super::*;

impl Parser<'_> {
    pub(super) fn parse_type_query(
        &mut self,
        name: SmolStr,
        start: Span,
    ) -> Result<Expression, ParseError> {
        if self.language != SourceLanguage::SystemVerilog {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "SystemVerilog array query".into(),
                    found: name.to_string(),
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
        let query = ArrayQuery::from_name(&name);
        let operand = if let Some(width) = width.filter(|_| !cast) {
            if query.is_some() && self.current().kind == TokenKind::Real {
                return Err(self.error(ParseErrorKind::SvRefused(
                    "an array query requires an array or integral type".into(),
                )));
            }
            let span = self.current().span;
            self.advance();
            if signing {
                self.advance();
            }
            if query.is_none() && (width != 1 || !self.check(TokenKind::LBracket)) {
                let end = self.expect(TokenKind::RParen)?.span;
                return Ok(Expression::Number(NumberLit {
                    raw: width.to_string().into(),
                    value: f64::from(width),
                    span: start.extend(end),
                }));
            }
            let mut bounds = Vec::new();
            if width == 1 {
                while let Some(range) = self.parse_optional_vector_range()? {
                    bounds.extend([range.msb, range.lsb]);
                }
            } else {
                bounds.extend([width - 1, 0].map(|n| {
                    Expression::Number(NumberLit {
                        value: f64::from(n),
                        raw: n.to_string().into(),
                        span,
                    })
                }));
            }
            let mut ty = SystemFunction {
                name: BITS_TYPE.into(),
                args: bounds,
                span: span.extend(self.previous_span()),
            };
            if query.is_none() {
                let end = self.expect(TokenKind::RParen)?.span;
                ty.span = start.extend(end);
                return Ok(Expression::SystemFunction(ty));
            }
            Expression::SystemFunction(ty)
        } else {
            self.parse_expression()?
        };
        let mut args = vec![operand];
        if query.is_some_and(ArrayQuery::accepts_dimension) && self.check(TokenKind::Comma) {
            self.advance();
            args.push(self.parse_expression()?);
        }
        let end = self.expect(TokenKind::RParen)?.span;
        Ok(Expression::SystemFunction(SystemFunction {
            name,
            args,
            span: start.extend(end),
        }))
    }
}
