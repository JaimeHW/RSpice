//! IEEE 1800-2017 11.4.13 and 12.5.4. Both forms require a nonempty list.
use super::*;

impl Parser<'_> {
    pub(super) fn match_inside(&mut self) -> bool {
        if self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("inside") {
            self.advance();
            true
        } else {
            false
        }
    }

    pub(super) fn parse_value_list(&mut self, ranges: bool) -> Result<Vec<Expression>, ParseError> {
        let mut items = Vec::new();
        loop {
            items.push(if ranges && self.check(TokenKind::LBracket) {
                let start = self.current_span();
                self.advance();
                let lower = self.parse_range_endpoint()?;
                self.expect(TokenKind::Colon)?;
                let upper = self.parse_range_endpoint()?;
                self.expect(TokenKind::RBracket)?;
                let span = start.extend(self.previous_span());
                if lower.is_none() && upper.is_none() {
                    return Err(ParseError::expected(
                        "at least one bounded endpoint in an inside range",
                        "[$:$]",
                        span,
                    ));
                }
                Expression::Digital(DigitalExpr::ValueRange(ValueRangeExpr {
                    lower,
                    upper,
                    span,
                }))
            } else {
                self.parse_expression()?
            });
            if !self.match_token(TokenKind::Comma) {
                return Ok(items);
            }
        }
    }

    fn parse_range_endpoint(&mut self) -> Result<Option<Box<Expression>>, ParseError> {
        if self.check(TokenKind::SystemIdentifier) && self.current().text.as_deref() == Some("$") {
            self.advance();
            Ok(None)
        } else {
            self.parse_expression().map(Box::new).map(Some)
        }
    }
}
