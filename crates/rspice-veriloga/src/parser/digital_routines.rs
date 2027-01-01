//! Tasks, functions and the procedural thread statements (IEEE 1364-2005
//! sections 9.7.3, 9.7.6, 9.8.2, 10.2-10.4): `task`/`function` declarations,
//! task enables, `fork`/`join`, `disable`, `wait`, `-> event`, and the
//! `time`, `realtime` and `event` declarations.

use super::Parser;
use crate::ast::*;
use crate::error::{ParseError, ParseErrorKind};
use crate::lexer::TokenKind;
use crate::source::Span;
use smol_str::SmolStr;

/// Lexical aliases are installed at each declaration. An earlier local's
/// dimensions continue to see the outer parameter of the same spelling.
#[derive(Default)]
pub(super) struct ParameterScopes {
    stack: Vec<(SmolStr, std::collections::HashMap<SmolStr, Option<SmolStr>>)>,
    declarations: Vec<(bool, ParameterDecl)>,
}

impl ParameterScopes {
    pub(super) fn enter(&mut self, name: &SmolStr) {
        self.stack.push((name.clone(), Default::default()));
    }

    pub(super) fn leave(&mut self) {
        self.stack.pop();
    }

    pub(super) fn routine(&self) -> Option<&SmolStr> {
        // A return may be inside one or more named statement blocks.
        self.stack.first().map(|(scope, _)| scope)
    }

    pub(super) fn shadows(&self, name: &str) -> bool {
        self.stack
            .iter()
            .rev()
            .any(|(_, names)| names.contains_key(name))
    }

    pub(super) fn resolve(&self, name: SmolStr) -> SmolStr {
        self.stack
            .iter()
            .rev()
            .find_map(|(_, bindings)| bindings.get(&name))
            .and_then(Clone::clone)
            .unwrap_or(name)
    }

    pub(super) fn declare_parameter(
        &mut self,
        name: SmolStr,
        span: Span,
    ) -> Result<SmolStr, ParseError> {
        if self.stack.is_empty() {
            return Ok(name);
        }
        let mut qualified = String::new();
        for (scope, _) in &self.stack {
            qualified.push_str(scope);
            qualified.push('.');
        }
        qualified.push_str(&name);
        let qualified: SmolStr = qualified.into();
        self.bind(name, Some(qualified.clone()), span)?;
        Ok(qualified)
    }

    fn bind(
        &mut self,
        name: SmolStr,
        parameter: Option<SmolStr>,
        span: Span,
    ) -> Result<(), ParseError> {
        let Some((_, bindings)) = self.stack.last_mut() else {
            return Ok(());
        };
        if let Some(previous) = bindings.get(&name)
            && (parameter.is_some() || previous.is_some())
        {
            return Err(ParseError::new(
                ParseErrorKind::UnexpectedToken(format!("Duplicate local declaration of `{name}`")),
                span,
            ));
        }
        bindings.insert(name, parameter);
        Ok(())
    }

    pub(super) fn hide_loop_variable(
        &mut self,
        name: &SmolStr,
        span: Span,
    ) -> Result<(), ParseError> {
        self.bind(name.clone(), None, span)
    }

    pub(super) fn hide_variables(
        &mut self,
        variables: &[VariableDecl],
        digital: &[DigitalVariableDecl],
        args: &[DigitalRoutineArgument],
    ) -> Result<(), ParseError> {
        for (name, span) in variables
            .iter()
            .flat_map(|d| &d.items)
            .map(|i| (&i.name, i.span))
            .chain(
                digital
                    .iter()
                    .flat_map(|d| &d.items)
                    .map(|i| (&i.name, i.span)),
            )
            .chain(args.iter().map(|a| (&a.name, a.span)))
        {
            self.bind(name.clone(), None, span)?;
        }
        Ok(())
    }

    pub(super) fn finish(&mut self, module: &mut Module) {
        for (local, parameter) in self.declarations.drain(..) {
            module.scoped_parameters.insert(parameter.name.clone());
            if local {
                module.localparams.push(parameter);
            } else {
                module.parameters.push(parameter);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.stack.clear();
        self.declarations.clear();
    }
}

impl Parser<'_> {
    // An unnamed SV block can shadow the clocking block in cb.member.
    // Use the same lexical bindings as routine arguments and loop indices.
    pub(super) fn enter_block_scope(&mut self, name: Option<&SmolStr>, start: Span) -> bool {
        if let Some(name) = name {
            self.parameter_scopes.enter(name);
        } else if !self.clockvars.is_empty() {
            self.parameter_scopes
                .enter(&format!("$block@{}", start.start).into());
        } else {
            return false;
        }
        true
    }

    pub(super) fn parse_scoped_parameter(&mut self) -> Result<(), ParseError> {
        let local = self.check(TokenKind::Localparam);
        let params = self.parse_parameter(&[])?;
        self.parameter_scopes
            .declarations
            .extend(params.into_iter().map(|p| (local, p)));
        Ok(())
    }
}

impl Parser<'_> {
    /// Whether the cursor is the reserved digital keyword `text`.
    ///
    /// `time`, `realtime`, `event` and `wait` lex as reserved digital words;
    /// the parser tells them apart by their spelling.
    pub(super) fn digital_keyword_is(&self, text: &str) -> bool {
        self.check(TokenKind::AmsDigital) && self.current().text.as_deref() == Some(text)
    }

    /// `time name, ...;` (an unsigned 64-bit variable, IEEE 1364-2005 section
    /// 4.8) or `event name, ...;` (section 9.7.3).
    pub(super) fn parse_keyword_variable_decl(
        &mut self,
    ) -> Result<DigitalVariableDecl, ParseError> {
        let start = self.current_span();
        let time = self.digital_keyword_is("time");
        self.advance();
        let (kind, range) = if time {
            (DigitalVariableKind::Reg, Some(time_range(start)))
        } else {
            (DigitalVariableKind::Event, None)
        };
        let mut items = self.parse_digital_decl_items()?;
        if kind == DigitalVariableKind::Event {
            // An event's storage starts at a known level so that the first
            // trigger is a change.
            for item in &mut items {
                if item.init.is_some() {
                    if self.language != SourceLanguage::SystemVerilog {
                        return Err(ParseError::expected(
                            "a named event declaration without an initializer",
                            "an initializer",
                            item.span,
                        ));
                    }
                    return Err(ParseError::new(
                        ParseErrorKind::UnsupportedConstruct {
                            context: "named event".into(),
                            found: "an initializer (event aliasing)".into(),
                        },
                        item.span,
                    ));
                }
                item.init = Some(Expression::Number(NumberLit {
                    value: 0.0,
                    raw: "0".into(),
                    span: item.span,
                }));
            }
        }
        Ok(DigitalVariableDecl {
            local_packed: None,
            const_lifetime: None,
            kind,
            signedness: Signedness::Unsigned,
            range,
            items,
            span: start.extend(self.previous_span()),
        })
    }

    /// Whether the cursor starts a block-item declaration that is not `reg`,
    /// `integer`, `real` or `string`: `time`, `realtime` or `event`.
    pub(super) fn keyword_declaration_follows(&self) -> bool {
        ["time", "realtime", "event"]
            .iter()
            .any(|keyword| self.digital_keyword_is(keyword))
    }

    /// One `time`, `realtime` or `event` block-item declaration, into the
    /// list it belongs to.
    pub(super) fn parse_keyword_declaration(
        &mut self,
        variables: &mut Vec<VariableDecl>,
        digital_variables: &mut Vec<DigitalVariableDecl>,
    ) -> Result<(), ParseError> {
        if self.digital_keyword_is("realtime") {
            variables.push(self.parse_variable_decl()?);
        } else {
            digital_variables.push(self.parse_keyword_variable_decl()?);
        }
        Ok(())
    }

    // The frame already supplies this storage duration. A lifetime override
    // needs a different kind of storage and must not be silently discarded.
    pub(super) fn parse_inherited_lifetime(&mut self, automatic: bool) -> Result<(), ParseError> {
        if self.language == SourceLanguage::SystemVerilog
            && ((automatic
                && self.check(TokenKind::Identifier)
                && self.current().text.as_deref() == Some("automatic")
                && !self.peek_is(TokenKind::Assign_))
                || (!automatic
                    && self.check(TokenKind::SvReserved)
                    && self.current().text.as_deref() == Some("static")))
        {
            self.advance();
            if !self.packed_variable_declaration()
                && !self.keyword_declaration_follows()
                && !matches!(self.current().kind, TokenKind::Real | TokenKind::Integer)
            {
                return Err(self.unsupported_current("a variable after a lifetime qualifier"));
            }
        }
        Ok(())
    }

    /// `task [automatic] name [(ports)]; items statement endtask` or
    /// `function [automatic] [type] name [(ports)]; items statement
    /// endfunction` (IEEE 1364-2005 sections 10.2.1 and 10.4.1).
    pub(super) fn parse_digital_routine(&mut self) -> Result<DigitalRoutine, ParseError> {
        // A package routine can be imported into a different module or file.
        // Keep its local assignment contexts with the routine until binding.
        let outer = std::mem::take(&mut self.pattern_targets);
        let result = self.parse_routine();
        self.pattern_targets = outer;
        result
    }

    fn parse_routine(&mut self) -> Result<DigitalRoutine, ParseError> {
        let start = self.current_span();
        let is_task = self.check(TokenKind::Task);
        self.advance();
        let automatic = self.check(TokenKind::Identifier)
            && self.current().text.as_deref() == Some("automatic")
            && !self.peek_is(TokenKind::Semicolon)
            && !self.peek_is(TokenKind::LParen);
        if automatic
            || (self.current().kind == TokenKind::SvReserved
                && self.current().text.as_deref() == Some("static"))
        {
            self.advance();
        }
        let kind = if is_task {
            DigitalRoutineKind::Task
        } else if self.language == SourceLanguage::SystemVerilog
            && self.current().kind == TokenKind::SvReserved
            && self.current().text.as_deref() == Some("void")
        {
            self.advance();
            DigitalRoutineKind::VoidFunction
        } else {
            DigitalRoutineKind::Function(Box::new(self.parse_function_result_type()?))
        };
        let name: SmolStr = self
            .expect_identifier(if is_task {
                "task name"
            } else {
                "function name"
            })?
            .into();
        self.parameter_scopes.enter(&name);
        let mut arguments = Vec::new();
        let ansi = self.match_token(TokenKind::LParen);
        if ansi {
            if !self.check(TokenKind::RParen) {
                self.parse_routine_port_list(&mut arguments)?;
            }
            self.expect(TokenKind::RParen)?;
        }
        self.expect(TokenKind::Semicolon)?;

        let mut variables = Vec::new();
        let mut digital_variables = Vec::new();
        let mut typed = TypedRoutine::default();
        self.parameter_scopes.hide_variables(&[], &[], &arguments)?;
        loop {
            let start = (variables.len(), digital_variables.len(), arguments.len());
            self.parse_attributes()?;
            self.parse_inherited_lifetime(automatic)?;
            match self.current().kind {
                TokenKind::Input | TokenKind::Output | TokenKind::Inout => {
                    if ansi {
                        return Err(self.error(ParseErrorKind::UnexpectedToken(
                            "a body port declaration after an ANSI routine port list".into(),
                        )));
                    }
                    self.parse_routine_argument_declaration(&mut arguments)?;
                }
                _ if self.sv_word("const") => {
                    digital_variables.push(self.parse_const_variable(None, Some(automatic))?);
                }
                _ if self.packed_variable_declaration() => {
                    digital_variables.push(self.parse_digital_variable_decl(None)?);
                }
                TokenKind::Real | TokenKind::Integer | TokenKind::String => {
                    variables.push(self.parse_variable_decl()?);
                }
                TokenKind::Parameter | TokenKind::Localparam => self.parse_scoped_parameter()?,
                _ if self.keyword_declaration_follows() => {
                    self.parse_keyword_declaration(&mut variables, &mut digital_variables)?;
                }
                _ if self.language == SourceLanguage::SystemVerilog
                    && self.at_typed_net_declaration() =>
                {
                    let start = self.current_span();
                    let target = self.parse_type_ref()?;
                    if self.check(TokenKind::LBracket) {
                        digital_variables.push(self.parse_named_local(target)?);
                    } else {
                        let items = self.parse_digital_decl_items()?;
                        typed.locals.push((digital_variables.len(), target));
                        digital_variables.push(DigitalVariableDecl {
                            local_packed: None,
                            const_lifetime: None,
                            kind: DigitalVariableKind::Integral(SvIntegralType::Logic),
                            signedness: Signedness::Unsigned,
                            range: None,
                            items,
                            span: start.extend(self.previous_span()),
                        });
                    }
                }
                _ => break,
            }
            self.parameter_scopes.hide_variables(
                &variables[start.0..],
                &digital_variables[start.1..],
                &arguments[start.2..],
            )?;
        }
        // IEEE 1364 section 10.4.1 requires an input, irrespective of
        // parameters and locals. Check both ANSI and body declarations.
        if self.language == SourceLanguage::Verilog2005 && !is_task && arguments.is_empty() {
            return Err(ParseError::expected(
                format!("at least one input port for function '{name}' in Verilog-2005"),
                "no ports",
                start.extend(self.previous_span()),
            ));
        }
        if !(ansi || arguments.is_empty() || (variables.is_empty() && digital_variables.is_empty()))
        {
            type_arguments(
                &mut arguments,
                &mut variables,
                &mut digital_variables,
                &mut typed,
            )?;
        }
        // Earlier formal references need a callee frame, otherwise a
        // caller or package variable could accidentally supply their value.
        for (position, argument) in arguments.iter().enumerate() {
            let Some(default) = &argument.default else {
                continue;
            };
            let mut reference = None;
            crate::ast::visit_expression(default, &mut |expr| {
                if let Some(name) = super::generate::default_read(expr)
                    && arguments[..position].iter().any(|a| a.name == *name)
                {
                    reference = Some((name.clone(), expr.span()));
                }
            });
            if let Some((name, span)) = reference {
                return Err(ParseError::new(
                    ParseErrorKind::SvRefused(format!(
                        "a default argument referring to earlier formal `{name}` is not supported"
                    )),
                    span,
                ));
            }
        }

        let end = if is_task {
            TokenKind::Endtask
        } else {
            TokenKind::Endfunction
        };
        // `drivers.size()` in the body is the array's own size method, not a
        // call into a scope named `drivers`; the argument list is what says
        // which names are arrays.
        let outer_arrays = std::mem::replace(
            &mut self.dynamic_arrays,
            arguments
                .iter()
                .filter(|argument| argument.dynamic_array)
                .map(|argument| argument.name.clone())
                .collect(),
        );
        let outer_lifetime = std::mem::replace(&mut self.automatic_routine, automatic);
        let body = self.parse_routine_body(end);
        self.automatic_routine = outer_lifetime;
        self.dynamic_arrays = outer_arrays;
        let body = body?;
        self.expect(end)?;
        if self.language == SourceLanguage::SystemVerilog && self.match_token(TokenKind::Colon) {
            let label = self.expect_identifier("routine closing label")?;
            if label != name.as_str() {
                return Err(ParseError::expected(
                    name.as_str(),
                    label,
                    self.previous_span(),
                ));
            }
        }
        if self.icarus_extensions && self.language == SourceLanguage::Verilog2005 {
            // Icarus accepts a redundant terminator after a routine.
            self.match_token(TokenKind::Semicolon);
        }
        self.parameter_scopes.leave();
        let has_named = !typed.locals.is_empty()
            || matches!(&kind, DigitalRoutineKind::Function(ty) if ty.named.is_some())
            || arguments.iter().any(|arg| arg.ty.named.is_some());
        if has_named {
            self.hierarchical_names.retain(|key, path| {
                if path.span.start < start.start || path.absolute || path.branch.is_some() {
                    return true;
                }
                let Some(root) = path.segments.first() else {
                    return true;
                };
                if root.name == name
                    || arguments.iter().any(|arg| arg.name == root.name)
                    || typed.locals.iter().any(|(i, _)| {
                        digital_variables.get(*i).is_some_and(|decl| {
                            decl.items.iter().any(|item| item.name == root.name)
                        })
                    })
                {
                    typed.members.insert(key.clone(), path.clone());
                    false
                } else {
                    true
                }
            });
        }
        Ok(DigitalRoutine {
            enums: None,
            pattern_targets: (!self.pattern_targets.names.is_empty())
                .then(|| std::sync::Arc::new(std::mem::take(&mut self.pattern_targets))),
            typed: has_named.then(|| Box::new(typed)),
            kind,
            language: self.language,
            package_origin: None,
            generated_path: None,
            automatic,
            name,
            arguments,
            variables,
            digital_variables,
            body,
            span: start.extend(self.previous_span()),
        })
    }

    fn parse_routine_body(&mut self, end: TokenKind) -> Result<DigitalStatement, ParseError> {
        if self.check(end) {
            return Ok(DigitalStatement::Null(self.current_span()));
        }
        let first = self.parse_digital_statement()?;
        if self.language != SourceLanguage::SystemVerilog || self.check(end) {
            return Ok(first);
        }
        let start = first.span();
        let mut statements = vec![first];
        while !self.check(end) && !self.at_end() {
            statements.push(self.parse_digital_statement()?);
        }
        Ok(DigitalStatement::Block(DigitalBlock {
            name: None,
            variables: Vec::new(),
            digital_variables: Vec::new(),
            statements,
            span: start.extend(self.previous_span()),
        }))
    }

    /// A function's result: `[signed] [range]`, `integer`, `real`,
    /// `realtime` or `time` (IEEE 1364-2005 section 10.4.1).
    fn parse_function_result_type(&mut self) -> Result<DigitalRoutineType, ParseError> {
        if self.sv_var() {
            return Err(self.error(ParseErrorKind::SvRefused(
                "`var` is not part of a function result data type".into(),
            )));
        }
        self.parse_routine_argument_type()
    }

    pub(super) fn packed_variable_declaration(&self) -> bool {
        self.check(TokenKind::Reg)
            || self.sv_integral().is_some()
            || self.sv_var()
            || self.sv_qualified_atom()
    }

    /// Preserve unqualified Verilog integer and time declarations. An
    /// explicit SV data type or signing may need a different sign from
    /// the legacy integer (signed) or time (unsigned) storage kinds.
    pub(super) fn sv_qualified_atom(&self) -> bool {
        self.language == SourceLanguage::SystemVerilog
            && ((Self::four_state_atom(self.current())
                && (self.peek_is(TokenKind::Signed) || self.peek_is(TokenKind::Unsigned)))
                || (self.sv_var()
                    && self
                        .tokens
                        .get(self.pos + 1)
                        .is_some_and(Self::four_state_atom)))
    }

    pub(super) fn parse_atom_shape(&mut self) -> Result<(Signedness, VectorRange), ParseError> {
        let span = self.current_span();
        if self.sv_var() {
            self.advance();
        }
        let (integer, signedness) = self.parse_four_state_atom()?;
        Ok((signedness, fixed_range(if integer { 31 } else { 63 }, span)))
    }

    /// `integer`, `real`, `realtime` or `time` as a routine value type.
    fn parse_keyword_value_type(&mut self) -> Option<DigitalRoutineType> {
        let (kind, signedness) = if self.check(TokenKind::Integer) {
            (DigitalRoutineValueKind::Integer, Signedness::Signed)
        } else if self.check(TokenKind::Real) || self.digital_keyword_is("realtime") {
            (DigitalRoutineValueKind::Real, Signedness::Signed)
        } else if self.digital_keyword_is("time") {
            (DigitalRoutineValueKind::Time, Signedness::Unsigned)
        } else {
            return None;
        };
        self.advance();
        Some(DigitalRoutineType {
            record: None,
            named: None,
            kind,
            signedness,
            range: None,
        })
    }

    /// An argument's type after its direction: `[reg] [signed] [range]` or a
    /// keyword type.
    fn parse_routine_argument_type(&mut self) -> Result<DigitalRoutineType, ParseError> {
        let span = self.current_span();
        if self.sv_qualified_atom() {
            let (signedness, range) = self.parse_atom_shape()?;
            return Ok(DigitalRoutineType {
                record: None,
                named: None,
                kind: DigitalRoutineValueKind::Integral(SvIntegralType::Logic),
                signedness,
                range: Some(range),
            });
        }
        if self.language == SourceLanguage::SystemVerilog && self.named_port_type_follows() {
            return Ok(DigitalRoutineType {
                record: None,
                named: Some(Box::new(self.parse_type_ref()?)),
                kind: DigitalRoutineValueKind::Reg,
                signedness: Signedness::Unsigned,
                range: None,
            });
        }
        if let Some(ty) = self.take_sv_variable_type() {
            let (signedness, range) = self.sv_integral_shape(ty, span)?;
            return Ok(DigitalRoutineType {
                record: None,
                named: None,
                kind: DigitalRoutineValueKind::Integral(ty),
                signedness,
                range,
            });
        }
        if let Some(ty) = self.parse_keyword_value_type() {
            return Ok(ty);
        }
        self.match_token(TokenKind::Reg);
        let signedness = self.parse_signedness();
        let range = self.parse_optional_vector_range()?;
        Ok(DigitalRoutineType {
            record: None,
            named: None,
            kind: DigitalRoutineValueKind::Reg,
            signedness,
            range,
        })
    }

    /// `[]` after an argument's name: an unpacked dynamic array (IEEE
    /// 1800-2017 section 7.5). A sized unpacked dimension there is refused,
    /// because an argument of a fixed-size array is not read.
    fn parse_dynamic_array_suffix(&mut self, name: &str) -> Result<bool, ParseError> {
        if !self.check(TokenKind::LBracket) {
            return Ok(false);
        }
        let start = self.current_span();
        self.advance(); // `[`
        if !self.check(TokenKind::RBracket) {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "routine argument".to_string(),
                    found: format!(
                        "the array argument `{name}[...]`; of the array arguments only the \
                         dynamic array `{name}[]` of a nettype's resolution function is read \
                         (IEEE 1800-2017 sections 7.5 and 6.6.7)"
                    ),
                },
                start,
            ));
        }
        self.advance(); // `]`
        Ok(true)
    }

    fn routine_direction(&self) -> Option<PortDirection> {
        Some(match self.current().kind {
            TokenKind::Input => PortDirection::Input,
            TokenKind::Output => PortDirection::Output,
            TokenKind::Inout => PortDirection::Inout,
            _ => return None,
        })
    }

    /// `(input [7:0] a, b, output c)`: a name without a direction continues
    /// the previous one (IEEE 1364-2005 section 10.2.1).
    fn parse_routine_port_list(
        &mut self,
        arguments: &mut Vec<DigitalRoutineArgument>,
    ) -> Result<(), ParseError> {
        let mut current: Option<(PortDirection, DigitalRoutineType)> = None;
        loop {
            self.parse_attributes()?;
            if let Some(direction) = self.routine_direction() {
                self.advance();
                current = Some((direction, self.parse_routine_argument_type()?));
            } else if current.is_none()
                || (self.language == SourceLanguage::SystemVerilog
                    && self.named_port_type_follows())
                || self.packed_variable_declaration()
                || (self.language == SourceLanguage::SystemVerilog
                    && matches!(
                        self.current().kind,
                        TokenKind::LBracket | TokenKind::Signed | TokenKind::Unsigned
                    ))
                || self.check(TokenKind::Integer)
                || self.check(TokenKind::Real)
                || self.digital_keyword_is("time")
                || self.digital_keyword_is("realtime")
            {
                if self.language != SourceLanguage::SystemVerilog {
                    return Err(ParseError::new(
                        ParseErrorKind::Expected {
                            expected: "`input`, `output` or `inout` before a routine argument \
                                       declaration (IEEE 1364-2005 section 10.2.1)"
                                .to_string(),
                            found: self.current().describe(),
                        },
                        self.current_span(),
                    ));
                }
                // IEEE 1800-2017 13.3 and 13.4. Only a bare name inherits
                // the previous type too. A new type retains the direction.
                let direction = current.as_ref().map_or(PortDirection::Input, |arg| arg.0);
                current = Some((direction, self.parse_routine_argument_type()?));
            }
            let span = self.current_span();
            let name: SmolStr = self.expect_identifier("argument name")?.into();
            let dynamic_array = self.parse_dynamic_array_suffix(&name)?;
            let (direction, ty) = current.clone().expect("set above");
            arguments.push(DigitalRoutineArgument {
                default: self.routine_default(direction, dynamic_array)?,
                direction,
                ty,
                name,
                dynamic_array,
                span,
            });
            if !self.match_token(TokenKind::Comma) {
                return Ok(());
            }
        }
    }

    /// `input [7:0] a, b;` as a routine item declaration.
    fn parse_routine_argument_declaration(
        &mut self,
        arguments: &mut Vec<DigitalRoutineArgument>,
    ) -> Result<(), ParseError> {
        let direction = self.routine_direction().expect("caller checked");
        self.advance();
        let explicit_reg =
            self.language == SourceLanguage::SystemVerilog && self.check(TokenKind::Reg);
        let mut ty = self.parse_routine_argument_type()?;
        // An explicit reg is a logic data type, not a bare direction
        // that can acquire its type from a later variable declaration.
        if explicit_reg {
            ty.kind = DigitalRoutineValueKind::Integral(SvIntegralType::Logic);
        }
        loop {
            let span = self.current_span();
            let name: SmolStr = self.expect_identifier("argument name")?.into();
            let dynamic_array = self.parse_dynamic_array_suffix(&name)?;
            arguments.push(DigitalRoutineArgument {
                default: self.routine_default(direction, dynamic_array)?,
                direction,
                ty: ty.clone(),
                name,
                dynamic_array,
                span,
            });
            if !self.match_token(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(())
    }

    /// `fork [: name] declarations statements join` (IEEE 1364-2005 section
    /// 9.8.2). IEEE 1800's `join_any` and `join_none` are refused by name.
    pub(super) fn parse_digital_fork(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume `fork`
        let name = if self.match_token(TokenKind::Colon) {
            Some(self.expect_identifier("block name")?.into())
        } else {
            None
        };
        let mut variables = Vec::new();
        let mut digital_variables = Vec::new();
        let mut statements = Vec::new();
        let scoped = self.enter_block_scope(name.as_ref(), start);
        while !self.check(TokenKind::Join) && !self.at_end() {
            let decl_start = (variables.len(), digital_variables.len());
            if self.check(TokenKind::Identifier)
                && matches!(
                    self.current().text.as_deref(),
                    Some("join_any" | "join_none")
                )
            {
                return Err(ParseError::new(
                    ParseErrorKind::UnsupportedConstruct {
                        context: "fork".to_string(),
                        found: format!(
                            "`{}`, an IEEE 1800 fork form; IEEE 1364 `fork` ends with `join`",
                            self.current().text.as_deref().unwrap_or_default()
                        ),
                    },
                    self.current_span(),
                ));
            }
            self.parse_attributes()?;
            if statements.is_empty() {
                self.parse_inherited_lifetime(self.automatic_routine)?;
            }
            let declaration = matches!(
                self.current().kind,
                TokenKind::Real
                    | TokenKind::Integer
                    | TokenKind::String
                    | TokenKind::Reg
                    | TokenKind::Parameter
                    | TokenKind::Localparam
            ) || self.sv_word("const")
                || self.packed_variable_declaration()
                || self.keyword_declaration_follows();
            if declaration && name.is_none() && self.language != SourceLanguage::SystemVerilog {
                // IEEE 1364-2005 section 9.8.2 (syntax 9-14): only a named
                // block declares; IEEE 1800 relaxed this.
                return Err(ParseError::new(
                    ParseErrorKind::Expected {
                        expected: "a statement: an unnamed `fork` block declares nothing \
                                   (IEEE 1364-2005 section 9.8.2)"
                            .to_string(),
                        found: self.current().describe(),
                    },
                    self.current_span(),
                ));
            }
            match self.current().kind {
                _ if self.sv_word("const") => {
                    digital_variables
                        .push(self.parse_const_variable(None, Some(self.automatic_routine))?);
                }
                _ if self.packed_variable_declaration() => {
                    digital_variables.push(self.parse_digital_variable_decl(None)?);
                }
                TokenKind::Real | TokenKind::Integer | TokenKind::String => {
                    variables.push(self.parse_variable_decl()?);
                }
                _ if self.keyword_declaration_follows() => {
                    self.parse_keyword_declaration(&mut variables, &mut digital_variables)?;
                }
                TokenKind::Parameter | TokenKind::Localparam => {
                    if !statements.is_empty() {
                        return Err(self.error(ParseErrorKind::UnexpectedToken(
                            "a parameter declaration follows a statement".into(),
                        )));
                    }
                    self.parse_scoped_parameter()?;
                }
                _ => statements.push(self.parse_digital_statement()?),
            }
            if declaration {
                self.parameter_scopes.hide_variables(
                    &variables[decl_start.0..],
                    &digital_variables[decl_start.1..],
                    &[],
                )?;
            }
        }
        if scoped {
            self.parameter_scopes.leave();
        }
        self.expect(TokenKind::Join)?;
        self.parse_end_label("fork", name.as_deref())?;
        Ok(DigitalStatement::Fork(DigitalBlock {
            name,
            variables,
            digital_variables,
            statements,
            span: start.extend(self.previous_span()),
        }))
    }

    /// `disable name;` (IEEE 1364-2005 section 10.3).
    pub(super) fn parse_digital_disable(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume `disable`
        if self.check(TokenKind::Fork) {
            return Err(ParseError::new(
                ParseErrorKind::UnsupportedConstruct {
                    context: "disable".to_string(),
                    found: "`disable fork`, an IEEE 1800 statement".to_string(),
                },
                self.current_span(),
            ));
        }
        let target = self.parse_reference_name("block or task name")?;
        self.expect(TokenKind::Semicolon)?;
        Ok(DigitalStatement::Disable(DigitalDisable {
            target,
            span: start.extend(self.previous_span()),
        }))
    }

    /// `wait (condition) statement_or_null` (IEEE 1364-2005 section 9.7.6).
    pub(super) fn parse_digital_wait(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // consume `wait`
        self.expect(TokenKind::LParen)?;
        let condition = self.parse_expression()?;
        self.expect(TokenKind::RParen)?;
        let statement = if self.match_token(TokenKind::Semicolon) {
            None
        } else {
            Some(Box::new(self.parse_digital_statement()?))
        };
        Ok(DigitalStatement::Wait(DigitalWaitStatement {
            condition,
            statement,
            span: start.extend(self.previous_span()),
        }))
    }

    /// Whether the cursor spells `->` with nothing between the two tokens.
    pub(super) fn event_trigger_follows(&self) -> bool {
        let current = self.current();
        let Some(next) = self.tokens.get(self.pos + 1) else {
            return false;
        };
        current.kind == TokenKind::Minus
            && next.kind == TokenKind::Gt
            && current.span.end == next.span.start
    }

    /// `-> event;` (IEEE 1364-2005 section 9.7.3).
    pub(super) fn parse_event_trigger(&mut self) -> Result<DigitalStatement, ParseError> {
        let start = self.current_span();
        self.advance(); // `-`
        self.advance(); // `>`
        let target = self.parse_digital_lvalue()?;
        self.expect(TokenKind::Semicolon)?;
        Ok(DigitalStatement::EventTrigger(DigitalEventTrigger {
            target,
            span: start.extend(self.previous_span()),
        }))
    }

    fn routine_default(
        &mut self,
        direction: PortDirection,
        dynamic: bool,
    ) -> Result<Option<Box<Expression>>, ParseError> {
        if self.language != SourceLanguage::SystemVerilog || !self.check(TokenKind::Assign_) {
            return Ok(None);
        }
        if direction != PortDirection::Input || dynamic {
            return Err(self.error(ParseErrorKind::SvRefused(
                "only scalar and packed input arguments support default expressions".into(),
            )));
        }
        self.last_routine_default = Some(self.current_span().start);
        self.advance();
        self.parse_expression().map(Box::new).map(Some)
    }

    /// IEEE 1800-2017 sections 13.5.2–13.5.3. Keep source positions for
    /// errors and defer formal lookup until package imports have been bound.
    pub(super) fn parse_routine_actuals(
        &mut self,
        site: Span,
    ) -> Result<Vec<Expression>, ParseError> {
        if self.language != SourceLanguage::SystemVerilog {
            return self.parse_arg_list();
        }
        self.expect(TokenKind::LParen)?;
        let mut args = Vec::new();
        let mut names = Vec::new();
        let mut omitted = false;
        if !self.check(TokenKind::RParen) {
            loop {
                if self.match_token(TokenKind::Dot) {
                    let span = self.current_span();
                    let name = self.expect_identifier("routine argument name")?;
                    self.expect(TokenKind::LParen)?;
                    let value = if self.check(TokenKind::RParen) {
                        Expression::NullArgument(span)
                    } else {
                        self.parse_expression()?
                    };
                    self.expect(TokenKind::RParen)?;
                    names.push((name.into(), span));
                    args.push(value);
                } else if !names.is_empty() {
                    return Err(self.error(ParseErrorKind::SvRefused(
                        "a positional argument cannot follow a named argument".into(),
                    )));
                } else if self.check(TokenKind::Comma) || self.check(TokenKind::RParen) {
                    omitted = true;
                    args.push(Expression::NullArgument(self.current_span()));
                } else {
                    args.push(self.parse_expression()?);
                }
                if !self.match_token(TokenKind::Comma) {
                    break;
                }
            }
        }
        self.expect(TokenKind::RParen)?;
        if omitted || !names.is_empty() {
            self.named_arguments
                .insert(site.start, names.into_boxed_slice());
        }
        Ok(args)
    }

    /// `name;` or `name(args);`, told from an assignment by what follows the
    /// name. Returns `None` with the cursor restored when it is not one.
    pub(super) fn try_parse_task_enable(&mut self) -> Result<Option<DigitalStatement>, ParseError> {
        let saved = self.pos;
        let start = self.current_span();
        let name = if self.scoped_name_follows() {
            self.parse_type_ref()?.written().into()
        } else if let Ok(name) = self.parse_reference_name("task name") {
            name
        } else {
            self.pos = saved;
            return Ok(None);
        };
        let args = if self.check(TokenKind::Semicolon) {
            Vec::new()
        } else if self.check(TokenKind::LParen) {
            self.parse_routine_actuals(start)?
        } else {
            self.pos = saved;
            return Ok(None);
        };
        self.expect(TokenKind::Semicolon)?;
        Ok(Some(DigitalStatement::TaskEnable(DigitalTaskEnable {
            name,
            args,
            span: start.extend(self.previous_span()),
        })))
    }
}

/// `input x; real x;`: a variable declaration that names an argument declared
/// without a type gives the argument its type (IEEE 1364-2005 section 12.3.3,
/// which section 10.2.1 applies to routine ports), rather than declaring a
/// second `x`.
fn type_arguments(
    arguments: &mut [DigitalRoutineArgument],
    variables: &mut Vec<VariableDecl>,
    digital_variables: &mut Vec<DigitalVariableDecl>,
    named: &mut TypedRoutine,
) -> Result<(), ParseError> {
    // Consume each implicit port at most once. Any subsequent declaration
    // survives as a duplicate. Explicitly typed ports never participate.
    let mut implicit: std::collections::HashMap<_, _> = arguments
        .iter()
        .enumerate()
        .filter(|(_, arg)| arg.ty.named.is_none() && arg.ty.kind == DigitalRoutineValueKind::Reg)
        .map(|(i, arg)| (arg.name.clone(), i))
        .collect();
    let mut mismatch = None;
    let mut untyped = |arguments: &[DigitalRoutineArgument],
                       name: &SmolStr,
                       reg_range: Option<Option<&VectorRange>>,
                       span: Span|
     -> Option<usize> {
        let index = implicit.remove(name)?;
        let port = &arguments[index].ty;
        let matches = match reg_range {
            Some(range) => same_range(port.range.as_ref(), range),
            None => port.range.is_none(),
        };
        if !matches {
            mismatch.get_or_insert_with(|| {
                ParseError::new(
                    ParseErrorKind::Duplicate {
                        kind: "non-ANSI routine port (incompatible packed dimensions)".into(),
                        name: name.to_string(),
                    },
                    span,
                )
            });
            return None;
        }
        Some(index)
    };
    for declaration in variables.iter_mut() {
        let kind = match declaration.var_type {
            VarType::Real => DigitalRoutineValueKind::Real,
            VarType::Integer => DigitalRoutineValueKind::Integer,
            VarType::String => continue,
        };
        declaration.items.retain(|item| {
            if !item.dimensions.is_empty() || item.init.is_some() {
                return true;
            }
            let Some(index) = untyped(arguments, &item.name, None, item.span) else {
                return true;
            };
            arguments[index].ty = DigitalRoutineType {
                record: None,
                named: None,
                kind,
                signedness: Signedness::Signed,
                range: None,
            };
            false
        });
    }
    variables.retain(|declaration| !declaration.items.is_empty());
    // Type references follow their declaration through compaction. A
    // single statement may provide both a formal type and several locals.
    let mut types = std::mem::take(&mut named.locals).into_iter().peekable();
    let mut next = 0;
    for (index, declaration) in digital_variables.iter_mut().enumerate() {
        let target = types.next_if(|(i, _)| *i == index).map(|(_, ty)| ty);
        let kind = match declaration.kind {
            DigitalVariableKind::Reg => DigitalRoutineValueKind::Reg,
            DigitalVariableKind::Integral(ty) => DigitalRoutineValueKind::Integral(ty),
            DigitalVariableKind::Integer => DigitalRoutineValueKind::Integer,
            DigitalVariableKind::Real => DigitalRoutineValueKind::Real,
            _ => {
                next += 1;
                continue;
            }
        };
        // `time` arrives as `reg [63:0]` whose range is the keyword itself
        // (see `time_range`); it types like `integer`, not like `reg`.
        let time = kind == DigitalRoutineValueKind::Reg
            && declaration
                .range
                .as_ref()
                .is_some_and(|range| range.span == range.msb.span());
        let reg_range =
            (kind == DigitalRoutineValueKind::Reg && !time).then_some(declaration.range.as_ref());
        declaration.items.retain(|item| {
            if !item.dimensions.is_empty() || item.init.is_some() {
                return true;
            }
            let Some(index) = untyped(arguments, &item.name, reg_range, item.span) else {
                return true;
            };
            arguments[index].ty = DigitalRoutineType {
                record: None,
                named: target.clone().map(Box::new),
                kind: if time {
                    DigitalRoutineValueKind::Time
                } else {
                    kind
                },
                signedness: declaration.signedness,
                range: declaration.range.clone(),
            };
            false
        });
        if !declaration.items.is_empty() {
            if let Some(target) = target {
                named.locals.push((next, target));
            }
            next += 1;
        }
    }
    digital_variables.retain(|declaration| !declaration.items.is_empty());
    mismatch.map_or(Ok(()), Err)
}

/// Whether two declared ranges are the same, as far as their literal bounds
/// show; a bound written as an expression is taken as the same.
fn same_range(port: Option<&VectorRange>, redeclared: Option<&VectorRange>) -> bool {
    let literal = |expression: &Expression| match expression {
        Expression::Number(number) => Some(number.value),
        _ => None,
    };
    match (port, redeclared) {
        (None, None) => true,
        (Some(port), Some(redeclared)) => {
            [(&port.msb, &redeclared.msb), (&port.lsb, &redeclared.lsb)]
                .into_iter()
                .all(|(a, b)| match (literal(a), literal(b)) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                })
        }
        _ => false,
    }
}

/// `[63:0]`, the range a `time` variable is declared over.
pub(super) fn time_range(span: Span) -> VectorRange {
    fixed_range(63, span)
}

pub(super) fn fixed_range(msb: u32, span: Span) -> VectorRange {
    let number = |value: u32| {
        Expression::Number(NumberLit {
            value: f64::from(value),
            raw: value.to_string().into(),
            span,
        })
    };
    VectorRange {
        msb: number(msb),
        lsb: number(0),
        span,
    }
}
