//! Fixed unpacked structures use a private, contiguous storage layout.
//! This representation does not grant SystemVerilog packed operations.
use super::*;
use crate::semantic::{DigitalConstants, MAX_DIGITAL_VECTOR_WIDTH};
use rspice_veriloga_runtime::packed_word::{PackedField, PackedKind, PackedWordLayout};
use std::collections::HashSet;

impl Parser<'_> {
    pub(super) fn at_record(&self) -> bool {
        self.check(TokenKind::SvReserved)
            && self.current().text.as_deref() == Some("struct")
            && self.peek_is(TokenKind::LBrace)
    }

    pub(super) fn parse_record(&mut self) -> Result<Box<SvPackedType>, ParseError> {
        let start = self.current_span();
        self.advance();
        self.expect(TokenKind::LBrace)?;
        let mut names = HashSet::new();
        let mut fields = Vec::new();
        let mut width = 0u32;
        let refuse = |span, message: &str| {
            ParseError::new(ParseErrorKind::SvRefused(message.to_owned()), span)
        };
        let fixed =
            |expr: &Expression| match crate::canonical_ir::digital_lower::elaboration_constant(
                expr,
                &DigitalConstants::default(),
                Default::default(),
            ) {
                Some(crate::numeric_literal::NumericLiteralValue::Integer(n)) => Ok(n),
                _ => Err(refuse(
                    expr.span(),
                    "record members require fixed integer bounds",
                )),
            };
        loop {
            let (kind, range, signed) = if self.match_token(TokenKind::Real) {
                (PackedKind::Real, None, false)
            } else {
                let span = self.current_span();
                let SvTypeSpec::Integral(ty) = self.parse_named_data_type()? else {
                    return Err(refuse(
                        span,
                        "record fields must be real or built-in integral values",
                    ));
                };
                let bounds = match ty.range {
                    Some(r) => Some((fixed(&r.msb)?, fixed(&r.lsb)?)),
                    None => None,
                };
                let kind = if ty.integral.is_two_state() {
                    PackedKind::TwoState
                } else {
                    PackedKind::Bits
                };
                (kind, bounds, ty.signedness.is_signed())
            };
            loop {
                let span = self.current_span();
                let name = self.expect_identifier("record member name")?.to_string();
                if !names.insert(name.clone()) {
                    return Err(refuse(span, &format!("duplicate record member `{name}`")));
                }
                if self.check(TokenKind::LBracket) {
                    return Err(refuse(
                        span,
                        "unpacked arrays inside records are not supported",
                    ));
                }
                let mut field = PackedField {
                    name,
                    parent: None,
                    offset: 0,
                    kind,
                    range,
                    signed,
                };
                width = field
                    .width()
                    .and_then(|w| width.checked_add(w))
                    .filter(|&w| w <= MAX_DIGITAL_VECTOR_WIDTH && fields.len() < 65_536)
                    .ok_or_else(|| {
                        refuse(span, "record exceeds the storage width or field limit")
                    })?;
                field.offset = width;
                fields.push(field);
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
        for field in &mut fields {
            field.offset = width - field.offset;
        }
        let record = PackedWordLayout {
            kind: PackedKind::Record(start.start),
            fields,
            enumerations: Vec::new(),
        };
        record
            .validate(width)
            .map_err(|detail| refuse(span, detail))?;
        Ok(Box::new(SvPackedType {
            signed_element: None,
            unpacked: Vec::new(),
            inner: Vec::new(),
            record: Some(std::sync::Arc::new(record)),
            aggregate: None,
            enumeration: None,
            integral: SvIntegralType::Logic,
            signedness: Signedness::Unsigned,
            range: Some(digital_routines::fixed_range(width - 1, span)),
        }))
    }
}
