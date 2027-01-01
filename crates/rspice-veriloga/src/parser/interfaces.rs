//! Static interface names can be used before their declarations (clause 25).
use super::*;

impl Parser<'_> {
    fn interface_type(&self) -> bool {
        if !self.named_port_type_follows()
            && !self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Dot)
        {
            return false;
        }
        let names = self.interface_names.get_or_init(|| {
            self.tokens
                .windows(3)
                .filter_map(|pair| {
                    if pair[0].kind == TokenKind::SvReserved
                        && pair[0].text.as_deref() == Some("interface")
                        && matches!(
                            pair[1].kind,
                            TokenKind::Identifier | TokenKind::EscapedIdentifier
                        )
                        && matches!(
                            pair[2].kind,
                            TokenKind::Hash | TokenKind::LParen | TokenKind::Semicolon
                        )
                    {
                        pair[1].text.as_deref().map(SmolStr::from)
                    } else {
                        None
                    }
                })
                .collect()
        });
        self.current()
            .text
            .as_deref()
            .is_some_and(|name| names.contains(name))
    }

    pub(super) fn interface_port(
        &mut self,
        module: &mut Module,
        inherit: bool,
    ) -> Result<bool, ParseError> {
        let span = self.current_span();
        let mut modport = None;
        let interface = if self.sv_word("interface") {
            self.advance();
            None
        } else if self.interface_type() {
            Some(self.expect_identifier("interface type")?.into())
        } else if inherit
            && matches!(
                self.current().kind,
                TokenKind::Identifier | TokenKind::EscapedIdentifier
            )
            && self.tokens.get(self.pos + 1).is_some_and(|t| {
                matches!(
                    t.kind,
                    TokenKind::Comma | TokenKind::RParen | TokenKind::LBracket
                )
            })
        {
            let previous = module.interface_ports.last().unwrap();
            modport = previous.modport.clone();
            previous.interface.clone()
        } else {
            return Ok(false);
        };
        if self.match_token(TokenKind::Dot) {
            modport = Some(self.expect_identifier("modport name")?.into());
        }
        let name = self.expect_identifier("interface port name")?.into();
        let mut dimensions = self.parse_unpacked_dimensions()?;
        if dimensions.len() > 1 {
            return Err(self.unsupported_current("multidimensional interface ports"));
        }
        module.interface_ports.push(InterfacePort {
            dimension: dimensions.pop().map(Box::new),
            position: module.ports.len() + module.interface_ports.len(),
            name,
            interface,
            modport,
            span,
        });
        Ok(true)
    }

    pub(super) fn parse_modports(&mut self, module: &mut Module) -> Result<(), ParseError> {
        self.advance();
        let views = std::sync::Arc::make_mut(module.modports.get_or_insert_with(Default::default));
        loop {
            let name = self.expect_identifier("modport name")?;
            if views.contains_key(name.as_str()) {
                return Err(ParseError::expected(
                    "a unique modport name",
                    name,
                    self.previous_span(),
                ));
            }
            let members = views.entry(name.into()).or_default();
            self.expect(TokenKind::LParen)?;
            let mut direction = None;
            loop {
                let clocking = self.sv_word("clocking");
                let explicit = match self.current().kind {
                    TokenKind::Input => Some(PortDirection::Input),
                    TokenKind::Output => Some(PortDirection::Output),
                    TokenKind::Inout => Some(PortDirection::Inout),
                    _ => None,
                };
                if clocking || explicit.is_some() {
                    self.advance();
                    direction = explicit;
                }
                if !matches!(
                    self.current().kind,
                    TokenKind::Identifier | TokenKind::EscapedIdentifier
                ) {
                    return Err(self.error(ParseErrorKind::SvRefused(
                        "expected a modport signal or clocking block name".into(),
                    )));
                }
                let kind = if clocking {
                    ModportMember::Clocking
                } else if let Some(dir) = direction {
                    ModportMember::Signal(dir)
                } else {
                    return Err(ParseError::expected(
                        "a modport direction",
                        self.current().describe(),
                        self.current_span(),
                    ));
                };
                let field = self.expect_identifier("modport signal")?;
                let span = self.previous_span();
                if members
                    .insert(field.as_str().into(), (kind, span))
                    .is_some()
                {
                    return Err(ParseError::expected("a unique modport signal", field, span));
                }
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::RParen)?;
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(())
    }

    pub(super) fn check_interface_names(module: &mut Module) -> Result<(), ParseError> {
        if module.interface_ports.is_empty() && module.modports.is_none() {
            return Ok(());
        }
        let ports = std::mem::take(&mut module.interface_ports);
        let mut names = module.declared_names();
        for p in &ports {
            if !names.insert(p.name.clone()) {
                return Err(ParseError::expected(
                    "a unique interface port name",
                    p.name.to_string(),
                    p.span,
                ));
            }
        }
        module.interface_ports = ports;
        if let Some(views) = &module.modports {
            for (view, members) in views.iter() {
                if names.contains(view) {
                    return Err(ParseError::expected(
                        "a unique modport name",
                        view.to_string(),
                        module.span,
                    ));
                }
                for (field, &(kind, span)) in members {
                    let clocking = module.clocking.iter().any(|b| b.name.name == *field);
                    if clocking != (kind == ModportMember::Clocking) {
                        return Err(ParseError::expected(
                            if clocking {
                                "a clocking modport item"
                            } else {
                                "an interface clocking block"
                            },
                            field.to_string(),
                            span,
                        ));
                    }
                    let ModportMember::Signal(dir) = kind else {
                        continue;
                    };
                    let variable = module
                        .digital_variables
                        .iter()
                        .any(|v| v.items.iter().any(|i| &i.name == field))
                        || module
                            .variables
                            .iter()
                            .any(|v| v.items.iter().any(|i| &i.name == field));
                    let net = module
                        .digital_nets
                        .iter()
                        .any(|v| v.items.iter().any(|i| &i.name == field))
                        || module
                            .port_declarations
                            .iter()
                            .any(|p| p.names.contains(field));
                    if !net && !variable {
                        return Err(ParseError::expected(
                            "an interface signal",
                            field.to_string(),
                            span,
                        ));
                    }
                    if dir == PortDirection::Inout && variable {
                        return Err(ParseError::expected(
                            "a net for an inout modport",
                            field.to_string(),
                            span,
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
