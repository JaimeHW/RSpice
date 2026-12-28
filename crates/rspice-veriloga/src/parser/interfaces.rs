//! Static interface names can be used before their declarations (clause 25).
use super::*;

impl Parser<'_> {
    fn interface_type(&self) -> bool {
        if !self.named_port_type_follows() {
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
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| matches!(t.kind, TokenKind::Comma | TokenKind::RParen))
        {
            module.interface_ports.last().unwrap().interface.clone()
        } else {
            return Ok(false);
        };
        let name = self.expect_identifier("interface port name")?.into();
        if self.check(TokenKind::LBracket) {
            return Err(self.error(ParseErrorKind::SvRefused(
                "arrays of interface ports".into(),
            )));
        }
        module.interface_ports.push(InterfacePort {
            position: module.ports.len() + module.interface_ports.len(),
            name,
            interface,
            span,
        });
        Ok(true)
    }

    pub(super) fn check_interface_names(module: &mut Module) -> Result<(), ParseError> {
        if module.interface_ports.is_empty() {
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
        Ok(())
    }
}
