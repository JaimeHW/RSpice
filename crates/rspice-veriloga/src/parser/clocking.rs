//! Named, single-edge clocking blocks (IEEE 1800-2017 14.4, 14.13, 14.16).
use super::*;

#[derive(Debug)]
pub(super) struct Clockvar {
    pub(super) storage: SmolStr,
    pub(super) output: bool,
}

fn storage(module: &mut Module, name: SmolStr, span: Span, event: bool) {
    let init = event.then(|| {
        Expression::Number(NumberLit {
            value: 0.0,
            raw: "0".into(),
            span,
        })
    });
    module.digital_variables.push(DigitalVariableDecl {
        local_packed: None,
        const_lifetime: None,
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

    // The only writable reference to an output is a whole synchronous
    // drive. Ordinary expressions (including nested lvalues) reject it.
    pub(super) fn clock_drive(&mut self) -> Result<Option<DigitalStatement>, ParseError> {
        if self.clockvars.is_empty() || !self.peek_is(TokenKind::Dot) || self.is_root_reference() {
            return Ok(None);
        }
        let saved = self.pos;
        let start = self.current_span();
        let block = self.clock_name("clocking block")?;
        self.advance();
        let field = self.clock_name("clocking output")?;
        let Some(var) = self
            .clockvars
            .get(&(block.name.clone(), field.name))
            .filter(|v| v.output && !self.parameter_scopes.shadows(&block.name))
        else {
            self.pos = saved;
            return Ok(None);
        };
        let target = DigitalLValue::Identifier {
            name: var.storage.clone(),
            span: start.extend(field.span),
        };
        if !self.match_token(TokenKind::Le)
            || matches!(
                self.current().kind,
                TokenKind::At | TokenKind::Hash | TokenKind::Repeat
            )
        {
            return Err(self.unsupported_current(
                "drive a whole clocking output with <= and no intra-assignment control",
            ));
        }
        let value = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;
        Ok(Some(DigitalStatement::NonblockingAssign(DigitalAssign {
            read_modify_write: false,
            target,
            timing: None,
            value,
            span: start.extend(self.previous_span()),
        })))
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
        let mut signals = Vec::new();
        let mut default_input = None;
        let mut default_output = None;
        while !self.sv_word("endclocking") {
            if self.match_token(TokenKind::Default) {
                if default_input.is_some() || default_output.is_some() || !signals.is_empty() {
                    return Err(
                        self.unsupported_current("place one default skew before clocking signals")
                    );
                }
                if self.match_token(TokenKind::Input) {
                    default_input = Some(self.clock_input_skew()?);
                }
                if self.match_token(TokenKind::Output) {
                    self.expect(TokenKind::Hash)?;
                    default_output = Some(Box::new(self.parse_delay_value()?));
                } else if default_input.is_none() {
                    return Err(self.unsupported_current("expected a default input or output skew"));
                }
                self.expect(TokenKind::Semicolon)?;
                continue;
            }
            let output = self.match_token(TokenKind::Output);
            let skew = if output {
                let delay = if self.match_token(TokenKind::Hash) {
                    Some(Box::new(self.parse_delay_value()?))
                } else {
                    default_output.clone()
                };
                ClockingSkew::Output { delay }
            } else {
                self.expect(TokenKind::Input)?;
                let observed = if self.check(TokenKind::Hash) {
                    self.clock_input_skew()?
                } else {
                    default_input.unwrap_or(false)
                };
                ClockingSkew::Input { observed }
            };
            loop {
                let field = self.clock_name("clocking signal")?;
                let source = if self.match_token(TokenKind::Assign_) {
                    self.clock_name("signal sampled or driven by a clocking block")?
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
                    .insert(
                        (name.name.clone(), field.name.clone()),
                        Clockvar {
                            storage: symbol.clone(),
                            output,
                        },
                    )
                    .is_some()
                {
                    return Err(ParseError::expected(
                        "a unique clocking signal",
                        field.name.to_string(),
                        field.span,
                    ));
                }
                storage(module, symbol.clone(), field.span, false);
                module.synthetic_digital.insert(symbol.clone());
                signals.push(ClockingSignal {
                    name: field.name,
                    source,
                    storage: symbol,
                    skew: skew.clone(),
                });
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Semicolon)?;
        }
        if signals.is_empty() {
            return Err(self.unsupported_current("clocking block needs an input or output"));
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
            signals,
        });
        Ok(())
    }
}
