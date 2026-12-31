//! IEEE 1800-2017 sections 16.3 and 16.5. Simple immediate assertions run in the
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

    fn property_error(&self, reason: &str) -> ParseError {
        ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: "single-clock concurrent assertion".into(),
                found: reason.into(),
            },
            self.current_span(),
        )
    }

    fn property_delay(&mut self) -> Result<u16, ParseError> {
        if self.check(TokenKind::IntegerLiteral)
            && let Some(text) = self.current().text.as_deref()
            && let Ok(delay) = text.replace('_', "").parse::<u16>()
            && delay <= crate::ast::MAX_PROPERTY_DELAY
        {
            self.advance();
            return Ok(delay);
        }
        Err(self.property_error("expected a finite decimal delay in 0..=4096"))
    }

    /// A macro can parenthesize the entire property. Strip only pairs
    /// enclosing temporal syntax, leaving ordinary parentheses for the
    /// expression parser.
    fn property_groups(&self) -> usize {
        let tokens = &self.tokens[self.pos..];
        let mut groups = tokens
            .iter()
            .take_while(|token| token.kind == TokenKind::LParen)
            .count();
        let mut depth = groups;
        for (i, token) in tokens.iter().enumerate().skip(groups) {
            if groups == 0 {
                break;
            }
            match token.kind {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => {
                    depth -= 1;
                    groups = groups.min(depth);
                }
                TokenKind::OverlappedImplication | TokenKind::NonoverlappedImplication
                    if depth == groups =>
                {
                    return groups;
                }
                TokenKind::LBracket
                    if depth == groups
                        && tokens.get(i + 1).is_some_and(|t| t.kind == TokenKind::Star) =>
                {
                    return groups;
                }
                TokenKind::Semicolon => break,
                _ => (),
            }
        }
        0
    }

    fn terminal_repetition(&mut self, latest: u16) -> Result<u16, ParseError> {
        if !self.match_token(TokenKind::LBracket) {
            return Ok(1);
        }
        self.expect(TokenKind::Star)?;
        let min = self.property_delay()?;
        let max = if self.match_token(TokenKind::Colon) {
            self.property_delay()?
        } else {
            min
        };
        self.expect(TokenKind::RBracket)?;
        if min == 0 || min > max {
            return Err(self.property_error("expected a positive, ordered repetition range"));
        }
        if latest + max - 1 > crate::ast::MAX_PROPERTY_DELAY {
            return Err(self.property_error("delay and repetition exceed 4096 clock ticks"));
        }
        // A terminal Boolean sequence is existential. Every longer
        // alternative starts with the minimal match on the same edge.
        Ok(min)
    }

    pub(super) fn parse_concurrent_assertion(
        &mut self,
        module: &mut Module,
    ) -> Result<(), ParseError> {
        let start = self.current_span();
        let label = if self.labeled_assertion_follows() {
            let name = self.expect_identifier("assertion label")?;
            self.expect(TokenKind::Colon)?;
            Some(name.into())
        } else {
            None
        };
        let assumption = match self.current().text.as_deref() {
            Some("assert") => false,
            Some("assume") => true,
            _ => {
                return Err(self.property_error(
                    "expected assert property or assume property at module scope",
                ));
            }
        };
        self.advance();
        if !self.check(TokenKind::SvReserved) || self.current().text.as_deref() != Some("property")
        {
            return Err(self.property_error("expected property at module scope"));
        }
        self.advance();
        self.expect(TokenKind::LParen)?;
        if !self.match_token(TokenKind::At) {
            return Err(self.property_error("expected one explicit clock"));
        }
        self.expect(TokenKind::LParen)?;
        let edge = if self.match_token(TokenKind::Posedge) {
            EdgeKind::Posedge
        } else if self.match_token(TokenKind::Negedge) {
            EdgeKind::Negedge
        } else {
            return Err(self.property_error("expected posedge or negedge"));
        };
        let clock = Identifier {
            span: self.current_span(),
            name: self.expect_identifier("property clock")?.into(),
        };
        self.expect(TokenKind::RParen)?;
        let disable = if self.match_token(TokenKind::Disable) {
            if !self.check(TokenKind::SvReserved) || self.current().text.as_deref() != Some("iff") {
                return Err(self.property_error("expected iff after disable"));
            }
            self.advance();
            self.expect(TokenKind::LParen)?;
            let expr = self.parse_expression()?;
            self.expect(TokenKind::RParen)?;
            Some(expr)
        } else {
            None
        };
        let mut groups = self.property_groups();
        for _ in 0..groups {
            self.advance();
        }
        let mut first = self.parse_expression()?;
        let mut chain = 0;
        let (antecedent, window, consequent) = loop {
            if !matches!(
                self.current().kind,
                TokenKind::OverlappedImplication | TokenKind::NonoverlappedImplication
            ) {
                break (None, (0, 0), first);
            }
            let offset = u16::from(self.check(TokenKind::NonoverlappedImplication));
            self.advance();
            let (min, max) = if !self.match_token(TokenKind::DoubleHash) {
                (0, 0)
            } else if self.match_token(TokenKind::LBracket) {
                let min = self.property_delay()?;
                self.expect(TokenKind::Colon)?;
                let max = self.property_delay()?;
                if min > max {
                    return Err(self.property_error("reversed clock delay range"));
                }
                self.expect(TokenKind::RBracket)?;
                (min, max)
            } else {
                let delay = self.property_delay()?;
                (delay, delay)
            };
            if max + offset > crate::ast::MAX_PROPERTY_DELAY {
                return Err(self.property_error("combined delay exceeds 4096 clock ticks"));
            }
            // Right-associative a |-> b |-> c starts the inner check
            // only when both a and b match this edge. A false or unknown
            // gate makes that sample vacuous. Delayed outer gates would
            // need separate attempts at different sample points.
            let nested = self.property_groups();
            for _ in 0..nested {
                self.advance();
            }
            groups += nested;
            let next = self.parse_expression()?;
            if !matches!(
                self.current().kind,
                TokenKind::OverlappedImplication | TokenKind::NonoverlappedImplication
            ) {
                break (Some(first), (min + offset, max + offset), next);
            }
            if max + offset != 0 {
                return Err(self.property_error(
                    "chained implications require overlapping, undelayed outer gates",
                ));
            }
            chain += 1;
            if chain >= crate::canonical_ir::digital_properties::MAX_OPERATIONS {
                return Err(self.property_error("too many chained implications"));
            }
            let span = first.span().extend(next.span());
            first = Expression::Binary(BinaryExpr {
                op: BinaryOp::And,
                left: Box::new(first),
                right: Box::new(next),
                span,
            });
        };
        let repeat = self.terminal_repetition(window.1)?;
        for _ in 0..=groups {
            self.expect(TokenKind::RParen)?;
        }
        let failure = if self.match_token(TokenKind::Else) {
            Some(self.parse_digital_statement()?)
        } else if self.match_token(TokenKind::Semicolon) {
            None
        } else {
            return Err(self.property_error("only failure actions are supported"));
        };
        module.properties.push(crate::ast::ConcurrentAssertion {
            assumption,
            label,
            generate_scope: None,
            clock,
            edge,
            disable,
            antecedent,
            consequent,
            window,
            repeat,
            failure,
            span: start.extend(self.previous_span()),
        });
        Ok(())
    }

    pub(super) fn deferred_assertion_follows(&self) -> bool {
        let offset = if self.labeled_assertion_follows() {
            3
        } else {
            1
        };
        self.tokens.get(self.pos + offset).is_some_and(|token| {
            token.kind == TokenKind::Hash
                || (token.kind == TokenKind::SvReserved && token.text.as_deref() == Some("final"))
        })
    }

    // The decision executes immediately. The chosen report site, including
    // its message, remains immutable until the host matures or flushes it.
    fn defer_action(action: &mut DigitalStatement, postponed: bool) -> Result<(), ParseError> {
        use crate::canonical_ir::digital::{DeferredDiagnostic, DigitalSystemCallKind};
        if matches!(action, DigitalStatement::Null(_)) {
            return Ok(());
        }
        if let DigitalStatement::SystemTask(task) = action
            && let Some(diagnostic) = DeferredDiagnostic::from_task(&task.name)
            && matches!(task.args.as_slice(), [Expression::StringLit(text)] if !text.value.contains('%'))
        {
            task.name = DigitalSystemCallKind::DeferredReport {
                postponed,
                diagnostic,
            }
            .name()
            .into();
            return Ok(());
        }
        Err(ParseError::new(
            ParseErrorKind::UnsupportedConstruct {
                context: "deferred immediate assertion".into(),
                found: "action requires $error, $warning or $info with one plain string".into(),
            },
            action.span(),
        ))
    }

    pub(super) fn parse_assertion(&mut self) -> Result<DigitalStatement, ParseError> {
        let statement = self.current_span();
        let label = if self.labeled_assertion_follows() {
            let name = self.expect_identifier("assertion label")?;
            self.expect(TokenKind::Colon)?;
            Some(name.into())
        } else {
            None
        };
        let start = self.current_span();
        let keyword = self.advance().text.clone().expect("assertion keyword");
        let deferred = if self.match_token(TokenKind::Hash) {
            if !self.check(TokenKind::IntegerLiteral) || self.current().text.as_deref() != Some("0")
            {
                return Err(self.unsupported_assertion("expected #0 or final"));
            }
            self.advance();
            Some(false)
        } else if self.check(TokenKind::SvReserved)
            && self.current().text.as_deref() == Some("final")
        {
            self.advance();
            Some(true)
        } else {
            None
        };
        if keyword == "cover" && deferred.is_some() {
            return Err(self.unsupported_assertion("deferred cover"));
        }
        if matches!(
            self.current().text.as_deref(),
            Some("property" | "sequence")
        ) {
            return Err(self.unsupported_assertion("concurrent assertion"));
        }
        let cover = keyword == "cover";
        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;
        // A single internal call counts the evaluation and returns its
        // truth value. It runs before any suspension inside the pass action.
        let condition = if deferred.is_none() {
            use crate::canonical_ir::digital::DigitalSystemCallKind;
            let observation = if cover {
                DigitalSystemCallKind::ImmediateCover
            } else {
                DigitalSystemCallKind::ImmediateCheck {
                    assumption: keyword == "assume",
                    labeled: label.is_some(),
                }
            };
            Expression::SystemFunction(SystemFunction {
                name: observation.name().into(),
                args: vec![condition],
                span: start,
            })
        } else {
            condition
        };

        // action_block ::= statement_or_null | [statement] else statement_or_null.
        // A bare semicolon is the first production. An else after it
        // therefore belongs to an enclosing if or assertion, if any.
        let null = self.check(TokenKind::Semicolon);
        let mut pass = if !cover && self.check(TokenKind::Else) {
            DigitalStatement::Null(start)
        } else {
            self.parse_digital_statement()?
        };
        let mut fail = if cover {
            None
        } else if !null && self.match_token(TokenKind::Else) {
            Some(self.parse_digital_statement()?)
        } else {
            Some(DigitalStatement::SystemTask(SystemFunction {
                name: "$error".into(),
                args: vec![Expression::StringLit(StringLit {
                    value: if deferred.is_some() {
                        format!("deferred {keyword} failed").into()
                    } else {
                        format!("immediate {keyword} failed").into()
                    },
                    span: start,
                })],
                span: start,
            }))
        };
        let span = start.extend(self.previous_span());
        if let Some(postponed) = deferred {
            Self::defer_action(&mut pass, postponed)?;
            if let Some(failure) = &mut fail {
                Self::defer_action(failure, postponed)?;
            }
        }
        let decision = DigitalStatement::Conditional(DigitalConditional {
            qualifier: None,
            condition,
            then_branch: Box::new(pass),
            else_branch: fail.map(Box::new),
            span,
        });
        // Preserve the assertion boundary. In `unique if (a) ... else assert(b)`
        // the assertion must never become a second arm of the unique chain.
        Ok(DigitalStatement::Block(DigitalBlock {
            name: label,
            variables: Vec::new(),
            digital_variables: Vec::new(),
            statements: vec![decision],
            span: statement.extend(span),
        }))
    }
}
