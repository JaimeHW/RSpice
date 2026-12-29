//! Type parameter declarations and unambiguous data type arguments (6.20.3).
use super::*;

impl Parser<'_> {
    pub(super) fn type_keyword(token: &Token) -> bool {
        token.kind == TokenKind::SvReserved && token.text.as_deref() == Some("type")
    }

    pub(super) fn type_parameter_follows(&self) -> bool {
        let offset = usize::from(matches!(
            self.current().kind,
            TokenKind::Parameter | TokenKind::Localparam
        ));
        self.language == SourceLanguage::SystemVerilog
            && self
                .tokens
                .get(self.pos + offset)
                .is_some_and(Self::type_keyword)
    }

    pub(super) fn parse_packed_data_type(&mut self) -> Result<SvTypeSpec, ParseError> {
        let vector = self.check(TokenKind::Reg)
            || self
                .sv_integral()
                .is_some_and(|ty| ty.atom_width().is_none());
        let mut spec = self.parse_named_data_type()?;
        if self.check(TokenKind::LBracket)
            && let SvTypeSpec::Alias(target) = spec
        {
            return Ok(SvTypeSpec::PackedAlias(target, self.parse_packed_tail()?));
        }
        if vector && let SvTypeSpec::Integral(ty) = &mut spec {
            while let Some(axis) = self.parse_optional_vector_range()? {
                ty.inner.push(axis);
            }
        }
        Ok(spec)
    }

    pub(super) fn parse_type_parameters(
        &mut self,
        module: &mut Module,
        local: bool,
        in_header: bool,
    ) -> Result<(), ParseError> {
        if !Self::type_keyword(self.current()) {
            self.advance();
        }
        self.advance();
        loop {
            let start = self.current_span();
            let name: SmolStr = self.expect_identifier("type parameter name")?.into();
            let required = !self.match_token(TokenKind::Assign_);
            let data = if required {
                if local || !in_header {
                    return Err(ParseError::new(
                        ParseErrorKind::SvRefused(format!(
                            "type parameter `{name}` requires a default here"
                        )),
                        start,
                    ));
                }
                // The declaration prototype needs a shape. Binding rejects
                // an omitted argument before this placeholder can execute.
                SvTypeSpec::Integral(Box::new(SvPackedType {
                    signed_element: None,
                    unpacked: Vec::new(),
                    inner: Vec::new(),
                    record: None,
                    integral: SvIntegralType::Logic,
                    signedness: Signedness::Unsigned,
                    range: None,
                    enumeration: None,
                    aggregate: None,
                }))
            } else if self.at_aggregate() {
                self.parse_packed_aggregate()?
            } else {
                self.parse_packed_data_type()?
            };
            let span = start.extend(self.previous_span());
            if !local {
                module.type_parameters.push(SvTypeParameter {
                    name: name.clone(),
                    slot: module.parameters.len() + module.type_parameters.len(),
                    required,
                    span,
                });
            }
            module.typedefs.push(SvTypedef {
                dimensions: Vec::new(),
                name,
                data,
                span,
            });
            if !self.check(TokenKind::Comma) {
                break;
            }
            if in_header {
                let next = self.tokens.get(self.pos + 1);
                if !next.is_some_and(|t| {
                    matches!(t.kind, TokenKind::Identifier | TokenKind::EscapedIdentifier)
                }) || self.tokens.get(self.pos + 2).is_some_and(|t| {
                    matches!(
                        t.kind,
                        TokenKind::Identifier | TokenKind::EscapedIdentifier | TokenKind::Colon
                    )
                }) {
                    break;
                }
            }
            self.advance();
        }
        Ok(())
    }

    pub(super) fn parse_override_actual(
        &mut self,
        data_type: &mut Option<Box<SvTypeSpec>>,
    ) -> Result<Expression, ParseError> {
        if self.language == SourceLanguage::SystemVerilog
            && (self.sv_integral().is_some()
                || matches!(self.current().kind, TokenKind::Reg | TokenKind::Integer)
                || self.digital_keyword_is("time")
                || self.at_aggregate())
        {
            let start = self.current_span();
            // Keep a cast such as int'(x) on the value-expression path.
            let shift = if self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| matches!(t.kind, TokenKind::Signed | TokenKind::Unsigned))
            {
                2
            } else {
                1
            };
            if self
                .tokens
                .get(self.pos + shift)
                .is_none_or(|t| t.kind != TokenKind::CastQuote)
            {
                *data_type = Some(Box::new(if self.at_aggregate() {
                    self.parse_packed_aggregate()?
                } else {
                    self.parse_packed_data_type()?
                }));
                return Ok(Expression::NullArgument(start.extend(self.previous_span())));
            }
        }
        self.parse_mintypmax_expression()
    }
}
