//! SystemVerilog time scopes (IEEE 1800-2017 sections 3.14 and 5.8).
use super::*;
use crate::time_scale::ModuleTimeScale;

#[derive(Default)]
pub(super) struct Declarations {
    unit: Option<i8>,
    pub(super) precision: Option<i8>,
    start: Option<Span>,
    pub(super) after_prefix: usize,
}

impl Declarations {
    pub(super) fn resolve(
        &self,
        inherited: ModuleTimeScale,
    ) -> Result<ModuleTimeScale, ParseError> {
        let Some(span) = self.start else {
            return Ok(inherited);
        };
        ModuleTimeScale::new(
            self.unit.unwrap_or(inherited.unit_exponent()),
            self.precision.unwrap_or(inherited.precision_exponent()),
        )
        .map_err(|detail| ParseError::new(ParseErrorKind::UnexpectedToken(detail.into()), span))
    }
}

impl Parser<'_> {
    pub(super) fn at_time_declaration(&self) -> bool {
        self.check(TokenKind::SvReserved)
            && matches!(
                self.current().text.as_deref(),
                Some("timeunit" | "timeprecision")
            )
    }

    /// A parameter in the header can already use a time literal. Read the
    /// leading declarations after the header's semicolon before scaling it.
    /// Header imports (which have their own semicolons) have been consumed.
    pub(super) fn module_time_scope(
        &mut self,
        module: &mut Module,
    ) -> Result<Declarations, ParseError> {
        let mut declarations = Declarations::default();
        if module.language != SourceLanguage::SystemVerilog {
            return Ok(declarations);
        }
        let header = self.pos;
        let Some(length) = self.tokens[header..].iter().position(|t| {
            matches!(
                t.kind,
                TokenKind::Semicolon | TokenKind::Endmodule | TokenKind::Eof
            )
        }) else {
            return Ok(declarations);
        };
        if self.tokens[header + length].kind != TokenKind::Semicolon {
            return Ok(declarations);
        }
        self.pos = header + length + 1;
        if self.at_time_declaration() {
            while self.at_time_declaration() {
                self.time_declaration(&mut declarations, false)?;
            }
            declarations.after_prefix = self.pos;
            module.time_scale = declarations.resolve(module.time_scale)?;
            module.local_time_scale =
                declarations.unit.is_some() && declarations.precision.is_some();
        }
        self.pos = header;
        Ok(declarations)
    }

    pub(super) fn time_declaration(
        &mut self,
        declarations: &mut Declarations,
        repeat: bool,
    ) -> Result<(), ParseError> {
        declarations.start.get_or_insert(self.current_span());
        let unit = self.advance().text.as_deref() == Some("timeunit");
        if unit {
            self.time_operand("timeunit", &mut declarations.unit, repeat)?;
        }
        if !unit || self.match_token(TokenKind::Slash) {
            self.time_operand("timeprecision", &mut declarations.precision, repeat)?;
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(())
    }

    fn time_operand(
        &mut self,
        name: &str,
        declared: &mut Option<i8>,
        repeat: bool,
    ) -> Result<(), ParseError> {
        let token = self.expect(TokenKind::TimeLiteral)?;
        let invalid = |reason: &str| {
            ParseError::new(
                ParseErrorKind::UnexpectedToken(format!("`{name}` {reason}")),
                token.span,
            )
        };
        let text = token.text.as_deref().unwrap_or_default();
        let exponent = ModuleTimeScale::exponent(&text.replace('_', ""))
            .ok_or_else(|| invalid("requires 1, 10 or 100 followed by s, ms, us, ns, ps or fs"))?;
        match declared {
            Some(previous) if *previous != exponent => Err(invalid(
                "conflicts with its previous declaration in this scope",
            )),
            None if repeat => Err(invalid("must precede other items in this scope")),
            _ => {
                *declared = Some(exponent);
                Ok(())
            }
        }
    }

    pub(super) fn time_literal(&mut self) -> Result<Expression, ParseError> {
        let scale = self.time_scale;
        let token = self.advance();
        let text = token.text.as_deref().unwrap_or_default();
        let value = scale.literal_units(text).ok_or_else(|| {
            ParseError::new(ParseErrorKind::InvalidNumber(text.into()), token.span)
        })?;
        Ok(Expression::Number(NumberLit {
            value,
            // Retain real semantics even if the rounded value is integral.
            raw: format!("{value:?}").into(),
            span: token.span,
        }))
    }
}
