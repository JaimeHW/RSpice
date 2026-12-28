//! Named, single-edge clocking blocks (IEEE 1800-2017 14.4, 14.13).
use super::*;

fn storage(module: &mut Module, name: SmolStr, span: Span, event: bool) {
    let init = event.then(|| {
        Expression::Number(NumberLit {
            value: 0.0,
            raw: "0".into(),
            span,
        })
    });
    module.digital_variables.push(DigitalVariableDecl {
        kind: if event {
            DigitalVariableKind::Event
        } else {
            DigitalVariableKind::Reg
        },
        signedness: Signedness::Unsigned,
        range: None,
        items: vec![DigitalDeclItem {
            name,
            dimensions: Vec::new(),
            init,
            span,
        }],
        span,
    });
}

impl Parser<'_> {
    // Explicit #0 samples live values in Observed. The default #1step
    // uses the sample from immediately before the clock's time slot.
    fn clock_input_skew(&mut self) -> Result<bool, ParseError> {
        self.expect(TokenKind::Hash)?;
        if self.match_token(TokenKind::OneStep) {
            return Ok(false);
        }
        if self.check(TokenKind::IntegerLiteral) && self.current().text.as_deref() == Some("0") {
            self.advance();
            return Ok(true);
        }
        Err(self.unsupported_current("clocking input skew must be #1step or #0"))
    }

    fn clock_name(&mut self, context: &str) -> Result<Identifier, ParseError> {
        let span = self.current_span();
        Ok(Identifier {
            name: self.expect_identifier(context)?.into(),
            span,
        })
    }

    pub(super) fn parse_clocking(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.advance();
        let name = self.clock_name("clocking block name")?;
        self.expect(TokenKind::At)?;
        self.expect(TokenKind::LParen)?;
        let edge = if self.match_token(TokenKind::Posedge) {
            EdgeKind::Posedge
        } else if self.match_token(TokenKind::Negedge) {
            EdgeKind::Negedge
        } else {
            return Err(self.unsupported_current("clocking block expects posedge or negedge"));
        };
        let clock = self.clock_name("clocking signal")?;
        self.expect(TokenKind::RParen)?;
        self.expect(TokenKind::Semicolon)?;
        storage(module, name.name.clone(), name.span, true);
        let mut inputs = Vec::new();
        let mut default = None;
        while !self.sv_word("endclocking") {
            if self.match_token(TokenKind::Default) {
                if default.is_some() || !inputs.is_empty() {
                    return Err(
                        self.unsupported_current("place one default skew before clocking inputs")
                    );
                }
                self.expect(TokenKind::Input)?;
                default = Some(self.clock_input_skew()?);
                self.expect(TokenKind::Semicolon)?;
                continue;
            }
            if !self.match_token(TokenKind::Input) {
                return Err(self.unsupported_current("expected a clocking input or endclocking"));
            }
            let observed = if self.check(TokenKind::Hash) {
                self.clock_input_skew()?
            } else {
                default.unwrap_or(false)
            };
            loop {
                let field = self.clock_name("clocking input")?;
                let source = if self.match_token(TokenKind::Assign_) {
                    self.clock_name("signal sampled by a clocking input")?
                } else {
                    field.clone()
                };
                let symbol = loop {
                    let candidate: SmolStr =
                        format!("$rspice_clockvar_{}", self.next_reference_id).into();
                    self.next_reference_id += 1;
                    if !self.authored_identifiers.contains(&candidate)
                        && self.reserved_names.insert(candidate.clone())
                    {
                        break candidate;
                    }
                };
                if self
                    .clockvars
                    .insert((name.name.clone(), field.name.clone()), symbol.clone())
                    .is_some()
                {
                    return Err(ParseError::expected(
                        "a unique clocking input",
                        field.name.to_string(),
                        field.span,
                    ));
                }
                storage(module, symbol.clone(), field.span, false);
                module.synthetic_digital.insert(symbol.clone());
                inputs.push(ClockingInput {
                    source,
                    storage: symbol,
                    observed,
                });
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Semicolon)?;
        }
        if inputs.is_empty() {
            return Err(self.unsupported_current("clocking block needs an input"));
        }
        self.advance();
        if self.match_token(TokenKind::Colon) {
            let label = self.clock_name("clocking block end label")?;
            if label.name != name.name {
                return Err(ParseError::expected(
                    name.name.to_string(),
                    label.name.to_string(),
                    label.span,
                ));
            }
        }
        module.clocking.push(ClockingBlock {
            name,
            clock,
            edge,
            inputs,
        });
        Ok(())
    }
}
