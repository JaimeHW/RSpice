//! IEEE 1800-2017 section 16.3. Simple immediate assertions run in the
//! current process. Reuse normal condition truth, action scheduling,
//! and the existing source-mapped severity task for implicit failures.
use super::*;

impl Parser<'_> {
    pub(super) fn assertion_follows(&self) -> bool {
        self.check(TokenKind::SvReserved)
            && matches!(
                self.current().text.as_deref(),
                Some("assert" | "assume" | "cover")
            )
    }

    pub(super) fn labeled_assertion_follows(&self) -> bool {
        matches!(
            self.current().kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        ) && self.peek_is(TokenKind::Colon)
            && self.tokens.get(self.pos + 2).is_some_and(|token| {
                token.kind == TokenKind::SvReserved
                    && matches!(token.text.as_deref(), Some("assert" | "assume" | "cover"))
            })
    }

    pub(super) fn unsupported_assertion(&self, reason: &str) -> ParseError {
        ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: "simple immediate assertions".into(),
                found: reason.into(),
            },
            self.current_span(),
        )
    }

    pub(super) fn parse_assertion(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        let keyword = self.advance().text.clone().expect("assertion keyword");
        if self.check(TokenKind::Hash) || self.check(TokenKind::Final) {
            return Err(self.unsupported_assertion("deferred immediate assertion"));
        }
        if matches!(
            self.current().text.as_deref(),
            Some("property" | "sequence")
        ) {
            return Err(self.unsupported_assertion("concurrent assertion"));
        }
        if keyword == "cover" {
            return Err(self.unsupported_assertion("immediate cover"));
        }
        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;

        // action_block ::= statement_or_null | [statement] else statement_or_null.
        // A bare semicolon is the first production. An else after it
        // therefore belongs to an enclosing if or assertion, if any.
        let null = self.check(TokenKind::Semicolon);
        let pass = if self.check(TokenKind::Else) {
            DigitalStatement::Null(start)
        } else {
            self.parse_digital_statement()?
        };
        let fail = if !null && self.match_token(TokenKind::Else) {
            self.parse_digital_statement()?
        } else {
            DigitalStatement::SystemTask(SystemFunction {
                name: "$error".into(),
                args: vec![Expression::StringLit(StringLit {
                    value: format!("immediate {keyword} failed").into(),
                    span: start,
                })],
                span: start,
            })
        };
        let span = start.extend(self.previous_span());
        let decision = DigitalStatement::Conditional(DigitalConditional {
            qualifier: None,
            condition,
            then_branch: Box::new(pass),
            else_branch: Some(Box::new(fail)),
            span,
        });
        // Preserve the assertion boundary. In `unique if (a) ... else assert(b)`
        // the assertion must never become a second arm of the unique chain.
        Ok(DigitalStatement::Block(DigitalBlock {
            name: None,
            variables: Vec::new(),
            digital_variables: Vec::new(),
            statements: vec![decision],
            span,
        }))
    }
}
