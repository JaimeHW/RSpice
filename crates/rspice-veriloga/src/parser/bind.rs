//! Module checkers attached by a SystemVerilog bind directive.
use super::*;

impl Parser<'_> {
    fn bind_path(&mut self) -> Result<(SmolStr, Span), ParseError> {
        let start = self.current_span();
        let mut path = String::new();
        loop {
            if !self.check(TokenKind::Identifier) {
                return Err(self.unsupported_current("expected a simple name in a bind target"));
            }
            path.push_str(&self.expect_identifier("bind target")?);
            while self.match_token(TokenKind::LBracket) {
                let index = self
                    .current()
                    .text
                    .as_ref()
                    .and_then(|text| text.replace('_', "").parse::<u32>().ok());
                let Some(index) = index.filter(|_| self.check(TokenKind::IntegerLiteral)) else {
                    return Err(self.unsupported_current(
                        "bind target needs a constant unsigned decimal index",
                    ));
                };
                self.advance();
                self.expect(TokenKind::RBracket)?;
                path.push_str(&format!("[{index}]"));
            }
            if !self.match_token(TokenKind::Dot) {
                return Ok((path.into(), start.extend(self.previous_span())));
            }
            path.push('.');
        }
    }

    pub(super) fn parse_bind(&mut self, owner: Option<SmolStr>) -> Result<(), ParseError> {
        let start = self.current_span();
        self.advance();
        let (target, _) = self.bind_path()?;
        let mut instances = Vec::new();
        if self.match_token(TokenKind::Colon) {
            loop {
                instances.push(self.bind_path()?);
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
        }
        let mut checks = self.parse_module_instances()?;
        let span = start.extend(self.previous_span());
        let invalid = |reason: &str| {
            ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "bind".into(),
                    found: reason.into(),
                },
                span,
            )
        };
        if checks.len() != 1 {
            return Err(invalid("expected a single module instance"));
        }
        let checker = checks.pop().expect("one instance");
        if checker.name.is_empty() || checker.array.is_some() {
            return Err(invalid(
                "expected a named checker module instance without dimensions",
            ));
        }
        if checker.parameters.iter().any(|p| {
            p.data_type.is_some()
                || !matches!(p.value, Expression::Identifier(_) | Expression::Number(_))
        }) {
            return Err(invalid(
                "checker overrides must be a parameter name or number",
            ));
        }
        for connection in &checker.connections {
            match connection {
                Connection::Named {
                    signal: Some(Expression::Identifier(_)),
                    ..
                }
                | Connection::Ordered {
                    signal: Some(Expression::Identifier(_)),
                    ..
                }
                | Connection::Named {
                    syntax: NamedPortSyntax::Implicit | NamedPortSyntax::Wildcard,
                    ..
                } => {}
                _ => return Err(invalid("checker ports require simple signal names")),
            }
        }
        self.binds.push(BindDirective {
            owner,
            target,
            instances,
            checker,
            span,
        });
        Ok(())
    }
}
