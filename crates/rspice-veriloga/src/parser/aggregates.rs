//! Packed aggregate syntax. Keys are retained until the destination type
//! and declaration order are known. A dot can still denote hierarchy.
use super::*;

type Pattern = (Vec<ArrayLiteralElement>, Option<Box<[SmolStr]>>);

impl Parser<'_> {
    pub(super) fn at_aggregate(&self) -> bool {
        self.check(TokenKind::SvReserved)
            && matches!(self.current().text.as_deref(), Some("struct" | "union"))
    }

    pub(super) fn parse_packed_aggregate(&mut self) -> Result<SvTypeSpec, ParseError> {
        self.parse_aggregate_at_depth(0)
    }

    fn parse_aggregate_at_depth(&mut self, depth: usize) -> Result<SvTypeSpec, ParseError> {
        if depth >= 32 {
            return Err(self.error(ParseErrorKind::SvRefused(
                "packed aggregate nesting exceeds the layout limit".into(),
            )));
        }
        let start = self.current_span();
        let union = self.advance().text.as_deref() == Some("union");
        if self.current().text.as_deref() != Some("packed") {
            return Err(self.error(ParseErrorKind::SvRefused(
                "only packed structs and untagged packed unions are supported".into(),
            )));
        }
        self.advance();
        let signedness = self.parse_signedness();
        self.expect(TokenKind::LBrace)?;
        let mut fields = Vec::new();
        let mut names = std::collections::HashSet::new();
        loop {
            if self.check(TokenKind::Real) {
                return Err(self.error(ParseErrorKind::SvRefused(
                    "real members require unpacked struct data".into(),
                )));
            }
            let inline = self.at_aggregate();
            let ty = if inline {
                self.parse_aggregate_at_depth(depth + 1)?
            } else {
                self.parse_packed_data_type()?
            };
            let mut packed = Vec::new();
            if inline || matches!(ty, SvTypeSpec::Alias(_)) {
                while let Some(axis) = self.parse_optional_vector_range()? {
                    packed.push(axis);
                }
            }
            loop {
                let span = self.current_span();
                let name: SmolStr = self.expect_identifier("packed member name")?.into();
                if !names.insert(name.clone()) {
                    return Err(ParseError::new(
                        ParseErrorKind::SvRefused(format!("duplicate packed member `{name}`")),
                        span,
                    ));
                }
                fields.push(SvField {
                    name,
                    ty: ty.clone(),
                    packed: packed.clone(),
                    span,
                });
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Semicolon)?;
            if self.match_token(TokenKind::RBrace) {
                break;
            }
        }
        let span = start.extend(self.previous_span());
        Ok(SvTypeSpec::Integral(Box::new(SvPackedType {
            unpacked: Vec::new(),
            inner: Vec::new(),
            record: None,
            aggregate: Some(std::sync::Arc::new(SvAggregate {
                union,
                fields,
                span,
            })),
            enumeration: None,
            signedness,
            // The resolved members determine both shape and storage domain.
            integral: SvIntegralType::Logic,
            range: None,
        })))
    }

    pub(super) fn parse_field_pattern(&mut self) -> Result<Pattern, ParseError> {
        let mut elements = Vec::new();
        let mut names = Vec::new();
        loop {
            let name = if self.match_token(TokenKind::Default) {
                "default".into()
            } else {
                self.expect_identifier("field name or `default`")?.into()
            };
            self.expect(TokenKind::Colon)?;
            names.push(name);
            elements.push(ArrayLiteralElement::Value(self.parse_expression()?));
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace)?;
        Ok((elements, Some(names.into_boxed_slice())))
    }

    /// Distinguish `T [N:0] a` from an unpacked parameter `a [N:0] = ...`.
    pub(super) fn named_parameter_type_follows(&self) -> bool {
        if self.named_port_type_follows() {
            return true;
        }
        let mut at = if self.scoped_name_follows() {
            self.pos + 3
        } else if matches!(
            self.current().kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        ) {
            self.pos + 1
        } else {
            return false;
        };
        let kind = |i: usize| self.tokens.get(i).map(|t| t.kind);
        if kind(at) != Some(TokenKind::LBracket) {
            return false;
        }
        let mut depth = 0;
        while let Some(token) = kind(at) {
            at += 1;
            match token {
                TokenKind::LBracket => depth += 1,
                TokenKind::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        matches!(
            kind(at),
            Some(TokenKind::Identifier | TokenKind::EscapedIdentifier)
        )
    }
}
