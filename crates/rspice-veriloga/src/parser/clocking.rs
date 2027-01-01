//! Named, single-edge clocking blocks (IEEE 1800-2017 14.4, 14.13, 14.16).
use super::*;

#[derive(Debug)]
pub(super) enum DefaultClocking {
    Forward(Identifier),
    Declared(Identifier),
}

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
                "drive a whole clocking output with <= and an optional cycle delay",
            ));
        }
        let timing = if self.check(TokenKind::DoubleHash) {
            Some(self.cycle_control(block)?)
        } else {
            None
        };
        let value = self.parse_expression()?;
        self.expect(TokenKind::Semicolon)?;
        Ok(Some(DigitalStatement::NonblockingAssign(DigitalAssign {
            read_modify_write: false,
            target,
            timing,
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

    pub(super) fn default_cycle_control(&mut self) -> Result<TimingControl, ParseError> {
        // Default clocking is a property of the entire module or interface.
        // Look ahead only on its first use before the declaration.
        if self.default_clocking.is_none() {
            let offset = self.tokens[self.pos..]
                .windows(3)
                .take_while(|seq| {
                    seq[0].kind != TokenKind::Endmodule
                        && !(seq[0].kind == TokenKind::SvReserved
                            && seq[0].text.as_deref() == Some("endinterface"))
                })
                .position(|seq| {
                    seq[0].kind == TokenKind::Default
                        && seq[1].kind == TokenKind::SvReserved
                        && seq[1].text.as_deref() == Some("clocking")
                });
            let Some(offset) = offset else {
                return Err(self.unsupported_current("## requires a default clocking block"));
            };
            let saved = self.pos;
            self.pos += offset + 2;
            let name = if self.check(TokenKind::At) {
                Identifier {
                    name: self.clocking_storage_name(),
                    span: self.previous_span(),
                }
            } else {
                self.clock_name("clocking block name")?
            };
            self.pos = saved;
            self.default_clocking = Some(DefaultClocking::Forward(name));
        }
        let (DefaultClocking::Forward(name) | DefaultClocking::Declared(name)) =
            self.default_clocking.as_ref().expect("default clocking");
        self.cycle_control(name.clone())
    }

    // Keep the count as an expression. A cycle delay samples it once, at
    // the suspension point or when capturing a synchronous output drive.
    fn cycle_control(&mut self, block: Identifier) -> Result<TimingControl, ParseError> {
        let start = self.current_span();
        self.expect(TokenKind::DoubleHash)?;
        let count = match self.current().kind {
            TokenKind::IntegerLiteral => self.parse_primary_atom()?,
            TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                Expression::Identifier(self.clock_name("clock cycle count")?)
            }
            TokenKind::LParen => {
                self.advance();
                let value = self.parse_expression()?;
                self.expect(TokenKind::RParen)?;
                value
            }
            _ => {
                return Err(ParseError::expected(
                    "a clock cycle count",
                    self.current().describe(),
                    self.current_span(),
                ));
            }
        };
        let span = start.extend(self.previous_span());
        Ok(TimingControl::Event(EventControl {
            repeat: Some(count),
            cycle: true,
            sensitivity: Sensitivity::Explicit(vec![EventTerm {
                edge: None,
                // The implicit sensitivity refers to the default declaration,
                // which may follow a procedural cycle delay in source order.
                span: block.span,
                signal: Expression::Identifier(block),
            }]),
            span,
        }))
    }

    // The event is the clocking prefix of the written name. Resolve the
    // same instance and modport independently for the wait and the drive.
    pub(super) fn hierarchical_cycle_control(
        &mut self,
        target: &DigitalLValue,
    ) -> Result<TimingControl, ParseError> {
        if let DigitalLValue::Identifier { name, .. } = target
            && let Some(path) = self.hierarchical_names.get_mut(name)
            && path.branch.is_none()
            && path.segments.len() >= 3
        {
            let mut event = path.clone();
            path.usage = HierarchicalUse::CycleDrive;
            event.segments.pop();
            let alias = self.fresh_reference();
            let span = event.span;
            self.hierarchical_names.insert(alias.clone(), event);
            self.cycle_control(Identifier { name: alias, span })
        } else {
            Err(self.unsupported_current("a cycle-delayed drive requires a clocking output"))
        }
    }

    fn clocking_storage_name(&mut self) -> SmolStr {
        loop {
            let candidate: SmolStr = format!("$rspice_clockvar_{}", self.next_reference_id).into();
            self.next_reference_id += 1;
            if !self.authored_identifiers.contains(&candidate)
                && self.reserved_names.insert(candidate.clone())
            {
                return candidate;
            }
        }
    }

    pub(super) fn parse_clocking(&mut self, module: &mut Module) -> Result<(), ParseError> {
        let default = self.match_token(TokenKind::Default);
        self.advance();
        let unnamed = default && self.check(TokenKind::At);
        let name = if unnamed {
            Identifier {
                name: match &self.default_clocking {
                    Some(DefaultClocking::Forward(name)) => name.name.clone(),
                    _ => self.clocking_storage_name(),
                },
                span: self.previous_span(),
            }
        } else {
            self.clock_name("clocking block name")?
        };
        if default {
            if matches!(self.default_clocking, Some(DefaultClocking::Declared(_))) {
                return Err(ParseError::expected(
                    "one default clocking block",
                    name.name.to_string(),
                    name.span,
                ));
            }
            self.default_clocking = Some(DefaultClocking::Declared(name.clone()));
            if self.match_token(TokenKind::Semicolon) {
                if !module.clocking.iter().any(|b| b.name.name == name.name) {
                    return Err(ParseError::expected(
                        "a declared default clocking block",
                        name.name.to_string(),
                        name.span,
                    ));
                }
                return Ok(());
            }
        }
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
                let symbol = self.clocking_storage_name();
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
