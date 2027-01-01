//! SystemVerilog packages, imports and nettypes: IEEE 1800-2017 clause 26
//! and section 6.6.7, in the subset this compiler reads.
//!
//! What the names refer to is decided after the whole unit is parsed, by
//! `crate::semantic::packages`: a package may follow the module that imports
//! it, so nothing here looks a name up.

use super::Parser;
use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::TokenKind;
use crate::source::Span;
use smol_str::SmolStr;

impl Parser<'_> {
    /// `package name ; { package_item } endpackage [ : name ]` (section 26.2).
    pub(super) fn parse_package(&mut self) -> Result<PackageDecl, ParseError> {
        let start = self.current_span();
        self.advance(); // `package`
        let name: SmolStr = self.expect_identifier("package name")?.into();
        self.expect(TokenKind::Semicolon)?;
        let mut package = PackageDecl {
            name: name.clone(),
            imports: Vec::new(),
            nettypes: Vec::new(),
            typedefs: Vec::new(),
            parameters: Vec::new(),
            constants: Vec::new(),
            variables: Vec::new(),
            functions: Vec::new(),
            span: start,
        };
        loop {
            match self.current().kind {
                TokenKind::Endpackage => break,
                TokenKind::Eof => {
                    return Err(ParseError::new(
                        ParseErrorKind::Unclosed {
                            construct: format!("package '{name}'"),
                            terminator: "'endpackage'",
                            found: self.current().describe(),
                        },
                        start,
                    ));
                }
                TokenKind::Import => package.imports.extend(self.parse_import_declaration()?),
                TokenKind::Nettype => package.nettypes.push(self.parse_nettype_declaration()?),
                _ if self.at_typedef() => package
                    .typedefs
                    .push(self.parse_typedef(&mut package.parameters)?),
                TokenKind::Parameter | TokenKind::Localparam => {
                    package.parameters.extend(self.parse_parameter(&[])?);
                }
                _ if self.sv_word("const") => package
                    .constants
                    .push(self.parse_const_variable(None, None)?),
                _ if self.sv_integral().is_some()
                    || self.sv_var()
                    || self.sv_word("static")
                    || Self::four_state_atom(self.current())
                    || self.check(TokenKind::Reg)
                    || self.check(TokenKind::Real)
                    || self.digital_keyword_is("realtime") =>
                {
                    package.variables.push(self.parse_package_variable()?);
                }
                TokenKind::Function | TokenKind::Task => {
                    package.functions.push(self.parse_digital_routine()?);
                }
                TokenKind::Semicolon => {
                    self.advance();
                }
                _ if self.check_identifier_text("__rspice_timescale") => self.parse_time_scale()?,
                _ => return Err(self.package_item_refusal(&name)),
            }
        }
        self.advance(); // `endpackage`
        self.parse_end_label("package", Some(&name))?;
        package.span = start.extend(self.previous_span());
        Ok(package)
    }

    fn parse_package_variable(&mut self) -> Result<DigitalVariableDecl, ParseError> {
        let start = self.current_span();
        if self.sv_word("static") {
            self.advance();
        }
        if self.sv_var()
            && self.tokens.get(self.pos + 1).is_some_and(|t| {
                Self::four_state_atom(t)
                    || t.kind == TokenKind::Real
                    || t.kind == TokenKind::AmsDigital && t.text.as_deref() == Some("realtime")
            })
        {
            self.advance();
        }
        let (kind, signedness, range) = if self.check(TokenKind::Real)
            || self.digital_keyword_is("realtime")
        {
            self.advance();
            (DigitalVariableKind::Real, Signedness::Unsigned, None)
        } else if Self::four_state_atom(self.current()) {
            let (signedness, range) = self.parse_atom_shape()?;
            (
                DigitalVariableKind::Integral(SvIntegralType::Logic),
                signedness,
                Some(range),
            )
        } else {
            let declaration = self.parse_digital_variable_decl(None)?;
            if declaration.local_packed.is_some() {
                return Err(self.unsupported_current("multiple packed axes on a package variable"));
            }
            return Ok(declaration);
        };
        Ok(DigitalVariableDecl {
            kind,
            signedness,
            range,
            local_packed: None,
            const_lifetime: None,
            items: self.parse_digital_decl_items()?,
            span: start.extend(self.previous_span()),
        })
    }

    /// The refusal of a package item outside the subset, by what it is.
    fn package_item_refusal(&self, package: &str) -> ParseError {
        let text = self.current().text.as_deref().unwrap_or_default();
        let message = match (self.current().kind, text) {
            (TokenKind::SvReserved, "export") => format!(
                "`export` in package `{package}`: this compiler makes a package's own \
                 declarations visible by `import` and re-exports nothing (IEEE 1800-2017 \
                 section 26.6)"
            ),
            (
                TokenKind::Real
                | TokenKind::Integer
                | TokenKind::Reg
                | TokenKind::String
                | TokenKind::Wire
                | TokenKind::Wreal,
                _,
            )
            | (_, "automatic")
            | (TokenKind::AmsDigital, "realtime" | "time" | "event")
            | (
                TokenKind::SvReserved,
                "var" | "logic" | "bit" | "byte" | "int" | "shortint" | "longint" | "shortreal"
                | "static",
            ) => format!(
                "unsupported declaration of package variables in package `{package}` (IEEE 1800-2017 section 26.2)"
            ),
            _ => return self.unsupported_current("package item"),
        };
        self.error(ParseErrorKind::SvRefused(message))
    }

    /// `import p::x, q::* ;` (section 26.3).
    pub(super) fn parse_import_declaration(&mut self) -> Result<Vec<ImportDecl>, ParseError> {
        self.advance(); // `import`
        let mut items = Vec::new();
        loop {
            let start = self.current_span();
            let package: SmolStr = self.expect_identifier("package name")?.into();
            self.expect(TokenKind::ColonColon)?;
            let name = if self.match_token(TokenKind::Star) {
                None
            } else {
                Some(self.expect_identifier("imported name")?.into())
            };
            items.push(ImportDecl {
                package,
                name,
                span: start.extend(self.previous_span()),
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(items)
    }

    /// The name in `nettype T n;` can name either a data type or another
    /// nettype. Only the latter inherits the original resolution function.
    pub(super) fn parse_nettype_declaration(&mut self) -> Result<NettypeDecl, ParseError> {
        let start = self.current_span();
        self.advance(); // `nettype`
        let text = self.current().text.clone().unwrap_or_default();
        let data = match self.current().kind {
            TokenKind::Real => {
                self.advance();
                NettypeData::Real
            }
            TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                NettypeData::Alias(self.parse_type_ref()?)
            }
            TokenKind::SystemIdentifier if text == "$unit" => {
                NettypeData::Alias(self.parse_type_ref()?)
            }
            _ if self.at_record() => NettypeData::Integral(self.parse_record()?),
            TokenKind::SvReserved if matches!(text.as_str(), "struct" | "union") => {
                return Err(self.error(ParseErrorKind::SvRefused(
                    "only fixed unpacked struct data is supported here".into(),
                )));
            }
            TokenKind::SvReserved if matches!(text.as_str(), "shortreal") => {
                return Err(self.error(ParseErrorKind::SvRefused(
                    "a nettype of `shortreal` data is not supported yet; this compiler reads \
                     `nettype real` (IEEE 1800-2017 section 6.6.7)"
                        .into(),
                )));
            }
            _ if self.sv_integral().is_some()
                || self.check(TokenKind::Reg)
                || self.check(TokenKind::Integer)
                || self.digital_keyword_is("time") =>
            {
                let SvTypeSpec::Integral(ty) = self.parse_named_data_type()? else {
                    unreachable!("built-in integral type")
                };
                NettypeData::Integral(ty)
            }
            _ => {
                return Err(ParseError::expected(
                    "a nettype's data type or the name of another nettype (IEEE \
                     1800-2017 section 6.6.7)",
                    self.current().describe(),
                    self.current_span(),
                ));
            }
        };
        let name: SmolStr = self.expect_identifier("nettype name")?.into();
        let mut resolution = None;
        if self.check(TokenKind::SvReserved) && self.current().text.as_deref() == Some("with") {
            self.advance();
            resolution = Some(self.parse_type_ref()?);
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(NettypeDecl {
            name,
            data,
            resolution,
            span: start.extend(self.previous_span()),
        })
    }

    /// `name`, `p::name` or `$unit::name`.
    pub(super) fn parse_type_ref(&mut self) -> Result<TypeRef, ParseError> {
        let start = self.current_span();
        let first: SmolStr = if self.at_unit_scope() {
            self.advance();
            "$unit".into()
        } else {
            self.expect_identifier("type name")?.into()
        };
        if self.match_token(TokenKind::ColonColon) {
            let name = self.expect_identifier("type name")?.into();
            return Ok(TypeRef {
                package: Some(first),
                name,
                span: start.extend(self.previous_span()),
            });
        }
        if first == "$unit" {
            return Err(self.error(ParseErrorKind::Expected {
                expected: "'::' after `$unit`".into(),
                found: self.current().describe(),
            }));
        }
        Ok(TypeRef {
            package: None,
            name: first,
            span: start,
        })
    }

    /// Whether the cursor is at `$unit`.
    pub(super) fn at_unit_scope(&self) -> bool {
        self.check(TokenKind::SystemIdentifier) && self.current().text.as_deref() == Some("$unit")
    }

    /// Whether `name ::` starts at the cursor: a scoped name (section 26.3).
    pub(super) fn scoped_name_follows(&self) -> bool {
        (matches!(
            self.current().kind,
            TokenKind::Identifier | TokenKind::EscapedIdentifier
        ) || self.at_unit_scope())
            && self.peek_is(TokenKind::ColonColon)
    }

    // Skip balanced axes only for declaration lookahead. An expression such
    // as a[b[i]] has no declarator after the last bracket.
    fn after_dimensions(&self, mut at: usize) -> Option<usize> {
        while self.tokens.get(at)?.kind == TokenKind::LBracket {
            let mut depth = 1;
            at += 1;
            while depth != 0 {
                match self.tokens.get(at)?.kind {
                    TokenKind::LBracket => depth += 1,
                    TokenKind::RBracket => depth -= 1,
                    TokenKind::Semicolon => return None,
                    _ => {}
                }
                at += 1;
            }
        }
        Some(at)
    }

    fn named_declarator(&self) -> Option<usize> {
        let name = |at: usize| {
            matches!(
                self.tokens.get(at).map(|t| t.kind),
                Some(TokenKind::Identifier | TokenKind::EscapedIdentifier)
            )
        };
        let after_type = if self.scoped_name_follows() {
            self.pos + 3
        } else if name(self.pos) {
            self.pos + 1
        } else {
            return None;
        };
        let declared = self.after_dimensions(after_type)?;
        name(declared).then_some(declared)
    }

    pub(super) fn at_typed_net_declaration(&self) -> bool {
        let Some(at) = self
            .named_declarator()
            .and_then(|name| self.after_dimensions(name + 1))
        else {
            return false;
        };
        // An instance array's unpacked range is followed by its connections.
        matches!(
            self.tokens[at].kind,
            TokenKind::Semicolon | TokenKind::Comma | TokenKind::Assign_
        )
    }

    pub(super) fn parse_typed_net_declaration(
        &mut self,
        module: &mut Module,
    ) -> Result<DigitalNetDecl, ParseError> {
        let start = self.current_span();
        let nettype = self.parse_type_ref()?;
        let range = self.parse_optional_vector_range()?;
        let inner = self.parse_inner_packed_range(Some(module))?;
        let items = self.parse_digital_decl_items()?;
        Self::record_packed_range(module, inner, &items)?;
        Ok(DigitalNetDecl {
            kind: DigitalNetKind::UNBOUND_NETTYPE,
            signedness: Signedness::Unsigned,
            range,
            items,
            nettype: Some(nettype),
            span: start.extend(self.previous_span()),
        })
    }

    /// A named type preceding the declared net or port. Binding later
    /// distinguishes an alias from a user-defined nettype.
    pub(super) fn parse_named_net_or_port_type(&mut self) -> Result<Option<TypeRef>, ParseError> {
        if self.language == SourceLanguage::SystemVerilog && self.named_port_type_follows() {
            self.parse_type_ref().map(Some)
        } else {
            Ok(None)
        }
    }

    pub(super) fn named_port_type_follows(&self) -> bool {
        self.named_declarator().is_some()
    }

    /// The identifiers a SystemVerilog module's tokens name, from `first` to
    /// the cursor, a scoped name as one identifier `p::name`; see
    /// [`Module::identifier_uses`].
    pub(super) fn identifier_uses(&self, first: usize) -> Vec<(SmolStr, Span)> {
        let tokens = &self.tokens[first..self.pos];
        let name = |index: usize| -> Option<SmolStr> {
            let token = tokens.get(index)?;
            match token.kind {
                TokenKind::Identifier | TokenKind::EscapedIdentifier => {
                    let text = token.text.as_deref()?;
                    Some(text.strip_prefix('\\').unwrap_or(text).into())
                }
                TokenKind::SystemIdentifier if token.text.as_deref() == Some("$unit") => {
                    Some("$unit".into())
                }
                _ => None,
            }
        };
        let kind = |index: usize| tokens.get(index).map(|token| token.kind);
        let mut uses = Vec::new();
        let mut index = 0;
        while index < tokens.len() {
            let Some(first) = name(index) else {
                index += 1;
                continue;
            };
            let after_dot = index > 0 && kind(index - 1) == Some(TokenKind::Dot);
            if kind(index + 1) == Some(TokenKind::ColonColon)
                && let Some(member) = name(index + 2)
            {
                uses.push((
                    format!("{first}::{member}").into(),
                    tokens[index].span.extend(tokens[index + 2].span),
                ));
                index += 3;
                continue;
            }
            if !after_dot && first != "$unit" {
                uses.push((first, tokens[index].span));
            }
            index += 1;
        }
        uses
    }
}
