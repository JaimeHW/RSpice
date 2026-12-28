//! IEEE 1800-2017 6.19. Each member is a constant of the enum's base
//! domain. Keep the declaration identity separate from its representation.
use super::*;

impl Parser<'_> {
    pub(super) fn at_enum(&self) -> bool {
        self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("enum")
    }

    pub(super) fn parse_enum_declaration(&mut self, module: &mut Module) -> Result<(), ParseError> {
        let start = self.current_span();
        let data = self.parse_enum_type(&mut module.localparams)?;
        let span = start.extend(self.previous_span());
        let name: SmolStr = format!("$rspice enum {}", start.start).into();
        module.typedefs.push(SvTypedef {
            dimensions: Vec::new(),
            name: name.clone(),
            data,
            span,
        });
        let items = self.parse_digital_decl_items()?;
        // Defer the choice of storage exactly as for a named typedef.
        module.digital_nets.push(DigitalNetDecl {
            kind: DigitalNetKind::UNBOUND_NETTYPE,
            signedness: Signedness::Unsigned,
            range: None,
            nettype: Some(TypeRef {
                package: None,
                name,
                span,
            }),
            items,
            span: start.extend(self.previous_span()),
        });
        Ok(())
    }

    pub(super) fn parse_enum_type(
        &mut self,
        parameters: &mut Vec<ParameterDecl>,
    ) -> Result<SvTypeSpec, ParseError> {
        let start = self.current_span();
        self.advance();
        let mut base = if self.check(TokenKind::LBrace) {
            Box::new(SvPackedType {
                unpacked: Vec::new(),
                inner: Vec::new(),
                record: None,
                aggregate: None,
                enumeration: None,
                integral: SvIntegralType::Int,
                signedness: Signedness::Signed,
                range: Some(digital_routines::fixed_range(31, start)),
            })
        } else {
            match self.parse_named_data_type()? {
                SvTypeSpec::Integral(base) => base,
                SvTypeSpec::Alias(target) => {
                    return Err(ParseError::expected(
                        "a built-in integral enum base",
                        target.written(),
                        target.span,
                    ));
                }
            }
        };
        self.expect(TokenKind::LBrace)?;
        let mut members: Vec<SvEnumMember> = Vec::new();
        loop {
            let start = self.current_span();
            let name: SmolStr = self.expect_identifier("enumerator name")?.into();
            let implicit = !self.match_token(TokenKind::Assign_);
            let value = if !implicit {
                self.parse_expression()?
            } else {
                let number = |n: u8| {
                    Expression::Number(NumberLit {
                        value: n.into(),
                        raw: n.to_string().into(),
                        span: start,
                    })
                };
                match members.last() {
                    None => number(0),
                    Some(last) => Expression::Binary(BinaryExpr {
                        op: BinaryOp::Add,
                        left: Box::new(Expression::Identifier(Identifier {
                            name: last.name.clone(),
                            span: start,
                        })),
                        right: Box::new(number(1)),
                        span: start,
                    }),
                }
            };
            let span = start.extend(self.previous_span());
            parameters.push(ParameterDecl {
                name: name.clone(),
                param_type: ParamType::Real,
                type_is_explicit: false,
                sv_type: None,
                sv_integral: Some(base.integral),
                signedness: Some(base.signedness),
                packed_range: Some(
                    base.range
                        .clone()
                        .unwrap_or_else(|| digital_routines::fixed_range(0, span)),
                ),
                is_given: false,
                dimensions: Vec::new(),
                default: Some(value),
                range: None,
                units: None,
                description: None,
                attributes: Vec::new(),
                span,
            });
            members.push(SvEnumMember {
                name,
                span,
                implicit,
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        let span = start.extend(self.expect(TokenKind::RBrace)?.span);
        base.enumeration = Some(std::sync::Arc::new(SvEnumeration { span, members }));
        Ok(SvTypeSpec::Integral(base))
    }
}
