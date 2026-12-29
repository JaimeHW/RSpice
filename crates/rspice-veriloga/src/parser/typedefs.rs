//! Named packed data types. Preserve the expressions in bounds until the
//! declaring scope has been bound and the module parameters specialized.
use super::*;

impl Parser<'_> {
    pub(super) fn at_typedef(&self) -> bool {
        self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("typedef")
    }

    pub(super) fn parse_anonymous_declaration(
        &mut self,
        module: &mut Module,
    ) -> Result<(), ParseError> {
        let start = self.current_span();
        let (kind, data) = if self.at_enum() {
            ("enum", self.parse_enum_type(&mut module.localparams)?)
        } else {
            ("aggregate", self.parse_packed_aggregate()?)
        };
        let span = start.extend(self.previous_span());
        let name: SmolStr = format!("$rspice {kind} {}", start.start).into();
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

    pub(super) fn parse_typedef(
        &mut self,
        parameters: &mut Vec<ParameterDecl>,
    ) -> Result<SvTypedef, ParseError> {
        let start = self.current_span();
        self.advance();
        let data = if self.at_enum() {
            self.parse_enum_type(parameters)?
        } else if self.at_record() {
            SvTypeSpec::Integral(self.parse_record()?)
        } else if self.at_aggregate() {
            self.parse_packed_aggregate()?
        } else {
            self.parse_packed_data_type()?
        };
        let name = self.expect_identifier("typedef name")?.into();
        let dimensions = self.parse_unpacked_dimensions()?;
        let span = start.extend(self.expect(TokenKind::Semicolon)?.span);
        Ok(SvTypedef {
            name,
            data,
            dimensions,
            span,
        })
    }

    pub(super) fn parse_named_data_type(&mut self) -> Result<SvTypeSpec, ParseError> {
        let span = self.current_span();
        let integral = match self.current().kind {
            TokenKind::Reg => SvIntegralType::Logic,
            TokenKind::Integer | TokenKind::AmsDigital
                if self.check(TokenKind::Integer) || self.digital_keyword_is("time") =>
            {
                let integer = self.check(TokenKind::Integer);
                self.advance();
                let signedness = if integer
                    && !self.check(TokenKind::Unsigned)
                    && !self.check(TokenKind::Signed)
                {
                    Signedness::Signed
                } else {
                    self.parse_signedness()
                };
                return Ok(SvTypeSpec::Integral(Box::new(SvPackedType {
                    signed_element: None,
                    unpacked: Vec::new(),
                    inner: Vec::new(),
                    record: None,
                    aggregate: None,
                    enumeration: None,
                    integral: SvIntegralType::Logic,
                    signedness,
                    range: Some(digital_routines::fixed_range(
                        if integer { 31 } else { 63 },
                        span,
                    )),
                })));
            }
            _ => match self.sv_integral() {
                Some(ty) => ty,
                None => return self.parse_type_ref().map(SvTypeSpec::Alias),
            },
        };
        self.advance();
        let (signedness, range) = self.sv_integral_shape(integral, span)?;
        Ok(SvTypeSpec::Integral(Box::new(SvPackedType {
            signed_element: None,
            unpacked: Vec::new(),
            inner: Vec::new(),
            record: None,
            aggregate: None,
            enumeration: None,
            integral,
            signedness,
            range,
        })))
    }
}
